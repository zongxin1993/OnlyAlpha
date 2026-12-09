use super::*;

const START: i64 = 1_591_256_460_000;
const EVENT: i64 = 1_591_256_520_000;
const ARRIVAL: i64 = 1_591_256_520_123_456_789;
const RAW: &str = r#"[1591256460000, "9653.29201333", "9654.56401333", "9653.07367333", "9653.17367333", "0", 1591256519999, "0", 60, "0", "0", "0"]"#;
const RAW_SHA: &str = "14568c99c6f40b4642731a49fdcdde2c9654f22e644b0a8e76b34c89558490d8";

fn page(rows: &[&str]) -> String {
    format!("[{}]", rows.join(","))
}

fn row(open_ms: i64) -> String {
    format!(
        r#"[{open_ms},"10.1","12.8","9.5","11.7","0",{},"0",60,"0","0","0"]"#,
        open_ms + 59_999
    )
}

#[test]
fn reference_history_uses_exact_close_and_hash_of_original_row() {
    let instrument = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let wrapped = format!("[ \n {RAW} \n ]");
    for (family, kind, fact_id) in [
        (
            Family::Mark,
            OnlyReferencePriceKind::Mark,
            "BINANCE-USDM-HISTORY-MARK-1520e87fee85da36d1b6a7e67542e3e526bdbde8beb135ddb75eca2c8fadd653",
        ),
        (
            Family::Index,
            OnlyReferencePriceKind::Index,
            "BINANCE-USDM-HISTORY-INDEX-fc42bb8a66c08a4a78a751d96026b031d85aa51048685fcf59c10936a70ac19c",
        ),
    ] {
        let result = normalize_page(
            wrapped.as_bytes(),
            family,
            &instrument,
            "fixture-v1",
            START,
            EVENT,
            1,
            ARRIVAL,
        )
        .unwrap();
        assert_eq!(result.next_ms, EVENT);
        let [fact] = result.facts.as_slice() else {
            panic!("expected one reference price");
        };
        assert_eq!(fact.fact_id(), fact_id);
        assert_eq!(fact.instrument_id(), &instrument);
        assert_eq!(fact.kind(), &kind);
        assert_eq!(fact.value().value().to_string(), "9653.17367333");
        assert_eq!(fact.value().precision(), 8);
        assert_eq!(fact.ts_event().to_string(), "2020-06-04T07:42:00Z");
        assert_eq!(fact.ts_init().to_string(), "2020-06-04T07:42:00.123456Z");
        assert_eq!(fact.source(), "BINANCE_USDM");
        assert_eq!(fact.source_sequence().to_string(), "26520941");
        assert_eq!(fact.data_version(), "fixture-v1");
        assert_eq!(fact.revision().to_string(), "0");
        assert_eq!(fact.source_record_hash().as_deref(), Some(RAW_SHA));
        assert_eq!(
            fact.provider_evidence_id().as_deref(),
            Some(
                "BINANCE-USDM-HISTORY-ROW-14568c99c6f40b4642731a49fdcdde2c9654f22e644b0a8e76b34c89558490d8"
            )
        );
    }
}

#[test]
fn reference_history_ids_distinguish_economic_revision_without_binding_wire_spelling() {
    let instrument = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let make_fact = |row: &str, received| {
        normalize_page(
            page(&[row]).as_bytes(),
            Family::Mark,
            &instrument,
            "fixture-v1",
            START,
            EVENT,
            1,
            received,
        )
        .unwrap()
        .facts
        .pop()
        .unwrap()
    };
    let original = make_fact(RAW, ARRIVAL);
    let equivalent = make_fact(
        &RAW.replace("9653.17367333", "9.6531736733300E+3"),
        ARRIVAL + 8000,
    );
    let revised = make_fact(&RAW.replace("9653.17367333", "9653.27367333"), ARRIVAL);
    assert_eq!(original.fact_id(), equivalent.fact_id());
    assert_eq!(original.value().value(), equivalent.value().value());
    assert_ne!(
        original.source_record_hash(),
        equivalent.source_record_hash()
    );
    assert_ne!(original.ts_init(), equivalent.ts_init());
    assert_ne!(original.fact_id(), revised.fact_id());
    assert_ne!(original.source_record_hash(), revised.source_record_hash());
}

