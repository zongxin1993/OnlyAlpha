//! 已冻结的线性永续条款与原始外部事实在同一 Execution 事务中消费。
use crate::{Components, model::*, perpetual_fees::Fees};
use bigdecimal::{BigDecimal, RoundingMode, Zero};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    execution::OnlyOrderSnapshot,
    funding::{FundingCutoff, FundingReplay, FundingSchedule, FundingTiming, nominal_funding_slot},
    identifiers::OnlyInstrumentId,
    market::{OnlyFundingRateFact, OnlyReferencePriceFact},
    market_rules::OnlyStaticLimitRules,
    market_source::{ReferenceObservationError, funding_mark_matches},
    time::{OnlyTimestamp, OnlyUtcDateTime},
    trading::OnlyReferencePriceKind,
};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(crate) fn cause(input: &Value) -> String {
    input
        .get("original_input_digest")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| hash(input))
}
fn expanded(input: &Value, payload: Value) -> Value {
    let mut next = input.clone();
    next["original_input_digest"] = json!(hash(input));
    next["payload"] = payload;
    next
}
fn shape(v: &Value, version: u64, keys: &[&str]) -> Result<(), Error> {
    if v["schema_version"] != version {
        return Err(err("EXECUTION_PERPETUAL_SCHEMA"));
    }
    let mut copy = v.clone();
    copy["schema_version"] = json!(1);
    row(&copy, keys)?;
    Ok(())
}
fn fields(v: &Value, keys: &[&str]) -> Result<(), Error> {
    if v.as_object()
        .is_none_or(|m| m.len() != keys.len() || keys.iter().any(|k| !m.contains_key(*k)))
    {
        return Err(err("EXECUTION_PERPETUAL_FIELDS"));
    }
    Ok(())
}
fn curve(s: &Value, n: &BigDecimal) -> Result<(BigDecimal, BigDecimal), Error> {
    let a = nonnegative(&s["initial_slope"])? * n + dec(&s["initial_intercept"])?;
    let m = nonnegative(&s["maintenance_slope"])? * n + dec(&s["maintenance_intercept"])?;
    if a < m || m < BigDecimal::zero() {
        return Err(err("EXECUTION_MARGIN_CURVE"));
    }
    Ok((a, m))
}
pub(crate) struct PerpetualMarket {
    // 与编译规则同属本份不可变配置。只复用已核验原件，不复用任何时点的选取结果。
    cut: Arc<crate::MarketSourceCut>,
    rules: OnlyStaticLimitRules,
    compiled_at: OnlyUtcDateTime,
    ordinary_marks: BTreeSet<String>,
    // A revision keeps its original occurrence's place relative to funding MARKs.
    ordinary_mark_origins: BTreeMap<String, Arc<OnlyReferencePriceFact>>,
    pub(crate) required_references: BTreeMap<String, u64>,
}

// 分钟模型已逐行证明每分钟只有一个普通 MARK。仅在有限工作态标记实际应用的行，
// 允许跳过尚未交付的行。原始输入与冻结来源仍是完整正文的归属。
#[derive(Clone)]
pub(crate) struct MinuteMarks {
    start: u64,
    count: usize,
    through: usize,
    bits: Vec<u64>,
}

// 仅随当前工作态的原件凭据交付。应用前必须核对同一所有者、前缀和输入摘要。
pub(crate) enum CheckedReference {
    Index,
    DuplicateMark,
    Mark { at: OnlyUtcDateTime, advances: bool },
}

impl MinuteMarks {
    fn index(&self, at: u64) -> Result<usize, Error> {
        const MINUTE: u64 = 60_000_000_000;
        at.checked_sub(self.start)
            .filter(|n| n.is_multiple_of(MINUTE))
            .and_then(|n| usize::try_from(n / MINUTE).ok())
            .and_then(|n| n.checked_sub(1))
            .filter(|row| *row < self.count)
            .ok_or_else(|| err("EXECUTION_MARK_SCOPE"))
    }

    fn contains(&self, index: usize) -> bool {
        self.bits[index / 64] & (1 << (index % 64)) != 0
    }
}

impl Components {
    pub(crate) fn enable_minute_marks(&mut self) -> Result<(), Error> {
        if let Some(rows) = self
            .perpetual_market
            .as_ref()
            .and_then(|m| m.cut.minute_reference_count())
        {
            let count = rows / 2;
            self.minute_marks = Some(Arc::new(MinuteMarks {
                start: uint(&self.config["perpetual"]["funding_replay"]["sample_start_ns"])?,
                count,
                through: 0,
                bits: vec![0; count.div_ceil(64)],
            }));
        }
        Ok(())
    }

    pub(crate) fn expand_minute_marks(&self, state: &mut Value) -> Result<(), Error> {
        let Some(applied) = &self.minute_marks else {
            return Ok(());
        };
        let pages = &self.config["perpetual"]["source_rows"];
        let count = boundary(usize::try_from(uint(&pages["count"])?))?;
        let invalid = |_| err("EXECUTION_SOURCE_CUT");
        let rows = onlyalpha_domain::execution_history::economic_page_range(
            pages,
            count,
            0..applied.through,
        )
        .map_err(invalid)?;
        for (index, row) in rows.enumerate() {
            let mut row = row.map_err(invalid)?;
            if applied.contains(index) {
                let fact = row["facts"][0].take();
                let key = id(&fact["fact_id"])?.to_owned();
                state["perpetual"]["marks"][key] = fact;
            }
        }
        Ok(())
    }
}

impl PerpetualMarket {
    fn mark_origin<'a>(&'a self, mark: &'a OnlyReferencePriceFact) -> &'a OnlyReferencePriceFact {
        self.ordinary_mark_origins
            .get(mark.fact_id())
            .map_or(mark, Arc::as_ref)
    }

    fn mark_order(
        &self,
        left: &OnlyReferencePriceFact,
        right: &OnlyReferencePriceFact,
    ) -> Ordering {
        self.mark_origin(left)
            .stable_order()
            .cmp(&self.mark_origin(right).stable_order())
            .then_with(|| left.revision().cmp(right.revision()))
    }

    fn mark_advances_current(
        &self,
        mark: &OnlyReferencePriceFact,
        previous: &OnlyReferencePriceFact,
    ) -> Result<bool, Error> {
        let origin = self.mark_origin(mark);
        let prior_origin = self.mark_origin(previous);
        let revised = origin.fact_id() != mark.fact_id();
        let ordinary = if self.cut.minute_reference_count().is_some() {
            self.cut.funding_timing(mark.fact_id()).is_none()
        } else {
            self.ordinary_marks.contains(mark.fact_id())
        };
        if (ordinary && mark.ts_event() < previous.ts_event())
            || (revised && origin.stable_order() < prior_origin.stable_order())
        {
            return Ok(false);
        }
        // Preserve the original source-occurrence conflict check outside an ordinary revision.
        if (!revised
            && prior_origin.fact_id() == previous.fact_id()
            && mark.ts_event() == previous.ts_event()
            && mark.source_sequence() == previous.source_sequence()
            && mark.revision() == previous.revision())
            || self.mark_order(mark, previous) != Ordering::Greater
        {
            return Err(err("EXECUTION_MARK_STALE"));
        }
        Ok(true)
    }
}

