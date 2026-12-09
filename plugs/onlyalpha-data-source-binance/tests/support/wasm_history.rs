use super::*;
use onlyalpha_data_source_binance::component_installation::{
    FileHistoryRecorder, PublicHttpDriver, TransportClock,
};
use onlyalpha_wasm_host::io::ExplicitTlsRoots;
use onlyalpha_wasm_host::{
    io::{AuthenticationFields, Method, Route, RouteProtocol, RouteUse},
    source_plugin::{
        SourceInstallation, SourceOutput, SourceRecorder, UsdmReferenceHistoryBinding,
    },
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::Arc,
    time::Duration,
};
#[path = "usdm_replay_fixture.rs"]
mod replay_fixture;

const CA: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/ca.pem");
const CERT: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/server.pem");
const KEY: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/server-key.pem");
#[tokio::test]
async fn usdm_tls_pages_are_confirmed_reopened_and_bound_to_the_original_request() {
    let historical_routes = [
        (
            UsdmHistoryKind::Contract,
            "usdm-contract",
            "/fapi/v1/klines",
            "symbol",
        ),
        (
            UsdmHistoryKind::Mark,
            "usdm-mark",
            "/fapi/v1/markPriceKlines",
            "symbol",
        ),
        (
            UsdmHistoryKind::Index,
            "usdm-index",
            "/fapi/v1/indexPriceKlines",
            "pair",
        ),
        (
            UsdmHistoryKind::Funding,
            "usdm-funding",
            "/fapi/v1/fundingRate",
            "symbol",
        ),
    ];
    let mut replay_pages = Vec::new();
    for (kind, route, path, symbol_key) in historical_routes {
        if matches!(kind, UsdmHistoryKind::Mark | UsdmHistoryKind::Index) {
            let captured =
                confirmed_pages(kind, route, path, symbol_key, HistoryCase::ReplayFixture)
                    .await
                    .expect("missing controlled replay capture");
            replay_pages.push(captured);
        }
    }
    let [mark, index] = replay_pages
        .try_into()
        .ok()
        .expect("expected MARK and INDEX captures");
    replay_fixture::finish([mark, index]);

    for (kind, route, path, symbol_key) in historical_routes {
        confirmed_pages(kind, route, path, symbol_key, HistoryCase::Confirmed).await;
        if matches!(kind, UsdmHistoryKind::Contract) {
            confirmed_pages(kind, route, path, symbol_key, HistoryCase::RecordingFailure).await;
        }
        let invalid = match kind {
            UsdmHistoryKind::Contract => vec![
                "not-json".to_string(),
                serde_json::json!([candle(0), candle(0)]).to_string(),
                serde_json::json!([candle(60_000), candle(0)]).to_string(),
            ],
            UsdmHistoryKind::Funding => vec![r#"[{"symbol":"ETHUSDT","fundingTime":1}]"#.into()],
            UsdmHistoryKind::Mark | UsdmHistoryKind::Index => {
                vec!["[]".into(), serde_json::json!([candle(60_000)]).to_string()]
            }
        };
        for body in invalid {
            let rejected = RejectedPage {
                status: 200,
                content_type: Some("application/json"),
                body,
            };
            confirmed_pages(
                kind,
                route,
                path,
                symbol_key,
                HistoryCase::Rejected(rejected),
            )
            .await;
        }
        if matches!(kind, UsdmHistoryKind::Mark) {
            let restricted = RejectedPage {
                status: 451,
                content_type: Some("text/html"),
                body: "<html>Unavailable</html>".into(),
            };
            confirmed_pages(
                kind,
                route,
                path,
                symbol_key,
                HistoryCase::Rejected(restricted),
            )
            .await;
        }
        if matches!(kind, UsdmHistoryKind::Index) {
            let limited = RejectedPage {
                status: 429,
                content_type: None,
                body: "Too many requests".into(),
            };
            confirmed_pages(
                kind,
                route,
                path,
                symbol_key,
                HistoryCase::Rejected(limited),
            )
            .await;
        }
    }
}

enum HistoryCase {
    Confirmed,
    Rejected(RejectedPage),
    RecordingFailure,
    ReplayFixture,
}

struct RejectedPage {
    status: u16,
    content_type: Option<&'static str>,
    body: String,
}

async fn confirmed_pages(
    kind: UsdmHistoryKind,
    route: &str,
    path: &'static str,
    symbol_key: &'static str,
    case: HistoryCase,
) -> Option<replay_fixture::CapturedReplayPage> {
    let controlled = matches!(case, HistoryCase::ReplayFixture);
    let fail_recording = matches!(case, HistoryCase::RecordingFailure);
    let rejected = match case {
        HistoryCase::Rejected(page) => Some(page),
        _ => None,
    };
    let funding = matches!(kind, UsdmHistoryKind::Funding);
    let reference_history = matches!(kind, UsdmHistoryKind::Mark | UsdmHistoryKind::Index);
    let invalid = rejected.is_some();
    let status = rejected.as_ref().map_or(200, |page| page.status);
    let limit = if invalid { 2 } else { 1 };
    let (start, end, data_version) = if controlled {
        (
            replay_fixture::START_MS,
            replay_fixture::END_MS,
            replay_fixture::DATA_VERSION,
        )
    } else {
        (0, if funding { 100 } else { 120_000 }, "series-1")
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let dir = env::var_os("ONLYALPHA_WASM_CORE_DIR").unwrap();
    let files =
        ["component", "lookup_verifier", "reference_verifier"].map(|n| bytes(Path::new(&dir), n));
    let hashes = files.each_ref().map(|v| original_sha256(v));
    let a = |index: usize| Artifact {
        bytes: &files[index],
        sha256: &hashes[index],
    };
    let c = BinanceUsdmConfig {
        rest_base_url: format!("HtTpS://LOCALHOST:{port}"),
        timeout_ns: 5_000_000_000,
        max_response_bytes: 65536,
        rest_page_size: limit,
    };
    let identity = Identity {
        provider: "binance".into(),
        venue: "BINANCE".into(),
        market: "USD_M".into(),
        environment: "GLOBAL".into(),
        source_id: "BINANCE_USDM".into(),
    };
    let ref_routes = [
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
    let reference = route == "usdm-contract" && !invalid && !fail_recording;
    let fetch_reference = reference || reference_history;
    let reference_bodies = if controlled {
        [replay_fixture::EXCHANGE_INFO, REFERENCE_BODIES[1]]
    } else {
        REFERENCE_BODIES
    };
    let make_routes = |host: &str, port| {
        std::iter::once(Route {
            key: route.into(),
            host: host.into(),
            port,
            path: path.into(),
            purpose: RouteUse::SourceRead,
            protocol: RouteProtocol::Https {
                method: Method::Get,
                query_keys: [symbol_key, "startTime", "endTime", "limit"]
                    .into_iter()
                    .chain((!funding).then_some("interval"))
                    .map(String::from)
                    .collect(),
            },
            credential: None,
            authentication: AuthenticationFields::default(),
        })
        .chain(ref_routes.iter().map(|(_, name, path)| Route {
            key: name.to_string(),
            port,
            host: host.into(),
            path: path.to_string(),
            purpose: RouteUse::SourceRead,
            protocol: RouteProtocol::Https {
                method: Method::Get,
                query_keys: Default::default(),
            },
            credential: None,
            authentication: Default::default(),
        }))
        .collect::<Vec<_>>()
    };
    let route_definitions = make_routes("LOCALHOST", port);
    let routes = Routes::new(route_definitions.clone()).unwrap();
    let installation = |configuration, routes: Routes| SourceInstallation {
        artifact_sha256: hashes[0].clone(),
        declaration: declaration(),
        configuration: Configuration::Usdm(configuration),
        profile: SourceProfile {
            identity: identity.clone(),
            normalizer: "binance.usdm.native".into(),
            capabilities: vec![Capability::UsdmReference, Capability::UsdmHistory],
            resume_max_bars: 0,
            constructions: vec![],
        },
        routes,
        queue: TransportQueue::new(1, 1).unwrap(),
        io_budget: IoBudget {
            timeout_ns: 5_000_000_000,
            requests: 4,
            request_bytes: 4096,
            response_bytes: 65536,
            output_bytes: 1048576,
            streams: 0,
        },
        component_handles: 16,
        reference_routes: ref_routes
            .iter()
            .map(|(role, key, _)| (*role, key.to_string()))
            .collect(),
    };
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let trust = ExplicitTlsRoots::new(vec![CA.into()]).unwrap();
    let clock = TransportClock::default();
    if reference {
        for (url, valid) in [
            ("https://example.com", true),
            ("HTTPS://example.com/", true),
            ("https://EXAMPLE.com/", true),
            ("https://ascii-label.example/", true),
            ("https://example.com:00443/", true),
            ("https://127.0.0.1:9443/", true),
            ("https://example.com/api", false),
            ("https://example.com/.%2f", false),
            ("http://example.com", false),
            ("https://user@example.com", false),
            ("https://example.com/?q=1", false),
            ("https://example.com/#x", false),
            ("https://example.com:0", false),
            ("https://example.com:+443/", false),
            ("https://example.com:65536/", false),
            ("https://[::1]/", false),
            ("https://xn--0.example/", false),
            ("https://XN--bcher-kva.example/", false),
            ("https://127.000.000.001/", false),
        ] {
            let mut input = c.clone();
            input.rest_base_url = url.into();
            let validator = WasmPluginManager::new(ResourceBudget::default()).unwrap();
            let wasm = install(
                &validator,
                a(0),
                a(1),
                a(2),
                installation(input.clone(), routes.clone()),
                None,
            );
            assert_eq!(wasm.is_ok(), valid, "{url}: {:?}", wasm.err());
            assert_eq!(
                PublicHttpDriver::usdm(&input, &trust, clock).is_ok(),
                valid,
                "{url}"
            );
        }
        for invalid_routes in [
            make_routes("127.0.0.1", port),
            make_routes("LOCALHOST", if port == 443 { 444 } else { 443 }),
        ] {
            struct NoNetwork;
            impl onlyalpha_wasm_host::io::TransportDriver for NoNetwork {
                type Response = std::future::Ready<onlyalpha_wasm_host::io::TransportResponse>;
                fn start_read(
                    &mut self,
                    _: &onlyalpha_wasm_host::io::TransportRequest,
                    _: u64,
                    _: usize,
                ) -> onlyalpha_wasm_host::Result<Self::Response> {
                    panic!("route mismatch reached the transport")
                }
                fn release_stream(&mut self, _: u64) {}
            }
            let validator = WasmPluginManager::new(ResourceBudget::default()).unwrap();
            let mut mismatched = install(
                &validator,
                a(0),
                a(1),
                a(2),
                installation(c.clone(), Routes::new(invalid_routes).unwrap()),
                None,
            )
            .unwrap();
            let mut network = NoNetwork;
            let failure = match mismatched.start(
                OperationRequest::FetchUsdmPublicReference,
                &mut network,
                &clock,
                None,
            ) {
                Err(error) => error,
                Ok(mut operation) => operation.next().await.unwrap_err(),
            };
            assert!(
                failure.to_string().contains("WASM_SOURCE_REFERENCE"),
                "{failure}"
            );
        }
    }
    let mut session = install(
        &manager,
        a(0),
        a(1),
        a(2),
        installation(c.clone(), routes.clone()),
        None,
    )
    .unwrap();
    let input = UsdmHistoryRequest {
        instrument: installation::usdm_instrument(),
        data_version: data_version.into(),
        start_ms: start,
        end_ms: end,
        kind,
    };
    let scope = OperationRequest::UsdmHistory(input.clone());
    let root = env::temp_dir().join(format!(
        "onlyalpha-binance-history-{}-{}",
        std::process::id(),
        port
    ));
    fs::create_dir(&root).unwrap();
    let mut driver = replay_fixture::HistoryDriver::new(
        PublicHttpDriver::usdm(&c, &trust, clock).unwrap(),
        controlled,
    );
    let clock = replay_fixture::HistoryClock::new(clock, controlled);
    let server = std::thread::spawn(move || {
        let tls = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_slice(CERT).unwrap()],
                PrivateKeyDer::from_pem_slice(KEY).unwrap(),
            )
            .unwrap(),
        );
        let read_request = || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut stream = rustls::StreamOwned::new(
                rustls::ServerConnection::new(tls.clone()).unwrap(),
                socket,
            );
            let mut header = vec![];
            while !header.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                stream.read_exact(&mut b).unwrap();
                header.push(b[0]);
                assert!(header.len() < 8192)
            }
            let host_header = String::from_utf8_lossy(&header);
            assert!(
                host_header
                    .lines()
                    .any(|line| line.eq_ignore_ascii_case(&format!("host: localhost:{port}")))
            );
            (stream, header)
        };
        if fetch_reference {
            for ((_, _, path), body) in ref_routes.iter().zip(reference_bodies) {
                let (mut stream, header) = read_request();
                assert!(
                    String::from_utf8(header)
                        .unwrap()
                        .starts_with(&format!("GET {path} "))
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                stream.conn.send_close_notify();
                stream.flush().unwrap();
            }
        }
        let mut sent = Vec::new();
        let starts = [start, start + if funding { 2 } else { 60_000 }];
        for start in starts.into_iter().take(if controlled { 1 } else { 2 }) {
            let (mut stream, header) = read_request();
            let suffix = if funding { "" } else { "&interval=1m" };
            let page_end = if reference_history {
                end.min(start + i64::from(limit) * 60_000)
            } else {
                end
            };
            assert!(String::from_utf8(header).unwrap().starts_with(&format!(
                "GET {path}?{symbol_key}=BTCUSDT&startTime={start}&endTime={}&limit={limit}{suffix} ",
                page_end - 1
            )));
            let body = if controlled {
                replay_fixture::body(kind)
            } else {
                rejected.as_ref().map(|page| page.body.clone()).unwrap_or_else(|| {
                if funding && start == 0 {
                    serde_json::json!([{"symbol":"BTCUSDT","fundingTime":1,"markPrice":"10","fundingRate":"0.001"}])
                } else if funding {
                    serde_json::json!([])
                } else {
                    serde_json::json!([candle(start)])
                }.to_string()
            })
            };
            sent.push(body.clone());
            write!(stream, "HTTP/1.1 {status} Response\r\n").unwrap();
            let content_type = rejected
                .as_ref()
                .map_or(Some("application/json"), |page| page.content_type);
            if let Some(content_type) = content_type {
                write!(stream, "Content-Type: {content_type}\r\n").unwrap();
            }
            write!(
                stream,
                "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            stream.conn.send_close_notify();
            stream.flush().unwrap();
            if invalid || fail_recording {
                break;
            }
        }
        sent
    });
    let exchange_info = if fetch_reference {
        let mut op = session
            .start(
                OperationRequest::FetchUsdmPublicReference,
                &mut driver,
                &clock,
                None,
            )
            .unwrap();
        let SourceOutput::Finished(OperationResult::RawReference(parts)) = op.next().await.unwrap()
        else {
            panic!("missing USD-M public inputs")
        };
        assert_eq!(parts.len(), 2);
        for ((part, (role, _, path)), original) in
            parts.iter().zip(ref_routes).zip(reference_bodies)
        {
            assert_eq!(part.role, role);
            assert_eq!(part.source_ref, path);
            assert_eq!(part.bytes, original.as_bytes());
            assert_eq!(part.original_sha256, original_sha256(original.as_bytes()));
        }
        parts.into_iter().next()
    } else {
        None
    };
    let capture_id = match (controlled, kind) {
        (true, UsdmHistoryKind::Mark) => "controlled-mark",
        (true, UsdmHistoryKind::Index) => "controlled-index",
        _ => "capture",
    };
    let binding = exchange_info
        .as_ref()
        .filter(|_| reference_history)
        .map(|part| {
            let expected = original_sha256(reference_bodies[0].as_bytes());
            UsdmReferenceHistoryBinding::from_exchange_info(part, &expected, "BTCUSDT").unwrap()
        });
    let open = || {
        let recorder = FileHistoryRecorder::open(
            &root,
            capture_id,
            &hashes[0],
            identity.clone(),
            scope.clone(),
            routes.clone(),
            1048576,
            16,
        )?;
        match &binding {
            Some(binding) => recorder.with_usdm_reference_history(binding.clone()),
            None => Ok(recorder),
        }
    };
    let mut store = open().unwrap();
    if fail_recording {
        fs::create_dir(root.join("capture/.pending")).unwrap();
    }
    let result = {
        let mut op = match &binding {
            Some(binding) => session.start_usdm_reference_history(
                input.clone(),
                binding,
                &mut driver,
                &clock,
                &mut store,
            ),
            None => session.start(scope.clone(), &mut driver, &clock, Some(&mut store)),
        }
        .unwrap();
        op.next().await
    };
    let sent = server.join().unwrap();
    if fail_recording {
        assert!(result.is_err());
        assert_eq!(sent.len(), 1);
        drop(store);
        fs::remove_dir(root.join("capture/.pending")).unwrap();
        let mut reopened = open().unwrap();
        assert!(reopened.finish(&scope, &[]).is_err());
        assert_eq!(fs::read_dir(root.join("capture")).unwrap().count(), 1);
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
        return None;
    }
    if invalid {
        assert!(result.is_err());
        drop(store);
        let mut reopened = open().unwrap();
        let filename = fs::read_dir(root.join("capture"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().into_string().unwrap())
            .find(|s| s.starts_with("0000000000000001-"))
            .unwrap_or_else(|| panic!("missing recorded response with HTTP status {status}"));
        let receipt = onlyalpha_wasm_host::io::Receipt {
            sequence: 1,
            sha256: filename.split_once('-').unwrap().1.into(),
        };
        let row = reopened.read_confirmed(&receipt).unwrap();
        let onlyalpha_wasm_host::source_plugin::SourceRaw::Http(raw) = row.raw else {
            panic!("missing raw response")
        };
        assert_eq!(raw.status, status);
        assert_eq!(raw.bytes, sent[0].as_bytes());
        assert!(row.value.facts.is_empty());
        assert!(reopened.finish(&scope, &[receipt]).is_err());
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
        return None;
    }
    let result = result.unwrap();
    let SourceOutput::Finished(OperationResult::Facts(batch)) = result else {
        panic!("missing confirmed pages")
    };
    drop(store);
    let mut reopened = open().unwrap();
    reopened.finish(&scope, &batch.receipts).unwrap();
    if controlled {
        assert_eq!(batch.facts.len(), 1);
        let capture = replay_fixture::capture(
            replay_fixture::CaptureContext {
                root: &root,
                hashes: &hashes,
                identity: &identity,
                input: &input,
                routes: &route_definitions,
                exchange_info: exchange_info.as_ref().expect("missing frozen exchangeInfo"),
            },
            &reopened,
            &batch.receipts,
        );
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
        return Some(capture);
    }
    assert_eq!(batch.receipts.len(), 2);
    assert_eq!(batch.facts.len(), if funding { 0 } else { 2 });
    if reference_history {
        let expected_kind = if kind == UsdmHistoryKind::Mark {
            PriceKind::Mark
        } else {
            PriceKind::Index
        };
        for (fact, closed_at) in batch
            .facts
            .iter()
            .zip(["1970-01-01T00:01:00Z", "1970-01-01T00:02:00Z"])
        {
            let Fact::ReferencePrice(fact) = fact else {
                panic!("missing USD-M historical reference price")
            };
            assert_eq!(fact.kind, expected_kind);
            assert_eq!(fact.instrument, "BTCUSDT-PERP.BINANCE");
            assert_eq!(fact.event_at, closed_at);
            assert_eq!(fact.value, ("2".into(), 0));
        }
    }
    assert!(reopened.finish(&scope, &batch.receipts[..1]).is_err());
    let row = reopened.read_confirmed(&batch.receipts[1]).unwrap();
    assert_eq!(row.operation, scope);
    let path = root.join("capture").join(format!(
        "{:016}-{}",
        batch.receipts[1].sequence, batch.receipts[1].sha256
    ));
    fs::write(path, b"truncated").unwrap();
    assert!(reopened.read_confirmed(&batch.receipts[1]).is_err());
    drop(reopened);
    assert!(open().is_err());
    fs::remove_dir_all(root).unwrap();
    None
}

fn candle(start: i64) -> serde_json::Value {
    serde_json::json!([
        start,
        "1",
        "2",
        "1",
        "2",
        "3",
        start + 59999,
        "5",
        1,
        "0",
        "0",
        "0"
    ])
}

const REFERENCE_BODIES: [&str; 2] = [
    r#"{"symbols":[{"symbol":"BTCUSDT","pair":"BTCUSDT","contractType":"PERPETUAL","baseAsset":"BTC","quoteAsset":"USDT","marginAsset":"USDT"}]}"#,
    r#"[{"symbol":"BTCUSDT","fundingIntervalHours":4}]"#,
];
