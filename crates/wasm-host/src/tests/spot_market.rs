use super::*;

// Controlled clock and simulated trading pair. No exchange or installation is consulted.
fn evidence(bytes: &[u8]) -> wit::SpotSymbolEvidence {
    let original_sha256 = sha256_hex(bytes);
    wit::SpotSymbolEvidence {
        exchange_info: bytes.into(),
        source_ref: format!("exchangeInfo#{original_sha256}"),
        original_sha256,
        captured_at: "2025-01-01T00:00:00.000123Z".into(),
    }
}

fn sealed(input: &wit::SpotSymbolEvidence) -> wit::SpotRuleSnapshot {
    let raw = onlyalpha_json::parse_record(&input.exchange_info, 2048).unwrap();
    let symbol = &raw["symbols"][0];
    let symbol_json = onlyalpha_json::compact_bytes(symbol);
    let symbol_sha256 = sha256_hex(&symbol_json);
    let at = OnlyTimestamp::from_datetime(input.captured_at.parse().unwrap());
    let fingerprint = digest(&json!({
        "schema_version":1, "kind":"BINANCE_SPOT_RULE_SNAPSHOT","captured_at":at.to_record(),
        "source_ref":input.source_ref,"source_digest":symbol_sha256,"raw_symbol":symbol,
    }));
    wit::SpotRuleSnapshot {
        captured_at: input.captured_at.clone(),
        source_ref: input.source_ref.clone(),
        symbol_json,
        symbol_sha256,
        fingerprint,
    }
}

#[test]
fn snapshot_preserves_original_symbol_time_and_source_even_if_resealed() {
    let input = evidence(br#"{ "symbols": [{"symbol":"AAAUSD", "baseCommissionPrecision":8}] }"#);
    let snapshot = sealed(&input);
    let actual = snapshot_record(&input, &snapshot).unwrap();
    assert_eq!(actual["fingerprint"], snapshot.fingerprint);
    assert_eq!(actual["source_digest"], snapshot.symbol_sha256);
    assert_ne!(actual["source_digest"], input.original_sha256);
    assert_eq!(actual["raw_symbol"]["symbol"], "AAAUSD");
    let mut changed = input.clone();
    changed.captured_at = "2025-01-01T00:00:00.000124Z".into();
    assert!(snapshot_record(&input, &sealed(&changed)).is_err());
    changed.captured_at = "2025-01-01T00:00:00.000123001Z".into();
    assert!(snapshot_record(&changed, &snapshot).is_err());
    let mut changed = input.clone();
    changed.source_ref = format!("other#{}", input.original_sha256);
    assert!(snapshot_record(&input, &sealed(&changed)).is_err());
    let mut changed = input.clone();
    changed.exchange_info =
        br#"{"symbols":[{"symbol":"AAAUSD","baseCommissionPrecision":4}]}"#.to_vec();
    assert!(snapshot_record(&input, &sealed(&changed)).is_err());
    assert!(snapshot_record(&changed, &sealed(&changed)).is_err());
    let mut changed = input.clone();
    changed.source_ref = format!("exchangeInfo#{}", "0".repeat(64));
    assert!(snapshot_record(&changed, &sealed(&changed)).is_err());
    let mut invalid = snapshot.clone();
    invalid.fingerprint = "0".repeat(64);
    assert!(snapshot_record(&input, &invalid).is_err());
}

#[test]
fn snapshot_rejects_ambiguous_exchange_info_even_with_matching_original_digest() {
    let raw = evidence(br#"{"symbols":[{"symbol":"AAAUSD","baseCommissionPrecision":8}]}"#);
    for bytes in [
        &br#"{"symbols":[{"symbol":"OTHER","symbol":"AAAUSD","baseCommissionPrecision":8}]}"#[..],
        br#"{"symbols":[{"symbol":"AAAUSD","baseCommissionPrecision":8},{}]}"#,
        br#"{"symbols":[]}"#,
    ] {
        let input = evidence(bytes);
        let mut candidate = raw.clone();
        candidate.source_ref = input.source_ref.clone();
        assert!(snapshot_record(&input, &sealed(&candidate)).is_err());
    }
}

#[test]
fn frozen_budget_requires_all_fields_without_defaults_or_extensions() {
    let budget = ResourceBudget {
        max_fuel_per_call: 48_000_000,
        ..ResourceBudget::default()
    };
    let record = budget.to_record();
    assert_eq!(ResourceBudget::from_record(&record).unwrap(), budget);
    for field in record.as_object().unwrap().keys() {
        let mut changed = record.clone();
        changed.as_object_mut().unwrap().remove(field);
        assert!(ResourceBudget::from_record(&changed).is_err());
    }
    let mut changed = record.clone();
    changed["max_output_items"] = json!(0);
    assert!(ResourceBudget::from_record(&changed).is_err());
    let mut changed = record;
    changed["extra"] = json!(true);
    assert!(ResourceBudget::from_record(&changed).is_err());
}

#[test]
fn model_uses_exact_notional_and_original_quantity_precision() {
    let size = ("0.01000".to_owned(), 5);
    let price = ("100.020000".to_owned(), 6);
    let (notional, basis) = fee::basis_for(&price, &size, "USD").unwrap();
    assert_eq!(notional, "1.00020000000");
    assert_eq!(
        basis,
        json!({
            "notional":"1.0002","quantity":"0.01000","currency":"USD","contracts":null
        })
    );
    assert!(fee::basis_for(&("1E+999999".into(), 0), &size, "USD").is_err());
}

#[test]
fn baseline_quote_preserves_invalid_code_but_not_other_wit_error_kinds() {
    use wit::ErrorKind;

    for code in ["SPOT_SIMULATION_NOTIONAL", "SPOT_SIMULATION_MIN_NOTIONAL"] {
        for kind in [
            ErrorKind::Invalid,
            ErrorKind::Unsupported,
            ErrorKind::Unavailable,
            ErrorKind::NotFound,
            ErrorKind::Conflict,
            ErrorKind::ResourceLimit,
        ] {
            let original = wit::MarketError {
                kind,
                code: code.into(),
            };
            let failure = baseline_quote_error(original.clone());
            match &failure {
                BacktestFinishError::InvalidBaselineQuote { code: actual, .. } => {
                    assert_eq!(kind, ErrorKind::Invalid);
                    assert_eq!(actual, code);
                }
                BacktestFinishError::Execution(_) => assert_ne!(kind, ErrorKind::Invalid),
            }
            assert_eq!(
                failure.into_error(),
                Error(crate::market_provider::guest_error(original).to_string())
            );
        }
    }
}
