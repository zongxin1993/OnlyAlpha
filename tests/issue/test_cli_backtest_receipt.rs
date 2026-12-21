#[test]
fn backtest_receipt_lookup_reports_unavailable_with_the_submission_id() {
    assert_backtest_unavailable(
        &["backtest", "--lookup-submission-id", "submission-1"],
        "提交 ID \"submission-1\"",
    );
}
