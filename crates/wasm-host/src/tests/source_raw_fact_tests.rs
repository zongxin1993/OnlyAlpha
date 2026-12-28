//! Recorded history and frozen USD-M evidence through the v3 component entry points.
use super::*;

pub(super) fn minute_bar(minute: u8, closed: bool) -> Value {
    let start = format!("1970-01-01T00:{minute:02}:00Z");
    let end = format!("1970-01-01T00:{:02}:00Z", minute + 1);
    json!({
        "instrument": "BTCUSDT.BINANCE",
        "semantic": {"formation": {"minutes": 1}, "price": "trade", "adjustment": "raw"},
        "open": ["10", 2], "high": ["12", 2], "low": ["9", 2], "close": ["11", 2],
        "volume": ["2", 0], "quote-volume": ["22", 2], "trade-count": "2",
        "start":start, "end":end, "event-at":end, "initialized-at":end,
        "closed":closed, "revision": "0", "adjustment":"raw","day":"1970-01-01","session-kind":"CONTINUOUS"
    })
}

pub(super) fn kline_row(minute: u8) -> Value {
    let start = i64::from(minute) * 60_000;
    json!([
        start,
        "10",
        "12",
        "9",
        "11",
        "2",
        start + 59_999,
        "22",
        2,
        "0",
        "0",
        "0"
    ])
}

fn record_kline_page(id: u32, bars: &[Value]) -> Value {
    let facts: Vec<_> = bars.iter().map(|bar| json!({"bar":bar})).collect();
    json!({"record-observation":{"request-id":id,"stream-id":"rest","event-type":"/api/v3/klines","facts":facts}})
}

fn history_page(raw: &Value, bars: &[Value], capture: &mut Capture) -> Result<SourceOutput> {
    let steps = [
        kline_page(1, "0", "119999"),
        record_kline_page(1, bars),
        json!({"finish-recording":null}),
        json!({"done":{"bars":bars}}),
    ];
    history_pages(
        120_000,
        &steps,
        vec![serde_json::to_vec(raw).unwrap()],
        capture,
    )
}

fn history_pages(
    end_ms: i64,
    steps: &[Value],
    pages: Vec<Vec<u8>>,
    capture: &mut Capture,
) -> Result<SourceOutput> {
    let mut session = load_fixture(false, steps);
    let expected_calls = pages.len();
    let mut driver = Driver {
        calls: 0,
        replies: pages
            .into_iter()
            .map(|bytes| {
                TransportResponse::Http(Response {
                    status: 200,
                    received_at_ns: end_ms * 1_000_000 + 1,
                    retry_after_ms: None,
                    bytes,
                })
            })
            .collect(),
    };
    let result = {
        let mut operation = session.start(
            wit::OperationRequest::History(spot_bar_history(end_ms)),
            &mut driver,
            &super::super::super::Clock,
            Some(capture),
        )?;
        super::super::super::immediately(operation.next())
    };
    assert_eq!(driver.calls, expected_calls);
    result
}

