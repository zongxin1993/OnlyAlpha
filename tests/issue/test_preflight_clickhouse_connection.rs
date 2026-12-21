#[test]
fn preflight_rejects_unreachable_clickhouse() {
    unreachable::check_connection(Fault::ClickHouse);
}
