//! 回调回测的内存交接。调用方持有原请求，管道只能传递待核对的正文。
use super::{
    BacktestRequest, CompletedCallbackBacktest, Error, NextOpenPolicy, boundary,
    callback::verify_callback_backtest_selected, err, fields, finite::PlaybackSelection,
};
use crate::{OnlyAlphaRuntime, RunBinding};
use onlyalpha_broker_virtual::CompletedMemoryVenue;
use serde_json::Value;
use std::io::Write;

impl OnlyAlphaRuntime {
    /// 只复验下一开盘回测留存的经济结果，不调用策略、行情源或撮合。
    #[allow(clippy::too_many_arguments)]
    pub fn verify_retained_next_open(
        run: &Value,
        frozen: &Value,
        result: &Value,
        checkpoint: &Value,
        points: &[Value],
        baseline: &Value,
        first_open: &Value,
        protocol: &[Value],
    ) -> Result<(), Error> {
        let initial: i64 = boundary(super::text(&frozen["initial_ns"])?.parse())?;
        let model = super::NextOpenModel::new(
            &frozen["policy_settings"],
            frozen["resolver"].clone(),
            initial.into(),
            super::text(&frozen["cluster"])?,
        )?;
        let end = boundary(i64::try_from(&model.end))?;
        model.check_retained_baseline(
            baseline,
            first_open,
            rows(&result["facts"])?.last().map(|fact| &fact["input"]),
        )?;
        let checked = onlyalpha_execution::Components::verify_next_open_result(
            result,
            checkpoint,
            run,
            frozen,
            &model.binding(),
            initial..=end,
            protocol,
        )?;
        if checked.equity_points() != points {
            return Err(err("FINITE_EQUITY_POINTS"));
        }
        Ok(())
    }
}

/// A proved budget crossing. The failing encoder can stop at the first excess
/// unit. It never has to allocate the over-budget value to prove its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackLimit {
    OrderCommandBytes,
    BindingBytes,
    DiagnosticBytes,
    CompletionDepth,
    CompletionMembers,
}

impl PlaybackLimit {
    pub fn maximum(self) -> usize {
        match self {
            Self::OrderCommandBytes => onlyalpha_execution::WorkingState::MAX_ORDER_COMMAND_BYTES,
            Self::CompletionDepth => 127,
            Self::CompletionMembers | Self::DiagnosticBytes => 65_536,
            Self::BindingBytes => 128 << 20,
        }
    }

