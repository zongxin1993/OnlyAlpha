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

#[cfg(target_os = "macos")]
#[test]
fn compute_pipe_rejects_unframed_requests_and_cannot_inherit_credentials() {
    use std::{io::Write, os::unix::process::CommandExt, process::Stdio};
    const INHERIT: &str = "controlled-compute-inherited-descriptor";
    if std::env::args().next().as_deref() == Some(INHERIT) {
        // 在单独的测试进程中改变继承标记，避免影响并行 CLI 用例。
        use rustix::io::{FdFlags, fcntl_dupfd_cloexec, fcntl_setfd};
        let held = fcntl_dupfd_cloexec(std::fs::File::open("/dev/null").unwrap(), 100).unwrap();
        fcntl_setfd(&held, FdFlags::empty()).unwrap();
        for name in [
            "onlyalpha-research-compute",
            "onlyalpha-backtest-validation",
            "onlyalpha-backtest-compute",
        ] {
            let (mut cmd, _parent) = compute(name);
            let output = cmd.output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty(), "{name} 继承额外句柄后仍然握手");
        }
        return;
    }
    let inherited = Command::new(std::env::current_exe().unwrap())
        .arg0(INHERIT)
        .env_clear()
        .args([
            "--exact",
            "compute_pipe_rejects_unframed_requests_and_cannot_inherit_credentials",
            "--test-threads=1",
        ])
        .output()
        .unwrap();
    let observed = String::from_utf8(inherited.stdout).unwrap();
    assert!(
        inherited.status.success() && observed.contains("1 passed; 0 failed; 0 ignored"),
        "{observed}"
    );
    let (mut cmd, _parent) = compute("onlyalpha-research-compute");
    let (shared, _writer) = std::io::pipe().unwrap();
    let (closed, writer) = std::io::pipe().unwrap();
    drop(writer);
    let (dirty, mut retained) = std::io::pipe().unwrap();
    retained.write_all(b"x").unwrap();
    for output in [
        cmd.current_dir(std::env::current_dir().unwrap())
            .output()
            .unwrap(),
        cmd.current_dir("/").stderr(Stdio::null()).output().unwrap(),
        cmd.stderr(Stdio::piped()).output().unwrap(),
        cmd.stderr(closed).output().unwrap(),
        cmd.stderr(dirty).output().unwrap(),
        cmd.stderr(shared.try_clone().unwrap())
            .stdin(shared)
            .output()
            .unwrap(),
    ] {
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
    }
    for (inherited, data) in [
        (true, vec![]),
        (false, u32::MAX.to_be_bytes().to_vec()),
        (false, vec![0, 0, 0, 2, b'{']),
        (false, vec![0, 0, 0, 2, b'{', b'}', 0]),
    ] {
        let (mut cmd, _parent) = compute("onlyalpha-research-compute");
        if inherited {
            cmd.env("ONLYALPHA_POSTGRES_DSN", "invalid");
        }
        let mut child = cmd.spawn().unwrap();
        child.stdin.take().unwrap().write_all(&data).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        if inherited {
            assert!(output.stdout.is_empty());
        } else {
            assert_eq!(
                output.stdout,
                [0, 0, 0, 4, b'n', b'u', b'l', b'l'],
                "{data:?}"
            );
        }
    }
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

