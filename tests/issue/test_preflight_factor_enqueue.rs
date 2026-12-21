#[test]
fn preflight_rejects_disabled_factor_build_enqueue() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_DISABLED_FACTOR_ENQUEUE_DATABASE",
        PreflightError::PostgresSchema,
    );
}

#[test]
fn preflight_rejects_unprivileged_factor_build_enqueue() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_UNPRIVILEGED_FACTOR_ENQUEUE_DATABASE",
        PreflightError::PostgresSchema,
    );
}
