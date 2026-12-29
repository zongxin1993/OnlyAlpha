//! 现货用独立的有界分帧。握手后先核对用途、原身份和所有长度，再分配原件。
use super::spot_frames::*;
#[path = "transfer_error.rs"]
mod transfer_error;
use super::*;
use crate::{
    storage::attempt::Failure,
    worker::{
        job_memory::AttemptMemory,
        minute, research,
        spot::{self, ComputationFailure},
    },
};
use onlyalpha_wasm_host::is_valid_sha256_hex;
pub(in crate::worker) use transfer_error::TransferError;
use transfer_error::transport;

pub(in crate::worker) const DOCUMENT: usize = 8 * INPUT;
const INPUT_LIMITS: onlyalpha_json::JsonLimits = onlyalpha_json::JsonLimits {
    max_input_bytes: DOCUMENT,
    max_output_bytes: DOCUMENT,
    max_depth: 127,
    max_nodes: 512 * 1024,
    max_object_members: 65_536,
    max_errors: 1,
    max_number_bytes: DOCUMENT,
    max_abs_exponent: None,
};
pub(in crate::worker) const PARTS: [(&str, usize); 5] = [
    ("history", 16 * INPUT),
    ("configuration", 4096),
    ("snapshot", 128 * 1024),
    ("execution", 16 * INPUT),
    ("input", DOCUMENT),
];

fn verify_scope(scope: &Value, validation: bool) -> io::Result<()> {
    if !validation {
        return verify_attempt(scope);
    }
    crate::admission::exact_fields(
        scope,
        &[
            "namespace",
            "preparation_command_id",
            "revision",
            "validation_id",
            "run",
            "generation",
            "binding",
            "input_fingerprint",
        ],
    )
    .map_err(|_| invalid())?;
    if scope["revision"].as_i64() != Some(3)
        || [
            "namespace",
            "preparation_command_id",
            "validation_id",
            "run",
        ]
        .iter()
        .any(|key| !scope[*key].as_str().is_some_and(uuid4))
        || ["binding", "input_fingerprint", "generation"]
            .iter()
            .any(|key| !scope[*key].as_str().is_some_and(is_valid_sha256_hex))
    {
        return Err(invalid());
    }
    Ok(())
}

fn verify_input(scope: &Value, input: &Value, digest: &str, validation: bool) -> io::Result<()> {
    if scope["run"] != input["runtime_work_id"]
        || scope["generation"] != input["generation"]
        || validation && scope["input_fingerprint"] != digest
        || (if minute::selected(input) {
            minute::bar_count(input).is_none()
        } else {
            input["bars"]
                .as_array()
                .is_none_or(|v| v.is_empty() || v.len() > spot::MAX_ROWS)
        })
        || !input["binding"].is_object()
    {
        return Err(invalid());
    }
    onlyalpha_json::measure(&input["binding"], BINDING).map_err(|_| invalid())?;
    Ok(())
}

fn encode_completion(
    proof: &onlyalpha_runtime::trading::backtest::CompletedCallbackBacktest,
    writer: &mut dyn Write,
) -> Result<usize, ComputationFailure> {
    #[cfg(feature = "worker-completion-diagnostic")]
    let result = proof.write_diagnostic_completion(writer);
    #[cfg(not(feature = "worker-completion-diagnostic"))]
    let result = proof.write_completion(writer);
    result.map_err(ComputationFailure::encode)
}

fn validation_body(
    input: &Value,
    objects: [Vec<u8>; 4],
    image: &str,
) -> Result<Members, ComputationFailure> {
    let record = spot::validate(input, objects, image)?;
    let bytes = encode_record(&record, BINDING).map_err(ComputationFailure::ValidationEncoding)?;
    Ok(Members::Single(bytes))
}

// 不预先生成完整正文。父端直接写入按块预留的候选，子端复用同一份不可变证明。
pub(super) fn emit_minute(
    writer: &mut dyn Write,
    proof: &Value,
) -> Result<usize, ComputationFailure> {
    // 证明是四件正文的外层封装。分帧写入时由 BlockWriter 逐块申请实际内存。
    onlyalpha_json::write_record(proof, writer, usize::MAX)
        .map_err(ComputationFailure::ValidationEncoding)
}

