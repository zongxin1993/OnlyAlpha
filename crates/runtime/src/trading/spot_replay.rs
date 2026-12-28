use super::{
    CompletedSession, Error, RunBinding, RunConfiguration, Session, TradingInput, error,
    fingerprint,
};
use crate::trading::{backtest::SingleInstrumentReplay, spot_owner::SpotMarketCut};
use onlyalpha_broker::{
    Fact, MemoryBroker, MemoryBrokerReplay, Scope, source_recovery::FundingSourceTrace,
};
use onlyalpha_domain::execution_history::record_array_digest;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

const PREFIX_LIMIT: usize = 128 * 1024 * 1024;

/// 绑定原券商身份、容量和原检查点。两个预期摘要均由调用方从已核验的原件提供。
pub struct SpotRecovery<'a> {
    pub broker_binding: &'a Value,
    pub expected_broker_binding: &'a str,
    pub capacity: usize,
    pub checkpoint: &'a Value,
    pub expected_digest: &'a str,
}

struct Step {
    before: u64,
    valuation_rows: u64,
    journal_sequence: u64,
    journal_head: String,
    attempted: Option<TradingInput>,
    fee: Option<Value>,
}

#[derive(Default)]
pub(super) struct Originals {
    source: Option<String>,
    steps: Vec<Step>,
    expanded: usize,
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