#[cfg(target_os = "macos")]
#[test]
fn compute_pipe_stops_when_parent_watch_is_lost() {
    use rustix::process::{Pid, Signal, WaitOptions, kill_process, waitpid};
    use std::{
        io::{Read, Write},
        os::unix::process::ExitStatusExt,
        sync::mpsc,
        time::Duration,
    };
    let image = code_directory_hash(env!("CARGO_BIN_EXE_OnlyAlpha").as_ref());
    let other = code_directory_hash(&std::env::current_exe().unwrap());
    assert_ne!(image, other);
    for (name, pause, unexpected_data) in [
        ("onlyalpha-research-compute", false, false),
        ("onlyalpha-backtest-validation", true, false),
        ("onlyalpha-backtest-compute", false, true),
    ] {
        let (mut cmd, mut parent) = compute(name);
        let mut child = cmd.spawn().unwrap();
        let mut handshake = [0; 8];
        let mut output = child.stdout.take().unwrap();
        output.read_exact(&mut handshake).unwrap();
        assert_eq!(&handshake, b"\0\0\0\x04null");
        let pid = Pid::from_child(&child);
        // 故意保持输入端开放。wait 不能自行关掉它，使断管反例因为请求 EOF 而通过。
        let input = child.stdin.take().unwrap();
        assert!(child.try_wait().unwrap().is_none());
        // 在原句柄尚未 wait 时按活进程核对。先收集结果，等回收完毕再断言。
        let checks = [(&image, 0), (&other, 3), (&image, 0)].map(|(hash, expected)| {
            let result = Command::new("/usr/bin/codesign")
                .env_clear()
                .env("LC_ALL", "C")
                .args(["--verify", "--verbose=2"])
                .arg(format!("-R=cdhash H\"{hash}\""))
                .arg(child.id().to_string())
                .output();
            (result, expected)
        });
        if pause {
            kill_process(pid, Signal::STOP).unwrap();
            let (observed, status) = waitpid(Some(pid), WaitOptions::UNTRACED).unwrap().unwrap();
            assert_eq!(observed, pid);
            assert_eq!(status.stopping_signal(), Some(Signal::STOP.as_raw()));
        }
        if unexpected_data {
            parent.write_all(b"x").unwrap();
        } else {
            drop(parent);
        }
        if pause {
            kill_process(pid, Signal::CONT).unwrap();
        }
        let (send, receive) = mpsc::sync_channel(1);
        let owner = std::thread::spawn(move || send.send(child.wait()).unwrap());
        let result = receive.recv_timeout(Duration::from_secs(5));
        drop(input);
        owner.join().unwrap();
        assert_eq!(
            result.unwrap().unwrap().signal(),
            Some(Signal::KILL.as_raw())
        );
        assert_eq!(output.read(&mut [0]).unwrap(), 0);
        for (result, expected) in checks {
            let check = result.unwrap();
            assert_eq!(check.status.code(), Some(expected), "{check:?}");
            assert!(check.stdout.is_empty());
            let report = std::str::from_utf8(&check.stderr).unwrap();
            let last = if expected == 0 {
                format!("{pid}: explicit requirement satisfied")
            } else {
                "test-requirement: code failed to satisfy specified code requirement(s)".to_owned()
            };
            assert_eq!(
                report,
                format!(
                    "{pid}: dynamically valid\n{pid}: valid on disk\n\
                     {pid}: satisfies its Designated Requirement\n{last}\n"
                )
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[path = "../../src/worker/pipe/linux.rs"]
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

#[cfg(target_os = "linux")]
#[test]
fn compute_pipe_stops_when_parent_watch_is_lost() {
    use rustix::process::{
        Pid, PidfdFlags, Signal, WaitOptions, pidfd_open, pidfd_send_signal, waitpid,
    };
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;
    use std::sync::mpsc;
    use std::time::Duration;

    if controlled_child() {
        linux::verify_parent_and_pipes().unwrap();
        std::io::stdout().write_all(b"\nPIPES_VERIFIED\n").unwrap();
        std::thread::park();
        panic!("计算进程失去创建线程后仍在执行");
    }
    // Linux 将 PDEATHSIG 绑定到创建子进程的线程。移交原句柄后才允许创建线程退出，
    // 观察者始终持有输入写端，因此 EOF 不能替代父死信号。
    for paused in [false, true] {
        let (send, receive) = mpsc::sync_channel(0);
        let (leave, hold) = mpsc::sync_channel(0);
        let parent = std::thread::spawn(move || {
            let child = linux_child("compute_pipe_stops_when_parent_watch_is_lost")
                .spawn()
                .unwrap();
            send.send(child).unwrap();
            hold.recv().unwrap();
        });
        let mut child = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        let pid = Pid::from_child(&child);
        let fd = pidfd_open(pid, PidfdFlags::empty()).unwrap();
        let input = child.stdin.take().unwrap();
        ready(&mut child);
        if paused {
            pidfd_send_signal(&fd, Signal::STOP).unwrap();
            let (observed, state) = waitpid(Some(pid), WaitOptions::UNTRACED).unwrap().unwrap();
            assert_eq!(observed, pid);
            assert_eq!(state.stopping_signal(), Some(Signal::STOP.as_raw()));
        }
        assert!(child.try_wait().unwrap().is_none());
        leave.send(()).unwrap();
        parent.join().unwrap();
        let (send, receive) = mpsc::sync_channel(1);
        let owner = std::thread::spawn(move || send.send(child.wait_with_output()).unwrap());
        let closed = receive
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        owner.join().unwrap();
        assert_eq!(closed.status.signal(), Some(Signal::KILL.as_raw()));
        assert!(closed.stdout.is_empty());
        drop(input);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn compute_pipe_rejects_unframed_requests_and_cannot_inherit_credentials() {
    use rustix::io::{FdFlags, fcntl_dupfd_cloexec, fcntl_setfd};
    use std::{io::Write, os::unix::process::CommandExt, process::Stdio};
    let test = "compute_pipe_rejects_unframed_requests_and_cannot_inherit_credentials";
    if controlled_child() {
        linux::verify_parent_and_pipes().unwrap();
        std::io::stdout().write_all(b"\nPIPES_VERIFIED\n").unwrap();
        return;
    }
    let mut valid = linux_child(test).spawn().unwrap();
    ready(&mut valid);
    assert!(valid.wait().unwrap().success());
    let (shared, writer) = std::io::pipe().unwrap();
    for invalid in [
        linux_child(test).current_dir("/tmp").output().unwrap(),
        linux_child(test).stderr(Stdio::piped()).output().unwrap(),
        linux_child(test)
            .stdin(shared)
            .stdout(writer)
            .output()
            .unwrap(),
    ] {
        assert!(!invalid.status.success());
    }
    let extra = fcntl_dupfd_cloexec(std::fs::File::open("/dev/null").unwrap(), 100).unwrap();
    fcntl_setfd(&extra, FdFlags::empty()).unwrap();
    let inherited = linux_child(test).output().unwrap();
    drop(extra);
    assert!(!inherited.status.success());
    for name in [
        "onlyalpha-research-compute",
        "onlyalpha-backtest-validation",
        "onlyalpha-backtest-compute",
    ] {
        for inherited in [false, true] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"));
            cmd.arg0(name)
                .current_dir("/")
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            if inherited {
                cmd.env("ONLYALPHA_POSTGRES_DSN", "invalid");
            }
            let output = cmd.output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
        }
    }
    for data in [
        u32::MAX.to_be_bytes().to_vec(),
        vec![0, 0, 0, 2, b'{'],
        vec![0, 0, 0, 2, b'{', b'}', 0],
    ] {
        assert!(frame::read_frame(&mut data.as_slice(), frame::INPUT, true).is_err());
    }
}

#[cfg(target_os = "linux")]
#[path = "../../src/worker/pipe/frame.rs"]
mod frame;
#[cfg(target_os = "linux")]
use onlyalpha::runtime_generation::Error;
#[cfg(target_os = "linux")]
#[path = "../../src/worker/research/panel.rs"]
mod panel;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn compute_pipe_replays_frozen_short_window_without_execution_authority() {
    use onlyalpha_calculation::factor_expr::FactorExpr;
    use onlyalpha_json::{encode_record, json, parse_record};
    use onlyalpha_runtime::research::time_series::{Sampling, Study};
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let bar = 60_000_000_000_i64;
    let factor = FactorExpr::compile("Mean($close, 3)").unwrap();
    let study = Study::new(
        3 * bar,
        13 * bar,
        bar,
        1,
        Sampling {
            expected_block_length: 5,
            replicates: 4096,
            confidence_bps: 9500,
            seed: [13; 32],
        },
    )
    .unwrap();
    // CLI 测试映像和正式程序不同。使用同映像的私有子进程验证 Linux 管道与
    // 原计算、末帧和 EOF，不给产品 CLI 增加跳过安装或 Generation 的执行入口。
    #[cfg(target_os = "linux")]
    if controlled_child() {
        linux::verify_parent_and_pipes().unwrap();
        std::io::stdout().write_all(b"\nPIPES_VERIFIED\n").unwrap();
        let request = frame::read_frame(&mut std::io::stdin().lock(), frame::INPUT, true).unwrap();
        assert_eq!(request["protocol"], frame::VERSION);
        let digest =
            onlyalpha_wasm_host::sha256_hex(&frame::encode(&request, frame::INPUT).unwrap());
        let result = panel::compute(&request["input"], &study).map(|value| value.into_members());
        let done = frame::write_research_result(&mut std::io::stdout().lock(), &digest, result);
        std::process::exit(i32::from(done.is_err()));
    }
    let rows = [
        "8", "8", "8", "16", "32", "16", "8", "32", "16", "8", "4", "8",
    ]
    .into_iter()
    .zip(1..)
    .map(|(v, n)| json!([n * bar, v]))
    .collect::<Vec<_>>();
    let request = json!({
        "protocol":"ONLYALPHA_TIME_SERIES_PIPE_V1",
        "scope":{"run":"b1010000-0000-4000-8000-000000000001","number":1,
            "attempt":"b1010000-0000-4000-8000-000000000002",
            "worker":"b1010000-0000-4000-8000-000000000003",
            "generation":"ab".repeat(32),"binding":"fe".repeat(32)},
        "input":{"instrument":"PROBE.ONLYALPHA","rows":rows,"warmup":2,
            "snapshot":"13".repeat(32),"revision":"14".repeat(32),"expression":factor.source(),
            "graph":factor.fingerprint(),"observations_start_ns":3*bar,"observations_end_ns":13*bar,
            "forecast_bars":1,"study":study.to_record(),
            "sampling":{"expected_block_length":5,"replicates":4096,"confidence_bps":9500,"seed":"0d".repeat(32)}}
    });
    let mut prior = None;
    for number in [1, 2, 3] {
        let mut frame = request.clone();
        frame["scope"]["number"] = json!(number);
        frame["scope"]["attempt"] = json!(format!("b1010000-0000-4000-8000-{number:012}"));
        if number == 3 {
            frame["input"]["rows"][2][0] = json!(bar);
        }
        let bytes = encode_record(&frame, 1024 * 1024).unwrap();
        #[cfg(target_os = "macos")]
        let (mut cmd, _parent) = compute("onlyalpha-research-compute");
        #[cfg(target_os = "linux")]
        let mut cmd =
            linux_child("compute_pipe_replays_frozen_short_window_without_execution_authority");
        let mut child = cmd.spawn().unwrap();
        #[cfg(target_os = "linux")]
        ready(&mut child);
        let mut input = child.stdin.take().unwrap();
        input
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .unwrap();
        input.write_all(&bytes).unwrap();
        drop(input);
        let out = child.wait_with_output().unwrap();
        #[cfg(target_os = "macos")]
        let wire = out.stdout.strip_prefix(b"\0\0\0\x04null").unwrap();
        #[cfg(target_os = "linux")]
        let wire = out.stdout.as_slice();
        assert!(wire.len() >= 4, "缺少终结帧长度");
        assert_eq!(
            u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize,
            wire.len() - 4
        );
        let response = parse_record(&wire[4..], 4 * 1024 * 1024).unwrap();
        let digest = Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(response["request_sha256"], digest);
        assert_eq!(response["end"], true);
        if number == 3 {
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(
                response,
                json!({
                    "protocol":"ONLYALPHA_TIME_SERIES_PIPE_V1",
                    "request_sha256":digest,"error":"RESEARCH_EXECUTION_REJECTED","end":true
                })
            );
            continue;
        }
        assert!(out.status.success());
        let members = &response["members"];
        assert_eq!(members.as_object().unwrap().len(), 4);
        assert_eq!(members["CALCULATION_VALUES"][2]["feature"], "8");
        assert_eq!(members["CALCULATION_VALUES"][2]["target"], "1");
        assert_eq!(members["STATISTICS"].as_array().unwrap().len(), 2);
        if let Some(first) = prior.replace(members.clone()) {
            assert_eq!(first, *members);
        }
    }
}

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

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn research_operator_checks_both_pipes_before_credentials() {
    use std::process::Stdio;
    for (input, output) in [(false, true), (true, false), (true, true)] {
        let endpoint = |pipe| if pipe { Stdio::piped() } else { Stdio::null() };
        let response = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"))
            .env_clear()
            .args(["research", "operator"])
            .stdin(endpoint(input))
            .stdout(endpoint(output))
            .output()
            .unwrap();
        let (status, error) = if input && output {
            (1, "Research operator 配置或授权无效。")
        } else {
            (
                2,
                "Research operator 需要受支持的本机平台和继承的标准输入输出管道。",
            )
        };
        assert_eq!(response.status.code(), Some(status));
        assert!(response.stdout.is_empty());
        assert_eq!(
            String::from_utf8(response.stderr).unwrap().trim_end(),
            error
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn deployment_mutations_require_isolation_but_observation_uses_the_operator() {
    let generation = "a".repeat(64);
    let operation = "c14cc270-d1a5-4b87-8c42-3bc0c44437ac";
    let integration = "36b89a0d-7d17-4255-8b20-a314b41a3db4";
    let check = |arguments: &[&str], error: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"))
            .env_clear()
            .env("ONLYALPHA_SEMANTIC_STORE_ROOT", env!("CARGO_MANIFEST_DIR"))
            .arg("runtime-generation")
            .args(arguments)
            .output()
            .expect("启动部署操作");
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim_end(), error);
    };
    let denied = "BACKTEST_DEPLOYMENT_ISSUER_DENIED";
    check(&["issue-backtest-release", &generation], denied);
    for verb in ["grant-backtest-source", "revoke-backtest-source"] {
        check(
            &[
                verb,
                operation,
                "research",
                integration,
                &generation,
                "BINANCE",
                "test",
                "BTCUSDT",
            ],
            denied,
        );
    }
    let unavailable = "RESEARCH_RUNTIME_UNAVAILABLE";
    check(&["observe-backtest-release", &generation], unavailable);
    check(&["observe-backtest-source", operation], unavailable);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn worker_denies_unsupported_image_before_opening_business_connections() {
    let output = invoke(&["worker"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim(),
        expected_unbound_image_error()
    );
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn unbound_executable_cannot_publish_linux_runtime_descriptor() {
    let output = invoke(&["--describe-native-runtime"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8(output.stderr).expect("错误输出使用 UTF-8");
    assert_eq!(error.trim_end(), expected_unbound_image_error());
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
