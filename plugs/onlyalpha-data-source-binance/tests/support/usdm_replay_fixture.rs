//! 将现有本地 TLS 专项采集的历史页冻结为 USD-M 回测参考数据。
use onlyalpha_data_source_binance::{
    component_installation::{FileHistoryRecorder, PublicHttpDriver, TransportClock},
    reference_capture::original_sha256,
};
use onlyalpha_wasm_host::{
    Result,
    io::{IoClock, Receipt, Route, TransportDriver, TransportRequest, TransportResponse},
    source_plugin::{
        SourceRecorder,
        types::{Identity, ReferencePart, UsdmHistoryKind, UsdmHistoryRequest},
    },
};
use serde_json::{Value, json};
use std::{env, fs, future::Future, path::Path, pin::Pin};

pub(super) const START_MS: i64 = 1_788_249_420_000;
pub(super) const END_MS: i64 = START_MS + 60_000;
pub(super) const DATA_VERSION: &str = "fixture-v2";
pub(super) const EXCHANGE_INFO: &str = r#"{"serverTime":1788249480000,"symbols":[{"baseAsset":"BTC","contractType":"PERPETUAL","marginAsset":"USDT","pair":"BTCUSDT","quoteAsset":"USDT","symbol":"BTCUSDT"}]}"#;
const REQUEST_STARTED_NS: i64 = END_MS * 1_000_000 + 1_000;
const RECEIVED_NS: i64 = END_MS * 1_000_000 + 1_000_000_000;
const EXPECTED_ROWS: &str =
    include_str!("../../../../test-data/crypto-backtest/usdm-history-reference-rows.json");

pub(super) fn body(kind: UsdmHistoryKind) -> String {
    let close = match kind {
        UsdmHistoryKind::Mark => "60000.00",
        UsdmHistoryKind::Index => "59990.00",
        _ => panic!("expected MARK or INDEX replay input"),
    };
    json!([[
        START_MS,
        close,
        "60010.00",
        "59980.00",
        close,
        "0",
        END_MS - 1,
        "0",
        0,
        "0",
        "0",
        "0"
    ]])
    .to_string()
}

pub(super) struct HistoryClock {
    live: TransportClock,
    controlled: bool,
}

impl HistoryClock {
    pub(super) fn new(live: TransportClock, controlled: bool) -> Self {
        Self { live, controlled }
    }
}

impl IoClock for HistoryClock {
    fn monotonic_ns(&self) -> u64 {
        self.live.monotonic_ns()
    }

    fn received_at_ns(&self) -> i64 {
        if self.controlled {
            REQUEST_STARTED_NS
        } else {
            self.live.received_at_ns()
        }
    }

    async fn until(&self, deadline_ns: u64) {
        self.live.until(deadline_ns).await;
    }
}

pub(super) struct HistoryDriver {
    live: PublicHttpDriver,
    controlled: bool,
}

impl HistoryDriver {
    pub(super) fn new(live: PublicHttpDriver, controlled: bool) -> Self {
        Self { live, controlled }
    }
}

impl TransportDriver for HistoryDriver {
    type Response = Pin<Box<dyn Future<Output = TransportResponse> + Send>>;

    fn start_read(
        &mut self,
        request: &TransportRequest,
        deadline_ns: u64,
        response_limit: usize,
    ) -> Result<Self::Response> {
        let response = self.live.start_read(request, deadline_ns, response_limit)?;
        if !self.controlled
            || !matches!(request, TransportRequest::Http(http)
                if matches!(http.route().key.as_str(), "usdm-mark" | "usdm-index"))
        {
            return Ok(response);
        }
        Ok(Box::pin(async move {
            let mut response = response.await;
            if let TransportResponse::Http(http) = &mut response {
                // 测试时钟仅在真实 TLS 响应完成后提供接收时刻。
                http.received_at_ns = RECEIVED_NS;
            }
            response
        }))
    }

    fn release_stream(&mut self, stream: u64) {
        self.live.release_stream(stream);
    }
}

pub(super) struct CaptureContext<'a> {
    pub root: &'a Path,
    pub hashes: &'a [String; 3],
    pub identity: &'a Identity,
    pub input: &'a UsdmHistoryRequest,
    pub routes: &'a [Route],
    pub exchange_info: &'a ReferencePart,
}

pub(super) struct CapturedReplayPage {
    name: &'static str,
    common: Value,
    binding: Value,
    exchange_info: Vec<u8>,
    page: Vec<u8>,
    source_row: Value,
}