#[test]
fn recorded_history_compares_every_bar_with_the_original_page_in_order() {
    let page = json!([kline_row(0), kline_row(1)]);
    let bars = [minute_bar(0, true), minute_bar(1, true)];
    let mut capture = Capture::default();
    let result = history_page(&page, &bars, &mut capture).unwrap();
    let SourceOutput::Finished(wit::OperationResult::Bars(returned)) = result else {
        panic!("expected the original two closed minutes")
    };
    assert!(
        matches!(returned.as_slice(),[first,second] if first.start == "1970-01-01T00:00:00Z"
        && second.start == "1970-01-01T00:01:00Z" && first.high == ("12".into(),2) && second.volume == ("2".into(),0))
    );
    assert_eq!(capture.rows.len(), 1);
    assert!(
        matches!(&capture.rows[0].raw,SourceRaw::Http(response) if response.bytes == serde_json::to_vec(&page).unwrap())
    );
    assert_eq!(
        capture.rows[0].value.facts,
        returned.into_iter().map(wit::Fact::Bar).collect::<Vec<_>>()
    );
    assert!(capture.finished);

    let mut changed_high = bars.clone();
    changed_high[0]["high"][0] = json!("13");
    let mut invalid_ohlc = bars.clone();
    invalid_ohlc[0]["high"][0] = json!("10");
    let mut changed_volume = bars.clone();
    changed_volume[1]["volume"][0] = json!("3");
    for (raw, claims) in [
        (page.clone(), changed_high.to_vec()),
        (page.clone(), invalid_ohlc.to_vec()),
        (page.clone(), changed_volume.to_vec()),
        (page.clone(), vec![bars[1].clone(), bars[0].clone()]),
        (page.clone(), vec![bars[0].clone()]),
        (page.clone(), vec![]),
        (json!([]), vec![bars[0].clone()]),
    ] {
        let mut capture = Capture::default();
        let err = history_page(&raw, &claims, &mut capture).unwrap_err();
        assert!(
            err.to_string().contains("WASM_SOURCE_FACT_RELATION"),
            "{err}"
        );
        assert!(capture.rows.is_empty());
        assert!(!capture.finished);
    }
}

#[test]
fn damaged_history_page_keeps_every_original_byte_and_no_partial_bars() {
    let first_page = serde_json::to_vec(&[kline_row(0), kline_row(1)]).unwrap();
    let bars = [minute_bar(0, true), minute_bar(1, true)];
    let mut bad_close = kline_row(3);
    bad_close[6] = json!(240_000);
    let cases = [
        (
            b" [not valid JSON ".to_vec(),
            "MARKET_DATA_SOURCE_UNAVAILABLE",
        ),
        (
            serde_json::to_vec(&[kline_row(2), bad_close]).unwrap(),
            "MARKET_DATA_REQUEST_INVALID",
        ),
        (
            serde_json::to_vec(&[kline_row(2), kline_row(2)]).unwrap(),
            "MARKET_DATA_SOURCE_UNAVAILABLE",
        ),
        (
            serde_json::to_vec(&[kline_row(1)]).unwrap(),
            "MARKET_DATA_SOURCE_UNAVAILABLE",
        ),
    ];
    for (damaged, code) in cases {
        let steps = [
            kline_page(1, "0", "239999"),
            record_kline_page(1, &bars),
            kline_page(2, "120000", "239999"),
            record_kline_page(2, &[]),
            json!({"finish-recording":null}),
            json!({"done":{"bars":bars}}),
        ];
        let mut capture = Capture::default();
        let error = history_pages(
            240_000,
            &steps,
            vec![first_page.clone(), damaged.clone()],
            &mut capture,
        )
        .unwrap_err();
        assert!(error.to_string().contains(code), "{error}");
        assert_eq!(capture.reads, 2);
        let [previous, rejected] = capture.rows.as_slice() else {
            panic!("expected the successful page and the rejected page")
        };
        assert!(matches!(&previous.raw, SourceRaw::Http(response) if response.bytes == first_page));
        assert!(
            matches!(previous.value.facts.as_slice(), [wit::Fact::Bar(first), wit::Fact::Bar(second)]
            if first.start == "1970-01-01T00:00:00Z" && second.start == "1970-01-01T00:01:00Z")
        );
        assert!(
            matches!(&rejected.raw, SourceRaw::Http(response) if response.status == 200 && response.bytes == damaged)
        );
        assert_eq!(rejected.value.request_id, 2);
        assert!(rejected.value.facts.is_empty());
        assert!(!capture.finished);
    }
}

