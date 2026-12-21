#[test]
fn backtest_requires_a_complete_invocation() {
    for args in [
        &["backtest"][..],
        &["backtest", "--request", "request.json"],
        &["backtest", "--submission-id", "submission-1"],
        &["backtest", "--run-id"],
        &["backtest", "--lookup-submission-id", ""],
    ] {
        assert_backtest_usage_error(args);
    }
}

#[test]
fn backtest_rejects_pairwise_conflicts_between_invocations() {
    let submit = [
        "--request",
        "request.json",
        "--submission-id",
        "submission-1",
    ];
    let by_run = ["--run-id", "run-1"];
    let by_submission = ["--lookup-submission-id", "submission-1"];
    for (first, second) in [
        (&submit[..], &by_run[..]),
        (&submit[..], &by_submission[..]),
        (&by_run[..], &by_submission[..]),
    ] {
        let mut args = vec!["backtest"];
        args.extend(first);
        args.extend(second);
        assert_backtest_usage_error(&args);
    }
}