pub(super) fn capture(
    ctx: CaptureContext<'_>,
    reopened: &FileHistoryRecorder,
    receipts: &[Receipt],
) -> CapturedReplayPage {
    let name = match ctx.input.kind {
        UsdmHistoryKind::Mark => "mark",
        UsdmHistoryKind::Index => "index",
        _ => panic!("expected MARK or INDEX replay capture"),
    };
    assert_eq!(ctx.input.start_ms, START_MS);
    assert_eq!(ctx.input.end_ms, END_MS);
    assert_eq!(ctx.input.data_version, DATA_VERSION);
    assert_eq!(ctx.exchange_info.bytes, EXCHANGE_INFO.as_bytes());
    assert_eq!(
        ctx.exchange_info.original_sha256,
        original_sha256(&ctx.exchange_info.bytes)
    );

    let verified = reopened.read_usdm_reference_history(receipts).unwrap();
    let [row] = verified.as_slice() else {
        panic!("expected one verified reference slot per fixture series");
    };
    assert_eq!(row.request_started_at_ns, REQUEST_STARTED_NS);
    assert_eq!(row.received_at_ns, RECEIVED_NS);
    let [receipt] = receipts else {
        panic!("expected one production receipt per fixture series");
    };
    let id = reopened.capture_id();
    let page = fs::read(
        ctx.root
            .join(id)
            .join(format!("{:016}-{}", receipt.sequence, receipt.sha256)),
    )
    .unwrap();
    assert_eq!(original_sha256(&page), receipt.sha256);

    let [component, lookup_verifier, reference_verifier] = ctx.hashes;
    CapturedReplayPage {
        name,
        common: json!({
            "artifacts": {
                "component_sha256": component,
                "lookup_verifier_sha256": lookup_verifier,
                "reference_verifier_sha256": reference_verifier,
            },
            "data_version": ctx.input.data_version,
            "exchange_info_sha256": ctx.exchange_info.original_sha256,
            "end_ms": ctx.input.end_ms,
            "identity": ctx.identity,
            "instrument": ctx.input.instrument,
            "provenance": "controlled-localhost-tls-wasm",
            "start_ms": ctx.input.start_ms,
        }),
        binding: json!({
            "id": id,
            "receipts": receipts,
            "routes": ctx.routes,
            "request_started_at_ns": row.request_started_at_ns,
            "received_at_ns": row.received_at_ns,
        }),
        exchange_info: ctx.exchange_info.bytes.clone(),
        page,
        source_row: row.source_cut_row(),
    }
}

pub(super) fn finish([mark, index]: [CapturedReplayPage; 2]) {
    assert_eq!([mark.name, index.name], ["mark", "index"]);
    assert_eq!(mark.common, index.common);
    assert_eq!(mark.exchange_info, index.exchange_info);
    assert_ne!(mark.binding["id"], index.binding["id"]);
    let rows = [mark.source_row, index.source_row];
    let expected: Vec<Value> = serde_json::from_str(EXPECTED_ROWS).unwrap();
    assert_eq!(rows.as_slice(), expected.as_slice());

    let Some(output) = env::var_os("ONLYALPHA_USDM_REPLAY_FIXTURE_OUTPUT") else {
        return;
    };
    let output = Path::new(&output);
    let temporary_root = env::temp_dir().canonicalize().unwrap();
    let parent = output.parent().unwrap().canonicalize().unwrap();
    let name = output.file_name().unwrap();
    assert!(output.is_absolute() && parent.starts_with(&temporary_root));
    let output = parent.join(name);
    fs::create_dir(&output).expect("fixture output must be a new temporary directory");
    let archive = output.join("usdm-reference-history");
    fs::create_dir(&archive).unwrap();
    fs::write(archive.join("exchange-info.json"), &mark.exchange_info).unwrap();
    fs::write(archive.join("mark.page"), &mark.page).unwrap();
    fs::write(archive.join("index.page"), &index.page).unwrap();
    let mut manifest = mark.common;
    manifest["captures"] = json!({"mark": mark.binding, "index": index.binding});
    write_json(&archive.join("manifest.json"), &manifest);
    write_json(
        &output.join("usdm-history-reference-rows.json"),
        &Value::Array(rows.into()),
    );
    eprintln!("exported USD-M replay fixture to {}", output.display());
}

fn write_json(path: &Path, value: &Value) {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap();
    bytes.push(b'\n');
    fs::write(path, bytes).unwrap();
}