#[test]
fn recording_errors_take_precedence_over_corrupt_history_payloads() {
    let steps = [kline_page(1, "0", "119999"), record_kline_page(1, &[])];
    for read_failure in [false, true] {
        let mut capture = Capture {
            fail_append: !read_failure,
            fail_read: read_failure,
            ..Capture::default()
        };
        let error =
            history_pages(120_000, &steps, vec![b"not-json".to_vec()], &mut capture).unwrap_err();
        let code = if read_failure {
            "FIXTURE_READ_UNKNOWN"
        } else {
            "FIXTURE_WRITE_UNKNOWN"
        };
        assert!(error.to_string().contains(code), "{error}");
        assert_eq!(capture.reads, usize::from(read_failure));
        assert_eq!(capture.rows.len(), usize::from(read_failure));
        assert!(!capture.finished);
    }
}

struct BarSocket {
    frames: VecDeque<crate::io::StreamFrame>,
    opened: bool,
    released: bool,
}

impl TransportDriver for BarSocket {
    type Response = Ready<TransportResponse>;

    fn start_read(
        &mut self,
        request: &TransportRequest,
        _: u64,
        _: usize,
    ) -> Result<Self::Response> {
        Ok(ready(match request {
            TransportRequest::Open { route, subscribe } => {
                assert!(!self.opened);
                assert_eq!(route.path, "/ws");
                assert_eq!(subscribe, KLINE_TOPIC);
                self.opened = true;
                TransportResponse::Opened(73)
            }
            TransportRequest::Receive { stream: 73 } if self.opened => TransportResponse::Message(
                self.frames.pop_front().expect("unexpected Bar stream read"),
            ),
            _ => panic!("unexpected Bar stream request {request:?}"),
        }))
    }

    fn release_stream(&mut self, handle: u64) {
        assert!(self.opened && !self.released);
        assert_eq!(handle, 73);
        self.released = true;
    }
}

pub(super) fn kline_frame(closed: bool) -> Value {
    json!({"e":"kline","E":60001,"s":"BTCUSDT","k":{
        "s":"BTCUSDT","i":"1m","t":0,"T":59999,"o":"10","h":"12","l":"9","c":"11",
        "v":"2","q":"22","n":2,"V":"0","Q":"0","x":closed
    }})
}

fn frame(kind: crate::io::FrameKind, bytes: Vec<u8>) -> crate::io::StreamFrame {
    crate::io::StreamFrame {
        kind,
        bytes,
        received_at_ns: 60_001_000_123,
    }
}

fn socket_open(route: &str) -> Value {
    let subscription = if route == "kline-stream" {
        KLINE_TOPIC
    } else {
        TOPIC
    };
    json!({"transport":{"id":1,"effect":{"open-stream":[route,subscription]}}})
}

fn socket_receive(id: u32) -> Value {
    json!({"transport":{"id":id,"effect":{"receive-stream":0}}})
}

fn record_frame(id: u32, event_type: &str, event_ns: Option<i64>, facts: &[Value]) -> Value {
    json!({"record-observation":{"request-id":id,"stream-id":"websocket","event-type":event_type,
       "event-ns":event_ns,"facts":facts}})
}

fn stream_bar(
    closed: bool,
    high: &str,
    route: &str,
    capture: &mut Capture,
) -> Result<SourceOutput> {
    let raw = serde_json::to_vec(&kline_frame(closed)).unwrap();
    let mut bar = minute_bar(0, closed);
    bar["high"][0] = json!(high);
    let event_kind = if closed { "closed" } else { "preview" };
    let facts = if closed {
        vec![json!({"bar":bar})]
    } else {
        vec![]
    };
    let steps = [
        socket_open(route),
        socket_receive(2),
        record_frame(2, "kline", Some(60_001_000_000), &facts),
        json!({"bar-event":{"receipts":[{"sequence":1,"sha256":receipt().sha256}],"event":{
            (event_kind):{"bar":bar,"received-ns":0,"timing":null}
        }}}),
    ];
    let result = drive_bar_socket(
        &steps,
        vec![frame(crate::io::FrameKind::Text, raw.clone())],
        route == "kline-stream",
        capture,
    );
    if let Some(row) = capture.rows.first() {
        assert!(matches!(&row.raw,SourceRaw::Frame(frame) if frame.bytes == raw));
    }
    result
}

