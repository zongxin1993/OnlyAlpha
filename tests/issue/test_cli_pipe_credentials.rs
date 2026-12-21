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