    // Only exact owner codes issued by a checked counter qualify. In
    // particular an allocation error or a generic JSON failure proves no size.
    pub fn from_execution(error: &Error) -> Option<Self> {
        match error.0.as_str() {
            "ORDER_COMMAND_BOUND" => Some(Self::OrderCommandBytes),
            "BACKTEST_REPLAY_BINDING_BYTES_EXCEEDED" => Some(Self::BindingBytes),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum CompletionError {
    Limit {
        limit: PlaybackLimit,
        maximum: usize,
    },
    Evidence(Error),
}

impl std::fmt::Display for CompletionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Limit { limit, maximum } => write!(f, "{limit:?} exceeds {maximum}"),
            Self::Evidence(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for CompletionError {}
impl From<Error> for CompletionError {
    fn from(error: Error) -> Self {
        Self::Evidence(error)
    }
}

// 比对已校验记录的完整紧凑编码。只沿调用者已经持有的切片前进。
fn matches_record(record: &Value, bytes: &[u8]) -> Result<bool, Error> {
    struct Comparison<'a> {
        expected: Option<&'a [u8]>,
    }
    impl Write for Comparison<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.expected = self.expected.and_then(|tail| tail.strip_prefix(bytes));
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut comparison = Comparison {
        expected: Some(bytes),
    };
    boundary(serde_json::to_writer(&mut comparison, record))?;
    Ok(comparison.expected == Some(&[]))
}

// 历史按实计量，只有单件对象检查成员数。检查点索引由完整重放核对。
pub(super) fn check_shape(
    value: &Value,
    depth: usize,
    nodes: &mut usize,
    indexed: bool,
) -> Result<(), CompletionError> {
    let limit = |limit: PlaybackLimit| CompletionError::Limit {
        limit,
        maximum: limit.maximum(),
    };
    let max_depth = PlaybackLimit::CompletionDepth.maximum();
    if depth > max_depth || (depth == max_depth && (value.is_array() || value.is_object())) {
        return Err(limit(PlaybackLimit::CompletionDepth));
    }
    *nodes = nodes
        .checked_add(1)
        .ok_or_else(|| err("CALLBACK_COMPLETION_NODES"))?;
    match value {
        Value::Object(fields) => {
            if !indexed && fields.len() > PlaybackLimit::CompletionMembers.maximum() {
                return Err(limit(PlaybackLimit::CompletionMembers));
            }
            for item in fields.values() {
                check_shape(item, depth + 1, nodes, indexed)?;
            }
        }
        Value::Array(rows) => {
            for row in rows {
                check_shape(row, depth + 1, nodes, indexed)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) struct Counted<W> {
    pub(super) out: W,
    pub(super) length: usize,
    pub(super) diagnostic: Option<usize>,
    pub(super) exceeded: bool,
}
impl<W: Write> Write for Counted<W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let next = self
            .length
            .checked_add(data.len())
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if self.diagnostic.is_some_and(|limit| next > limit) {
            self.exceeded = true;
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        self.out.write_all(data)?;
        self.length = next;
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

struct Encoder<W> {
    output: W,
    nodes: usize,
}
impl<W: Write> Encoder<W> {
    fn prefix(&mut self, bytes: &[u8]) -> Result<(), CompletionError> {
        boundary(self.output.write_all(bytes))?;
        Ok(())
    }
    fn value(&mut self, value: &Value, depth: usize, indexed: bool) -> Result<(), CompletionError> {
        check_shape(value, depth, &mut self.nodes, indexed)?;
        boundary(onlyalpha_json::validate_record(value))?;
        boundary(serde_json::to_writer(&mut self.output, value))?;
        Ok(())
    }
    fn rows(&mut self, rows: &[Value], depth: usize) -> Result<(), CompletionError> {
        self.prefix(b"[")?;
        for (i, record) in rows.iter().enumerate() {
            if i > 0 {
                self.prefix(b",")?;
            }
            self.value(record, depth + 1, false)?;
        }
        self.prefix(b"]")
    }
    fn write(&mut self, run: &CompletedCallbackBacktest) -> Result<(), CompletionError> {
        let venue = run.venue();
        self.prefix(b"{\"causal_evidence\":{\"account_checkpoint\":")?;
        self.value(run.session().account_checkpoint(), 2, true)?;
        self.prefix(b",\"baseline\":")?;
        self.value(run.baseline(), 2, false)?;
        self.prefix(b",\"equity_points\":")?;
        self.rows(run.session().equity_points(), 2)?;
        self.prefix(b",\"execution_binding\":")?;
        self.value(run.execution_binding().record(), 2, false)?;
        self.prefix(b",\"protocol\":")?;
        self.value(venue.protocol(), 2, false)?;
        self.prefix(b",\"protocol_records\":[")?;
        for (i, record) in venue.protocol_records().iter().enumerate() {
            if i > 0 {
                self.prefix(b",")?;
            }
            self.value(&record.record(), 3, false)?;
        }
        self.prefix(b"],\"run\":")?;
        self.value(run.binding().record(), 2, false)?;
        self.prefix(b",\"source\":")?;
        boundary(venue.write_spot_source_trace(&mut self.output))?;
        self.prefix(b"},\"close_curve\":")?;
        self.rows(run.close_curve(), 1)?;
        self.prefix(b",\"economic_result\":")?;
        self.value(run.session().economic_result(), 1, true)?;
        self.prefix(b",\"execution_facts\":")?;
        self.rows(run.execution_facts(), 1)?;
        self.prefix(b",\"schema_version\":1}")
    }
}
impl CompletedCallbackBacktest {
    /// 按规范顺序向调用者的写入器输出原件。只有成功返回的完整正文可交接。
    pub fn write_completion(&self, output: impl Write) -> Result<usize, CompletionError> {
        self.encode_completion(output, None)
    }
    #[cfg(feature = "completion-diagnostic")]
    pub const DIAGNOSTIC_BYTES: usize = 65_536;

    #[cfg(feature = "completion-diagnostic")]
    pub fn write_diagnostic_completion(
        &self,
        output: impl Write,
    ) -> Result<usize, CompletionError> {
        self.encode_completion(output, Some(Self::DIAGNOSTIC_BYTES))
    }

    pub(super) fn encode_completion(
        &self,
        output: impl Write,
        diagnostic: Option<usize>,
    ) -> Result<usize, CompletionError> {
        let mut encoder = Encoder {
            output: Counted {
                out: output,
                length: 0,
                diagnostic,
                exceeded: false,
            },
            nodes: 0,
        };
        let result = encoder.write(self);
        if let Some(maximum) = diagnostic
            && encoder.output.exceeded
        {
            return Err(CompletionError::Limit {
                limit: PlaybackLimit::DiagnosticBytes,
                maximum,
            });
        }
        result?;
        Ok(encoder.output.length)
    }
    /// 供库内独立重开已持有的原件。进程间传递使用 write_completion。
    pub fn completion_bytes(&self) -> Result<Vec<u8>, CompletionError> {
        let mut bytes = Vec::new();
        self.write_completion(&mut bytes)?;
        Ok(bytes)
    }
}

/// 仅证明该原请求与这些不可变正文相符。Claim、进程回收和发布仍由宿主证明。
pub struct VerifiedCallbackCompletion {
    binding: RunBinding,
    body: Value,
    digest: String,
}

impl VerifiedCallbackCompletion {
    pub fn binding(&self) -> &RunBinding {
        &self.binding
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn execution_facts(&self) -> &[Value] {
        self.body["execution_facts"]
            .as_array()
            .expect("verified facts")
    }

    pub fn economic_result(&self) -> &Value {
        &self.body["economic_result"]
    }

    pub fn close_curve(&self) -> &[Value] {
        self.body["close_curve"].as_array().expect("verified curve")
    }

    pub fn causal_evidence(&self) -> &Value {
        &self.body["causal_evidence"]
    }
}

impl OnlyAlphaRuntime {
    /// 独立重开调用方已持有的规范原件。Worker 对未核实的管道数据只作逐块比对。
    pub fn verify_callback_completion(
        &self,
        request: &BacktestRequest<'_>,
        policy: &dyn NextOpenPolicy,
        bytes: &[u8],
    ) -> Result<VerifiedCallbackCompletion, Error> {
        let work = bytes
            .len()
            .checked_mul(64)
            .ok_or_else(|| err("MEMORY_BUDGET"))?;
        let body = boundary(onlyalpha_json::parse_value_with_work_limit(
            bytes,
            &onlyalpha_domain::execution_history::checkpoint_limits(bytes.len()),
            work,
        ))?;
        boundary(onlyalpha_json::validate_record(&body))?;
        check_shape(&body["causal_evidence"]["baseline"], 2, &mut 0, false)
            .map_err(|_| err("JSON_RESOURCE_LIMIT"))?;
        fields(
            &body,
            &[
                "schema_version",
                "execution_facts",
                "economic_result",
                "close_curve",
                "causal_evidence",
            ],
        )?;
        let evidence = &body["causal_evidence"];
        fields(
            evidence,
            &[
                "run",
                "execution_binding",
                "baseline",
                "account_checkpoint",
                "equity_points",
                "source",
                "protocol",
                "protocol_records",
            ],
        )?;
        // 接收的必须是 Playback 原件，不能加入分析阶段才推导的指标。
        fields(
            &evidence["baseline"],
            &[
                "kind",
                "entry_at_ns",
                "valuation_at_ns",
                "entry_price",
                "quantity",
                "entry_fee_quote",
                "initial_equity",
                "final_equity",
            ],
        )?;
        let run = &request.spec.binding;
        if body["schema_version"] != 1
            || evidence["run"] != *run.record()
            || !matches_record(&body, bytes)?
        {
            return Err(err("CALLBACK_COMPLETION_BINDING"));
        }
        let facts = rows(&body["execution_facts"])?;
        let curve = rows(&body["close_curve"])?;
        let count = request.inputs.records().len();
        // 每行有一次开盘和一次收盘，最多四次经济应用、一次估值，另有一次终止。
        if curve.len()
            != count
                .checked_sub(request.replay.panel.warmup())
                .ok_or_else(|| err("CALLBACK_COMPLETION_ROWS"))?
            || facts.len() > count.saturating_mul(7).saturating_add(1)
            || rows(&body["economic_result"]["facts"])?.len() > count.saturating_mul(5)
            || rows(&evidence["protocol_records"])?.len() > count.saturating_mul(7)
            || rows(&evidence["source"]["steps"])?.len() > count.saturating_mul(5).saturating_add(1)
        {
            return Err(err("CALLBACK_COMPLETION_ROWS"));
        }
        verify_callback_backtest_selected(
            request,
            policy,
            &evidence["execution_binding"],
            run,
            &facts.iter().collect::<Vec<_>>(),
            &curve.iter().collect::<Vec<_>>(),
            &body["economic_result"],
            rows(&evidence["equity_points"])?,
            &evidence["baseline"],
            VenueEvidence::Retained(evidence),
            PlaybackSelection::Plain,
        )?;
        Ok(VerifiedCallbackCompletion {
            binding: run.clone(),
            body,
            digest: onlyalpha_execution::digest(bytes),
        })
    }
}

fn rows(value: &Value) -> Result<&[Value], Error> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| err("CALLBACK_COMPLETION_ROWS"))
}

pub(super) enum VenueEvidence<'a> {
    Local(&'a CompletedMemoryVenue),
    Retained(&'a Value),
}

impl VenueEvidence<'_> {
    pub(super) fn verify(&self, replay: &CompletedMemoryVenue) -> Result<(), Error> {
        let matches = match self {
            Self::Local(original) => {
                original.protocol() == replay.protocol()
                    && original.source_fingerprint() == replay.source_fingerprint()
                    && replay.protocol_records() == original.protocol_records()
                    && original
                        .source_trace()
                        .iter()
                        .map(|s| s.record())
                        .eq(replay.source_trace().iter().map(|s| s.record()))
            }
            Self::Retained(original) => {
                let records = rows(&original["protocol_records"])?;
                original["protocol"] == *replay.protocol()
                    && records.len() == replay.protocol_records().len()
                    && replay
                        .protocol_records()
                        .iter()
                        .zip(records)
                        .all(|(actual, given)| actual.record() == *given)
                    && replay.matches_spot_source(&original["source"])
            }
        };
        if !matches {
            return Err(err("FINITE_VENUE_BINDING"));
        }
        Ok(())
    }
}