fn drive_bar_socket(
    steps: &[Value],
    frames: Vec<crate::io::StreamFrame>,
    opened: bool,
    capture: &mut Capture,
) -> Result<SourceOutput> {
    let mut session = load_source_fixture(FixtureKind::BarStream, steps, None);
    let mut driver = BarSocket {
        frames: frames.into(),
        opened: false,
        released: false,
    };
    let result = {
        let mut operation = session.start(
            wit::OperationRequest::StreamBars((spot_bar_history(60_000), None)),
            &mut driver,
            &super::super::super::Clock,
            Some(capture),
        )?;
        super::super::super::immediately(operation.next())
    };
    assert_eq!(driver.opened, opened);
    assert_eq!(driver.released, opened);
    assert_eq!(driver.frames.is_empty(), opened);
    result
}

#[test]
fn stream_bars_bind_closed_facts_and_raw_only_previews_to_the_subscribed_kline() {
    for closed in [true, false] {
        let mut capture = Capture::default();
        let result = stream_bar(closed, "12", "kline-stream", &mut capture).unwrap();
        let SourceOutput::Bar(event) = result else {
            panic!("expected a Bar stream event")
        };
        let delivered = match *event {
            wit::StreamEvent::Closed(bar) if closed => bar,
            wit::StreamEvent::Preview(bar) if !closed => bar,
            _ => panic!("expected a Bar derived from the kline frame"),
        };
        assert_eq!(delivered.bar.high, ("12".into(), 2));
        assert_eq!(delivered.received_ns, 60_001_000_123);
        let timing = delivered
            .timing
            .expect("WebSocket timing from original frame");
        assert_eq!(timing.event_ns, 60_001_000_000);
        assert_eq!(timing.ingest_ns, delivered.received_ns);
        assert_eq!(capture.rows.len(), 1);
        let expected = if closed {
            vec![wit::Fact::Bar(delivered.bar)]
        } else {
            vec![]
        };
        assert_eq!(capture.rows[0].value.facts, expected);

        let mut changed = Capture::default();
        let err = stream_bar(closed, "13", "kline-stream", &mut changed).unwrap_err();
        assert!(
            err.to_string().contains("WASM_SOURCE_FACT_RELATION"),
            "{err}"
        );
        if closed {
            assert!(changed.rows.is_empty());
        } else {
            assert!(matches!(changed.rows.as_slice(),[row] if row.value.facts.is_empty()));
        }
    }
    let mut wrong = Capture::default();
    let err = stream_bar(true, "12", "ws", &mut wrong).unwrap_err();
    assert!(err.to_string().contains("WASM_SOURCE_BAR_REQUEST"), "{err}");
    assert!(wrong.rows.is_empty());
}

