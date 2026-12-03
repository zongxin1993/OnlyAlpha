use onlyalpha_data_source_tushare::wasm::*;
use onlyalpha_wasm_host::io::ExplicitTlsRoots;
use onlyalpha_wasm_host::{
    ResourceBudget, WasmPluginManager,
    io::{self, Route},
    source_plugin::{SourceOutput, types::*},
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::Arc,
    thread,
    time::Duration,
};
use wit_component::ComponentEncoder;

use onlyalpha_wasm_host::source_plugin::types as host_types;

macro_rules! session_calendar {
    ($types:ident, $venue:expr) => {{
        let sessions = [
            ("auction", "09:15:00", "09:25:00"),
            ("morning", "09:30:00", "11:30:00"),
            ("afternoon", "13:00:00", "15:00:00"),
        ]
        .into_iter()
        .map(|(name, open, close)| $types::Session {
            name: name.into(),
            opens_at: open.into(),
            closes_at: close.into(),
            kind: if name == "auction" {
                "OPEN_AUCTION"
            } else {
                "REGULAR"
            }
            .into(),
            trading_day_offset: 0,
            orders: true,
            market_data: true,
        })
        .collect();
        $types::Calendar {
            id: format!("CN_{}", $venue),
            venue: $venue.into(),
            timezone: "Asia/Shanghai".into(),
            profile: None,
            sessions,
            holidays: vec![],
            weekend: vec![5, 6],
            special: vec![],
            version: "1".into(),
            effective_from: Some("2025-01-01".into()),
            effective_to: Some("2025-02-01".into()),
        }
    }};
}

const AT: &str = "2099-01-01T00:00:00Z";
const TOKEN: &str = "tushare-local-fixture-token";
const CA: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/ca.pem");
const CERT: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/server.pem");
const KEY: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/server-key.pem");

fn component(name: &str) -> (Vec<u8>, String) {
    let root = env::var_os("ONLYALPHA_WASM_CORE_DIR").unwrap();
    let core =
        fs::read(PathBuf::from(root).join(format!("onlyalpha_data_source_tushare_{name}.wasm")))
            .unwrap();
    let bytes = ComponentEncoder::default()
        .module(&core)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    let digest = onlyalpha_wasm_host::sha256_hex(&bytes);
    let path = env::temp_dir().join(format!("tushare-{name}-{digest}.wasm"));
    match fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
    {
        Ok(mut file) => file.write_all(&bytes).unwrap(),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => panic!("{}: {e}", path.display()),
    }
    eprintln!("{name} {digest} {}", path.display());
    (bytes, digest)
}
fn venue_response(query: &Value) -> Vec<u8> {
    assert_eq!(query["token"], TOKEN);
    let params = &query["params"];
    let fields = query["fields"]
        .as_str()
        .unwrap()
        .split(',')
        .collect::<Vec<_>>();
    let rows = match query["api_name"].as_str().unwrap() {
        "trade_cal" if params["end_date"] == "20250103" => {
            assert!(matches!(params["exchange"].as_str(), Some("SSE" | "SZSE")));
            json!([[params["exchange"], "20250103", 1, null]])
        }
        "trade_cal" => {
            assert_eq!(params["exchange"], "SSE");
            json!([
                ["SSE", "20250103", 1, null],
                ["SSE", "20250104", 0, null],
                ["SSE", "20250105", 0, null],
                ["SSE", "20250106", 1, null]
            ])
        }
        "fund_basic" => {
            assert_eq!(params["market"], "E");
            json!([
                ["510300.SH", "沪深300ETF", "E", "20120528", null],
                ["159919.SZ", "深圳基金", "E", "20120528", null],
                ["501018.SH", "上海LOF", "E", "20180119", null]
            ])
        }
        "stock_basic" if params["exchange"] == "BSE" => json!([[
            "430047.BJ",
            "430047",
            "北交标的",
            "北交所",
            "BSE",
            "20190101",
            null
        ]]),
        "fund_daily" => {
            assert_eq!(params["ts_code"], "159919.SZ");
            json!([["159919.SZ", "20250103", 10, 11, 9, 10, 123.45, 127.777]])
        }
        "daily" if params["ts_code"] == "430047.BJ" || params["ts_code"] == "830799.BJ" => {
            json!([[
                params["ts_code"],
                params["end_date"],
                10,
                11,
                9,
                10,
                123.45,
                127.777
            ]])
        }
        "stock_basic" => json!([[
            "600000.SH",
            "600000",
            "浦发银行",
            "主板",
            "SSE",
            "19991110",
            null
        ]]),
        "daily" if params["start_date"] == "20250103" => json!([
            ["600000.SH", "20250106", 12, 14, 11, 13, 2, 4],
            ["600000.SH", "20250103", 10, 12, 9, 11, 3, 5],
            ["600000.SH", "20250103", 10, 12, 9, 11, 3, 5]
        ]),
        "adj_factor" => json!([["600000.SH", "20250106", 4], ["600000.SH", "20250103", 2]]),
        "daily" => json!([]), // authenticated query succeeds; historical data is absent
        _ => panic!("unexpected API"),
    };
    serde_json::to_vec(&json!({"code":0,"data":{"fields":fields,"items":rows}})).unwrap()
}
fn serve(
    listener: TcpListener,
    count: usize,
    respond: impl Fn(&Value) -> Vec<u8> + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let config = Arc::new(
            rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from_pem_slice(CERT).unwrap()],
                    PrivateKeyDer::from_pem_slice(KEY).unwrap(),
                )
                .unwrap(),
        );
        for _ in 0..count {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut stream = rustls::StreamOwned::new(
                rustls::ServerConnection::new(config.clone()).unwrap(),
                socket,
            );
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                header.push(byte[0]);
                assert!(header.len() < 16384)
            }
            let text = String::from_utf8(header).unwrap();
            assert!(text.starts_with("POST / HTTP/1.1"));
            let length = text
                .lines()
                .find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case("Content-Length"))
                        .and_then(|(_, n)| n.trim().parse::<usize>().ok())
                })
                .unwrap();
            assert!(length < 4096);
            let mut request = vec![0; length];
            stream.read_exact(&mut request).unwrap();
            let body = respond(&serde_json::from_slice(&request).unwrap());
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
            stream.write_all(&body).unwrap();
            stream.conn.send_close_notify();
            stream.flush().unwrap();
        }
    })
}

