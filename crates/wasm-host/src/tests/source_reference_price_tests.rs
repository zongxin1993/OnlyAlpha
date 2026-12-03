//! Venue reference prices through both public v3 Source operation variants.
use super::*;

fn input(stream: bool) -> wit::OperationRequest {
    let instrument = spot_bar_history(60_000).instrument;
    if stream {
        wit::OperationRequest::SpotFacts((instrument, wit::SpotFactFamily::ReferencePrices))
    } else {
        wit::OperationRequest::SpotReferencePrice(instrument)
    }
}

fn tick(price: Value) -> Value {
    json!({"reference-tick":{
        "instrument":"BTCUSDT.BINANCE", "event-at":"1970-01-01T00:00:01Z",
        "initialized-at":"1970-01-01T00:00:01Z", "sequence":"1000",
        "source":"BINANCE_SPOT", "kind":"VENUE_REFERENCE_PRICE", "price":price
    }})
}

fn rest() -> Value {
    rest_read(1, "reference-price", &[("symbol", "BTCUSDT")])
}

fn open() -> Value {
    json!({"transport":{"id":1,"effect":{"open-stream":["reference-stream",REFERENCE_TOPIC]}}})
}

fn receive(id: u32, handle: u32) -> Value {
    json!({"transport":{"id":id,"effect":{"receive-stream":handle}}})
}

fn output(facts: &[Value], sequence: u64) -> Value {
    json!({"facts":facts,"receipts":[{"sequence":sequence,"sha256":page_receipt(sequence).sha256}]})
}

fn page(price: Value) -> Value {
    json!({"symbol":"BTCUSDT","referencePrice":price,"timestamp":1000})
}

fn frame(message: &Value, kind: crate::io::FrameKind) -> TransportResponse {
    TransportResponse::Message(crate::io::StreamFrame {
        kind,
        received_at_ns: 1_000_000_030,
        bytes: serde_json::to_vec(message).unwrap(),
    })
}

fn run(
    kind: FixtureKind,
    input: wit::OperationRequest,
    steps: &[Value],
    replies: Vec<TransportResponse>,
    capture: &mut Capture,
) -> Result<SourceOutput> {
    let mut session = load_source_fixture(kind, steps, None);
    let expected = replies.len();
    let mut driver = Driver {
        calls: 0,
        replies: replies.into(),
    };
    let result = session
        .start(
            input,
            &mut driver,
            &super::super::super::Clock,
            Some(capture),
        )
        .and_then(|mut operation| super::super::super::immediately(operation.next()));
    assert_eq!(driver.calls, expected);
    result
}

#[test]
fn spot_reference_price_rest_binds_the_nullable_tick_before_finish() {
    for (raw_price, price) in [(Value::Null, None), (json!("10.500000"), Some("10.5"))] {
        let facts = [tick(json!(price.map(|s| (s, 2))))];
        let raw = page(raw_price);
        let steps = [
            rest(),
            observe(1, &facts),
            json!({"finish-recording":null}),
            json!({"done":{"facts":output(&facts,1)}}),
        ];
        let mut capture = Capture::default();
        let result = run(
            FixtureKind::ReferencePrice,
            input(false),
            &steps,
            vec![http_response(raw.clone())],
            &mut capture,
        )
        .unwrap();
        let SourceOutput::Finished(wit::OperationResult::Facts(observed)) = result else {
            panic!("expected finite reference result")
        };
        assert!(capture.finished);
        assert_eq!(observed.receipts, [receipt()]);
        assert_eq!(observed.facts, capture.rows[0].value.facts);
        assert_eq!(capture.rows[0].identity.source_id, "fixture-source");
        assert!(
            matches!(&observed.facts[..], [wit::Fact::ReferenceTick(t)] if t.price.as_ref().map(|p| p.0.as_str()) == price)
        );
        assert_eq!(capture.rows[0].value.provider_sequence, Some(1000));
        assert_eq!(capture.rows[0].value.event_ns, Some(1_000_000_000));
        assert!(
            matches!(&capture.rows[0].raw, SourceRaw::Http(r) if r.bytes==serde_json::to_vec(&raw).unwrap() && r.received_at_ns==30)
        );
    }
    let mut wrong_time = tick(Value::Null);
    wrong_time["reference-tick"]["sequence"] = json!("1001");
    let mut wrong_source = tick(Value::Null);
    wrong_source["reference-tick"]["source"] = json!("fixture-source");
    for facts in [
        vec![],
        vec![tick(json!(["0", 2]))],
        vec![wrong_time],
        vec![wrong_source],
        vec![tick(Value::Null), tick(Value::Null)],
    ] {
        let mut capture = Capture::default();
        let err = run(
            FixtureKind::ReferencePrice,
            input(false),
            &[rest(), observe(1, &facts)],
            vec![http_response(page(Value::Null))],
            &mut capture,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("WASM_SOURCE_FACT_RELATION"),
            "{err}"
        );
        assert!(capture.rows.is_empty());
    }
    let incompatible = json!({"reference-price":{"instrument":"BTCUSDT.BINANCE","kind":"mark","value":["10",2],
        "event-at":"1970-01-01T00:00:01Z","initialized-at":"1970-01-01T00:00:01Z",
        "lineage":{"fact-id":"mark","source":"fixture-source","source-sequence":"1000","data-version":"v","revision":"0"}}});
    let mut capture = Capture::default();
    let err = run(
        FixtureKind::ReferencePrice,
        input(false),
        &[rest(), observe(1, &[incompatible])],
        vec![http_response(page(json!("10")))],
        &mut capture,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("WASM_SOURCE_FACT_RELATION"),
        "{err}"
    );
    assert!(capture.rows.is_empty());
}

