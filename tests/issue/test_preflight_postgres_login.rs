#[test]
fn preflight_rejects_underprivileged_postgres_login() {
    assert_postgres_login_rejected("ONLYALPHA_PREFLIGHT_PG_UNDERPRIVILEGED_DSN");
}

#[test]
fn preflight_rejects_overprivileged_postgres_login() {
    assert_postgres_login_rejected("ONLYALPHA_PREFLIGHT_PG_OVERPRIVILEGED_DSN");
}