#[tokio::test]
async fn released_components_capture_reopen_and_replay_adjusted_days() {
    let execution = component("component");
    let daily = component("daily_verifier");
    let lookup = component("lookup_verifier");
    let archive_path = env::temp_dir().join(format!(
        "tushare-wasm-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&archive_path).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = serve(listener, 19, venue_response);
    let version = "test-account@1";
    let route = Route {
        key: "tushare-daily".into(),
        host: "localhost".into(),
        port,
        path: "/".into(),
        purpose: io::RouteUse::SourceRead,
        protocol: io::RouteProtocol::Https {
            method: io::Method::Post,
            query_keys: vec![],
        },
        credential: Some(version.into()),
        authentication: Default::default(),
    };
    let budget = io::IoBudget {
        timeout_ns: 10_000_000_000,
        requests: 10,
        request_bytes: 8192,
        response_bytes: 16384,
        output_bytes: 131072,
        streams: 0,
    };
    let open_with = |venue: &str, policy| {
        open_session(
            &execution,
            &lookup,
            &daily,
            TushareDayConfig {
                venue: venue.into(),
                adjustment: Adjustment::Forward,
                history_policy: policy,
            },
            version,
            &route,
            budget,
        )
    };
    let open = |venue: &str| open_with(venue, HistoryPolicy::ForceRefresh);
    let request = DayHistory {
        asset: host_types::DayAsset::Equity,
        currency: host_types::Currency {
            code: "CNY".into(),
            precision: 2,
            kind: "FIAT".into(),
        },
        price_precision: 2,
        quantity_precision: 0,
        calendar: session_calendar!(host_types, "XSHG"),
        instrument: "600000.XSHG".into(),
        semantic: BarSemantic {
            formation: Formation::Day("SESSION_START".into()),
            price: PriceKind::Trade,
            adjustment: Adjustment::Forward,
        },
        start: "2025-01-03T00:00:00Z".into(),
        end: "2025-01-06T08:00:00Z".into(),
        anchor: Some("2025-01-06".into()),
    };
    {
        let (_manager, session) = open("XSHE");
        assert_eq!(
            session.probe_target(None).unwrap(),
            ProbeTarget::Instrument("000001.XSHE".into())
        );
        assert!(
            session
                .probe_target(Some(&ProbeTarget::Instrument("600000.XSHG".into())))
                .is_err()
        );
    }
    {
        let (_, mut session) = open_with("XSHG", HistoryPolicy::CacheOnly);
        let clock = CaptureClock::default();
        let mut driver = InterruptedCapture {
            failure: CaptureFailure::Cancel,
            clock: clock.clone(),
            calls: 0,
            active: Default::default(),
        };
        let mut archive = DailyArchive::open(archive_path.clone(), 131072).unwrap();
        assert!(
            archive
                .load(
                    &mut session,
                    &request,
                    "daily-v1",
                    "missing",
                    None,
                    &mut driver,
                    &clock
                )
                .await
                .is_err()
        );
        assert_eq!(driver.calls, 0);
        assert_eq!(fs::read_dir(&archive_path).unwrap().count(), 0);
    }
    for failure in [
        CaptureFailure::Cancel,
        CaptureFailure::Deadline,
        CaptureFailure::Malformed,
    ] {
        use std::future::Future;
        let (_, mut session) = open("XSHG");
        let mut archive = DailyArchive::open(archive_path.clone(), 131072).unwrap();
        let clock = CaptureClock::default();
        let mut driver = InterruptedCapture {
            failure,
            clock: clock.clone(),
            calls: 0,
            active: Default::default(),
        };
        let active = driver.active.clone();
        let mut capture = Box::pin(archive.load(
            &mut session,
            &request,
            "daily-v1",
            "interrupted",
            None,
            &mut driver,
            &clock,
        ));
        match failure {
            CaptureFailure::Cancel | CaptureFailure::Deadline => {
                std::future::poll_fn(|cx| {
                    assert!(capture.as_mut().poll(cx).is_pending());
                    assert!(active.get());
                    std::task::Poll::Ready(())
                })
                .await;
                if matches!(failure, CaptureFailure::Deadline) {
                    clock.0.set(budget.timeout_ns);
                    assert!(
                        capture
                            .as_mut()
                            .await
                            .unwrap_err()
                            .to_string()
                            .contains("TUSHARE_DAILY_CAPTURE_DEADLINE")
                    );
                }
            }
            CaptureFailure::Malformed => assert!(capture.as_mut().await.is_err()),
        }
        drop(capture);
        assert!(!active.get());
        assert_eq!(
            driver.calls,
            if matches!(failure, CaptureFailure::Malformed) {
                4
            } else {
                2
            }
        );
        assert_eq!(fs::read_dir(&archive_path).unwrap().count(), 0);
    }
    let binding = {
        let (_manager, mut session) = open("XSHG");
        assert_eq!(
            session.historical_day_semantic().unwrap(),
            Some((request.semantic.clone(), HistoryPolicy::ForceRefresh))
        );
        let clock = SourceClock::default();
        let mut driver = DailyTransport::new(
            route.clone(),
            version,
            TOKEN,
            &ExplicitTlsRoots::new(vec![CA.to_vec()]).unwrap(),
            clock.clone(),
        )
        .unwrap();
        for (capture, query) in [
            (
                "fund-candidates",
                OperationRequest::HistoricalSecurities(SecurityScope::ListedFundCandidates),
            ),
            (
                "trading-calendar",
                OperationRequest::HistoricalCalendar(HistoricalCalendarRequest {
                    template: session_calendar!(host_types, "XSHG"),
                    start: "2025-01-03".into(),
                    end: "2025-01-06".into(),
                }),
            ),
        ] {
            let owner = || archive_path.with_extension("lookups");
            fs::create_dir_all(owner()).unwrap();
            let mut recorder =
                HistoricalLookupArchive::open(owner(), capture.into(), 131072, &session).unwrap();
            let (result, receipt) = {
                let mut op = session
                    .start(query.clone(), &mut driver, &clock, Some(&mut recorder))
                    .unwrap();
                match op.next().await.unwrap() {
                    SourceOutput::HistoricalLookup { result, receipt } => (result, receipt),
                    _ => panic!("missing confirmed independent lookup"),
                }
            };
            match &result {
                OperationResult::HistoricalSecurities(result) => {
                    assert_eq!(result.scope, SecurityScope::ListedFundCandidates);
                    let rows = &result.rows;
                    assert_eq!(
                        rows.iter()
                            .map(|row| (
                                row.instrument.as_str(),
                                row.name.as_str(),
                                row.listed_on.as_str()
                            ))
                            .collect::<Vec<_>>(),
                        [
                            ("501018.XSHG", "上海LOF", "2018-01-19"),
                            ("510300.XSHG", "沪深300ETF", "2012-05-28"),
                        ]
                    );
                }
                OperationResult::HistoricalCalendar(c) => {
                    assert_eq!(c.effective_from.as_deref(), Some("2025-01-03"));
                    assert_eq!(c.effective_to.as_deref(), Some("2025-01-07"));
                    assert_eq!(c.sessions[0].kind, "OPEN_AUCTION");
                }
                _ => panic!("unexpected independent lookup"),
            }
            drop(recorder);
            let mut recorder =
                HistoricalLookupArchive::open(owner(), capture.into(), 131072, &session).unwrap();
            if capture == "fund-candidates" {
                use onlyalpha_wasm_host::source_plugin::{SourceRaw, SourceRecorder};
                let row = recorder.read_confirmed(&receipt).unwrap();
                let SourceRaw::Http(raw) = row.raw else {
                    panic!("missing HTTP original")
                };
                let raw: Value = serde_json::from_slice(&raw.bytes).unwrap();
                assert_eq!(
                    raw["data"]["items"],
                    json!([
                        ["510300.SH", "沪深300ETF", "E", "20120528", null],
                        ["159919.SZ", "深圳基金", "E", "20120528", null],
                        ["501018.SH", "上海LOF", "E", "20180119", null]
                    ])
                );
            }
            assert_eq!(
                session
                    .replay_historical_lookup(&query, &receipt, &mut recorder)
                    .unwrap(),
                result
            );
            assert!(
                session
                    .replay_historical_lookup(
                        &OperationRequest::HistoricalSecurities(SecurityScope::ListedEquities),
                        &receipt,
                        &mut recorder
                    )
                    .is_err()
            );
        }
        {
            let (_manager, mut beijing) = open("XBSE");
            let target = beijing.probe_target(None).unwrap();
            assert_eq!(target, ProbeTarget::Instrument("430047.XBSE".into()));
            let mut op = beijing
                .start(
                    OperationRequest::Probe(target.clone()),
                    &mut driver,
                    &clock,
                    None,
                )
                .unwrap();
            let SourceOutput::Finished(OperationResult::Probe(report)) = op.next().await.unwrap()
            else {
                panic!("missing BSE probe result")
            };
            assert_eq!(report.target, target);
            assert_eq!(report.checks.len(), 3);
            assert!(
                report
                    .checks
                    .iter()
                    .all(|check| check.status == ProbeStatus::Ready)
            );
        }
        {
            let (_manager, mut beijing) = open("XBSE");
            let wrong = ProbeTarget::Instrument("600000.XSHG".into());
            assert!(beijing.probe_target(Some(&wrong)).is_err());
            let mut untouched = InterruptedCapture {
                failure: CaptureFailure::Cancel,
                clock: Default::default(),
                calls: 0,
                active: Default::default(),
            };
            match beijing.start(OperationRequest::Probe(wrong), &mut untouched, &clock, None) {
                Err(_) => (),
                Ok(mut op) => assert!(op.next().await.is_err()),
            }
            assert_eq!(untouched.calls, 0);
            let explicit = ProbeTarget::Instrument("830799.XBSE".into());
            let target = beijing.probe_target(Some(&explicit)).unwrap();
            assert_eq!(target, explicit);
            let mut op = beijing
                .start(OperationRequest::Probe(target), &mut driver, &clock, None)
                .unwrap();
            let SourceOutput::Finished(OperationResult::Probe(report)) = op.next().await.unwrap()
            else {
                panic!("missing explicit Beijing probe")
            };
            assert_eq!(report.target, explicit);
            assert_eq!(report.checks.len(), 3);
            assert!(report.checks.iter().all(|c| c.status == ProbeStatus::Ready));
        }
        for (venue, id, asset, asset_class, instrument_type) in [
            ("XSHE", "159919.XSHE", DayAsset::Etf, "FUND", "ETF"),
            ("XBSE", "430047.XBSE", DayAsset::Equity, "EQUITY", "EQUITY"),
        ] {
            let open_raw = || {
                open_session(
                    &execution,
                    &lookup,
                    &daily,
                    TushareDayConfig {
                        venue: venue.into(),
                        adjustment: Adjustment::Raw,
                        history_policy: HistoryPolicy::ForceRefresh,
                    },
                    version,
                    &route,
                    budget,
                )
            };
            let (_manager, mut origin) = open_raw();
            if venue == "XBSE" {
                let query = OperationRequest::HistoricalCalendar(HistoricalCalendarRequest {
                    template: session_calendar!(host_types, "XBSE"),
                    start: "2025-01-03".into(),
                    end: "2025-01-06".into(),
                });
                let directory = archive_path.with_extension("lookups");
                let mut recorder = HistoricalLookupArchive::open(
                    directory.clone(),
                    "beijing-calendar".into(),
                    131072,
                    &origin,
                )
                .unwrap();
                let receipt = {
                    let mut op = origin
                        .start(query.clone(), &mut driver, &clock, Some(&mut recorder))
                        .unwrap();
                    let SourceOutput::HistoricalLookup {
                        result: OperationResult::HistoricalCalendar(c),
                        receipt,
                    } = op.next().await.unwrap()
                    else {
                        panic!("missing Beijing calendar")
                    };
                    assert_eq!(c.venue, venue);
                    receipt
                };
                drop(recorder);
                let (_manager, mut reader) = open_raw();
                let mut recorder = HistoricalLookupArchive::open(
                    directory,
                    "beijing-calendar".into(),
                    131072,
                    &reader,
                )
                .unwrap();
                let OperationResult::HistoricalCalendar(c) = reader
                    .replay_historical_lookup(&query, &receipt, &mut recorder)
                    .unwrap()
                else {
                    panic!("missing reopened calendar")
                };
                assert_eq!(c.venue, venue);
                assert_eq!(c.holidays, ["2025-01-04", "2025-01-05"]);
            }
            let mut raw = request.clone();
            raw.instrument = id.into();
            raw.asset = asset;
            raw.semantic.adjustment = Adjustment::Raw;
            raw.anchor = None;
            raw.calendar = session_calendar!(host_types, venue);
            raw.price_precision = 3;
            raw.end = "2025-01-03T08:00:00Z".into();
            let dir = archive_path.with_extension(venue);
            fs::create_dir(&dir).unwrap();
            let mut archive = DailyArchive::open(dir.clone(), 131072).unwrap();
            let (binding, first) = archive
                .load(
                    &mut origin,
                    &raw,
                    "raw-v1",
                    "january",
                    None,
                    &mut driver,
                    &clock,
                )
                .await
                .unwrap();
            drop(archive);
            let (_manager, mut reader) = open_raw();
            let mut archive = DailyArchive::open(dir, 131072).unwrap();
            let result = reader.replay_day(&raw, AT, &binding, &mut archive).unwrap();
            assert_eq!(first, result);
            assert_eq!(result.security.display.asset_class, asset_class);
            assert_eq!(result.security.display.instrument_type, instrument_type);
            assert_eq!(result.security.asset, instrument_type);
            assert_eq!(result.bars.len(), 1);
            assert_eq!(result.bars[0].instrument, id);
            assert_eq!(result.bars[0].open.1, 3);
            assert_eq!(result.bars[0].volume.1, 0);
        }
        let target = session.probe_target(None).unwrap();
        {
            let mut op = session
                .start(OperationRequest::Probe(target), &mut driver, &clock, None)
                .unwrap();
            let SourceOutput::Finished(OperationResult::Probe(report)) = op.next().await.unwrap()
            else {
                panic!()
            };
            assert_eq!(
                report.checks.iter().map(|r| r.status).collect::<Vec<_>>(),
                [ProbeStatus::Ready, ProbeStatus::Ready, ProbeStatus::Failed]
            );
        }
        let mut archive = DailyArchive::open(archive_path.clone(), 131072).unwrap();
        let (original, _) = archive
            .load(
                &mut session,
                &request,
                "daily-v1",
                "january",
                None,
                &mut driver,
                &clock,
            )
            .await
            .unwrap();
        // A second acquisition has different transport timestamps; the immutable destination must reject replacement.
        assert!(
            archive
                .load(
                    &mut session,
                    &request,
                    "daily-v1",
                    "january",
                    None,
                    &mut driver,
                    &clock
                )
                .await
                .is_err()
        );
        original
    };
    server.join().unwrap();
    let (_manager, mut session) = open("XSHG");
    let mut archive = DailyArchive::open(archive_path.clone(), 131072).unwrap();
    let result = session
        .replay_day(&request, AT, &binding, &mut archive)
        .unwrap();
    for policy in [HistoryPolicy::PreferCache, HistoryPolicy::CacheOnly] {
        let (_manager, mut reader) = open_with("XSHG", policy);
        let clock = SourceClock::default();
        let mut driver = InterruptedCapture {
            failure: CaptureFailure::Cancel,
            clock: Default::default(),
            calls: 0,
            active: Default::default(),
        };
        let (_, cached) = archive
            .load(
                &mut reader,
                &request,
                "daily-v1",
                "january",
                Some(&binding),
                &mut driver,
                &clock,
            )
            .await
            .unwrap();
        assert_eq!(cached, result);
        let mut wrong = binding.clone();
        wrong.artifact_sha256 = "0".repeat(64);
        assert!(
            archive
                .load(
                    &mut reader,
                    &request,
                    "daily-v1",
                    "january",
                    Some(&wrong),
                    &mut driver,
                    &clock
                )
                .await
                .is_err()
        );
        assert_eq!(driver.calls, 0);
    }
    assert_eq!(
        result
            .bars
            .iter()
            .map(|b| b.day.as_str())
            .collect::<Vec<_>>(),
        ["2025-01-03", "2025-01-06"]
    );
    assert_eq!(
        result.bars[0]
            .open
            .0
            .parse::<bigdecimal::BigDecimal>()
            .unwrap(),
        bigdecimal::BigDecimal::from(5)
    );
    assert_eq!(result.bars[0].volume.0, "300");
    assert_eq!(
        result.bars[0]
            .turnover
            .as_ref()
            .unwrap()
            .value
            .parse::<bigdecimal::BigDecimal>()
            .unwrap(),
        bigdecimal::BigDecimal::from(5000)
    );
    assert_eq!(result.factor_basis.unwrap().anchor_factor, "4");
    assert_eq!(result.bars[0].start, "2025-01-03T01:15:00Z");
    assert_eq!(result.bars[0].end, "2025-01-03T07:00:00Z");
    assert_eq!(result.bars[0].semantic, request.semantic);
    let mut wrong_request = request.clone();
    wrong_request.instrument = format!("{}.XSHG", 600001);
    assert!(
        session
            .replay_day(&wrong_request, AT, &binding, &mut archive)
            .is_err()
    );
    let mut wrong_batch = binding.clone();
    wrong_batch.data_version = "other-version".into();
    assert!(
        session
            .replay_day(&request, AT, &wrong_batch, &mut archive)
            .is_err()
    );
    let mut wrong = binding.clone();
    wrong.confirmation.sha256 = "0".repeat(64);
    assert!(
        session
            .replay_day(&request, AT, &wrong, &mut archive)
            .is_err()
    );
    let path = fs::read_dir(&archive_path)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let data = fs::read(&path).unwrap();
    let mut changed = data.clone();
    changed[0] ^= 1;
    fs::write(&path, &changed).unwrap();
    assert!(
        session
            .replay_day(&request, AT, &binding, &mut archive)
            .is_err()
    );
    let marker = b"19991110";
    let mut changed = data.clone();
    let offset = changed
        .windows(marker.len())
        .position(|v| v == marker)
        .unwrap();
    changed[offset] = b'2';
    fs::write(&path, changed).unwrap();
    assert!(
        session
            .replay_day(&request, AT, &binding, &mut archive)
            .is_err()
    );
    fs::write(&path, &data[..data.len() - 1]).unwrap();
    assert!(
        session
            .replay_day(&request, AT, &binding, &mut archive)
            .is_err()
    );
    fs::write(&path, data).unwrap();
    eprintln!("capture archive {:?}", archive_path);
}

mod independent {
    wasmtime::component::bindgen!({
        path: "../../contracts/wasm/v3",
        world: "source-daily-verifier",
        additional_derives: [PartialEq,Eq],
    });
}

#[test]
fn independently_replays_raw_forward_and_backward_and_checks_original_closing_times() {
    use independent::exports::onlyalpha::provider::source_daily_verification as v;
    use wasmtime::{
        Engine, Store,
        component::{Component, Linker},
    };
    let (bytes, _) = component("daily_verifier");
    let engine = Engine::default();
    let artifact = Component::new(&engine, &bytes).unwrap();
    assert_eq!(artifact.component_type().imports(&engine).len(), 0);
    let mut store = Store::new(&engine, ());
    store.set_max_component_handles(0);
    let verifier =
        independent::SourceDailyVerifier::instantiate(&mut store, &artifact, &Linker::new(&engine))
            .unwrap();
    let api = verifier.onlyalpha_provider_source_daily_verification();
    for (venue, instrument, symbol, asset, exchange, price_api) in [
        (
            "XBSE",
            "430047.XBSE",
            "430047.BJ",
            v::DayAsset::Equity,
            "BSE",
            "daily",
        ),
        (
            "XSHE",
            "159919.XSHE",
            "159919.SZ",
            v::DayAsset::Etf,
            "SZSE",
            "fund_daily",
        ),
    ] {
        let mut config = v::Configuration::HistoricalDay(v::TushareDayConfig {
            venue: venue.into(),
            adjustment: v::Adjustment::Raw,
            history_policy: v::HistoryPolicy::ForceRefresh,
        });
        let mut input = v::DayHistory {
            instrument: instrument.into(),
            asset,
            currency: v::Currency {
                code: "CNY".into(),
                precision: 2,
                kind: "FIAT".into(),
            },
            price_precision: 2,
            quantity_precision: 0,
            calendar: session_calendar!(v, venue),
            semantic: v::BarSemantic {
                formation: v::Formation::Day("SESSION_START".into()),
                price: v::PriceKind::Trade,
                adjustment: v::Adjustment::Raw,
            },
            start: "2025-01-03T00:00:00Z".into(),
            end: "2025-01-03T08:00:00Z".into(),
            anchor: None,
        };
        let queries = api
            .call_day_queries_v1(&mut store, &config, &input)
            .unwrap()
            .unwrap();
        let mut observations = Vec::new();
        for query in queries {
            let params: std::collections::BTreeMap<_, _> =
                query.parameters.iter().cloned().collect();
            let rows = match query.api.as_str() {
                "trade_cal" => {
                    let cal_exchange = if venue == "XBSE" { "SSE" } else { "SZSE" };
                    assert_eq!(params["exchange"], cal_exchange);
                    json!([[cal_exchange, "20250103", 1, null]])
                }
                "stock_basic" => {
                    assert_eq!(params["exchange"], exchange);
                    json!([[
                        symbol,
                        "430047",
                        "北交标的",
                        "北交所",
                        exchange,
                        "20190101",
                        null
                    ]])
                }
                name if name == price_api => {
                    assert_eq!(params["ts_code"], symbol);
                    json!([[symbol, "20250103", 10, 10.50, 9.50, 10.35, 123.45, 127.777]])
                }
                name => panic!("unexpected query {name}"),
            };
            let bytes=serde_json::to_vec(&json!({"code":0,"data":{"fields":query.fields.split(',').collect::<Vec<_>>(),"items":rows}})).unwrap();
            observations.push(v::DailyObservation {
                query,
                original_sha256: onlyalpha_wasm_host::sha256_hex(&bytes),
                bytes,
                producer_started: "2025-01-03T08:00:00Z".into(),
                received_at: "2025-01-03T08:01:00Z".into(),
            });
        }
        let result = api
            .call_replay_day_v1(&mut store, &config, &input, &observations, &AT.to_string())
            .unwrap()
            .unwrap();
        assert_eq!(result.bars.len(), 1);
        assert_eq!(result.bars[0].volume.0, "12345");
        assert_eq!(
            result.bars[0]
                .turnover
                .as_ref()
                .unwrap()
                .value
                .parse::<bigdecimal::BigDecimal>()
                .unwrap(),
            bigdecimal::BigDecimal::from(127777)
        );
        assert_eq!(result.bars[0].instrument, instrument);
        if asset == v::DayAsset::Etf {
            let v::Configuration::HistoricalDay(c) = &mut config else {
                panic!()
            };
            c.adjustment = v::Adjustment::Forward;
            input.semantic.adjustment = v::Adjustment::Forward;
            input.anchor = Some("2025-01-03".into());
            assert!(
                api.call_day_queries_v1(&mut store, &config, &input)
                    .unwrap()
                    .is_none()
            );
        }
    }
    for (adjustment, multiplier) in [
        (v::Adjustment::Raw, 10),
        (v::Adjustment::Forward, 5),
        (v::Adjustment::Backward, 20),
    ] {
        let config = v::Configuration::HistoricalDay(v::TushareDayConfig {
            venue: "XSHG".into(),
            adjustment,
            history_policy: v::HistoryPolicy::PreferCache,
        });
        let input = v::DayHistory {
            asset: v::DayAsset::Equity,
            currency: v::Currency {
                code: "CNY".into(),
                precision: 2,
                kind: "FIAT".into(),
            },
            price_precision: 2,
            quantity_precision: 0,
            calendar: session_calendar!(v, "XSHG"),
            instrument: "600000.XSHG".into(),
            semantic: v::BarSemantic {
                formation: v::Formation::Day("SESSION_START".into()),
                price: v::PriceKind::Trade,
                adjustment,
            },
            start: "2025-01-03T00:00:00Z".into(),
            end: "2025-01-06T08:00:00Z".into(),
            anchor: (adjustment == v::Adjustment::Forward).then(|| "2025-01-06".into()),
        };
        let plan = api
            .call_day_queries_v1(&mut store, &config, &input)
            .unwrap()
            .unwrap();
        let expected = if adjustment == v::Adjustment::Raw {
            vec!["trade_cal", "stock_basic", "daily"]
        } else {
            vec!["trade_cal", "stock_basic", "daily", "adj_factor"]
        };
        assert_eq!(
            plan.iter().map(|q| q.api.as_str()).collect::<Vec<_>>(),
            expected
        );
        let original=plan.into_iter().map(|query|{
            let params=query.parameters.iter().cloned().collect::<std::collections::BTreeMap<_,_>>();
            let bytes=venue_response(&json!({"api_name":query.api,"params":params,"fields":query.fields,"token":TOKEN}));
            v::DailyObservation{original_sha256:onlyalpha_wasm_host::sha256_hex(&bytes),query,bytes,producer_started:"2025-01-06T07:00:00Z".into(),received_at:"2025-01-06T07:01:00Z".into()}
        }).collect::<Vec<_>>();
        let mut replay = |obs: &[v::DailyObservation]| {
            api.call_replay_day_v1(&mut store, &config, &input, obs, &AT.to_string())
                .unwrap()
        };
        let result = replay(&original).unwrap();
        assert_eq!(
            result.bars[0]
                .open
                .0
                .parse::<bigdecimal::BigDecimal>()
                .unwrap(),
            bigdecimal::BigDecimal::from(multiplier)
        );
        let mut early = original.clone();
        early[2].producer_started = "2025-01-06T06:59:59Z".into();
        assert!(replay(&early).is_none());
        if adjustment != v::Adjustment::Raw {
            let mut early = original.clone();
            early[3].producer_started = "2025-01-06T06:59:59Z".into();
            assert!(replay(&early).is_none());
        }
        let mut rejects = |index: usize, table: Value| {
            let mut changed = original.clone();
            changed[index].bytes = serde_json::to_vec(&table).unwrap();
            changed[index].original_sha256 = onlyalpha_wasm_host::sha256_hex(&changed[index].bytes);
            assert!(replay(&changed).is_none(), "{table}");
        };
        let prices: Value = serde_json::from_slice(&original[2].bytes).unwrap();
        for (column, value) in [
            (0, json!("000001.SZ")),
            (1, json!("20250230")),
            (1, json!("20250104")),
            (1, json!("20250102")),
            (2, json!("NaN")),
            (3, json!(9)),
            (3, json!("Infinity")),
            (4, json!(13)),
            (6, json!(-1)),
            (7, json!(-1)),
        ] {
            let mut table = prices.clone();
            table["data"]["items"][0][column] = value;
            rejects(2, table);
        }
        let mut conflicting = prices.clone();
        conflicting["data"]["items"][2][5] = json!(10.5);
        rejects(2, conflicting);
        for column in 0..7 {
            let mut missing = prices.clone();
            missing["data"]["fields"]
                .as_array_mut()
                .unwrap()
                .remove(column);
            for row in missing["data"]["items"].as_array_mut().unwrap() {
                row.as_array_mut().unwrap().remove(column);
            }
            rejects(2, missing);
        }
        let calendar: Value = serde_json::from_slice(&original[0].bytes).unwrap();
        let mut missing = calendar.clone();
        missing["data"]["items"].as_array_mut().unwrap().remove(1);
        rejects(0, missing);
        let mut foreign = calendar.clone();
        foreign["data"]["items"][0][0] = json!("SZSE");
        rejects(0, foreign);
        let mut conflict = calendar;
        conflict["data"]["items"]
            .as_array_mut()
            .unwrap()
            .push(json!(["SSE", "20250103", 0, null]));
        rejects(0, conflict);
        if adjustment != v::Adjustment::Raw {
            let mut factors: Value = serde_json::from_slice(&original[3].bytes).unwrap();
            factors["data"]["items"].as_array_mut().unwrap().remove(0);
            rejects(3, factors);
        }
        let mut malformed = original.clone();
        malformed[2].bytes=br#"{"code":0,"data":{"fields":["ts_code","trade_date","open","high","low","close","vol","amount"],"items":[]}}"#.to_vec();
        malformed[2].original_sha256 = onlyalpha_wasm_host::sha256_hex(&malformed[2].bytes);
        assert!(replay(&malformed).is_none());
        let mut wrong = original.clone();
        wrong[0].query.parameters.reverse();
        assert!(replay(&wrong).is_none());
        let mut damaged = original;
        damaged[0].bytes.push(b' ');
        assert!(replay(&damaged).is_none());
    }
}
fn open_session(
    execution: &(Vec<u8>, String),
    lookup: &(Vec<u8>, String),
    daily: &(Vec<u8>, String),
    config: TushareDayConfig,
    version: &str,
    route: &Route,
    budget: io::IoBudget,
) -> (
    WasmPluginManager,
    onlyalpha_wasm_host::source_plugin::WasmSourceSession,
) {
    let manager = WasmPluginManager::new(ResourceBudget {
        max_fuel_per_call: 100_000_000,
        ..Default::default()
    })
    .unwrap();
    let input = Installation {
        execution: Artifact {
            bytes: &execution.0,
            sha256: &execution.1,
        },
        lookup: Artifact {
            bytes: &lookup.0,
            sha256: &lookup.1,
        },
        daily: Artifact {
            bytes: &daily.0,
            sha256: &daily.1,
        },
        configuration: config,
        credential_version: version,
        route: route.clone(),
        budget,
        queue: io::TransportQueue::new(1, 1).unwrap(),
        handles: 12,
    };
    let session = install(&manager, input).unwrap();
    (manager, session)
}

#[tokio::test]
async fn native_schema_rejection_reaches_verified_probe_without_publishing_daily_capture() {
    let execution = component("component");
    let lookup = component("lookup_verifier");
    let daily = component("daily_verifier");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = serve(listener, 2, |query| {
        assert_eq!(query["token"], TOKEN);
        assert!(matches!(
            query["api_name"].as_str(),
            Some("daily" | "trade_cal")
        ));
        br#"{"code":0,"data":{"fields":["x","x"],"items":[]}}"#.to_vec()
    });
    let version = "schema-fixture@1";
    let route = Route {
        key: "tushare-daily".into(),
        host: "localhost".into(),
        port,
        path: "/".into(),
        purpose: io::RouteUse::SourceRead,
        protocol: io::RouteProtocol::Https {
            method: io::Method::Post,
            query_keys: vec![],
        },
        credential: Some(version.into()),
        authentication: Default::default(),
    };
    let (_manager, mut session) = open_session(
        &execution,
        &lookup,
        &daily,
        TushareDayConfig {
            venue: "XSHG".into(),
            adjustment: Adjustment::Raw,
            history_policy: HistoryPolicy::ForceRefresh,
        },
        version,
        &route,
        io::IoBudget {
            timeout_ns: 5_000_000_000,
            requests: 10,
            request_bytes: 8192,
            response_bytes: 16384,
            output_bytes: 131072,
            streams: 0,
        },
    );
    let clock = SourceClock::default();
    let roots = ExplicitTlsRoots::new(vec![CA.to_vec()]).unwrap();
    let mut driver = DailyTransport::new(route, version, TOKEN, &roots, clock.clone()).unwrap();
    let target = session.probe_target(None).unwrap();
    {
        let mut operation = session
            .start(
                OperationRequest::Probe(target.clone()),
                &mut driver,
                &clock,
                None,
            )
            .unwrap();
        let SourceOutput::Finished(OperationResult::Probe(report)) =
            operation.next().await.unwrap()
        else {
            panic!("missing verified Probe result");
        };
        assert_eq!(report.target, target);
        assert_eq!(report.checks.len(), 3);
        assert!(
            report
                .checks
                .iter()
                .all(|check| check.status == ProbeStatus::Failed
                    && check.code.as_deref() == Some("TUSHARE_REQUEST_FAILED"))
        );
    }
    let request = DayHistory {
        instrument: "600000.XSHG".into(),
        asset: DayAsset::Equity,
        currency: Currency {
            code: "CNY".into(),
            precision: 2,
            kind: "FIAT".into(),
        },
        price_precision: 2,
        quantity_precision: 0,
        calendar: session_calendar!(host_types, "XSHG"),
        semantic: BarSemantic {
            formation: Formation::Day("SESSION_START".into()),
            price: PriceKind::Trade,
            adjustment: Adjustment::Raw,
        },
        start: "2025-01-03T00:00:00Z".into(),
        end: "2025-01-03T08:00:00Z".into(),
        anchor: None,
    };
    let directory = env::temp_dir().join(format!("tushare-schema-{}-{port}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let mut archive = DailyArchive::open(directory.clone(), 131072).unwrap();
    assert!(
        archive
            .load(
                &mut session,
                &request,
                "schema-case",
                "bad-table",
                None,
                &mut driver,
                &clock
            )
            .await
            .is_err()
    );
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
    server.join().unwrap();
}

#[tokio::test]
#[ignore = "真实 Tushare 日线与归档专项，需显式授权和专用凭据"]
async fn authorized_real_daily_archive_roundtrip() {
    assert_eq!(
        env::var("ONLYALPHA_TUSHARE_DAILY_TEST_AUTHORIZED").as_deref(),
        Ok("1")
    );
    let token = zeroize::Zeroizing::new(
        env::var("ONLYALPHA_TUSHARE_DAILY_TEST_TOKEN").expect("需要专项 token"),
    );
    let trust = ExplicitTlsRoots::new(vec![
        fs::read(env::var_os("ONLYALPHA_TUSHARE_DAILY_TEST_CA_PEM").expect("需要专用信任根路径"))
            .unwrap(),
    ])
    .unwrap();
    let execution = component("component");
    let lookup = component("lookup_verifier");
    let daily = component("daily_verifier");
    let version = "authorized-test@1";
    let route = Route {
        key: "tushare-daily".into(),
        host: "api.tushare.pro".into(),
        port: 443,
        path: "/".into(),
        purpose: io::RouteUse::SourceRead,
        protocol: io::RouteProtocol::Https {
            method: io::Method::Post,
            query_keys: vec![],
        },
        credential: Some(version.into()),
        authentication: Default::default(),
    };
    let budget = io::IoBudget {
        timeout_ns: 30_000_000_000,
        requests: 4,
        request_bytes: 8192,
        response_bytes: 4_194_304,
        output_bytes: 4_194_304,
        streams: 0,
    };
    let open = || {
        open_session(
            &execution,
            &lookup,
            &daily,
            TushareDayConfig {
                venue: "XSHG".into(),
                adjustment: Adjustment::Raw,
                history_policy: HistoryPolicy::ForceRefresh,
            },
            version,
            &route,
            budget,
        )
    };
    let request = DayHistory {
        asset: host_types::DayAsset::Equity,
        currency: host_types::Currency {
            code: "CNY".into(),
            precision: 2,
            kind: "FIAT".into(),
        },
        price_precision: 2,
        quantity_precision: 0,
        calendar: session_calendar!(host_types, "XSHG"),
        instrument: "600000.XSHG".into(),
        semantic: BarSemantic {
            formation: Formation::Day("SESSION_START".into()),
            price: PriceKind::Trade,
            adjustment: Adjustment::Raw,
        },
        start: "2025-01-01T00:00:00Z".into(),
        end: "2025-01-11T00:00:00Z".into(),
        anchor: None,
    };
    let directory = env::temp_dir().join(format!(
        "tushare-external-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&directory).unwrap();
    let (binding, first) = {
        let (_, mut session) = open();
        let clock = SourceClock::default();
        let mut driver =
            DailyTransport::new(route.clone(), version, &token, &trust, clock.clone()).unwrap();
        let mut archive = DailyArchive::open(directory.clone(), 16_777_216).unwrap();
        let (binding, _) = archive
            .load(
                &mut session,
                &request,
                "authorized-day-v1",
                "january",
                None,
                &mut driver,
                &clock,
            )
            .await
            .unwrap();
        let first = session
            .replay_day(&request, AT, &binding, &mut archive)
            .unwrap();
        assert!(!first.bars.is_empty());
        (binding, first)
    };
    drop(token);
    let (_, mut session) = open();
    let mut archive = DailyArchive::open(directory.clone(), 16_777_216).unwrap();
    assert_eq!(
        session
            .replay_day(&request, AT, &binding, &mut archive)
            .unwrap(),
        first
    );
    fs::remove_dir_all(directory).unwrap();
}

#[derive(Clone, Copy)]
enum CaptureFailure {
    Cancel,
    Deadline,
    Malformed,
}
#[derive(Clone, Default)]
struct CaptureClock(std::rc::Rc<std::cell::Cell<u64>>);
impl io::IoClock for CaptureClock {
    fn monotonic_ns(&self) -> u64 {
        self.0.get()
    }
    fn received_at_ns(&self) -> i64 {
        1_800_000_000_000_000_000
    }
    async fn until(&self, deadline: u64) {
        std::future::poll_fn(|_| {
            if self.0.get() >= deadline {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await
    }
}
struct InFlight(std::rc::Rc<std::cell::Cell<bool>>);
impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
struct InterruptedCapture {
    failure: CaptureFailure,
    clock: CaptureClock,
    calls: usize,
    active: std::rc::Rc<std::cell::Cell<bool>>,
}
impl io::TransportDriver for InterruptedCapture {
    type Response = std::pin::Pin<Box<dyn std::future::Future<Output = io::TransportResponse>>>;
    fn start_read(
        &mut self,
        request: &io::TransportRequest,
        _: u64,
        _: usize,
    ) -> onlyalpha_wasm_host::Result<Self::Response> {
        use io::IoClock;
        self.calls += 1;
        if self.calls == 1 {
            self.clock.0.set(1_000_000_000);
        }
        if self.calls == 2 && !matches!(self.failure, CaptureFailure::Malformed) {
            self.active.set(true);
            let guard = InFlight(self.active.clone());
            return Ok(Box::pin(async move {
                let _guard = guard;
                std::future::pending().await
            }));
        }
        let io::TransportRequest::Http(http) = request else {
            panic!("expected HTTPS")
        };
        let mut query: Value = serde_json::from_slice(http.body()).unwrap();
        query["token"] = json!(TOKEN);
        let mut bytes = venue_response(&query);
        if query["api_name"] == "daily" && matches!(self.failure, CaptureFailure::Malformed) {
            let mut table: Value = serde_json::from_slice(&bytes).unwrap();
            table["data"]["items"][0][3] = json!(-1);
            bytes = serde_json::to_vec(&table).unwrap();
        }
        Ok(Box::pin(std::future::ready(io::TransportResponse::Http(
            io::Response {
                status: 200,
                received_at_ns: self.clock.received_at_ns(),
                retry_after_ms: None,
                bytes,
            },
        ))))
    }
    fn release_stream(&mut self, _: u64) {}
}
