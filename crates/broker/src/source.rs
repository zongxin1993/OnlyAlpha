//! 确定性模拟来源的原输入、经济钟和出生事实校验；不执行场所撮合。
use crate::{
    BrokerCommand, Error, Fact, Scope, digest,
    model::{err, integer, sha},
};
use bigdecimal::num_bigint::BigInt;
use onlyalpha_domain::{
    base::OnlyDomainModel, funding::FundingCutoff, identifiers::OnlyInstrumentId, market::OnlyBar,
    time::OnlyTimestamp, value::OnlyPrice,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "tests/funding_source_prefix.rs"]
mod funding_source_prefix_tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryPhase {
    Discovery,
    Resolve,
}
impl QueryPhase {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Discovery => "DISCOVERY",
            Self::Resolve => "RESOLVE",
        }
    }
    pub fn parse(kind: &str) -> Result<Self, Error> {
        match kind {
            "DISCOVERY" => Ok(Self::Discovery),
            "RESOLVE" => Ok(Self::Resolve),
            _ => Err(err("BROKER_SOURCE_QUERY_PHASE")),
        }
    }
}

/// 来源查询原 occurrence 同时绑定原场所前驱、协议前驱、阶段、结果及全部原事实。
pub fn source_query_id(
    phase: QueryPhase,
    source_head: &str,
    protocol_head: &str,
    d: &crate::Discovery,
) -> String {
    let mut facts = String::new();
    for fact in d.facts() {
        facts = digest(&json!([facts, fact.identity(), fact.fingerprint()]));
    }
    digest(&json!([
        "SIMULATION_QUERY_V2",
        phase.kind(),
        source_head,
        protocol_head,
        d.header(),
        facts
    ]))
}

/// 同一步按实际产生顺序累计原事实，避免将整组输出编码成单个 Broker record。
pub fn source_fact_link(previous: &str, fact: &Fact, stream_at: &Value) -> String {
    digest(&json!([
        previous,
        fact.identity(),
        fact.record(),
        stream_at
    ]))
}

pub fn source_step_digest(
    previous: &str,
    sequence: u64,
    input: &Value,
    facts: u64,
    outputs: &str,
    witness: Option<&str>,
) -> String {
    step_digest(previous, sequence, facts, outputs, witness, |writer| {
        serde_json::to_writer(writer, input)?;
        Ok(())
    })
}

// 原七项数组只切换输入的写法。外部记录必须由本次读取的原文重新生成。
fn step_digest(
    previous: &str,
    sequence: u64,
    facts: u64,
    outputs: &str,
    witness: Option<&str>,
    write_input: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()>,
) -> String {
    onlyalpha_domain::execution_history::stream_digest(|writer| {
        writer.write_all(br#"["SIMULATION_SOURCE_STEP_V1","#)?;
        serde_json::to_writer(&mut *writer, previous)?;
        writer.write_all(b",")?;
        serde_json::to_writer(&mut *writer, &sequence)?;
        writer.write_all(b",")?;
        write_input(writer)?;
        writer.write_all(b",")?;
        serde_json::to_writer(&mut *writer, &facts)?;
        writer.write_all(b",")?;
        serde_json::to_writer(&mut *writer, outputs)?;
        writer.write_all(b",")?;
        serde_json::to_writer(&mut *writer, &witness)?;
        writer.write_all(b"]")
    })
    .expect("validated source step")
}

/// 本机模拟场所正在处理的一根原柱。类型、原文和字节计量由同一次构造绑定。
pub struct SourceBar<'a> {
    bar: &'a OnlyBar,
    input: Value,
    bytes: Vec<u8>,
    fingerprint: String,
}

