use super::*;

#[test]
fn csv_quotes_must_end_before_the_field_separator() {
    assert_eq!(
        csv("\"unit,one\",\"the\"\"quote\"").unwrap(),
        ["unit,one", "the\"quote"]
    );
    for row in ["\"unclosed", "\"closed\"extra", "raw\"quote"] {
        assert!(csv(row).is_err());
    }
}

#[test]
fn local_original_requires_its_own_source_identity() {
    let id = digest(&json!([
        "ONLYALPHA_LOCAL_BAR_SOURCE_V1",
        "LOCAL",
        "SPOT",
        "user.minutes"
    ]))
    .unwrap();
    let mut c = json!({"schema_version":1,"format":"JSONL","instrument":"TEST.LOCAL","minutes":1,"start_ms":0,"end_ms":60_000,
        "objects":{"file":"1".repeat(64)},"source_manifest":{"source_id":id,"data_version":"ONLYALPHA_LOCAL_BAR@1",
        "provider":"LOCAL","venue":"LOCAL","market":"SPOT","calendar_fingerprint":"2".repeat(64),"source_definition":"user.minutes"}});
    assert!(Reader::profile(&c).is_ok());
    c["source_manifest"]["provider"] = json!("external");
    assert!(Reader::profile(&c).is_err());
    c["source_manifest"]["provider"] = json!("LOCAL");
    c["source_manifest"]["source_id"] = json!("0".repeat(64));
    assert!(Reader::profile(&c).is_err());
}
