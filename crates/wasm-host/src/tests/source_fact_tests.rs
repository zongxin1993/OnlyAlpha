use super::*;

const INSTRUMENT: &str = "BTCUSDT-PERP.BINANCE";
const SOURCE: &str = "BINANCE_USDM";

fn source_input(kind: wit::UsdmSourceKind, raw: &[u8]) -> UsdmSourceInput {
    UsdmSourceInput {
        instrument: INSTRUMENT.into(),
        data_version: "fixture-v2".into(),
        source_sequence: 7,
        received_at: "2026-09-01T08:00:01Z".into(),
        kind,
        raw: raw.to_vec(),
        raw_sha256: crate::sha256_hex(raw),
    }
}

fn row(input: &UsdmSourceInput, facts: Vec<Fact>) -> SourceCutRow {
    SourceCutRow {
        raw: input.raw.clone(),
        raw_sha256: input.raw_sha256.clone(),
        facts,
    }
}

fn verify(input: &UsdmSourceInput, row: &SourceCutRow) -> Result<()> {
    verify_usdm_row(input, row, SOURCE, 4096)
}

#[test]
fn mark_and_index_require_the_frozen_kind_value_timestamp_and_sequence() {
    let raw = br#"{"T":1000,"p":"60000.10","i":"60001.20"}"#;
    for (kind, price_kind, value, id) in [
        (
            wit::UsdmSourceKind::Mark,
            wit::PriceKind::Mark,
            "60000.10",
            "eabbdc452a48c4a0d1d0147c4e05d5ed936c8e52c152d77342beff2c57607720",
        ),
        (
            wit::UsdmSourceKind::Index,
            wit::PriceKind::Index,
            "60001.20",
            "c8d563473c9e73ec66d58b99b5062726ec8b075513e3d903181a5640323bcd7a",
        ),
    ] {
        let mut input = source_input(kind, raw);
        input.source_sequence = 2;
        input.data_version = "v1".into();
        input.received_at = "1970-01-01T00:00:02Z".into();
        let fact = wit::ReferencePrice {
            instrument: input.instrument.clone(),
            kind: price_kind,
            value: (value.into(), 2),
            event_at: "1970-01-01T00:00:01Z".into(),
            initialized_at: input.received_at.clone(),
            lineage: wit::FactLineage {
                fact_id: format!("BINANCE-USDM-REFERENCE_PRICE-{id}"),
                source: SOURCE.into(),
                source_sequence: "2".into(),
                data_version: "v1".into(),
                revision: "0".into(),
                evidence_id: None,
                source_sha256: None,
            },
        };
        verify(
            &input,
            &row(&input, vec![Fact::ReferencePrice(fact.clone())]),
        )
        .unwrap();
        for modify in [
            |f: &mut wit::ReferencePrice| f.kind = wit::PriceKind::Trade,
            |f: &mut wit::ReferencePrice| f.value.0 = "60000.20".into(),
            |f: &mut wit::ReferencePrice| f.value.1 = 3,
            |f: &mut wit::ReferencePrice| f.instrument = "ETHUSDT-PERP.BINANCE".into(),
            |f: &mut wit::ReferencePrice| f.event_at = "1970-01-01T00:00:00Z".into(),
            |f: &mut wit::ReferencePrice| f.event_at = "1970-01-01T00:00:01.000000+00:00".into(),
            |f: &mut wit::ReferencePrice| f.initialized_at = "1970-01-01T00:00:03Z".into(),
            |f: &mut wit::ReferencePrice| f.initialized_at = "1970-01-01T00:00:02+00:00".into(),
            |f: &mut wit::ReferencePrice| f.lineage.source_sequence = "1".into(),
            |f: &mut wit::ReferencePrice| f.lineage.data_version = "other".into(),
            |f: &mut wit::ReferencePrice| f.lineage.fact_id = "unverified-id".into(),
        ] {
            let mut wrong = fact.clone();
            modify(&mut wrong);
            assert!(verify(&input, &row(&input, vec![Fact::ReferencePrice(wrong)])).is_err());
        }
    }
}

