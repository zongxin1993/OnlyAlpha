#[test]
fn backtest_submission_reports_unavailable_with_the_submission_id() {
    assert_backtest_unavailable(
        &[
            "backtest",
            "--request",
            "request.json",
            "--submission-id",
            "submission-1",
        ],
        "提交 ID \"submission-1\"",
    );
}
