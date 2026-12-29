//! 原模拟场所轨迹的只读恢复。原始 Bar 按冻结序号和正文摘要核对。
use crate::{
    Error, Fact, Scope,
    model::{err, fp, id, row, sha, text},
    source::{SourceHistory, SourceStep, SourceTimeline},
};
use onlyalpha_domain::{
    base::OnlyDomainModel, funding::FundingCutoff, market::OnlyBar, time::OnlyTimestamp,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

const TRACE_BYTES: usize = 128 * 1024 * 1024;

/// Encode and hash the original trace, including its Runtime application anchors when present.
/// The sink binds the returned digest to the same frozen Run.
pub fn encode_funding_trace_with_application_order(
    binding: &Value,
    head: &str,
    steps: impl Iterator<Item = Value>,
    order: Option<&FiniteApplicationOrder>,
) -> Result<(Vec<u8>, String), Error> {
    encode_source_trace(binding, head, steps, order, None)
}

/// Retain the original spot venue and its completed protocol journal in one artifact.
/// The sink binds the returned digest to the same frozen Run.
pub fn encode_spot_source_trace(
    binding: &Value,
    head: &str,
    steps: impl Iterator<Item = Value>,
    order: Option<&FiniteApplicationOrder>,
    protocol_head: &str,
) -> Result<(Vec<u8>, String), Error> {
    fp(&json!(protocol_head))?;
    if crate::finite::next_open_binding(binding) {
        let mut out = Vec::new();
        write_spot_source_trace(&mut out, binding, head, steps, order, protocol_head)
            .map_err(|_| err("BROKER_FUNDING_TRACE_ENCODING"))?;
        let digest = sha(&out);
        return Ok((out, digest));
    }
    // 分币种现货与资金费仍沿用原恢复契约。
    encode_source_trace(binding, head, steps, order, Some(protocol_head))
}

/// 按版本 3 的规范字段顺序输出，不把所有来源步骤聚合成一个 JSON 值。
pub fn write_spot_source_trace(
    mut out: impl std::io::Write,
    binding: &Value,
    head: &str,
    steps: impl Iterator<Item = Value>,
    order: Option<&FiniteApplicationOrder>,
    protocol_head: &str,
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let invalid = || Error::from(ErrorKind::InvalidData);
    let mut steps = steps.peekable();
    if steps.peek().is_none() || fp(&json!(protocol_head)).is_err() {
        return Err(invalid());
    }
    out.write_all(b"{\"application_order\":")?;
    match order {
        Some(order) => order.write_record(&mut out)?,
        None => out.write_all(b"null")?,
    }
    out.write_all(b",\"binding\":")?;
    onlyalpha_json::validate_record(binding).map_err(|_| invalid())?;
    serde_json::to_writer(&mut out, binding)?;
    out.write_all(b",\"head\":")?;
    serde_json::to_writer(&mut out, head)?;
    out.write_all(b",\"protocol_head\":")?;
    serde_json::to_writer(&mut out, protocol_head)?;
    out.write_all(b",\"schema_version\":3,\"steps\":[")?;
    for (i, value) in steps.enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        onlyalpha_json::validate_record(&value).map_err(|_| invalid())?;
        serde_json::to_writer(&mut out, &value)?;
    }
    out.write_all(b"]}")
}

fn encode_source_trace(
    binding: &Value,
    head: &str,
    steps: impl Iterator<Item = Value>,
    order: Option<&FiniteApplicationOrder>,
    protocol_head: Option<&str>,
) -> Result<(Vec<u8>, String), Error> {
    // 逐步执行原有的 JSON 值转换，避免组装封套时同时保留两份完整轨迹。
    let steps = steps.map(|step| json!(step)).collect::<Vec<_>>();
    if steps.is_empty() {
        return Err(err("BROKER_FUNDING_TRACE_MISSING"));
    }
    let mut body = json!({"schema_version":1,"binding":binding,"head":head});
    body["steps"] = Value::Array(steps);
    if let Some(protocol_head) = protocol_head {
        body["schema_version"] = json!(3);
        body["protocol_head"] = json!(protocol_head);
        body["application_order"] = order.map_or(Value::Null, FiniteApplicationOrder::record);
    } else if let Some(order) = order {
        body["schema_version"] = json!(2);
        body["application_order"] = order.record();
    }
    let bytes = onlyalpha_json::encode_record(&body, TRACE_BYTES)
        .map_err(|_| err("BROKER_FUNDING_TRACE_ENCODING"))?;
    let digest = sha(&bytes);
    Ok((bytes, digest))
}

