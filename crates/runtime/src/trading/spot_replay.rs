use super::{Error, RunBinding, RunConfiguration, Session, TradingInput, error, fingerprint};
use onlyalpha_broker::{Fact, MemoryBroker, MemoryBrokerReplay, Scope};
use serde_json::{Value, json};

const PREFIX_LIMIT: usize = 128 * 1024 * 1024;

struct Step {
    before: u64,
    journal_sequence: u64,
    journal_head: String,
    attempted: Option<TradingInput>,
    fee: Option<Value>,
}

#[derive(Default)]
pub(super) struct Originals {
    source: Option<String>,
    steps: Vec<Step>,
    attempted_bytes: usize,
}

impl Originals {
    pub(super) fn check_source(&self, broker: &MemoryBroker) -> Result<(), Error> {
        if self
            .source
            .as_deref()
            .is_some_and(|source| source != broker.source_binding())
            || self.steps.last().is_some_and(|step| {
                !broker.contains_journal_cut(step.journal_sequence, &step.journal_head)
            })
        {
            return Err(error("MEMORY_SPOT_JOURNAL_PREFIX"));
        }
        Ok(())
    }

    pub(super) fn reserve(&mut self, record: &Value) -> Result<(), Error> {
        if self.steps.len() >= 1_000_000
            || self.attempted_bytes + onlyalpha_json::compact_len(record) > PREFIX_LIMIT
        {
            return Err(error("MEMORY_SPOT_PREFIX_BOUND"));
        }
        self.steps
            .try_reserve(1)
            .map_err(|_| error("MEMORY_SPOT_PREFIX_BOUND"))
    }

    pub(super) fn record(
        &mut self,
        broker: &MemoryBroker,
        before: u64,
        input: &TradingInput,
        applied: bool,
    ) {
        let (journal_sequence, journal_head) = broker.journal_head();
        self.source
            .get_or_insert_with(|| broker.source_binding().to_owned());
        if !applied {
            self.attempted_bytes += onlyalpha_json::compact_len(input.record());
        }
        self.steps.push(Step {
            before,
            journal_sequence,
            journal_head: journal_head.to_owned(),
            attempted: (!applied).then(|| input.clone()),
            fee: None,
        });
    }

    pub(super) fn record_fee(&mut self, broker: &MemoryBroker, before: u64, fact: Value) {
        let (journal_sequence, journal_head) = broker.journal_head();
        self.source
            .get_or_insert_with(|| broker.source_binding().to_owned());
        self.attempted_bytes += onlyalpha_json::compact_len(&fact);
        self.steps.push(Step {
            before,
            journal_sequence,
            journal_head: journal_head.to_owned(),
            attempted: None,
            fee: Some(fact),
        });
    }
}

impl Session {
    /// 导出有限现货会话及原 Broker 日志，保留每次观察实际可见的前缀。
    pub fn spot_replay_checkpoint(&self, broker: &MemoryBroker) -> Result<(Value, String), Error> {
        self.ready()?;
        if self.configuration.record()["schema_version"] != 4 {
            return Err(error("MEMORY_SPOT_CONFIGURATION"));
        }
        self.spot_originals.check_source(broker)?;
        broker
            .verify_replay_intents(self)
            .map_err(|err| Error(err.to_string()))?;
        let (journal, digest) = broker.checkpoint_record();
        let steps = self.spot_originals.steps.iter().map(|step| json!({
            "before":step.before,"journal_sequence":step.journal_sequence,"journal_head":step.journal_head,
            "attempted":step.attempted.as_ref().map(TradingInput::record), "fee":step.fee
        })).collect::<Vec<_>>();
        let checkpoint = json!({"schema_version":1,"binding":self.binding.fingerprint(),
            "broker":journal,"broker_digest":digest,"steps":steps,
            "applied":self.facts.iter().map(|entry| entry.input()).collect::<Vec<_>>(),
            "acknowledged":self.acknowledged,"state":fingerprint(&self.state()?),
            "pending":self.reconciling_venue_facts});
        let digest = fingerprint(&checkpoint);
        Ok((checkpoint, digest))
    }

