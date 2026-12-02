use super::bar_json::{BAR_LIMITS, check_numeric_budget, read_with_limits};
use super::*;
use onlyalpha_json::{JsonError, JsonLimits, Number};

const FACTS: &str = include_str!("../../../../test-data/domain/fact-records-v1.jsonl");
const CANONICAL: &str = concat!(
    r#"{"adjustment_type":"RAW","bar_end":"2025-01-06T01:31:00Z","bar_start":"2025-01-06T01:30:00Z","bar_type":{"#,
    r#""instrument_id":{"schema_version":1,"symbol":{"schema_version":1,"value":"A"},"venue":{"schema_version":1,"value":"X"}},"#,
    r#""schema_version":2,"semantic":{"adjustment_policy":"RAW","formation":{"alignment":"SESSION_START","kind":"FIXED_DURATION","schema_version":1,"stride_minutes":1,"window_minutes":1},"price_type":"LAST","schema_version":3}},"#,
    r#""close":{"precision":2,"schema_version":1,"value":"10.50"},"high":{"precision":2,"schema_version":1,"value":"11.00"},"is_closed":true,"#,
    r#""low":{"precision":2,"schema_version":1,"value":"9.00"},"open":{"precision":2,"schema_version":1,"value":"10.00"},"#,
    r#""open_interest":null,"quote_volume":null,"revision":0,"schema_version":1,"session_type":"REGULAR","trade_count":10,"#,
    r#""trading_day":"2025-01-06","ts_event":"2025-01-06T01:31:00Z","ts_init":"2025-01-06T01:31:01Z","#,
    r#""turnover":null,"volume":{"precision":0,"schema_version":1,"value":"100"}}"#,
);

fn fixture(id: &str) -> Value {
    FACTS
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|case| case["id"] == id)
        .expect("Bar fact fixture")["record"]
        .clone()
}

fn resource_limit() -> OnlyDomainError {
    OnlyDomainError::Serialization("JSON_RESOURCE_LIMIT".into())
}

