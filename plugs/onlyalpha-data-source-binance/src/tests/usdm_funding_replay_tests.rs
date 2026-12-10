use super::*;
use onlyalpha_domain::market_source::OnlyMarketSourceCut;

const EARLY_MS: i64 = 1_796_112_000_000;
const LATE_MS: i64 = 1_796_140_800_007;
const LATE_SLOT_NS: u64 = 1_796_140_800_000_000_000;
const LATE_EXACT_NS: u64 = 1_796_140_800_007_000_000;
const LATE_VISIBLE_NS: u64 = 1_796_141_100_035_576_001;
const EARLY_ROW: &str = r#"{"symbol":"BTCUSDT","fundingTime":1796112000000,"fundingRate":"0.00009480","markPrice":"60669.90000000","rateType":"Regular"}"#;
const LATE_ROW: &str = r#"{ "symbol": "BTCUSDT", "fundingTime": 1796140800007, "fundingRate": "0.00008935", "markPrice": "60998.32397826", "rateType": "Regular" }"#;

fn open(page: &str) -> Result<OfficialFundingHistory<'_>> {
    OfficialFundingHistory::open(
        page.as_bytes(),
        &original_sha256(page.as_bytes()),
        "BTCUSDT",
    )
}

fn timing_record() -> Value {
    json!({
        "version": 1, "kind": "CONTROLLED_REPLAY", "rule_version": "controlled-v1",
        "slot_ns": LATE_SLOT_NS, "exact_ns": LATE_EXACT_NS,
        "cutoff_ns": LATE_SLOT_NS + 4_000_000, "observed_ns": LATE_VISIBLE_NS,
        "before": [], "after": []
    })
}

#[test]
fn verified_official_page_preserves_the_original_row_and_independent_pin() {
    let page = format!("[ {EARLY_ROW}, {LATE_ROW} ]");
    let pin = original_sha256(page.as_bytes());
    let history = OfficialFundingHistory::open(page.as_bytes(), &pin, "BTCUSDT").unwrap();
    let instrument = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let timing = FundingTiming::from_record(&timing_record()).unwrap();
    let row = history
        .controlled_source_row(&instrument, "fixture-v1", &timing)
        .unwrap();
    let raw_sha256 = original_sha256(LATE_ROW.as_bytes());
    let reference = format!("BINANCE_USDM_OFFICIAL_FUNDING_ROW_V1\x1f{pin}\x1f1\x1f{raw_sha256}");
    let record_hash = original_sha256(reference.as_bytes());
    assert_eq!(row["raw"], LATE_ROW);
    assert_eq!(row["raw_sha256"], raw_sha256);
    assert_eq!(row["facts"][0]["source_record_hash"], record_hash);
    assert_eq!(
        row["facts"][0]["provider_evidence_id"],
        row["facts"][1]["provider_evidence_id"]
    );
    assert!(matches!(
        OfficialFundingHistory::open(page.as_bytes(), &"0".repeat(64), "BTCUSDT"),
        Err(Error::Evidence)
    ));
    for (before, after) in [
        ("1796140800007", "1796140800000"),
        ("0.00008935", "0.00008936"),
        ("60998.32397826", "60998.32397827"),
    ] {
        let changed = page.replace(before, after);
        assert!(matches!(
            OfficialFundingHistory::open(changed.as_bytes(), &pin, "BTCUSDT"),
            Err(Error::Evidence)
        ));
    }
}

#[test]
fn minute_controlled_facts_use_one_official_row_and_the_explicit_clock() {
    let page = format!("[{EARLY_ROW},{LATE_ROW}]");
    let history = open(&page).unwrap();
    let instrument = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let visible = "2026-12-01T08:00:20Z".parse().unwrap();
    let row = history
        .source_row(&instrument, "fixture-v1", EARLY_MS, visible)
        .unwrap();
    let mark = &row["facts"][0];
    let funding = &row["facts"][1];
    assert_eq!(row["raw"], EARLY_ROW);
    assert_eq!(row["raw_sha256"], original_sha256(EARLY_ROW.as_bytes()));
    assert_eq!(mark["ts_event"], "2026-12-01T08:00:00Z");
    assert_eq!(mark["ts_event"], funding["funding_time"]);
    assert_eq!(mark["value"]["value"], "60669.90000000");
    assert_eq!(funding["rate"], "0.00009480");
    assert_eq!(mark["ts_init"], "2026-12-01T08:00:20Z");
    for field in [
        "source",
        "source_sequence",
        "data_version",
        "provider_evidence_id",
        "source_record_hash",
        "ts_init",
    ] {
        assert_eq!(mark[field], funding[field], "{field}");
    }
    assert_eq!(mark["source"], SOURCE);
    assert_eq!(mark["source_sequence"], EARLY_MS / MINUTE_MS);
    assert_ne!(mark["fact_id"], funding["fact_id"]);
    assert!(matches!(
        history.source_row(&instrument, "fixture-v1", LATE_MS, visible),
        Err(Error::Range)
    ));
    assert!(matches!(
        history.source_row(&instrument, "fixture-v1", LATE_MS - 7, visible),
        Err(Error::Evidence)
    ));
    assert!(matches!(
        history.source_row(
            &instrument,
            "fixture-v1",
            EARLY_MS,
            "2026-12-01T07:59:59.999999Z".parse().unwrap()
        ),
        Err(Error::Order)
    ));
    assert!(matches!(
        history.source_row(
            &"ETHUSDT-PERP.BINANCE".parse().unwrap(),
            "fixture-v1",
            EARLY_MS,
            visible
        ),
        Err(Error::Shape)
    ));
}

