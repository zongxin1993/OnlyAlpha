use super::{
    CompletedSession, Error, RunBinding, RunConfiguration, Session, TradingInput, error,
    fingerprint,
};
use crate::trading::spot_owner::SpotMarketCut;
use onlyalpha_broker::{
    Fact, MemoryBroker, MemoryBrokerReplay, Scope, source_recovery::FundingSourceTrace,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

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
    pub(crate) fn has_frozen_spot_valuation_at(
        &self,
        at: &onlyalpha_domain::time::OnlyTimestamp,
    ) -> bool {
        self.spot_market_count.checked_sub(1).is_some_and(|index| {
            self.spot_market
                .as_ref()
                .and_then(|cut| cut.inputs.records().get(index))
                .is_some_and(|input| &input.visible_ns() == at.unix_nanos())
        })
    }

    pub(crate) fn apply_spot_market_input(
        &mut self,
        input: &TradingInput,
        cut: &Arc<SpotMarketCut>,
        broker: &MemoryBroker,
    ) -> Result<(), Error> {
        let raw = input.record();
        let invalid = || error("MEMORY_SPOT_MARKET_CUT");
        if self.configuration.record()["schema_version"] != 4
            || self.binding.record()["input_pin"] != cut.fingerprint
            || self
                .spot_market
                .as_ref()
                .is_some_and(|prior| prior.fingerprint != cut.fingerprint)
        {
            return Err(invalid());
        }
        self.spot_originals.check_source(broker)?;
        let original = cut
            .inputs
            .records()
            .get(self.spot_market_count)
            .ok_or_else(invalid)?;
        let bar = original.bar();
        let payload = &raw["payload"];
        if payload["market_input"] != original.record() {
            return Err(invalid());
        }
        let venue = broker.source_binding();
        if payload["venue_source"] != venue {
            return Err(invalid());
        }
        let execution = self.binding.record()["execution"]
            .as_str()
            .ok_or_else(invalid)?;
        let reconciled = self.reconciling_venue_facts.is_empty() && broker.pending().is_empty();
        let evidence = self
            .state
            .check_spot_valuation(raw, bar, execution, reconciled)?;
        let before = self.sequence();
        self.spot_originals.reserve(raw)?;
        self.apply_inner(input, Some(evidence))?;
        self.spot_originals.record(broker, before, input, true);
        self.spot_market_count += 1;
        self.spot_market.get_or_insert_with(|| Arc::clone(cut));
        Ok(())
    }

    /// 导出有限现货会话及原 Broker 日志，保留每次观察实际可见的前缀。
    pub fn spot_replay_checkpoint(&self, broker: &MemoryBroker) -> Result<(Value, String), Error> {
        self.spot_replay_checkpoint_with_market(broker, self.spot_market.as_deref())
    }

    pub(crate) fn spot_replay_checkpoint_with_market(
        &self,
        broker: &MemoryBroker,
        market: Option<&SpotMarketCut>,
    ) -> Result<(Value, String), Error> {
        self.ready()?;
        if self.configuration.record()["schema_version"] != 4 {
            return Err(error("MEMORY_SPOT_CONFIGURATION"));
        }
        if let Some(cut) = market
            && (self.binding.record()["input_pin"] != cut.fingerprint
                || self
                    .spot_market
                    .as_ref()
                    .is_some_and(|stored| stored.fingerprint != cut.fingerprint))
        {
            return Err(error("MEMORY_SPOT_MARKET_CUT"));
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
        let mut checkpoint = json!({"schema_version":1,"binding":self.binding.fingerprint(),
            "broker":journal,"broker_digest":digest,"steps":steps,
            "applied":self.facts.iter().map(|entry| entry.input()).collect::<Vec<_>>(),
            "acknowledged":self.acknowledged,"state":fingerprint(&self.state()?),
            "pending":self.reconciling_venue_facts});
        if let Some(cut) = market {
            checkpoint["market"] = cut.record.clone();
        }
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
        let market = checkpoint
            .get("market")
            .map(SpotMarketCut::from_record)
            .transpose()?
            .map(Arc::new);
        if let Some(cut) = &market {
            if binding.record()["input_pin"] != cut.fingerprint {
                return Err(error("MEMORY_SPOT_MARKET_CUT"));
            }
            session.spot_market = Some(Arc::clone(cut));
        }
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
            let input = TradingInput::from_record(raw.clone())?;
            let broker = replay.broker().map_err(broker_error)?;
            if raw["op"] == "SPOT_VALUATION" {
                if pending {
                    return Err(invalid());
                }
                session.apply_spot_market_input(
                    &input,
                    market.as_ref().ok_or_else(invalid)?,
                    broker,
                )?;
                continue;
            }
            let result = session.apply_spot_venue(&input, broker);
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

    /// Complete an independently restored spot prefix with the original venue source bytes.
    /// `expected_digest` is retained by the caller from the original completed venue.
    pub fn finish_spot_replay(
        self,
        broker: MemoryBroker,
        source: &[u8],
        expected_digest: &str,
    ) -> Result<CompletedSession, Error> {
        self.spot_originals.check_source(&broker)?;
        broker.verify_replay_intents(&self).map_err(broker_error)?;
        if !broker.pending().is_empty() {
            return Err(completion_required());
        }
        self.finish_spot_source(
            broker.source_binding(),
            broker.journal_head().1,
            source,
            expected_digest,
        )
    }

    pub(crate) fn finish_spot_source(
        self,
        broker_binding: &str,
        protocol_head: &str,
        source: &[u8],
        expected_digest: &str,
    ) -> Result<CompletedSession, Error> {
        let cut = self.spot_market.as_ref().ok_or_else(completion_required)?;
        let (initial, terminal) = cut.performance_window()?;
        let original =
            FundingSourceTrace::read(source, expected_digest, broker_binding, |sequence| {
                let index = usize::try_from(sequence.checked_sub(1)?).ok()?;
                cut.inputs.records().get(index).map(|input| input.bar())
            })
            .map_err(broker_error)?;
        if original.protocol_head() != Some(protocol_head)
            || original.drain_at_ns()
                != Some(u64::try_from(terminal).map_err(|_| completion_required())?)
            || original.market_bar_count() != cut.inputs.records().len() as u64
        {
            return Err(completion_required());
        }

        let input_pin = self.binding.record()["input_pin"]
            .as_str()
            .ok_or_else(completion_required)?;
        let order = original
            .application_order()
            .ok_or_else(completion_required)?;
        if !order.matches_run(self.configuration.fingerprint(), input_pin)
            || order.anchors().len() != self.facts.len()
        {
            return Err(completion_required());
        }
        let mut applied_venue = BTreeMap::new();
        for (event, (step, identity, content)) in self.facts.iter().zip(order.anchors()) {
            let input = event.input();
            if input["input_id"] != *identity || onlyalpha_broker::digest(input) != *content {
                return Err(completion_required());
            }
            if !input["broker_record"].is_null() {
                let fact = Fact::decode(&input["broker_record"]).map_err(broker_error)?;
                let applied_at = input["time"].as_u64().ok_or_else(completion_required)?;
                if applied_venue
                    .insert(
                        fact.identity().to_owned(),
                        (&input["broker_record"], applied_at, *step),
                    )
                    .is_some()
                {
                    return Err(completion_required());
                }
            }
        }
        for fact in original.completed_venue_facts() {
            let (identity, record, published_at) = fact.map_err(broker_error)?;
            let (applied, at, step) = applied_venue
                .remove(identity)
                .ok_or_else(completion_required)?;
            if applied != record
                || at < published_at
                || original
                    .publication_step(identity)
                    .is_none_or(|published| step < published)
            {
                return Err(completion_required());
            }
        }
        if !applied_venue.is_empty() {
            return Err(completion_required());
        }
        self.finish_between_with_broker_source(initial, terminal, Some(original.head()))
    }
}

fn completion_required() -> Error {
    error("MEMORY_SPOT_VENUE_COMPLETION_REQUIRED")
}

fn broker_error(error: onlyalpha_broker::Error) -> Error {
    Error(error.to_string())
}