/// Compact original Runtime positions relative to the verified Broker source chain.
/// A position of zero is before the first source step.
pub struct FiniteApplicationOrder {
    configuration: String,
    input_pin: String,
    anchors: Vec<(u64, String, String)>,
}

impl FiniteApplicationOrder {
    pub fn new(configuration: &str, input_pin: &str) -> Result<Self, Error> {
        fp(&json!(configuration))?;
        fp(&json!(input_pin))?;
        Ok(Self {
            configuration: configuration.into(),
            input_pin: input_pin.into(),
            anchors: Vec::new(),
        })
    }

    pub fn matches_run(&self, configuration: &str, input_pin: &str) -> bool {
        self.configuration == configuration && self.input_pin == input_pin
    }

    pub fn anchors(&self) -> &[(u64, String, String)] {
        &self.anchors
    }

    pub fn push(&mut self, source_step: u64, identity: &str, content: &str) -> Result<(), Error> {
        if self
            .anchors
            .last()
            .is_some_and(|(step, _, _)| *step > source_step)
        {
            return Err(err("BROKER_FUNDING_TRACE_APPLICATION_ORDER"));
        }
        id(&json!(identity))?;
        fp(&json!(content))?;
        self.anchors
            .push((source_step, identity.into(), content.into()));
        Ok(())
    }

    /// 按原始字段次序写入已验证的应用锚点，避免建立锚点数组的第二份副本。
    fn write_record(&self, mut out: impl std::io::Write) -> std::io::Result<()> {
        out.write_all(b"{\"anchors\":")?;
        serde_json::to_writer(&mut out, &self.anchors)?;
        out.write_all(b",\"configuration\":")?;
        serde_json::to_writer(&mut out, &self.configuration)?;
        out.write_all(b",\"input_pin\":")?;
        serde_json::to_writer(&mut out, &self.input_pin)?;
        out.write_all(b"}")
    }
    pub fn record(&self) -> Value {
        json!({"configuration":self.configuration,"input_pin":self.input_pin,"anchors":self.anchors})
    }

    fn read(value: &Value, last_source_step: u64) -> Result<Self, Error> {
        row(value, &["configuration", "input_pin", "anchors"])?;
        let mut order = Self::new(fp(&value["configuration"])?, fp(&value["input_pin"])?)?;
        let invalid = || err("BROKER_FUNDING_TRACE_APPLICATION_ORDER");
        for anchor in value["anchors"].as_array().ok_or_else(invalid)? {
            let parts = anchor
                .as_array()
                .filter(|v| v.len() == 3)
                .ok_or_else(invalid)?;
            let position = parts[0]
                .as_u64()
                .filter(|n| *n <= last_source_step)
                .ok_or_else(invalid)?;
            order.push(position, id(&parts[1])?, fp(&parts[2])?)?;
        }
        Ok(order)
    }
}

/// Verified original Broker source for a completed finite run.
pub struct FundingSourceTrace {
    timeline: SourceTimeline,
    market_window: Range<u64>,
    market_bar_count: u64,
    market_openings: BTreeSet<u64>,
    originals: BTreeMap<String, OriginalVenueFact>,
    application_order: Option<FiniteApplicationOrder>,
    protocol_head: Option<String>,
    bar_steps: BTreeMap<u64, u64>,
    clock_steps: BTreeMap<u64, u64>,
    reference_steps: BTreeMap<u64, u64>,
    command_steps: BTreeMap<String, u64>,
    drain_at: Option<u64>,
}

