#[test]
fn preflight_rejects_unprotected_research_source_history() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_UNPROTECTED_HISTORY_DATABASE",
        PreflightError::PostgresSchema,
    );
}
