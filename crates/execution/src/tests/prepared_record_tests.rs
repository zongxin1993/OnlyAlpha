use crate::{Prepared, Record, digest, support};
use serde_json::__private157::NumberTestingExt as _;
use serde_json::{Number, Value, json};

fn prepared() -> Prepared {
    support::Harness::new(support::config())
        .unwrap()
        .prepare(&support::open(1, "BUY"))
        .unwrap()
}

fn envelope(body: &Value) -> Value {
    let mut record = json!({"schema_version":1,"prepared":null,"ready":false,"delivered":false});
    record["prepared"] = body.clone();
    record
}

#[test]
fn prepared_record_and_original_bytes_agree_without_normalizing_forged_types() {
    let plan = prepared();
    let normal = envelope(&plan.record());
    let from_record = Record::decode(&normal).unwrap();
    let bytes = plan.encode().unwrap();
    let from_bytes = Prepared::decode(&bytes).unwrap();
    assert_eq!(from_record.prepared(), &from_bytes);
    assert_eq!(from_record.compact_snapshot().record(), normal);
    assert_eq!(from_bytes.encode().unwrap(), bytes);
    assert!(!from_record.prepared().is_planned());

    let mut forged = normal;
    let config = &mut forged["prepared"]["config_hash"];
    *config = Value::Number(Number::from_string_unchecked(config.to_string()));
    assert_eq!(serde_json::to_vec(&forged["prepared"]).unwrap(), bytes);
    assert_eq!(
        Record::decode(&forged).unwrap_err().0,
        "EXECUTION_NONCANONICAL"
    );
    assert_eq!(Prepared::decode(&bytes).unwrap(), from_bytes);
}

fn with_projection_value(body: &Value, test_value: Value) -> Value {
    let mut candidate = body.clone();
    candidate.as_object_mut().unwrap().remove("payload_hash");
    let projection = &mut candidate["projections"][5];
    projection["result"]["test_value"] = test_value;
    projection["result_hash"] = json!(digest(projection["result"].to_string().as_bytes()));
    candidate
}

fn check_stable_representation(candidate: Value) {
    let mut signed = candidate.clone();
    signed["payload_hash"] = json!(digest(candidate.to_string().as_bytes()));
    let bytes = serde_json::to_vec(&signed).unwrap();
    let original_wire = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|value| serde_json::to_vec(value).unwrap() == bytes);
    let original_accepts = original_wire.as_ref() == Some(&signed);
    let wire = Prepared::decode(&bytes);
    assert_eq!(wire.is_ok(), original_wire.is_some());
    if let Some(value) = original_wire.as_ref() {
        let decoded = wire.as_ref().unwrap();
        assert_eq!(decoded.encode().unwrap(), bytes);
        assert_eq!(&decoded.compact_clone().record(), value);
    }

    let local = Prepared::new(candidate);
    assert_eq!(local.is_ok(), original_accepts);
    if original_accepts {
        let local = local.unwrap();
        assert_eq!(local.encode().unwrap(), bytes);
        assert_eq!(local.compact_clone().record(), signed);
        assert_eq!(wire.as_ref().unwrap(), &local);
        assert_eq!(
            Record::decode(&envelope(&signed)).unwrap().prepared(),
            &local
        );
    } else {
        assert!(Record::decode(&envelope(&signed)).is_err());
    }
}

#[test]
fn prepared_keeps_exact_number_and_marker_object_admission() {
    let body = prepared().record();
    for literal in [
        "0",
        "-0",
        "0.0",
        "-0.0",
        "1.00",
        "1e0",
        "1E+00",
        "1e-0",
        "9007199254740993",
        "18446744073709551616",
        "-9223372036854775809",
        "0.1000000000000000000000000000000000000001",
        "1e400",
        "1e-400",
        "",
        "00",
        "01",
        "+1",
        "-",
        ".1",
        "1.",
        "1e",
        "1e+",
        "NaN",
        "Infinity",
        "null",
        "true",
        "\"string\"",
        "[]",
        "{}",
        "0,1",
        "0 ",
    ] {
        let value = Value::Number(Number::from_string_unchecked(literal.into()));
        check_stable_representation(with_projection_value(&body, value));
    }
    for key in [
        "$serde_json::private::Number",
        "$serde_json::private::RawValue",
    ] {
        for contents in [json!("1"), json!("[true,null]"), json!(1), Value::Null] {
            let marker = json!({key: contents});
            check_stable_representation(with_projection_value(&body, marker.clone()));
            let mut marker_first = marker.clone();
            marker_first["z-last"] = json!(true);
            check_stable_representation(with_projection_value(&body, marker_first));
            let mut ordinary_first = marker;
            ordinary_first["!ordinary-first"] = json!(true);
            check_stable_representation(with_projection_value(&body, ordinary_first));
        }
    }
}

#[test]
fn prepared_depth_admission_counts_containers_including_empty_leaves() {
    let body = prepared().record();
    // Four enclosing containers before the test leaf: Prepared, projections,
    // one projection, and its result object.
    for depth in [126, 127, 128] {
        for leaf in [Value::Null, json!([]), json!({})] {
            let count = depth - 4 - usize::from(leaf.is_array() || leaf.is_object());
            for shape in [0, 1, 2] {
                let mut nested = leaf.clone();
                for index in 0..count {
                    nested = if shape == 0 || (shape == 2 && index % 2 == 0) {
                        json!([nested])
                    } else {
                        json!({"a":nested})
                    };
                }
                check_stable_representation(with_projection_value(&body, nested));
            }
        }
    }
}