struct OriginalVenueFact {
    fact: Fact,
    stream_at: u64,
    publication: Option<(u64, u64)>,
}

impl FundingSourceTrace {
    /// Read the retained bytes against the input's independently pinned digest
    /// and original venue binding. The caller supplies only original frozen Bars.
    pub fn read<'a>(
        bytes: &[u8],
        expected_digest: &str,
        expected_binding: &str,
        mut bar_at: impl FnMut(u64) -> Option<&'a OnlyBar>,
    ) -> Result<Self, Error> {
        if bytes.is_empty() {
            return Err(err("BROKER_FUNDING_TRACE_MISSING"));
        }
        if bytes.len() > TRACE_BYTES || sha(bytes) != expected_digest {
            return Err(err("BROKER_FUNDING_TRACE_DIGEST"));
        }
        let body = onlyalpha_json::parse_record(bytes, TRACE_BYTES)
            .map_err(|_| err("BROKER_FUNDING_TRACE_ENCODING"))?;
        let version = body["schema_version"].as_u64();
        match version {
            Some(1) => row(&body, &["schema_version", "binding", "head", "steps"])?,
            Some(2) => row(
                &body,
                &[
                    "schema_version",
                    "binding",
                    "head",
                    "steps",
                    "application_order",
                ],
            )?,
            Some(3) => row(
                &body,
                &[
                    "schema_version",
                    "binding",
                    "head",
                    "steps",
                    "application_order",
                    "protocol_head",
                ],
            )?,
            _ => return Err(err("BROKER_FUNDING_TRACE_VERSION")),
        }
        let expected_head = fp(&body["head"])?;
        let protocol_head = body.get("protocol_head").map(fp).transpose()?;
        let binding = &body["binding"];
        let scope = Scope::decode(&binding["scope"])?;
        let mut timeline = SourceTimeline::new(scope, binding, expected_binding)?;
        let steps = body["steps"]
            .as_array()
            .filter(|steps| !steps.is_empty())
            .ok_or_else(|| err("BROKER_FUNDING_TRACE_MISSING"))?;
        let mut originals = BTreeMap::<String, OriginalVenueFact>::new();
        let mut next_bar = 1;
        let mut market_window: Option<Range<u64>> = None;
        let mut market_openings = BTreeSet::new();
        let mut bar_steps = BTreeMap::new();
        let mut clock_steps = BTreeMap::new();
        let mut reference_steps = BTreeMap::new();
        let mut command_steps = BTreeMap::new();
        let mut drain_at = None;
        for step in steps {
            row(
                step,
                &[
                    "schema_version",
                    "sequence",
                    "previous",
                    "hash",
                    "action",
                    "born",
                    "protocol",
                    "dispatch",
                ],
            )?;
            if step["schema_version"] != 1 {
                return Err(err("BROKER_FUNDING_TRACE_VERSION"));
            }
            let sequence = step["sequence"]
                .as_u64()
                .ok_or_else(|| err("BROKER_FUNDING_TRACE_STEP"))?;
            let action = &step["action"];
            let input = source_input(action, |sequence| {
                let bar = bar_at(sequence)?;
                let nanoseconds =
                    |time| u64::try_from(OnlyTimestamp::from_datetime(time).unix_nanos()).ok();
                let (start, end) = (nanoseconds(*bar.bar_start())?, nanoseconds(*bar.bar_end())?);
                if sequence != next_bar
                    || market_window
                        .as_ref()
                        .is_some_and(|window| start < window.end)
                {
                    return None;
                }
                match &mut market_window {
                    Some(window) => window.end = end,
                    None => market_window = Some(start..end),
                }
                market_openings.insert(start);
                next_bar += 1;
                Some(bar)
            })?;
            let witness = if step["protocol"].is_null() {
                None
            } else {
                Some(fp(&step["protocol"])?)
            };
            let born = step["born"]
                .as_array()
                .ok_or_else(|| err("BROKER_FUNDING_TRACE_BIRTH"))?;
            let born = born
                .iter()
                .map(|item| {
                    row(item, &["fact", "stream_at"])?;
                    Ok((Fact::decode(&item["fact"])?, item["stream_at"].clone()))
                })
                .collect::<Result<Vec<_>, Error>>()?;
            timeline.accept_step(
                SourceStep {
                    sequence,
                    previous: fp(&step["previous"])?,
                    input: &input,
                    fact_count: born.len() as u64,
                    hash: fp(&step["hash"])?,
                    protocol_hash: witness,
                },
                &born,
            )?;
            let visible = timeline.visible_at_ns()?;
            if timeline.uses_cross_reductions() {
                if step["action"]["kind"] == "COMMAND" {
                    verify_cross_dispatch(step, visible)?;
                } else if !step["dispatch"].is_null() {
                    return Err(err("BROKER_CROSS_DISPATCH"));
                }
            }
            match input[0].as_str() {
                Some("BAR") => {
                    bar_steps.entry(visible).or_insert(sequence);
                }
                Some("CLOCK") => {
                    clock_steps.entry(visible).or_insert(sequence);
                }
                Some("REFERENCE") => {
                    reference_steps.insert(visible, sequence);
                }
                Some("COMMAND" | "NOT_READY") => {
                    let entry = command_steps.entry(id(&input[1]["command_id"])?.to_owned());
                    if *entry.or_insert(sequence) != sequence && timeline.uses_cross_reductions() {
                        return Err(err("BROKER_CROSS_DISPATCH"));
                    }
                }
                Some("DRAIN") => drain_at = Some(visible),
                Some("PUBLISHED") => {
                    if !born.is_empty() {
                        return Err(err("BROKER_FUNDING_TRACE_PUBLICATION"));
                    }
                    let identity = id(&input[1])?;
                    let original = originals
                        .get_mut(identity)
                        .filter(|original| {
                            input[2] == original.fact.fingerprint()
                                && original.publication.is_none()
                                && visible >= original.stream_at
                        })
                        .ok_or_else(|| err("BROKER_FUNDING_TRACE_PUBLICATION"))?;
                    timeline.observe(&original.fact)?;
                    original.publication = Some((visible, sequence));
                }
                _ => {}
            }
            for (fact, stream_at) in born {
                match fact.value["kind"].as_str() {
                    Some("ACCEPTED" | "TRADE" | "CANCELLED" | "REJECTED" | "EXPIRED") => (),
                    Some("FILLED") if version == Some(3) => (),
                    _ => return Err(err("BROKER_FUNDING_TRACE_BIRTH")),
                }
                let stream_at = stream_at
                    .as_u64()
                    .ok_or_else(|| err("BROKER_FUNDING_TRACE_BIRTH"))?;
                let identity = fact.identity().to_owned();
                let original = OriginalVenueFact {
                    fact,
                    stream_at,
                    publication: None,
                };
                if originals.insert(identity, original).is_some() {
                    return Err(err("BROKER_FUNDING_TRACE_BIRTH"));
                }
            }
        }
        if timeline.head() != expected_head {
            return Err(err("BROKER_FUNDING_TRACE_HEAD"));
        }
        let application_order = body
            .get("application_order")
            .filter(|value| version != Some(3) || !value.is_null())
            .map(|value| FiniteApplicationOrder::read(value, timeline.sequence()))
            .transpose()?;
        Ok(Self {
            timeline,
            market_window: market_window.ok_or_else(|| err("BROKER_FUNDING_TRACE_BAR"))?,
            market_bar_count: next_bar - 1,
            market_openings,
            originals,
            application_order,
            protocol_head: protocol_head.map(str::to_owned),
            bar_steps,
            clock_steps,
            reference_steps,
            command_steps,
            drain_at,
        })
    }

    /// First original Bar start through the exclusive last closed Bar end.
    pub fn economic_market_window(&self) -> Range<u64> {
        self.market_window.clone()
    }

    /// Number of consecutive original frozen Bars consumed by the venue.
    pub fn market_bar_count(&self) -> u64 {
        self.market_bar_count
    }

    /// Whether an original frozen Bar opened at this economic time, in Unix nanoseconds.
    pub fn has_market_opening(&self, at: u64) -> bool {
        self.market_openings.contains(&at)
    }

    /// Final hash of all verified source steps, including the suffix after settlement.
    pub fn head(&self) -> &str {
        self.timeline.head()
    }

    /// Completed protocol journal head retained with the original spot trace.
    pub fn protocol_head(&self) -> Option<&str> {
        self.protocol_head.as_deref()
    }

    pub fn drain_at_ns(&self) -> Option<u64> {
        self.drain_at
    }

    pub fn application_order(&self) -> Option<&FiniteApplicationOrder> {
        self.application_order.as_ref()
    }

    pub fn bar_step_at(&self, visible: u64) -> Option<u64> {
        self.bar_steps.get(&visible).copied()
    }

    pub fn clock_step_at(&self, visible: u64) -> Option<u64> {
        self.clock_steps.get(&visible).copied()
    }

    /// 独立参考价或资金费触发减仓时，场所仅推进可见时间的唯一原件序号。
    pub fn reference_step_at(&self, visible: u64) -> Option<u64> {
        self.reference_steps.get(&visible).copied()
    }

    /// 用于核对应用顺序中引用的减仓时刻是否覆盖全部独立可见时间步。
    pub fn reference_step_count(&self) -> usize {
        self.reference_steps.len()
    }

    /// 按核验过的场所配置识别全仓减仓模型，与本次是否实际触发无关。
    pub fn uses_cross_reductions(&self) -> bool {
        self.timeline.uses_cross_reductions()
    }

    pub fn command_step(&self, identity: &str) -> Option<u64> {
        self.command_steps.get(identity).copied()
    }

    pub fn publication_step(&self, identity: &str) -> Option<u64> {
        self.originals
            .get(identity)?
            .publication
            .map(|(_, step)| step)
    }

    /// Original venue identity, canonical fact and first publication time in Unix nanoseconds.
    /// Every fact born in a completed result must have been published.
    pub fn completed_venue_facts(
        &self,
    ) -> impl Iterator<Item = Result<(&str, &Value, u64), Error>> {
        self.originals.iter().map(|(identity, original)| {
            let (published_at, _) = original
                .publication
                .ok_or_else(|| err("BROKER_SOURCE_OBSERVATION_MISSING"))?;
            Ok((identity.as_str(), &original.fact.value, published_at))
        })
    }

    /// Recompute scope, bucket membership and the first closed and visible prefix.
    pub fn funding_history_at(
        &self,
        cutoff: &FundingCutoff,
        visible: u64,
    ) -> Result<SourceHistory, Error> {
        let history = self.timeline.funding_history_at(cutoff, visible)?;
        history.require_funding_observations()?;
        Ok(history)
    }
}