#[test]
fn spot_reference_price_stream_binds_subscription_acknowledgement_and_frame() {
    use crate::io::FrameKind::Text;
    let ack = json!({"result":null,"id":1});
    for (wire, price) in [
        (Value::Null, Value::Null),
        (json!("10.5000"), json!(["10.5", 2])),
    ] {
        let facts = [tick(price)];
        let event = json!({"e":"referencePrice","s":"BTCUSDT","t":1000,"r":wire});
        let steps = [
            open(),
            receive(2, 0),
            observe(2, &[]),
            receive(3, 0),
            observe(3, &facts),
            json!({"facts":output(&facts,2)}),
        ];
        let mut capture = Capture::default();
        let result = run(
            FixtureKind::PublicReferencePrice,
            input(true),
            &steps,
            vec![
                TransportResponse::Opened(42),
                frame(&ack, Text),
                frame(&event, Text),
            ],
            &mut capture,
        )
        .unwrap();
        assert!(
            matches!(result, SourceOutput::Facts(returned) if returned==capture.rows[1].value.facts && returned.len()==1)
        );
        assert_eq!(capture.rows.len(), 2);
        assert!(capture.rows[0].value.facts.is_empty());
        assert_eq!(capture.rows[0].value.event_ns, None);
        assert_eq!(capture.rows[1].value.stream_id, "btcusdt@referencePrice");
        assert_eq!(capture.rows[1].value.event_ns, Some(1_000_000_000));
        assert!(
            matches!(&capture.rows[1].raw,SourceRaw::Frame(raw) if raw.received_at_ns==1_000_000_030 && raw.bytes==serde_json::to_vec(&event).unwrap())
        );
    }
    let mut capture = Capture::default();
    let bad_ack = json!({"result":null,"id":2});
    let err = run(
        FixtureKind::ReferencePrice,
        input(true),
        &[open(), receive(2, 0), observe(2, &[])],
        vec![TransportResponse::Opened(42), frame(&bad_ack, Text)],
        &mut capture,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("WASM_SOURCE_FAILED_RESPONSE"),
        "{err}"
    );
    assert!(capture.rows[0].value.facts.is_empty());
    for raw in [
        json!({"e":"referencePrice","s":"ETHUSDT","t":1000,"r":null}),
        json!({"e":"trade","s":"BTCUSDT","t":1000,"r":null}),
        json!({"e":"referencePrice","s":"BTCUSDT","t":1000}),
    ] {
        let mut capture = Capture::default();
        let err = run(
            FixtureKind::ReferencePrice,
            input(true),
            &[open(), receive(2, 0), observe(2, &[tick(Value::Null)])],
            vec![TransportResponse::Opened(42), frame(&raw, Text)],
            &mut capture,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("WASM_SOURCE_FACT_RELATION"),
            "{err}"
        );
        assert!(capture.rows.is_empty());
    }
}

