#[test]
fn preflight_rejects_clickhouse_row_policy() {
    let database = required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_DATABASE");
    assert!(required_fixture_setting(CLICKHOUSE_DATABASE) != database);
    let mut command = preflight_command();
    command
        .env(CLICKHOUSE_DATABASE, database)
        .env("ONLYALPHA_CLICKHOUSE_ROLES", "")
        .env(
            "ONLYALPHA_CLICKHOUSE_USER",
            required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_USER"),
        )
        .env(
            "ONLYALPHA_CLICKHOUSE_PASSWORD",
            required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_PASSWORD"),
        )
        .env(
            "ONLYALPHA_CLICKHOUSE_POLICY_READER_USER",
            required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_AUDIT_USER"),
        )
        .env(
            "ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD",
            required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_AUDIT_PASSWORD"),
        );
    assert_preflight_rejection(command, PreflightError::ClickHouseRowPolicy);
}