#[test]
fn funding_pair_requires_both_original_facts_and_their_shared_source_evidence() {
    let original = br#"{"fundingRate":"0.0001","fundingTime":1788249600000,"markPrice":"60000.10","rateType":"REGULAR","symbol":"BTCUSDT"}"#;
    let input = source_input(wit::UsdmSourceKind::FundingPair, original);
    let source_hash = "d235a225d39fe9906f2c6ff2ca082e4699d4e09fd58f235d6a84be94dc3c7a75";
    let lineage = |fact_id: &str, revision: &str| wit::FactLineage {
        fact_id: fact_id.into(),
        revision: revision.into(),
        source: SOURCE.into(),
        source_sequence: "7".into(),
        data_version: "fixture-v2".into(),
        evidence_id: Some(format!("BINANCE-USDM-FUNDING-{source_hash}")),
        source_sha256: Some(source_hash.into()),
    };
    let mark = Fact::ReferencePrice(wit::ReferencePrice {
        instrument: INSTRUMENT.into(),
        kind: wit::PriceKind::Mark,
        value: ("60000.10".into(), 2),
        event_at: "2026-09-01T08:00:00Z".into(),
        initialized_at: input.received_at.clone(),
        lineage: lineage(
            "BINANCE-USDM-FUNDING_MARK-60b74aa2f0f9b17c17b996b352998f8ea39b86600e0c13c10f1364aa73c9627b",
            "1",
        ),
    });
    let funding = Fact::Funding(wit::FundingRate {
        instrument: INSTRUMENT.into(),
        funding_time: "2026-09-01T08:00:00Z".into(),
        initialized_at: input.received_at.clone(),
        rate: "0.0001".into(),
        lineage: lineage(
            "BINANCE-USDM-FUNDING_RATE-d895a6149eba08e576eec3f5d3b7bbb51bc04009e5504925beebcd08aae725b1",
            "0",
        ),
    });
    let valid = row(&input, vec![mark.clone(), funding.clone()]);
    verify(&input, &valid).unwrap();
    assert!(verify_usdm_row(&input, &valid, "BINANCE_SPOT", 4096).is_err());
    for facts in [
        vec![],
        vec![mark.clone()],
        vec![funding.clone()],
        vec![funding, mark.clone()],
        vec![mark.clone(), mark],
    ] {
        assert!(verify(&input, &row(&input, facts)).is_err());
    }
    let mut changed = source_input(wit::UsdmSourceKind::FundingPair,
        br#"{"fundingRate":"0.0002","fundingTime":1788249600000,"markPrice":"60000.10","rateType":"REGULAR","symbol":"BTCUSDT"}"#);
    assert!(verify(&changed, &row(&changed, valid.facts.clone())).is_err());
    changed.raw = br#"{"fundingRate":"0.0001","fundingRate":"0.0001","fundingTime":1788249600000,"markPrice":"60000.10","rateType":"REGULAR","symbol":"BTCUSDT"}"#.to_vec();
    changed.raw_sha256 = crate::sha256_hex(&changed.raw);
    assert!(verify(&changed, &row(&changed, valid.facts)).is_err());
}

fn fixture_wire_lineage(fact: &Value) -> wit::FactLineage {
    wit::FactLineage {
        fact_id: fact["fact_id"].as_str().unwrap().into(),
        source: fact["source"].as_str().unwrap().into(),
        source_sequence: fact["source_sequence"].to_string(),
        data_version: fact["data_version"].as_str().unwrap().into(),
        revision: fact["revision"].to_string(),
        evidence_id: fact["provider_evidence_id"].as_str().map(str::to_owned),
        source_sha256: fact["source_record_hash"].as_str().map(str::to_owned),
    }
}

fn fixture_rows() -> Value {
    serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-source-rows.json"
    ))
    .unwrap()
}

