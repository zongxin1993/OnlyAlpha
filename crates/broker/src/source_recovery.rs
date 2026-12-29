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
    borrow::Borrow,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

const TRACE_BYTES: usize = 128 * 1024 * 1024;

fn minute_binding(binding: &Value) -> bool {
    binding["scope"]["runtime_kind"] == "BACKTEST"
        && matches!(
            binding["configuration"]["matching"]["type"].as_str(),
            Some("NEXT_BAR_CASH_SPOT" | "NEXT_BAR_LINEAR_PERPETUAL")
        )
}

struct TraceEnvelope<'a> {
    body: Value,
    steps: &'a str,
    anchors: &'a str,
}

fn trace_record(raw: &str, limit: usize) -> Result<Value, Error> {
    let bad = || err("BROKER_FUNDING_TRACE_ENCODING");
    let value = onlyalpha_json::parse_record(raw.as_bytes(), limit).map_err(|_| bad())?;
    if !onlyalpha_json::compact_matches(&value, raw.as_bytes()) {
        return Err(bad());
    }
    Ok(value)
}

// 仅已核对摘要和场所绑定的分钟轨迹可借用步骤和应用锚点数组。
// 两者都按原序逐项解码，其他字段仍分别受单件限额约束。
fn minute_envelope<'a>(
    bytes: &'a [u8],
    expected_binding: &str,
    field_limit: usize,
) -> Result<TraceEnvelope<'a>, Error> {
    let bad = || err("BROKER_FUNDING_TRACE_ENCODING");
    let mut fields =
        onlyalpha_json::record_fields(std::str::from_utf8(bytes).map_err(|_| bad())?, 6)
            .map_err(|_| bad())?;
    let steps = fields
        .remove("steps")
        .and_then(|s| s.strip_prefix('[')?.strip_suffix(']'))
        .filter(|s| !s.is_empty())
        .ok_or_else(bad)?;
    let order = fields.remove("application_order");
    let mut body = json!({"steps":[]});
    for (key, raw) in fields {
        body[key] = trace_record(raw, field_limit)?;
    }
    let binding = &body["binding"];
    if !minute_binding(binding) || crate::digest(binding) != expected_binding {
        return Err(err("BROKER_FUNDING_TRACE_DIGEST"));
    }
    let mut anchors = "";
    if let Some(raw) = order {
        body["application_order"] = if raw.starts_with('{') {
            let fields = onlyalpha_json::record_fields(raw, 3).map_err(|error| match error {
                onlyalpha_json::JsonError::ResourceLimit => err("BROKER_FIELDS"),
                _ => bad(),
            })?;
            let mut header = json!({});
            for (key, field) in fields {
                if key == "anchors"
                    && let Some(rows) = field.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                {
                    anchors = rows;
                    header[key] = json!([]);
                } else {
                    header[key] = trace_record(field, field_limit)?;
                }
            }
            header
        } else {
            trace_record(raw, field_limit)?
        };
    }
    Ok(TraceEnvelope {
        body,
        steps,
        anchors,
    })
}

fn trace_rows(mut rows: &str) -> impl Iterator<Item = Result<Value, Error>> + '_ {
    std::iter::from_fn(move || {
        if rows.is_empty() {
            return None;
        }
        let raw = std::mem::take(&mut rows);
        let bad = || err("BROKER_FUNDING_TRACE_ENCODING");
        Some((|| {
            let mut iter =
                serde_json::Deserializer::from_str(raw).into_iter::<&serde_json::value::RawValue>();
            let item = iter.next().ok_or_else(bad)?.map_err(|_| bad())?.get();
            let tail = &raw[iter.byte_offset()..];
            if !raw.starts_with(item) {
                return Err(bad());
            }
            if !tail.is_empty() {
                rows = tail
                    .strip_prefix(',')
                    .filter(|r| !r.is_empty())
                    .ok_or_else(bad)?;
            }
            trace_record(item, TRACE_BYTES)
        })())
    })
}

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
    if crate::finite::next_open_binding(binding) || minute_binding(binding) {
        let mut out = Vec::new();
        write_spot_source_trace(&mut out, binding, head, steps, order, protocol_head)
            .map_err(|_| err("BROKER_FUNDING_TRACE_ENCODING"))?;
        let digest = sha(&out);
        return Ok((out, digest));
    }
    encode_source_trace(binding, head, steps, order, Some(protocol_head))
}

