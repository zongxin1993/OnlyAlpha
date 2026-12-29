//! 确定性模拟来源的原输入、经济钟和出生事实校验；不执行场所撮合。
use crate::{
    BrokerCommand, Error, Fact, Scope, digest,
    model::{err, integer},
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

/// 以已核验的 DISPATCHED 原记录摘要、准入时刻和场所结果生成来源步协议凭据。
pub fn source_dispatch_digest(record_hash: &Value, admitted_at: &Value, outcome: &str) -> String {
    let sent = digest(&json!([record_hash, admitted_at]));
    digest(&json!([sent, outcome]))
}

pub fn source_step_digest(
    previous: &str,
    sequence: u64,
    input: &Value,
    facts: u64,
    outputs: &str,
    witness: Option<&str>,
) -> String {
    digest(&json!([
        "SIMULATION_SOURCE_STEP_V1",
        previous,
        sequence,
        input,
        facts,
        outputs,
        witness
    ]))
}

pub fn source_input_time(previous: &BigInt, scope: &Scope, input: &Value) -> Result<BigInt, Error> {
    let row = input.as_array().ok_or_else(|| err("BROKER_SOURCE_INPUT"))?;
    let at = match (row.first().and_then(Value::as_str), row.len()) {
        (Some("CLOCK" | "DRAIN"), 2) => integer(&row[1], false)?,
        (Some("REFERENCE"), 2) if scope.record()["runtime_kind"] == "BACKTEST" => {
            let at = BigInt::from(
                row[1]
                    .as_i64()
                    .ok_or_else(|| err("BROKER_SOURCE_REFERENCE"))?,
            );
            if &at <= previous {
                return Err(err("BROKER_SOURCE_REFERENCE"));
            }
            at
        }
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
            let bar = OnlyBar::from_record(&row[2]).map_err(|_| err("BROKER_SOURCE_BAR"))?;
            if !bar.is_closed() {
                return Err(err("BROKER_SOURCE_BAR"));
            }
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
    Ok(at)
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
    cross_reductions: bool,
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
            cross_reductions: binding["configuration"]["matching"]["type"]
                == "NEXT_BAR_LINEAR_PERPETUAL_CROSS_V1",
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
        if input[0] == "REFERENCE"
            && (!self.cross_reductions || expected_count != 0 || witness.is_some())
        {
            return Err(err("BROKER_SOURCE_REFERENCE"));
        }
        let now = source_input_time(&self.now, &self.scope, input)?;
        let economic_clock = match input[0].as_str() {
            Some("BAR") => {
                let bar = OnlyBar::from_record(&input[2]).map_err(|_| err("BROKER_SOURCE_BAR"))?;
                self.economic_clock
                    .clone()
                    .max(OnlyTimestamp::from_datetime(*bar.ts_event()).to_unix_nanos())
            }
            Some("CLOCK" | "OPEN") => now.clone(),
            // REFERENCE 只允许后续命令使用可见时刻，不能据此证明资金费经济截止。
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
            outputs = source_fact_link(&outputs, &fact, &stream_at);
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
        let actual = source_step_digest(previous, sequence, input, count, &outputs, witness);
        if count != expected_count || actual != expected_hash {
            return Err(err("BROKER_SOURCE_STEP_DIGEST"));
        }
        for (id, fp) in born {
            if self.boundary_trades.insert(id, fp).is_some() {
                return Err(err("BROKER_SOURCE_DUPLICATE_BIRTH"));
            }
        }
        if let Some((boundary, visible)) = &self.boundary {
            let through = &economic_clock - BigInt::from(1);
            if self.closure.is_none()
                && through >= BigInt::from(boundary.through_ns())
                && &visible_at <= visible
            {
                self.closure = Some(
                    json!({"schema_version":1,"source_binding":self.binding,"sequence":sequence,"hash":actual,"visible_at_ns":visible_at.to_string().parse::<onlyalpha_json::Number>().expect("integer spelling"),"clock_ns":economic_clock.to_string().parse::<onlyalpha_json::Number>().expect("integer spelling"),"economic_through_ns":through.to_string().parse::<onlyalpha_json::Number>().expect("integer spelling")}),
                );
            }
        }
        self.sequence = sequence;
        self.head = actual;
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
    prefixes: BTreeMap<BigInt, Value>,
    trades: BTreeMap<String, SourceTrade>,
    observed: BTreeMap<String, BigInt>,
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
    pub(crate) fn uses_cross_reductions(&self) -> bool {
        self.base.cross_reductions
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
        let now = self.base.now.clone();
        let economic = self.base.economic_clock.clone();
        let visible = self.base.visible_at.clone();
        self.prefixes.entry(economic.clone()).or_insert_with(||json!({"schema_version":1,"source_binding":self.base.binding,"sequence":sequence,"hash":self.base.head,"visible_at_ns":visible.to_string().parse::<onlyalpha_json::Number>().expect("validated integer"),"clock_ns":economic.to_string().parse::<onlyalpha_json::Number>().expect("validated integer"),"economic_through_ns":(&economic-BigInt::from(1)).to_string().parse::<onlyalpha_json::Number>().expect("validated integer")}));
        for (index, (fact, _)) in facts.iter().enumerate() {
            if fact.record()["kind"] == "TRADE"
                && self
                    .trades
                    .insert(
                        fact.identity().into(),
                        SourceTrade {
                            born: now.clone(),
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
        let (_, closure) = self
            .prefixes
            .range((
                std::ops::Bound::Excluded(at.clone()),
                std::ops::Bound::Unbounded,
            ))
            .next()
            .ok_or_else(|| err("BROKER_ECONOMIC_PREFIX_UNPROVEN"))?;
        if integer(&closure["visible_at_ns"], false)? > seen {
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
            cross_reductions: self.base.cross_reductions,
            head: self.base.head.clone(),
            sequence: self.base.sequence,
            now: self.base.now.clone(),
            economic_clock: self.base.economic_clock.clone(),
            visible_at: self.base.visible_at.clone(),
            drained: self.base.drained,
            boundary: Some((cutoff.clone(), seen)),
            closure: Some(closure.clone()),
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
    fn reference_step_requires_a_bound_cross_source_and_no_protocol_event() {
        let scope = Scope::decode(&json!({"engine":"engine","runtime":"runtime","gateway":"gateway","account":"account","generation":"a".repeat(64),"runtime_kind":"BACKTEST"})).unwrap();
        let input = json!(["REFERENCE", 17]);
        let accept = |model: &str, witness: Option<&str>| {
            let binding =
                json!({"scope":scope.record(),"configuration":{"matching":{"type":model}}});
            let previous = digest(&binding);
            let mut timeline = SourceTimeline::new(scope.clone(), &binding, &previous).unwrap();
            timeline.accept_step(
                SourceStep {
                    sequence: 1,
                    previous: &previous,
                    input: &input,
                    fact_count: 0,
                    hash: &source_step_digest(&previous, 1, &input, 0, "", witness),
                    protocol_hash: witness,
                },
                &[],
            )
        };
        let cross = "NEXT_BAR_LINEAR_PERPETUAL_CROSS_V1";
        assert!(accept(cross, None).is_ok());
        assert!(accept(cross, Some(&"a".repeat(64))).is_err());
        assert!(accept("NEXT_BAR_LINEAR_PERPETUAL", None).is_err());
        assert!(source_input_time(&17.into(), &scope, &input).is_err());
        assert!(source_input_time(&18.into(), &scope, &input).is_err());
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