impl<'a> SourceBar<'a> {
    pub fn new(sequence: u64, bar: &'a OnlyBar) -> Self {
        let input = Value::Array(vec![json!("BAR"), json!(sequence), bar.to_record()]);
        let mut bytes = Vec::with_capacity(1024);
        bytes.extend_from_slice(br#"["BAR","#);
        serde_json::to_writer(&mut bytes, &sequence).expect("bar sequence");
        bytes.push(b',');
        let start = bytes.len();
        serde_json::to_writer(&mut bytes, &input[2]).expect("bar record");
        let fingerprint = sha(&bytes[start..]);
        bytes.push(b']');
        Self {
            bar,
            input,
            bytes,
            fingerprint,
        }
    }

    pub fn bar(&self) -> &OnlyBar {
        self.bar
    }
    pub fn input(&self) -> &Value {
        &self.input
    }
    pub fn encoded_len(&self) -> usize {
        self.bytes.len()
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// 来源序步与原柱序号分开。出生事实按原序绑定，不接收调用方提供的摘要。
    pub fn step<'b>(
        &'b self,
        previous: &'b str,
        sequence: u64,
        facts: &'b [(Fact, Value)],
    ) -> BarStep<'b> {
        let mut outputs = String::new();
        for (fact, at) in facts {
            outputs = source_fact_link(&outputs, fact, at);
        }
        let hash = step_digest(
            previous,
            sequence,
            facts.len() as u64,
            &outputs,
            None,
            |writer| writer.write_all(&self.bytes),
        );
        BarStep {
            bar: self,
            previous,
            sequence,
            facts,
            hash,
        }
    }
}

/// 只借用本次输入和完整出生事实，不能从外部摘要或冷读记录构造。
pub struct BarStep<'a> {
    bar: &'a SourceBar<'a>,
    previous: &'a str,
    sequence: u64,
    facts: &'a [(Fact, Value)],
    hash: String,
}
impl BarStep<'_> {
    pub fn fingerprint(&self) -> &str {
        &self.hash
    }
}

pub fn source_input_time(previous: &BigInt, scope: &Scope, input: &Value) -> Result<BigInt, Error> {
    input_clocks(previous, scope, input, None).map(|(visible, _)| visible)
}

fn input_clocks(
    previous: &BigInt,
    scope: &Scope,
    input: &Value,
    local: Option<&OnlyBar>,
) -> Result<(BigInt, Option<BigInt>), Error> {
    let mut event = None;
    let row = input.as_array().ok_or_else(|| err("BROKER_SOURCE_INPUT"))?;
    let at = match (row.first().and_then(Value::as_str), row.len()) {
        (Some("CLOCK" | "DRAIN"), 2) => integer(&row[1], false)?,
        (Some("OPEN"), 5) => {
            let invalid = || err("BROKER_SOURCE_OPEN");
            if scope.record()["runtime_kind"] != "BACKTEST"
                || row[1].as_u64().is_none_or(|n| n == 0)
            {
                return Err(invalid());
            }
            let instrument = OnlyInstrumentId::from_record(&row[3]).map_err(|_| invalid())?;
            let price = OnlyPrice::from_record(&row[4]).map_err(|_| invalid())?;
            if instrument.to_record() != row[3]
                || price.to_record() != row[4]
                || price.value().is_zero()
                || price.value().is_negative()
            {
                return Err(invalid());
            }
            row[2]
                .as_i64()
                .filter(|at| *at >= 0)
                .ok_or_else(invalid)?
                .into()
        }
        (Some("BAR"), 3) => {
            if row[1].as_u64().is_none_or(|n| n == 0) {
                return Err(err("BROKER_SOURCE_BAR"));
            }
            let decoded;
            let bar = if let Some(bar) = local {
                bar
            } else {
                decoded = OnlyBar::from_record(&row[2]).map_err(|_| err("BROKER_SOURCE_BAR"))?;
                &decoded
            };
            if !bar.is_closed() {
                return Err(err("BROKER_SOURCE_BAR"));
            }
            event = Some(OnlyTimestamp::from_datetime(*bar.ts_event()).to_unix_nanos());
            OnlyTimestamp::from_datetime(*bar.ts_init()).to_unix_nanos()
        }
        (Some("COMMAND" | "NOT_READY"), 2) => {
            if BrokerCommand::decode(&row[1])?.scope() != scope {
                return Err(err("BROKER_SOURCE_SCOPE"));
            }
            previous.clone()
        }
        (Some("PUBLISHED"), 3) => {
            crate::model::id(&row[1])?;
            crate::model::fp(&row[2])?;
            previous.clone()
        }
        _ => return Err(err("BROKER_SOURCE_INPUT")),
    };
    if &at < previous {
        return Err(err("BROKER_SOURCE_TIME_REGRESSION"));
    }
    Ok((at, event))
}

