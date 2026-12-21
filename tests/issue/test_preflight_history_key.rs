#[test]
fn preflight_rejects_research_history_without_event_key() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_HISTORY_WITHOUT_KEY_DATABASE",
        PreflightError::PostgresSchema,
    );
}
