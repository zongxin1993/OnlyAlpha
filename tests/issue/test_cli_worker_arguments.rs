#[test]
fn serve_requires_the_deployment_channel_and_accepts_no_job_or_identity_flags() {
    let help = invoke(&["serve", "--help"]);
    assert_eq!(help.status.code(), Some(0), "{help:?}");
    let usage = std::str::from_utf8(&help.stdout).unwrap();
    assert!(usage.contains("OnlyAlpha serve") && usage.contains("专用管道"));
    assert!(help.stderr.is_empty());
    let root = invoke(&["--help"]);
    assert!(String::from_utf8_lossy(&root.stdout).contains("serve --help"));
    for args in [
        &["serve", "--help", "unexpected"][..],
        &["serve", "--owner", "untrusted"],
        &["serve", "--run-id", "untrusted"],
        &["serve", "--listen", "127.0.0.1:0"],
    ] {
        let invalid = invoke(args);
        assert_eq!(invalid.status.code(), Some(2), "{invalid:?}");
        assert!(invalid.stdout.is_empty());
    }
    let denied = invoke(&["serve"]);
    assert_eq!(denied.status.code(), Some(1), "{denied:?}");
    assert!(denied.stdout.is_empty());
    assert!(!denied.stderr.is_empty());
}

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
        "永续分钟回测",
        "尚未发布",
        "cancel_research",
        "cancel_backtest",
        "command_id",
    ] {
        assert!(
            usage.contains(required),
            "worker 帮助缺少 {required}，实际为 {usage}"
        );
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