/// 复核下一开盘整笔成交的 V3 来源链。收盘只存原柱摘要，故只核对该步的
/// 引用和前后链接；有原柱时仍须用 FundingSourceTrace::read 核对完整输入。
pub fn verify_next_open_source(
    source: &Value,
    expected_binding: &str,
    summary: &Value,
    protocol: &[Value],
) -> Result<(), Error> {
    use crate::source::source_step_digest;
    let invalid = || err("BROKER_NEXT_OPEN_TRACE");
    row(
        source,
        &[
            "schema_version",
            "binding",
            "steps",
            "application_order",
            "head",
            "protocol_head",
        ],
    )?;
    let binding = &source["binding"];
    if source["schema_version"] != 3
        || !source["application_order"].is_null()
        || !crate::finite::next_open_binding(binding)
        || crate::digest(binding) != expected_binding
        || source["protocol_head"] != summary["head"]
    {
        return Err(invalid());
    }
    let scope = Scope::decode(&binding["scope"])?;
    crate::protocol::verify_next_open_journal(&scope, protocol, summary)?;
    let steps = source["steps"].as_array().ok_or_else(invalid)?;
    let head = fp(&source["head"])?;
    let mut previous = expected_binding;
    let mut now = 0.into();
    let (records, remainder) = protocol.as_chunks::<7>();
    let mut journal = records.iter();
    let mut pending = std::collections::VecDeque::new();
    let mut opening = None;
    let mut dispatched = false;
    let mut bars = 0;
    for (index, step) in steps.iter().enumerate() {
        row(
            step,
            &[
                "schema_version",
                "sequence",
                "previous",
                "hash",
                "action",
                "born",
                "protocol",
                "dispatch",
            ],
        )?;
        let action = &step["action"];
        let kind = text(&action["kind"])?;
        let born = step["born"].as_array().ok_or_else(invalid)?;
        let digest = fp(&step["hash"])?;
        if step["schema_version"] != 1
            || step["sequence"] != index + 1
            || step["previous"] != previous
            || (kind != "COMMAND" && (!born.is_empty() || !step["dispatch"].is_null()))
            || (kind != "PUBLISHED" && !pending.is_empty())
            || (kind == "CLOCK") != (index + 1 == steps.len())
        {
            return Err(invalid());
        }
        let mut outputs = String::new();
        let witness = match kind {
            "OPEN" if opening.is_none() && action["sequence"] == bars + 1 => {
                opening = Some(&action["bar_start"]);
                dispatched = false;
                None
            }
            "COMMAND" if !dispatched && born.len() == 2 && action["ready"] == true => {
                let at = opening.ok_or_else(invalid)?;
                dispatched = true;
                let rows = journal.next().ok_or_else(invalid)?;
                let (links, witness) = next_open_dispatch(step, at, rows, born, &mut pending)?;
                outputs = links;
                Some(witness)
            }
            "PUBLISHED" => {
                let (fact, witness) = pending.pop_front().ok_or_else(invalid)?;
                if action["identity"] != fact.identity() || action["content"] != fact.fingerprint()
                {
                    return Err(invalid());
                }
                Some(witness)
            }
            "BAR_REFERENCE" if opening.is_some() => {
                row(action, &["kind", "sequence", "content"])?;
                fp(&action["content"])?;
                bars += 1;
                if action["sequence"] != bars || !step["protocol"].is_null() {
                    return Err(invalid());
                }
                opening = None;
                previous = digest;
                continue;
            }
            "CLOCK" if bars > 0 && opening.is_none() => None,
            _ => return Err(invalid()),
        };
        let input = source_input(action, |_| None)?;
        now = crate::source::source_input_time(&now, &scope, &input)?;
        if step["protocol"] != json!(witness)
            || digest
                != source_step_digest(
                    previous,
                    (index + 1) as u64,
                    &input,
                    born.len() as u64,
                    &outputs,
                    witness.as_deref(),
                )
        {
            return Err(invalid());
        }
        previous = digest;
    }
    if steps.is_empty() || previous != head || journal.next().is_some() || !remainder.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

fn verify_cross_dispatch(step: &Value, visible: u64) -> Result<(), Error> {
    let invalid = || err("BROKER_CROSS_DISPATCH");
    let action = &step["action"];
    let command = &action["command"];
    let dispatch = &step["dispatch"];
    row(dispatch, &["record", "admitted_at", "outcome"]).map_err(|_| invalid())?;
    let record = &dispatch["record"];
    crate::Record::verify_hash(record).map_err(|_| invalid())?;
    // CROSS 零延迟。派发记录紧随意图，来源步的时刻必须是原准入时刻。
    if action["ready"] != true
        || dispatch["outcome"] != "RECEIVED"
        || dispatch["admitted_at"] != visible
        || record["sequence"] == 1
        || record["scope"] != command["scope"]
        || record["event"] != json!({"kind":"DISPATCHED","command_id":command["command_id"]})
        || step["protocol"]
            != crate::source::source_dispatch_digest(
                &record["hash"],
                &dispatch["admitted_at"],
                "RECEIVED",
            )
    {
        return Err(invalid());
    }
    Ok(())
}

fn next_open_dispatch(
    step: &Value,
    at: &Value,
    rows: &[Value],
    born: &[Value],
    pending: &mut std::collections::VecDeque<(Fact, String)>,
) -> Result<(String, String), Error> {
    let invalid = || err("BROKER_NEXT_OPEN_DISPATCH");
    let action = &step["action"];
    let mut outputs = String::new();
    let dispatch = &step["dispatch"];
    row(dispatch, &["record", "admitted_at", "outcome"])?;
    if !rows
        .iter()
        .zip([
            "INTENT",
            "DISPATCHED",
            "RESULT",
            "INGRESS",
            "INGRESS",
            "ACK",
            "ACK",
        ])
        .all(|(row, kind)| row["event"]["kind"] == kind)
        || dispatch["record"] != rows[1]
        || dispatch["admitted_at"] != *at
        || dispatch["outcome"] != "RECEIVED"
        || rows[2]["event"]["result"] != dispatch["outcome"]
        || rows[0]["event"]["intent"]["command"] != action["command"]
        || rows[0]["event"]["admitted_at"] != *at
    {
        return Err(invalid());
    }
    for (i, item) in born.iter().enumerate() {
        row(item, &["fact", "stream_at"])?;
        let fact = Fact::decode(&item["fact"])?;
        let ingress = &rows[3 + i];
        if item["stream_at"] != *at
            || item["fact"]["ts_event"] != *at
            || rows[5 + i]["event"]["receipt"]["identity"] != fact.identity()
            || item["fact"]["kind"] != ["ACCEPTED", "TRADE"][i]
            || !matches!(ingress["event"]["facts"].as_array().map(Vec::as_slice),Some([f]) if f == &item["fact"])
        {
            return Err(invalid());
        }
        outputs = crate::source::source_fact_link(&outputs, &fact, at);
        pending.push_back((fact, crate::digest(&json!([ingress["hash"], null]))));
    }
    let witness = crate::source::source_dispatch_digest(&rows[1]["hash"], at, "RECEIVED");
    Ok((outputs, witness))
}

fn source_input<'a>(
    action: &Value,
    mut bar_at: impl FnMut(u64) -> Option<&'a OnlyBar>,
) -> Result<Value, Error> {
    let kind = text(&action["kind"])?;
    match kind {
        "CLOCK" | "DRAIN" | "REFERENCE" => {
            row(action, &["kind", "at"])?;
            Ok(json!([kind, action["at"]]))
        }
        "OPEN" => {
            row(
                action,
                &["kind", "sequence", "bar_start", "instrument", "open"],
            )?;
            Ok(json!([
                kind,
                action["sequence"],
                action["bar_start"],
                action["instrument"],
                action["open"]
            ]))
        }
        "BAR_REFERENCE" => {
            row(action, &["kind", "sequence", "content"])?;
            let sequence = action["sequence"]
                .as_u64()
                .ok_or_else(|| err("BROKER_FUNDING_TRACE_BAR"))?;
            let bar = bar_at(sequence)
                .map(OnlyDomainModel::to_record)
                .filter(|bar| action["content"] == crate::digest(bar))
                .ok_or_else(|| err("BROKER_FUNDING_TRACE_BAR"))?;
            Ok(json!(["BAR", sequence, bar]))
        }
        "COMMAND" => {
            row(action, &["kind", "ready", "command"])?;
            let name = match action["ready"].as_bool() {
                Some(true) => kind,
                Some(false) => "NOT_READY",
                None => return Err(err("BROKER_FUNDING_TRACE_ACTION")),
            };
            Ok(json!([name, action["command"]]))
        }
        "PUBLISHED" => {
            row(action, &["kind", "identity", "content"])?;
            Ok(json!([kind, action["identity"], action["content"]]))
        }
        _ => Err(err("BROKER_FUNDING_TRACE_ACTION")),
    }
}