fn verified_limit_rules(
    t: &Value,
    cut: Arc<crate::MarketSourceCut>,
) -> Result<PerpetualMarket, Error> {
    let raw = t["compiled_policy_json"]
        .as_str()
        .ok_or_else(|| err("EXECUTION_LIMIT_RULE_IDENTITY"))?;
    let policy = OnlyStaticLimitRules::read_compiled_policy(raw, text(&t["policy_fingerprint"])?)?;
    if !policy.continuous_utc_calendar {
        return Err(err("EXECUTION_PERPETUAL_CALENDAR"));
    }
    let rules = policy.rules;
    let actual = onlyalpha_domain::market_rules::OnlyStaticLimitRules::normalize_economics(
        json!({"instrument":t["instrument"],"market_product":t["market_product"],"contract_type":t["contract_type"],"position_mode":t["position_mode"],"margin_mode":t["margin_mode"],"settlement_currency":t["currency"]["code"],"multiplier":t["multiplier"],"margin_segments":t["margin_segments"],"funding_schedule":t["funding_schedule"]}),
    )?;
    if policy.economics != actual {
        return Err(err("EXECUTION_MARKET_ECONOMICS"));
    }
    if rules.to_record() != t["limit_rules"]
        || rules.content_fingerprint() != text(&t["limit_rules_fingerprint"])?
    {
        return Err(err("EXECUTION_LIMIT_RULE_IDENTITY"));
    }
    Ok(PerpetualMarket {
        cut,
        rules,
        compiled_at: policy.compiled_at,
        ordinary_marks: BTreeSet::new(),
        ordinary_mark_origins: BTreeMap::new(),
        required_references: BTreeMap::new(),
    })
}
pub(crate) fn validate_config(cfg: &Value) -> Result<PerpetualMarket, Error> {
    let t = &cfg["perpetual"];
    let mut required = vec![
        "instrument",
        "account",
        "cluster",
        "data_version",
        "source",
        "market_binding",
        "market_product",
        "policy_fingerprint",
        "limit_rules",
        "limit_rules_fingerprint",
        "compiled_policy_json",
        "source_cut_sha256",
        "execution_source_binding",
        "source_rows",
        "position_mode",
        "margin_mode",
        "contract_type",
        "multiplier",
        "currency",
        "margin_segments",
        "funding_schedule",
        "fee_catalog",
    ];
    if t.get("funding_replay").is_some() {
        required.push("funding_replay");
    }
    row(t, &required)?;
    let cluster = id(&t["cluster"])?;
    if t["account"] != cfg["account"]
        || t["currency"] != cfg["currency"]
        || t["contract_type"] != "LINEAR"
        || t["position_mode"] != "NETTING"
        || t["margin_mode"] != "CROSS"
        || cfg["instruments"].as_array().is_none_or(|a| a.len() != 1)
        || cfg["profiles"].as_object().is_none_or(|a| a.len() != 1)
        || cfg["profiles"][cluster]["instruments"] != json!([t["instrument"]])
        || cfg["instruments"][0]["id"] != t["instrument"]
        || cfg["instruments"][0]["multiplier"] != t["multiplier"]
        || nonnegative(&t["multiplier"])?.is_zero()
    {
        return Err(err("EXECUTION_PERPETUAL_CONFIGURATION"));
    }
    for key in ["data_version", "source", "market_product"] {
        text(&t[key])?;
    }
    for key in [
        "market_binding",
        "policy_fingerprint",
        "source_cut_sha256",
        "execution_source_binding",
    ] {
        fp(&t[key])?;
    }
    let replay = t
        .get("funding_replay")
        .map(FundingReplay::from_record)
        .transpose()?;
    let cut = if cfg.get("minute_input_pin").is_some() {
        crate::MarketSourceCut::read_minute_pages(
            &t["source_rows"],
            text(&t["source_cut_sha256"])?,
            replay
                .as_ref()
                .ok_or_else(|| err("EXECUTION_FUNDING_REPLAY_REQUIRED"))?,
            |raw, fact| {
                id(&raw["fact_id"])?;
                bound_decimal_leaves(raw)?;
                check_reference_scope(cfg, raw, fact, text(&raw["kind"])?)
            },
        )?
    } else {
        funding_source_cut(cfg)?
    };
    let mut market = verified_limit_rules(t, Arc::new(cut))?;
    if market.cut.minute_reference_count().is_none() {
        let references = market
            .cut
            .reference_observations(
                text(&t["instrument"])?,
                text(&t["source"])?,
                text(&t["data_version"])?,
            )
            .map_err(|error| match error {
                ReferenceObservationError::Scope(OnlyReferencePriceKind::Mark) => {
                    err("EXECUTION_MARK_SCOPE")
                }
                ReferenceObservationError::Scope(_) => err("EXECUTION_INDEX_SCOPE"),
                ReferenceObservationError::Revision => err("EXECUTION_REFERENCE_REVISION"),
            })?;
        for reference in references {
            if reference.legacy_funding_mark {
                continue;
            }
            let identity = id(&reference.record["fact_id"])?;
            market
                .required_references
                .insert(identity.into(), nanos(*reference.fact.ts_init())?);
            if reference.original.is_some() {
                bound_decimal_leaves(reference.record)?;
            }
            if *reference.fact.kind() == OnlyReferencePriceKind::Mark {
                market.ordinary_marks.insert(identity.into());
                if let Some(original) = reference.original {
                    market
                        .ordinary_mark_origins
                        .insert(identity.into(), original);
                }
            }
        }
        let rows = t["source_rows"].as_array().expect("validated source cut");
        if replay.is_none() && rows.iter().any(|row| row.get("funding_timing").is_some()) {
            return Err(err("EXECUTION_FUNDING_REPLAY_REQUIRED"));
        }
        if replay.is_some()
            && rows.iter().any(|row| {
                row.get("funding_timing").is_none()
                    && row["facts"]
                        .as_array()
                        .expect("validated source facts")
                        .iter()
                        .any(|fact| fact.get("funding_time").is_some())
            })
        {
            return Err(err("EXECUTION_FUNDING_TIMING_REQUIRED"));
        }
    }
    let rules = &market.rules;
    if rules.binding() != text(&t["market_binding"])?
        || rules.policy() != text(&t["policy_fingerprint"])?
        || rules.instrument_id().to_string() != t["instrument"].as_str().unwrap_or("")
        || rules
            .multiplier()
            .to_string()
            .parse::<BigDecimal>()
            .map_err(|_| err("EXECUTION_LIMIT_RULE_SCOPE"))?
            != nonnegative(&t["multiplier"])?
    {
        return Err(err("EXECUTION_LIMIT_RULE_SCOPE"));
    }
    let schedule = &t["funding_schedule"];
    fields(
        schedule,
        &[
            "interval_seconds",
            "boundary_offset_seconds",
            "valuation_price_kind",
            "provider_semantic_version",
        ],
    )?;
    FundingSchedule::from_record(schedule)?;
    text(&schedule["provider_semantic_version"])?;
    let segments = t["margin_segments"]
        .as_array()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| err("EXECUTION_MARGIN_SEGMENTS"))?;
    let mut lower = BigDecimal::zero();
    let mut previous = None;
    for (i, s) in segments.iter().enumerate() {
        fields(
            s,
            &[
                "lower_bound",
                "upper_bound",
                "initial_slope",
                "initial_intercept",
                "maintenance_slope",
                "maintenance_intercept",
            ],
        )?;
        let here = curve(s, &lower)?;
        if i == 0 && (!here.0.is_zero() || !here.1.is_zero()) {
            return Err(err("EXECUTION_MARGIN_ORIGIN"));
        }
        if dec(&s["lower_bound"])? != lower || previous.as_ref().is_some_and(|v| v != &here) {
            return Err(err("EXECUTION_MARGIN_SEGMENT_CONTINUITY"));
        }
        if nonnegative(&s["initial_slope"])? < nonnegative(&s["maintenance_slope"])? {
            return Err(err("EXECUTION_MARGIN_INCREMENT_DOMAIN"));
        }
        if s["upper_bound"].is_null() {
            if i + 1 != segments.len() {
                return Err(err("EXECUTION_MARGIN_SEGMENT_DOMAIN"));
            }
        } else {
            let upper = dec(&s["upper_bound"])?;
            if upper <= lower {
                return Err(err("EXECUTION_MARGIN_SEGMENT_DOMAIN"));
            }
            previous = Some(curve(s, &upper)?);
            lower = upper;
        }
    }
    boundary(onlyalpha_fee::Catalog::new(t["fee_catalog"].clone()))?;
    if t["fee_catalog"]["broker_contract"]["account"] != cfg["account"] {
        return Err(err("EXECUTION_FEE_ACCOUNT"));
    }
    Ok(market)
}
pub(crate) fn nanos(d: OnlyUtcDateTime) -> Result<u64, Error> {
    u64::try_from(OnlyTimestamp::from_datetime(d).unix_nanos())
        .map_err(|_| err("EXECUTION_PERPETUAL_TIME"))
}

pub(crate) fn uses_explicit_funding_timing(configuration: &Value) -> bool {
    configuration["schema_version"] == 3
        && configuration["perpetual"].get("funding_replay").is_some()
}
fn reference_fact(cfg: &Value, raw: &Value, kind: &str) -> Result<OnlyReferencePriceFact, Error> {
    bound_decimal_leaves(raw)?;
    let f = OnlyReferencePriceFact::from_record(raw)?;
    if f.to_record() != *raw {
        return Err(err(if kind == "MARK" {
            "EXECUTION_MARK_SCOPE"
        } else {
            "EXECUTION_INDEX_SCOPE"
        }));
    }
    check_reference_scope(cfg, raw, &f, kind)?;
    Ok(f)
}

fn check_reference_scope(
    cfg: &Value,
    raw: &Value,
    f: &OnlyReferencePriceFact,
    kind: &str,
) -> Result<(), Error> {
    let t = &cfg["perpetual"];
    if raw["kind"] != kind
        || t["instrument"] != f.instrument_id().to_string()
        || raw["data_version"] != t["data_version"]
        || raw["source"] != t["source"]
        || nonnegative(&raw["value"]["value"])?.is_zero()
    {
        return Err(err(if kind == "MARK" {
            "EXECUTION_MARK_SCOPE"
        } else {
            "EXECUTION_INDEX_SCOPE"
        }));
    }
    Ok(())
}
pub(crate) fn mark_fact(cfg: &Value, raw: &Value) -> Result<OnlyReferencePriceFact, Error> {
    reference_fact(cfg, raw, "MARK")
}

fn funding_pair(
    cfg: &Value,
    mark: &Value,
    raw: &Value,
    timing: Option<&FundingTiming>,
) -> Result<(OnlyReferencePriceFact, OnlyFundingRateFact), Error> {
    let f = OnlyFundingRateFact::from_record(raw)?;
    dec(&raw["rate"])?;
    let m = mark_fact(cfg, mark)?;
    let terms = &cfg["perpetual"];
    let exact = nanos(*f.funding_time())?;
    let slot = if let Some(replay) = terms.get("funding_replay") {
        FundingReplay::from_record(replay)?.slot(
            exact,
            timing.ok_or_else(|| err("EXECUTION_FUNDING_TIMING_REQUIRED"))?,
        )
    } else {
        nominal_funding_slot(&terms["funding_schedule"], exact, timing)
    };
    slot.map_err(|_| err("EXECUTION_FUNDING_MARK_PAIR"))?;
    if f.to_record() != *raw || !funding_mark_matches(mark, raw) {
        return Err(err("EXECUTION_FUNDING_MARK_PAIR"));
    }
    Ok((m, f))
}

