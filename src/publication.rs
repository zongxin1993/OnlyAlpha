//! 单日因子研究、现货及 USD-M 线性永续回测的正式成员。只有 Worker 能提供回收后的完成证明。
use crate::{
    admission,
    storage::{self, sha256_hex},
};
use onlyalpha_json::{Value, compact_text, json, record_fields};
use onlyalpha_wasm_host::is_valid_sha256_hex as pin;
use std::collections::BTreeMap;

mod analysis;

#[cfg(test)]
fn test_projection() -> crate::memory::MemoryReservation {
    report_manager()
        .try_reserve(crate::memory::MemoryCharge::default())
        .unwrap()
}
mod curve;
mod daily;
mod divergence;
pub(crate) use divergence::Trace;
mod signals;
mod study;
pub(crate) use curve::CurveRisk;
pub(crate) use study::{Signals, Study};
#[cfg(test)]
pub(crate) use study::{describe, project};
mod minute;
#[cfg(test)]
pub(crate) use minute::{check_minute_report, check_signal_page};
mod pages;
mod payload;
pub(crate) use payload::Payload;
mod research;
mod spot;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use spot::check_probe;
mod query;
mod reader;
pub(crate) use query::{
    BacktestRead, ResearchComparison, charge_report, comparison_identity, read_backtest,
    read_member, read_signals, read_statistics, read_study, report_frame, report_manager,
    research_comparison, reserve_report, snapshot,
};
pub use reader::{Observation, Published, observe, observe_readonly, read};
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{minute_roundtrip, research_candidate, research_roundtrip};

// 0078 的单条物理记录限制。大回测成员分块，逻辑长度按实际内存核算。
pub(crate) const ROW_BYTES: usize = 128 << 20;
pub(crate) const DESCRIPTOR_LIMIT: usize = 8 << 10;
const RESEARCH: [&str; 4] = [
    "calculation_values",
    "causal_evidence",
    "research_report",
    "statistics",
];
const BACKTEST: [&str; 4] = [
    "causal_evidence",
    "close_curve",
    "economic_result",
    "execution_facts",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Denied,
    MissingEvidence,
    Unavailable,
    Integrity,
    Mismatch,
    Conflict,
    OwnershipLost,
    OutcomeUnknown,
    BudgetExceeded,
}

type Result<T> = std::result::Result<T, Error>;

pub(crate) struct Inputs {
    pub(crate) binding: Value,
    pub(crate) axis: Value,
}