#[test]
fn damaged_bar_frames_emit_the_provider_loss_only_after_the_original_is_read_back() {
    use crate::io::FrameKind::{Binary, Text};
    let mut wrong_symbol = kline_frame(true);
    wrong_symbol["k"]["s"] = json!("ETHUSDT");
    let cases = [
        (
            Text,
            b"not-json".to_vec(),
            "UNKNOWN",
            wit::ErrorKind::Unavailable,
            "MARKET_DATA_SOURCE_UNAVAILABLE",
        ),
        (
            Text,
            serde_json::to_vec(&wrong_symbol).unwrap(),
            "kline",
            wit::ErrorKind::Invalid,
            "MARKET_DATA_REQUEST_INVALID",
        ),
        (
            Binary,
            vec![0x00, 0xff, 0x01],
            "UNKNOWN",
            wit::ErrorKind::Invalid,
            "MARKET_DATA_REQUEST_INVALID",
        ),
    ];
    for (kind, body, event_type, error_kind, code) in cases {
        let steps = [
            socket_open("kline-stream"),
            socket_receive(2),
            record_frame(2, event_type, None, &[]),
            json!({"bar-event":{"receipts":[],"event":{"ready":null}}}),
        ];
        let mut capture = Capture::default();
        let output =
            drive_bar_socket(&steps, vec![frame(kind, body.clone())], true, &mut capture).unwrap();
        assert!(
            matches!(output.bar_event(), Some(wit::StreamEvent::Lost(reason))
            if reason.kind == error_kind && reason.code == code),
            "{output:?}"
        );
        let [row] = capture.rows.as_slice() else {
            panic!("expected the original invalid frame")
        };
        assert!(
            matches!(&row.raw, SourceRaw::Frame(frame) if frame.kind == kind && frame.bytes == body && frame.received_at_ns == 60_001_000_123)
        );
        assert!(row.value.facts.is_empty());
        assert_eq!(row.value.event_type, event_type);
        assert_eq!(capture.reads, 1);
        assert!(!capture.finished);
    }
}

#[test]
fn lost_bar_stream_reports_evidence_failure_when_a_malformed_frame_cannot_be_confirmed() {
    for read_failure in [false, true] {
        let steps = [
            socket_open("kline-stream"),
            socket_receive(2),
            record_frame(2, "UNKNOWN", None, &[]),
        ];
        let mut capture = Capture {
            fail_append: !read_failure,
            fail_read: read_failure,
            ..Capture::default()
        };
        let output = drive_bar_socket(
            &steps,
            vec![frame(crate::io::FrameKind::Text, b"not-json".to_vec())],
            true,
            &mut capture,
        )
        .unwrap();
        assert!(
            matches!(output.bar_event(), Some(wit::StreamEvent::Lost(reason))
            if reason.kind == wit::ErrorKind::Evidence && reason.code == "MARKET_DATA_DURABILITY_UNAVAILABLE"),
            "{output:?}"
        );
        assert_eq!(capture.reads, usize::from(read_failure));
        assert_eq!(capture.rows.len(), usize::from(read_failure));
        assert!(!capture.finished);
    }
}

#[test]
fn websocket_acknowledgement_fields_cannot_hide_a_real_closed_kline() {
    use crate::io::FrameKind::Text;
    let mut raw = kline_frame(true);
    raw["result"] = Value::Null;
    raw["id"] = json!(1);
    let body = serde_json::to_vec(&raw).unwrap();
    let bar = minute_bar(0, true);
    let facts = [json!({"bar":bar})];
    let steps = [
        socket_open("kline-stream"),
        socket_receive(2),
        record_frame(2, "UNKNOWN", None, &[]),
        socket_receive(3),
        record_frame(3, "kline", Some(60_001_000_000), &facts),
        json!({"bar-event":{"receipts":[{"sequence":1,"sha256":page_receipt(1).sha256},{"sequence":2,"sha256":page_receipt(2).sha256}],"event":{
            "closed":{"bar":bar,"received-ns":0,"timing":null}
        }}}),
    ];
    let mut capture = Capture::default();
    let ack = br#"{"result":null,"id":1}"#.to_vec();
    let output = drive_bar_socket(
        &steps,
        vec![frame(Text, ack.clone()), frame(Text, body.clone())],
        true,
        &mut capture,
    )
    .unwrap();
    assert!(
        matches!(output.bar_event(), Some(wit::StreamEvent::Closed(closed)) if closed.bar.high == ("12".into(),2)),
        "{output:?}"
    );
    let [acknowledged, closed] = capture.rows.as_slice() else {
        panic!("expected the acknowledgement and the original closed kline")
    };
    assert!(acknowledged.value.facts.is_empty());
    assert!(matches!(&acknowledged.raw,SourceRaw::Frame(frame) if frame.bytes == ack));
    assert!(matches!(&closed.raw,SourceRaw::Frame(frame) if frame.bytes == body));
    assert!(matches!(closed.value.facts.as_slice(),[wit::Fact::Bar(bar)] if bar.closed));
    assert_eq!(capture.reads, 2);

    let mut forged = Capture::default();
    let steps = [
        socket_open("kline-stream"),
        socket_receive(2),
        record_frame(2, "UNKNOWN", None, &[]),
    ];
    let error = drive_bar_socket(&steps, vec![frame(Text, body)], true, &mut forged).unwrap_err();
    assert!(
        error.to_string().contains("WASM_SOURCE_FACT_RELATION"),
        "{error}"
    );
    assert!(forged.rows.is_empty());
    assert_eq!(forged.reads, 0);
}