pub fn check_admission_clock(
    scope: &Scope,
    latest_clock_input: &Value,
    admitted: &Value,
) -> Result<(), Error> {
    let now = source_input_time(&0.into(), scope, latest_clock_input)?;
    if now < integer(admitted, false)? {
        return Err(err("BROKER_SOURCE_CLOCK_BEFORE_ADMISSION"));
    }
    Ok(())
}
/// 连续来源步的纯校验数据。正式执行由持有原 Run 的 Runtime 重新读取原件确认。
pub struct SourceStep<'a> {
    pub sequence: u64,
    pub previous: &'a str,
    pub input: &'a Value,
    pub fact_count: u64,
    pub hash: &'a str,
    pub protocol_hash: Option<&'a str>,
}
pub struct SourceHistory {
    scope: Scope,
    binding: String,
    head: String,
    sequence: u64,
    now: BigInt,
    economic_clock: BigInt,
    visible_at: BigInt,
    drained: bool,
    boundary: Option<(FundingCutoff, BigInt)>,
    closure: Option<Value>,
    boundary_trades: BTreeMap<String, String>,
    first_observations: std::collections::BTreeSet<String>,
    observation_after_visibility: bool,
}

fn source_closure(
    binding: &str,
    sequence: u64,
    hash: &str,
    visible: &BigInt,
    clock: &BigInt,
) -> Value {
    let number = |v: &BigInt| {
        v.to_string()
            .parse::<onlyalpha_json::Number>()
            .expect("validated integer")
    };
    json!({
        "schema_version": 1, "source_binding": binding, "sequence": sequence, "hash": hash,
        "visible_at_ns": number(visible), "clock_ns": number(clock),
        "economic_through_ns": number(&(clock - BigInt::from(1))),
    })
}

impl SourceHistory {
    pub fn new(
        scope: Scope,
        binding: &Value,
        expected: &str,
        boundary: Option<(u64, u64)>,
    ) -> Result<Self, Error> {
        let actual = digest(binding);
        if actual != expected
            || binding["scope"] != scope.record()
            || scope.record()["runtime_kind"] != "BACKTEST"
        {
            return Err(err("BROKER_SOURCE_GENESIS"));
        }
        Ok(Self {
            scope,
            binding: actual.clone(),
            head: actual,
            sequence: 0,
            now: 0.into(),
            economic_clock: 0.into(),
            visible_at: 0.into(),
            drained: false,
            boundary: boundary
                .map(|(at, visible)| (FundingCutoff::inclusive_simulation(at), visible.into())),
            closure: None,
            boundary_trades: BTreeMap::new(),
            first_observations: Default::default(),
            observation_after_visibility: false,
        })
    }

