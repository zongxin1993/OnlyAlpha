//! USD-M history records each actual REST page before publishing its finite result.
use super::*;
use wit::UsdmHistoryKind::{self, Contract, Funding, Index, Mark};

const INSTRUMENT: &str = "BTCUSDT-PERP.BINANCE";
const END_MS: i64 = 180_000;
const HISTORY_START: i64 = 1_577_836_800_000;
const MINUTE: i64 = 60_000;
const HISTORY_END_NS: i64 = (HISTORY_START + 3 * MINUTE) * 1_000_000;
const REFERENCE_RECEIVED: i64 = HISTORY_END_NS + 1_017;
const REFERENCE_ROWS: [&str; 3] = [
    r#"[1577836800000, "10","12","9","11.000000001","7",1577836859999,"0",60,"0","0","0"]"#,
    r#"[1577836860000, "10","12","9","11.000000001","7",1577836919999,"0",60,"0","0","0"]"#,
    r#"[1577836920000, "10","12","9","11.000000001","7",1577836979999,"0",60,"0","0","0"]"#,
];
const ROW_SHA: [&str; 3] = [
    "8ce0da1295b35c165575e687d09c47cc14c9b95fca92eb8662d3caf6a7078a09",
    "50c3edc4ce08525f0ad6bec308d70c16ec40eb61ad7e888e7dfffadf4530256c",
    "38a94c929eacc78371769e1521273286b9b3a4a5c6d4dc196884e49c90bdb9e5",
];
const MARK_IDS: [&str; 3] = [
    "197afe56dd3a4881792615fd350262abfd9e9941da04910a9cd51b7ffc1d8a4f",
    "6bb17db59ec546d2811292205f8b913bde474a389ff1909a9a5f492cf8baef2d",
    "fbb549a89fb302c84bb8308f1a5fba5505ea40a48d73cf9a1e4977a29d0bddaf",
];
const INDEX_IDS: [&str; 3] = [
    "7a697ce882f7afa0796151fbd315ebf9377d6f746dc7077d43746ad474b9f1ec",
    "5efe539d4f1035c738a10286616dac1c4b2a19072128cdf35518eefc35fb8213",
    "b6385a6c1dcc8034fcfe739de1000fd4a4b588e8856678e5559a9a30837926aa",
];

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

fn reference_window(kind: UsdmHistoryKind, minutes: i64) -> wit::UsdmHistoryRequest {
    let wit::OperationRequest::UsdmHistory(mut window) = input(kind) else {
        unreachable!();
    };
    window.start_ms = HISTORY_START;
    window.end_ms = HISTORY_START + minutes * MINUTE;
    window
}

fn reference_page(kind: UsdmHistoryKind, id: u32, start: i64, end: i64) -> Value {
    let symbol_key = if kind == Mark { "symbol" } else { "pair" };
    rest_read(
        id,
        endpoint(kind).0,
        &[
            (symbol_key, "BTCUSDT"),
            ("startTime", &start.to_string()),
            ("endTime", &(end - 1).to_string()),
            ("limit", "2"),
            ("interval", "1m"),
        ],
    )
}

fn reference_claim(kind: UsdmHistoryKind, index: usize) -> Value {
    let (wire, family, hashes) = if kind == Mark {
        ("mark", "MARK", MARK_IDS)
    } else {
        ("index", "INDEX", INDEX_IDS)
    };
    let event = [
        "2020-01-01T00:01:00Z",
        "2020-01-01T00:02:00Z",
        "2020-01-01T00:03:00Z",
    ];
    json!({"reference-price":{
        "instrument":INSTRUMENT,"kind":wire,"event-at":event[index],
        "initialized-at":"2020-01-01T00:03:00.000001Z","value":["11.000000001",9],
        "lineage":{
            "fact-id":format!("BINANCE-USDM-HISTORY-{family}-{}",hashes[index]),
            "source":"BINANCE_USDM","source-sequence":(26_297_280+index).to_string(),
            "data-version":"v1","revision":"0",
            "source-sha256":ROW_SHA[index],"evidence-id":format!("BINANCE-USDM-HISTORY-ROW-{}",ROW_SHA[index])
        }
    }})
}

fn reference_body(rows: &[&str]) -> Vec<u8> {
    format!("[ {} ]", rows.join(",\n")).into_bytes()
}

fn http_page(bytes: Vec<u8>, received_at_ns: i64, status: u16) -> TransportResponse {
    TransportResponse::Http(Response {
        status,
        received_at_ns,
        retry_after_ms: None,
        bytes,
    })
}