// 父端只写一次，按原对象顺序逐件移交。前一件写完即可释放其值树，
// 不让整份结果树与全部已编码分块同时驻留。子端仍按原件独立编码。
pub(super) fn emit_owned_minute(
    writer: &mut dyn Write,
    proof: Value,
) -> Result<(usize, [usize; 3]), ComputationFailure> {
    use ComputationFailure::ValidationEncoding;
    use onlyalpha_json::JsonError;
    onlyalpha_json::validate_record(&proof).map_err(ValidationEncoding)?;
    if proof["schema_version"] != 1 {
        return Err(ValidationEncoding(JsonError::Syntax));
    }
    let Value::Object(members) = proof else {
        return Err(ValidationEncoding(JsonError::Syntax));
    };
    let keys = [
        "causal_evidence",
        "close_curve",
        "economic_result",
        "execution_facts",
        "schema_version",
    ];
    if !members.keys().map(String::as_str).eq(keys) {
        return Err(ValidationEncoding(JsonError::Syntax));
    }
    let mut total = 0usize;
    let mut tail = [0; 3];
    for (i, (key, value)) in members.into_iter().enumerate() {
        let separator = if i == 0 { '{' } else { ',' };
        let prefix = format!(r#"{separator}"{key}":"#);
        writer
            .write_all(prefix.as_bytes())
            .map_err(|_| ValidationEncoding(JsonError::Unavailable))?;
        let size = emit_minute(writer, &value)?;
        if (1..=3).contains(&i) {
            tail[i - 1] = size;
        }
        total = total
            .checked_add(prefix.len())
            .and_then(|n| n.checked_add(size))
            .ok_or(ValidationEncoding(JsonError::ResourceLimit))?;
    }
    writer
        .write_all(b"}")
        .map_err(|_| ValidationEncoding(JsonError::Unavailable))?;
    Ok((
        total
            .checked_add(1)
            .ok_or(ValidationEncoding(JsonError::ResourceLimit))?,
        tail,
    ))
}

fn recompute(
    input: Value,
    objects: [Vec<u8>; 4],
    image: &str,
    memory: Option<&AttemptMemory>,
) -> Result<(Members, Option<EconomicDigests>), ComputationFailure> {
    let Some(memory) = memory else {
        return Ok((validation_body(&input, objects, image)?, None));
    };
    let mut blocks = Blocks::default();
    let mut writer = BlockWriter {
        blocks: &mut blocks,
        reserve: |bytes| memory.charge_block(bytes),
    };
    let (length, digests, tail) = if minute::selected(&input) {
        use onlyalpha_domain::execution_history::record_digest;
        let proof = minute::compute(input, objects, image)?;
        let digests = EconomicDigests {
            result: record_digest(&proof["economic_result"]),
            trace: record_digest(&proof["execution_facts"]),
        };
        let (length, tail) = emit_owned_minute(&mut writer, proof)?;
        (length, digests, tail)
    } else {
        let proof = spot::compute(&input, objects, image)?;
        (
            encode_completion(&proof, &mut writer)?,
            EconomicDigests::from_proof(&proof)?,
            [
                onlyalpha_json::measure(&proof.close_curve(), usize::MAX)
                    .map_err(ComputationFailure::ValidationEncoding)?,
                onlyalpha_json::compact_len(proof.session().economic_result()),
                onlyalpha_json::measure(&proof.execution_facts(), usize::MAX)
                    .map_err(ComputationFailure::ValidationEncoding)?,
            ],
        )
    };
    blocks.tail = tail;
    let body = Members::Spot(blocks);
    if length != body.len() {
        return Err(crate::runtime_generation::Error::Corrupt.into());
    }
    Ok((body, Some(digests)))
}

// 同一份不可变完成证明编码两遍，首遍仅取摘要和长度。子端始终至多缓存一帧，
// 不重跑策略。父端仍须独立复算并比对全部正文和 EOF。
struct ChunkSender<'a, W> {
    out: &'a mut W,
    buffer: Vec<u8>,
    index: usize,
}

