//! 单日因子研究、现货及 USD-M 线性永续回测的正式成员。只有 Worker 能提供回收后的完成证明。
use crate::{
    admission,
    storage::{self, sha256_hex},
};
use onlyalpha_json::{Value, compact_bytes, compact_text, json, record_fields};
use onlyalpha_wasm_host::is_valid_sha256_hex as pin;
use std::collections::BTreeMap;

mod minute;
mod research;
mod spot;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use spot::check_probe;
mod query;
mod reader;
pub(crate) use query::{REPORT_FRAME, read_member, read_statistics, report_manager, snapshot};
pub use reader::{Observation, Published, observe, observe_readonly, read};
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::research_candidate;

pub(crate) const LIMIT: usize = 128 << 20;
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
        payload: String,
        host: crate::worker::Joined,
    ) -> Result<Self> {
        assemble(inputs, payload, host.into_record())
    }
}

fn total_bytes(lengths: impl IntoIterator<Item = usize>) -> Result<usize> {
    lengths.into_iter().try_fold(0usize, |n, len| {
        n.checked_add(len)
            .filter(|v| *v <= LIMIT)
            .ok_or(Error::BudgetExceeded)
    })
}

fn ensure(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::Mismatch) }
}

fn hash(v: &Value) -> String {
    sha256_hex(&compact_bytes(v))
}
fn text(v: &Value) -> Result<&str> {
    v.as_str().filter(|s| !s.is_empty()).ok_or(Error::Integrity)
}
fn array(v: &Value) -> Result<&[Value]> {
    v.as_array().map(Vec::as_slice).ok_or(Error::Integrity)
}
fn parse(s: &str) -> Result<Value> {
    if s.len() > LIMIT {
        return Err(Error::BudgetExceeded);
    }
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

// 只对已独立复算的规范正文做拆分，借用子项原文，避免构造整份回测的 JSON 树。
fn assemble(inputs: Inputs, payload: String, joined: Value) -> Result<Prepared> {
    let Inputs { binding, axis } = inputs;
    let binding_fingerprint = hash(&binding);
    let attempt = text(&joined["attempt_id"])?.to_owned();
    let roles = roles(&binding)?;
    let research = roles == RESEARCH;
    let raw = fields(&payload, if research { 4 } else { 5 })?;
    if !research {
        ensure(required(&raw, "schema_version")? == "1")?;
    }
    // 四件正文的保守下界。最终封套和研究计划加入后再按实际字节复核。
    total_bytes(
        raw.iter()
            .filter(|(k, _)| k.as_str() != "schema_version")
            .map(|(_, v)| v.len()),
    )?;
    let mut members = Vec::with_capacity(4);
    for (key, plan) in roles
        .into_iter()
        .zip(array(&binding["result_plan"]["members"])?)
    {
        let name = if research {
            key.to_ascii_uppercase()
        } else {
            key.to_owned()
        };
        let value = required(&raw, &name)?;
        let content = match key {
            "causal_evidence" => String::new(),
            "research_report" => {
                let mut report = parse(value)?;
                ensure(report.is_object())?;
                report["scientific_plan"] = json!(research::plan(&binding)?);
                compact_text(&report)
            }
            _ => value.to_owned(),
        };
        members.push(Member {
            key: key.to_owned(),
            descriptor: compact_text(plan),
            content,
        });
    }
    let cause = required(
        &raw,
        if research {
            "CAUSAL_EVIDENCE"
        } else {
            "causal_evidence"
        },
    )?;
    let links = member_links(&members);
    let envelope = format!(
        r#"{{"axis":{},"binding":"{}","body":{},"join":{},"members":{}}}"#,
        compact_text(&axis),
        binding_fingerprint,
        cause,
        compact_text(&joined),
        compact_text(&links)
    );
    let i = if research { 1 } else { 0 };
    members[i].content = envelope;
    drop(raw);
    drop(payload);
    total_bytes(members.iter().map(|m| m.content.len()))?;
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
    total_bytes(members.iter().map(|m| m.content.len()))?;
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
    ensure(
        parse(required(&evidence, "binding")?)? == hash(binding)
            && parse(required(&evidence, "members")?)? == member_links(members),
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
            minute::inspect(binding, members, body)?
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