fn validate_funding_visibility(
    mark: &OnlyReferencePriceFact,
    funding: &OnlyFundingRateFact,
    visible: u64,
    timing: Option<&FundingTiming>,
) -> Result<(), Error> {
    let earliest = match timing {
        Some(timing) => timing.observed_ns(),
        None => nanos(*mark.ts_init())?.max(nanos(*funding.ts_init())?),
    };
    if earliest > visible {
        return Err(err("EXECUTION_FUNDING_FUTURE"));
    }
    Ok(())
}

fn historical_funding_mark<'a>(
    mark: &OnlyReferencePriceFact,
    latest: Option<&'a OnlyReferencePriceFact>,
    applied: Option<&Value>,
) -> Result<&'a OnlyReferencePriceFact, Error> {
    latest
        .filter(|latest| applied.is_none() && mark.ts_event() < latest.ts_event())
        .ok_or_else(|| err("EXECUTION_FUNDING_MARK_NOT_HISTORICAL"))
}

fn verify_funding_selection(
    cfg: &Value,
    cut: &crate::MarketSourceCut,
    funding: &OnlyFundingRateFact,
    timing: &FundingTiming,
    visible: u64,
) -> Result<(), Error> {
    let replay = FundingReplay::from_record(&cfg["perpetual"]["funding_replay"])?;
    let candidates = cut.funding_observations(&replay, visible)?;
    let mut slot = candidates
        .into_iter()
        .filter(|candidate| candidate.timing.slot_ns() == timing.slot_ns());
    let first = slot
        .next()
        .ok_or_else(|| err("EXECUTION_FUNDING_CANDIDATE_MISSING"))?;
    if slot.any(|candidate| candidate.meaning != first.meaning) {
        return Err(err("EXECUTION_FUNDING_CONFLICT"));
    }
    if first.rate["fact_id"].as_str() != Some(funding.fact_id().as_str()) {
        return Err(err("EXECUTION_FUNDING_FIRST_CANDIDATE"));
    }
    Ok(())
}

pub(crate) fn validate_funding_input(
    cfg: &Value,
    input: &Value,
    cut: &crate::MarketSourceCut,
    applied_mark: Option<&Value>,
    latest_mark: Option<&OnlyReferencePriceFact>,
) -> Result<OnlyFundingRateFact, Error> {
    let payload = &input["payload"];
    let supplied_mark = payload.get("mark_fact");
    row(
        payload,
        if supplied_mark.is_some() {
            &["fact", "mark_fact_id", "mark_fact"]
        } else {
            &["fact", "mark_fact_id"]
        },
    )?;
    let mark_id = id(&payload["mark_fact_id"])?;
    let raw = &payload["fact"];
    let raw_mark = supplied_mark
        .or(applied_mark)
        .ok_or_else(|| err("EXECUTION_FUNDING_MARK_MISSING"))?;
    if !cut.contains(raw) || !cut.contains(raw_mark) {
        return Err(err("EXECUTION_SOURCE_ORIGINAL"));
    }
    let funding_id = id(&raw["fact_id"])?;
    let timing = cut.funding_timing(funding_id);
    let (mark, funding) = funding_pair(cfg, raw_mark, raw, timing)?;
    if mark.fact_id() != mark_id {
        return Err(err("EXECUTION_FUNDING_MARK_PAIR"));
    }
    if !cut.contains_same_row(raw, raw_mark) {
        return Err(err("EXECUTION_SOURCE_ORIGINAL"));
    }
    let visible = uint(&input["time"])?;
    validate_funding_visibility(&mark, &funding, visible, timing)?;
    if let Some(timing) = timing {
        if supplied_mark.is_none() || applied_mark.is_some() {
            return Err(err("EXECUTION_FUNDING_MARK_PAIR"));
        }
        verify_funding_selection(cfg, cut, &funding, timing, visible)?;
    } else if supplied_mark.is_some() {
        let latest_mark = historical_funding_mark(&mark, latest_mark, applied_mark)?;
        if nanos(*latest_mark.ts_init())? > visible {
            return Err(err("EXECUTION_FUNDING_FUTURE"));
        }
    }
    Ok(funding)
}

