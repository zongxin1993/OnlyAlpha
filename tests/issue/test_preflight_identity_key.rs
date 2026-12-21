#[test]
fn preflight_rejects_closed_cut_without_identity_key() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_CLOSED_CUT_WITHOUT_KEY_DATABASE",
        PreflightError::PostgresSchema,
    );
}