#[test]
fn reference_history_pagination_continues_short_pages_and_ends_at_exclusive_bound() {
    const END: i64 = 1_591_256_700_000;
    let instrument = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let arrival = END * 1_000_000 + 1_234_567;
    for (family, route, path, key) in [
        (
            Family::Mark,
            "usdm-mark",
            "/fapi/v1/markPriceKlines",
            "symbol",
        ),
        (
            Family::Index,
            "usdm-index",
            "/fapi/v1/indexPriceKlines",
            "pair",
        ),
    ] {
        assert_eq!(family.endpoint(), (route, path, key));
        for receive_time in [arrival, arrival + 60_000_000_000] {
            let mut cursor = START;
            let mut opened_minutes = Vec::new();
            for (opens, next, expected_start, expected_end) in [
                (
                    &[1_591_256_460_000][..],
                    Some(1_591_256_520_000),
                    "1591256460000",
                    "1591256579999",
                ),
                (
                    &[1_591_256_520_000, 1_591_256_580_000],
                    Some(1_591_256_640_000),
                    "1591256520000",
                    "1591256639999",
                ),
                (&[1_591_256_640_000], None, "1591256640000", "1591256699999"),
            ] {
                let query = request_parameters(family, "BTCUSDT", cursor, END, 2).unwrap();
                assert_eq!(
                    query
                        .iter()
                        .map(|(name, value)| (name.as_str(), value.as_str()))
                        .collect::<Vec<_>>(),
                    [
                        (key, "BTCUSDT"),
                        ("startTime", expected_start),
                        ("endTime", expected_end),
                        ("limit", "2"),
                        ("interval", "1m"),
                    ]
                );
                let raw = opens.iter().map(|&t| row(t)).collect::<Vec<_>>();
                let raw = page(&raw.iter().map(String::as_str).collect::<Vec<_>>());
                let parsed = normalize_page(
                    raw.as_bytes(),
                    family,
                    &instrument,
                    "fixture-v1",
                    cursor,
                    window_end(cursor, END, 2).unwrap(),
                    2,
                    receive_time,
                )
                .unwrap();
                assert_eq!(parsed.next_cursor(END), next);
                cursor = parsed.next_ms;
                opened_minutes.extend(
                    parsed
                        .facts
                        .iter()
                        .map(|fact| fact.source_sequence().to_string()),
                );
            }
            assert_eq!(
                opened_minutes,
                ["26520941", "26520942", "26520943", "26520944"]
            );
            assert!(request_parameters(family, "BTCUSDT", cursor, END, 2).is_err());
        }
    }
}

#[test]
fn reference_history_rejects_empty_gapped_overlapping_and_reordered_pages() {
    let instrument = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let first = row(START);
    let second = row(EVENT);
    let third = row(EVENT + 60_000);
    let before = row(START - 60_000);
    let outside = row(EVENT + 120_000);
    let arrival = ARRIVAL + 180_000_000_000;
    for family in [Family::Mark, Family::Index] {
        for rows in [
            vec![],
            vec![second.as_str()],
            vec![first.as_str(), third.as_str()],
            vec![first.as_str(), first.as_str()],
            vec![second.as_str(), first.as_str()],
            vec![before.as_str(), first.as_str()],
            vec![
                first.as_str(),
                second.as_str(),
                third.as_str(),
                outside.as_str(),
            ],
        ] {
            assert!(
                normalize_page(
                    page(&rows).as_bytes(),
                    family,
                    &instrument,
                    "fixture-v1",
                    START,
                    EVENT + 120_000,
                    4,
                    arrival,
                )
                .is_err(),
                "{rows:?}"
            );
        }
    }
}

#[test]
fn reference_history_checks_price_shape_time_grid_and_closed_receipt() {
    let instrument = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let parse = |row: &str, received| {
        normalize_page(
            page(&[row]).as_bytes(),
            Family::Index,
            &instrument,
            "fixture-v1",
            START,
            EVENT,
            1,
            received,
        )
        .map(|page| page.facts)
    };
    let at_close = EVENT * 1_000_000;
    assert_eq!(
        parse(RAW, at_close).unwrap()[0].ts_init().to_string(),
        "2020-06-04T07:42:00Z"
    );
    assert!(parse(RAW, at_close - 1).is_err());
    for bad in [
        RAW.replace("1591256460000", "1591256460001"),
        RAW.replace("1591256519999", "1591256520000"),
        RAW.replace(r#", "0"]"#, "]"),
        RAW.replace(r#""9653.17367333""#, "9653.17367333"),
        RAW.replace("9653.17367333", "0"),
        RAW.replace("9653.17367333", "-1"),
        RAW.replace("9653.17367333", "1e900"),
        RAW.replace("9653.17367333", "9655"),
        RAW.replace("9653.29201333", "9652"),
        RAW.replace("9653.17367333", "9_653.17367333"),
    ] {
        assert!(parse(&bad, ARRIVAL).is_err(), "{bad}");
    }
    assert!(request_parameters(Family::Index, "BTCUSDT", START + 1, EVENT, 1).is_err());
    assert!(request_parameters(Family::Index, "BTCUSDT", START, EVENT, 0).is_err());
    assert!(request_parameters(Family::Index, "BTCUSDT", START, EVENT, 1501).is_err());
    let broken_instrument = "BTCUSDT.BINANCE".parse().unwrap();
    assert!(
        normalize_page(
            page(&[RAW]).as_bytes(),
            Family::Index,
            &broken_instrument,
            "fixture-v1",
            START,
            EVENT,
            1,
            ARRIVAL,
        )
        .is_err()
    );
}
