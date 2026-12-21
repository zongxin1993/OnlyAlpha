#[test]
fn preflight_rejects_deferrable_factor_build_request_key() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_DEFERRABLE_FACTOR_REQUEST_DATABASE",
        PreflightError::PostgresSchema,
    );
}
