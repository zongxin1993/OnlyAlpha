use super::*;
use onlyalpha_data_source_binance::component_installation::{
    FileHistoryRecorder, PublicHttpDriver, PublicTransport, TransportClock,
};
use onlyalpha_wasm_host::io::ExplicitTlsRoots;
use onlyalpha_wasm_host::{
    io::{AuthenticationFields, IoClock, Method, Route, RouteProtocol, RouteUse},
    source_plugin::SourceOutput,
};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
};
use tokio_tungstenite::tungstenite::{Message, accept};
const REST: &str = "testnet.binance.vision";
const WS: &str = "stream.testnet.binance.vision";
const SUB: &str = r#"{"method":"SUBSCRIBE","params":["btcusdt@kline_1m"],"id":1}"#;
struct Clock(TransportClock, std::sync::atomic::AtomicI64);
impl IoClock for Clock {
    fn monotonic_ns(&self) -> u64 {
        self.0.monotonic_ns()
    }
    fn received_at_ns(&self) -> i64 {
        self.1.load(std::sync::atomic::Ordering::SeqCst)
    }
    async fn until(&self, deadline: u64) {
        self.0.until(deadline).await
    }
}
fn routes() -> Routes {
    let r = |key: &str, host: &str, path: &str, protocol| Route {
        key: key.into(),
        host: host.into(),
        port: 443,
        path: path.into(),
        purpose: RouteUse::SourceRead,
        protocol,
        credential: None,
        authentication: AuthenticationFields::default(),
    };
    Routes::new([
        r(
            "klines",
            REST,
            "/api/v3/klines",
            RouteProtocol::Https {
                method: Method::Get,
                query_keys: ["symbol", "interval", "startTime", "endTime", "limit"]
                    .map(String::from)
                    .into(),
            },
        ),
        r(
            "kline-stream",
            WS,
            "/ws",
            RouteProtocol::Wss {
                subscribe: SUB.as_bytes().into(),
                control: None,
            },
        ),
        r(
            "exchange-info",
            REST,
            "/api/v3/exchangeInfo",
            RouteProtocol::Https {
                method: Method::Get,
                query_keys: ["symbols", "permissions", "showPermissionSets"]
                    .map(String::from)
                    .into(),
            },
        ),
        r(
            "ticker",
            REST,
            "/api/v3/ticker/24hr",
            RouteProtocol::Https {
                method: Method::Get,
                query_keys: vec!["symbols".into()],
            },
        ),
    ])
    .unwrap()
}
fn reply(listener: &TcpListener, path: &str, params: &[&str], body: Value) {
    let mut stream = super::probe::tls(listener);
    let mut header = vec![];
    while !header.ends_with(b"\r\n\r\n") {
        let mut b = [0];
        stream.read_exact(&mut b).unwrap();
        header.push(b[0]);
        assert!(header.len() < 8192)
    }
    let text = std::str::from_utf8(&header).unwrap();
    let uri = text
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap();
    let (p, q) = uri.split_once('?').unwrap();
    assert_eq!(p, path);
    let keys = q.split('&').collect::<std::collections::BTreeSet<_>>();
    assert_eq!(keys, params.iter().copied().collect());
    let body = body.to_string();
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
    stream.conn.send_close_notify();
    stream.flush().unwrap();
}
fn row(start: i64) -> Value {
    json!([
        start,
        "10",
        "12",
        "9",
        "11",
        "1",
        start + 59999,
        "11",
        1,
        "0",
        "0",
        "0"
    ])
}
fn frame(start: i64, closed: bool) -> Value {
    json!({"e":"kline","s":"BTCUSDT","E":start+59999,"k":{"s":"BTCUSDT","i":"1m","t":start,"T":start+59999,"o":"10","h":"12","l":"9","c":"11","v":"1","q":"11","n":1,"V":"0","Q":"0","x":closed}})
}
#[tokio::test]
async fn spot_bars_recover_from_the_checkpoint_and_only_publish_bound_frames() {
    let dir = env::var_os("ONLYALPHA_WASM_CORE_DIR").unwrap();
    let files =
        ["component", "lookup_verifier", "reference_verifier"].map(|n| bytes(Path::new(&dir), n));
    let hashes = files.each_ref().map(|v| original_sha256(v));
    let a = |i: usize| Artifact {
        bytes: &files[i],
        sha256: &hashes[i],
    };
    let manager = WasmPluginManager::new(ResourceBudget {
        max_fuel_per_call: 100_000_000,
        ..Default::default()
    })
    .unwrap();
    let rest = TcpListener::bind("127.0.0.1:0").unwrap();
    let ws = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = ws.local_addr().unwrap().port();
    let mut install_config = spot_installation(&hashes[0]);
    install_config.routes = routes();
    install_config.io_budget.requests = 48;
    install_config.io_budget.streams = 2;
    install_config.io_budget.timeout_ns = 10_000_000_000;
    let Configuration::Spot(c) = &mut install_config.configuration else {
        panic!()
    };
    c.timeout_ns = 10_000_000_000;
    let id = install_config.profile.identity.clone();
    let clock = Clock(
        TransportClock::default(),
        std::sync::atomic::AtomicI64::new(180_000_000_000),
    );
    let trust =
        ExplicitTlsRoots::new(vec![include_bytes!("../fixtures/probe-ca.pem").to_vec()]).unwrap();
    let http =
        PublicHttpDriver::spot(c, &trust, clock.0, Some(rest.local_addr().unwrap())).unwrap();
    let mut transport =
        PublicTransport::with_address(http, c, &trust, Some(ws.local_addr().unwrap())).unwrap();
    let mut session = install(&manager, a(0), a(1), a(2), install_config, None).unwrap();
    let http = std::thread::spawn(move || {
        let symbol = |base: &str, quote: &str, status: &str| json!({"symbol":format!("{base}{quote}"),"baseAsset":base,"quoteAsset":quote,"status":status,"filters":[{"filterType":"PRICE_FILTER","tickSize":"0.01000000"},{"filterType":"LOT_SIZE","stepSize":"0.00001000","minQty":"0.00001"}]});
        reply(
            &rest,
            "/api/v3/exchangeInfo",
            &["permissions=SPOT", "showPermissionSets=false"],
            json!({"symbols":[symbol("BTC","USDT","TRADING"),symbol("币安人生","USDT","HALT")]}),
        );
        reply(
            &rest,
            "/api/v3/exchangeInfo",
            &["symbols=%5B%22AB%22%5D", "showPermissionSets=false"],
            json!({"symbols":[symbol("A","B","BREAK")]}),
        );
        for body in [
            json!([{"symbol":"BTCUSDT","lastPrice":"10.01","priceChangePercent":"-1.25","closeTime":125}]),
            json!([]),
            json!([{"symbol":"ETHUSDT","lastPrice":"10.01","priceChangePercent":"-1.25","closeTime":125}]),
        ] {
            reply(
                &rest,
                "/api/v3/ticker/24hr",
                &["symbols=%5B%22BTCUSDT%22%5D"],
                body,
            )
        }
        for (limit, body) in [
            ("limit=20", json!([row(120000), row(180000)])),
            ("limit=2", json!([row(120000), row(180000)])),
            ("limit=20", json!([row(120000), row(120000)])),
        ] {
            reply(
                &rest,
                "/api/v3/klines",
                &[
                    "symbol=BTCUSDT",
                    "interval=1m",
                    "startTime=120000",
                    "endTime=239999",
                    limit,
                ],
                body,
            );
        }
        reply(
            &rest,
            "/api/v3/klines",
            &[
                "symbol=BTCUSDT",
                "interval=1m",
                "startTime=120000",
                "endTime=179999",
                "limit=20",
            ],
            json!([row(120000)]),
        );
        reply(
            &rest,
            "/api/v3/klines",
            &[
                "symbol=BTCUSDT",
                "interval=1m",
                "startTime=240000",
                "endTime=359999",
                "limit=20",
            ],
            json!([row(240000), row(300000)]),
        );
        reply(
            &rest,
            "/api/v3/klines",
            &[
                "symbol=BTCUSDT",
                "interval=1m",
                "startTime=120000",
                "endTime=239999",
                "limit=2",
            ],
            json!([row(120000), row(180000)]),
        );
        reply(
            &rest,
            "/api/v3/klines",
            &[
                "symbol=BTCUSDT",
                "interval=1m",
                "startTime=180000",
                "endTime=359999",
                "limit=3",
            ],
            json!([row(180000), row(240000), row(300000)]),
        );
    });
    let peer = std::thread::spawn(move || {
        let mut formal = accept(super::probe::tls(&ws)).unwrap();
        assert_eq!(formal.read().unwrap().to_text().unwrap(), SUB);
        formal
            .send(Message::Text(r#"{"result":null,"id":1}"#.into()))
            .unwrap();
        formal
            .send(Message::Text(frame(180000, true).to_string().into()))
            .unwrap();
        formal
            .send(Message::Text(frame(180000, true).to_string().into()))
            .unwrap();
        formal
            .send(Message::Text(frame(240000, true).to_string().into()))
            .unwrap();
        formal.close(None).unwrap();
        drop(formal);
        let mut formal = accept(super::probe::tls(&ws)).unwrap();
        assert_eq!(formal.read().unwrap().to_text().unwrap(), SUB);
        formal
            .send(Message::Text(r#"{"result":null,"id":1}"#.into()))
            .unwrap();
        let mut conflict = frame(180000, true);
        conflict["k"]["c"] = json!("10.5");
        formal
            .send(Message::Text(conflict.to_string().into()))
            .unwrap();
        drop(formal);
        let mut temporary = accept(super::probe::tls(&ws)).unwrap();
        assert_eq!(temporary.read().unwrap().to_text().unwrap(), SUB);
        temporary
            .send(Message::Text(frame(180000, true).to_string().into()))
            .unwrap();
        temporary
            .send(Message::Text(frame(240000, false).to_string().into()))
            .unwrap();
        temporary.close(None).unwrap();
        drop(temporary);
        let mut resumed = accept(super::probe::tls(&ws)).unwrap();
        assert_eq!(resumed.read().unwrap().to_text().unwrap(), SUB);
        resumed
            .send(Message::Text(frame(300000, true).to_string().into()))
            .unwrap();
        resumed
            .send(Message::Text(frame(360000, false).to_string().into()))
            .unwrap();
    });
    let calendar = session.trading_calendar().unwrap().unwrap();
    assert_eq!(calendar.id, "BINANCE-SPOT-24X7");
    assert_eq!(calendar.timezone, "UTC");
    assert!(calendar.weekend.is_empty() && calendar.holidays.is_empty());
    assert_eq!(calendar.sessions.len(), 1);
    assert_eq!(calendar.sessions[0].opens_at, "00:00:00");
    assert_eq!(calendar.sessions[0].closes_at, "00:00:00");
    for (symbols, expected) in [
        (vec![], vec!["BTCUSDT", "币安人生USDT"]),
        (vec!["AB".into()], vec!["AB"]),
    ] {
        let mut op = session
            .start(
                OperationRequest::Instruments(symbols),
                &mut transport,
                &clock,
                None,
            )
            .unwrap();
        let SourceOutput::Finished(OperationResult::Instruments(instruments)) =
            op.next().await.unwrap()
        else {
            panic!("missing instruments")
        };
        assert_eq!(
            instruments
                .iter()
                .map(|v| v.raw_symbol.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        for i in instruments {
            assert_eq!(i.tick_size, ("0.01".into(), 2));
            assert_eq!(i.quantity_precision, 5);
            assert_eq!(i.step_size, ("0.00001".into(), 5));
            assert_eq!(
                i.status,
                if i.raw_symbol == "BTCUSDT" {
                    "ACTIVE"
                } else {
                    "HALTED"
                }
            );
        }
    }
    let q = OperationRequest::Quotes(vec!["BTCUSDT".into()]);
    for expected in [Some(1usize), Some(0), None] {
        let output = session
            .start(q.clone(), &mut transport, &clock, None)
            .unwrap()
            .next()
            .await;
        if let Some(n) = expected {
            let SourceOutput::Finished(OperationResult::Quotes(rows)) = output.unwrap() else {
                panic!()
            };
            assert_eq!(rows.len(), n);
            if let Some(q) = rows.first() {
                assert_eq!(q.last, "10.01");
                assert_eq!(q.change_percent, "-1.25");
                assert_eq!(q.event_ns, 125000000)
            }
        } else {
            assert!(output.is_err())
        }
    }
    let mut asset = super::installation::usdm_instrument();
    asset.id = "BTCUSDT.BINANCE".into();
    asset.instrument_type = "CRYPTO_SPOT".into();
    asset.market_type = "CASH".into();
    let history = MarketHistory {
        instrument: asset,
        minutes: 1,
        start_ms: 120000,
        end_ms: 240000,
    };
    let request = OperationRequest::StreamBars((history.clone(), None));
    let root = env::temp_dir().join(format!(
        "onlyalpha-binance-bars-{}-{port}",
        std::process::id()
    ));
    fs::create_dir(&root).unwrap();
    for (op, name, success) in [
        (
            OperationRequest::History(history.clone()),
            "closed-pages",
            true,
        ),
        (
            OperationRequest::TemporaryHistory(history.clone()),
            "temporary",
            true,
        ),
        (
            OperationRequest::History(history.clone()),
            "repeated-row",
            false,
        ),
    ] {
        let mut recorder = match op {
            OperationRequest::History(_) => Some(
                FileHistoryRecorder::open(
                    &root,
                    name,
                    &hashes[0],
                    id.clone(),
                    op.clone(),
                    routes(),
                    (1048576, 32),
                )
                .unwrap(),
            ),
            _ => None,
        };
        let result = session
            .start(
                op.clone(),
                &mut transport,
                &clock,
                recorder
                    .as_mut()
                    .map(|r| r as &mut dyn onlyalpha_wasm_host::source_plugin::SourceRecorder),
            )
            .unwrap()
            .next()
            .await;
        if success {
            let SourceOutput::Finished(OperationResult::Bars(bars)) = result.unwrap() else {
                panic!("missing history")
            };
            assert_eq!(bars.len(), 2);
            assert_eq!(bars[0].start, "1970-01-01T00:02:00Z");
        } else {
            assert!(result.is_err());
            assert_eq!(fs::read_dir(root.join(name)).unwrap().count(), 2);
        }
    }
    let mut store = FileHistoryRecorder::open(
        &root,
        "bars",
        &hashes[0],
        id,
        request.clone(),
        routes(),
        (1048576, 32),
    )
    .unwrap();
    let mut op = session
        .start(request, &mut transport, &clock, Some(&mut store))
        .unwrap();
    assert!(matches!(
        op.next().await.unwrap().bar_event(),
        Some(StreamEvent::Recovering)
    ));
    let SourceOutput::Bar(event) = op.next().await.unwrap() else {
        panic!("缺少首根 K 线事件")
    };
    let StreamEvent::Closed(first) = *event else {
        panic!()
    };
    assert_eq!(first.bar.close.0, "11");
    assert!(matches!(
        op.next().await.unwrap().bar_event(),
        Some(StreamEvent::Ready)
    ));
    let next_output = op.next().await.unwrap();
    let Some(StreamEvent::Closed(next)) = next_output.bar_event() else {
        panic!()
    };
    assert_eq!(next.bar.start, "1970-01-01T00:03:00Z");
    assert!(next.timing.unwrap().ingest_ns > 0);
    assert!(
        matches!(op.next().await.unwrap().bar_event(), Some(StreamEvent::Closed(d)) if d.bar.start=="1970-01-01T00:04:00Z")
    );
    clock
        .1
        .store(360_000_000_000, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        op.next().await.unwrap().bar_event(),
        Some(StreamEvent::Recovering)
    ));
    assert!(
        matches!(op.next().await.unwrap().bar_event(), Some(StreamEvent::Closed(d)) if d.bar.start=="1970-01-01T00:05:00Z")
    );
    assert!(matches!(
        op.next().await.unwrap().bar_event(),
        Some(StreamEvent::Ready)
    ));
    assert!(op.next().await.is_err());
    drop(op);
    drop(store);
    let mut temporary = session
        .start(
            OperationRequest::TemporaryStream((history, first.bar)),
            &mut transport,
            &clock,
            None,
        )
        .unwrap();
    assert!(matches!(
        temporary.next().await.unwrap().bar_event(),
        Some(StreamEvent::Recovering)
    ));
    assert!(
        matches!(temporary.next().await.unwrap().bar_event(), Some(StreamEvent::Closed(b)) if b.bar==next.bar)
    );
    assert!(matches!(
        temporary.next().await.unwrap().bar_event(),
        Some(StreamEvent::Ready)
    ));
    assert!(
        matches!(temporary.next().await.unwrap().bar_event(), Some(StreamEvent::Preview(b)) if !b.bar.closed&&b.bar.start=="1970-01-01T00:04:00Z")
    );
    assert!(matches!(
        temporary.next().await.unwrap().bar_event(),
        Some(StreamEvent::Recovering)
    ));
    for start in ["1970-01-01T00:04:00Z", "1970-01-01T00:05:00Z"] {
        assert!(
            matches!(temporary.next().await.unwrap().bar_event(), Some(StreamEvent::Closed(b)) if b.bar.start==start)
        );
    }
    assert!(matches!(
        temporary.next().await.unwrap().bar_event(),
        Some(StreamEvent::Ready)
    ));
    assert!(
        matches!(temporary.next().await.unwrap().bar_event(), Some(StreamEvent::Preview(b)) if b.bar.start=="1970-01-01T00:06:00Z")
    );
    drop(temporary);
    peer.join().unwrap();
    http.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}
