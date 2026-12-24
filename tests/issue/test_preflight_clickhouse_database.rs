#[test]
fn preflight_rejects_wrong_clickhouse_database() {
    let mut command = preflight_command();
    command.env(
        CLICKHOUSE_DATABASE,
        format!("onlyalpha_preflight_absent_{}_test", std::process::id()),
    );
    assert_preflight_rejection(command, PreflightError::ClickHouseIdentity);
}
