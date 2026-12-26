use super::*;
use onlyalpha_json::Number;
use serde_json::__private157::NumberTestingExt as _;

const FIXTURES: &str = include_str!("../../../../test-data/event/records-v2.jsonl");
fn fixture(name: &str) -> Value {
    FIXTURES
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|case| case["name"] == name)
        .expect("Event record fixture")["record"]
        .clone()
}

#[test]
fn all_independent_event_records_round_trip() {
    for line in FIXTURES.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let record = &row["record"];
        assert_eq!(OnlyEvent::from_record(record).unwrap().to_record(), *record);
    }
}

#[test]
fn record_keeps_marker_objects_literal() {
    for marker in [
        "$serde_json::private::Number",
        "$serde_json::private::RawValue",
    ] {
        let literal = json!({marker: "1"});
        let mut record = fixture("payload-5");
        record["payload"]["value"] = literal.clone();
        let event = OnlyEvent::from_record(&record).unwrap();
        assert_eq!(event.payload(), &OnlyEventPayload::Mapping(literal));
        assert_eq!(event.to_record(), record);

        record["payload"]["kind"] = json!("scalar");
        assert!(OnlyEvent::from_record(&record).is_err());
    }
}

#[test]
fn record_checks_structure_and_event_and_bar_relations() {
    let original = fixture("payload-5");
    let mut missing = original.clone();
    missing.as_object_mut().unwrap().remove("correlation_id");
    let mut malformed = vec![missing];
    for (field, value) in [
        ("schema_version", json!(1)),
        ("extra", Value::Null),
        ("metadata", json!({"n":1})),
        ("payload", json!({"kind":"mapping","value":true})),
        ("payload", json!({"kind":"scalar","value":null,"extra":0})),
        ("sequence", json!(-1)),
    ] {
        let mut record = original.clone();
        record[field] = value;
        malformed.push(record);
    }
    for record in malformed {
        assert!(OnlyEvent::from_record(&record).is_err());
    }
    for fake_integer in ["1.0", "1e0"] {
        let mut input = original.clone();
        input["sequence"] = Value::Number(fake_integer.parse().unwrap());
        assert!(
            matches!(OnlyEvent::from_record(&input), Err(OnlyEventError::Record(message)) if message.contains("expected integer"))
        );
    }
    let mut conflicting_time = original.clone();
    conflicting_time["ts_event"] = json!("1969-12-31T23:59:59.999998Z");
    assert!(
        matches!(OnlyEvent::from_record(&conflicting_time), Err(OnlyEventError::Record(message)) if message.contains("conflicting Event timestamp"))
    );

    let mut earlier = original;
    earlier["ts_init_ns"] = json!(-1000);
    earlier["ts_init"] = json!("1969-12-31T23:59:59.999999Z");
    assert!(
        matches!(OnlyEvent::from_record(&earlier), Err(OnlyEventError::Record(message)) if message.contains("invalid Event scope or timestamps"))
    );

    let mut bar = fixture("domain-bar");
    bar["payload"]["value"]["high"]["value"] = json!("9.50");
    assert!(
        matches!(OnlyEvent::from_record(&bar), Err(OnlyEventError::Record(message)) if message.contains("bar high is below another OHLC value"))
    );
    bar["payload"]["value"]
        .as_object_mut()
        .unwrap()
        .remove("low");
    assert!(OnlyEvent::from_record(&bar).is_err());
}

#[test]
fn mapping_payload_preserves_exact_numeric_values() {
    let mut record = fixture("payload-5");
    let amount = "123456789012345678901234567890.123456789";
    record["payload"]["value"]["nested"][2]["amount"] =
        Value::Number(Number::from_string_unchecked(amount.into()));
    let event = OnlyEvent::from_record(&record).unwrap();
    assert_eq!(event.to_record(), record);
}
