use std::process::{Command, Output};

fn invoke(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"))
        .args(arguments)
        .output()
        .expect("启动 OnlyAlpha")
}

#[test]
fn help_identifies_the_program_and_version_option() {
    let output = invoke(&["--help"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let help = String::from_utf8(output.stdout).expect("帮助输出使用 UTF-8");
    assert!(help.contains("OnlyAlpha"), "{help:?}");
    assert!(help.contains("--version"), "{help:?}");
}

#[test]
fn version_reports_the_workspace_release() {
    let output = invoke(&["--version"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let version = String::from_utf8(output.stdout).expect("版本输出使用 UTF-8");
    assert_eq!(
        version.trim_end(),
        concat!("OnlyAlpha ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unknown_option_fails_with_a_help_hint() {
    let output = invoke(&["--not-an-onlyalpha-option"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8(output.stderr).expect("错误输出使用 UTF-8");
    assert!(error.contains("--help"), "{error:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_executable_cannot_publish_linux_runtime_descriptor() {
    let output = invoke(&["--describe-native-runtime"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8(output.stderr).expect("错误输出使用 UTF-8");
    assert_eq!(error.trim_end(), "RESEARCH_RUNTIME_LOADED_IMAGE_MISMATCH");
}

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

#[test]
fn backtest_run_query_reports_unavailable_with_the_run_id() {
    assert_backtest_unavailable(&["backtest", "--run-id", "run-1"], "Run ID \"run-1\"");
}

#[test]
fn backtest_receipt_lookup_reports_unavailable_with_the_submission_id() {
    assert_backtest_unavailable(
        &["backtest", "--lookup-submission-id", "submission-1"],
        "提交 ID \"submission-1\"",
    );
}

fn assert_backtest_unavailable(args: &[&str], identity: &str) {
    let output = invoke(args);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
    assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
    let error = String::from_utf8(output.stderr).expect("回测状态诊断使用 UTF-8");
    assert!(error.contains("回测服务尚未接入"), "{args:?}: {error:?}");
    assert!(error.contains(identity), "{args:?}: {error:?}");
}

fn assert_backtest_usage_error(args: &[&str]) {
    let output = invoke(args);
    assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
    let error = String::from_utf8(output.stderr).expect("回测参数诊断使用 UTF-8");
    assert!(error.contains("backtest --help"), "{args:?}: {error:?}");
}