    /// 用调用方持有的可信摘要恢复有限现货前缀。恢复期间只重放原事实。
    pub fn restore_spot_prefix(
        configuration: &RunConfiguration,
        binding: &RunBinding,
        broker_binding: &Value,
        expected_broker_binding: &str,
        capacity: usize,
        checkpoint: &Value,
        expected_digest: &str,
    ) -> Result<(Self, MemoryBroker), Error> {
        let invalid = || error("MEMORY_SPOT_CHECKPOINT");
        let broker_error = |err: onlyalpha_broker::Error| Error(err.to_string());
        let integer = |v: &Value| v.as_u64().ok_or_else(invalid);
        if configuration.record()["schema_version"] != 4
            || checkpoint["schema_version"] != 1
            || checkpoint["binding"] != binding.fingerprint()
            || fingerprint(checkpoint) != expected_digest
        {
            return Err(invalid());
        }
        let applied = checkpoint["applied"]
            .as_array()
            .filter(|rows| rows.len() <= 1_000_000)
            .ok_or_else(invalid)?;
        let steps = checkpoint["steps"]
            .as_array()
            .filter(|rows| rows.len() <= 1_000_000)
            .ok_or_else(invalid)?;
        let scope = Scope::decode(&broker_binding["scope"]).map_err(broker_error)?;
        let mut session = Self::new(configuration, binding)?;
        session.finite_scope(&scope).map_err(broker_error)?;
        let mut replay = MemoryBrokerReplay::new(
            scope,
            broker_binding,
            expected_broker_binding,
            capacity,
            &checkpoint["broker"],
            checkpoint["broker_digest"].as_str().ok_or_else(invalid)?,
        )
        .map_err(broker_error)?;
        for step in steps {
            let before = integer(&step["before"])?;
            if before < session.sequence() || before > applied.len() as u64 {
                return Err(invalid());
            }
            for input in &applied[session.sequence() as usize..before as usize] {
                session.apply(&TradingInput::from_record(input.clone())?)?;
            }
            replay
                .advance_to(
                    integer(&step["journal_sequence"])?,
                    step["journal_head"].as_str().ok_or_else(invalid)?,
                    &session,
                )
                .map_err(broker_error)?;
            if !step["fee"].is_null() {
                let fee = Fact::decode(&step["fee"]).map_err(broker_error)?;
                match session.observe_spot_fee(&fee, replay.broker().map_err(broker_error)?) {
                    Ok(()) => (),
                    Err(e) if e.0 == "EXECUTION_SPOT_RECONCILING" => (),
                    Err(e) => return Err(e),
                }
                continue;
            }
            let pending = !step["attempted"].is_null();
            let raw = if pending {
                &step["attempted"]
            } else {
                applied.get(before as usize).ok_or_else(invalid)?
            };
            let result = session.apply_spot_venue(
                &TradingInput::from_record(raw.clone())?,
                replay.broker().map_err(broker_error)?,
            );
            if pending {
                if !result.is_err_and(|err| err.0 == "EXECUTION_SPOT_RECONCILING") {
                    return Err(invalid());
                }
            } else if result?.sequence() != before + 1 {
                return Err(invalid());
            }
        }
        for input in &applied[session.sequence() as usize..] {
            session.apply(&TradingInput::from_record(input.clone())?)?;
        }
        let acknowledged = integer(&checkpoint["acknowledged"])?;
        if acknowledged > session.sequence() {
            return Err(invalid());
        }
        for sequence in 1..=acknowledged {
            session.acknowledge(sequence)?;
        }
        replay
            .advance_to(
                checkpoint["broker"]["records"]
                    .as_array()
                    .ok_or_else(invalid)?
                    .len() as u64,
                checkpoint["broker"]["head"].as_str().ok_or_else(invalid)?,
                &session,
            )
            .map_err(broker_error)?;
        let broker = replay.finish().map_err(broker_error)?;
        if session.spot_replay_checkpoint(&broker)?.0 != *checkpoint {
            return Err(invalid());
        }
        Ok((session, broker))
    }
}