impl Inputs {
    pub(crate) fn bytes(&self) -> usize {
        onlyalpha_json::compact_len(&self.binding) + onlyalpha_json::compact_len(&self.axis)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Member {
    pub(crate) key: String,
    pub(crate) descriptor: String,
    pub(crate) content: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum References {
    Research {
        scientific: String,
    },
    Backtest {
        evidence: String,
        determinism: String,
        strategy_definition: String,
    },
}

/// 只允许通过已收回的原进程及独立复算得到该对象。构造后不接受外部修改。
pub(crate) struct Prepared {
    pub(crate) members: Vec<Member>,
    pub(crate) references: References,
    pub(crate) binding_fingerprint: String,
    pub(crate) attempt: String,
    pub(crate) join: Value,
    pub(crate) inventory: storage::publication::Inventory,
    _verified: (),
}

impl Prepared {
    pub(crate) fn seal(
        inputs: Inputs,
        payload: Payload,
        host: crate::worker::Joined,
    ) -> Result<Self> {
        assemble(inputs, payload, host.into_record())
    }
}

pub(crate) fn member_bytes(lengths: impl IntoIterator<Item = usize>) -> Result<usize> {
    lengths.into_iter().try_fold(0usize, |n, len| {
        n.checked_add(len).ok_or(Error::BudgetExceeded)
    })
}

fn ensure(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::Mismatch) }
}

fn hash(v: &Value) -> String {
    onlyalpha_domain::execution_history::record_digest(v)
}
fn text(v: &Value) -> Result<&str> {
    v.as_str().filter(|s| !s.is_empty()).ok_or(Error::Integrity)
}
fn array(v: &Value) -> Result<&[Value]> {
    v.as_array().map(Vec::as_slice).ok_or(Error::Integrity)
}
fn parse(s: &str) -> Result<Value> {
    let limits = onlyalpha_domain::execution_history::checkpoint_limits(s.len());
    let work = s.len().checked_mul(64).ok_or(Error::BudgetExceeded)?;
    let v = onlyalpha_json::parse_value_with_work_limit(s.as_bytes(), &limits, work)
        .map_err(|_| Error::Integrity)?;
    onlyalpha_json::validate_record(&v).map_err(|_| Error::Integrity)?;
    ensure(onlyalpha_json::compact_matches(&v, s.as_bytes()))?;
    Ok(v)
}
fn fields(raw: &str, n: usize) -> Result<BTreeMap<String, &str>> {
    let f = record_fields(raw, n).map_err(|_| Error::Integrity)?;
    ensure(f.len() == n)?;
    Ok(f)
}
fn required<'a>(f: &BTreeMap<String, &'a str>, key: &str) -> Result<&'a str> {
    f.get(key).copied().ok_or(Error::MissingEvidence)
}
fn content<'a>(members: &'a [Member], key: &str) -> Result<&'a str> {
    members
        .iter()
        .find(|m| m.key == key)
        .map(|m| m.content.as_str())
        .ok_or(Error::MissingEvidence)
}
pub(crate) fn join(members: &[Member]) -> Result<Value> {
    parse(required(
        &fields(content(members, "causal_evidence")?, 5)?,
        "join",
    )?)
}

fn roles(binding: &Value) -> Result<[&'static str; 4]> {
    let roles = match text(&binding["kind"])? {
        "RESEARCH" => RESEARCH,
        "BACKTEST" => BACKTEST,
        _ => return Err(Error::Integrity),
    };
    let plan = &binding["result_plan"];
    ensure(plan["kind"] == binding["kind"] && array(&plan["members"])?.len() == 4)?;
    for (key, desc) in roles.iter().zip(array(&plan["members"])?) {
        let role = key.to_ascii_uppercase();
        let schema = admission::member_schema(&role).map_err(|_| Error::Integrity)?;
        let mut expected = json!({"key":key,"kind":role,"schema":schema,"rows":1,"axis":null});
        match *key {
            "execution_facts" => {
                expected["rows"] = Value::Null;
                expected["axis_rule"] =
                    json!(admission::execution_axis_rule().map_err(|_| Error::Integrity)?);
            }
            "close_curve" | "calculation_values" | "statistics" => {
                ensure(desc["rows"].as_u64().is_some_and(|v| v > 0) && pin(text(&desc["axis"])?))?;
                expected["rows"] = desc["rows"].clone();
                expected["axis"] = desc["axis"].clone();
            }
            _ => {}
        }
        ensure(desc == &expected)?;
    }
    Ok(roles)
}

fn member_links(members: &[Member]) -> Value {
    let mut links = json!({});
    for m in members.iter().filter(|m| m.key != "causal_evidence") {
        links[&m.key] = json!(sha256_hex(m.content.as_bytes()));
    }
    links
}