struct RecoveryClock(std::cell::Cell<i64>);
impl crate::io::IoClock for RecoveryClock {
    fn monotonic_ns(&self) -> u64 {
        1
    }
    fn received_at_ns(&self) -> i64 {
        self.0.get()
    }
    fn until(&self, _: u64) -> impl std::future::Future<Output = ()> {
        std::future::pending()
    }
}

#[test]
fn bar_stream_recovery_checks_and_records_failed_http_responses_before_lost() {
    let now = 120_000_000_000;
    let clock = RecoveryClock(std::cell::Cell::new(now));
    let failure_body = serde_json::to_vec(&[kline_row(0)]).unwrap();
    for forged_field in [
        None,
        Some("stream-id"),
        Some("event-type"),
        Some("event-ns"),
        Some("provider-sequence"),
        Some("provider-event-id"),
    ] {
        let mut observation = record_kline_page(2, &[]);
        if let Some(field) = forged_field {
            observation["record-observation"][field] = match field {
                "stream-id" | "event-type" | "provider-event-id" => json!("forged"),
                _ => json!(123),
            };
        }
        let steps = [
            socket_open("kline-stream"),
            kline_page(2, "0", "119999"),
            observation,
            json!({"bar-event":{"receipts":[],"event":{"ready":null}}}),
        ];
        let mut session = load_source_fixture(FixtureKind::BarStream, &steps, None);
        let mut capture = Capture::default();
        let mut driver = Driver {
            calls: 0,
            replies: [
                TransportResponse::Opened(42),
                TransportResponse::Http(Response {
                    status: 503,
                    retry_after_ms: Some(1500),
                    received_at_ns: now,
                    bytes: failure_body.clone(),
                }),
            ]
            .into(),
        };
        let result = {
            let mut operation = session
                .start(
                    wit::OperationRequest::StreamBars((spot_bar_history(120_000), Some(0))),
                    &mut driver,
                    &clock,
                    Some(&mut capture),
                )
                .unwrap();
            super::super::super::immediately(operation.next())
        };
        assert_eq!(driver.calls, 2);
        assert!(!capture.finished);
        if forged_field.is_some() {
            let error = result.unwrap_err();
            assert!(
                error.to_string().contains("WASM_SOURCE_FACT_RELATION"),
                "{error}"
            );
            assert_eq!(capture.reads, 0);
            assert!(capture.rows.is_empty());
        } else {
            assert!(
                matches!(result.unwrap().bar_event(), Some(wit::StreamEvent::Lost(e))
                if e.kind == wit::ErrorKind::Unavailable && e.code == "MARKET_DATA_SOURCE_UNAVAILABLE")
            );
            assert_eq!(capture.reads, 1);
            assert!(
                matches!(capture.rows.as_slice(), [row] if row.value.facts.is_empty() && row.value.event_ns.is_none()
                && matches!(&row.raw, SourceRaw::Http(r) if r.status == 503 && r.retry_after_ms == Some(1500)
                    && r.received_at_ns == now && r.bytes == failure_body))
            );
        }
    }
}