impl<W: Write> Write for ChunkSender<'_, W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let count = data.len().min(CHUNK - self.buffer.len());
        self.buffer.extend_from_slice(&data[..count]);
        if self.buffer.len() == CHUNK {
            send_chunk(self.out, 0, self.index, &self.buffer)?;
            self.buffer.clear();
            self.index = self.index.checked_add(1).ok_or_else(invalid)?;
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn reject_computation(
    out: &mut impl Write,
    digest: &str,
    error: ComputationFailure,
) -> io::Result<()> {
    write_rejection(out, digest, error.rejection().ok_or_else(invalid)?)?;
    Err(invalid())
}

pub(super) fn stream_completion(
    out: &mut impl Write,
    digest: &str,
    emit: impl Fn(&mut dyn Write) -> Result<usize, ComputationFailure>,
) -> io::Result<()> {
    use sha2::{Digest, Sha256};
    struct HashWriter(Sha256);
    impl Write for HashWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.update(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut hash = HashWriter(Sha256::new());
    let length = match emit(&mut hash) {
        Ok(size) => size,
        Err(error) => return reject_computation(out, digest, error),
    };
    let sha = hash
        .0
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let header = success_header(digest, false, length, sha)?;
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(CHUNK)
        .map_err(|_| io::ErrorKind::OutOfMemory)?;
    write_frame(out, &encode(&header, META)?)?;
    let mut chunks = ChunkSender {
        out,
        buffer,
        index: 0,
    };
    if emit(&mut chunks).map_err(|_| invalid())? != length {
        return Err(invalid());
    }
    if !chunks.buffer.is_empty() {
        send_chunk(chunks.out, 0, chunks.index, &chunks.buffer)?;
    }
    chunks.flush()
}

pub(super) fn child(
    header: Value,
    input: &mut impl Read,
    out: &mut impl Write,
    image: Option<&str>,
    validation: bool,
) -> io::Result<()> {
    let scope = &header["scope"];
    if header
        != json!({"protocol":PROTOCOL,"purpose":purpose(validation),"scope":scope,"parts":header["parts"]})
    {
        return Err(invalid());
    }
    verify_scope(scope, validation)?;
    let image = image.ok_or_else(invalid)?;
    let digest = sha256_hex(&encode(&header, META)?);
    let [history, config, snapshot, execution, document] =
        receive_parts(input, &PARTS, &header["parts"])?;
    let work = document.len().checked_mul(64).ok_or_else(invalid)?;
    let record = onlyalpha_json::parse_value_with_work_limit(&document, &INPUT_LIMITS, work)
        .map_err(|_| invalid())?;
    if encode(&record, DOCUMENT)? != document {
        return Err(invalid());
    }
    let record = if record.get("minutes").is_some() {
        super::minute_pages::receive(input, record)?
    } else {
        eof(input)?;
        if minute::selected(&record) {
            return Err(invalid());
        }
        record
    };
    verify_input(
        scope,
        &record,
        &onlyalpha_domain::execution_history::record_digest(&record),
        validation,
    )?;
    drop(document);
    let objects = [history, config, snapshot, execution];
    if validation {
        let body = validation_body(&record, objects, image).map_err(|_| invalid())?;
        return write_success(out, &digest, true, &body);
    }
    if minute::selected(&record) {
        return match minute::compute(record, objects, image).map_err(ComputationFailure::from) {
            Ok(proof) => stream_completion(out, &digest, |writer| emit_minute(writer, &proof)),
            Err(error) => reject_computation(out, &digest, error),
        };
    }
    match spot::compute(&record, objects, image) {
        Ok(proof) => stream_completion(out, &digest, |writer| encode_completion(&proof, writer)),
        Err(error) => reject_computation(out, &digest, error),
    }
}

pub(in crate::worker) struct Transfer {
    input: Value,
    objects: Option<[Vec<u8>; 4]>,
    header: Vec<u8>,
    document: Vec<u8>,
    validation: bool,
}

pub(in crate::worker) struct EconomicDigests {
    result: String,
    trace: String,
}

impl EconomicDigests {
    pub(in crate::worker) fn from_proof(
        proof: &onlyalpha_runtime::trading::backtest::CompletedCallbackBacktest,
    ) -> Result<Self, ComputationFailure> {
        Ok(Self {
            result: onlyalpha_domain::execution_history::record_digest(
                proof.session().economic_result(),
            ),
            trace: spot::economic_trace_digest(proof)?,
        })
    }

    pub(in crate::worker) fn record(&self, event: &mut Value) {
        event["economic_sha256"] = json!(self.result);
        event["economic_trace_v1_sha256"] = json!(self.trace);
    }
}

type Computed = (Members, Option<EconomicDigests>);
type Reply = Result<Option<Computed>, TransferError>;

impl Transfer {
    pub(in crate::worker) fn new(
        scope: Value,
        mut input: Value,
        objects: Option<[Vec<u8>; 4]>,
        validation: bool,
    ) -> io::Result<Self> {
        let mut document = Vec::new();
        let header = if let Some(originals) = &objects {
            verify_scope(&scope, validation)?;
            if minute::selected(&input) {
                let meta = super::minute_pages::metadata(&mut input)?;
                onlyalpha_json::check_encoding_limits(&meta, &INPUT_LIMITS)
                    .map_err(|_| invalid())?;
                document = encode(&meta, DOCUMENT)?;
                verify_input(
                    &scope,
                    &input,
                    meta["sha256"].as_str().ok_or_else(invalid)?,
                    validation,
                )?;
            } else {
                onlyalpha_json::check_encoding_limits(&input, &INPUT_LIMITS)
                    .map_err(|_| invalid())?;
                document = encode(&input, DOCUMENT)?;
                verify_input(&scope, &input, &sha256_hex(&document), validation)?;
            }
            let parts = PARTS
                .into_iter()
                .zip(originals.iter().chain([&document]))
                .map(|(spec, data)| descriptor(spec, data))
                .collect::<io::Result<Vec<_>>>()?;
            encode(
                &json!({"protocol":PROTOCOL,"purpose":purpose(validation),"scope":scope,"parts":parts}),
                META,
            )?
        } else {
            if validation {
                return Err(invalid());
            }
            verify_attempt(&scope)?;
            request(scope, input.clone())?
        };
        Ok(Self {
            input,
            objects,
            header,
            document,
            validation,
        })
    }

    pub(in crate::worker) fn name(&self) -> &'static str {
        if self.validation {
            VALIDATION_NAME
        } else if self.objects.is_some() {
            SPOT_NAME
        } else {
            NAME
        }
    }

    pub(in crate::worker) fn exchange(
        self,
        mut input: impl Write,
        mut output: impl Read,
        image: &str,
        finish_dispatch: impl FnOnce() -> bool,
        memory: Option<&AttemptMemory>,
    ) -> Reply {
        if self.validation == memory.is_some() {
            return Err(TransferError::Unverified("MISSING_JOB_BUDGET".into()));
        }
        // 成功头之后仍要独立复算并读完正文。双份行情预留随交接一直保留至 EOF 或失败。
        let _market = minute::market_memory::handoff(&self.input)
            .map_err(|_| TransferError::Unverified("MINUTE_MARKET_BUDGET".into()))?;
        write_frame(&mut input, &self.header).map_err(|_| Failure::Process)?;
        if let Some(objects) = &self.objects {
            for (index, data) in objects.iter().chain([&self.document]).enumerate() {
                send(
                    &mut input,
                    u8::try_from(index).map_err(|_| Failure::Protocol)?,
                    data,
                )
                .map_err(|_| Failure::Process)?;
            }
            if minute::selected(&self.input) {
                super::minute_pages::send(&mut input, &self.input).map_err(transport)?;
            }
        }
        // Both child decoders require EOF. A write which crossed the permit
        // deadline must not be closed as a complete, authorized request.
        if !finish_dispatch() {
            let _ = input.write_all(&[0]);
            return Err(Failure::Process.into());
        }
        drop(input);
        drop(self.document);
        if let Some(objects) = self.objects {
            verify_response(&mut output, &self.header, self.validation, || {
                recompute(self.input, objects, image, memory)
            })
        } else {
            let digest = sha256_hex(&self.header);
            let reply = read_frame(&mut output, frame::OUTPUT, true).map_err(transport)?;
            research_result::verify(&digest, &reply, || research::compute(&self.input))
                .map(|members| members.map(|bytes| (Members::Single(bytes), None)))
                .map_err(transport)
        }
    }
}

// 仅诊断映像在原传输线程中留证。原请求头只含作用域、分项长度及摘要。
// 拒绝帧已通过规范编码、原请求与 EOF 检查，可用原长度前缀复原逐字摘要。
#[cfg(feature = "worker-completion-diagnostic")]
fn record_recomputation(
    header: &[u8],
    digest: &str,
    expected: &Value,
    received: &Value,
    matched: bool,
) -> io::Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let frame_digest = |error: &Value| -> io::Result<String> {
        let mut wire = Vec::new();
        write_rejection(&mut wire, digest, error.clone())?;
        Ok(sha256_hex(&wire))
    };
    let line = format!(
        "SPOT_COMPLETION_RECOMPUTED parent={} request_sha256={digest} header_b64={} expected_sha256={} received_sha256={} matches={matched} maximum={}\n",
        std::process::id(),
        STANDARD.encode(header),
        frame_digest(expected)?,
        frame_digest(received)?,
        onlyalpha_runtime::trading::backtest::CompletedCallbackBacktest::DIAGNOSTIC_BYTES
    );
    io::stderr().lock().write_all(line.as_bytes())
}

