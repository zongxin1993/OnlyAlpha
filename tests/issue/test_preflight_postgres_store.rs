#[test]
fn preflight_rejects_wrong_postgres_store() {
    // 只改 UUID 的首位，保留版本位和变体位，确保核对的是身份错配。
    let mut wrong_store = required_fixture_setting(POSTGRES_STORE);
    let first = if wrong_store.starts_with('0') {
        "1"
    } else {
        "0"
    };
    wrong_store.replace_range(..1, first);
    let mut command = preflight_command();
    command.env(POSTGRES_STORE, wrong_store);
    assert_preflight_rejection(command, PreflightError::PostgresIdentity);
}