#[test]
fn reconnected_bar_stream_delivers_the_missing_minutes_before_ready() {
    let page = |first: u8| {
        TransportResponse::Http(Response {
            status: 200,
            received_at_ns: i64::from(first + 2) * 60_000_000_000,
            retry_after_ms: None,
            bytes: serde_json::to_vec(&[kline_row(first), kline_row(first + 1)]).unwrap(),
        })
    };
    let baseline = |id, first: u8| {
        json!({"record-observation":{"request-id":id, "stream-id":"rest",
        "event-type":"/api/v3/klines","facts":[{"bar":minute_bar(first,true)},{"bar":minute_bar(first+1,true)}]}})
    };
    let open =
        |id| json!({"transport":{"id":id,"effect":{"open-stream":["kline-stream",KLINE_TOPIC]}}});
    let event = |sequence: u64, value: Value| json!({"bar-event":{"receipts":[{"sequence":sequence,"sha256":page_receipt(sequence).sha256}],"event":value}});
    let closed =
        |minute| json!({"closed":{"bar":minute_bar(minute,true),"received-ns":0,"timing":null}});
    for early in [false, true] {
        let mut steps = vec![open(1), kline_page(2, "0", "119999"), baseline(2, 0)];
        if !early {
            steps.push(event(1, closed(1)));
        }
        steps.push(event(1, json!({"ready":null})));
        steps.extend([
            json!({"transport":{"id":3,"effect":{"receive-stream":0}}}),
            json!({"bar-event":{"receipts":[],"event":{"recovering":null}}}),
            open(4),
            kline_page(5, "60000", "179999"),
            baseline(5, 1),
            event(2, closed(2)),
            event(2, json!({"ready":null})),
        ]);
        let mut session = load_source_fixture(FixtureKind::BarStream, &steps, None);
        let mut capture = Capture::default();
        let mut driver = Driver {
            calls: 0,
            replies: vec![
                TransportResponse::Opened(42),
                page(0),
                TransportResponse::Ended,
                TransportResponse::Opened(42),
                page(1),
            ]
            .into(),
        };
        let clock = RecoveryClock(std::cell::Cell::new(120_000_000_000));
        {
            let mut op = session
                .start(
                    wit::OperationRequest::StreamBars((spot_bar_history(180_000), Some(0))),
                    &mut driver,
                    &clock,
                    Some(&mut capture),
                )
                .unwrap();
            let mut next = || super::super::super::immediately(op.next());
            if early {
                assert!(
                    next()
                        .unwrap_err()
                        .to_string()
                        .contains("WASM_SOURCE_BAR_GAP")
                );
            } else {
                assert!(
                    matches!(next().unwrap().bar_event(), Some(wit::StreamEvent::Closed(v)) if v.bar.start=="1970-01-01T00:01:00Z")
                );
                assert!(matches!(
                    next().unwrap().bar_event(),
                    Some(wit::StreamEvent::Ready)
                ));
                clock.0.set(180_000_000_000);
                assert!(matches!(
                    next().unwrap().bar_event(),
                    Some(wit::StreamEvent::Recovering)
                ));
                assert!(
                    matches!(next().unwrap().bar_event(), Some(wit::StreamEvent::Closed(v)) if v.bar.start=="1970-01-01T00:02:00Z")
                );
                assert!(matches!(
                    next().unwrap().bar_event(),
                    Some(wit::StreamEvent::Ready)
                ));
            }
        }
        assert_eq!(driver.calls, if early { 2 } else { 5 });
        assert_eq!(capture.rows.len(), if early { 1 } else { 2 });
        assert_eq!(capture.finished, !early);
    }
}
const FUNDING_ROW: &[u8] = br#"{"fundingRate":"0.0001","fundingTime":1788249600000,"markPrice":"60000.10","rateType":"REGULAR","symbol":"BTCUSDT"}"#;
const RAW_SHA: &str = "0aeb924dfb0efdb871320c40117e1363d64ce0387cf124f0a7044e9931de2a45";
const RECORD_SHA: &str = "d235a225d39fe9906f2c6ff2ca082e4699d4e09fd58f235d6a84be94dc3c7a75";
const MARK_ID: &str =
    "BINANCE-USDM-FUNDING_MARK-60b74aa2f0f9b17c17b996b352998f8ea39b86600e0c13c10f1364aa73c9627b";
