use super::*;
use onlyalpha_data_source_binance::component_installation::{
    FileHistoryRecorder, PublicHttpDriver, PublicTransport, TransportClock,
};
use onlyalpha_wasm_host::io::ExplicitTlsRoots;
use onlyalpha_wasm_host::{
    io::{AuthenticationFields, Method, Route, RouteProtocol, RouteUse},
    source_plugin::{SourceOutput, SourceRaw, SourceRecorder},
};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
};
use tokio_tungstenite::tungstenite::{Message, accept};
const API: &str = "api.binance.com";
const STREAM: &str = "stream.binance.com";
const SUB: &str = r#"{"method":"SUBSCRIBE","params":["btcusdt@trade"],"id":1}"#;
fn routes() -> Routes {
    let http = |key: &str, path: &str, keys: &[&str]| Route {
        key: key.into(),
        host: API.into(),
        port: 443,
        path: path.into(),
        purpose: RouteUse::SourceRead,
        protocol: RouteProtocol::Https {
            method: Method::Get,
            query_keys: keys.iter().map(|k| k.to_string()).collect(),
        },
        credential: None,
        authentication: AuthenticationFields::default(),
    };
    Routes::new([
        http(
            "locate",
            "/api/v3/aggTrades",
            &["symbol", "startTime", "endTime", "limit"],
        ),
        http("history", "/api/v3/trades", &["symbol", "limit"]),
        http(
            "trades",
            "/api/v3/historicalTrades",
            &["symbol", "fromId", "limit"],
        ),
        Route {
            key: "ws".into(),
            host: STREAM.into(),
            port: 9443,
            path: "/ws".into(),
            purpose: RouteUse::SourceRead,
            protocol: RouteProtocol::Wss {
                subscribe: SUB.as_bytes().into(),
                control: None,
            },
            credential: None,
            authentication: AuthenticationFields::default(),
        },
    ])
    .unwrap()
}
fn raw(id: i64) -> Value {
    json!({"id":id,"price":"10.01","qty":"1.000","time":id*1000,"isBuyerMaker":false})
}
fn request(listener: &TcpListener, uri: &str, body: Value) {
    let mut stream = super::probe::tls(listener);
    let mut header = vec![];
    while !header.ends_with(b"\r\n\r\n") {
        let mut b = [0];
        stream.read_exact(&mut b).unwrap();
        header.push(b[0]);
        assert!(header.len() < 8192)
    }
    assert_eq!(stream.conn.server_name(), Some(API));
    let text = String::from_utf8(header).unwrap();
    assert_eq!(text.lines().next().unwrap(), format!("GET {uri} HTTP/1.1"));
    let body = body.to_string();
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
    stream.conn.send_close_notify();
    stream.flush().unwrap();
}
#[tokio::test]
async fn an_ahead_trade_is_confirmed_only_after_all_missing_original_trades() {
    let dir = env::var_os("ONLYALPHA_WASM_CORE_DIR").unwrap();
    let files =
        ["component", "lookup_verifier", "reference_verifier"].map(|n| bytes(Path::new(&dir), n));
    let hashes = files.each_ref().map(|v| original_sha256(v));
    let a = |index: usize| Artifact {
        bytes: &files[index],
        sha256: &hashes[index],
    };
    #[derive(Clone, Copy, PartialEq)]
    enum Case {
        Gap,
        WrongPage,
        EmptyBaseline,
        ExcessBaseline,
        WriteFailure,
    }
    for case in [
        Case::Gap,
        Case::WrongPage,
        Case::EmptyBaseline,
        Case::ExcessBaseline,
        Case::WriteFailure,
    ] {
        let wrong_page = case == Case::WrongPage;
        let finite_queries = case == Case::Gap;
        let manager = WasmPluginManager::new(ResourceBudget {
            max_fuel_per_call: 100_000_000,
            ..Default::default()
        })
        .unwrap();
        let rest = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws = TcpListener::bind("127.0.0.1:0").unwrap();
        let name = rest.local_addr().unwrap().port();
        let mut installation = spot_installation(&hashes[0]);
        installation.routes = routes();
        installation.io_budget.requests = 16;
        installation.io_budget.streams = 1;
        installation.io_budget.timeout_ns = 10_000_000_000;
        let Configuration::Spot(c) = &mut installation.configuration else {
            panic!()
        };
        c.rest_page_size = 2;
        c.environment = "GLOBAL".into();
        c.endpoint_profile = "STANDARD".into();
        c.timeout_ns = installation.io_budget.timeout_ns;
        installation.profile.identity.environment = "GLOBAL".into();
        installation.profile.identity.source_id = "binance.spot.market_data.live".into();
        let identity = installation.profile.identity.clone();
        let clock = TransportClock::default();
        let trust =
            ExplicitTlsRoots::new(vec![include_bytes!("../fixtures/probe-ca.pem").to_vec()])
                .unwrap();
        let http =
            PublicHttpDriver::spot(c, &trust, clock, Some(rest.local_addr().unwrap())).unwrap();
        let mut transport =
            PublicTransport::with_address(http, c, &trust, Some(ws.local_addr().unwrap())).unwrap();
        let mut session = install(&manager, a(0), a(1), a(2), installation, None).unwrap();
        let mut asset = super::installation::usdm_instrument();
        asset.id = "BTCUSDT.BINANCE".into();
        asset.instrument_type = "CRYPTO_SPOT".into();
        asset.market_type = "CASH".into();
        let op = OperationRequest::SpotTradeStream(SpotTradeStream {
            instrument: asset.clone(),
            baseline: TradeBaseline::Required,
        });
        let root = env::temp_dir().join(format!(
            "onlyalpha-binance-trade-{}-{name}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let open = || {
            FileHistoryRecorder::open(
                &root,
                "trades",
                &hashes[0],
                identity.clone(),
                op.clone(),
                routes(),
                1048576,
                if case == Case::WriteFailure { 2 } else { 32 },
            )
        };
        let mut store = open().unwrap();
        let http = std::thread::spawn(move || {
            if finite_queries {
                request(
                    &rest,
                    "/api/v3/aggTrades?symbol=BTCUSDT&startTime=100000&endTime=100999&limit=1",
                    json!([{"a":999,"f":100,"l":100,"T":100000}]),
                );
                request(
                    &rest,
                    "/api/v3/historicalTrades?symbol=BTCUSDT&fromId=100&limit=2",
                    json!([raw(100), raw(101)]),
                );
                for ids in [[100, 101], [101, 102], [100, 102], [100, 100]] {
                    request(
                        &rest,
                        "/api/v3/historicalTrades?symbol=BTCUSDT&fromId=100&limit=2",
                        json!([raw(ids[0]), raw(ids[1])]),
                    );
                }
            }
            request(
                &rest,
                "/api/v3/trades?symbol=BTCUSDT&limit=2",
                if case == Case::EmptyBaseline {
                    json!([])
                } else if case == Case::ExcessBaseline {
                    json!([raw(8), raw(9), raw(10)])
                } else {
                    json!([raw(9), raw(10)])
                },
            );
            if matches!(case, Case::EmptyBaseline | Case::ExcessBaseline) {
                return;
            }
            request(
                &rest,
                "/api/v3/historicalTrades?symbol=BTCUSDT&fromId=11&limit=2",
                json!([raw(11), raw(if wrong_page { 14 } else { 12 })]),
            );
        });
        let ahead =
            json!({"e":"trade","s":"BTCUSDT","t":13,"p":"10.01","q":"1.000","T":13000,"m":false})
                .to_string();
        let wire = ahead.clone();
        let peer = std::thread::spawn(move || {
            let mut s = accept(super::probe::tls(&ws)).unwrap();
            assert_eq!(s.get_ref().conn.server_name(), Some(STREAM));
            assert_eq!(s.read().unwrap().to_text().unwrap(), SUB);
            if case == Case::ExcessBaseline {
                return;
            }
            s.send(Message::Text(r#"{"result":null,"id":1}"#.into()))
                .unwrap();
            s.send(Message::Text(wire.clone().into())).unwrap();
            if case == Case::Gap {
                s.send(Message::Text(wire.clone().into())).unwrap();
                let mut conflict: Value = serde_json::from_str(&wire).unwrap();
                conflict["p"] = json!("12.01");
                s.send(Message::Text(conflict.to_string().into())).unwrap();
            }
        });
        if finite_queries {
            let window = OperationRequest::SpotTradeHistory(SpotTradeWindow {
                instrument: asset.clone(),
                start_ms: 100000,
                end_ms: 101000,
            });
            let suffix = OperationRequest::SpotTradeSuffix(SpotTradeSuffix {
                instrument: asset.clone(),
                first_id: 100,
                last_id: 101,
            });
            for (index, operation) in [
                window,
                suffix.clone(),
                suffix.clone(),
                suffix.clone(),
                suffix,
            ]
            .into_iter()
            .enumerate()
            {
                let mut rec = FileHistoryRecorder::open(
                    &root,
                    &format!("finite-{index}"),
                    &hashes[0],
                    identity.clone(),
                    operation.clone(),
                    routes(),
                    1048576,
                    16,
                )
                .unwrap();
                let mut finite = session
                    .start(operation, &mut transport, &clock, Some(&mut rec))
                    .unwrap();
                let output = finite.next().await;
                drop(finite);
                if index >= 2 {
                    assert!(output.is_err());
                    continue;
                }
                let SourceOutput::Finished(OperationResult::Trades(batch)) = output.unwrap() else {
                    panic!("missing trade page")
                };
                let ids: Vec<_> = batch.trades.iter().map(|t| t.trade_id.as_str()).collect();
                if index == 0 {
                    assert_eq!(ids, ["100"]);
                    assert!(matches!(batch.coverage, TradeCoverage::ObservedWindow));
                    let locator = rec.read_confirmed(&batch.receipts[0]).unwrap();
                    assert!(locator.value.facts.is_empty());
                    assert!(
                        matches!(locator.raw,SourceRaw::Http(raw) if serde_json::from_slice::<Value>(&raw.bytes).unwrap()[0]["a"]==999)
                    );
                } else {
                    assert_eq!(ids, ["100", "101"]);
                    assert!(matches!(
                        batch.coverage,
                        TradeCoverage::ExactSuffix((100, 101))
                    ));
                }
            }
        }
        let mut stream = session
            .start(op.clone(), &mut transport, &clock, Some(&mut store))
            .unwrap();
        assert!(
            matches!(stream.next().await.unwrap(),SourceOutput::Trades(e) if e.state==TradeContinuity::Recovering)
        );
        if case == Case::ExcessBaseline {
            assert!(stream.next().await.is_err());
            assert!(stream.next().await.is_err());
            drop(stream);
            peer.join().unwrap();
            http.join().unwrap();
            drop(store);
            assert_eq!(fs::read_dir(root.join("trades")).unwrap().count(), 1);
            fs::remove_dir_all(root).unwrap();
            continue;
        }
        let SourceOutput::Trades(first) = stream.next().await.unwrap() else {
            panic!()
        };
        assert_eq!(first.state, TradeContinuity::Ready);
        assert_eq!(
            first.checkpoint_id,
            (case != Case::EmptyBaseline).then_some(10)
        );
        let result = stream.next().await;
        if case == Case::Gap {
            let SourceOutput::Trades(replay) = stream.next().await.unwrap() else {
                panic!()
            };
            assert_eq!(replay.checkpoint_id, Some(13));
            assert!(replay.observed.facts.is_empty());
            assert_eq!(replay.observed.receipts.len(), 1);
            assert!(stream.next().await.is_err());
        }
        drop(stream);
        peer.join().unwrap();
        http.join().unwrap();
        drop(store);
        let mut reopened = open().unwrap();
        let initial = reopened
            .read_confirmed(&first.observed.receipts[0])
            .unwrap();
        let onlyalpha_wasm_host::io::TransportRequest::Http(initial_request) = initial.request
        else {
            panic!("missing baseline request")
        };
        assert_eq!(
            initial_request.parameters(),
            [
                ("symbol".to_owned(), "BTCUSDT".to_owned()),
                ("limit".to_owned(), "2".to_owned())
            ]
        );
        let SourceRaw::Http(initial_reply) = initial.raw else {
            panic!("missing baseline response")
        };
        let initial_rows: Vec<Value> = serde_json::from_slice(&initial_reply.bytes).unwrap();
        assert_eq!(
            initial_rows,
            if case == Case::EmptyBaseline {
                vec![]
            } else {
                vec![raw(9), raw(10)]
            }
        );
        if case == Case::EmptyBaseline {
            let SourceOutput::Trades(batch) = result.unwrap() else {
                panic!("expected first actual trade")
            };
            assert_eq!(batch.checkpoint_id, Some(13));
            assert_eq!(batch.state, TradeContinuity::Ready);
            assert_eq!(batch.observed.facts.len(), 1);
        } else if wrong_page || case == Case::WriteFailure {
            assert!(result.is_err());
            assert_eq!(
                fs::read_dir(root.join("trades"))
                    .unwrap()
                    .filter_map(|p| p.ok())
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .count(),
                2
            );
        } else {
            let SourceOutput::Trades(batch) = result.unwrap() else {
                panic!()
            };
            assert_eq!(batch.checkpoint_id, Some(13));
            assert_eq!(batch.state, TradeContinuity::Ready);
            let ids: Vec<_> = batch
                .observed
                .facts
                .iter()
                .map(|f| {
                    let Fact::Trade(t) = f else { panic!() };
                    t.trade_id.as_str()
                })
                .collect();
            assert_eq!(ids, ["11", "12", "13"]);
            let [gap, original] = batch.observed.receipts.as_slice() else {
                panic!()
            };
            let page = reopened.read_confirmed(gap).unwrap();
            let frame = reopened.read_confirmed(original).unwrap();
            let (SourceRaw::Http(page), SourceRaw::Frame(f)) = (page.raw, frame.raw) else {
                panic!()
            };
            assert_eq!(f.bytes, ahead.as_bytes());
            assert!(f.received_at_ns <= page.received_at_ns);
            assert_eq!(original.sequence, gap.sequence + 1);
        }
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
    }
}
