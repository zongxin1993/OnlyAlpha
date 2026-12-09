use super::*;

const RAW: &str = r#"2026-03-01T08:05:00.0209327Z {"stream":"btcusdt@fundingRate","generated":true,"data":{"symbol":"BTCUSDT","fundingTime":1772352000000,"fundingRate":"0.00012500","markPrice":"50000.01000000","rateType":"Regular"}}"#;

#[test]
fn funding_pair_uses_the_same_complete_original_and_distinct_simulation_time() {
    let observation = TardisFundingObservation::parse(RAW).unwrap();
    assert_eq!(observation.captured_at(), "2026-03-01T08:05:00.0209327Z");
    assert_eq!(observation.captured_at_nanos(), 1_772_352_300_020_932_700);
    assert_eq!(observation.funding_time_ms(), 1_772_352_000_000);
    assert_eq!(observation.rate(), "0.00012500");
    assert_eq!(observation.mark_price(), "50000.01000000");

    let instrument = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let visible = "2026-03-01T08:00:20Z".parse().unwrap();
    let source = observation
        .source_row(&instrument, "fixture-v1", visible)
        .unwrap();
    let mark = &source["facts"][0];
    let funding = &source["facts"][1];
    assert_eq!(source["raw"], RAW);
    assert_eq!(source["raw_sha256"], original_sha256(RAW.as_bytes()));
    assert_eq!(mark["ts_event"], "2026-03-01T08:00:00Z");
    assert_eq!(mark["ts_event"], funding["funding_time"]);
    assert_eq!(mark["value"]["value"], "50000.01000000");
    assert_eq!(funding["rate"], "0.00012500");
    assert_eq!(mark["ts_init"], "2026-03-01T08:00:20Z");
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
    assert_eq!(mark["source_sequence"], 29_539_200);
    assert_ne!(mark["fact_id"], funding["fact_id"]);
    assert_ne!(mark["source_record_hash"], source["raw_sha256"]);

    let revised = RAW.replace("0.00012500", "0.00013000");
    let changed = TardisFundingObservation::parse(&revised)
        .unwrap()
        .source_row(&instrument, "fixture-v1", visible)
        .unwrap();
    assert_ne!(changed["facts"][1]["rate"], funding["rate"]);
    assert_ne!(
        changed["facts"][1]["source_record_hash"],
        funding["source_record_hash"]
    );
    assert_ne!(changed["raw_sha256"], source["raw_sha256"]);
}

#[test]
fn rejects_malformed_evidence_and_does_not_round_a_funding_boundary() {
    for (from, to) in [
        ("0209327Z", "0209327001Z"),
        ("0209327Z", "Z"),
        ("08:05:00", "07:59:59"),
        ("btcusdt@fundingRate", "ethusdt@fundingRate"),
        (r#""generated":true"#, r#""generated":false"#),
        (r#""Regular""#, r#""Special""#),
        (r#""50000.01000000""#, r#""0.00000000""#),
        (r#""0.00012500""#, "0.00012500"),
    ] {
        let invalid = RAW.replace(from, to);
        assert!(
            TardisFundingObservation::parse(&invalid).is_err(),
            "{invalid}"
        );
    }
    let shifted = RAW.replace("1772352000000", "1772352000007");
    let observation = TardisFundingObservation::parse(&shifted).unwrap();
    assert_eq!(observation.funding_time_ms(), 1_772_352_000_007);
    assert!(
        observation
            .source_row(
                &"BTCUSDT-PERP.BINANCE".parse().unwrap(),
                "fixture-v1",
                "2026-03-01T08:00:20Z".parse().unwrap(),
            )
            .is_err()
    );
}