const RATE_ID: &str =
    "BINANCE-USDM-FUNDING_RATE-d895a6149eba08e576eec3f5d3b7bbb51bc04009e5504925beebcd08aae725b1";

#[test]
fn usdm_source_row_requires_the_complete_funding_pair_from_the_exact_bytes() {
    let input = wit::UsdmSourceInput {
        kind: wit::UsdmSourceKind::FundingPair,
        instrument: "BTCUSDT-PERP.BINANCE".into(),
        data_version: "fixture-v2".into(),
        source_sequence: 7,
        received_at: "2026-09-01T08:00:01Z".into(),
        raw: FUNDING_ROW.to_vec(),
        raw_sha256: RAW_SHA.into(),
    };
    let lineage = |id, revision| {
        json!({
            "fact-id":id, "source":"BINANCE_USDM", "source-sequence":"7", "data-version":"fixture-v2",
            "revision":revision, "evidence-id":format!("BINANCE-USDM-FUNDING-{RECORD_SHA}"), "source-sha256":RECORD_SHA
        })
    };
    let mark = json!({"reference-price":{
        "instrument": input.instrument, "kind":"mark", "value":["60000.10",2],
        "event-at":"2026-09-01T08:00:00Z", "initialized-at":input.received_at, "lineage":lineage(MARK_ID,"1")
    }});
    let funding = json!({"funding":{
        "instrument":input.instrument, "rate":"0.0001", "funding-time":"2026-09-01T08:00:00Z",
        "initialized-at":input.received_at, "lineage":lineage(RATE_ID,"0")
    }});
    let mut changed_rate = funding.clone();
    changed_rate["funding"]["rate"] = json!("0.0002");
    let mut mark_time_alias = mark.clone();
    mark_time_alias["reference-price"]["event-at"] = json!("2026-09-01T08:00:00+00:00");
    let mut funding_time_alias = funding.clone();
    funding_time_alias["funding"]["funding-time"] = json!("2026-09-01T08:00:00.000000Z");
    let mut received_time_alias = funding.clone();
    received_time_alias["funding"]["initialized-at"] = json!("2026-09-01T08:00:01.000000+00:00");
    for (facts, valid) in [
        (json!([mark, funding]), true),
        (json!([]), false),
        (json!([mark, changed_rate]), false),
        (json!([mark_time_alias, funding]), false),
        (json!([mark, funding_time_alias]), false),
        (json!([mark, received_time_alias]), false),
        (json!([funding, mark]), false),
    ] {
        let row = json!({"raw":FUNDING_ROW, "raw-sha256":RAW_SHA, "facts":facts});
        let mut session = load_usdm_fixture(row);
        let result = session.normalize_usdm_source_row(&input);
        if valid {
            let result = result.unwrap();
            assert_eq!(result.raw, FUNDING_ROW);
            assert_eq!(result.raw_sha256, RAW_SHA);
            let [wit::Fact::ReferencePrice(mark), wit::Fact::Funding(funding)] =
                result.facts.as_slice()
            else {
                panic!("expected a mark and funding from one frozen row")
            };
            assert_eq!(mark.lineage.fact_id, MARK_ID);
            assert_eq!(funding.lineage.fact_id, RATE_ID);
            assert_eq!(mark.lineage.source_sha256.as_deref(), Some(RECORD_SHA));
            assert_eq!(mark.lineage.evidence_id, funding.lineage.evidence_id);
        } else {
            let err = result.unwrap_err();
            assert!(
                err.to_string().contains("WASM_SOURCE_FACT_RELATION"),
                "{err}"
            );
        }
    }
}
