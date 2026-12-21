use std::process::{Command, Output};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod builder;

#[cfg(target_os = "macos")]
fn compute(name: &str) -> (Command, std::io::PipeWriter) {
    use std::{os::unix::process::CommandExt, process::Stdio};
    let (watch, parent) = std::io::pipe().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"));
    cmd.arg0(name)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(watch);
    (cmd, parent)
}

// 只核实本次 CLI 的真实计算映像。工具的显示结果不是部署批准值。
#[cfg(target_os = "macos")]
fn code_directory_hash(path: &std::path::Path) -> String {
    let output = Command::new("/usr/bin/codesign")
        .env_clear()
        .env("LC_ALL", "C")
        .args(["--display", "--verbose=4"])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report = std::str::from_utf8(&output.stderr).unwrap();
    let mut hashes = report
        .lines()
        .filter_map(|line| line.strip_prefix("CDHash="));
    let hash = hashes.next().unwrap();
    assert!(hashes.next().is_none());
    assert_eq!(hash.len(), 40);
    assert!(hash.bytes().all(|c| c.is_ascii_hexdigit()));
    hash.to_owned()
}

#[cfg(target_os = "linux")]
#[path = "../../../src/worker/pipe/linux.rs"]
mod linux;

#[cfg(target_os = "linux")]
fn linux_child(test: &str) -> Command {
    use std::{os::unix::process::CommandExt, process::Stdio};
    let mut child = Command::new("/proc/self/exe");
    child
        .arg0("controlled-linux-pipe")
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .current_dir("/")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    child
}

#[cfg(target_os = "linux")]
fn controlled_child() -> bool {
    std::env::args().next().as_deref() == Some("controlled-linux-pipe")
}

#[cfg(target_os = "linux")]
fn ready(child: &mut std::process::Child) {
    use std::io::Read;
    let output = child.stdout.as_mut().unwrap();
    let mut header = Vec::new();
    while !header.ends_with(b"\nPIPES_VERIFIED\n") {
        let mut byte = [0];
        output.read_exact(&mut byte).unwrap();
        header.push(byte[0]);
        assert!(header.len() < 4096);
    }
}

include!("../../issue/test_cli_parent_watch.rs");

include!("../../issue/test_cli_pipe_credentials.rs");

#[cfg(target_os = "linux")]
#[path = "../../../src/worker/pipe/frame.rs"]
mod frame;
#[cfg(target_os = "linux")]
use onlyalpha::runtime_generation::Error;
#[cfg(target_os = "linux")]
#[path = "../../../src/worker/research/panel.rs"]
mod panel;

include!("../../issue/test_cli_frozen_window.rs");

fn invoke(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"))
        .args(arguments)
        .output()
        .expect("启动 OnlyAlpha")
}

include!("../../issue/test_cli_help.rs");

include!("../../issue/test_cli_worker_arguments.rs");

include!("../../issue/test_cli_research_credentials.rs");

include!("../../issue/test_cli_deployment_authority.rs");

include!("../../issue/test_cli_worker_image.rs");

include!("../../issue/test_cli_version.rs");

include!("../../issue/test_cli_unknown_option.rs");

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn expected_unbound_image_error() -> &'static str {
    if cfg!(all(
        target_os = "linux",
        target_arch = "aarch64",
        target_env = "musl"
    )) {
        "RESEARCH_RUNTIME_BUILD_PROOF_UNAVAILABLE"
    } else {
        "RESEARCH_RUNTIME_LOADED_IMAGE_MISMATCH"
    }
}

include!("../../issue/test_cli_runtime_descriptor.rs");

include!("../../issue/test_cli_backtest_help.rs");

include!("../../issue/test_cli_backtest_arguments.rs");

include!("../../issue/test_cli_backtest_submission.rs");

include!("../../issue/test_cli_backtest_query.rs");

include!("../../issue/test_cli_backtest_receipt.rs");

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
