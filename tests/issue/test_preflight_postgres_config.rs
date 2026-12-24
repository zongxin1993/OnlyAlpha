#[test]
fn preflight_rejects_missing_postgres_configuration() {
    unreachable::check_projection(Fault::Postgres);
    let command = empty_preflight_command();
    assert_eq!(command.get_envs().count(), 0);
    assert_preflight_rejection(command, PreflightError::MissingSetting(NODE_DSN));
}

#[test]
fn preflight_rejects_non_test_database_configuration() {
    unreachable::check_projection(Fault::ClickHouse);
    let mut command = empty_preflight_command();
    let placeholders = [
        (NODE_DSN, "host=127.0.0.1"),
        (BUILDER_DSN, "host=127.0.0.1"),
        (READER_DSN, "host=127.0.0.1"),
        (POSTGRES_DATABASE, "onlyalpha"),
    ];
    command.envs(placeholders);
    assert_eq!(command.get_envs().count(), placeholders.len());
    for (key, value) in command.get_envs() {
        assert!(
            placeholders
                .iter()
                .any(|(name, raw)| key == *name && value == Some(std::ffi::OsStr::new(raw)))
        );
    }
    assert_preflight_rejection(command, PreflightError::InvalidSetting(POSTGRES_DATABASE));
    let mut clickhouse = empty_preflight_command();
    clickhouse.env(CLICKHOUSE_DATABASE, "onlyalpha");
    assert_preflight_rejection(
        clickhouse,
        PreflightError::InvalidSetting(CLICKHOUSE_DATABASE),
    );
}