#[test]
fn existing_bar_v1_writes_the_same_compact_bytes() {
    let case = FACTS
        .lines()
        .find(|line| line.starts_with(r#"{"id":"bar","#))
        .unwrap();
    let input = case
        .split_once(r#""record":"#)
        .unwrap()
        .1
        .strip_suffix('}')
        .unwrap();
    let bar = OnlyBar::from_json(&format!(" \n {input} \n")).unwrap();
    assert_eq!(bar, OnlyBar::from_record(&fixture("bar")).unwrap());
    assert_eq!(bar.to_json().unwrap(), CANONICAL);
    assert_eq!(OnlyBar::from_json(CANONICAL).unwrap(), bar);
}

#[test]
fn bar_wire_records_preserve_five_formation_versions_and_optional_values() {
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
        let bar = OnlyBar::from_json(&record.to_string()).unwrap();
        let bytes = bar.to_json().unwrap();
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
        assert!(bytes.contains(r#""trade_count":18446744073709551616"#));
        assert_eq!(OnlyBar::from_json(&bytes).unwrap(), bar);

        record["bar_type"]["semantic"]["formation"]["schema_version"] = json!(9);
        assert!(OnlyBar::from_json(&record.to_string()).is_err());
    }
}

#[test]
fn bar_json_rejects_ambiguous_structure_and_invalid_domain_values() {
    for duplicate in [
        CANONICAL.replacen(r#""revision":0"#, r#""revisi\u006fn":1,"revision":0"#, 1),
        CANONICAL.replacen(r#""precision":2"#, r#""precision":2,"precision":3"#, 1),
    ] {
        assert_eq!(
            OnlyBar::from_json(&duplicate),
            Err(OnlyDomainError::Serialization("JSON_DUPLICATE_KEY".into()))
        );
    }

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
        assert_eq!(
            OnlyBar::from_json(&bar.to_string()),
            Err(OnlyDomainError::Serialization(
                "JSON_SCHEMA_VIOLATION".into()
            ))
        );
    }
    for literal in ["0.0", "0e0"] {
        let input = CANONICAL.replace(r#""revision":0"#, &format!(r#""revision":{literal}"#));
        assert_eq!(
            OnlyBar::from_json(&input),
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
            OnlyBar::from_json(&fixture(fixture_id).to_string()),
            Err(OnlyDomainError::Serialization(diagnostic.into()))
        );
    }
}

#[test]
fn read_budget_also_covers_canonical_output_after_normalization() {
    let input = CANONICAL.replace("01:31:01Z", "01:31:01.1Z");
    let expected = CANONICAL.replace("01:31:01Z", "01:31:01.100000Z");
    let mut limits = JsonLimits {
        max_input_bytes: input.len(),
        max_output_bytes: input.len(),
        ..BAR_LIMITS
    };
    assert_eq!(read_with_limits(&input, &limits), Err(resource_limit()));
    limits.max_output_bytes = expected.len();
    let bar = read_with_limits(&input, &limits).unwrap();
    assert_eq!(bar.to_json().unwrap(), expected);
    assert_eq!(bar.to_record_with_limits(&limits).unwrap(), bar.to_record());
    limits.max_depth = 1;
    assert_eq!(bar.to_record_with_limits(&limits), Err(resource_limit()));
    limits.max_depth = BAR_LIMITS.max_depth;
    limits.max_object_members = 19;
    assert_eq!(bar.to_record_with_limits(&limits), Err(resource_limit()));
}

#[test]
fn numeric_preflight_rejects_large_integers_and_optional_decimal_coefficients() {
    let limits = JsonLimits {
        max_output_bytes: 64,
        ..BAR_LIMITS
    };
    let base = fixture("bar");
    let large = "7".repeat(96);
    let quantity = json!({"schema_version":1,"value":large,"precision":0});
    for (field, value) in [
        ("quote_volume", quantity.clone()),
        ("open_interest", quantity),
        (
            "turnover",
            json!({"schema_version":1,"amount":large,
            "currency":{"schema_version":1,"code":"USD","precision":0,"currency_type":"FIAT"}}),
        ),
        ("revision", Value::Number(large.parse().unwrap())),
        ("trade_count", Value::Number(large.parse().unwrap())),
    ] {
        let mut record = base.clone();
        record[field] = value;
        let bar = OnlyBar::from_record(&record).unwrap();
        assert_eq!(
            check_numeric_budget(&bar, &limits),
            Err(JsonError::ResourceLimit),
            "{field}"
        );
        assert_eq!(bar.to_record_with_limits(&limits), Err(resource_limit()));
        assert!(bar.to_record_with_limits(&BAR_LIMITS).is_ok());
    }
    for formation in [
        json!({"schema_version":2,"kind":"VOLUME","quantity":large}),
        json!({"schema_version":2,"kind":"VALUE","value":large}),
        json!({"schema_version":1,"kind":"TICK_COUNT","count":Value::Number(large.parse().unwrap())}),
    ] {
        let mut record = base.clone();
        record["bar_type"]["semantic"]["formation"] = formation;
        let bar = OnlyBar::from_record(&record).unwrap();
        let number_cap = JsonLimits {
            max_number_bytes: 32,
            ..limits.clone()
        };
        assert_eq!(
            check_numeric_budget(&bar, &number_cap),
            Err(JsonError::ResourceLimit)
        );
    }

    let mut record = base;
    let medium = json!({"schema_version":1,"value":"7".repeat(32),"precision":0});
    record["quote_volume"] = medium.clone();
    assert!(check_numeric_budget(&OnlyBar::from_record(&record).unwrap(), &limits).is_ok());
    record["open_interest"] = medium;
    let bar = OnlyBar::from_record(&record).unwrap();
    assert_eq!(
        check_numeric_budget(&bar, &limits),
        Err(JsonError::ResourceLimit)
    );
}

#[test]
fn extreme_decimal_exponents_return_the_domain_range_error() {
    let mut record = fixture("bar");
    for literal in ["1E+9223372036854775807", "1E-9223372036854775807"] {
        record["volume"]["value"] = json!(literal);
        assert_eq!(
            OnlyBar::from_json(&record.to_string()),
            Err(OnlyDomainError::Serialization(
                "decimal result outside the canonical range".into()
            )),
            "{literal}"
        );
    }
    let largest_exponent = "1E+999999999999999999";
    record["volume"]["value"] = json!(largest_exponent);
    let bar = OnlyBar::from_json(&record.to_string()).unwrap();
    let bytes = bar.to_json().unwrap();
    assert!(bytes.contains(largest_exponent));
    assert_eq!(OnlyBar::from_json(&bytes).unwrap(), bar);
}
