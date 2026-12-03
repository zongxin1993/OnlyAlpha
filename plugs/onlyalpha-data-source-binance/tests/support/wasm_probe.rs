use super::*;
use onlyalpha_data_source_binance::component_installation::{
    PublicHttpDriver, PublicTransport, TransportClock,
};
use onlyalpha_integration_contract::source::Trust;
use onlyalpha_wasm_host::{
    io::{AuthenticationFields, Method, Route, RouteProtocol, RouteUse},
    source_plugin::SourceOutput,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::Arc,
    time::Duration,
};
use tokio_tungstenite::tungstenite::{Message, accept};

const API: &str = "testnet.binance.vision";
const STREAM: &str = "stream.testnet.binance.vision";
const SUB: &str = r#"{"method":"SUBSCRIBE","params":["btcusdt@depth5@100ms"],"id":1}"#;
fn routes() -> Routes {
    let route = |key: &str, host: &str, path: &str, protocol| Route {
        key: key.into(),
        host: host.into(),
        port: 443,
        path: path.into(),
        purpose: RouteUse::SourceRead,
        protocol,
        credential: None,
        authentication: AuthenticationFields::default(),
    };
    let http = [
        ("ping", "ping", &[][..]),
        ("time", "time", &[][..]),
        (
            "exchange-info",
            "exchangeInfo",
            &["symbols", "showPermissionSets"][..],
        ),
        (
            "klines",
            "klines",
            &["symbol", "interval", "startTime", "endTime", "limit"][..],
        ),
    ]
    .map(|(key, path, keys)| {
        route(
            key,
            API,
            &format!("/api/v3/{path}"),
            RouteProtocol::Https {
                method: Method::Get,
                query_keys: keys.iter().map(|s| s.to_string()).collect(),
            },
        )
    });
    Routes::new(http.into_iter().chain([route(
        "depth-stream",
        STREAM,
        "/ws",
        RouteProtocol::Wss {
            subscribe: SUB.as_bytes().into(),
            control: None,
        },
    )]))
    .unwrap()
}
pub(super) fn tls(
    listener: &TcpListener,
) -> rustls::StreamOwned<rustls::ServerConnection, std::net::TcpStream> {
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from_pem_slice(include_bytes!("../fixtures/probe-peer.pem")).unwrap()],
        PrivateKeyDer::from_pem_slice(include_bytes!(
            "../../../../test-data/private-protocol-tls/server-key.pem"
        ))
        .unwrap(),
    )
    .unwrap();
    let socket = listener.accept().unwrap().0;
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    rustls::StreamOwned::new(
        rustls::ServerConnection::new(Arc::new(config)).unwrap(),
        socket,
    )
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
    None,
    Ping,
    Time,
    EmptySymbol,
    ForeignSymbol,
    EmptyHistory,
    Order,
    Duplicate,
    Ohlc,
    Forming,
    ForeignDepth,
    BadBid,
    EmptyBids,
}
fn http_server(listener: TcpListener, fault: Fault) {
    for path in ["ping", "time", "exchangeInfo", "klines"] {
        if (path == "time" && fault == Fault::Ping)
            || (path == "klines"
                && matches!(
                    fault,
                    Fault::Ping | Fault::Time | Fault::EmptySymbol | Fault::ForeignSymbol
                ))
        {
            continue;
        }
        let mut stream = tls(&listener);
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            let mut b = [0];
            stream.read_exact(&mut b).unwrap();
            header.push(b[0]);
            assert!(header.len() < 8192);
        }
        assert_eq!(stream.conn.server_name(), Some(API));
        let header = String::from_utf8(header).unwrap();
        let uri = header
            .lines()
            .next()
            .unwrap()
            .strip_prefix("GET ")
            .unwrap()
            .strip_suffix(" HTTP/1.1")
            .unwrap();
        assert_eq!(uri.split('?').next().unwrap(), format!("/api/v3/{path}"));
        assert!(
            header
                .lines()
                .any(|line| line.eq_ignore_ascii_case(&format!("host: {API}")))
        );
        let mut body = match path {
            "ping" => json!({}),
            "time" => json!({"serverTime":180000}),
            "exchangeInfo" => {
                assert!(uri.contains("BTCUSDT"));
                let mut data: Value =
                    serde_json::from_slice(include_bytes!("../fixtures/spot-exchange.json"))
                        .unwrap();
                data["symbols"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|s| s["symbol"] == "BTCUSDT");
                data
            }
            _ => {
                for q in [
                    "symbol=BTCUSDT",
                    "interval=1m",
                    "startTime=60000",
                    "endTime=179999",
                ] {
                    assert!(uri.contains(q));
                }
                json!([
                    [
                        60000, "10", "12", "9", "11", "1", 119999, "11", 1, "0", "0", "0"
                    ],
                    [
                        120000, "10", "12", "9", "11", "1", 179999, "11", 1, "0", "0", "0"
                    ]
                ])
            }
        };
        match (path, fault) {
            ("ping", Fault::Ping) => body = json!({"raw":"PROBE_PRIVATE_PAYLOAD"}),
            ("time", Fault::Time) => body = json!({"serverTime":"PROBE_PRIVATE_PAYLOAD"}),
            ("exchangeInfo", Fault::EmptySymbol) => body["symbols"] = json!([]),
            ("exchangeInfo", Fault::ForeignSymbol) => {
                body["symbols"][0]["symbol"] = json!("ETHUSDT")
            }
            ("klines", Fault::EmptyHistory) => body = json!([]),
            ("klines", Fault::Order) => body.as_array_mut().unwrap().reverse(),
            ("klines", Fault::Duplicate) => body[1] = body[0].clone(),
            ("klines", Fault::Ohlc) => body[0][2] = json!("8"),
            ("klines", Fault::Forming) => {
                body[1][0] = json!(180000);
                body[1][6] = json!(239999);
            }
            _ => {}
        }
        let body = body.to_string();
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
        stream.conn.send_close_notify();
        stream.flush().unwrap();
    }
}
#[tokio::test]
async fn spot_probe_verifies_four_checks_and_rejects_wrong_symbol_and_invalid_depth() {
    let dir = env::var_os("ONLYALPHA_WASM_CORE_DIR").unwrap();
    let files =
        ["component", "lookup_verifier", "reference_verifier"].map(|n| bytes(Path::new(&dir), n));
    let hashes = files.each_ref().map(|v| original_sha256(v));
    let a = |i: usize| Artifact {
        bytes: &files[i],
        sha256: &hashes[i],
    };
    for fault in [
        Fault::None,
        Fault::Ping,
        Fault::Time,
        Fault::EmptySymbol,
        Fault::ForeignSymbol,
        Fault::EmptyHistory,
        Fault::Order,
        Fault::Duplicate,
        Fault::Ohlc,
        Fault::Forming,
        Fault::ForeignDepth,
        Fault::BadBid,
        Fault::EmptyBids,
    ] {
        eprintln!("Spot Probe fault {fault:?}");
        let symbol = if fault == Fault::ForeignDepth {
            "ETHUSDT"
        } else {
            "BTCUSDT"
        };
        let bids = match fault {
            Fault::BadBid => json!([["invalid", "1"]]),
            Fault::EmptyBids => json!([]),
            _ => json!([["10", "1"]]),
        };
        let manager = WasmPluginManager::new(ResourceBudget {
            max_fuel_per_call: 100_000_000,
            ..Default::default()
        })
        .unwrap();
        let rest = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut installation = spot_installation(&hashes[0]);
        installation.routes = routes();
        installation.io_budget.requests = 32;
        installation.io_budget.streams = 1;
        installation.io_budget.timeout_ns = 10_000_000_000;
        let Configuration::Spot(c) = &mut installation.configuration else {
            unreachable!()
        };
        c.timeout_ns = installation.io_budget.timeout_ns;
        let clock = TransportClock::default();
        let trust =
            Trust::explicit_roots(vec![include_bytes!("../fixtures/probe-ca.pem").to_vec()])
                .unwrap();
        let http =
            PublicHttpDriver::spot(c, &trust, clock, Some(rest.local_addr().unwrap())).unwrap();
        let mut transport =
            PublicTransport::with_address(http, c, &trust, Some(ws.local_addr().unwrap())).unwrap();
        let mut session = install(&manager, a(0), a(1), a(2), installation, None).unwrap();
        let http = std::thread::spawn(move || http_server(rest, fault));
        let ws = std::thread::spawn(move || {
            let mut socket = accept(tls(&ws)).unwrap();
            assert_eq!(socket.get_ref().conn.server_name(), Some(STREAM));
            assert_eq!(socket.read().unwrap().to_text().unwrap(), SUB);
            for msg in [
                json!({"result":null,"id":1}),
                json!({"s":symbol,"lastUpdateId":9,"bids":bids,"asks":[["11","2"]]}),
            ] {
                socket.send(Message::Text(msg.to_string().into())).unwrap();
            }
            assert!(matches!(socket.read().unwrap(), Message::Close(_)));
        });
        let request = OperationRequest::Probe(session.probe_target(None).unwrap());
        let result = session
            .start(request, &mut transport, &clock, None)
            .unwrap()
            .next()
            .await
            .unwrap();
        let SourceOutput::Finished(OperationResult::Probe(result)) = result else {
            panic!("missing Probe report")
        };
        assert_eq!(result.checks.len(), 4);
        assert!(!format!("{result:?}").contains("PROBE_PRIVATE_PAYLOAD"));
        for kind in [
            ProbeCheckKind::Connectivity,
            ProbeCheckKind::ReferenceData,
            ProbeCheckKind::HistoricalData,
            ProbeCheckKind::RealtimeData,
        ] {
            let row = result.checks.iter().find(|r| r.check == kind).unwrap();
            let success = match kind {
                ProbeCheckKind::RealtimeData => !matches!(
                    fault,
                    Fault::ForeignDepth | Fault::BadBid | Fault::EmptyBids
                ),
                ProbeCheckKind::Connectivity => !matches!(fault, Fault::Ping | Fault::Time),
                ProbeCheckKind::ReferenceData => {
                    !matches!(fault, Fault::EmptySymbol | Fault::ForeignSymbol)
                }
                ProbeCheckKind::HistoricalData => matches!(
                    fault,
                    Fault::None | Fault::ForeignDepth | Fault::BadBid | Fault::EmptyBids
                ),
                _ => unreachable!(),
            };
            assert_eq!(
                row.status,
                if success {
                    ProbeStatus::Ready
                } else {
                    ProbeStatus::Unavailable
                },
                "{row:?}"
            );
            assert_eq!(
                row.code.as_deref(),
                (!success).then_some(
                    if kind == ProbeCheckKind::HistoricalData && matches!(fault, Fault::Forming) {
                        "MARKET_DATA_REQUEST_INVALID"
                    } else {
                        "MARKET_DATA_SOURCE_UNAVAILABLE"
                    }
                )
            );
        }
        assert_eq!(
            result.status,
            Some(if fault == Fault::None {
                ProbeStatus::Ready
            } else {
                ProbeStatus::Unavailable
            })
        );
        http.join().unwrap();
        ws.join().unwrap();
    }
}