struct ReferenceClock(i64);

impl crate::io::IoClock for ReferenceClock {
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

fn run_reference(
    window: wit::UsdmHistoryRequest,
    steps: &[Value],
    replies: impl IntoIterator<Item = TransportResponse>,
    capture: &mut Capture,
    clock_ns: i64,
    expected_calls: usize,
) -> Result<SourceOutput> {
    let bytes = br#"{"symbols":[{"symbol":"BTCUSDT","pair":"BTCUSDT","contractType":"PERPETUAL","baseAsset":"BTC","quoteAsset":"USDT","marginAsset":"USDT"}]}"#.to_vec();
    let part = wit::ReferencePart {
        role: wit::ReferenceRole::UsdmExchangeInfo,
        source_ref: "/fapi/v1/exchangeInfo".into(),
        request_parameters: vec![],
        original_sha256: crate::sha256_hex(&bytes),
        bytes,
    };
    let binding = crate::source_plugin::UsdmReferenceHistoryBinding::from_exchange_info(
        &part,
        &part.original_sha256,
        "BTCUSDT",
    )
    .unwrap();
    let mut session = load_source_fixture(FixtureKind::Usdm, steps, None);
    let clock = ReferenceClock(clock_ns);
    let mut driver = Driver {
        calls: 0,
        replies: replies.into_iter().collect(),
    };
    let output = match session.start_usdm_reference_history(
        window,
        &binding,
        &mut driver,
        &clock,
        capture,
    ) {
        Ok(mut op) => super::super::super::immediately(op.next()),
        Err(error) => Err(error),
    };
    assert_eq!(driver.calls, expected_calls, "{output:?}");
    assert!(capture.rows.iter().all(|row| {
        row.usdm_reference_history.as_ref().is_some_and(|evidence| {
            evidence.request_started_at_ns == clock_ns
                && evidence.exchange_info_sha256 == part.original_sha256
        })
    }));
    output
}

#[test]
fn an_empty_reference_page_cannot_complete_a_nonempty_window() {
    for kind in [Mark, Index] {
        let window = reference_window(kind, 1);
        let steps = [
            reference_page(kind, 1, HISTORY_START, window.end_ms),
            record(kind, 1, &[]),
            json!({"finish-recording":null}),
            done(&[1], &[]),
        ];
        let mut capture = Capture::default();
        let closed_ns = window.end_ms * 1_000_000;
        failure(
            run_reference(
                window,
                &steps,
                [http_page(b"[]".to_vec(), closed_ns, 200)],
                &mut capture,
                closed_ns,
                1,
            ),
            "BINANCE_KLINE_RANGE_INVALID",
        );
        assert_eq!(capture.rows.len(), 1);
        assert_eq!(capture.reads, 1);
        assert!(!capture.finished);
    }
}

#[test]
fn reference_history_proves_exact_coverage_and_keeps_the_raw_pages() {
    for kind in [Mark, Index] {
        let claims = (0..3).map(|i| reference_claim(kind, i)).collect::<Vec<_>>();
        // The third column is the requested page end, which may exceed the returned short page.
        let partitions: &[&[(usize, usize, i64)]] = &[
            &[(0, 1, 1)],
            &[(0, 2, 2), (2, 3, 3)],
            &[(0, 1, 2), (1, 3, 3)],
        ];
        for partition in partitions {
            let total = partition.last().unwrap().1;
            let window = reference_window(kind, total as i64);
            let mut steps = Vec::new();
            let mut bodies = Vec::new();
            let mut sequences = Vec::new();
            for (i, &(start, returned_end, page_end)) in partition.iter().enumerate() {
                let id = i as u32 + 1;
                steps.push(reference_page(
                    kind,
                    id,
                    HISTORY_START + start as i64 * MINUTE,
                    HISTORY_START + page_end * MINUTE,
                ));
                steps.push(record(kind, id, &claims[start..returned_end]));
                bodies.push(reference_body(&REFERENCE_ROWS[start..returned_end]));
                sequences.push(u64::from(id));
            }
            steps.push(json!({"finish-recording":null}));
            steps.push(done(&sequences, &claims[..total]));
            let mut observations = Vec::new();
            for started_at in [window.end_ms * 1_000_000, HISTORY_END_NS + 1_000] {
                let mut capture = Capture::default();
                let result = run_reference(
                    window.clone(),
                    &steps,
                    bodies
                        .iter()
                        .map(|body| http_page(body.clone(), REFERENCE_RECEIVED, 200)),
                    &mut capture,
                    started_at,
                    bodies.len(),
                )
                .unwrap();
                let SourceOutput::Finished(wit::OperationResult::Facts(result)) = result else {
                    panic!("expected a complete reference history, got {result:?}");
                };
                assert!(capture.finished);
                assert_eq!(capture.rows.len(), bodies.len());
                assert_eq!(capture.reads, bodies.len());
                assert_eq!(
                    result.receipts,
                    sequences
                        .iter()
                        .copied()
                        .map(page_receipt)
                        .collect::<Vec<_>>()
                );
                assert_eq!(result.facts.len(), total);
                for (page, body) in capture.rows.iter().zip(&bodies) {
                    assert_eq!(
                        page.operation,
                        wit::OperationRequest::UsdmHistory(window.clone())
                    );
                    assert!(matches!(&page.raw, SourceRaw::Http(response)
                        if response.bytes == *body && response.received_at_ns == REFERENCE_RECEIVED));
                }
                assert!(matches!(&result.facts[0], wit::Fact::ReferencePrice(price)
                    if price.value == ("11.000000001".into(), 9)
                        && price.initialized_at == "2020-01-01T00:03:00.000001Z"
                        && price.lineage.source_sha256.as_deref() == Some(ROW_SHA[0])));
                observations.push((
                    capture
                        .rows
                        .into_iter()
                        .map(|row| row.request)
                        .collect::<Vec<_>>(),
                    result,
                ));
            }
            assert_eq!(observations[0], observations[1]);
        }
    }
}

#[test]
fn a_reference_request_started_one_nanosecond_early_cannot_be_saved_by_a_late_response() {
    for kind in [Mark, Index] {
        let window = reference_window(kind, 3);
        let steps = [reference_page(
            kind,
            1,
            HISTORY_START,
            HISTORY_START + 2 * MINUTE,
        )];
        let mut capture = Capture::default();
        failure(
            run_reference(
                window,
                &steps,
                [http_page(
                    reference_body(&REFERENCE_ROWS[..2]),
                    REFERENCE_RECEIVED,
                    200,
                )],
                &mut capture,
                HISTORY_END_NS - 1,
                0,
            ),
            "WASM_SOURCE_USDM_NOT_CLOSED",
        );
        assert!(capture.rows.is_empty());
        assert!(!capture.finished);
    }
}

#[test]
fn reference_history_rejects_gaps_duplicates_reordering_and_tail_overlap() {
    for kind in [Mark, Index] {
        let page_one = reference_page(kind, 1, HISTORY_START, HISTORY_START + 2 * MINUTE);
        for rows in [[1].as_slice(), &[0, 2], &[0, 0], &[1, 0]] {
            let rows = rows.iter().map(|&i| REFERENCE_ROWS[i]).collect::<Vec<_>>();
            let mut capture = Capture::default();
            failure(
                run_reference(
                    reference_window(kind, 3),
                    &[page_one.clone(), record(kind, 1, &[])],
                    [http_page(reference_body(&rows), REFERENCE_RECEIVED, 200)],
                    &mut capture,
                    HISTORY_END_NS,
                    1,
                ),
                "BINANCE_KLINE_RANGE_INVALID",
            );
            assert_eq!(capture.rows.len(), 1);
            assert_eq!(capture.reads, 1);
            assert!(!capture.finished);
        }

        let steps = [
            page_one,
            record(
                kind,
                1,
                &[reference_claim(kind, 0), reference_claim(kind, 1)],
            ),
            reference_page(
                kind,
                2,
                HISTORY_START + 2 * MINUTE,
                HISTORY_START + 3 * MINUTE,
            ),
            record(kind, 2, &[]),
        ];
        let outside = kline(HISTORY_START + 3 * MINUTE).to_string();
        for tail in [&[][..], &REFERENCE_ROWS[1..2], &[outside.as_str()]] {
            let mut capture = Capture::default();
            failure(
                run_reference(
                    reference_window(kind, 3),
                    &steps,
                    [
                        http_page(
                            reference_body(&REFERENCE_ROWS[..2]),
                            REFERENCE_RECEIVED,
                            200,
                        ),
                        http_page(reference_body(tail), REFERENCE_RECEIVED, 200),
                    ],
                    &mut capture,
                    HISTORY_END_NS,
                    2,
                ),
                "BINANCE_KLINE_RANGE_INVALID",
            );
            assert_eq!(capture.rows.len(), 2);
            assert_eq!(capture.reads, 2);
            assert_eq!(capture.rows[0].value.facts.len(), 2);
            assert!(capture.rows[1].value.facts.is_empty());
            assert!(!capture.finished);
        }
    }
}

#[test]
fn reference_history_rejects_wrong_http_endpoints_and_selectors_before_transport() {
    for (kind, other) in [(Mark, Index), (Index, Mark)] {
        let start = HISTORY_START;
        let right = start + 2 * MINUTE;
        let mut wrong_key = reference_page(kind, 1, start, right);
        wrong_key["transport"]["effect"]["http"]["query"][0][0] =
            json!(if kind == Mark { "pair" } else { "symbol" });
        let mut wrong_symbol = reference_page(kind, 1, start, right);
        wrong_symbol["transport"]["effect"]["http"]["query"][0][1] = json!("ETHUSDT");
        for (step, code) in [
            (
                reference_page(other, 1, start, right),
                "WASM_SOURCE_USDM_REQUEST",
            ),
            (
                reference_page(kind, 1, start, right + MINUTE),
                "WASM_SOURCE_USDM_REQUEST",
            ),
            (wrong_symbol, "WASM_SOURCE_USDM_REQUEST"),
            (wrong_key, "WASM_IO_QUERY_DENIED"),
        ] {
            let mut capture = Capture::default();
            failure(
                run_reference(
                    reference_window(kind, 3),
                    &[step],
                    [],
                    &mut capture,
                    HISTORY_END_NS,
                    0,
                ),
                code,
            );
            assert!(capture.rows.is_empty());
            assert!(!capture.finished);
        }
    }
}

#[test]
fn reference_history_rebuilds_every_guest_price_and_lineage_field() {
    for (kind, other) in [(Mark, Index), (Index, Mark)] {
        let mut wrong_price = reference_claim(kind, 0);
        wrong_price["reference-price"]["value"][0] = json!("11.000000002");
        let mut wrong_time = reference_claim(kind, 0);
        wrong_time["reference-price"]["event-at"] = json!("2020-01-01T00:00:00Z");
        let mut wrong_receipt = reference_claim(kind, 0);
        wrong_receipt["reference-price"]["lineage"]["source-sha256"] = json!(ROW_SHA[1]);
        let mut wrong_init = reference_claim(kind, 0);
        wrong_init["reference-price"]["initialized-at"] = json!("2020-01-01T00:03:00.000002Z");
        for forged in [
            wrong_price,
            wrong_time,
            wrong_receipt,
            wrong_init,
            reference_claim(other, 0),
        ] {
            let mut capture = Capture::default();
            failure(
                run_reference(
                    reference_window(kind, 1),
                    &[
                        reference_page(kind, 1, HISTORY_START, HISTORY_START + MINUTE),
                        record(kind, 1, &[forged]),
                    ],
                    [http_page(
                        reference_body(&REFERENCE_ROWS[..1]),
                        REFERENCE_RECEIVED,
                        200,
                    )],
                    &mut capture,
                    HISTORY_END_NS,
                    1,
                ),
                "WASM_SOURCE_FACT_RELATION",
            );
            assert!(capture.rows.is_empty());
            assert!(!capture.finished);
        }
    }
}

#[test]
fn a_failed_reference_read_keeps_prior_originals_without_completing() {
    let kind = Mark;
    let claims = [reference_claim(kind, 0), reference_claim(kind, 1)];
    let steps = [
        reference_page(kind, 1, HISTORY_START, HISTORY_START + 2 * MINUTE),
        record(kind, 1, &claims),
        reference_page(
            kind,
            2,
            HISTORY_START + 2 * MINUTE,
            HISTORY_START + 3 * MINUTE,
        ),
        record(kind, 2, &[]),
    ];
    let error_body = br#"{"code":-1003,"msg":"fixture rate limit"}"#;
    for (reply, code, rows) in [
        (
            http_page(error_body.to_vec(), REFERENCE_RECEIVED, 429),
            "WASM_SOURCE_FAILED_RESPONSE",
            2,
        ),
        (
            TransportResponse::TimedOut,
            "WASM_SOURCE_OBSERVATION_RELATION",
            1,
        ),
        (
            http_page(
                reference_body(&REFERENCE_ROWS[2..]),
                HISTORY_END_NS - 1,
                200,
            ),
            "WASM_SOURCE_USDM_OBSERVATION_TIME",
            2,
        ),
    ] {
        let mut capture = Capture::default();
        failure(
            run_reference(
                reference_window(kind, 3),
                &steps,
                [
                    http_page(
                        reference_body(&REFERENCE_ROWS[..2]),
                        REFERENCE_RECEIVED,
                        200,
                    ),
                    reply,
                ],
                &mut capture,
                HISTORY_END_NS,
                2,
            ),
            code,
        );
        assert_eq!(capture.rows.len(), rows);
        assert_eq!(capture.reads, rows);
        assert!(!capture.finished);
        assert_eq!(capture.rows[0].value.facts.len(), 2);
        assert!(
            capture
                .rows
                .iter()
                .skip(1)
                .all(|row| row.value.facts.is_empty())
        );
    }
}

#[test]
fn reference_history_does_not_publish_an_incomplete_or_altered_terminal_result() {
    let kind = Index;
    let claims = (0..3).map(|i| reference_claim(kind, i)).collect::<Vec<_>>();
    let mut steps = vec![
        reference_page(kind, 1, HISTORY_START, HISTORY_START + 2 * MINUTE),
        record(kind, 1, &claims[..2]),
        json!({"finish-recording":null}),
    ];
    let mut capture = Capture::default();
    failure(
        run_reference(
            reference_window(kind, 3),
            &steps,
            [http_page(
                reference_body(&REFERENCE_ROWS[..2]),
                REFERENCE_RECEIVED,
                200,
            )],
            &mut capture,
            HISTORY_END_NS,
            1,
        ),
        "WASM_SOURCE_FINISH_RELATION",
    );
    assert_eq!(capture.rows.len(), 1);
    assert!(!capture.finished);

    steps.pop();
    steps.extend([
        reference_page(
            kind,
            2,
            HISTORY_START + 2 * MINUTE,
            HISTORY_START + 3 * MINUTE,
        ),
        record(kind, 2, &claims[2..]),
        json!({"finish-recording":null}),
    ]);
    let mut revised_claims = claims.clone();
    revised_claims[2]["reference-price"]["value"][0] = json!("11.000000002");
    for (terminal, code) in [
        (done(&[1], &claims), "WASM_SOURCE_RECEIPT_RELATION"),
        (done(&[2, 1], &claims), "WASM_SOURCE_RECEIPT_RELATION"),
        (done(&[1, 2], &revised_claims), "WASM_SOURCE_FACT_RELATION"),
    ] {
        let mut capture = Capture::default();
        let mut inputs = steps.clone();
        inputs.push(terminal);
        failure(
            run_reference(
                reference_window(kind, 3),
                &inputs,
                [
                    http_page(
                        reference_body(&REFERENCE_ROWS[..2]),
                        REFERENCE_RECEIVED,
                        200,
                    ),
                    http_page(
                        reference_body(&REFERENCE_ROWS[2..]),
                        REFERENCE_RECEIVED,
                        200,
                    ),
                ],
                &mut capture,
                HISTORY_END_NS,
                2,
            ),
            code,
        );
        assert_eq!(capture.rows.len(), 2);
        assert!(capture.finished);
    }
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
    for kind in [Contract, Funding] {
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

fn derived_funding_fact() -> Value {
    let lineage = json!({"fact-id":"fact","source":"BINANCE_USDM","source-sequence":"1","data-version":"v1","revision":"0"});
    let at = "1970-01-01T00:00:00.004000Z";
    json!({"funding":{"instrument":INSTRUMENT,"rate":"0.0001","funding-time":at,"initialized-at":at,"lineage":lineage}})
}

#[test]
fn raw_funding_pages_cannot_publish_guest_derived_facts() {
    let (raw, cursor) = raw_pages(Funding);
    let derived = derived_funding_fact();
    let mut capture = Capture::default();
    let steps = [
        page(Funding, 1, "0"),
        record(Funding, 1, std::slice::from_ref(&derived)),
    ];
    failure(
        run_history(Funding, &steps, std::slice::from_ref(&raw), &mut capture, 1),
        "WASM_SOURCE_FACT_RELATION",
    );
    assert!(capture.rows.is_empty());

    let mut steps = two_pages(Funding, &[], &[1, 2], cursor);
    *steps.last_mut().unwrap() = done(&[1, 2], &[derived]);
    let mut capture = Capture::default();
    failure(
        run_history(Funding, &steps, &[raw, json!([])], &mut capture, 2),
        "WASM_SOURCE_FACT_RELATION",
    );
    assert!(capture.rows.iter().all(|row| row.value.facts.is_empty()));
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
            Contract,
            encode(json!([kline(60_000), kline(0)])),
            "BINANCE_KLINE_PAGE_ORDER_INVALID",
        ),
        (
            Contract,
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
