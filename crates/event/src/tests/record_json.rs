use super::wire::{EVENT_LIMITS, payload_limits, read, write};
use super::*;
use onlyalpha_json::{JsonError, JsonLimits, Number, check_encoding_limits};

const FIXTURES: &str = include_str!("../../../../test-data/event/records-v2.jsonl");
const CANONICAL: &str = concat!(
    r#"{"causation_id":"00000000-0000-0000-0000-000000000065","cluster_id":null,"correlation_id":"00000000-0000-0000-0000-000000000064","#,
    r#""engine_id":"engine","event_id":"00000000-0000-0000-0000-000000000005","event_type":"FACT","metadata":{"description":"independent expected record"},"#,
    r#""payload":{"kind":"mapping","value":{"nested":[null,true,{"amount":"1.2300","integer":184467440737095516160000}]}},"#,
    r#""priority":"NORMAL","runtime_id":"runtime","schema_version":2,"sequence":18446744073709551621,"source":"feed","#,
    r#""ts_event":"1969-12-31T23:59:59.999999Z","ts_event_ns":-1,"ts_init":"1970-01-01T00:00:00Z","ts_init_ns":0}"#,
);

fn fixture_json(line: &str) -> &str {
    line.split_once(r#""record":"#)
        .unwrap()
        .1
        .strip_suffix('}')
        .unwrap()
}

fn fixture(name: &str) -> Value {
    FIXTURES
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|case| case["name"] == name)
        .expect("Event record fixture")["record"]
        .clone()
}

fn resource_limit() -> OnlyEventError {
    OnlyEventError::Record("JSON_RESOURCE_LIMIT".into())
}

#[test]
fn input_number_that_grows_past_the_wire_limit_is_rejected() {
    let record = fixture("payload-5");
    let coefficient = "0".repeat(4092);
    let literal = format!("1.{coefficient}e0");
    assert_eq!(literal.len(), 4096);
    let text = record
        .to_string()
        .replace(r#""amount":"1.2300""#, &format!(r#""amount":{literal}"#));
    assert_eq!(OnlyEvent::from_json(&text), Err(resource_limit()));
}

#[test]
fn public_json_round_trips_all_six_independent_records() {
    for line in FIXTURES.lines() {
        let input = fixture_json(line);
        let event = OnlyEvent::from_json(input).unwrap();
        let expected: Value = serde_json::from_str(input).unwrap();
        assert_eq!(event.to_record(), expected);
        let output = event.to_json().unwrap();
        assert_eq!(OnlyEvent::from_json(&output).unwrap(), event);
    }
}

#[test]
fn event_v2_keeps_sorted_bytes_and_exact_mapping_numbers() {
    let raw = fixture_json(FIXTURES.lines().nth(4).unwrap());
    assert_eq!(
        OnlyEvent::from_json(raw).unwrap().to_json().unwrap(),
        CANONICAL
    );

    let input = raw.replace(
        r#""amount":"1.2300","integer":184467440737095516160000"#,
        r#""text":"沪市🌕","negative_zero":-0,"integer":184467440737095516160000,"exponent":1e0,"amount":123456789012345678901234567890.123456789"#,
    );
    let expected = CANONICAL.replace(
        r#""amount":"1.2300","integer":184467440737095516160000"#,
        r#""amount":123456789012345678901234567890.123456789,"exponent":1e+0,"integer":184467440737095516160000,"negative_zero":-0,"text":"沪市🌕""#,
    );
    let event = OnlyEvent::from_json(&input).unwrap();
    assert_eq!(event.to_json().unwrap(), expected);
    assert_eq!(OnlyEvent::from_json(&expected).unwrap(), event);
}

#[test]
fn json_boundary_rejects_duplicate_keys_and_keeps_marker_objects_literal() {
    for input in [
        CANONICAL.replace(
            r#""source":"feed""#,
            r#""sourc\u0065":"other","source":"feed""#,
        ),
        CANONICAL.replace(
            r#""amount":"1.2300""#,
            r#""amount":2,"amoun\u0074":"1.2300""#,
        ),
    ] {
        assert_eq!(
            OnlyEvent::from_json(&input),
            Err(OnlyEventError::Record("JSON_DUPLICATE_KEY".into()))
        );
    }

    for marker in [
        "$serde_json::private::Number",
        "$serde_json::private::RawValue",
    ] {
        let literal = json!({marker: "1"});
        let mut record = fixture("payload-5");
        record["payload"]["value"] = literal.clone();
        let event = OnlyEvent::from_json(&record.to_string()).unwrap();
        assert_eq!(event.payload(), &OnlyEventPayload::Mapping(literal));
        assert_eq!(
            OnlyEvent::from_json(&event.to_json().unwrap()).unwrap(),
            event
        );

        record["payload"]["kind"] = json!("scalar");
        assert_eq!(
            OnlyEvent::from_json(&record.to_string()),
            Err(OnlyEventError::Record("JSON_SCHEMA_VIOLATION".into()))
        );
    }
}

#[test]
fn schema_checks_structure_and_keeps_event_and_bar_domain_checks() {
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
        assert_eq!(
            OnlyEvent::from_json(&record.to_string()),
            Err(OnlyEventError::Record("JSON_SCHEMA_VIOLATION".into()))
        );
    }
    for fake_integer in ["1.0", "1e0"] {
        let input = CANONICAL.replace("18446744073709551621", fake_integer);
        assert!(
            matches!(OnlyEvent::from_json(&input), Err(OnlyEventError::Record(message)) if message.contains("expected integer"))
        );
    }
    let conflicting_time = CANONICAL.replace("23:59:59.999999Z", "23:59:59.999998Z");
    assert!(
        matches!(OnlyEvent::from_json(&conflicting_time), Err(OnlyEventError::Record(message)) if message.contains("conflicting Event timestamp"))
    );

    let mut earlier = original;
    earlier["ts_init_ns"] = json!(-1000);
    earlier["ts_init"] = json!("1969-12-31T23:59:59.999999Z");
    assert!(
        matches!(OnlyEvent::from_json(&earlier.to_string()), Err(OnlyEventError::Record(message)) if message.contains("invalid Event scope or timestamps"))
    );

    let mut bar = fixture("domain-bar");
    bar["payload"]["value"]["high"]["value"] = json!("9.50");
    assert!(
        matches!(OnlyEvent::from_json(&bar.to_string()), Err(OnlyEventError::Record(message)) if message.contains("bar high is below another OHLC value"))
    );
    bar["payload"]["value"]
        .as_object_mut()
        .unwrap()
        .remove("low");
    assert_eq!(
        OnlyEvent::from_json(&bar.to_string()),
        Err(OnlyEventError::Record("JSON_SCHEMA_VIOLATION".into()))
    );
}