fn verify_response(
    output: &mut impl Read,
    header: &[u8],
    validation: bool,
    recompute: impl FnOnce() -> Result<Computed, ComputationFailure>,
) -> Reply {
    let digest = sha256_hex(header);
    let received = read_response(output, &digest, validation).map_err(transport)?;
    // 重算不使用对方头部的长度或摘要。没有独立结论时不能据其终结 Run。
    let expected = match recompute() {
        Ok(body) => Ok(body),
        Err(error) => Err(error
            .rejection()
            .ok_or_else(|| TransferError::Unverified(error.to_string()))?),
    };
    match (received, expected) {
        (Ok(envelope), Ok((body, economics))) => {
            success_body(output, &envelope, &digest, validation, &body).map_err(transport)?;
            Ok(Some((body, economics)))
        }
        (Err(received), Err(expected)) => {
            let comparison = check_rejection(Some(&expected), &received);
            #[cfg(feature = "worker-completion-diagnostic")]
            record_recomputation(header, &digest, &expected, &received, comparison.is_ok())
                .map_err(|_| TransferError::Unverified("DIAGNOSTIC_WRITE".into()))?;
            comparison.map_err(transport)?;
            Ok(None)
        }
        _ => Err(Failure::Protocol.into()),
    }
}

/// 由模拟行情实际触发拒绝。此处仅验证传输，模拟标识不代表已受理的 Attempt。
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(in crate::worker) fn check_probe_rejection(id: &str, error: Value) -> io::Result<()> {
    let digest = sha256_hex(id.as_bytes());
    let mut wire = Vec::new();
    write_rejection(&mut wire, &digest, error.clone())?;
    let decode = |bytes: &[u8], request: &str, validation| {
        read_response(&mut &bytes[..], request, validation)
    };
    if decode(&wire, &digest, false)? != Err(error) {
        return Err(invalid());
    }
    let malformed = |bytes: &[u8], request: &str, validation| {
        matches!(
            decode(bytes, request, validation).map_err(transport),
            Err(TransferError::Confirmed(Failure::Protocol))
        )
    };
    if !malformed(&wire, &digest, true)
        || !malformed(&wire, &sha256_hex(&wire), false)
        || !matches!(
            decode(&wire[..wire.len() - 1], &digest, false).map_err(transport),
            Err(TransferError::Confirmed(Failure::Process))
        )
    {
        return Err(invalid());
    }
    let header = read_frame(&mut wire.as_slice(), META, true)?;
    for (field, replacement) in [
        ("protocol", json!("ONLYALPHA_SPOT_PIPE_V1")),
        ("version", json!(2)),
        ("purpose", json!(purpose(true))),
        ("end", json!(false)),
        ("error", json!(null)),
        (
            "parts",
            json!([descriptor(("completion", wire.len()), &wire)?]),
        ),
    ] {
        let mut changed = header.clone();
        changed[field] = replacement;
        let mut encoded = Vec::new();
        write_frame(&mut encoded, &encode(&changed, META)?)?;
        if !malformed(&encoded, &digest, false) {
            return Err(invalid());
        }
    }
    let mut duplicate = wire.clone();
    duplicate.extend_from_slice(&wire);
    wire.push(0);
    if !malformed(&wire, &digest, false) || !malformed(&duplicate, &digest, false) {
        return Err(invalid());
    }
    Ok(())
}