    pub(super) fn reserve(&mut self, bytes: usize, market_count: usize) -> Result<(), Error> {
        // 已核实的行情逐条对应冻结输入。失败尝试和其他操作仍使用原前缀预算。
        if self
            .expanded
            .checked_sub(market_count)
            .is_none_or(|n| n >= 1_000_000)
            || self
                .attempted_bytes
                .checked_add(bytes)
                .is_none_or(|bytes| bytes > PREFIX_LIMIT)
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
            self.attempted_bytes += input.encoded_bytes;
        }
        self.expanded += 1;
        // 只有连续成功的分钟估值才共用券商切点。回报、费用、尝试及可见前缀变化均断开。
        let valuation = applied
            && input.record()["op"] == "SPOT_VALUATION"
            && input.record()["payload"]["market_input"]["schema_version"] == 2;
        if valuation
            && let Some(last) = self.steps.last_mut()
            && last.valuation_rows > 0
            && last.before.checked_add(last.valuation_rows) == Some(before)
            && last.journal_sequence == journal_sequence
            && last.journal_head == journal_head
        {
            last.valuation_rows += 1;
            return;
        }
        self.steps.push(Step {
            before,
            valuation_rows: u64::from(valuation),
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
        self.expanded += 1;
        self.steps.push(Step {
            before,
            valuation_rows: 0,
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
        // 全局位置由冻结输入的消费进度给出。Execution 再用该行原件核对页号、摘要与精确字段集。
        let matches_source = if self
            .configuration
            .record()
            .get("minute_input_pin")
            .is_some()
        {
            payload["market_input"]["row"] == self.spot_market_count
        } else {
            payload["market_input"] == original.record()
        };
        if !matches_source {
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
        self.spot_originals
            .reserve(input.encoded_bytes, self.spot_market_count)?;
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
        let mut checkpoint = self.spot_replay_header(broker, market)?;
        if self
            .configuration
            .record()
            .get("minute_input_pin")
            .is_some()
        {
            let cut = market.ok_or_else(|| error("MEMORY_SPOT_MARKET_CUT"))?;
            checkpoint["applied"] = json!({"count":self.facts.len(),
                "sha256":record_array_digest(self.facts.iter().map(|entry| entry.input()))});
            checkpoint["market"] = cut.minute_binding();
        } else {
            checkpoint["applied"] = Value::Array(
                self.facts
                    .iter()
                    .map(|entry| entry.input().clone())
                    .collect(),
            );
            if let Some(cut) = market {
                checkpoint["market"] = cut.record();
            }
        }
        let digest = fingerprint(&checkpoint);
        Ok((checkpoint, digest))
    }

    fn spot_replay_header(
        &self,
        broker: &MemoryBroker,
        market: Option<&SpotMarketCut>,
    ) -> Result<Value, Error> {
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
        let steps = self.spot_originals.steps.iter().map(|step| {
            if step.valuation_rows>0 {
                return json!({"before":step.before,"journal_sequence":step.journal_sequence,
                    "journal_head":step.journal_head,"valuation_rows":step.valuation_rows});
            }
            json!({
            "before":step.before,"journal_sequence":step.journal_sequence,"journal_head":step.journal_head,
            "attempted":step.attempted.as_ref().map(TradingInput::record), "fee":step.fee
        })}).collect::<Vec<_>>();
        let version = if self
            .configuration
            .record()
            .get("minute_input_pin")
            .is_some()
        {
            2
        } else {
            1
        };
        let mut checkpoint = json!({"schema_version":version,"binding":self.binding.fingerprint(),
            "broker_digest":digest,
            "acknowledged":self.acknowledged,"state":fingerprint(&self.state()?),
            "pending":self.reconciling_venue_facts});
        checkpoint["broker"] = journal;
        checkpoint["steps"] = Value::Array(steps);
        Ok(checkpoint)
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
        Self::restore_spot(
            configuration,
            binding,
            SpotRecovery {
                broker_binding,
                expected_broker_binding,
                capacity,
                checkpoint,
                expected_digest,
            },
            None,
        )
    }

    /// 分钟 V2 只接受调用方从冻结原页重建的行情及经济原件，拒绝旧版内嵌行情。
    pub fn restore_minute_spot_prefix(
        configuration: &RunConfiguration,
        binding: &RunBinding,
        recovery: SpotRecovery<'_>,
        replay: &SingleInstrumentReplay,
        terminal_at: i64,
        applied: &Value,
    ) -> Result<(Self, MemoryBroker), Error> {
        Self::restore_spot(
            configuration,
            binding,
            recovery,
            Some((replay, terminal_at, applied)),
        )
    }

    fn restore_spot(
        configuration: &RunConfiguration,
        binding: &RunBinding,
        recovery: SpotRecovery<'_>,
        minute: Option<(&SingleInstrumentReplay, i64, &Value)>,
    ) -> Result<(Self, MemoryBroker), Error> {
        let SpotRecovery {
            broker_binding,
            expected_broker_binding,
            capacity,
            checkpoint,
            expected_digest,
        } = recovery;
        let invalid = || error("MEMORY_SPOT_CHECKPOINT");
        let broker_error = |err: onlyalpha_broker::Error| Error(err.to_string());
        let integer = |v: &Value| v.as_u64().ok_or_else(invalid);
        if configuration.record()["schema_version"] != 4
            || configuration.record().get("minute_input_pin").is_some() != minute.is_some()
            || checkpoint["schema_version"] != (if minute.is_some() { 2 } else { 1 })
            || checkpoint["binding"] != binding.fingerprint()
            || fingerprint(checkpoint) != expected_digest
        {
            return Err(invalid());
        }

        let steps = checkpoint["steps"].as_array().ok_or_else(invalid)?;
        let scope = Scope::decode(&broker_binding["scope"]).map_err(broker_error)?;
        let mut session = Self::new(configuration, binding)?;
        session.finite_scope(&scope).map_err(broker_error)?;
        let (market, applied_count, mut applied): (
            _,
            usize,
            Box<dyn Iterator<Item = Result<Value, Error>> + '_>,
        ) = if let Some((original, terminal, rows)) = minute {
            let cut = SpotMarketCut::new(
                original.panel().snapshot(),
                original.panel().content_digest(),
                terminal,
                original.inputs(),
            );
            if checkpoint["market"] != cut.minute_binding() {
                return Err(invalid());
            }
            let count = usize::try_from(integer(&checkpoint["applied"]["count"])?)
                .map_err(|_| invalid())?;
            let iter = onlyalpha_domain::execution_history::economic_page_rows(rows, count)
                .map_err(|_| invalid())?
                .map(|row| row.map_err(|_| error("MEMORY_SPOT_PAGE")));
            (Some(Arc::new(cut)), count, Box::new(iter))
        } else {
            let rows = checkpoint["applied"].as_array().ok_or_else(invalid)?;
            (
                checkpoint
                    .get("market")
                    .map(SpotMarketCut::from_record)
                    .transpose()?
                    .map(Arc::new),
                rows.len(),
                Box::new(rows.iter().cloned().map(Ok)),
            )
        };
        let bound = 1_000_000usize
            .checked_add(market.as_ref().map_or(0, |cut| cut.inputs.records().len()))
            .ok_or_else(invalid)?;
        if steps.len() > bound || applied_count > bound {
            return Err(invalid());
        }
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
        let mut next_input = || TradingInput::from_record(applied.next().ok_or_else(invalid)??);
        for step in steps {
            let before = integer(&step["before"])?;
            if before < session.sequence() || before > applied_count as u64 {
                return Err(invalid());
            }
            for seq in session.sequence()..before {
                if session.apply(&next_input()?)?.sequence() != seq + 1 {
                    return Err(invalid());
                }
            }
            replay
                .advance_to(
                    integer(&step["journal_sequence"])?,
                    step["journal_head"].as_str().ok_or_else(invalid)?,
                    &session,
                )
                .map_err(broker_error)?;
            if let Some(rows) = step.get("valuation_rows") {
                let count = integer(rows)?;
                let end = before
                    .checked_add(count)
                    .filter(|n| *n <= applied_count as u64)
                    .ok_or_else(invalid)?;
                if minute.is_none() || count == 0 {
                    return Err(invalid());
                }
                let broker = replay.broker().map_err(broker_error)?;
                let cut = market.as_ref().ok_or_else(invalid)?;
                for _ in before..end {
                    let input = next_input()?;
                    if input.record()["op"] != "SPOT_VALUATION" {
                        return Err(invalid());
                    }
                    session.apply_spot_market_input(&input, cut, broker)?;
                }
                continue;
            }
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
            let input = if pending {
                TradingInput::from_record(step["attempted"].clone())?
            } else {
                next_input()?
            };
            let broker = replay.broker().map_err(broker_error)?;
            if input.record()["op"] == "SPOT_VALUATION" {
                if pending || minute.is_some() {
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
        for seq in session.sequence()..applied_count as u64 {
            if session.apply(&next_input()?)?.sequence() != seq + 1 {
                return Err(invalid());
            }
        }
        if applied.next().is_some() || session.facts.len() != applied_count {
            return Err(invalid());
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
        // 行情来自核对过的冻结原页或完整切片。确认重放沿用原切片，再核对
        // 每个应用输入和剩余全部字段，不为等值比较复制整份行情和经济前缀。
        let same_cut = match (&market, &session.spot_market) {
            (None, None) => true,
            (Some(expected), Some(actual)) => Arc::ptr_eq(expected, actual),
            _ => false,
        };
        let header = session.spot_replay_header(&broker, session.spot_market.as_deref())?;
        let header = header.as_object().ok_or_else(invalid)?;
        let mut originals = session.facts.iter().map(|fact| fact.input());
        let same_inputs = if minute.is_some() {
            checkpoint["applied"]
                == json!({"count":applied_count,"sha256":record_array_digest(&mut originals)})
        } else {
            originals.eq(checkpoint["applied"].as_array().ok_or_else(invalid)?.iter())
        };
        if !same_cut
            || !same_inputs
            || checkpoint.as_object().map(|o| o.len())
                != Some(header.len() + 1 + usize::from(market.is_some()))
            || header
                .iter()
                .any(|(key, value)| checkpoint.get(key) != Some(value))
        {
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
        self.check_replay_broker(&broker)?;
        self.finish_spot_source(
            broker.source_binding(),
            broker.journal_head().1,
            source,
            expected_digest,
        )
    }

    fn check_replay_broker(&self, broker: &MemoryBroker) -> Result<(), Error> {
        self.spot_originals.check_source(broker)?;
        broker.verify_replay_intents(self).map_err(broker_error)?;
        if !broker.pending().is_empty() {
            return Err(completion_required());
        }
        Ok(())
    }

    pub(crate) fn finish_spot_source(
        self,
        broker_binding: &str,
        protocol_head: &str,
        source: &[u8],
        expected_digest: &str,
    ) -> Result<CompletedSession, Error> {
        let (initial, terminal, head) =
            self.check_spot_source(broker_binding, protocol_head, source, expected_digest)?;
        self.finish_between_with_broker_source(initial, terminal, Some(&head))
    }

    /// 独立复演后逐行核对已发布经济结果。与完成入口使用同一场所、排空和所有者校验。
    pub fn verify_spot_replay(
        self,
        broker: MemoryBroker,
        source: &[u8],
        expected_digest: &str,
        result: &Value,
        points: &[Value],
        account_checkpoint: &Value,
    ) -> Result<(), Error> {
        self.check_replay_broker(&broker)?;
        let (initial, terminal, head) = self.check_spot_source(
            broker.source_binding(),
            broker.journal_head().1,
            source,
            expected_digest,
        )?;
        drop(broker);
        let (state, binding, facts) = self.into_completion(initial, terminal)?;
        let inputs = facts.iter().map(|f| f.input()).collect::<Vec<_>>();
        if !state.matches_replay(
            &inputs,
            binding.record(),
            initial,
            terminal,
            onlyalpha_execution::ReplayCheck {
                result,
                points,
                checkpoint: Some(account_checkpoint),
            },
            Some(&head),
        )? {
            return Err(error("MEMORY_SPOT_ECONOMIC_REPLAY"));
        }
        Ok(())
    }

    fn check_spot_source(
        &self,
        broker_binding: &str,
        protocol_head: &str,
        source: &[u8],
        expected_digest: &str,
    ) -> Result<(i64, i64, String), Error> {
        let cut = self.spot_market.as_ref().ok_or_else(completion_required)?;
        let (initial, terminal) = cut.performance_window()?;
        let bar_at = |sequence: u64| {
            let index = usize::try_from(sequence.checked_sub(1)?).ok()?;
            cut.inputs.records().get(index).map(|input| input.bar())
        };
        let original = if self
            .configuration
            .record()
            .get("minute_input_pin")
            .is_some()
        {
            FundingSourceTrace::read_minute(source, expected_digest, broker_binding, bar_at)
        } else {
            FundingSourceTrace::read(source, expected_digest, broker_binding, bar_at)
        }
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
            if input["input_id"] != *identity || event.step.input_fingerprint() != content {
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
        Ok((initial, terminal, original.head().to_owned()))
    }
}

fn completion_required() -> Error {
    error("MEMORY_SPOT_VENUE_COMPLETION_REQUIRED")
}

fn broker_error(error: onlyalpha_broker::Error) -> Error {
    Error(error.to_string())
}
