#[test]
fn backtest_help_lists_the_three_supported_invocations() {
    let output = invoke(&["backtest", "--help"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let help = std::str::from_utf8(&output.stdout).expect("回测帮助使用 UTF-8");
    for usage in [
        "--request <文件> --submission-id <ID>",
        "--run-id <ID>",
        "--lookup-submission-id <ID>",
    ] {
        assert!(help.contains(usage), "{help:?}");
    }
    assert!(output.stderr.is_empty(), "{output:?}");
}