// 分段在交接过程中依次释放，正文直接移入正式成员。
fn assemble(inputs: Inputs, payload: Payload, joined: Value) -> Result<Prepared> {
    let Inputs { binding, axis } = inputs;
    let binding_fingerprint = hash(&binding);
    let attempt = text(&joined["attempt_id"])?.to_owned();
    let roles = roles(&binding)?;
    let research = roles == RESEARCH;
    let bodies = payload.into_bodies(research)?;
    let mut members = Vec::with_capacity(roles.len());
    for ((key, plan), mut content) in roles
        .into_iter()
        .zip(array(&binding["result_plan"]["members"])?)
        .zip(bodies)
    {
        if key == "research_report" {
            let mut report = parse(&content)?;
            ensure(report.is_object())?;
            report["scientific_plan"] = json!(research::plan(&binding)?);
            content = compact_text(&report);
        }
        members.push(Member {
            key: key.to_owned(),
            descriptor: compact_text(plan),
            content,
        });
    }
    let links = member_links(&members);
    let prefix = format!(
        r#"{{"axis":{},"binding":"{}","body":"#,
        compact_text(&axis),
        binding_fingerprint,
    );
    let suffix = format!(
        r#","join":{},"members":{}}}"#,
        compact_text(&joined),
        compact_text(&links)
    );
    let cause = &mut members[if research { 1 } else { 0 }].content;
    let extra = prefix
        .len()
        .checked_add(suffix.len())
        .ok_or(Error::BudgetExceeded)?;
    cause
        .try_reserve_exact(extra)
        .map_err(|_| Error::BudgetExceeded)?;
    cause.insert_str(0, &prefix);
    cause.push_str(&suffix);
    let references = inspect(&binding, &members, true)?;
    if let Some(descriptor) = references.facts {
        members[3].descriptor = compact_text(&descriptor);
    }
    let inventory = storage::publication::inventory(&binding_fingerprint, &members)
        .map_err(|_| Error::Integrity)?;
    Ok(Prepared {
        members,
        references: references.ids,
        binding_fingerprint,
        attempt,
        join: joined,
        inventory,
        _verified: (),
    })
}

struct Checked {
    ids: References,
    facts: Option<Value>,
    statistics: Option<Value>,
}

pub(crate) fn verify_with_statistics(
    binding: &Value,
    members: &[Member],
) -> Result<(References, Option<Value>)> {
    let checked = inspect(binding, members, false)?;
    Ok((checked.ids, checked.statistics))
}

#[cfg(test)]
pub(crate) fn verify(binding: &Value, members: &[Member]) -> Result<References> {
    Ok(inspect(binding, members, false)?.ids)
}

fn inspect(binding: &Value, members: &[Member], preparing: bool) -> Result<Checked> {
    member_bytes(members.iter().map(|m| m.content.len()))?;
    let roles = roles(binding)?;
    ensure(members.len() == 4)?;
    for ((key, m), desc) in roles
        .into_iter()
        .zip(members)
        .zip(array(&binding["result_plan"]["members"])?)
    {
        ensure(key == m.key && (key == "execution_facts" || compact_text(desc) == m.descriptor))?;
    }
    let evidence = fields(content(members, "causal_evidence")?, 5)?;
    let joined = parse(required(&evidence, "join")?)?;
    ensure(
        joined["run_id"] == binding["scope"]["run_id"]
            && joined["generation"] == binding["runtime_generation"]
            && pin(text(&joined["generation"])?)
            && joined["attempt_number"].as_i64().is_some_and(|n| n > 0)
            && joined["fence"].as_i64().is_some_and(|n| n > 0)
            && joined.as_object().is_some_and(|j| j.len() == 6),
    )?;
    for key in ["run_id", "worker_id", "attempt_id"] {
        ensure(storage::uuid4(text(&joined[key])?))?;
    }
    let links = member_links(members);
    ensure(
        parse(required(&evidence, "binding")?)? == hash(binding)
            && parse(required(&evidence, "members")?)? == links,
    )?;
    let body = required(&evidence, "body")?;
    let axis = required(&evidence, "axis")?;
    if roles == RESEARCH {
        let scientific = research::inspect(binding, members, &parse(body)?, &parse(axis)?)?;
        Ok(Checked {
            ids: References::Research { scientific },
            facts: None,
            statistics: None,
        })
    } else {
        ensure(axis == "null")?;
        let checked = if binding.get("profile").is_some() {
            minute::inspect(binding, members, body, &links)?
        } else {
            spot::inspect(binding, members, body)?
        };
        if !preparing {
            ensure(
                compact_text(checked.facts.as_ref().ok_or(Error::Integrity)?)
                    == members[3].descriptor,
            )?;
        }
        Ok(checked)
    }
}
