use super::{OnlyMarketSourceCut, sha};
use serde_json::{Number, Value, json};

fn source_row() -> Value {
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let fact = &sample["inputs"][0]["payload"]["fact"];
    let raw = r#"{"at":"2026-09-01T07:59:00Z","price":30,"provider":{"$serde_json::private::Number":1},"price":30.00}"#;
    json!({"raw": raw, "raw_sha256": sha(raw.as_bytes()), "facts": [fact]})
}

#[test]
fn source_cut_binds_original_bytes_and_checks_facts_without_decoding_the_provider_string() {
    let row = source_row();
    let record = json!([row]);
    let compact = serde_json::to_vec(&record).unwrap();
    let compact_digest = sha(&compact);
    let original = format!(
        "[ {{ \"raw\": {}, \"facts\": {}, \"raw_sha256\": {} }} ]\n",
        row["raw"], row["facts"], row["raw_sha256"]
    );
    let original_digest = sha(original.as_bytes());

    let from_bytes = OnlyMarketSourceCut::read(original.as_bytes(), &original_digest).unwrap();
    let from_record = OnlyMarketSourceCut::read_record(&record, &compact_digest).unwrap();
    assert_eq!(from_bytes.fingerprint(), original_digest);
    assert_eq!(from_record.fingerprint(), compact_digest);
    for cut in [from_bytes, from_record] {
        assert_eq!(cut.fact("mark-49"), Some(&row["facts"][0]));
        assert!(cut.contains(&row["facts"][0]));
    }
    assert!(OnlyMarketSourceCut::read(original.as_bytes(), &compact_digest).is_err());
    assert!(OnlyMarketSourceCut::read_record(&record, &original_digest).is_err());

    let mut modified = record;
    modified[0]["raw"] = json!("changed original row");
    let bytes = serde_json::to_vec(&modified).unwrap();
    let digest = sha(&bytes);
    for result in [
        OnlyMarketSourceCut::read(&bytes, &digest),
        OnlyMarketSourceCut::read_record(&modified, &digest),
    ] {
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("market source original hash")
        );
    }
}

#[test]
fn source_cut_rejects_outer_marker_objects_and_duplicate_keys_with_matching_digests() {
    let row = source_row();
    for key in ["raw", "raw_sha256"] {
        let mut record = json!([row]);
        let string_json = serde_json::to_string(&record[0][key]).unwrap();
        record[0][key] = json!({"$serde_json::private::RawValue": string_json});
        let bytes = serde_json::to_vec(&record).unwrap();
        let digest = sha(&bytes);
        for result in [
            OnlyMarketSourceCut::read(&bytes, &digest),
            OnlyMarketSourceCut::read_record(&record, &digest),
        ] {
            assert!(
                result
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("market source cut encoding")
            );
        }
    }

    let row_json = serde_json::to_string(&row).unwrap();
    let duplicate = format!(
        r#"[{{"raw":"discarded",{}]"#,
        row_json.strip_prefix('{').unwrap()
    );
    let digest = sha(duplicate.as_bytes());
    let error = OnlyMarketSourceCut::read(duplicate.as_bytes(), &digest)
        .err()
        .unwrap();
    assert!(error.to_string().contains("market source cut encoding"));

    let mut forged = json!([row]);
    let canonical = serde_json::to_vec(&forged).unwrap();
    let text = serde_json::to_string(&forged[0]["raw_sha256"]).unwrap();
    forged[0]["raw_sha256"] = Value::Number(Number::from_string_unchecked(text));
    let bytes = serde_json::to_vec(&forged).unwrap();
    assert_eq!(bytes, canonical);
    let error = OnlyMarketSourceCut::read_record(&forged, &sha(&bytes))
        .err()
        .unwrap();
    assert!(error.to_string().contains("market source cut encoding"));
}

#[test]
fn source_cut_rejects_same_fact_identity_with_different_content() {
    let row = source_row();
    let mut conflicting = row.clone();
    conflicting["facts"][0]["value"]["value"] = json!("31.00");
    let raw = r#"{"at":"2026-09-01T07:59:00Z","price":"31.00"}"#;
    conflicting["raw"] = json!(raw);
    conflicting["raw_sha256"] = json!(sha(raw.as_bytes()));
    let record = json!([row, conflicting]);
    let bytes = serde_json::to_vec(&record).unwrap();
    let expected = sha(&bytes);
    assert!(
        OnlyMarketSourceCut::read(&bytes, &expected)
            .err()
            .unwrap()
            .to_string()
            .contains("market source duplicate or noncanonical fact")
    );
}