/// 只在内存中核对两个现货入口的请求头。模拟作用域和占位标识没有执行权，
/// 不提供任何正文，合法头必须到达第一块读取，不能产生计算结果。
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn check_probe_request_headers() -> io::Result<()> {
    let parts = PARTS
        .into_iter()
        .map(|spec| descriptor(spec, spec.0.as_bytes()))
        .collect::<io::Result<Vec<_>>>()?;
    let run = "00000000-0000-4000-8000-000000000001";
    let generation = sha256_hex(b"probe-generation");
    let binding = sha256_hex(b"probe-binding");
    let execution = json!({
        "run":run, "generation":generation, "binding":binding,
        "attempt":"00000000-0000-4000-8000-000000000002", "number":1,
        "worker":"00000000-0000-4000-8000-000000000003"
    });
    let preparation = json!({
        "run":run, "generation":generation, "binding":binding, "revision":3,
        "namespace":"00000000-0000-4000-8000-000000000004",
        "preparation_command_id":"00000000-0000-4000-8000-000000000005",
        "validation_id":"00000000-0000-4000-8000-000000000006",
        "input_fingerprint":sha256_hex(b"input")
    });
    let execute = "BACKTEST_EXECUTION";
    let validate = "BACKTEST_PREPARATION_VALIDATION";
    for (validation, scope, expected, wrong) in [
        (false, execution, execute, validate),
        (true, preparation, validate, execute),
    ] {
        let header = json!({
            "protocol":"ONLYALPHA_SPOT_PIPE_V2", "purpose":expected,
            "scope":scope, "parts":parts
        });
        let check = |request, kind| {
            let mut output = Vec::new();
            let result = child(
                request,
                &mut io::empty(),
                &mut output,
                Some("header-probe"),
                validation,
            );
            if !output.is_empty() || !matches!(result, Err(error) if error.kind() == kind) {
                return Err(invalid());
            }
            Ok(())
        };
        check(header.clone(), io::ErrorKind::UnexpectedEof)?;
        for (field, value) in [
            ("protocol", json!("ONLYALPHA_SPOT_PIPE_V1")),
            ("protocol", json!("ONLYALPHA_SPOT_PIPE_V3")),
            ("version", json!(2)),
            ("purpose", json!(wrong)),
        ] {
            let mut changed = header.clone();
            changed[field] = value;
            check(changed, io::ErrorKind::InvalidData)?;
        }
    }
    Ok(())
}