    pub fn check_admission(&self, admitted: &Value) -> Result<(), Error> {
        if self.now < integer(admitted, false)? {
            return Err(err("BROKER_SOURCE_CLOCK_BEFORE_ADMISSION"));
        }
        Ok(())
    }
    pub fn accept_step<I>(&mut self, step: SourceStep<'_>, facts: I) -> Result<(), Error>
    where
        I: IntoIterator<Item = Result<(Fact, Value), Error>>,
    {
        self.accept(step, facts, None)
    }

    fn accept<I>(
        &mut self,
        step: SourceStep<'_>,
        facts: I,
        local: Option<&OnlyBar>,
    ) -> Result<(), Error>
    where
        I: IntoIterator<Item = Result<(Fact, Value), Error>>,
    {
        let SourceStep {
            sequence,
            previous,
            input,
            fact_count: expected_count,
            hash: expected_hash,
            protocol_hash: witness,
        } = step;
        if self.sequence.checked_add(1) != Some(sequence) || previous != self.head {
            return Err(err("BROKER_SOURCE_PREDECESSOR"));
        }
        if self.drained && input[0] != "PUBLISHED" {
            return Err(err("BROKER_SOURCE_AFTER_DRAIN"));
        }
        let (now, event) = input_clocks(&self.now, &self.scope, input, local)?;
        let economic_clock = match input[0].as_str() {
            Some("BAR") => self
                .economic_clock
                .clone()
                .max(event.ok_or_else(|| err("BROKER_SOURCE_BAR"))?),
            Some("CLOCK" | "OPEN") => now.clone(),
            _ => self.economic_clock.clone(),
        };
        let visible_at = now.clone();
        let mut outputs = String::new();
        let mut count = 0u64;
        let mut born = Vec::new();
        for found in facts {
            let (fact, stream_at) = found?;
            let raw = fact.record();
            if fact.scope() != self.scope
                || integer(&raw["ts_event"], false)? != now
                || integer(&stream_at, false)? < now
            {
                return Err(err("BROKER_SOURCE_BIRTH"));
            }
            count = count
                .checked_add(1)
                .ok_or_else(|| err("BROKER_SOURCE_COUNT"))?;
            if local.is_none() {
                outputs = source_fact_link(&outputs, &fact, &stream_at);
            }
            if raw["kind"] == "TRADE"
                && let Some((cutoff, _)) = &self.boundary
            {
                let fp = digest(&raw);
                if cutoff
                    .includes(
                        raw["ts_event"]
                            .as_u64()
                            .ok_or_else(|| err("BROKER_SOURCE_BIRTH"))?,
                        &fp,
                    )
                    .map_err(|_| err("FUNDING_CUTOFF_ORDER_UNPROVEN"))?
                {
                    born.push((fact.identity().to_owned(), fp));
                }
            }
        }
        if count != expected_count
            || (local.is_none()
                && source_step_digest(previous, sequence, input, count, &outputs, witness)
                    != expected_hash)
        {
            return Err(err("BROKER_SOURCE_STEP_DIGEST"));
        }
        for (id, fp) in born {
            if self.boundary_trades.insert(id, fp).is_some() {
                return Err(err("BROKER_SOURCE_DUPLICATE_BIRTH"));
            }
        }
        if let Some((boundary, visible)) = &self.boundary
            && self.closure.is_none()
            && economic_clock > BigInt::from(boundary.through_ns())
            && &visible_at <= visible
        {
            self.closure = Some(source_closure(
                &self.binding,
                sequence,
                expected_hash,
                &visible_at,
                &economic_clock,
            ));
        }
        self.sequence = sequence;
        self.head = expected_hash.to_owned();
        self.now = now;
        self.economic_clock = economic_clock;
        self.visible_at = visible_at;
        self.drained |= input[0] == "DRAIN";
        Ok(())
    }
    pub fn observe(&mut self, fact: &Fact) -> Result<(), Error> {
        if let Some(original) = self.boundary_trades.get(fact.identity()) {
            if *original != digest(&fact.record()) {
                return Err(err("BROKER_SOURCE_ORIGINAL_FACT_REQUIRED"));
            }
            if self.first_observations.insert(fact.identity().into())
                && self
                    .boundary
                    .as_ref()
                    .is_some_and(|(_, visible)| self.visible_at > *visible)
            {
                self.observation_after_visibility = true;
            }
        }
        Ok(())
    }
    pub fn funding_closure(
        &self,
        binding: &str,
        boundary: u64,
        visible: u64,
    ) -> Result<(&Value, &BTreeMap<String, String>), Error> {
        self.funding_closure_at(
            binding,
            &FundingCutoff::inclusive_simulation(boundary),
            visible,
        )
    }

    pub fn funding_closure_at(
        &self,
        binding: &str,
        cutoff: &FundingCutoff,
        visible: u64,
    ) -> Result<(&Value, &BTreeMap<String, String>), Error> {
        if binding != self.binding
            || self
                .boundary
                .as_ref()
                .is_none_or(|(bound, seen)| bound != cutoff || *seen != BigInt::from(visible))
        {
            return Err(err("BROKER_SOURCE_BOUNDARY"));
        }
        if self.observation_after_visibility {
            return Err(err("BROKER_SOURCE_OBSERVATION_NOT_VISIBLE"));
        }
        Ok((
            self.closure
                .as_ref()
                .ok_or_else(|| err("BROKER_ECONOMIC_PREFIX_UNPROVEN"))?,
            &self.boundary_trades,
        ))
    }

    pub(crate) fn require_funding_observations(&self) -> Result<(), Error> {
        if self.first_observations.len() != self.boundary_trades.len() {
            return Err(err("BROKER_SOURCE_OBSERVATION_MISSING"));
        }
        Ok(())
    }
}

/// Incremental finite source owner. Keeps compact economic frontier/birth indexes,
/// never replays a caller's SQL/Journal rows to issue a funding view.
pub struct SourceTimeline {
    base: SourceHistory,
    prefixes: BTreeMap<BigInt, SourcePrefix>,
    trades: BTreeMap<String, SourceTrade>,
    observed: BTreeMap<String, BigInt>,
}

struct SourcePrefix {
    sequence: u64,
    hash: String,
    visible_at: BigInt,
}

struct SourceTrade {
    born: BigInt,
    digest: String,
    occurrence: (u64, usize),
}
impl SourceTimeline {
    pub fn new(scope: Scope, binding: &Value, expected: &str) -> Result<Self, Error> {
        Ok(Self {
            base: SourceHistory::new(scope, binding, expected, None)?,
            prefixes: BTreeMap::new(),
            trades: BTreeMap::new(),
            observed: BTreeMap::new(),
        })
    }
    pub fn head(&self) -> &str {
        &self.base.head
    }
    pub fn sequence(&self) -> u64 {
        self.base.sequence
    }
    pub fn accept_step(
        &mut self,
        step: SourceStep<'_>,
        facts: &[(Fact, Value)],
    ) -> Result<(), Error> {
        let sequence = step.sequence;
        self.base.accept_step(step, facts.iter().cloned().map(Ok))?;
        self.record_prefix(sequence, facts)
    }

