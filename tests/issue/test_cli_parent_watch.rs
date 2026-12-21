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