#[test]
fn spot_reference_price_cannot_publish_failed_or_unrecorded_evidence() {
    let facts = [tick(Value::Null)];
    let unavailable = || {
        TransportResponse::Http(Response {
            status: 503,
            received_at_ns: 1_000_000_030,
            retry_after_ms: None,
            bytes: serde_json::to_vec(&page(Value::Null)).unwrap(),
        })
    };
    for (candidates, expected, stored) in [
        (facts.as_slice(), "WASM_SOURCE_FACT_FROM_FAILED_RESPONSE", 0),
        (&[][..], "WASM_SOURCE_FAILED_RESPONSE", 1),
    ] {
        let mut capture = Capture::default();
        let err = run(
            FixtureKind::ReferencePrice,
            input(false),
            &[rest(), observe(1, candidates)],
            vec![unavailable()],
            &mut capture,
        )
        .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
        assert_eq!(capture.rows.len(), stored);
        assert!(capture.rows.iter().all(|row| row.value.facts.is_empty()));
        assert!(!capture.finished);
    }
    let mut fabricated_time = observe(1, &facts);
    fabricated_time["record-observation"]["event-ns"] = json!(2_000_000_000_i64);
    let mut capture = Capture::default();
    let err = run(
        FixtureKind::ReferencePrice,
        input(false),
        &[rest(), fabricated_time],
        vec![http_response(page(Value::Null))],
        &mut capture,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("WASM_SOURCE_FACT_RELATION"),
        "{err}"
    );
    assert!(capture.rows.is_empty());
    let mut capture = Capture {
        fail_append: true,
        ..Default::default()
    };
    let err = run(
        FixtureKind::ReferencePrice,
        input(false),
        &[rest(), observe(1, &facts)],
        vec![http_response(page(Value::Null))],
        &mut capture,
    )
    .unwrap_err();
    assert!(err.to_string().contains("FIXTURE_WRITE_UNKNOWN"), "{err}");
    assert!(!capture.finished);
}

#[test]
fn spot_reference_price_rejects_wrong_requests_before_transport_and_preserves_delivered_order() {
    for (kind, operation, steps, expected) in [
        (
            FixtureKind::ReferencePrice,
            input(false),
            vec![rest_read(1, "history", &[("symbol", "BTCUSDT")])],
            "WASM_SOURCE_REFERENCE_PRICE_REQUEST",
        ),
        (
            FixtureKind::ReferencePrice,
            input(false),
            vec![rest_read(1, "reference-price", &[("symbol", "ETHUSDT")])],
            "WASM_SOURCE_REFERENCE_PRICE_REQUEST",
        ),
        (
            FixtureKind::PublicReferencePrice,
            input(false),
            vec![rest()],
            "WASM_SOURCE_REFERENCE_PRICE_REQUEST",
        ),
        (
            FixtureKind::ReferencePrice,
            input(true),
            vec![json!({"transport":{"id":1,"effect":{"open-stream":["ws",TOPIC]}}})],
            "WASM_SOURCE_REFERENCE_PRICE_REQUEST",
        ),
        (
            FixtureKind::ReferencePrice,
            input(true),
            vec![rest()],
            "WASM_SOURCE_REFERENCE_PRICE_REQUEST",
        ),
        (
            FixtureKind::Trades,
            input(true),
            vec![open()],
            "WASM_SOURCE_CAPABILITY",
        ),
    ] {
        let mut capture = Capture::default();
        let error = run(kind, operation, &steps, vec![], &mut capture).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert!(capture.rows.is_empty());
    }
    let mut capture = Capture::default();
    let err = run(
        FixtureKind::ReferencePrice,
        input(true),
        &[open(), receive(2, 42)],
        vec![TransportResponse::Opened(42)],
        &mut capture,
    )
    .unwrap_err();
    assert!(err.to_string().contains("WASM_IO_STREAM_SCOPE"), "{err}");
    let mut capture = Capture::default();
    let event = json!({"e":"referencePrice","s":"BTCUSDT","t":1000,"r":null});
    let facts = [tick(Value::Null)];
    let err = run(
        FixtureKind::ReferencePrice,
        input(true),
        &[open(), receive(2, 0), observe(2, &facts), receive(3, 0)],
        vec![
            TransportResponse::Opened(42),
            frame(&event, crate::io::FrameKind::Text),
        ],
        &mut capture,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("WASM_SOURCE_RECEIPT_ORDER"),
        "{err}"
    );
    assert_eq!(capture.rows.len(), 1);
}