    /// 模拟器只可提交本库从本次原柱、前驱和出生事实生成的不可变来源步。
    pub fn accept_bar(&mut self, sealed: BarStep<'_>) -> Result<(), Error> {
        let step = SourceStep {
            sequence: sealed.sequence,
            previous: sealed.previous,
            input: sealed.bar.input(),
            fact_count: sealed.facts.len() as u64,
            hash: sealed.fingerprint(),
            protocol_hash: None,
        };
        self.base.accept(
            step,
            sealed.facts.iter().cloned().map(Ok),
            Some(sealed.bar.bar()),
        )?;
        self.record_prefix(sealed.sequence, sealed.facts)
    }

    fn record_prefix(&mut self, sequence: u64, facts: &[(Fact, Value)]) -> Result<(), Error> {
        self.prefixes
            .entry(self.base.economic_clock.clone())
            .or_insert_with(|| SourcePrefix {
                sequence,
                hash: self.base.head.clone(),
                visible_at: self.base.visible_at.clone(),
            });
        for (index, (fact, _)) in facts.iter().enumerate() {
            if fact.record()["kind"] == "TRADE"
                && self
                    .trades
                    .insert(
                        fact.identity().into(),
                        SourceTrade {
                            born: self.base.now.clone(),
                            digest: digest(&fact.record()),
                            occurrence: (sequence, index),
                        },
                    )
                    .is_some()
            {
                return Err(err("BROKER_SOURCE_DUPLICATE_BIRTH"));
            }
        }
        Ok(())
    }
    pub fn observe(&mut self, fact: &Fact) -> Result<(), Error> {
        if let Some(original) = self.trades.get(fact.identity()) {
            if original.digest != digest(&fact.record()) {
                return Err(err("BROKER_SOURCE_ORIGINAL_FACT_REQUIRED"));
            }
            self.observed
                .entry(fact.identity().into())
                .or_insert_with(|| self.base.visible_at.clone());
        }
        Ok(())
    }
    pub(crate) fn visible_at_ns(&self) -> Result<u64, Error> {
        u64::try_from(&self.base.visible_at).map_err(|_| err("BROKER_SOURCE_OBSERVATION_TIME"))
    }
    /// Original closed prefix and visibility are derived from actual accepted
    /// source steps and first observations, not a caller-supplied complete flag.
    pub fn funding_history(&self, boundary: u64, visible: u64) -> Result<SourceHistory, Error> {
        self.funding_history_at(&FundingCutoff::inclusive_simulation(boundary), visible)
    }

