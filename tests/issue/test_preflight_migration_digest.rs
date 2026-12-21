#[test]
fn preflight_rejects_mismatched_postgres_migration_digest() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_BAD_LEDGER_DATABASE",
        PreflightError::PostgresMigrations,
    );
}
