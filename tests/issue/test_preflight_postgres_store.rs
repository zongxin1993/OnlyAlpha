#[test]
fn preflight_rejects_wrong_postgres_store() {
    let wrong_store = "c14cc270-d1a5-4b87-8c42-3bc0c44437ac";
    assert!(required_fixture_setting(POSTGRES_STORE) != wrong_store);
    let mut command = preflight_command();
    command.env(POSTGRES_STORE, wrong_store);
    assert_preflight_rejection(command, PreflightError::PostgresIdentity);
}