#[test]
fn verified_funding_page_rejects_invalid_rows_and_unknown_shape_even_with_a_matching_pin() {
    for (before, after) in [
        ("BTCUSDT", "ETHUSDT"),
        (r#""Regular""#, r#""Special""#),
        (r#""60998.32397826""#, r#""0.00000000""#),
        (r#""60998.32397826""#, "null"),
        (r#""0.00008935""#, "0.00008935"),
        ("1796140800007", "-1"),
    ] {
        let page = format!("[{}]", LATE_ROW.replace(before, after));
        assert!(open(&page).is_err(), "{page}");
    }
    let missing_mark = LATE_ROW.replace(r#" "markPrice": "60998.32397826","#, "");
    assert!(matches!(
        open(&format!("[{missing_mark}]")),
        Err(Error::Shape)
    ));
    assert!(matches!(
        open(&format!(r#"{{"data":[{LATE_ROW}]}}"#)),
        Err(Error::Shape)
    ));
    for page in [
        format!("[{LATE_ROW},{EARLY_ROW}]"),
        format!("[{LATE_ROW},{LATE_ROW}]"),
    ] {
        assert!(matches!(open(&page), Err(Error::Order)));
    }
}

#[test]
fn precise_controlled_clock_retains_nanoseconds_and_pairs_each_observation_independently() {
    let page = format!("[{LATE_ROW}]");
    let history = open(&page).unwrap();
    let instrument = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let timing = timing_record();
    let retained = history
        .controlled_source_row(
            &instrument,
            "controlled-v1",
            &FundingTiming::from_record(&timing).unwrap(),
        )
        .unwrap();
    assert_eq!(retained["funding_timing"], timing);
    assert_eq!(
        retained["facts"][0]["ts_event"],
        "2026-12-01T16:00:00.007000Z"
    );
    assert_eq!(
        retained["facts"][1]["funding_time"],
        retained["facts"][0]["ts_event"]
    );
    for fact in retained["facts"].as_array().unwrap() {
        assert_eq!(fact["ts_init"], "2026-12-01T16:05:00.035577Z");
    }
    let mut repeated = timing.clone();
    repeated["observed_ns"] = json!(LATE_VISIBLE_NS + 1);
    let repeated = history
        .controlled_source_row(
            &instrument,
            "controlled-v1",
            &FundingTiming::from_record(&repeated).unwrap(),
        )
        .unwrap();
    assert_eq!(retained["raw_sha256"], repeated["raw_sha256"]);
    for (first, second) in retained["facts"]
        .as_array()
        .unwrap()
        .iter()
        .zip(repeated["facts"].as_array().unwrap())
    {
        assert_ne!(first["fact_id"], second["fact_id"]);
        assert_ne!(
            first["provider_evidence_id"],
            second["provider_evidence_id"]
        );
        for field in ["ts_init", "source_sequence", "source_record_hash"] {
            assert_eq!(first[field], second[field]);
        }
    }
    let rows = json!([retained, repeated]);
    let bytes = serde_json::to_vec(&rows).unwrap();
    let cut = OnlyMarketSourceCut::read(&bytes, &original_sha256(&bytes)).unwrap();
    assert!(cut.contains_same_row(&rows[0]["facts"][0], &rows[0]["facts"][1]));
    assert!(cut.contains_same_row(&rows[1]["facts"][0], &rows[1]["facts"][1]));
    assert!(!cut.contains_same_row(&rows[0]["facts"][0], &rows[1]["facts"][1]));

    let mut wrong_exact = timing.clone();
    wrong_exact["exact_ns"] = json!(LATE_EXACT_NS + 1_000_000);
    assert!(matches!(
        history.controlled_source_row(
            &instrument,
            "controlled-v1",
            &FundingTiming::from_record(&wrong_exact).unwrap()
        ),
        Err(Error::Evidence)
    ));
    let mut off_grid = timing;
    off_grid["slot_ns"] = json!(LATE_SLOT_NS + 1_000_000_000);
    assert!(matches!(
        history.controlled_source_row(
            &instrument,
            "controlled-v1",
            &FundingTiming::from_record(&off_grid).unwrap()
        ),
        Err(Error::Range)
    ));
}
