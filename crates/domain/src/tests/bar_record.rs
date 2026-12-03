use super::*;
use onlyalpha_json::Number;

const FACTS: &str = include_str!("../../../../test-data/domain/fact-records-v1.jsonl");
fn fixture(id: &str) -> Value {
    FACTS
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|case| case["id"] == id)
        .expect("Bar fact fixture")["record"]
        .clone()
}

#[test]
fn bar_fixture_round_trips_exactly() {
    let record = fixture("bar");
    assert_eq!(OnlyBar::from_record(&record).unwrap().to_record(), record);
}

#[test]
fn bar_records_preserve_five_formation_versions_and_optional_values() {
    let mut record = fixture("bar");
    record["bar_type"]["instrument_id"]["symbol"]["value"] = json!("  沪市🌕  ");
    record["trade_count"] = Value::Number("18446744073709551616".parse::<Number>().unwrap());
    record["quote_volume"] = json!({"schema_version": 1, "value": "1.250", "precision": 3});
    record["open_interest"] = json!({"schema_version": 1, "value": "2.00", "precision": 2});
    record["turnover"] = json!({
        "schema_version": 1, "amount": "3.00",
        "currency": {"schema_version": 1, "code": " usd ", "precision": 2, "currency_type": "FIAT"}
    });

    for formation in [
        record["bar_type"]["semantic"]["formation"].clone(),
        json!({"schema_version":1,"kind":"CALENDAR_PERIOD","unit":"WEEK","count":2,"alignment":"UTC"}),
        json!({"schema_version":1,"kind":"TICK_COUNT","count":100}),
        json!({"schema_version":2,"kind":"VOLUME","quantity":"2.5"}),
        json!({"schema_version":2,"kind":"VALUE","value":"3.5"}),
    ] {
        record["bar_type"]["semantic"]["formation"] = formation.clone();
        let bar = OnlyBar::from_record(&record).unwrap();
        let normalized = bar.to_record();
        assert_eq!(normalized["bar_type"]["semantic"]["formation"], formation);
        assert_eq!(
            normalized["bar_type"]["instrument_id"]["symbol"]["value"],
            "沪市🌕"
        );
        assert_eq!(normalized["turnover"]["currency"]["code"], "USD");
        assert_eq!(normalized["turnover"]["amount"], "3.00");
        assert_eq!(normalized["quote_volume"], record["quote_volume"]);
        assert_eq!(normalized["open_interest"], record["open_interest"]);
        assert_eq!(normalized["trade_count"], record["trade_count"]);
        assert_eq!(OnlyBar::from_record(&normalized).unwrap(), bar);

        record["bar_type"]["semantic"]["formation"]["schema_version"] = json!(9);
        assert!(OnlyBar::from_record(&record).is_err());
    }
}

#[test]
fn bar_record_rejects_invalid_fields_and_invalid_domain_values() {
    let mut missing = fixture("bar");
    missing.as_object_mut().unwrap().remove("trade_count");
    let mut malformed = vec![missing];
    for (member, value) in [
        ("schema_version", json!(2)),
        ("extra", Value::Null),
        (
            "open_interest",
            json!({"schema_version":1,"value":"2","precision":0,"extra":0}),
        ),
        (
            "turnover",
            json!({"schema_version":1,"amount":1,"currency":null}),
        ),
        (
            "quote_volume",
            json!({"schema_version":1,"value":10,"precision":0}),
        ),
    ] {
        let mut bar = fixture("bar");
        bar[member] = value;
        malformed.push(bar);
    }
    for bar in malformed {
        assert!(OnlyBar::from_record(&bar).is_err());
    }
    for literal in ["0.0", "0e0"] {
        let mut record = fixture("bar");
        record["revision"] = Value::Number(literal.parse().unwrap());
        assert_eq!(
            OnlyBar::from_record(&record),
            Err(OnlyDomainError::Serialization(
                "integer field required".into()
            ))
        );
    }
    for (fixture_id, diagnostic) in [
        ("bar_high", "bar high is below another OHLC value"),
        (
            "bar_adjustment",
            "bar adjustment does not match Bar semantic",
        ),
    ] {
        assert_eq!(
            OnlyBar::from_record(&fixture(fixture_id)),
            Err(OnlyDomainError::Serialization(diagnostic.into()))
        );
    }
}

#[test]
fn extreme_decimal_exponents_return_the_domain_range_error() {
    let mut record = fixture("bar");
    for literal in ["1E+9223372036854775807", "1E-9223372036854775807"] {
        record["volume"]["value"] = json!(literal);
        assert_eq!(
            OnlyBar::from_record(&record),
            Err(OnlyDomainError::Serialization(
                "decimal result outside the canonical range".into()
            )),
            "{literal}"
        );
    }
    let largest_exponent = "1E+999999999999999999";
    record["volume"]["value"] = json!(largest_exponent);
    let bar = OnlyBar::from_record(&record).unwrap();
    let normalized = bar.to_record();
    assert_eq!(normalized["volume"]["value"], largest_exponent);
    assert_eq!(OnlyBar::from_record(&normalized).unwrap(), bar);
}
