#[test]
fn backtest_run_query_reports_unavailable_with_the_run_id() {
    assert_backtest_unavailable(&["backtest", "--run-id", "run-1"], "Run ID \"run-1\"");
}
