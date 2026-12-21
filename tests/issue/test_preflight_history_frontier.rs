#[test]
fn preflight_rejects_missing_research_history_frontier() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_MISSING_HISTORY_FRONTIER_DATABASE",
        PreflightError::PostgresSchema,
    );
}
