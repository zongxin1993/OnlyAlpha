#[test]
fn preflight_rejects_disabled_research_history_trigger() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_DISABLED_HISTORY_DATABASE",
        PreflightError::PostgresSchema,
    );
}
