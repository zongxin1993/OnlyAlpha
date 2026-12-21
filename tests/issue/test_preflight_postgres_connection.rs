#[test]
fn preflight_rejects_unreachable_postgres() {
    unreachable::check_connection(Fault::Postgres);
}
