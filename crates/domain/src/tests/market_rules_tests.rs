use super::OnlyStaticLimitRules;

const BODY: &str = concat!(
    r#"{"account_coverage_end":"2026-09-04T00:00:00Z","account_coverage_start":"2026-09-02T00:00:00Z","#,
    r#""as_of":"2026-09-02T08:00:00Z","binding_fingerprint":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","#,
    r#""compiled_policy_version":2,"contract_multiplier":"2","coverage_end":"2026-09-03T00:00:00Z","#,
    r#""coverage_start":"2026-09-01T00:00:00Z","instrument_id":"SYNTH-PERP.TST","price_tick":"0.010000000000000001","#,
    r#""provider_status":"TRADING","quantity_step":"0.01"}"#,
);
const DIGEST: &str = "171a7388421afa0ceb0f0ff790f5fac9ba072926b0461a06ea8fe8031e22dd35";

#[test]
fn compiled_policy_binds_the_raw_bytes_and_projects_exact_rules() {
    let rules = OnlyStaticLimitRules::from_compiled_policy_json(BODY, DIGEST).unwrap();
    assert_eq!(rules.instrument_id().to_string(), "SYNTH-PERP.TST");
    assert_eq!(rules.price_tick().to_string(), "0.010000000000000001");
    assert_eq!(rules.effective_from().to_string(), "2026-09-02T08:00:00Z");
    assert_eq!(
        rules.effective_to().unwrap().to_string(),
        "2026-09-03T00:00:00Z"
    );
    assert!(OnlyStaticLimitRules::from_compiled_policy_json(BODY, &"0".repeat(64)).is_err());
    let oversized = format!("{BODY}{}", " ".repeat(1024 * 1024));
    assert_eq!(
        OnlyStaticLimitRules::from_compiled_policy_json(&oversized, DIGEST)
            .unwrap_err()
            .to_string(),
        "compiled market policy size"
    );
}

#[test]
fn compiled_policy_rejects_wrong_version_duplicate_keys_and_noncanonical_bytes_with_matching_sha() {
    for (raw, digest, case) in [
        (
            BODY.replace(
                r#""compiled_policy_version":2"#,
                r#""compiled_policy_version":1"#,
            ),
            "fc61535eb16cd63b7e9d36b42834b9728eb605b2ee5b98bbcfc6af70904de9e9",
            "wrong version",
        ),
        (
            BODY.replace(
                r#""compiled_policy_version":2"#,
                r#""compiled_policy_version":2,"compiled_policy_version":2"#,
            ),
            "720e536980051fdc4fb538f0a958c5abaf83e3d18a59f5d9774b40ec7a2b714f",
            "duplicate key",
        ),
        (
            format!("{BODY} "),
            "5025ca9612e3bfef27738bccfe6e5caa32791cde34b0cf7c08c5519cd3bab12b",
            "trailing space",
        ),
        (
            BODY.replace(
                r#""price_tick""#,
                r#""policy_fingerprint":"abc","price_tick""#,
            ),
            "0f2b6998999fcd4e42ab19b31e9fced87cd67996d74ea644ab39ab369d12b0ec",
            "self-asserted identity",
        ),
    ] {
        assert!(
            OnlyStaticLimitRules::from_compiled_policy_json(&raw, digest).is_err(),
            "{case}"
        );
    }
}
