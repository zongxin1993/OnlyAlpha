#[test]
fn backtest_run_query_reports_unavailable_with_the_run_id() {
    assert_backtest_unavailable(
        &[
            "backtest",
            "--run-id",
            "34686ecf-57df-4735-9c63-78c061831fc5",
        ],
        "Run ID \"34686ecf-57df-4735-9c63-78c061831fc5\"",
    );
}