fn funding_source_cut(cfg: &Value) -> Result<crate::MarketSourceCut, Error> {
    let terms = &cfg["perpetual"];
    let read = if cfg["runtime_kind"] == "BACKTEST" && terms["funding_replay"].is_object() {
        crate::MarketSourceCut::read_replay_record
    } else {
        crate::MarketSourceCut::read_record
    };
    Ok(read(
        &terms["source_rows"],
        text(&terms["source_cut_sha256"])?,
    )?)
}
fn broker(cfg: &Value, v: &Value) -> Result<onlyalpha_broker::Fact, Error> {
    fields(v, &["record", "id", "fingerprint"])?;
    let f = boundary(onlyalpha_broker::Fact::decode(&v["record"]))?;
    if v["id"] != f.identity()
        || v["fingerprint"] != f.fingerprint()
        || [
            "engine",
            "runtime",
            "gateway",
            "generation",
            "account",
            "runtime_kind",
        ]
        .iter()
        .any(|k| v["record"]["scope"][k] != cfg[k])
    {
        return Err(err("EXECUTION_BROKER_SCOPE_OR_IDENTITY"));
    }
    Ok(f)
}
pub(crate) fn validate_metadata(
    cfg: &Value,
    market: &PerpetualMarket,
    p: &Value,
) -> Result<(), Error> {
    fields(
        p,
        &[
            "marks",
            "funding",
            "boundaries",
            "broker_facts",
            "latest_mark",
            "last_disposition",
        ],
    )?;
    let rows = |key: &str| {
        p[key]
            .as_object()
            .ok_or_else(|| err("EXECUTION_PERPETUAL_METADATA"))
    };
    let marks = rows("marks")?;
    let mut latest = None;
    for (id, raw) in marks {
        let m = mark_fact(cfg, raw)?;
        if id != m.fact_id() {
            return Err(err("EXECUTION_MARK_IDENTITY"));
        }
        if latest
            .as_ref()
            .is_none_or(|prior| market.mark_order(&m, prior) == Ordering::Greater)
        {
            latest = Some(m);
        }
    }
    if p["latest_mark"] != json!(latest.as_ref().map(|m| m.fact_id())) {
        return Err(err("EXECUTION_LATEST_MARK"));
    }
    let mut boundaries = json!({});
    let funding = rows("funding")?;
    let cut = market.cut.as_ref();
    for (id, row) in funding {
        let raw = &row["fact"];
        let mark_id = text(&row["mark_fact_id"])?;
        let applied = marks.get(mark_id);
        let mark = marks
            .get(mark_id)
            .or_else(|| row.get("mark_fact"))
            .ok_or_else(|| err("EXECUTION_FUNDING_MARK_MISSING"))?;
        let timing = cut.funding_timing(id);
        let (mark_fact, f) = funding_pair(cfg, mark, raw, timing)?;
        if !cut.contains_same_row(mark, raw) {
            return Err(err("EXECUTION_SOURCE_ORIGINAL"));
        }
        if row.get("mark_fact").is_some() {
            if timing.is_none() {
                historical_funding_mark(&mark_fact, latest.as_ref(), applied)?;
            } else if applied.is_some() {
                return Err(err("EXECUTION_FUNDING_MARK_PAIR"));
            }
            validate_funding_visibility(&mark_fact, &f, uint(&row["applied_at"])?, timing)?;
            if let Some(timing) = timing {
                verify_funding_selection(cfg, cut, &f, timing, uint(&row["applied_at"])?)?;
            }
        } else if timing.is_some() {
            return Err(err("EXECUTION_FUNDING_MARK_PAIR"));
        }
        let boundary = funding_slot_key(cut, raw)?;
        if id != f.fact_id()
            || mark_fact.fact_id() != mark_id
            || !boundaries[&boundary].is_null()
            || row["cashflow"]["account"] != cfg["account"]
            || row["cashflow"]["cluster"] != cfg["perpetual"]["cluster"]
        {
            return Err(err("EXECUTION_FUNDING_IDENTITY"));
        }
        dec(&row["cashflow"]["amount"])?;
        boundaries[&boundary] = json!(id);
    }
    if boundaries != p["boundaries"] {
        return Err(err("EXECUTION_FUNDING_BOUNDARIES"));
    }
    for (id, row) in rows("broker_facts")? {
        if broker(cfg, &row["broker"])?.identity() != id {
            return Err(err("EXECUTION_BROKER_FACT_ID"));
        }
    }
    Ok(())
}
pub fn funding_boundary(raw: &Value) -> Result<u64, Error> {
    nanos(*OnlyFundingRateFact::from_record(raw)?.funding_time())
}
pub(crate) fn funding_slot_key(cut: &crate::MarketSourceCut, raw: &Value) -> Result<String, Error> {
    if let Some(timing) = cut.funding_timing(id(&raw["fact_id"])?) {
        let at = OnlyTimestamp::from_unix_nanos(timing.slot_ns().into()).to_datetime_exact()?;
        Ok(at.to_string())
    } else {
        Ok(text(&raw["funding_time"])?.to_owned())
    }
}
pub(crate) fn funding_cutoff(
    cut: &crate::MarketSourceCut,
    raw: &Value,
) -> Result<FundingCutoff, Error> {
    match cut.funding_timing(id(&raw["fact_id"])?) {
        Some(timing) => Ok(timing.cutoff().clone()),
        None => Ok(FundingCutoff::inclusive_simulation(funding_boundary(raw)?)),
    }
}
pub(crate) fn validate_admission_after_funding(admitted: u64, settled: u64) -> Result<(), Error> {
    if admitted <= settled {
        return Err(err("EXECUTION_ADMISSION_AT_SETTLED_BOUNDARY"));
    }
    Ok(())
}
pub(crate) fn validate_terminal_venue(venue: &Value, observed: &Value) -> Result<(), Error> {
    if !venue.is_null() && venue != observed {
        return Err(err("EXECUTION_BROKER_VENUE"));
    }
    Ok(())
}
fn boundary_source<'a>(
    source: Option<&'a onlyalpha_broker::source::SourceHistory>,
    terms: &Value,
    cutoff: &FundingCutoff,
    visible: u64,
) -> Result<(&'a Value, &'a std::collections::BTreeMap<String, String>), Error> {
    boundary(
        source
            .ok_or_else(|| err("BROKER_ECONOMIC_PREFIX_UNPROVEN"))?
            .funding_closure_at(text(&terms["execution_source_binding"])?, cutoff, visible),
    )
}
fn scope(input: &Value, inst: &Value, request: &Value) -> Value {
    json!({"schema_version":1,"engine":input["engine"],"runtime":input["runtime"],"account":input["account"],"gateway":input["gateway"],"generation":input["generation"],"runtime_kind":input["runtime_kind"],"cluster":input["cluster"],"revision":input["revision"],"instrument":inst,"request":request["request_id"]["value"]})
}
impl Components {
    /// 仅消费绑定源切片与原 Broker 恢复前缀签发的观察。
    pub fn prepare_perpetual<S: crate::Store>(
        &self,
        store: &S,
        input: &Value,
        cut: &crate::MarketSourceCut,
        broker: &onlyalpha_broker::Broker,
    ) -> Result<crate::Prepared, Error> {
        if input["op"] == "FUNDING" {
            return Err(err("EXECUTION_ORIGINAL_FUNDING_STORE_REQUIRED"));
        }
        self.compute_perpetual(store, input, cut, broker, None)
    }
    pub(crate) fn compute_perpetual<S: crate::Store>(
        &self,
        store: &S,
        input: &Value,
        cut: &crate::MarketSourceCut,
        broker: &onlyalpha_broker::Broker,
        source: Option<&onlyalpha_broker::source::SourceHistory>,
    ) -> Result<crate::Prepared, Error> {
        let (origin, _) = self.original_origin(input, cut, broker, source, |intent| {
            let mut found = false;
            for n in 1..=store.head()? {
                let rec = store
                    .get(n)?
                    .ok_or_else(|| err("EXECUTION_PREFIX_MISSING"))?;
                let prepared = rec.prepared();
                if intent["transaction"] != prepared.id() {
                    continue;
                }
                let admission = prepared.input();
                let command = &intent["command"];
                found = rec.ready()
                    && admission["op"] == "ADMIT"
                    && admission["payload"]["request"] == command["request"]
                    && command["order"] == input["payload"]["order"]
                    && admission["payload"]["order"] == input["payload"]["order"]
                    && intent["payload_hash"] == prepared.record()["payload_hash"];
                break;
            }
            Ok(found)
        })?;
        self.prepare_with_origin(store, input, origin)
    }
    pub(crate) fn original_origin(
        &self,
        input: &Value,
        cut: &crate::MarketSourceCut,
        broker: &onlyalpha_broker::Broker,
        source: Option<&onlyalpha_broker::source::SourceHistory>,
        mut admission: impl FnMut(&Value) -> Result<bool, Error>,
    ) -> Result<(Value, Option<CheckedReference>), Error> {
        let t = &self.config["perpetual"];
        if self.config["schema_version"] != 3 || t["source_cut_sha256"] != cut.fingerprint() {
            return Err(err("EXECUTION_SOURCE_CUT"));
        }
        let mut origin = Value::Null;
        match input["op"].as_str() {
            Some("MARK" | "INDEX" | "FUNDING") => {
                if !cut.contains(&input["payload"]["fact"]) {
                    return Err(err("EXECUTION_SOURCE_ORIGINAL"));
                }
                if input["op"] != "FUNDING" {
                    if input["op"] == "MARK"
                        && cut
                            .funding_timing(id(&input["payload"]["fact"]["fact_id"])?)
                            .is_some()
                    {
                        return Err(err("EXECUTION_FUNDING_MARK_PAIR"));
                    }
                    let reference = self.reference_update(input, Some(cut))?;
                    return Ok((Value::Null, Some(reference)));
                } else {
                    self.checked_funding_input(input, cut)?;
                    let cutoff = funding_cutoff(cut, &input["payload"]["fact"])?;
                    let visible = uint(&input["time"])?;
                    let (closure, trades) = boundary_source(source, t, &cutoff, visible)?;
                    for (id, original_digest) in trades {
                        let original = match broker.observed(id) {
                            Err(error)
                                if error.to_string() == "BROKER_ORIGINAL_OBSERVATION_MISSING" =>
                            {
                                return Err(err("EXECUTION_FUNDING_UNAPPLIED_TRADE"));
                            }
                            result => boundary(result)?,
                        };
                        let original = original.fact().record();
                        if onlyalpha_broker::digest(&original) != *original_digest {
                            return Err(err("EXECUTION_FUNDING_TRADE_CONFLICT"));
                        }
                        self.check_funding_trade(id, &original, visible)?;
                    }
                    origin = json!({"source_cut":cut.fingerprint(),"economic_prefix":closure});
                    for found in crate::model::boundary(broker.observed_trades())? {
                        let f = found.fact();
                        let record = f.record();
                        if cutoff.includes(
                            uint(&record["ts_event"])?,
                            &onlyalpha_broker::digest(&record),
                        )? {
                            self.check_funding_trade(f.identity(), &record, visible)?;
                        }
                    }
                }
            }
            Some("ACCEPT" | "FILL" | "TERMINAL") => {
                let p = &input["payload"];
                let original = crate::model::boundary(broker.observed(id(&p["broker"]["id"])?))?;
                let fact = original.fact();
                let record = fact.record();
                if record != p["broker"]["record"]
                    || p["broker"]["fingerprint"] != fact.fingerprint()
                {
                    return Err(err("EXECUTION_BROKER_ORIGINAL_CONFLICT"));
                }
                let intent = original.intent().record();
                origin = json!({"observation":original.source(),"ready_intent":intent});
                if intent["command"]["scope"] != fact.scope().record()
                    || intent["command"]["order"] != input["payload"]["order"]
                {
                    return Err(err("EXECUTION_BROKER_ORIGINAL_COMMAND"));
                }
                let found = admission(&intent)?;
                if !found {
                    return Err(err("EXECUTION_BROKER_ORIGINAL_COMMAND"));
                }
                let kind = text(&record["kind"])?;
                use onlyalpha_domain::enums::OnlyOrderStatus;
                if kind == "TRADE" && self.perp()["broker_facts"][fact.identity()].is_null() {
                    let order = self.perpetual_broker_order(input)?;
                    if matches!(
                        order.status(),
                        OnlyOrderStatus::Filled
                            | OnlyOrderStatus::Cancelled
                            | OnlyOrderStatus::Expired
                            | OnlyOrderStatus::Rejected
                            | OnlyOrderStatus::Failed
                    ) {
                        return Err(err("BROKER_TERMINAL_PREFIX_MISMATCH"));
                    }
                    let fill = nonnegative(&record["payload"]["fill"]["quantity"]["value"])?;
                    let remaining = order
                        .remaining_quantity()
                        .as_ref()
                        .ok_or_else(|| err("EXECUTION_PERPETUAL_ORDER_QUANTITY"))?;
                    let remaining = remaining
                        .value()
                        .to_string()
                        .parse::<BigDecimal>()
                        .map_err(|_| err("EXECUTION_PERPETUAL_ORDER_QUANTITY"))?;
                    if fill > remaining {
                        return Err(err("EXECUTION_PERPETUAL_FILL_EXCEEDS_ORDER"));
                    }
                }
                if kind == "REJECTED" {
                    let order = self.perpetual_broker_order(input)?;
                    if !order.filled_quantity().value().is_zero()
                        || boundary(broker.observed_trades())?
                            .iter()
                            .any(|observation| {
                                observation.fact().order() == Some(order.order_id().value())
                            })
                    {
                        let command = self.native_order_fact_command(
                            input,
                            order.order_id().value(),
                            &record,
                        )?;
                        let outcome = boundary(self.order.as_ref().clone().apply(&command))?;
                        if outcome.result != onlyalpha_order::ApplyResult::Applied {
                            return Err(err("EXECUTION_ORDER_NOT_APPLIED"));
                        }
                        return Err(err("BROKER_TERMINAL_PREFIX_MISMATCH"));
                    }
                }
                if matches!(kind, "CANCELLED" | "EXPIRED") {
                    let order = self.perpetual_broker_order(input)?;
                    if kind == "EXPIRED" && *order.status() == OnlyOrderStatus::Submitted {
                        return Err(err("EXECUTION_ORDER_NOT_APPLIED"));
                    }
                    let closure = boundary(broker.terminal_closure(fact.identity()))?;
                    for (id, digest) in closure.trades() {
                        let applied = &self.perp()["broker_facts"][id];
                        if applied["broker"]["record"].is_null()
                            || onlyalpha_broker::digest(&applied["broker"]["record"]) != *digest
                            || uint(&applied["applied_at"])? > uint(&input["time"])?
                        {
                            return Err(err("BROKER_TERMINAL_PREFIX_UNPROVEN"));
                        }
                    }
                    origin["terminal_closure"] = closure.record().clone();
                }
            }
            _ => (),
        }
        Ok((origin, None))
    }
    fn check_funding_trade(&self, id: &str, original: &Value, visible: u64) -> Result<(), Error> {
        let applied = &self.perp()["broker_facts"][id];
        if applied.is_null() {
            return Err(err("EXECUTION_FUNDING_UNAPPLIED_TRADE"));
        }
        if &applied["broker"]["record"] != original {
            return Err(err("EXECUTION_FUNDING_TRADE_CONFLICT"));
        }
        if uint(&applied["applied_at"])? > visible {
            return Err(err("EXECUTION_FUNDING_TRADE_NOT_VISIBLE"));
        }
        Ok(())
    }
    pub(crate) fn funding_cut(&self) -> Result<Arc<crate::MarketSourceCut>, Error> {
        self.perpetual_market
            .as_ref()
            .map(|market| Arc::clone(&market.cut))
            .ok_or_else(|| err("EXECUTION_PERPETUAL_CONFIGURATION"))
    }
    pub(crate) fn contract_multiplier(&self) -> Result<BigDecimal, Error> {
        if self.config["schema_version"] == 3 {
            nonnegative(&self.config["perpetual"]["multiplier"])
        } else {
            Ok(BigDecimal::from(1))
        }
    }
    fn perp(&self) -> &Value {
        &self.meta["perpetual"]
    }
    fn perp_mut(&mut self) -> &mut Value {
        &mut Arc::make_mut(&mut self.meta)["perpetual"]
    }
    fn current_mark(&self, input: &Value) -> Result<&Value, Error> {
        let key = self.perp()["latest_mark"]
            .as_str()
            .ok_or_else(|| err("EXECUTION_MARK_UNAVAILABLE"))?;
        let raw = &self.perp()["marks"][key];
        let visible = if self.minute_marks.is_some() {
            // 当前行由已验证的分钟输入安装，检查可见性无需重新构造价格和来源。
            nanos(text(&raw["ts_init"])?.parse()?)?
        } else {
            nanos(*mark_fact(&self.config, raw)?.ts_init())?
        };
        if visible > uint(&input["time"])? {
            return Err(err("EXECUTION_MARK_UNAVAILABLE"));
        }
        Ok(raw)
    }
    fn requirements(&self, n: &BigDecimal) -> Result<(BigDecimal, BigDecimal), Error> {
        let segments = self.config["perpetual"]["margin_segments"]
            .as_array()
            .expect("validated");
        for (i, s) in segments.iter().enumerate() {
            if n >= &nonnegative(&s["lower_bound"])?
                && (s["upper_bound"].is_null()
                    || n < &nonnegative(&s["upper_bound"])?
                    || (i + 1 == segments.len() && n == &nonnegative(&s["upper_bound"])?))
            {
                let (a, m) = curve(s, n)?;
                let round = |x: BigDecimal| {
                    x.with_scale_round(i64::from(self.precision), RoundingMode::HalfEven)
                };
                return Ok((round(a), round(m)));
            }
        }
        Err(err("EXECUTION_MARGIN_NOTIONAL_DOMAIN"))
    }
    fn cash_value(&self, n: &BigDecimal) -> Result<Value, Error> {
        Ok(
            json!({"schema_version":1,"currency":self.config["currency"],"amount":money(&n.with_scale_round(i64::from(self.precision),RoundingMode::HalfEven),self.precision)?}),
        )
    }
    fn admission_initial(
        &self,
        input: &Value,
        request: &Value,
        filled: &BigDecimal,
        n: &BigDecimal,
        ordinary: BigDecimal,
        owner: &onlyalpha_margin::Manager,
    ) -> Result<BigDecimal, Error> {
        let multiplier = self.contract_multiplier()?;
        let mark = nonnegative(&self.current_mark(input)?["value"]["value"])? * &multiplier;
        let mut marked_open = BigDecimal::zero();
        let mut outstanding = Vec::new();
        let mut pending = BigDecimal::zero();
        let mut marked_pending = BigDecimal::zero();
        for row in owner.snapshots() {
            marked_open += nonnegative(&row["open"])? * &mark;
            let remaining = nonnegative(&row["unfilled"])?;
            if !remaining.is_zero() {
                let limit = nonnegative(
                    &self.meta["orders"][id(&row["order"])?]["request"]["price"]["value"],
                )?;
                pending += &remaining * &limit * &multiplier;
                marked_pending += &remaining * &mark;
                outstanding.push((remaining, limit, nonnegative(&row["reserved"])?));
            }
        }
        let maximum = filled + &pending + n;
        self.requirements(&maximum)?;
        self.requirements(
            &(marked_open + marked_pending + nonnegative(&request["quantity"]["value"])? * mark),
        )?;
        if outstanding.is_empty() {
            return Ok(ordinary);
        }
        // An already dispatched order can fill after the new one. Prove its unspent
        // reservation covers every ordering, including price improvement and partial fills.
        let spec = &self.config["instruments"][0];
        let step = BigDecimal::new(
            1.into(),
            i64::try_from(uint(&spec["quantity_precision"])?)
                .map_err(|_| err("EXECUTION_QUANTITY_PRECISION"))?,
        );
        let tick = BigDecimal::new(
            1.into(),
            i64::try_from(uint(&spec["price_precision"])?)
                .map_err(|_| err("EXECUTION_PRICE_PRECISION"))?,
        );
        let p = i64::from(self.precision);
        let mut slope = BigDecimal::zero();
        let mut exact_grid = true;
        for segment in self.config["perpetual"]["margin_segments"]
            .as_array()
            .expect("validated segments")
        {
            if nonnegative(&segment["lower_bound"])? >= maximum
                || (!segment["upper_bound"].is_null()
                    && nonnegative(&segment["upper_bound"])? <= *filled)
            {
                continue;
            }
            let rate = nonnegative(&segment["initial_slope"])?;
            let quantum = &rate * &step * &tick * &multiplier;
            let intercept = dec(&segment["initial_intercept"])?;
            exact_grid &= quantum.with_scale(p) == quantum && intercept.with_scale(p) == intercept;
            slope = slope.max(rate);
        }
        let upper = |quantity: &BigDecimal, limit: &BigDecimal| {
            let quantum = &slope * &step * limit * &multiplier;
            let per_lot = if exact_grid {
                quantum
            } else {
                quantum.with_scale_round(p, RoundingMode::Down) + BigDecimal::new(1.into(), p)
            };
            (quantity / &step) * per_lot
        };
        if outstanding
            .iter()
            .any(|(quantity, limit, held)| upper(quantity, limit) > *held)
        {
            return Err(err("EXECUTION_EXISTING_MARGIN_COVERAGE"));
        }
        Ok(ordinary.max(upper(
            &nonnegative(&request["quantity"]["value"])?,
            &nonnegative(&request["price"]["value"])?,
        )))
    }
    pub(crate) fn perpetual_collateral(
        &self,
        input: &Value,
        request: &Value,
        fill: Option<&Value>,
        n: &BigDecimal,
        owner: &onlyalpha_margin::Manager,
    ) -> Result<Value, Error> {
        let terms = &self.config["perpetual"];
        let order = &input["payload"]["order"];
        let trade = fill.map(|fill| &fill["trade_id"]["value"]);
        let intent = &request["execution_intent"];
        let side = &intent["position_side"];
        if intent["position_effect"] == "CLOSE" {
            return Ok(if trade.is_some() {
                json!({"schema_version":1,"kind":"MARGIN","instruction":null,"close_allocation":{"schema_version":1,"policy":"RESERVATION_ID_ASCENDING","mode":"CROSS","isolation":null,"position_side":side}})
            } else {
                json!({"schema_version":1,"kind":"NONE","instruction":null,"close_allocation":null})
            });
        }
        let quantity = fill.map_or(&request["quantity"], |fill| &fill["quantity"]);
        let state = if trade.is_some() {
            owner
                .snapshots()
                .into_iter()
                .find(|s| s["order"] == *order)
                .ok_or_else(|| err("EXECUTION_MARGIN_NOT_ADMITTED"))?
        } else {
            Value::Null
        };
        // 剩余仓位精确成本是初始保证金增量的入场基数。
        // Settlement 的货币舍入投影不能反推原名义；只有确切无仓位才为零。
        let gross = match self.position.account(text(&terms["instrument"])?) {
            Ok(position) => nonnegative(&position["cost"])? * self.contract_multiplier()?,
            Err(error) if error.0 == "POSITION_NOT_FOUND" => BigDecimal::zero(),
            Err(error) => return Err(Error(error.0)),
        };
        let (a0, m0) = self.requirements(&gross)?;
        let (a, m) = self.requirements(&(&gross + n))?;
        let mut initial = a - a0;
        if trade.is_none() {
            initial = self.admission_initial(input, request, &gross, n, initial, owner)?;
        }
        let action = if trade.is_some() { "OCCUPY" } else { "RESERVE" };
        let mut cmd = json!({"schema_version":1,"id":format!("MINST-{}",hash(&json!([input["input_id"],action]))),"scope":scope(input,&terms["instrument"],request),"reservation":state["id"],"source_order":order,"source_trade":trade,"source_ref":input["source_ref"],"mode":"CROSS","isolation":null,"position_side":side,"action":action,"quantity":quantity["value"],"quantity_precision":quantity["precision"],"amount":money(&initial,self.precision)?,"maintenance":money(&if trade.is_some(){m-m0}else{BigDecimal::zero()},self.precision)?,"time":input["time"],"expected_version":state["version"].as_u64().unwrap_or(0),"before_hash":if state.is_null(){Value::Null}else{json!(hash(&state))}});
        cmd["source_fingerprint"] = json!(hash(&cmd));
        Ok(json!({"schema_version":1,"kind":"MARGIN","instruction":cmd,"close_allocation":null}))
    }
    pub(crate) fn perpetual_epoch_ns(&self) -> Result<u64, Error> {
        let market = self
            .perpetual_market
            .as_ref()
            .ok_or_else(|| err("EXECUTION_LIMIT_RULE_IDENTITY"))?;
        nanos(market.compiled_at)
    }
    pub(crate) fn validate_perpetual_input_context(
        &self,
        input: &Value,
        epoch_ns: u64,
    ) -> Result<(), Error> {
        // 编译日期是 UTC 24×7 日历的第一个自然日。
        const DAY_NS: u64 = 86_400_000_000_000;
        let processing = uint(&input["time"])?;
        let expected_day = (processing / DAY_NS)
            .checked_sub(epoch_ns / DAY_NS)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| err("EXECUTION_PERPETUAL_TRADING_DAY"))?;
        let date = OnlyTimestamp::from_unix_nanos(processing.into())
            .to_datetime()?
            .date()
            .to_string();
        if input["trading_day"] != date || uint(&input["day_index"])? != expected_day {
            return Err(err("EXECUTION_PERPETUAL_TRADING_DAY"));
        }
        if input["cluster"] != self.config["perpetual"]["cluster"] {
            return Err(err("EXECUTION_PERPETUAL_CLUSTER"));
        }
        Ok(())
    }
    // false 仅表示已证明本次参考事件没有写账户。其他操作一律刷新工作态视图。
    pub(crate) fn perpetual_operation(
        &mut self,
        input: &Value,
        reference: Option<CheckedReference>,
    ) -> Result<bool, Error> {
        self.validate_perpetual_input_context(input, self.perpetual_epoch_ns()?)?;
        match text(&input["op"])? {
            "MARK" | "INDEX" => {
                let checked = match reference {
                    Some(checked) => checked,
                    None => self.reference_update(input, None)?,
                };
                return match checked {
                    CheckedReference::Mark { at, advances } => {
                        self.consume_mark(input, nanos(at)?, advances)
                    }
                    CheckedReference::DuplicateMark => {
                        self.perp_mut()["last_disposition"] = json!("DUPLICATE");
                        Ok(false)
                    }
                    CheckedReference::Index => {
                        self.perp_mut()["last_disposition"] = json!("APPLIED");
                        Ok(false)
                    }
                };
            }
            "FUNDING" => self.consume_funding(input),
            "ADMIT" => self.perpetual_admit(input),
            "ACCEPT" | "FILL" | "TERMINAL" => self.perpetual_broker(input),
            "SUBMISSION" => self.submission(input),
            "CANCEL" => self.cancel(input),
            _ => Err(err("EXECUTION_PERPETUAL_OPERATION")),
        }?;
        Ok(true)
    }
    pub(crate) fn validate_perpetual_admission_request(&self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        shape(p, 3, &["order", "request", "policy_fingerprint"])?;
        let t = &self.config["perpetual"];
        let r = &p["request"];
        let inst = OnlyInstrumentId::from_record(&r["instrument_id"])?;
        if p["policy_fingerprint"] != t["policy_fingerprint"]
            || r["order_type"] != "LIMIT"
            || t["instrument"] != inst.to_string()
            || r["account_id"]["value"] != input["account"]
        {
            return Err(err("EXECUTION_PERPETUAL_ORDER_SHAPE"));
        }
        let intent =
            onlyalpha_domain::trading::OnlyExecutionIntent::from_record(&r["execution_intent"])?;
        if intent.position_mode() != onlyalpha_domain::trading::OnlyPositionMode::Netting
            || intent.close_scope() != onlyalpha_domain::trading::OnlyCloseScope::Any
        {
            return Err(err("EXECUTION_UNSUPPORTED_SHAPE"));
        }
        let rules = &self
            .perpetual_market
            .as_ref()
            .ok_or_else(|| err("EXECUTION_LIMIT_RULE_IDENTITY"))?
            .rules;
        let price = onlyalpha_domain::value::OnlyPrice::from_record(&r["price"])?;
        let quantity = onlyalpha_domain::value::OnlyQuantity::from_record(&r["quantity"])?;
        let at = OnlyTimestamp::from_unix_nanos(uint(&input["time"])?.into()).to_datetime()?;
        if !rules.validates_at(&price, &quantity, at)? {
            return Err(err("EXECUTION_MARKET_LIMIT_RULES"));
        }
        Ok(())
    }
    fn perpetual_admit(&mut self, input: &Value) -> Result<(), Error> {
        let admitted = uint(&input["time"])?;
        let funding = self.perp()["funding"]
            .as_object()
            .ok_or_else(|| err("EXECUTION_FUNDING_BOUNDARIES"))?;
        if !funding.is_empty() {
            let cut = self.funding_cut()?;
            for event in funding.values() {
                validate_admission_after_funding(
                    admitted,
                    funding_cutoff(&cut, &event["fact"])?.through_ns(),
                )?;
            }
        }
        self.validate_perpetual_admission_request(input)?;
        let p = &input["payload"];
        let r = &p["request"];
        let intent = &r["execution_intent"];
        let margin = self.margin_owner()?;
        if intent["position_effect"] == "OPEN" {
            if margin.observation_capacity_reached() {
                return Err(err("MARGIN_OBSERVATION_HISTORY_LIMIT"));
            }
            if self.account.snapshot()["maintenance_status"] == "UNAVAILABLE"
                || margin
                    .snapshots()
                    .iter()
                    .any(|state| state.get("observation_gap").is_some())
            {
                return Err(err("MARGIN_MAINTENANCE_UNAVAILABLE"));
            }
            self.current_mark(input)?;
            for position in margin.snapshots() {
                if position["position_side"] != intent["position_side"]
                    && (!nonnegative(&position["unfilled"])?.is_zero()
                        || !nonnegative(&position["open"])?.is_zero())
                {
                    return Err(err("EXECUTION_RISK_DENIED"));
                }
            }
        }
        let order = Components::fee_order_preview_checkpoint(
            &self.config,
            &boundary(self.order.checkpoint_record())?.0,
            text(&input["cluster"])?,
            r,
            uint(&input["time"])?,
        )?;
        let n = nonnegative(&r["price"]["value"])?
            * nonnegative(&r["quantity"]["value"])?
            * self.contract_multiplier()?;
        let fees = Fees::new(&self.config, uint(&input["day_index"])?)?.contract(
            &order,
            uint(&input["time"])?,
            &n,
        )?;
        let market = json!({"schema_version":1,"verdict":"ACCEPT","source_ref":input["source_ref"],"request_digest":hash(r),"notional":self.cash_value(&n)?,"rounding":"HALF_EVEN"});
        let collateral = self.perpetual_collateral(input, r, None, &n, &margin)?;
        self.admit(&expanded(input,json!({"schema_version":1,"order":p["order"],"request":r,"fee_contract":fees,"fee_budget":fees["funding"]["fee_reservation"]["amount"],"market":market,"collateral":collateral})))?;
        let relation = &mut Arc::make_mut(&mut self.meta)["orders"][id(&p["order"])?];
        relation["fee_binding_day"] = input["day_index"].clone();
        relation["fee_binding_time"] = input["time"].clone();
        Ok(())
    }
    pub(crate) fn validate_perpetual_broker_input(
        &self,
        input: &Value,
    ) -> Result<onlyalpha_broker::Fact, Error> {
        let p = &input["payload"];
        shape(p, 2, &["order", "broker"])?;
        let fact = broker(&self.config, &p["broker"])?;
        let b = &p["broker"]["record"];
        let order = id(&p["order"])?;
        let op = match text(&b["kind"])? {
            "ACCEPTED" => "ACCEPT",
            "TRADE" => "FILL",
            "REJECTED" | "EXPIRED" | "CANCELLED" => "TERMINAL",
            _ => return Err(err("EXECUTION_BROKER_KIND")),
        };
        if fact.order() != Some(order)
            || b["correlation"] != order
            || input["op"] != op
            || !b["quality"].as_array().is_some_and(Vec::is_empty)
            || uint(&b["ts_init"])? > uint(&input["time"])?
        {
            return Err(err("EXECUTION_BROKER_RELATION"));
        }
        if op == "FILL" {
            let fill = &b["payload"]["fill"];
            if fill["ts_event"]["unix_nanos"] != b["ts_event"]
                || fill["ts_init"]["unix_nanos"] != b["ts_init"]
                || fill["external_sequence"] != b["source_sequence"]
            {
                return Err(err("EXECUTION_BROKER_FILL_SCOPE"));
            }
        }
        Ok(fact)
    }
    pub(crate) fn perpetual_broker_order(&self, input: &Value) -> Result<OnlyOrderSnapshot, Error> {
        let p = &input["payload"];
        let snapshot = boundary(self.order.get(text(&input["cluster"])?, id(&p["order"])?))?;
        let venue = &snapshot.to_record()["venue_order_id"]["value"];
        let broker = &p["broker"]["record"]["payload"];
        match text(&input["op"])? {
            "TERMINAL" => validate_terminal_venue(venue, &broker["venue"])?,
            "FILL" if venue.is_null() || *venue != broker["fill"]["venue_order_id"]["value"] => {
                return Err(err("EXECUTION_BROKER_FILL_SCOPE"));
            }
            _ => {}
        }
        Ok(snapshot)
    }

    fn perpetual_fill_source(
        &self,
        input: &Value,
        relation: &Value,
        fact: &onlyalpha_broker::Fact,
        family: &str,
        extra: Value,
    ) -> Value {
        let terms = &self.config["perpetual"];
        let mut source = json!({"schema_version":1,"source_ref":format!("PSRC-{}",hash(&json!([fact.identity(),family]))),"scope":scope(input,&terms["instrument"],&relation["request"]),"family":family,"currency":self.config["currency"],"version":1,"as_of_sequence":input["runtime_sequence"]});
        source
            .as_object_mut()
            .expect("source object")
            .extend(extra.as_object().expect("source fields").clone());
        source["source_digest"] = json!(hash(&source));
        source
    }

    pub(crate) fn perpetual_fill_settlement(
        &self,
        input: &Value,
        relation: &Value,
        fact: &onlyalpha_broker::Fact,
        notional: &BigDecimal,
    ) -> Result<Value, Error> {
        let (kind, policy_id) =
            if relation["request"]["execution_intent"]["position_effect"] == "OPEN" {
                ("LINEAR_PERPETUAL_OPEN", "IMMEDIATE_LINEAR_PERPETUAL")
            } else {
                ("LINEAR_PERPETUAL_CLOSE", "IMMEDIATE_LINEAR_PERPETUAL_CLOSE")
            };
        let policy = &self.config["perpetual"]["policy_fingerprint"];
        let order = &input["payload"]["order"];
        let trade = &fact.record()["payload"]["fill"]["trade_id"]["value"];
        Ok(self.perpetual_fill_source(
            input,
            relation,
            fact,
            "SETTLEMENT",
            json!({"instruction":format!("PSET-{}",hash(&json!([fact.identity(),policy]))),"order":order,"trade":trade,"model":kind,"calendar":null,"policy":{"id":policy_id,"version":policy,"kind":kind},"gross_notional":self.cash_value(notional)?,"rounding":"HALF_EVEN"}),
        ))
    }

    fn perpetual_broker(&mut self, input: &Value) -> Result<(), Error> {
        let fact = self.validate_perpetual_broker_input(input)?;
        let relation = self.relation(input)?;
        let opening = relation["request"]["execution_intent"]["position_effect"] == "OPEN";
        let p = &input["payload"];
        let b = &p["broker"]["record"];
        let order = id(&p["order"])?;
        let op = text(&input["op"])?;
        let kind = text(&b["kind"])?;
        let existing = &self.perp()["broker_facts"][fact.identity()];
        if !existing.is_null() {
            if existing["broker"] != p["broker"] {
                return Err(err("EXECUTION_BROKER_FACT_CONFLICT"));
            }
            self.perp_mut()["last_disposition"] = json!("DUPLICATE");
            return Ok(());
        }
        let snapshot = self.perpetual_broker_order(input)?;
        let venue = &snapshot.to_record()["venue_order_id"]["value"];
        let payload = &b["payload"];
        let mut next = expanded(input, Value::Null);
        next["broker_record"] = b.clone();
        match op {
            "ACCEPT" => {
                next["payload"] =
                    json!({"schema_version":1,"order":order,"venue_order":payload["venue"]});
                self.accept(&next)?;
            }
            "TERMINAL" => {
                let collateral_kind = if opening { "MARGIN" } else { "NONE" };
                next["payload"] = json!({"schema_version":1,"order":order,"outcome":kind,"collateral":{"schema_version":1,"kind":collateral_kind,"instruction":null,"close_allocation":null}});
                self.terminal(&next)?;
            }
            _ => {
                let f = &payload["fill"];
                let rel = &relation;
                let bound_day = uint(&rel["fee_binding_day"])?;
                let bound_time = uint(&rel["fee_binding_time"])?;
                let fee_day = crate::perpetual_fees::fill_day(bound_day, bound_time, f)?;
                let order_record = snapshot.to_record();
                let fee = Fees::new(&self.config, fee_day)?
                    .fill(
                        &snapshot,
                        bound_day,
                        f,
                        &dec(&order_record["filled_quantity"]["value"])?,
                        &exact(&order_record["cumulative_price_quantity"])?,
                    )?
                    .record();
                let n = nonnegative(&f["price"]["value"])?
                    * nonnegative(&f["quantity"]["value"])?
                    * self.contract_multiplier()?;
                let trade = &f["trade_id"]["value"];
                let make = |family: &str, extra: Value| {
                    self.perpetual_fill_source(input, rel, &fact, family, extra)
                };
                let fee_id = format!("FAPP-{}", onlyalpha_fee::digest(&fee));
                let fee_proof = make(
                    "ORDER_FEE_ACCRUAL",
                    json!({"instruction":fee_id,"order":order,"trade":trade,"policy":rel["fee_contract"]["binding"]["fingerprint"],"assessment_fingerprint":onlyalpha_fee::digest(&fee)}),
                );
                let settlement = self.perpetual_fill_settlement(input, rel, &fact, &n)?;
                let valuation = make(
                    "VALUATION",
                    json!({"mark":self.current_mark(input)?["value"]["value"]}),
                );
                let collateral = self.perpetual_collateral(
                    input,
                    &rel["request"],
                    Some(f),
                    &n,
                    &self.margin_owner()?,
                )?;
                next["fee_assessment"] = fee;
                next["payload"] = json!({"schema_version":1,"order":order,"trade":trade,"venue_trade":f["venue_trade_id"]["value"],"venue_order":venue,"quantity":f["quantity"]["value"],"price":f["price"]["value"],"fees":fee_proof,"settlement":settlement,"valuation":valuation,"collateral":collateral});
                self.fill(&next)?;
                self.mark_margin(input)?;
            }
        }
        self.perp_mut()["broker_facts"][fact.identity()] = json!({"broker":p["broker"],"fee_assessment":next["fee_assessment"],"applied_at":input["time"]});
        self.perp_mut()["last_disposition"] = json!("APPLIED");
        Ok(())
    }
    pub(crate) fn checked_reference(
        &self,
        input: &Value,
        kind: &str,
    ) -> Result<OnlyReferencePriceFact, Error> {
        let payload = &input["payload"];
        row(payload, &["fact"])?;
        let fact = reference_fact(&self.config, &payload["fact"], kind)?;
        let visible = nanos(*fact.ts_init())?;
        let applied = uint(&input["time"])?;
        let exact_visibility = kind == "INDEX"
            || self.config.get("minute_input_pin").is_some()
            || self.is_versioned_mark(fact.fact_id());
        if visible > applied || exact_visibility && visible != applied {
            return Err(err(if kind == "MARK" {
                "EXECUTION_MARK_FUTURE"
            } else {
                "EXECUTION_INDEX_VISIBILITY"
            }));
        }
        Ok(fact)
    }

    fn is_versioned_mark(&self, fact_id: &str) -> bool {
        self.perpetual_market
            .as_ref()
            .expect("validated perpetual market")
            .ordinary_mark_origins
            .contains_key(fact_id)
    }

    pub(crate) fn mark_can_value_positions(
        &self,
        raw: &Value,
        economic_ns: u64,
        accounts: &[Value],
    ) -> Result<bool, Error> {
        if raw["revision"] == 0 || !self.is_versioned_mark(id(&raw["fact_id"])?) {
            return Ok(true);
        }
        for book in accounts {
            let updated = text(&book["snapshot"]["updated"])?
                .parse::<u64>()
                .map_err(|_| err("EXECUTION_PERPETUAL_TIME"))?;
            if updated > economic_ns {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // 传入 Some 时，原件核验或复核首轮已逐条确认 cut.contains 和非结算价。
    pub(crate) fn reference_update(
        &self,
        input: &Value,
        original: Option<&crate::MarketSourceCut>,
    ) -> Result<CheckedReference, Error> {
        let raw = &input["payload"]["fact"];
        // 当前切片已按完整身份和规范正文核实原件。冻结时每个槽、每个角色只有一条，
        // 且普通价无修订、事件与可见时刻相同，因此行号足以比较两次 MARK 的先后。
        let index = input["op"] == "INDEX";
        if let Some(applied) = &self.minute_marks
            && let Some(cut) = original
            && self
                .perpetual_market
                .as_ref()
                .is_some_and(|market| std::ptr::eq(market.cut.as_ref(), cut))
            && raw["kind"] == input["op"]
        {
            row(&input["payload"], &["fact"])?;
            let at = text(&raw["ts_init"])?.parse()?;
            let visible = nanos(at)?;
            if visible != uint(&input["time"])? {
                return Err(err(if index {
                    "EXECUTION_INDEX_VISIBILITY"
                } else {
                    "EXECUTION_MARK_FUTURE"
                }));
            }
            if index {
                return Ok(CheckedReference::Index);
            }
            let slot = applied.index(visible)?;
            return Ok(if applied.contains(slot) {
                CheckedReference::DuplicateMark
            } else {
                CheckedReference::Mark {
                    at,
                    advances: slot >= applied.through,
                }
            });
        }
        if index {
            self.checked_reference(input, "INDEX")?;
            return Ok(CheckedReference::Index);
        }
        let m = self.checked_reference(input, "MARK")?;
        if let Some(original) = self.perp()["marks"].get(m.fact_id()) {
            if original != raw {
                return Err(err("EXECUTION_MARK_CONFLICT"));
            }
            return Ok(CheckedReference::DuplicateMark);
        }
        if let Some(applied) = &self.minute_marks
            && applied.contains(applied.index(uint(&input["time"])?)?)
        {
            if !self.funding_cut()?.contains(raw) {
                return Err(err("EXECUTION_MARK_CONFLICT"));
            }
            return Ok(CheckedReference::DuplicateMark);
        }
        let advances = self.mark_advances_current(
            &m,
            self.perp()["latest_mark"]
                .as_str()
                .map(|key| mark_fact(&self.config, &self.perp()["marks"][key]))
                .transpose()?
                .as_ref(),
        )?;
        Ok(CheckedReference::Mark {
            at: *m.ts_event(),
            advances,
        })
    }

    pub(crate) fn mark_advances_current(
        &self,
        mark: &OnlyReferencePriceFact,
        previous: Option<&OnlyReferencePriceFact>,
    ) -> Result<bool, Error> {
        let market = self
            .perpetual_market
            .as_ref()
            .expect("validated perpetual market");
        previous.map_or(Ok(true), |prior| market.mark_advances_current(mark, prior))
    }
    fn consume_mark(&mut self, input: &Value, at: u64, advances: bool) -> Result<bool, Error> {
        let raw = &input["payload"]["fact"];
        let exposure = self.position.current_exposure();
        let accounts = exposure["accounts"].as_array().expect("position accounts");
        if !advances || !self.mark_can_value_positions(raw, at, accounts)? {
            self.record_perpetual_mark(raw, advances)?;
            self.perp_mut()["last_disposition"] = json!("APPLIED");
            return Ok(false);
        }
        let n = &input["runtime_sequence"];
        let inst = &self.config["perpetual"]["instrument"];
        if !accounts.is_empty() {
            let info = json!({"schema_version":1,"valuation":raw["fact_id"],"version":n,"economic_version":self.account.snapshot()["economic_version"],"position_evidence":boundary(self.position.checkpoint_record())?.1,"marks":[{"schema_version":1,"instrument":inst,"mark":raw["value"]["value"],"precision":raw["value"]["precision"],"source_ref":raw["fact_id"],"family":"MARK","version":n,"time":at,"as_of_sequence":n}]});
            self.valuation(&expanded(input, info))?;
        }
        self.record_perpetual_mark(raw, true)?;
        self.perp_mut()["last_disposition"] = json!("APPLIED");
        let margin_changed = self.mark_margin(input)?;
        Ok(margin_changed || !accounts.is_empty())
    }
    pub(crate) fn record_perpetual_mark(
        &mut self,
        raw: &Value,
        advances: bool,
    ) -> Result<(), Error> {
        let id = id(&raw["fact_id"])?;
        if let Some(applied) = &mut self.minute_marks {
            let index = applied.index(nanos(text(&raw["ts_init"])?.parse()?)?)?;
            let applied = Arc::make_mut(applied);
            applied.bits[index / 64] |= 1 << (index % 64);
            applied.through = applied.through.max(index + 1);
            if !advances {
                return Ok(());
            }
            self.perp_mut()["marks"]
                .as_object_mut()
                .expect("mark map")
                .clear();
        }
        self.perp_mut()["marks"][id] = raw.clone();
        if advances {
            self.perp_mut()["latest_mark"] = json!(id);
        }
        Ok(())
    }
    fn mark_margin(&mut self, input: &Value) -> Result<bool, Error> {
        // 开仓、成交和撤单也会更新记录。即使数量相同，原文变化也要重新恢复。
        let record = &self.meta["margin_authority"];
        let (mut checkpoint, mut owner) = match self.working_margin.take() {
            Some((saved, owner))
                if saved == *record
                    && saved["config"] == crate::components::margin_config(&self.config) =>
            {
                (saved, owner)
            }
            _ => (record.clone(), self.margin_owner()?),
        };
        let effects = self.mark_margin_effects(input, &mut owner)?;
        if !effects.is_empty() {
            for effect in &effects {
                self.project_margin(input, effect)?;
            }
            checkpoint = owner.checkpoint();
            Arc::make_mut(&mut self.meta)["margin_authority"] = checkpoint.clone();
        }
        self.working_margin = Some((checkpoint, owner));
        Ok(!effects.is_empty())
    }
    pub(crate) fn mark_margin_effects(
        &self,
        input: &Value,
        owner: &mut onlyalpha_margin::Manager,
    ) -> Result<Vec<onlyalpha_margin::Effect>, Error> {
        let mark = self.current_mark(input)?;
        let price = nonnegative(&mark["value"]["value"])? * self.contract_multiplier()?;
        let mark_id = &mark["fact_id"];
        let unit = price.normalized().to_plain_string();
        let covered = boundary(
            owner.covers_open_notional(text(&self.config["perpetual"]["instrument"])?, &unit),
        )?;
        let mut gross = BigDecimal::zero();
        let mut effects = Vec::new();
        for state in owner.snapshots() {
            let open = nonnegative(&state["open"])?;
            if open.is_zero() {
                continue;
            }
            let gap = state.get("observation_gap").is_some();
            let (action, maintenance) = if !covered {
                if gap {
                    continue;
                }
                ("MARK_OUTSIDE_MODEL", Value::Null)
            } else {
                let before = self.requirements(&gross)?.1;
                gross += open * &price;
                let required = self.requirements(&gross)?.1 - before;
                if (!gap && required == nonnegative(&state["maintenance"])?)
                    || (gap && owner.observation_capacity_reached())
                {
                    continue;
                }
                let action = if owner.observation_capacity_reached() {
                    "MARK_UNAVAILABLE"
                } else {
                    "MARK_MAINTENANCE"
                };
                (action, json!(money(&required, self.precision)?))
            };
            let mut cmd = json!({"schema_version":2,"id":format!("MMARK-{}",hash(&json!([mark_id,state["id"],state["version"],action]))),"scope":state["scope"],"reservation":state["id"],"source_order":state["order"],"source_trade":null,"source_ref":format!("MSRC-{}",hash(&json!([mark_id,input["source_ref"],state["id"]]))),"mode":state["mode"],"isolation":state["isolation"],"position_side":state["position_side"],"action":action,"quantity":state["open"],"quantity_precision":state["quantity_precision"],"marked_unit_notional":unit,"amount":money(&BigDecimal::zero(),self.precision)?,"maintenance":maintenance,"time":input["time"],"expected_version":state["version"],"before_hash":hash(&state)});
            cmd["source_fingerprint"] = json!(hash(&cmd));
            effects.push(boundary(owner.apply(&cmd))?);
        }
        Ok(effects)
    }
    fn checked_funding_input(
        &self,
        input: &Value,
        cut: &crate::MarketSourceCut,
    ) -> Result<OnlyFundingRateFact, Error> {
        let p = &input["payload"];
        let raw = &p["fact"];
        let mark_id = id(&p["mark_fact_id"])?;
        let marks = &self.perp()["marks"];
        let latest = self.perp()["latest_mark"]
            .as_str()
            .filter(|_| p.get("mark_fact").is_some())
            .map(|key| mark_fact(&self.config, &marks[key]))
            .transpose()?;
        let f = validate_funding_input(
            &self.config,
            input,
            cut,
            marks.get(mark_id),
            latest.as_ref(),
        )?;
        if let Some(old) = self.perp()["funding"].get(f.fact_id()) {
            if old["fact"] != *raw
                || old["mark_fact_id"] != mark_id
                || old.get("mark_fact") != p.get("mark_fact")
            {
                return Err(err("EXECUTION_FUNDING_CONFLICT"));
            }
        } else if !self.perp()["boundaries"][&funding_slot_key(cut, raw)?].is_null() {
            return Err(err("EXECUTION_FUNDING_BOUNDARY"));
        }
        Ok(f)
    }
    fn consume_funding(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        let raw = &p["fact"];
        let cut = self.funding_cut()?;
        let f = self.checked_funding_input(input, &cut)?;
        if self.perp()["funding"].get(f.fact_id()).is_some() {
            self.perp_mut()["last_disposition"] = json!("DUPLICATE");
            return Ok(());
        }
        let boundary_time = funding_slot_key(&cut, raw)?;
        let mark_id = id(&p["mark_fact_id"])?;
        let effect = boundary(self.position.funding(
            &cut,
            &json!({"schema_version":1,"mark":mark_id,"funding":f.fact_id()}),
        ))?;
        let flow = effect.record().clone();
        let ac = self.command(input, "ECONOMIC", Value::Null, 0);
        let lc = self.ledger_command(input, "FUNDING", Value::Null, 0);
        if boundary(Arc::make_mut(&mut self.account).apply_funding(&ac, &effect))?.status
            != onlyalpha_account::Status::Applied
            || boundary(Arc::make_mut(&mut self.ledger).apply_funding(&lc, &effect))?.status
                != onlyalpha_strategy_ledger::Status::Applied
        {
            return Err(err("EXECUTION_FUNDING_PROJECTION"));
        }
        let mut row = json!({"fact":raw,"mark_fact_id":mark_id,"cashflow":flow});
        if let Some(mark) = p.get("mark_fact") {
            row["mark_fact"] = mark.clone();
            row["applied_at"] = input["time"].clone();
        }
        self.perp_mut()["funding"][f.fact_id()] = row;
        self.perp_mut()["boundaries"][&boundary_time] = json!(f.fact_id());
        self.perp_mut()["last_disposition"] = json!("APPLIED");
        Ok(())
    }
}
