#[test]
fn backtest_receipt_lookup_reports_unavailable_with_the_submission_id() {
    assert_backtest_unavailable(
        &[
            "backtest",
            "--lookup-submission-id",
            "34686ecf-57df-4735-9c63-78c061831fc5",
        ],
        "提交 ID \"34686ecf-57df-4735-9c63-78c061831fc5\"",
    );
}