#[test]
fn value_path_keeps_valid_exponent_spelling_and_refuses_non_json_scalar_tokens() {
    let mut record = fixture("payload-5");
    let number = &mut record["payload"]["value"]["nested"][2]["amount"];
    *number = Value::Number(Number::from_string_unchecked("1e0".into()));
    let event = OnlyEvent::from_record(&record).unwrap();
    assert_eq!(
        event.to_json().unwrap(),
        CANONICAL.replace(r#""amount":"1.2300""#, r#""amount":1e+0"#)
    );

    record["payload"]["value"]["nested"][2]["amount"] = Value::Number(
        Number::from_string_unchecked(format!("1.{}e0", "0".repeat(4092))),
    );
    assert_eq!(
        OnlyEvent::from_record(&record).unwrap().to_json(),
        Err(resource_limit())
    );

    let mut scalar = fixture("payload-3");
    scalar["payload"]["value"] = Value::Number(Number::from_string_unchecked("01".into()));
    let event = OnlyEvent::from_record(&scalar).unwrap();
    assert_eq!(
        event.to_json(),
        Err(OnlyEventError::Record("invalid JSON numeric token".into()))
    );
}

#[test]
fn read_budget_checks_expanded_times_and_exact_whole_record_size() {
    let input = CANONICAL.replace(
        r#""ts_init":"1970-01-01T00:00:00Z","ts_init_ns":0"#,
        r#""ts_init":"1970-01-01T00:00:00.1Z","ts_init_ns":100000000"#,
    );
    let expected = input.replace("00.1Z", "00.100000Z");
    let mut limits = JsonLimits {
        max_input_bytes: input.len(),
        max_output_bytes: input.len(),
        ..EVENT_LIMITS
    };
    assert_eq!(read(&input, &limits), Err(resource_limit()));
    limits.max_output_bytes = expected.len();
    let event = read(&input, &limits).unwrap();
    assert_eq!(write(&event, &limits).unwrap(), expected);
    limits.max_output_bytes -= 1;
    let OnlyEventPayload::Mapping(value) = event.payload() else {
        panic!("mapping fixture")
    };
    let budget = payload_limits(&event, &limits).unwrap();
    assert!(check_encoding_limits(value, &budget).is_ok());
    assert_eq!(write(&event, &limits), Err(resource_limit()));
}

#[test]
fn raw_input_budget_allows_intermediate_growth_when_final_record_fits() {
    let input = CANONICAL
        .replace(r#""event_type":"FACT""#, r#""event_type":"    FACT    ""#)
        .replace(r#""amount":"1.2300""#, r#""amount":1e0"#);
    let expected = CANONICAL.replace(r#""amount":"1.2300""#, r#""amount":1e+0"#);
    let mut limits = JsonLimits {
        max_input_bytes: input.len(),
        max_output_bytes: expected.len(),
        ..EVENT_LIMITS
    };
    let event = read(&input, &limits).unwrap();
    assert_eq!(write(&event, &limits).unwrap(), expected);
    limits.max_input_bytes -= 1;
    assert_eq!(read(&input, &limits), Err(resource_limit()));
}

#[test]
fn sequence_and_bar_decimal_budgets_are_enforced_before_whole_record_encoding() {
    let mut record = fixture("payload-1");
    record["sequence"] = json!(256);
    let event = OnlyEvent::from_record(&record).unwrap();
    let mut limits = JsonLimits {
        max_number_bytes: 2,
        ..EVENT_LIMITS
    };
    assert!(matches!(
        payload_limits(&event, &limits),
        Err(JsonError::ResourceLimit)
    ));
    assert_eq!(write(&event, &limits), Err(resource_limit()));
    limits.max_number_bytes = 3;
    assert!(payload_limits(&event, &limits).is_ok());
    assert!(
        write(&event, &limits)
            .unwrap()
            .contains(r#""sequence":256"#)
    );

    let mut record = fixture("domain-bar");
    let normal = OnlyEvent::from_record(&record).unwrap();
    let limits = JsonLimits {
        max_output_bytes: normal.to_json().unwrap().len(),
        ..EVENT_LIMITS
    };
    assert!(write(&normal, &limits).is_ok());
    record["payload"]["value"]["open_interest"] = json!({
        "schema_version":1, "precision":0, "value":"7".repeat(2048)
    });
    let event = OnlyEvent::from_record(&record).unwrap();
    let budget = payload_limits(&event, &limits).unwrap();
    let OnlyEventPayload::Bar(bar) = event.payload() else {
        panic!("Bar fixture")
    };
    // 2048 个 7 的系数按位长估算至少占 1700 字节。
    assert!(budget.max_output_bytes < 1700);
    assert!(bar.to_record_with_limits(&budget).is_err());
    assert_eq!(write(&event, &limits), Err(resource_limit()));
}

#[test]
fn write_budget_rejects_unbounded_public_value_inputs() {
    let original = OnlyEvent::from_record(&fixture("payload-5")).unwrap().input;
    let cap = EVENT_LIMITS.max_output_bytes;
    let deep = (0..64).fold(Value::Null, |value, _| Value::Array(vec![value]));
    let cases: [fn(&mut OnlyEventInput, usize); 5] = [
        |input, cap| {
            input.metadata.insert("oversized".into(), "x".repeat(cap));
        },
        |input, cap| {
            input.metadata.insert("first".into(), "x".repeat(cap / 2));
            input.metadata.insert("second".into(), "y".repeat(cap / 2));
        },
        |input, cap| input.event_type = OnlyEventType::new(&"x".repeat(cap)).unwrap(),
        |input, cap| input.source = OnlyEventSource::new(&"x".repeat(cap)).unwrap(),
        |input, _| input.sequence = "7".repeat(6000).parse().unwrap(),
    ];
    for prepare in cases {
        let mut input = original.clone();
        prepare(&mut input, cap);
        let event = OnlyEvent::new(input).unwrap();
        assert!(matches!(
            payload_limits(&event, &EVENT_LIMITS),
            Err(JsonError::ResourceLimit)
        ));
        assert_eq!(event.to_json(), Err(resource_limit()));
    }
    let mut scalar = original.clone();
    scalar.payload = OnlyEventPayload::Scalar(Value::String("x".repeat(cap)));
    assert_eq!(
        OnlyEvent::new(scalar).unwrap().to_json(),
        Err(resource_limit())
    );
    let mut mapping = original;
    let mut object = Map::new();
    object.insert("deep".into(), deep);
    mapping.payload = OnlyEventPayload::Mapping(Value::Object(object));
    assert_eq!(
        OnlyEvent::new(mapping).unwrap().to_json(),
        Err(resource_limit())
    );

    let mut bar = fixture("domain-bar");
    bar["payload"]["value"]["trade_count"] = Value::Number("7".repeat(6000).parse().unwrap());
    assert_eq!(
        OnlyEvent::from_record(&bar).unwrap().to_json(),
        Err(resource_limit())
    );
}