/// The Mac probe supplies a real multi-chunk component and the original
/// completion. Decoding a frame by itself never creates a verified candidate.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(in crate::worker) fn check_probe_frames(
    component: &[u8],
    body: &[u8],
    proof: &onlyalpha_runtime::trading::backtest::CompletedCallbackBacktest,
) -> io::Result<()> {
    check_recomputation_failure(component, body, proof)?;
    check_probe_request_headers()?;
    let spec = [PARTS[3]];
    let parts = json!([descriptor(spec[0], component)?]);
    let mut wire = Vec::new();
    send(&mut wire, 0, component)?;
    let decode = |bytes: &[u8]| receive(&mut &bytes[..], &spec, &parts);
    if component.len() <= CHUNK
        || decode(&wire)?[0] != component
        || decode(&wire[..wire.len() - 1]).is_ok()
    {
        return Err(invalid());
    }
    // Wrong part, repeated chunk index, altered first byte and wrong length.
    for at in [4, 9 + CHUNK + 8, 9, 3] {
        wire[at] ^= 1;
        if decode(&wire).is_ok() {
            return Err(invalid());
        }
        wire[at] ^= 1;
    }
    wire.push(0);
    if decode(&wire).is_ok() {
        return Err(invalid());
    }
    let digest = sha256_hex(component);
    let mut header = response_header(
        &digest,
        false,
        json!([descriptor(("completion", body.len()), body)?]),
    );
    let mut parts = Blocks::default();
    parts.write_all(body)?;
    let expected = Members::Spot(parts);
    wire.clear();
    send(&mut wire, 0, body)?;
    if success_body(&mut wire.as_slice(), &header, &digest, false, &expected).is_err()
        || success_body(&mut wire.as_slice(), &header, &digest, true, &expected).is_ok()
        || success_body(
            &mut wire.as_slice(),
            &header,
            &sha256_hex(body),
            false,
            &expected,
        )
        .is_ok()
    {
        return Err(invalid());
    }
    for (field, replacement) in [
        ("protocol", json!("ONLYALPHA_SPOT_PIPE_V1")),
        ("protocol", json!("ONLYALPHA_SPOT_PIPE_V3")),
        ("version", json!(1)),
        ("end", json!(false)),
        ("error", json!({})),
        ("request_sha256", json!(sha256_hex(body))),
        ("purpose", json!(purpose(true))),
        ("parts", json!([])),
    ] {
        let mut bad = header.clone();
        bad[field] = replacement;
        if success_body(&mut wire.as_slice(), &bad, &digest, false, &expected).is_ok() {
            return Err(invalid());
        }
    }
    if success_body(
        &mut &wire[..wire.len() - 1],
        &header,
        &digest,
        false,
        &expected,
    )
    .is_ok()
    {
        return Err(invalid());
    }
    let mut duplicate = wire.clone();
    write_frame(&mut duplicate, &encode(&header, META)?)?;
    if success_body(
        &mut duplicate.as_slice(),
        &header,
        &digest,
        false,
        &expected,
    )
    .is_ok()
    {
        return Err(invalid());
    }
    // 仅改变声明长度。与本次原件不符必须在读取第一块之前拒绝，不能因正文短缺或摘要不符才失败。
    header["parts"][0]["length"] = json!(u64::MAX);
    let mut unread = wire.as_slice();
    if !matches!(
        success_body(&mut unread, &header, &digest, false,&expected),
        Err(error) if error.kind() == io::ErrorKind::InvalidData
    ) || unread.len() != wire.len()
    {
        return Err(invalid());
    }
    Ok(())
}

