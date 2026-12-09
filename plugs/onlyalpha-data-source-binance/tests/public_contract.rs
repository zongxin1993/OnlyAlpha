//! 手动授权的真实公开行情专项。核对 Spot 分钟线与 USD-M 历史参考价。
#[path = "support/installation.rs"]
mod installation;
use bigdecimal::BigDecimal;
use onlyalpha_data_source_binance::{
    component_installation::{
        Artifact, FileHistoryRecorder, PublicHttpDriver, TransportClock, install,
    },
    reference_capture::original_sha256,
};
use onlyalpha_domain::{time::OnlyUtcDateTime, trading::OnlyReferencePriceKind};
use onlyalpha_wasm_host::io::ExplicitTlsRoots;
use onlyalpha_wasm_host::{
    HARD_MAX_FUEL_PER_CALL, ResourceBudget, Result, WasmPluginManager,
    io::{
        AuthenticationFields, IoBudget, Method, Response, Route, RouteProtocol, RouteUse, Routes,
        TransportDriver, TransportQueue, TransportRequest, TransportResponse,
    },
    source_plugin::{SourceInstallation, SourceOutput, UsdmReferenceHistoryBinding, types::*},
};
use serde_json::{Value, value::RawValue};
use std::{
    cell::RefCell,
    env, fs,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    rc::Rc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MINUTE_MS: i64 = 60_000;
fn public_route(host: &str, key: &str, path: &str, keys: &[&str]) -> Route {
    Route {
        key: key.into(),
        host: host.into(),
        port: 443,
        path: path.into(),
        purpose: RouteUse::SourceRead,
        protocol: RouteProtocol::Https {
            method: Method::Get,
            query_keys: keys.iter().map(|s| s.to_string()).collect(),
        },
        credential: None,
        authentication: AuthenticationFields::default(),
    }
}

fn routes(host: &str) -> Routes {
    Routes::new([
        public_route(
            host,
            "exchange-info",
            "/api/v3/exchangeInfo",
            &["symbols", "showPermissionSets"],
        ),
        public_route(
            host,
            "klines",
            "/api/v3/klines",
            &["symbol", "interval", "startTime", "endTime", "limit"],
        ),
    ])
    .unwrap()
}
fn authorized_public_inputs() -> (ExplicitTlsRoots, [Vec<u8>; 3], [String; 3]) {
    assert_eq!(
        env::var("ONLYALPHA_BINANCE_PUBLIC_TEST_AUTHORIZED").as_deref(),
        Ok("1")
    );
    let path = env::var_os("ONLYALPHA_BINANCE_PUBLIC_TEST_CA_PEM").expect("需要专项信任根路径");
    let trust = ExplicitTlsRoots::new(vec![fs::read(path).unwrap()]).unwrap();
    let dir =
        env::var_os("ONLYALPHA_WASM_CORE_DIR").expect("需要编译的 Binance Source 及两个核验器");
    let components = ["component", "lookup_verifier", "reference_verifier"]
        .map(|name| installation::bytes(Path::new(&dir), name));
    let hashes = components.each_ref().map(|bytes| original_sha256(bytes));
    (trust, components, hashes)
}

#[tokio::test]
#[ignore = "真实 Binance 公共行情专项，需显式授权并提供信任根和编译工件"]
async fn authorized_public_spot_reference_and_closed_minutes_on_three_environments() {
    let (trust, components, hashes) = authorized_public_inputs();
    let artifact = |i: usize| Artifact {
        bytes: &components[i],
        sha256: &hashes[i],
    };
    let root = env::temp_dir().join(format!(
        "onlyalpha-public-bars-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    for (environment, profile, host, source) in [
        (
            "GLOBAL",
            "PUBLIC_MARKET_DATA",
            "data-api.binance.vision",
            "binance.spot.market_data.live",
        ),
        (
            "US",
            "DEFAULT",
            "api.binance.us",
            "binance.spot.market_data.us",
        ),
        (
            "SPOT_TESTNET",
            "DEFAULT",
            "testnet.binance.vision",
            "binance.spot.market_data.spot_testnet",
        ),
    ] {
        let deadline = Instant::now() + Duration::from_secs(30);
        tokio::time::timeout_at(deadline.into(), async {
            let mut spec = installation::spot_installation(&hashes[0]);
            let Configuration::Spot(config) = &mut spec.configuration else {
                unreachable!()
            };
            config.environment = environment.into();
            config.endpoint_profile = profile.into();
            config.timeout_ns = 30_000_000_000;
            let clock = TransportClock::default();
            let mut transport = PublicHttpDriver::spot(config, &trust, clock, None).unwrap();
            let server = transport.spot_server_time(deadline).await.unwrap();
            spec.profile.identity.environment = environment.into();
            spec.profile.identity.source_id = source.into();
            if environment != "SPOT_TESTNET" {
                spec.profile
                    .capabilities
                    .retain(|c| *c != Capability::ReferenceCapture)
            }
            let identity = spec.profile.identity.clone();
            let routes = routes(host);
            spec.io_budget.timeout_ns = config.timeout_ns;
            spec.routes = routes.clone();
            let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
            let mut session =
                install(&manager, artifact(0), artifact(1), artifact(2), spec, None).unwrap();
            let assets = session
                .start(
                    OperationRequest::Instruments(vec!["BTCUSDT".into()]),
                    &mut transport,
                    &clock,
                    None,
                )
                .unwrap()
                .next()
                .await
                .unwrap();
            let SourceOutput::Finished(OperationResult::Instruments(assets)) = assets else {
                panic!("缺少标的")
            };
            let [asset] = assets.as_slice() else {
                panic!("预期仅返回 BTCUSDT")
            };
            assert_eq!(asset.raw_symbol, "BTCUSDT");
            let end_ms = server.div_euclid(MINUTE_MS) * MINUTE_MS;
            let start_ms = end_ms - 2 * MINUTE_MS;
            let request = OperationRequest::History(MarketHistory {
                instrument: asset.clone(),
                minutes: 1,
                start_ms,
                end_ms,
            });
            let mut recorder = FileHistoryRecorder::open(
                &root,
                environment,
                &hashes[0],
                identity,
                request.clone(),
                routes,
                1_048_576,
                8,
            )
            .unwrap();
            let result = session
                .start(request, &mut transport, &clock, Some(&mut recorder))
                .unwrap()
                .next()
                .await
                .unwrap();
            let SourceOutput::Finished(OperationResult::Bars(bars)) = result else {
                panic!("缺少已确认分钟线")
            };
            assert_eq!(bars.len(), 2, "{environment}");
            for (i, bar) in bars.iter().enumerate() {
                let open = start_ms + i as i64 * MINUTE_MS;
                assert_eq!(
                    bar.start
                        .parse::<OnlyUtcDateTime>()
                        .unwrap()
                        .timestamp()
                        .total_nanoseconds(),
                    i128::from(open) * 1_000_000
                );
                assert_eq!(
                    bar.end
                        .parse::<OnlyUtcDateTime>()
                        .unwrap()
                        .timestamp()
                        .total_nanoseconds(),
                    i128::from(open + MINUTE_MS) * 1_000_000
                );
                assert!(bar.closed);
            }
        })
        .await
        .expect("整次行情查询超时")
    }
    fs::remove_dir_all(root).unwrap();
}

const USDM_HOST: &str = "fapi.binance.com";
const USDM_SYMBOL: &str = "BTCUSDT";
const USDM_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const USDM_TIMEOUT_NS: u64 = 30_000_000_000;
const USDM_REFERENCE_ROUTES: [(ReferenceRole, &str, &str); 2] = [
    (
        ReferenceRole::UsdmExchangeInfo,
        "usdm-exchange-info",
        "/fapi/v1/exchangeInfo",
    ),
    (
        ReferenceRole::UsdmFundingInfo,
        "usdm-funding-info",
        "/fapi/v1/fundingInfo",
    ),
];
const USDM_HISTORY_ROUTES: [(UsdmHistoryKind, PriceKind, &str, &str, &str); 2] = [
    (
        UsdmHistoryKind::Mark,
        PriceKind::Mark,
        "usdm-mark",
        "/fapi/v1/markPriceKlines",
        "symbol",
    ),
    (
        UsdmHistoryKind::Index,
        PriceKind::Index,
        "usdm-index",
        "/fapi/v1/indexPriceKlines",
        "pair",
    ),
];

struct PublicRead {
    request: TransportRequest,
    response: Response,
}

struct CapturedPublicReads {
    driver: PublicHttpDriver,
    root: PathBuf,
    reads: Rc<RefCell<Vec<PublicRead>>>,
}

impl TransportDriver for CapturedPublicReads {
    type Response = Pin<Box<dyn Future<Output = TransportResponse>>>;

    fn start_read(
        &mut self,
        request: &TransportRequest,
        deadline_ns: u64,
        response_limit: usize,
    ) -> Result<Self::Response> {
        let TransportRequest::Http(http) = request else {
            panic!("公开 USD-M 专项只允许 HTTPS GET")
        };
        assert_eq!(http.route().host, USDM_HOST);
        assert_eq!(http.route().port, 443);
        assert_eq!(http.method(), Method::Get);
        assert!(http.route().credential.is_none());
        assert!(http.body().is_empty());
        let route = http.route().key.clone();
        let request_record = request.clone();
        let capture = Rc::clone(&self.reads);
        let root = self.root.clone();
        let response = self
            .driver
            .start_read(request, deadline_ns, response_limit)?;
        Ok(Box::pin(async move {
            let response = response.await;
            match &response {
                TransportResponse::Http(raw) => {
                    let mut capture = capture.borrow_mut();
                    let path = root.join(format!("{:02}-{route}.body", capture.len() + 1));
                    fs::write(&path, &raw.bytes).unwrap();
                    eprintln!("{route} HTTP {} {}", raw.status, path.display());
                    capture.push(PublicRead {
                        request: request_record,
                        response: raw.clone(),
                    });
                }
                TransportResponse::TimedOut => eprintln!("{route} 请求超时"),
                TransportResponse::Unavailable => eprintln!("{route} 无法读取公开响应"),
                _ => panic!("{route} 不是 HTTPS 读取结果"),
            }
            response
        }))
    }

    fn release_stream(&mut self, stream: u64) {
        self.driver.release_stream(stream);
    }
}

fn usdm_routes() -> Routes {
    Routes::new(
        USDM_REFERENCE_ROUTES
            .into_iter()
            .map(|(_, key, path)| public_route(USDM_HOST, key, path, &[]))
            .chain(
                USDM_HISTORY_ROUTES
                    .into_iter()
                    .map(|(_, _, key, path, selector)| {
                        public_route(
                            USDM_HOST,
                            key,
                            path,
                            &[selector, "interval", "startTime", "endTime", "limit"],
                        )
                    }),
            ),
    )
    .unwrap()
}

fn utc_ns(value: &str) -> i128 {
    value
        .parse::<OnlyUtcDateTime>()
        .unwrap()
        .timestamp()
        .total_nanoseconds()
}

#[tokio::test]
#[ignore = "真实 Binance 公共行情专项，需显式授权并提供信任根和编译工件"]
async fn authorized_public_usdm_mark_and_index_history() {
    let (trust, components, hashes) = authorized_public_inputs();
    let artifact = |index: usize| Artifact {
        bytes: &components[index],
        sha256: &hashes[index],
    };
    let root = env::temp_dir().join(format!(
        "onlyalpha-public-usdm-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    eprintln!("USD-M 原始证据目录 {}", root.display());

    let config = BinanceUsdmConfig {
        rest_base_url: format!("https://{USDM_HOST}"),
        timeout_ns: USDM_TIMEOUT_NS,
        max_response_bytes: USDM_RESPONSE_BYTES.try_into().unwrap(),
        rest_page_size: 1,
    };
    let routes = usdm_routes();
    let identity = Identity {
        provider: "binance".into(),
        venue: "BINANCE".into(),
        market: "USD_M".into(),
        environment: "GLOBAL".into(),
        source_id: "BINANCE_USDM".into(),
    };
    // USD-M exchangeInfo 返回全市场目录，WASM 在一次调用内计算原件摘要。
    let manager = WasmPluginManager::new(ResourceBudget {
        max_fuel_per_call: HARD_MAX_FUEL_PER_CALL,
        ..ResourceBudget::default()
    })
    .unwrap();
    let mut session = install(
        &manager,
        artifact(0),
        artifact(1),
        artifact(2),
        SourceInstallation {
            artifact_sha256: hashes[0].clone(),
            declaration: installation::declaration(),
            configuration: Configuration::Usdm(config.clone()),
            profile: SourceProfile {
                identity: identity.clone(),
                normalizer: "binance.usdm.native".into(),
                capabilities: vec![Capability::UsdmReference, Capability::UsdmHistory],
                resume_max_bars: 0,
                constructions: vec![],
            },
            routes: routes.clone(),
            queue: TransportQueue::new(1, 1).unwrap(),
            io_budget: IoBudget {
                timeout_ns: config.timeout_ns,
                requests: 2,
                request_bytes: 4096,
                response_bytes: USDM_RESPONSE_BYTES,
                output_bytes: 2 * USDM_RESPONSE_BYTES,
                streams: 0,
            },
            component_handles: 16,
            reference_routes: USDM_REFERENCE_ROUTES
                .map(|(role, route, _)| (role, route.into()))
                .into(),
        },
        None,
    )
    .unwrap();
    let clock = TransportClock::default();
    let reads = Rc::new(RefCell::new(Vec::new()));
    let mut driver = CapturedPublicReads {
        driver: PublicHttpDriver::usdm(&config, &trust, clock).unwrap(),
        root: root.clone(),
        reads: Rc::clone(&reads),
    };
    let SourceOutput::Finished(OperationResult::RawReference(parts)) = session
        .start(
            OperationRequest::FetchUsdmPublicReference,
            &mut driver,
            &clock,
            None,
        )
        .unwrap()
        .next()
        .await
        .expect("公开 USD-M 标的目录读取失败")
    else {
        panic!("缺少 USD-M 公开标的目录")
    };
    let exchange_digest = {
        let reads = reads.borrow();
        assert_eq!(reads.len(), 2);
        assert_eq!(parts.len(), 2);
        for ((read, part), (role, key, path)) in reads.iter().zip(&parts).zip(USDM_REFERENCE_ROUTES)
        {
            let TransportRequest::Http(http) = &read.request else {
                panic!("缺少目录 HTTP 请求")
            };
            assert_eq!(http.route().key, key);
            assert_eq!(http.route().path, path);
            assert!(http.parameters().is_empty());
            assert_eq!(read.response.status, 200);
            assert_eq!(part.role, role);
            assert_eq!(part.source_ref, path);
            assert!(part.request_parameters.is_empty());
            assert!(
                part.bytes == read.response.bytes,
                "目录原件与实际响应不一致"
            );
            assert_eq!(part.original_sha256, original_sha256(&read.response.bytes));
        }
        original_sha256(&reads[0].response.bytes)
    };
    eprintln!("USD-M exchangeInfo SHA-256 {exchange_digest}");
    let binding =
        UsdmReferenceHistoryBinding::from_exchange_info(&parts[0], &exchange_digest, USDM_SYMBOL)
            .expect("标的目录无法独立绑定 BTCUSDT");

    let start_ns = utc_ns("2026-09-01T07:57:00Z");
    let end_ns = utc_ns("2026-09-01T07:59:00Z");
    let start_ms = i64::try_from(start_ns / 1_000_000).unwrap();
    let end_ms = i64::try_from(end_ns / 1_000_000).unwrap();
    let open = |capture: &str, scope: &OperationRequest, binding: &UsdmReferenceHistoryBinding| {
        FileHistoryRecorder::open(
            &root,
            capture,
            &hashes[0],
            identity.clone(),
            scope.clone(),
            routes.clone(),
            1_048_576,
            2,
        )
        .unwrap()
        .with_usdm_reference_history(binding.clone())
        .unwrap()
    };
    let mut finished = Vec::new();
    for (kind, _, capture, _, _) in USDM_HISTORY_ROUTES {
        let request = UsdmHistoryRequest {
            instrument: installation::usdm_instrument(),
            data_version: "binance-public-usdm-2026-09-01".into(),
            start_ms,
            end_ms,
            kind,
        };
        let scope = OperationRequest::UsdmHistory(request.clone());
        let mut recorder = open(capture, &scope, &binding);
        let result = session
            .start_usdm_reference_history(request, &binding, &mut driver, &clock, &mut recorder)
            .unwrap()
            .next()
            .await
            .unwrap_or_else(|error| panic!("{capture} 冻结历史窗口失败: {error}"));
        let SourceOutput::Finished(OperationResult::Facts(batch)) = result else {
            panic!("{capture} 缺少历史参考价")
        };
        assert_eq!(batch.receipts.len(), 2, "{capture}");
        assert_eq!(batch.facts.len(), 2, "{capture}");
        eprintln!("{capture} [{start_ms}, {end_ms}) {:?}", batch.receipts);
        finished.push((scope, batch));
    }

    drop(driver);
    drop(session);
    let original = fs::read(root.join("01-usdm-exchange-info.body")).unwrap();
    let original = ReferencePart {
        bytes: original,
        ..parts[0].clone()
    };
    let binding =
        UsdmReferenceHistoryBinding::from_exchange_info(&original, &exchange_digest, USDM_SYMBOL)
            .expect("原始目录证据无法重开");
    let reads = reads.borrow();
    assert_eq!(reads.len(), 6);
    for (((scope, batch), (_, expected_kind, capture, path, selector)), wire_pages) in finished
        .into_iter()
        .zip(USDM_HISTORY_ROUTES)
        .zip(reads[2..].chunks_exact(2))
    {
        let recorder = open(capture, &scope, &binding);
        let replayed = recorder
            .read_usdm_reference_history(&batch.receipts)
            .unwrap_or_else(|error| panic!("{capture} 离线读回失败: {error}"));
        assert_eq!(replayed.len(), 2, "{capture}");
        let domain_kind = match expected_kind {
            PriceKind::Mark => OnlyReferencePriceKind::Mark,
            PriceKind::Index => OnlyReferencePriceKind::Index,
            _ => unreachable!(),
        };
        for (index, (((receipt, fact), wire), replay)) in batch
            .receipts
            .iter()
            .zip(&batch.facts)
            .zip(wire_pages)
            .zip(replayed)
            .enumerate()
        {
            let open_ms = start_ms + i64::try_from(index).unwrap() * MINUTE_MS;
            let close_ms = open_ms + MINUTE_MS;
            assert_eq!(receipt.sequence, u64::try_from(index).unwrap() + 1);
            let TransportRequest::Http(http) = &wire.request else {
                panic!("{capture} 缺少历史页请求")
            };
            assert_eq!(http.route().key, capture);
            assert_eq!(http.route().path, path);
            let expected_parameters: [(String, String); 5] = [
                (selector.into(), USDM_SYMBOL.into()),
                ("startTime".into(), open_ms.to_string()),
                ("endTime".into(), (close_ms - 1).to_string()),
                ("limit".into(), "1".into()),
                ("interval".into(), "1m".into()),
            ];
            assert_eq!(http.parameters(), &expected_parameters);
            let raw = &wire.response;
            assert_eq!(raw.status, 200);
            assert_eq!(replay.received_at_ns, raw.received_at_ns);
            assert!(end_ns <= i128::from(replay.request_started_at_ns));
            assert!(replay.request_started_at_ns <= raw.received_at_ns);
            let [raw_row]: [&RawValue; 1] = serde_json::from_slice(&raw.bytes).unwrap();
            assert_eq!(replay.raw, raw_row.get());
            let row: [Value; 12] = serde_json::from_str(raw_row.get()).unwrap();
            assert_eq!(row[0].as_i64(), Some(open_ms));
            assert_eq!(row[6].as_i64(), Some(close_ms - 1));
            let Fact::ReferencePrice(fact) = fact else {
                panic!("{capture} 缺少独立参考价事实")
            };
            assert_eq!(fact.kind, expected_kind);
            assert_eq!(fact.instrument, "BTCUSDT-PERP.BINANCE");
            assert_eq!(utc_ns(&fact.event_at), i128::from(close_ms) * 1_000_000);
            let initialized_ns = utc_ns(&fact.initialized_at);
            assert!((0..1000).contains(&(i128::from(raw.received_at_ns) - initialized_ns)));
            let close = row[4].as_str().unwrap().parse::<BigDecimal>().unwrap();
            assert_eq!(fact.value.0.parse::<BigDecimal>().unwrap(), close);
            assert_eq!(
                i64::from(fact.value.1),
                close.as_bigint_and_exponent().1.max(0)
            );
            let row_digest = original_sha256(raw_row.get().as_bytes());
            assert_eq!(
                fact.lineage.source_sha256.as_deref(),
                Some(row_digest.as_str())
            );
            let recovered = replay.fact;
            assert_eq!(*recovered.kind(), domain_kind);
            assert_eq!(recovered.instrument_id().to_string(), fact.instrument);
            assert_eq!(recovered.ts_event().to_string(), fact.event_at);
            assert_eq!(recovered.ts_init().to_string(), fact.initialized_at);
            assert_eq!(recovered.value().value().to_string(), fact.value.0);
            assert_eq!(recovered.value().precision(), fact.value.1);
            assert_eq!(recovered.fact_id(), &fact.lineage.fact_id);
            assert_eq!(recovered.source(), &fact.lineage.source);
            assert_eq!(
                recovered.source_sequence().to_string(),
                fact.lineage.source_sequence
            );
            assert_eq!(recovered.data_version(), &fact.lineage.data_version);
            assert_eq!(recovered.revision().to_string(), fact.lineage.revision);
            assert_eq!(recovered.provider_evidence_id(), &fact.lineage.evidence_id);
            assert_eq!(recovered.source_record_hash(), &fact.lineage.source_sha256);
            eprintln!(
                "{capture} 页 {} [{open_ms}, {close_ms}) 发起 {} 接收 {} 原行 SHA-256 {row_digest}",
                receipt.sequence, replay.request_started_at_ns, replay.received_at_ns,
            );
        }
    }
}
