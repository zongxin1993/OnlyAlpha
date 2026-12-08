use super::*;
use onlyalpha_domain::base::OnlyDomainModel;

fn fixture_rows() -> Value {
    decode_json(include_bytes!(
        "../../../../test-data/crypto-backtest/usdm-source-rows.json"
    ))
    .unwrap()
}

#[test]
fn official_regular_funding_and_point_mark_preserve_original_rows() {
    let rows = fixture_rows();
    let instrument_id = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let contexts = [
        (
            Some(OnlyReferencePriceKind::Mark),
            1,
            "2026-09-01T07:58:00Z",
        ),
        (None, 7, "2026-09-01T08:00:01Z"),
    ];
    assert_eq!(rows.as_array().unwrap().len(), contexts.len());
    for (row, (kind, source_sequence, received_at)) in rows.as_array().unwrap().iter().zip(contexts)
    {
        let context = Context {
            instrument_id: &instrument_id,
            data_version: "fixture-v2",
            source_sequence,
            received_at: received_at.parse().unwrap(),
        };
        let actual = source_cut_row(row["raw"].as_str().unwrap().as_bytes(), kind, &context)
            .expect("official Binance USD-M row must be accepted");
        assert_eq!(&actual, row);
    }
}

#[test]
fn ordinary_funding_spellings_and_zero_preserve_fact_ids_and_exact_source_hashes() {
    let cases = decode_json(include_bytes!(
        "../../../../test-data/crypto-backtest/usdm-funding-wire-cases.json"
    ))
    .unwrap();
    let expected = fixture_rows()[1]["facts"].clone();
    let instrument_id = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let context = Context {
        instrument_id: &instrument_id,
        data_version: "fixture-v2",
        source_sequence: 7,
        received_at: "2026-09-01T08:00:01Z".parse().unwrap(),
    };
    for case in cases.as_array().unwrap() {
        let raw = case["raw"].as_str().unwrap();
        let record = decode_json(raw.as_bytes()).unwrap();
        let result = funding_boundary(&record, &context);
        if case["accept"] == false {
            assert!(result.is_err(), "{raw}");
            continue;
        }
        let (mark, funding) = result.unwrap();
        let source_hash = case["source_record_hash"].as_str().unwrap();
        let mut facts = expected.clone();
        facts[1]["rate"] = record["fundingRate"].clone();
        for fact in facts.as_array_mut().unwrap() {
            fact["source_record_hash"] = source_hash.into();
            fact["provider_evidence_id"] = format!("BINANCE-USDM-FUNDING-{source_hash}").into();
        }
        assert_eq!(mark.to_record(), facts[0], "{raw}");
        assert_eq!(funding.to_record(), facts[1], "{raw}");
    }
    let empty_version = Context {
        data_version: "",
        ..context
    };
    let original = fixture_rows();
    assert!(
        source_cut_row(
            original[1]["raw"].as_str().unwrap().as_bytes(),
            None,
            &empty_version,
        )
        .is_err()
    );
}