/// 按版本 3 的规范字段顺序输出，不把所有来源步骤聚合成一个 JSON 值。
pub fn write_spot_source_trace(
    out: impl std::io::Write,
    binding: &Value,
    head: &str,
    steps: impl Iterator<Item = Value>,
    order: Option<&FiniteApplicationOrder>,
    protocol_head: &str,
) -> std::io::Result<()> {
    write_source_trace(out, binding, head, steps, order, Some(protocol_head))
}

fn write_source_trace(
    mut out: impl std::io::Write,
    binding: &Value,
    head: &str,
    steps: impl Iterator<Item = Value>,
    order: Option<&FiniteApplicationOrder>,
    protocol_head: Option<&str>,
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let invalid = || Error::from(ErrorKind::InvalidData);
    let mut steps = steps.peekable();
    if steps.peek().is_none() || protocol_head.is_some_and(|v| fp(&json!(v)).is_err()) {
        return Err(invalid());
    }
    out.write_all(b"{")?;
    if order.is_some() || protocol_head.is_some() {
        out.write_all(b"\"application_order\":")?;
        match order {
            Some(order) => order.write_record(&mut out)?,
            None => out.write_all(b"null")?,
        }
        out.write_all(b",")?;
    }
    out.write_all(b"\"binding\":")?;
    onlyalpha_json::validate_record(binding).map_err(|_| invalid())?;
    serde_json::to_writer(&mut out, binding)?;
    out.write_all(b",\"head\":")?;
    serde_json::to_writer(&mut out, head)?;
    let version = if let Some(protocol_head) = protocol_head {
        out.write_all(b",\"protocol_head\":")?;
        serde_json::to_writer(&mut out, protocol_head)?;
        3
    } else if order.is_some() {
        2
    } else {
        1
    };
    write!(out, ",\"schema_version\":{version},\"steps\":[")?;
    let paged = minute_binding(binding);
    for (i, value) in steps.enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        if paged {
            onlyalpha_json::measure(&value, TRACE_BYTES).map_err(|_| invalid())?;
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
    if minute_binding(binding) {
        let mut out = Vec::new();
        write_source_trace(&mut out, binding, head, steps, order, protocol_head)
            .map_err(|_| err("BROKER_FUNDING_TRACE_ENCODING"))?;
        let digest = sha(&out);
        return Ok((out, digest));
    }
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

    fn read(mut value: Value, raw_anchors: &str, last_source_step: u64) -> Result<Self, Error> {
        row(&value, &["configuration", "input_pin", "anchors"])?;
        let mut order = Self::new(fp(&value["configuration"])?, fp(&value["input_pin"])?)?;
        let invalid = || err("BROKER_FUNDING_TRACE_APPLICATION_ORDER");
        let Value::Array(anchors) = value["anchors"].take() else {
            return Err(invalid());
        };
        for anchor in anchors.into_iter().map(Ok).chain(trace_rows(raw_anchors)) {
            let anchor = anchor?;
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
    pub fn read<B: Borrow<OnlyBar>>(
        bytes: &[u8],
        expected_digest: &str,
        expected_binding: &str,
        bar_at: impl FnMut(u64) -> Option<B>,
    ) -> Result<Self, Error> {
        Self::read_bound(
            bytes,
            expected_digest,
            expected_binding,
            bar_at,
            TRACE_BYTES,
        )
    }

    /// 冻结分钟场所直接按原始步骤逐条解码。即使小于单件上限，也不额外物化整条轨迹。
    pub fn read_minute<B: Borrow<OnlyBar>>(
        bytes: &[u8],
        expected_digest: &str,
        expected_binding: &str,
        bar_at: impl FnMut(u64) -> Option<B>,
    ) -> Result<Self, Error> {
        Self::read_bound(bytes, expected_digest, expected_binding, bar_at, 0)
    }

    fn read_bound<B: Borrow<OnlyBar>>(
        bytes: &[u8],
        expected_digest: &str,
        expected_binding: &str,
        mut bar_at: impl FnMut(u64) -> Option<B>,
        flat_limit: usize,
    ) -> Result<Self, Error> {
        if bytes.is_empty() {
            return Err(err("BROKER_FUNDING_TRACE_MISSING"));
        }
        if sha(bytes) != expected_digest {
            return Err(err("BROKER_FUNDING_TRACE_DIGEST"));
        }
        let TraceEnvelope {
            mut body,
            steps: raw_steps,
            anchors: raw_anchors,
        } = if bytes.len() <= flat_limit {
            TraceEnvelope {
                body: onlyalpha_json::parse_record(bytes, TRACE_BYTES)
                    .map_err(|_| err("BROKER_FUNDING_TRACE_ENCODING"))?,
                steps: "",
                anchors: "",
            }
        } else {
            minute_envelope(bytes, expected_binding, TRACE_BYTES)?
        };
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
        let Value::Array(steps) = body["steps"].take() else {
            return Err(err("BROKER_FUNDING_TRACE_MISSING"));
        };
        if steps.is_empty() && raw_steps.is_empty() {
            return Err(err("BROKER_FUNDING_TRACE_MISSING"));
        }
        let order = body.get_mut("application_order").map(Value::take);
        let expected_head = fp(&body["head"])?;
        let protocol_head = body.get("protocol_head").map(fp).transpose()?;
        let binding = &body["binding"];
        let scope = Scope::decode(&binding["scope"])?;
        let mut timeline = SourceTimeline::new(scope, binding, expected_binding)?;
        let mut originals = BTreeMap::<String, OriginalVenueFact>::new();
        let mut next_bar = 1;
        let mut market_window: Option<Range<u64>> = None;
        let mut market_openings = BTreeSet::new();
        let mut bar_steps = BTreeMap::new();
        let mut clock_steps = BTreeMap::new();
        let mut command_steps = BTreeMap::new();
        let mut drain_at = None;
        for item in steps.into_iter().map(Ok).chain(trace_rows(raw_steps)) {
            let step = &item?;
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
                let original = bar_at(sequence)?;
                let bar = original.borrow();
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
                Some(bar.to_record())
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
            match input[0].as_str() {
                Some("BAR") => {
                    bar_steps.entry(visible).or_insert(sequence);
                }
                Some("CLOCK") => {
                    clock_steps.entry(visible).or_insert(sequence);
                }
                Some("COMMAND" | "NOT_READY") => {
                    command_steps
                        .entry(id(&input[1]["command_id"])?.to_owned())
                        .or_insert(sequence);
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
        let application_order = order
            .filter(|value| version != Some(3) || !value.is_null())
            .map(|value| FiniteApplicationOrder::read(value, raw_anchors, timeline.sequence()))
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
    let sent = crate::digest(&json!([rows[1]["hash"], at]));
    Ok((outputs, crate::digest(&json!([sent, dispatch["outcome"]]))))
}

fn source_input(
    action: &Value,
    mut bar_at: impl FnMut(u64) -> Option<Value>,
) -> Result<Value, Error> {
    let kind = text(&action["kind"])?;
    match kind {
        "CLOCK" | "DRAIN" => {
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

#[cfg(test)]
mod minute_traces {
    use super::*;

    #[test]
    fn paged_trace_checks_bound_source_order_and_exact_encoding() {
        for kind in ["NEXT_BAR_CASH_SPOT", "NEXT_BAR_LINEAR_PERPETUAL"] {
            let binding = json!({"scope":{"runtime_kind":"BACKTEST"},"configuration":{"matching":{"type":kind}}});
            let head = "f".repeat(64);
            let rows = [
                json!({"sequence":1,"test":"a,b"}),
                json!({"sequence":2,"test":[1,2]}),
            ];
            let order = FiniteApplicationOrder::new(&head, &head).unwrap();
            for (v, o, p) in [
                (1, None, None),
                (2, Some(&order), None),
                (3, None, Some(head.as_str())),
            ] {
                let (bytes, pin) =
                    encode_source_trace(&binding, &head, rows.iter().cloned(), o, p).unwrap();
                let mut expected =
                    json!({"schema_version":v,"binding":binding,"head":head,"steps":rows});
                if v == 2 {
                    expected["application_order"] = order.record();
                }
                if v == 3 {
                    expected["application_order"] = Value::Null;
                    expected["protocol_head"] = json!(head);
                }
                assert_eq!(bytes, onlyalpha_json::compact_bytes(&expected));
                assert_eq!(pin, sha(&bytes));
                let envelope =
                    minute_envelope(&bytes, &crate::digest(&binding), TRACE_BYTES).unwrap();
                assert_eq!(envelope.body["schema_version"], v);
                assert_eq!(
                    envelope.body.get("application_order"),
                    expected.get("application_order")
                );
                assert_eq!(
                    trace_rows(envelope.steps)
                        .collect::<Result<Vec<_>, _>>()
                        .unwrap(),
                    rows
                );
                assert!(minute_envelope(&bytes, &"0".repeat(64), TRACE_BYTES).is_err());
            }
        }
        for bad in ["{},", "{}, {}", "{}{}", "{\"x\":0,\"x\":1}"] {
            assert!(trace_rows(bad).collect::<Result<Vec<_>, _>>().is_err());
        }
    }

    #[test]
    fn minute_application_order_reads_anchors_beyond_single_record_limit() {
        const LIMIT: usize = 192;
        let configuration = "c".repeat(64);
        let input = "d".repeat(64);
        let head = "e".repeat(64);
        let mut order = FiniteApplicationOrder::new(&configuration, &input).unwrap();
        for (position, identity) in [(0, "first"), (1, "mark,1"), (1, "指数\"1"), (2, "last")] {
            order
                .push(position, identity, &crate::digest(&json!(identity)))
                .unwrap();
        }
        let original = order.record();
        assert!(onlyalpha_json::compact_len(&original["anchors"]) > LIMIT);
        assert!(trace_record(&original.to_string(), LIMIT).is_err());
        for kind in ["NEXT_BAR_CASH_SPOT", "NEXT_BAR_LINEAR_PERPETUAL"] {
            let binding = json!({"scope":{"runtime_kind":"BACKTEST"},"configuration":{"matching":{"type":kind}}});
            let protocol = (kind == "NEXT_BAR_CASH_SPOT").then_some(head.as_str());
            let (bytes, _) = encode_source_trace(
                &binding,
                &head,
                [json!({"sequence":1}), json!({"sequence":2})].into_iter(),
                Some(&order),
                protocol,
            )
            .unwrap();
            let mut envelope = minute_envelope(&bytes, &crate::digest(&binding), LIMIT).unwrap();
            let header = envelope.body["application_order"].take();
            assert_eq!(header["anchors"], json!([]));
            let recovered = FiniteApplicationOrder::read(header, envelope.anchors, 2).unwrap();
            assert_eq!(recovered.record(), original);
            assert!(recovered.matches_run(&configuration, &input));
        }
    }

    #[test]
    fn minute_application_order_rejects_bad_anchors_and_unverified_scope() {
        let pin = "e".repeat(64);
        let binding = json!({"scope":{"runtime_kind":"BACKTEST"},"configuration":{"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL"}}});
        let read = |bytes: &[u8], binding: &Value| -> Result<FiniteApplicationOrder, Error> {
            let mut envelope = minute_envelope(bytes, &crate::digest(binding), 192)?;
            FiniteApplicationOrder::read(
                envelope.body["application_order"].take(),
                envelope.anchors,
                2,
            )
        };
        let trace = json!({"application_order":{"configuration":pin,"input_pin":pin,
            "anchors":[[1,"a",pin],[1,"b",pin]]},"binding":binding,"head":pin,
            "schema_version":2,"steps":[{},{}]});
        for (anchor, code) in [
            (
                json!([0, "b", pin]),
                "BROKER_FUNDING_TRACE_APPLICATION_ORDER",
            ),
            (
                json!([3, "b", pin]),
                "BROKER_FUNDING_TRACE_APPLICATION_ORDER",
            ),
            (json!([1, "b"]), "BROKER_FUNDING_TRACE_APPLICATION_ORDER"),
            (json!([1, "bad id", pin]), "BROKER_ID"),
            (json!([1, "b", "bad"]), "BROKER_DIGEST"),
        ] {
            let mut invalid = trace.clone();
            invalid["application_order"]["anchors"][1] = anchor;
            assert_eq!(
                read(&onlyalpha_json::compact_bytes(&invalid), &binding).err(),
                Some(err(code))
            );
        }
        let malformed = trace.to_string().replace("],[", "], [");
        assert_eq!(
            read(malformed.as_bytes(), &binding).err(),
            Some(err("BROKER_FUNDING_TRACE_ENCODING"))
        );
        let mut invalid = trace.clone();
        invalid["application_order"]["unbound"] = json!(0);
        assert_eq!(
            read(&onlyalpha_json::compact_bytes(&invalid), &binding).err(),
            Some(err("BROKER_FIELDS"))
        );
        let mut ordinary = trace;
        ordinary["binding"]["scope"]["runtime_kind"] = json!("SIM");
        assert_eq!(
            read(
                &onlyalpha_json::compact_bytes(&ordinary),
                &ordinary["binding"]
            )
            .err(),
            Some(err("BROKER_FUNDING_TRACE_DIGEST"))
        );
    }
}
