//! The volatile history and stream paths use normal WIT calls and no Recorder.
use super::{
    raw_fact_tests::{kline_frame, kline_row, minute_bar},
    *,
};
use std::{
    cell::Cell,
    future::{Future, poll_fn},
    pin::pin,
    task::{Context, Poll, Waker},
};

fn checkpoint() -> wit::Bar {
    let end = "1970-01-01T00:01:00Z".to_owned();
    wit::Bar {
        instrument: "BTCUSDT.BINANCE".into(),
        semantic: wit::BarSemantic {
            formation: wit::Formation::Minutes(1),
            price: wit::PriceKind::Trade,
            adjustment: wit::Adjustment::Raw,
        },
        open: ("10".into(), 2),
        high: ("12".into(), 2),
        low: ("9".into(), 2),
        close: ("11".into(), 2),
        volume: ("2".into(), 0),
        quote_volume: Some(("22".into(), 2)),
        turnover: None,
        trade_count: Some("2".into()),
        open_interest: None,
        start: "1970-01-01T00:00:00Z".into(),
        end: end.clone(),
        event_at: end.clone(),
        initialized_at: end,
        closed: true,
        revision: "0".into(),
        adjustment: wit::Adjustment::Raw,
        day: "1970-01-01".into(),
        session_kind: "CONTINUOUS".into(),
    }
}

struct Clock(i64);

impl crate::io::IoClock for Clock {
    fn monotonic_ns(&self) -> u64 {
        1
    }
    fn received_at_ns(&self) -> i64 {
        self.0
    }
    fn until(&self, _: u64) -> impl std::future::Future<Output = ()> {
        std::future::pending()
    }
}

struct ReconnectClock(Cell<u64>);