fn fixture_wire_facts(fixture: &Value) -> Vec<Fact> {
    let mut facts = Vec::new();
    for value in fixture.as_array().unwrap() {
        if value["kind"] == "MARK" {
            facts.push(Fact::ReferencePrice(wit::ReferencePrice {
                instrument: INSTRUMENT.into(),
                kind: wit::PriceKind::Mark,
                value: (value["value"]["value"].as_str().unwrap().into(), 2),
                event_at: value["ts_event"].as_str().unwrap().into(),
                initialized_at: value["ts_init"].as_str().unwrap().into(),
                lineage: fixture_wire_lineage(value),
            }));
        } else {
            facts.push(Fact::Funding(wit::FundingRate {
                instrument: INSTRUMENT.into(),
                funding_time: value["funding_time"].as_str().unwrap().into(),
                initialized_at: value["ts_init"].as_str().unwrap().into(),
                rate: value["rate"].as_str().unwrap().into(),
                lineage: fixture_wire_lineage(value),
            }));
        }
    }
    facts
}

#[test]
fn official_regular_funding_and_point_mark_pass_independent_host_verification() {
    let rows = fixture_rows();
    let contexts = [
        (wit::UsdmSourceKind::Mark, 1, "2026-09-01T07:58:00Z"),
        (wit::UsdmSourceKind::FundingPair, 7, "2026-09-01T08:00:01Z"),
    ];
    assert_eq!(rows.as_array().unwrap().len(), contexts.len());
    for (fixture, (kind, source_sequence, received_at)) in
        rows.as_array().unwrap().iter().zip(contexts)
    {
        let mut input = source_input(kind, fixture["raw"].as_str().unwrap().as_bytes());
        assert_eq!(input.raw_sha256, fixture["raw_sha256"]);
        input.source_sequence = source_sequence;
        input.received_at = received_at.into();
        let facts = fixture_wire_facts(&fixture["facts"]);
        verify(&input, &row(&input, facts))
            .expect("official Binance USD-M row must verify against its frozen original");
    }
}

#[test]
fn host_rechecks_funding_wire_variants_and_rejects_changed_lineage() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-funding-wire-cases.json"
    ))
    .unwrap();
    let rows = fixture_rows();
    let original = &rows[1];
    for case in cases.as_array().unwrap() {
        let raw = case["raw"].as_str().unwrap();
        let bytes = raw.as_bytes();
        let source: Value = serde_json::from_slice(bytes).unwrap();
        let input = source_input(wit::UsdmSourceKind::FundingPair, bytes);
        let source_hash = case["source_record_hash"].as_str().unwrap();
        let mut facts = original["facts"].clone();
        facts[1]["rate"] = source["fundingRate"].clone();
        // 用每个变体的真实内容摘要构造主张，独立触发费率类型、价格或标的校验。
        for fact in facts.as_array_mut().unwrap() {
            fact["source_record_hash"] = source_hash.into();
            fact["provider_evidence_id"] = format!("BINANCE-USDM-FUNDING-{source_hash}").into();
        }
        assert_eq!(
            verify(&input, &row(&input, fixture_wire_facts(&facts))).is_ok(),
            case["accept"].as_bool().unwrap(),
            "{raw}"
        );
    }

    let mut input = source_input(
        wit::UsdmSourceKind::FundingPair,
        original["raw"].as_str().unwrap().as_bytes(),
    );
    let mut facts = original["facts"].clone();
    facts[1]["provider_evidence_id"] = "wrong-original".into();
    assert!(verify(&input, &row(&input, fixture_wire_facts(&facts))).is_err());

    let facts = fixture_wire_facts(&original["facts"]);
    let valid = row(&input, facts.clone());
    input.data_version = "different-frozen-version".into();
    assert!(verify(&input, &valid).is_err());
    input.data_version = "fixture-v2".into();
    input.raw_sha256 = "0".repeat(64);
    assert!(verify(&input, &row(&input, facts)).is_err());
}
