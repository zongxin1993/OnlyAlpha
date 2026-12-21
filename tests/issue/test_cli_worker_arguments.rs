#[test]
fn worker_help_and_untrusted_arguments_cannot_claim_jobs() {
    let root = invoke(&["--help"]);
    assert!(
        String::from_utf8(root.stdout)
            .unwrap()
            .contains("worker --help")
    );
    let help = invoke(&["worker", "--help"]);
    let usage = String::from_utf8_lossy(&help.stdout);
    for required in [
        "SIGTERM",
        "SIGINT",
        "研究",
        "现货回测",
        "尚未发布",
        "cancel_research",
        "cancel_backtest",
        "command_id",
    ] {
        assert!(usage.contains(required));
    }
    assert!(help.status.success(), "{help:?}");
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("OnlyAlpha worker")
    );
    assert!(help.stderr.is_empty());
    for args in [
        &["worker", "--run-id", "foreign"][..],
        &["worker", "--child"],
        &["worker", "--grant", "1"],
    ] {
        let invalid = invoke(args);
        assert_eq!(invalid.status.code(), Some(2), "{invalid:?}");
        assert!(invalid.stdout.is_empty());
    }
}