impl crate::io::IoClock for ReconnectClock {
    fn monotonic_ns(&self) -> u64 {
        self.0.get()
    }
    fn received_at_ns(&self) -> i64 {
        120_000_000_000
    }
    fn until(&self, deadline: u64) -> impl Future<Output = ()> {
        poll_fn(move |_| {
            if self.0.get() >= deadline {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
    }
}

struct ReconnectDriver<'a> {
    driver: Driver,
    open: bool,
    calls: &'a Cell<usize>,
    released: &'a Cell<usize>,
}

impl<'a> ReconnectDriver<'a> {
    fn new(
        replies: impl IntoIterator<Item = TransportResponse>,
        calls: &'a Cell<usize>,
        released: &'a Cell<usize>,
    ) -> Self {
        Self {
            driver: Driver {
                calls: 0,
                replies: replies.into_iter().collect(),
            },
            open: false,
            calls,
            released,
        }
    }
}

impl TransportDriver for ReconnectDriver<'_> {
    type Response = <Driver as TransportDriver>::Response;

    fn start_read(
        &mut self,
        request: &TransportRequest,
        deadline: u64,
        limit: usize,
    ) -> Result<Self::Response> {
        if matches!(request, TransportRequest::Open { .. }) && self.open {
            return Err(crate::Error::GuestError {
                code: "FIXTURE_STREAM_CAPACITY".into(),
                message: "the previous stream still owns the only slot".into(),
            });
        }
        let started = self.driver.start_read(request, deadline, limit)?;
        if matches!(request, TransportRequest::Open { .. }) {
            self.open = true;
        }
        self.calls.set(self.driver.calls);
        Ok(started)
    }

    fn release_stream(&mut self, stream: u64) {
        self.driver.release_stream(stream);
        assert!(std::mem::replace(&mut self.open, false));
        self.released.set(self.released.get() + 1);
    }
}

fn page(id: u32, start: i64, end: i64, limit: usize) -> Value {
    rest_read(
        id,
        "klines",
        &[
            ("symbol", "BTCUSDT"),
            ("interval", "1m"),
            ("startTime", &start.to_string()),
            ("endTime", &(end - 1).to_string()),
            ("limit", &limit.to_string()),
        ],
    )
}

fn page_response(rows: &[Value]) -> TransportResponse {
    page_response_at(rows, 120_001_000_123)
}

fn page_response_at(rows: &[Value], received_at_ns: i64) -> TransportResponse {
    TransportResponse::Http(Response {
        status: 200,
        received_at_ns,
        retry_after_ms: None,
        bytes: serde_json::to_vec(rows).unwrap(),
    })
}

fn frame_response(value: &Value) -> TransportResponse {
    TransportResponse::Message(crate::io::StreamFrame {
        kind: crate::io::FrameKind::Text,
        bytes: serde_json::to_vec(value).unwrap(),
        received_at_ns: 120_001_000_042,
    })
}

fn frame_at(minute: u8, closed: bool) -> Value {
    let mut frame = kline_frame(closed);
    let start = i64::from(minute) * 60_000;
    frame["E"] = json!(120_001);
    frame["k"]["t"] = json!(start);
    frame["k"]["T"] = json!(start + 59_999);
    frame
}

fn event(event: Value) -> Value {
    json!({"bar-event":{"receipts":[],"event":event}})
}

fn bar_event(minute: u8, closed: bool) -> Value {
    let kind = if closed { "closed" } else { "preview" };
    event(json!({(kind):{"bar":minute_bar(minute,closed),"received-ns":0,"timing":null}}))
}

fn socket_open(id: u32) -> Value {
    json!({"transport":{"id":id,"effect":{"open-stream":["kline-stream",KLINE_TOPIC]}}})
}

fn receive(id: u32, socket: u32) -> Value {
    json!({"transport":{"id":id,"effect":{"receive-stream":socket}}})
}

fn stream_input(bar: wit::Bar) -> wit::OperationRequest {
    wit::OperationRequest::TemporaryStream((spot_bar_history(120_000), bar))
}

fn run(
    kind: FixtureKind,
    request: wit::OperationRequest,
    steps: &[Value],
    replies: Vec<TransportResponse>,
    now_ns: i64,
    pulls: usize,
) -> (Vec<Result<SourceOutput>>, usize) {
    let mut session = load_source_fixture(kind, steps, None);
    let mut driver = Driver {
        calls: 0,
        replies: replies.into(),
    };
    let clock = Clock(now_ns);
    let outputs = match session.start(request, &mut driver, &clock, None) {
        Ok(mut operation) => (0..pulls)
            .map(|_| super::super::super::immediately(operation.next()))
            .collect(),
        Err(error) => vec![Err(error)],
    };
    (outputs, driver.calls)
}

fn error_code(result: &Result<SourceOutput>, code: &str) {
    let error = result.as_ref().unwrap_err();
    assert!(error.to_string().contains(code), "{error}");
}

#[test]
fn temporary_history_requires_one_exact_provider_page_and_ordered_output() {
    let input = wit::OperationRequest::TemporaryHistory(spot_bar_history(120_000));
    let bars = [minute_bar(0, true), minute_bar(1, true)];
    let done = |values: &[Value]| json!({"done":{"bars":values}});
    let rows = [kline_row(0), kline_row(1)];
    for (raw, expected) in [(&rows[..], &bars[..]), (&[][..], &[][..])] {
        let (outputs, calls) = run(
            FixtureKind::TemporaryHistory,
            input.clone(),
            &[page(1, 0, 120_000, 2), done(expected)],
            vec![page_response(raw)],
            120_000_000_000,
            1,
        );
        assert_eq!(calls, 1);
        assert!(
            matches!(&outputs[0], Ok(SourceOutput::Finished(wit::OperationResult::Bars(actual)))
            if actual.len() == expected.len())
        );
    }
    for (steps, replies, expected_calls, code) in [
        (
            vec![done(&bars)],
            vec![],
            0,
            "WASM_SOURCE_TEMPORARY_EVIDENCE",
        ),
        (
            vec![page(1, 0, 120_000, 1), done(&bars)],
            vec![],
            0,
            "WASM_SOURCE_BAR_REQUEST",
        ),
        (
            vec![
                page(1, 0, 120_000, 2),
                done(&[bars[1].clone(), bars[0].clone()]),
            ],
            vec![page_response(&rows)],
            1,
            "WASM_SOURCE_TEMPORARY_EVIDENCE",
        ),
        (
            vec![page(1, 0, 120_000, 2), done(&bars)],
            vec![page_response(&[rows[0].clone(), rows[0].clone()])],
            1,
            "MARKET_DATA_REQUEST_INVALID",
        ),
    ] {
        let (outputs, calls) = run(
            FixtureKind::TemporaryHistory,
            input.clone(),
            &steps,
            replies,
            120_000_000_000,
            1,
        );
        assert_eq!(calls, expected_calls);
        error_code(&outputs[0], code);
    }
}

#[test]
fn temporary_history_closes_bars_against_actual_http_receive_time() {
    let input = wit::OperationRequest::TemporaryHistory(spot_bar_history(120_000));
    let bars = [minute_bar(0, true), minute_bar(1, true)];
    let rows = [kline_row(0), kline_row(1)];
    for (received_at_ns, now_ns, reported, valid) in [
        (119_999_999_999, 180_000_000_000, 2, false),
        (119_999_999_999, 180_000_000_000, 1, true),
        (120_000_000_000, 119_000_000_000, 2, true),
    ] {
        let (outputs, calls) = run(
            FixtureKind::TemporaryHistory,
            input.clone(),
            &[
                page(1, 0, 120_000, 2),
                json!({"done":{"bars":&bars[..reported]}}),
            ],
            vec![page_response_at(&rows, received_at_ns)],
            now_ns,
            1,
        );
        assert_eq!(calls, 1);
        if valid {
            assert!(
                matches!(&outputs[0], Ok(SourceOutput::Finished(wit::OperationResult::Bars(actual)))
                if actual.len() == reported && actual.iter().all(|bar| bar.closed))
            );
        } else {
            error_code(&outputs[0], "WASM_SOURCE_TEMPORARY_EVIDENCE");
        }
    }
}

#[test]
fn temporary_stream_rejects_wrong_checkpoint_and_ready_without_a_kline() {
    let mut foreign = checkpoint();
    foreign.instrument = "ETHUSDT.BINANCE".into();
    let mut unclosed = checkpoint();
    unclosed.closed = false;
    for bar in [foreign, unclosed] {
        let (outputs, calls) = run(
            FixtureKind::TemporaryStream,
            stream_input(bar),
            &[socket_open(1)],
            vec![],
            60_000_000_000,
            1,
        );
        assert_eq!(calls, 0);
        error_code(&outputs[0], "MARKET_DATA_REQUEST_INVALID");
    }
    for ack in [false, true] {
        let mut steps = vec![event(json!({"recovering":null})), socket_open(1)];
        let mut replies = vec![TransportResponse::Opened(42)];
        if ack {
            steps.push(receive(2, 0));
            replies.push(frame_response(&json!({"id":1,"result":null})));
        }
        steps.push(event(json!({"ready":null})));
        let (outputs, calls) = run(
            FixtureKind::TemporaryStream,
            stream_input(checkpoint()),
            &steps,
            replies,
            60_000_000_000,
            2,
        );
        assert!(matches!(
            outputs[0].as_ref().unwrap().bar_event(),
            Some(wit::StreamEvent::Recovering)
        ));
        assert_eq!(calls, if ack { 2 } else { 1 });
        error_code(&outputs[1], "WASM_SOURCE_TEMPORARY_EVIDENCE");
    }
}

#[test]
fn temporary_stream_uses_the_new_connections_closed_or_preview_frontier() {
    // The host clock at start has minute 0 as its last closed minute. The first
    // verified frame after the handshake proves that minute 1 has also closed.
    for preview in [false, true] {
        let mut steps = vec![
            event(json!({"recovering":null})),
            socket_open(1),
            receive(2, 0),
            page(3, 0, 120_000, 2),
            bar_event(1, true),
        ];
        if preview {
            steps.push(bar_event(2, false));
        }
        steps.push(event(json!({"ready":null})));
        let (outputs, calls) = run(
            FixtureKind::TemporaryStream,
            stream_input(checkpoint()),
            &steps,
            vec![
                TransportResponse::Opened(42),
                frame_response(&frame_at(if preview { 2 } else { 1 }, !preview)),
                page_response(&[kline_row(0), kline_row(1)]),
            ],
            60_000_000_000,
            if preview { 4 } else { 3 },
        );
        assert_eq!(calls, 3);
        assert!(
            matches!(outputs[1].as_ref().unwrap().bar_event(), Some(wit::StreamEvent::Closed(actual))
            if actual.bar.start == "1970-01-01T00:01:00Z" && actual.received_ns == 120_001_000_123
                && actual.timing.is_none())
        );
        if preview {
            assert!(
                matches!(outputs[2].as_ref().unwrap().bar_event(), Some(wit::StreamEvent::Preview(actual))
                if actual.bar.start == "1970-01-01T00:02:00Z" && actual.received_ns == 120_001_000_042
                    && actual.timing.as_ref().unwrap().event_ns == 120_001_000_000)
            );
        }
        assert!(matches!(
            outputs.last().unwrap().as_ref().unwrap().bar_event(),
            Some(wit::StreamEvent::Ready)
        ));
    }
}

#[test]
fn temporary_stream_reports_exact_gap_overlap_or_refresh_failure() {
    let mut changed_anchor = kline_row(0);
    changed_anchor[2] = json!("13");
    let mut changed_frontier = kline_row(1);
    changed_frontier[2] = json!("13");
    for (raw, rows, code) in [
        (
            frame_at(1, true),
            vec![kline_row(0)],
            "MARKET_DATA_CONTINUITY_UNPROVEN",
        ),
        (
            frame_at(1, true),
            vec![changed_anchor, kline_row(1)],
            "MARKET_DATA_IDENTITY_CONFLICT",
        ),
        (
            frame_at(1, true),
            vec![kline_row(0), changed_frontier],
            "MARKET_DATA_IDENTITY_CONFLICT",
        ),
        (frame_at(6, true), vec![], "HISTORY_REFRESH_REQUIRED"),
    ] {
        let mut replies = vec![TransportResponse::Opened(42), frame_response(&raw)];
        if !rows.is_empty() {
            replies.push(page_response(&rows));
        }
        let calls = replies.len();
        let (outputs, actual_calls) = run(
            FixtureKind::TemporaryStream,
            stream_input(checkpoint()),
            &[
                event(json!({"recovering":null})),
                socket_open(1),
                receive(2, 0),
                page(3, 0, 120_000, 2),
            ],
            replies,
            60_000_000_000,
            3,
        );
        assert_eq!(actual_calls, calls);
        assert!(
            matches!(outputs[1].as_ref().unwrap().bar_event(), Some(wit::StreamEvent::Lost(error)) if error.code == code)
        );
        error_code(&outputs[2], "WASM_SOURCE_OPERATION_CLOSED");
    }
}

fn initial_stream() -> [Value; 6] {
    [
        event(json!({"recovering":null})),
        socket_open(1),
        receive(2, 0),
        page(3, 0, 120_000, 2),
        bar_event(1, true),
        event(json!({"ready":null})),
    ]
}

fn initial_responses() -> [TransportResponse; 3] {
    [
        TransportResponse::Opened(42),
        frame_response(&frame_at(1, true)),
        page_response(&[kline_row(0), kline_row(1)]),
    ]
}

#[test]
fn temporary_stream_waits_after_ended_or_failed_read_and_requires_new_evidence() {
    use super::super::super::immediately;

    for (interruption, valid_recovery) in [
        (TransportResponse::Ended, true),
        (TransportResponse::Unavailable, true),
        (TransportResponse::Ended, false),
    ] {
        let mut steps = Vec::from(initial_stream());
        steps.extend([
            receive(4, 0),
            event(json!({"recovering":null})),
            socket_open(5),
        ]);
        let mut replies = Vec::from(initial_responses());
        replies.extend([interruption, TransportResponse::Opened(42)]);
        if valid_recovery {
            steps.extend([receive(6, 1), page(7, 60_000, 120_000, 1)]);
            replies.extend([
                frame_response(&frame_at(1, true)),
                page_response(&[kline_row(1)]),
            ]);
        }
        steps.push(event(json!({"ready":null})));
        if valid_recovery {
            steps.extend([receive(8, 1), event(json!({"recovering":null}))]);
            replies.push(TransportResponse::Ended);
        }
        let mut session = load_source_fixture(FixtureKind::TemporaryStream, &steps, None);
        let clock = ReconnectClock(Cell::new(1));
        let (calls, released) = (Cell::new(0), Cell::new(0));
        let mut driver = ReconnectDriver::new(replies, &calls, &released);
        let mut operation = session
            .start(stream_input(checkpoint()), &mut driver, &clock, None)
            .unwrap();
        assert!(matches!(
            immediately(operation.next()).unwrap().bar_event(),
            Some(wit::StreamEvent::Recovering)
        ));
        assert!(matches!(
            immediately(operation.next()).unwrap().bar_event(),
            Some(wit::StreamEvent::Closed(_))
        ));
        assert!(matches!(
            immediately(operation.next()).unwrap().bar_event(),
            Some(wit::StreamEvent::Ready)
        ));

        {
            let mut retry = pin!(operation.next());
            let mut cx = Context::from_waker(Waker::noop());
            assert!(retry.as_mut().poll(&mut cx).is_pending());
            assert_eq!(calls.get(), 4);
            clock.0.set(2);
            assert!(matches!(
                retry.as_mut().poll(&mut cx),
                Poll::Ready(Ok(output)) if matches!(output.bar_event(), Some(wit::StreamEvent::Recovering))
            ));
            assert_eq!(calls.get(), 4);
        }

        let result = immediately(operation.next());
        if valid_recovery {
            assert!(
                matches!(
                    result.as_ref().unwrap().bar_event(),
                    Some(wit::StreamEvent::Ready)
                ),
                "{result:?}"
            );
            assert_eq!(calls.get(), 7);
            assert_eq!(released.get(), 1);
            let mut retry = pin!(operation.next());
            let mut cx = Context::from_waker(Waker::noop());
            assert!(retry.as_mut().poll(&mut cx).is_pending());
            assert_eq!(calls.get(), 8);
            assert_eq!(released.get(), 2);
            // A completed recovery resets the delay to the configured initial value.
            clock.0.set(3);
            assert!(matches!(
                retry.as_mut().poll(&mut cx),
                Poll::Ready(Ok(output)) if matches!(output.bar_event(), Some(wit::StreamEvent::Recovering))
            ));
            assert_eq!(calls.get(), 8);
        } else {
            error_code(&result, "WASM_SOURCE_TEMPORARY_EVIDENCE");
            assert_eq!(calls.get(), 5);
        }
    }
}

#[test]
fn temporary_stream_read_failure_before_ready_is_terminal() {
    let (outputs, calls) = run(
        FixtureKind::TemporaryStream,
        stream_input(checkpoint()),
        &[
            event(json!({"recovering":null})),
            socket_open(1),
            receive(2, 0),
        ],
        vec![
            TransportResponse::Opened(42),
            TransportResponse::Unavailable,
        ],
        120_000_000_000,
        3,
    );
    assert_eq!(calls, 2);
    assert!(
        matches!(outputs[1].as_ref().unwrap().bar_event(), Some(wit::StreamEvent::Lost(error))
        if error.kind == wit::ErrorKind::Unavailable)
    );
    error_code(&outputs[2], "WASM_SOURCE_OPERATION_CLOSED");
}

#[test]
fn temporary_stream_backoff_preserves_deadline_and_revocation_and_allows_cancellation() {
    use super::super::super::immediately;

    for stop in ["deadline", "revoke", "cancel"] {
        let mut steps = Vec::from(initial_stream());
        steps.extend([
            receive(4, 0),
            event(json!({"recovering":null})),
            socket_open(5),
        ]);
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let mut session = load_source_fixture_in(
            &manager,
            FixtureKind::TemporaryStream,
            &steps,
            None,
            None,
            None,
        )
        .unwrap();
        let clock = ReconnectClock(Cell::new(1));
        let (calls, released) = (Cell::new(0), Cell::new(0));
        let mut driver = ReconnectDriver::new(
            initial_responses()
                .into_iter()
                .chain([TransportResponse::Unavailable]),
            &calls,
            &released,
        );
        let mut operation = session
            .start(stream_input(checkpoint()), &mut driver, &clock, None)
            .unwrap();
        assert!(matches!(
            immediately(operation.next()).unwrap().bar_event(),
            Some(wit::StreamEvent::Recovering)
        ));
        assert!(matches!(
            immediately(operation.next()).unwrap().bar_event(),
            Some(wit::StreamEvent::Closed(_))
        ));
        assert!(matches!(
            immediately(operation.next()).unwrap().bar_event(),
            Some(wit::StreamEvent::Ready)
        ));
        if stop == "deadline" {
            clock.0.set(100);
        }
        {
            let mut retry = pin!(operation.next());
            let mut cx = Context::from_waker(Waker::noop());
            assert!(retry.as_mut().poll(&mut cx).is_pending());
            assert_eq!(calls.get(), 4);
            assert_eq!(released.get(), 1);
            if stop != "cancel" {
                if stop == "deadline" {
                    clock.0.set(101);
                } else {
                    manager.unload("integration-source").unwrap();
                }
                let Poll::Ready(result) = retry.as_mut().poll(&mut cx) else {
                    panic!("a terminated backoff must stop immediately");
                };
                error_code(
                    &result,
                    if stop == "deadline" {
                        "WASM_IO_TIMEOUT"
                    } else {
                        "WASM_IO_REVOKED"
                    },
                );
            }
        }
        error_code(
            &immediately(operation.next()),
            "WASM_SOURCE_OPERATION_CLOSED",
        );
        assert_eq!(calls.get(), 4);
        assert_eq!(released.get(), 1);
    }
}

#[test]
fn temporary_stream_expires_after_pull_starts_but_before_ready_is_published() {
    struct ClockBeforePublication {
        remaining_reads: std::cell::Cell<Option<usize>>,
    }
    impl crate::io::IoClock for ClockBeforePublication {
        fn monotonic_ns(&self) -> u64 {
            match self.remaining_reads.get() {
                Some(0) => 101,
                Some(remaining) => {
                    self.remaining_reads.set(Some(remaining - 1));
                    1
                }
                None => 1,
            }
        }
        fn received_at_ns(&self) -> i64 {
            120_000_000_000
        }
        fn until(&self, _: u64) -> impl std::future::Future<Output = ()> {
            std::future::pending()
        }
    }

    let steps = [
        event(json!({"recovering":null})),
        socket_open(1),
        receive(2, 0),
        page(3, 0, 120_000, 2),
        bar_event(1, true),
        event(json!({"ready":null})),
    ];
    let mut session = load_source_fixture(FixtureKind::TemporaryStream, &steps, None);
    let mut driver = Driver {
        calls: 0,
        replies: vec![
            TransportResponse::Opened(42),
            frame_response(&frame_at(1, true)),
            page_response(&[kline_row(0), kline_row(1)]),
        ]
        .into(),
    };
    let clock = ClockBeforePublication {
        remaining_reads: std::cell::Cell::new(None),
    };
    {
        use super::super::super::immediately;

        let mut operation = session
            .start(stream_input(checkpoint()), &mut driver, &clock, None)
            .unwrap();
        assert!(matches!(
            immediately(operation.next()).unwrap().bar_event(),
            Some(wit::StreamEvent::Recovering)
        ));
        assert!(matches!(
            immediately(operation.next()).unwrap().bar_event(),
            Some(wit::StreamEvent::Closed(_))
        ));
        // The pull's initial deadline check succeeds on both reads. The
        // independent publication check reaches the deadline on the next read.
        clock.remaining_reads.set(Some(2));
        error_code(&immediately(operation.next()), "WASM_IO_TIMEOUT");
    }
    assert_eq!(driver.calls, 3);
}