// 仅在受控六根探针运行。两种合法响应下都让本机写入完整的一小段后失效。
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn check_recomputation_failure(
    request: &[u8],
    body: &[u8],
    proof: &onlyalpha_runtime::trading::backtest::CompletedCallbackBacktest,
) -> io::Result<()> {
    if !matches!(
        transport(io::ErrorKind::OutOfMemory.into()),
        TransferError::Unverified(_)
    ) {
        return Err(invalid());
    }
    let digest = sha256_hex(request);
    let mut success = Vec::new();
    write_success(
        &mut success,
        &digest,
        false,
        &Members::Single(body.to_vec()),
    )?;
    let mut rejection = Vec::new();
    write_rejection(
        &mut rejection,
        &digest,
        json!({"category":"EXECUTION_REJECTED","stage":"FINISH","code":"SPOT_SIMULATION_MIN_NOTIONAL"}),
    )?;
    for wire in [&success, &rejection] {
        let mut prefix = [0; 512];
        let result = verify_response(&mut wire.as_slice(), request, false, || {
            proof
                .write_completion(&mut prefix[..])
                .map_err(ComputationFailure::encode)?;
            Err(crate::runtime_generation::Error::Corrupt.into())
        });
        if !matches!(result, Err(TransferError::Unverified(reason)) if reason == "UNPROVEN ENCODE")
            || !body.starts_with(&prefix)
        {
            return Err(invalid());
        }
    }
    if !matches!(
        verify_response(&mut rejection.as_slice(), request, false, || Ok((
            Members::Single(body.to_vec()),
            None
        ))),
        Err(TransferError::Confirmed(Failure::Protocol))
    ) {
        return Err(invalid());
    }
    Ok(())
}