    pub fn funding_history_at(
        &self,
        cutoff: &FundingCutoff,
        visible: u64,
    ) -> Result<SourceHistory, Error> {
        let at = BigInt::from(cutoff.through_ns());
        let seen = BigInt::from(visible);
        let (economic, prefix) = self
            .prefixes
            .range((
                std::ops::Bound::Excluded(at.clone()),
                std::ops::Bound::Unbounded,
            ))
            .next()
            .ok_or_else(|| err("BROKER_ECONOMIC_PREFIX_UNPROVEN"))?;
        if prefix.visible_at > seen {
            return Err(err("BROKER_ECONOMIC_PREFIX_UNPROVEN"));
        }
        let mut trades = BTreeMap::new();
        let mut observations = std::collections::BTreeSet::new();
        let mut late = false;
        let mut same_millisecond = Vec::new();
        for (id, trade) in &self.trades {
            if trade.born > at {
                continue;
            }
            let born = u64::try_from(&trade.born).map_err(|_| err("BROKER_SOURCE_BIRTH"))?;
            if cutoff.requires_same_millisecond_order(born) {
                same_millisecond.push((trade.occurrence, trade.digest.as_str()));
            }
            if cutoff
                .includes(born, &trade.digest)
                .map_err(|e| err(&e.to_string()))?
            {
                trades.insert(id.clone(), trade.digest.clone());
                if let Some(when) = self.observed.get(id) {
                    observations.insert(id.clone());
                    late |= when > &seen;
                }
            }
        }
        same_millisecond.sort_unstable_by_key(|(occurrence, _)| *occurrence);
        cutoff
            .validate_same_millisecond_order(same_millisecond.into_iter().map(|(_, digest)| digest))
            .map_err(|e| err(&e.to_string()))?;
        Ok(SourceHistory {
            scope: self.base.scope.clone(),
            binding: self.base.binding.clone(),
            head: self.base.head.clone(),
            sequence: self.base.sequence,
            now: self.base.now.clone(),
            economic_clock: self.base.economic_clock.clone(),
            visible_at: self.base.visible_at.clone(),
            drained: self.base.drained,
            boundary: Some((cutoff.clone(), seen)),
            closure: Some(source_closure(
                &self.base.binding,
                prefix.sequence,
                &prefix.hash,
                &prefix.visible_at,
                economic,
            )),
            boundary_trades: trades,
            first_observations: observations,
            observation_after_visibility: late,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_source_step_matches_original_array_encoding() {
        let input = json!(["BAR", 73, {"symbol":"现货", "price":"12.00", "raw":"\n\""}]);
        for witness in [None, Some("origin")] {
            let old = json!([
                "SIMULATION_SOURCE_STEP_V1",
                "prev",
                73,
                input,
                0,
                "",
                witness
            ]);
            assert_eq!(
                source_step_digest("prev", 73, &input, 0, "", witness),
                digest(&old)
            );
        }
    }

    #[test]
    fn open_clock_accepts_only_backtest_opening_evidence() {
        let scope = |kind: &str| {
            Scope::decode(&json!({"engine":"engine","runtime":"runtime","gateway":"gateway","account":"account","generation":"a".repeat(64),"runtime_kind":kind})).unwrap()
        };
        let instrument = json!({"schema_version":1,"symbol":{"schema_version":1,"value":"A"},"venue":{"schema_version":1,"value":"X"}});
        let price = json!({"schema_version":1,"value":"10.00","precision":2});
        let open = json!(["OPEN", 1, 17, instrument, price]);
        let backtest = scope("BACKTEST");
        assert_eq!(
            source_input_time(&17.into(), &backtest, &open).unwrap(),
            17.into()
        );
        assert!(source_input_time(&18.into(), &backtest, &open).is_err());
        for kind in ["SIM", "LIVE"] {
            assert!(source_input_time(&0.into(), &scope(kind), &open).is_err());
        }
        for (index, invalid) in [
            (1, json!(0)),
            (2, json!(-1)),
            (3, Value::Null),
            (4, json!({"schema_version":1,"value":"0.00","precision":2})),
            (4, json!({"schema_version":1,"value":"-1.00","precision":2})),
        ] {
            let mut changed = open.clone();
            changed[index] = invalid;
            assert!(source_input_time(&0.into(), &backtest, &changed).is_err());
        }
    }
}
