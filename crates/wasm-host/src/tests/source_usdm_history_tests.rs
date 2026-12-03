//! USD-M history records each actual REST page before publishing its finite result.
use super::*;
use wit::UsdmHistoryKind::{self, Contract, Funding, Index, Mark};

const INSTRUMENT: &str = "BTCUSDT-PERP.BINANCE";
const END_MS: i64 = 180_000;

fn endpoint(kind: UsdmHistoryKind) -> (&'static str, &'static str) {
    match kind {
        Contract => ("usdm-contract", "/fapi/v1/klines"),
        Mark => ("usdm-mark", "/fapi/v1/markPriceKlines"),
        Index => ("usdm-index", "/fapi/v1/indexPriceKlines"),
        Funding => ("usdm-funding", "/fapi/v1/fundingRate"),
    }
}

fn input(kind: UsdmHistoryKind) -> wit::OperationRequest {
    let mut instrument = spot_bar_history(END_MS).instrument;
    instrument.id = INSTRUMENT.into();
    instrument.instrument_type = "CRYPTO_PERPETUAL".into();
    instrument.market_type = "DERIVATIVE".into();
    instrument.margin_currency = Some(instrument.quote_currency.clone());
    wit::OperationRequest::UsdmHistory(wit::UsdmHistoryRequest {
        instrument,
        data_version: "v1".into(),
        start_ms: 0,
        end_ms: END_MS,
        kind,
    })
}

fn page(kind: UsdmHistoryKind, id: u32, cursor: &str) -> Value {
    let symbol_key = if kind == Index { "pair" } else { "symbol" };
    let mut params = vec![
        (symbol_key, "BTCUSDT"),
        ("startTime", cursor),
        ("endTime", "179999"),
        ("limit", "2"),
    ];
    if kind != Funding {
        params.push(("interval", "1m"));
    }
    rest_read(id, endpoint(kind).0, &params)
}

fn record(kind: UsdmHistoryKind, id: u32, facts: &[Value]) -> Value {
    json!({"record-observation":{"request-id":id,"stream-id":"rest","event-type":endpoint(kind).1,"facts":facts}})
}

fn done(sequences: &[u64], facts: &[Value]) -> Value {
    let receipts: Vec<_> = sequences
        .iter()
        .map(|&sequence| json!({"sequence":sequence,"sha256":page_receipt(sequence).sha256}))
        .collect();
    json!({"done":{"facts":{"receipts":receipts,"facts":facts}}})
}

fn kline(open_ms: i64) -> Value {
    json!([
        open_ms,
        "10",
        "12",
        "9",
        "11",
        "2",
        open_ms + 59_999,
        "22",
        2,
        "0",
        "0",
        "0"
    ])
}

fn bar(minute: u8) -> Value {
    let start = format!("1970-01-01T00:{minute:02}:00Z");
    let end = format!("1970-01-01T00:{:02}:00Z", minute + 1);
    json!({"bar":{
        "instrument":INSTRUMENT, "semantic":{"formation":{"minutes":1},"price":"trade","adjustment":"raw"},
        "open":["10",2],"high":["12",2],"low":["9",2],"close":["11",2],"volume":["2",0],
        "quote-volume":["22",2],"trade-count":"2","start":start,"end":end,"event-at":end,"initialized-at":end,
        "closed":true,"revision":"0","adjustment":"raw","day":"1970-01-01","session-kind":"CONTINUOUS"
    }})
}

fn run_history(
    kind: UsdmHistoryKind,
    steps: &[Value],
    pages: &[Value],
    capture: &mut Capture,
    expected_calls: usize,
) -> Result<SourceOutput> {
    let bodies = pages
        .iter()
        .map(|page| serde_json::to_vec(page).unwrap())
        .collect();
    run_history_bytes(kind, steps, bodies, capture, expected_calls)
}

fn run_history_bytes(
    kind: UsdmHistoryKind,
    steps: &[Value],
    bodies: Vec<Vec<u8>>,
    capture: &mut Capture,
    expected_calls: usize,
) -> Result<SourceOutput> {
    let mut session = load_source_fixture(FixtureKind::Usdm, steps, None);
    let mut driver = Driver {
        calls: 0,
        replies: bodies
            .into_iter()
            .map(|bytes| {
                TransportResponse::Http(Response {
                    status: 200,
                    received_at_ns: END_MS * 1_000_000,
                    retry_after_ms: None,
                    bytes,
                })
            })
            .collect(),
    };
    let output = {
        let mut op = session.start(
            input(kind),
            &mut driver,
            &super::super::super::Clock,
            Some(capture),
        )?;
        super::super::super::immediately(op.next())
    };
    assert_eq!(driver.calls, expected_calls, "{output:?}");
    output
}

fn failure(output: Result<SourceOutput>, code: &str) {
    let error = output.unwrap_err();
    assert!(error.to_string().contains(code), "{error}");
}

