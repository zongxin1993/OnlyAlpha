use super::*;
use onlyalpha_data_source_binance::component_installation::{
    FileHistoryRecorder, PublicHttpDriver, TransportClock,
};
use onlyalpha_integration_contract::source::Trust;
use onlyalpha_wasm_host::{
    io::{AuthenticationFields, Method, Route, RouteProtocol, RouteUse},
    source_plugin::{SourceInstallation, SourceOutput, SourceRecorder},
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::Arc,
    time::Duration,
};
const CA: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/ca.pem");
const CERT: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/server.pem");
const KEY: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/server-key.pem");
pub(super) fn contract() -> Instrument {
    let c = Currency {
        code: "USDT".into(),
        precision: 8,
        kind: "CRYPTO".into(),
    };
    Instrument {
        id: "BTCUSDT-PERP.BINANCE".into(),
        raw_symbol: "BTCUSDT".into(),
        asset_class: "CRYPTOCURRENCY".into(),
        instrument_type: "CRYPTO_PERPETUAL".into(),
        market_type: "DERIVATIVE".into(),
        quote_currency: c.clone(),
        settlement_currency: c,
        base_currency: None,
        margin_currency: None,
        price_precision: 2,
        quantity_precision: 3,
        tick_size: ("0.01".into(), 2),
        step_size: ("0.001".into(), 3),
        multiplier: "1".into(),
        minimum_quantity: None,
        maximum_quantity: None,
        minimum_notional: None,
        maximum_notional: None,
        minimum_price: None,
        maximum_price: None,
        lot_size: None,
        version: "1".into(),
        activation: None,
        effective_from: None,
        effective_to: None,
        timezone: "UTC".into(),
        calendar_id: None,
        session_profile: None,
        status: "ACTIVE".into(),
    }
}
#[tokio::test]
async fn usdm_tls_pages_are_confirmed_reopened_and_bound_to_the_original_request() {
    for (kind, route, path, symbol_key) in [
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
    ] {
        confirmed_pages(kind, route, path, symbol_key, None, false).await;
        if matches!(kind, UsdmHistoryKind::Contract) {
            confirmed_pages(kind, route, path, symbol_key, None, true).await;
        }
        let invalid = match kind {
            UsdmHistoryKind::Contract => vec![
                "not-json".to_string(),
                serde_json::json!([candle(0), candle(0)]).to_string(),
                serde_json::json!([candle(60_000), candle(0)]).to_string(),
            ],
            UsdmHistoryKind::Funding => vec![r#"[{"symbol":"ETHUSDT","fundingTime":1}]"#.into()],
            _ => vec![],
        };
        for body in invalid {
            confirmed_pages(kind, route, path, symbol_key, Some(body), false).await;
        }
    }
}

async fn confirmed_pages(
    kind: UsdmHistoryKind,
    route: &str,
    path: &'static str,
    symbol_key: &'static str,
    malformed: Option<String>,
    fail_recording: bool,
) {
    let funding = matches!(kind, UsdmHistoryKind::Funding);
    let invalid = malformed.is_some();
    let limit = if invalid { 2 } else { 1 };
    let end = if funding { 100 } else { 120_000 };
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
        rest_base_url: format!("https://127.0.0.1:{port}"),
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
    let routes = Routes::new(
        std::iter::once(Route {
            key: route.into(),
            host: "127.0.0.1".into(),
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
            host: "127.0.0.1".into(),
            path: path.to_string(),
            purpose: RouteUse::SourceRead,
            protocol: RouteProtocol::Https {
                method: Method::Get,
                query_keys: Default::default(),
            },
            credential: None,
            authentication: Default::default(),
        })),
    )
    .unwrap();
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let mut session = install(
        &manager,
        a(0),
        a(1),
        a(2),
        SourceInstallation {
            artifact_sha256: hashes[0].clone(),
            declaration: declaration(),
            configuration: Configuration::Usdm(c.clone()),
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
        },
        None,
    )
    .unwrap();
    let scope = OperationRequest::UsdmHistory(UsdmHistoryRequest {
        instrument: contract(),
        data_version: "series-1".into(),
        start_ms: 0,
        end_ms: end,
        kind,
    });
    let root = env::temp_dir().join(format!(
        "onlyalpha-binance-history-{}-{}",
        std::process::id(),
        port
    ));
    fs::create_dir(&root).unwrap();
    let open = || {
        FileHistoryRecorder::open(
            &root,
            "capture",
            &hashes[0],
            identity.clone(),
            scope.clone(),
            routes.clone(),
            1048576,
            16,
        )
    };
    let mut store = open().unwrap();
    if fail_recording {
        fs::create_dir(root.join("capture/.pending")).unwrap();
    }
    let clock = TransportClock::default();
    let trust = Trust::explicit_roots(vec![CA.into()]).unwrap();
    let mut driver = PublicHttpDriver::usdm(&c, &trust, clock).unwrap();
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
            (stream, header)
        };
        let mut sent = Vec::new();
        for start in [0, if funding { 2 } else { 60000 }] {
            let (mut stream, header) = read_request();
            let suffix = if funding { "" } else { "&interval=1m" };
            assert!(String::from_utf8(header).unwrap().starts_with(&format!(
                "GET {path}?{symbol_key}=BTCUSDT&startTime={start}&endTime={}&limit={limit}{suffix} ",
                end - 1
            )));
            let body = malformed.clone().unwrap_or_else(|| {
                if funding && start == 0 {
                    serde_json::json!([{"symbol":"BTCUSDT","fundingTime":1,"markPrice":"10","fundingRate":"0.001"}])
                } else if funding {
                    serde_json::json!([])
                } else {
                    serde_json::json!([candle(start)])
                }.to_string()
            });
            sent.push(body.clone());
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
            stream.conn.send_close_notify();
            stream.flush().unwrap();
            if invalid || fail_recording {
                break;
            }
        }
        if reference {
            for ((_, _, path), body) in ref_routes.iter().zip(REFERENCE_BODIES) {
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
        sent
    });
    let result = {
        let mut op = session
            .start(scope.clone(), &mut driver, &clock, Some(&mut store))
            .unwrap();
        op.next().await
    };
    if reference {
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
            parts.iter().zip(ref_routes).zip(REFERENCE_BODIES)
        {
            assert_eq!(part.role, role);
            assert_eq!(part.source_ref, path);
            assert_eq!(part.bytes, original.as_bytes());
            assert_eq!(part.original_sha256, original_sha256(original.as_bytes()));
        }
    }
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
        return;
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
            .unwrap();
        let receipt = onlyalpha_wasm_host::io::Receipt {
            sequence: 1,
            sha256: filename.split_once('-').unwrap().1.into(),
        };
        let row = reopened.read_confirmed(&receipt).unwrap();
        let onlyalpha_wasm_host::source_plugin::SourceRaw::Http(raw) = row.raw else {
            panic!("missing raw response")
        };
        assert_eq!(raw.bytes, sent[0].as_bytes());
        assert!(row.value.facts.is_empty());
        assert!(reopened.finish(&scope, &[receipt]).is_err());
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
        return;
    }
    let result = result.unwrap();
    let SourceOutput::Finished(OperationResult::Facts(batch)) = result else {
        panic!("missing confirmed pages")
    };
    assert_eq!(batch.receipts.len(), 2);
    assert_eq!(
        batch.facts.len(),
        if route == "usdm-contract" { 2 } else { 0 }
    );
    drop(store);
    let mut reopened = open().unwrap();
    reopened.finish(&scope, &batch.receipts).unwrap();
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
    r#"{"symbols":[{"symbol":"BTCUSDT","contractType":"PERPETUAL"}]}"#,
    r#"[{"symbol":"BTCUSDT","fundingIntervalHours":4}]"#,
];