fn raw_pages(kind: UsdmHistoryKind) -> (Value, &'static str) {
    if kind == Funding {
        // The public funding history page does not require a mark price or frozen source-cut metadata.
        return (
            json!([
                {"symbol":"BTCUSDT","fundingTime":4,"fundingRate":"0.0001"},
                {"symbol":"BTCUSDT","fundingTime":12,"fundingRate":"-0.0002"}
            ]),
            "13",
        );
    }
    (json!([kline(0), kline(60_000)]), "120000")
}

fn two_pages(
    kind: UsdmHistoryKind,
    facts: &[Value],
    sequences: &[u64],
    cursor: &str,
) -> Vec<Value> {
    vec![
        page(kind, 1, "0"),
        record(kind, 1, facts),
        page(kind, 2, cursor),
        record(kind, 2, &[]),
        json!({"finish-recording":null}),
        done(sequences, facts),
    ]
}

#[test]
fn usdm_history_reads_back_every_page_and_its_receipt_including_the_final_empty_page() {
    for kind in [Contract, Mark, Index, Funding] {
        let (raw, cursor) = raw_pages(kind);
        let pages = [raw, json!([])];
        let claims = if kind == Contract {
            vec![bar(0), bar(1)]
        } else {
            vec![]
        };
        let mut capture = Capture::default();
        let output = run_history(
            kind,
            &two_pages(kind, &claims, &[1, 2], cursor),
            &pages,
            &mut capture,
            2,
        )
        .unwrap();
        let SourceOutput::Finished(wit::OperationResult::Facts(result)) = output else {
            panic!("expected a finite USD-M history result")
        };
        assert!(capture.finished);
        assert_eq!(result.receipts, [page_receipt(1), page_receipt(2)]);
        assert_eq!(capture.rows.len(), 2);
        for (i, (stored, expected)) in capture.rows.iter().zip(&pages).enumerate() {
            assert_eq!(stored.operation, input(kind));
            assert_eq!(stored.value.request_id, i as u32 + 1);
            assert_eq!(stored.value.event_type, endpoint(kind).1);
            assert!(
                matches!(&stored.raw, SourceRaw::Http(raw) if raw.status == 200 && raw.bytes == serde_json::to_vec(expected).unwrap())
            );
            let TransportRequest::Http(request) = &stored.request else {
                panic!("expected stored HTTP request")
            };
            assert_eq!(request.route().path, endpoint(kind).1);
            assert!(request.parameters().iter().any(
                |(key, value)| key == "startTime" && value == if i == 0 { "0" } else { cursor }
            ));
        }
        assert!(capture.rows[1].value.facts.is_empty());
        assert_eq!(result.facts, capture.rows[0].value.facts);
        if kind == Contract {
            assert!(
                matches!(result.facts.as_slice(), [wit::Fact::Bar(first),wit::Fact::Bar(second)]
                if first.instrument == INSTRUMENT && first.high == ("12".into(),2) && first.closed
                    && second.start == "1970-01-01T00:01:00Z" && second.volume == ("2".into(),0))
            );
        } else {
            assert!(result.facts.is_empty());
        }

        let mut omitted = Capture::default();
        failure(
            run_history(
                kind,
                &two_pages(kind, &claims, &[1], cursor),
                &pages,
                &mut omitted,
                2,
            ),
            "WASM_SOURCE_RECEIPT_RELATION",
        );
        assert_eq!(omitted.rows.len(), 2);
    }
}

#[test]
fn contract_history_rejects_an_economically_different_bar_before_recording() {
    for (field, changed) in [("high", "13"), ("close", "10"), ("volume", "3")] {
        let mut claim = bar(0);
        claim["bar"][field][0] = json!(changed);
        let steps = [page(Contract, 1, "0"), record(Contract, 1, &[claim])];
        let mut capture = Capture::default();
        failure(
            run_history(Contract, &steps, &[json!([kline(0)])], &mut capture, 1),
            "WASM_SOURCE_FACT_RELATION",
        );
        assert!(capture.rows.is_empty());
        assert!(!capture.finished);
    }
}

fn derived_fact(kind: UsdmHistoryKind) -> Value {
    let lineage = json!({"fact-id":"fact","source":"BINANCE_USDM","source-sequence":"1","data-version":"v1","revision":"0"});
    let at = "1970-01-01T00:00:00.004000Z";
    match kind {
        Funding => {
            json!({"funding":{"instrument":INSTRUMENT,"rate":"0.0001","funding-time":at,"initialized-at":at,"lineage":lineage}})
        }
        Mark | Index => {
            json!({"reference-price":{"instrument":INSTRUMENT,"kind":if kind == Mark {"mark"} else {"index"},
            "value":["11",2],"event-at":at,"initialized-at":at,"lineage":lineage}})
        }
        Contract => unreachable!(),
    }
}

#[test]
fn raw_price_and_funding_pages_cannot_publish_guest_derived_facts() {
    for kind in [Mark, Index, Funding] {
        let (raw, cursor) = raw_pages(kind);
        let derived = derived_fact(kind);
        let mut capture = Capture::default();
        let steps = [
            page(kind, 1, "0"),
            record(kind, 1, std::slice::from_ref(&derived)),
        ];
        failure(
            run_history(kind, &steps, std::slice::from_ref(&raw), &mut capture, 1),
            "WASM_SOURCE_FACT_RELATION",
        );
        assert!(capture.rows.is_empty());

        let mut steps = two_pages(kind, &[], &[1, 2], cursor);
        *steps.last_mut().unwrap() = done(&[1, 2], &[derived]);
        let mut capture = Capture::default();
        failure(
            run_history(kind, &steps, &[raw, json!([])], &mut capture, 2),
            "WASM_SOURCE_FACT_RELATION",
        );
        assert!(capture.rows.iter().all(|row| row.value.facts.is_empty()));
    }
}

#[test]
fn wrong_contract_route_window_or_pagination_is_rejected_before_the_next_read() {
    let mut wrong_window = page(Contract, 1, "0");
    wrong_window["transport"]["effect"]["http"]["query"][2][1] = json!("180000");
    for request in [page(Mark, 1, "0"), page(Contract, 1, "60000"), wrong_window] {
        let mut capture = Capture::default();
        failure(
            run_history(Contract, &[request], &[json!([])], &mut capture, 0),
            "WASM_SOURCE_USDM_REQUEST",
        );
        assert!(capture.rows.is_empty());
    }
    let mut capture = Capture::default();
    let steps = [
        page(Contract, 1, "0"),
        record(Contract, 1, &[bar(0), bar(1)]),
        page(Contract, 2, "60000"),
    ];
    failure(
        run_history(
            Contract,
            &steps,
            &[json!([kline(0), kline(60_000)]), json!([])],
            &mut capture,
            1,
        ),
        "WASM_SOURCE_USDM_REQUEST",
    );
    assert_eq!(capture.rows.len(), 1);
}

#[test]
fn missing_persistence_or_unfinished_pagination_cannot_deliver_contract_history() {
    let mut failed = Capture {
        fail_append: true,
        ..Capture::default()
    };
    let steps = [page(Contract, 1, "0"), record(Contract, 1, &[])];
    failure(
        run_history(Contract, &steps, &[json!([])], &mut failed, 1),
        "FIXTURE_WRITE_UNKNOWN",
    );
    assert!(failed.rows.is_empty());
    assert!(!failed.finished);

    let mut capture = Capture::default();
    let steps = [
        page(Contract, 1, "0"),
        record(Contract, 1, &[bar(0), bar(1)]),
        json!({"finish-recording":null}),
    ];
    failure(
        run_history(
            Contract,
            &steps,
            &[json!([kline(0), kline(60_000)])],
            &mut capture,
            1,
        ),
        "WASM_SOURCE_FINISH_RELATION",
    );
    assert_eq!(capture.rows.len(), 1);
    assert!(!capture.finished);
}

#[test]
fn malformed_provider_pages_are_read_back_once_before_returning_the_provider_error() {
    let encode = |value: Value| serde_json::to_vec(&value).unwrap();
    let cases = [
        (
            Contract,
            b"not-json".to_vec(),
            "BINANCE_PUBLIC_RESPONSE_NOT_JSON",
        ),
        (
            Mark,
            encode(json!([kline(60_000), kline(0)])),
            "BINANCE_KLINE_PAGE_ORDER_INVALID",
        ),
        (
            Index,
            encode(json!([kline(0), kline(0)])),
            "BINANCE_KLINE_PAGE_ORDER_INVALID",
        ),
        (
            Funding,
            encode(json!([{"fundingTime":4, "symbol":"ETHUSDT", "fundingRate":"0.0001"}])),
            "BINANCE_PUBLIC_RESPONSE_SHAPE_INVALID",
        ),
    ];
    for (kind, body, code) in cases {
        let steps = [
            page(kind, 1, "0"),
            record(kind, 1, &[]),
            page(kind, 2, "120000"),
            json!({"finish-recording":null}),
        ];
        let mut capture = Capture::default();
        failure(
            run_history_bytes(kind, &steps, vec![body.clone()], &mut capture, 1),
            code,
        );
        assert_eq!(capture.rows.len(), 1);
        assert_eq!(capture.reads, 1);
        let observed = &capture.rows[0];
        assert_eq!(observed.operation, input(kind));
        assert_eq!(observed.value.event_type, endpoint(kind).1);
        assert!(observed.value.facts.is_empty());
        assert!(
            matches!(&observed.raw, SourceRaw::Http(raw) if raw.status == 200 && raw.bytes == body)
        );
        assert!(!capture.finished);
    }

    let mut failed = Capture {
        fail_append: true,
        ..Capture::default()
    };
    let steps = [page(Contract, 1, "0"), record(Contract, 1, &[])];
    failure(
        run_history_bytes(Contract, &steps, vec![b"not-json".to_vec()], &mut failed, 1),
        "FIXTURE_WRITE_UNKNOWN",
    );
    assert!(failed.rows.is_empty());
    assert_eq!(failed.reads, 0);
    assert!(!failed.finished);
}
