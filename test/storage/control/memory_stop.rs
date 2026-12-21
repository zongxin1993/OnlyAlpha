//! 只允许通过本机功能入口执行。独立看护不持有数据库配置或业务管道。
use crate::{report, required, supervision::lifecycle::Dispatch};
use rustix::process::{self, Pid, Signal, WaitOptions, kill_process};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixStream,
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};

const NAME: &str = "control::memory_stop_prevents_restart";
const REFUSE: &str = "controlled-term-refusal";
const PERIOD: Duration = Duration::from_millis(500);
const LIMIT: Duration = Duration::from_secs(2);

fn remaining(end: Instant) -> io::Result<Duration> {
    end.checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(io::ErrorKind::TimedOut.into())
}

fn receive(stream: &mut UnixStream, mut frame: &mut [u8], end: Instant) -> io::Result<()> {
    while !frame.is_empty() {
        stream.set_read_timeout(Some(remaining(end)?))?;
        match stream.read(frame) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => frame = &mut frame[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                remaining(end)?;
            }
            Err(e) => return Err(e),
        }
    }
    remaining(end).map(|_| ())
}

#[derive(Debug, PartialEq)]
enum Stop {
    Revoked,
    Mismatch,
    Lost,
    Expired([u8; 25]),
}

struct Watch {
    channel: UnixStream,
    identity: [u8; 32],
    sequence: u32,
    child: u32,
}

impl Watch {
    fn exchange(&mut self, kind: u8) -> Result<Instant, Stop> {
        let mut request = [0; 25];
        request[0] = kind;
        request[1..5].copy_from_slice(&self.sequence.to_be_bytes());
        request[5..9].copy_from_slice(&self.child.to_be_bytes());
        getrandom::fill(&mut request[9..]).unwrap();
        self.sequence += 1;
        let end = Instant::now() + LIMIT;
        self.channel.write_all(&request).map_err(|_| Stop::Lost)?;
        if kind == b'H' {
            let binding = Sha256::new()
                .chain_update(self.identity)
                .chain_update(request)
                .finalize();
            request[9..].copy_from_slice(&binding[..16]);
        }
        let mut response = [0; 25];
        match receive(&mut self.channel, &mut response, end) {
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Err(Stop::Expired(request)),
            Err(_) => Err(Stop::Lost),
            Ok(()) if response == request => Ok(end),
            Ok(()) if response[0] == b'X' && response[1..] == request[1..] => Err(Stop::Revoked),
            Ok(()) => Err(Stop::Mismatch),
        }
    }

    // 唯一启动许可与定时确认分离。主线程即使卡在创建或等待，也不能代答心跳。
    fn run(&mut self, start: &Dispatch, bound: mpsc::Receiver<u32>) -> Result<(), Stop> {
        self.exchange(b'H')?;
        let until = self.exchange(b'P')?;
        assert!(start.grant(until));
        assert!(!start.grant(until));
        let mut next = Instant::now() + PERIOD;
        loop {
            let delay = next.saturating_duration_since(Instant::now());
            if self.child == 0 {
                match bound.recv_timeout(delay) {
                    Ok(pid) => {
                        self.child = pid;
                        self.exchange(b'B')?;
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Stop::Lost),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            } else if !delay.is_zero() {
                // 空闲期间的 EOF、预发或异常数据也须停派。
                match receive(&mut self.channel, &mut [0], next) {
                    Err(e) if e.kind() == io::ErrorKind::TimedOut => {}
                    _ => return Err(Stop::Lost),
                }
            }
            next = Instant::now() + PERIOD;
            self.exchange(b'T')?;
        }
    }
}

// 信号与 wait 始终由未回收 Child 的唯一所有者执行。异常路径也不能遗留暂停的进程。
struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn launch(scenario: &str) -> Owned {
    let mut command = if scenario == "refuse" {
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .arg0(REFUSE)
            .args(["--exact", NAME, "--test-threads=1"]);
        command
    } else {
        Command::new("/bin/cat")
    };
    let mut owner = Owned(
        command
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    if scenario == "refuse" {
        read_marker(&mut owner.0, b'R');
    } else if scenario == "paused" {
        let pid = Pid::from_child(&owner.0);
        kill_process(pid, Signal::STOP).unwrap();
        let (observed, state) = process::waitpid(Some(pid), WaitOptions::UNTRACED)
            .unwrap()
            .unwrap();
        assert_eq!(observed, pid);
        assert_eq!(state.stopping_signal(), Some(Signal::STOP.as_raw()));
    }
    owner
}

fn read_marker(child: &mut Child, expected: u8) {
    let mut marker = [0];
    child
        .stderr
        .as_mut()
        .unwrap()
        .read_exact(&mut marker)
        .unwrap();
    assert_eq!(marker[0], expected);
}

fn drain(child: &mut Child, scenario: &str) {
    let pid = Pid::from_child(child);
    assert!(child.try_wait().unwrap().is_none());
    if scenario != "normal" {
        kill_process(pid, Signal::TERM).unwrap();
        if scenario == "paused" {
            kill_process(pid, Signal::CONT).unwrap();
        } else if scenario == "refuse" {
            // 原对象收到 TERM 后仍未退出，不能凭已发信号释放。
            read_marker(child, b'T');
            assert!(child.try_wait().unwrap().is_none());
            child.stdin.as_mut().unwrap().write_all(b"finish").unwrap();
        }
    }
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    if matches!(scenario, "normal" | "refuse") {
        assert!(status.success());
    } else {
        assert_eq!(status.signal(), Some(Signal::TERM.as_raw()));
    }
    assert!(matches!(
        process::waitpid(Some(pid), WaitOptions::NOHANG),
        Err(rustix::io::Errno::CHILD)
    ));
}

// 撤销 Dispatch 不能收回已经进入接收队列的许可。创建之前还要在同一把锁下
// 确认未停派。登记后即使发生停止，原所有者仍须接收并排空创建结果。
#[derive(Default)]
struct LaunchBarrier {
    stopped: bool,
    in_flight: bool,
}

impl LaunchBarrier {
    fn begin(&mut self, deadline: Instant) -> bool {
        if self.stopped || self.in_flight || Instant::now() >= deadline {
            return false;
        }
        self.in_flight = true;
        true
    }
}

fn exercise(mut watch: Watch, scenario: &str) {
    let barrier = Mutex::new(LaunchBarrier::default());
    let (start, permit) = Dispatch::new(Instant::now() + crate::WAIT);
    let (next, restart) = Dispatch::new(Instant::now() + crate::WAIT);
    let (tx, rx) = mpsc::sync_channel(1);
    let (stopping, stopped) = mpsc::sync_channel(1);
    let mut owned = None;
    let reason = std::thread::scope(|scope| {
        let thread = scope.spawn(|| {
            let reason = watch.run(&start, rx).unwrap_err();
            barrier.lock().unwrap().stopped = true;
            next.revoke();
            start.revoke();
            stopping.send(()).unwrap();
            reason
        });
        if scenario == "queued" {
            stopped.recv_timeout(crate::WAIT).unwrap();
            let deadline = permit.blocking_recv().unwrap();
            assert!(Instant::now() < deadline);
            assert!(!barrier.lock().unwrap().begin(deadline));
        } else if let Ok(deadline) = permit.blocking_recv() {
            assert!(barrier.lock().unwrap().begin(deadline));
            let child = launch(scenario);
            tx.send(child.0.id()).unwrap();
            owned = Some(child);
        }
        thread.join().unwrap()
    });
    let id = owned.as_ref().map_or(0, |child| child.0.id());
    if let Some(mut child) = owned {
        drain(&mut child.0, scenario);
    }
    assert_eq!(
        id == 0,
        matches!(scenario, "wrong_binding" | "late_grant" | "queued")
    );
    let mut gate = barrier.into_inner().unwrap();
    assert!(gate.stopped);
    assert_eq!(gate.in_flight, id != 0);
    assert!(!gate.begin(Instant::now() + LIMIT));
    assert_eq!(watch.child, id);
    match (scenario, reason) {
        ("wrong_binding" | "replay", Stop::Mismatch) | ("broken", Stop::Lost) => {}
        ("late_grant" | "missed", Stop::Expired(frame)) => {
            watch.channel.write_all(b"!").unwrap();
            let mut late = [0; 25];
            receive(&mut watch.channel, &mut late, Instant::now() + LIMIT).unwrap();
            assert_eq!(late, frame);
        }
        (
            "normal" | "paused" | "refuse" | "front_exit" | "reconnect" | "log_failure" | "queued",
            Stop::Revoked,
        ) => {}
        other => panic!("停验原因错误 {other:?}"),
    }
    if scenario == "reconnect" {
        assert!(UnixStream::connect(Path::new(&required("OA_STOP_DIR")).join(scenario)).is_err());
    }
    assert!(!start.grant(Instant::now() + LIMIT));
    assert!(!next.grant(Instant::now() + LIMIT));
    assert!(restart.blocking_recv().is_err());
    watch.channel.write_all(b"R").unwrap();
    watch.channel.write_all(&id.to_be_bytes()).unwrap();
    report(format_args!("stopped {scenario} {id}"));
}

#[cfg_attr(target_os = "macos", test)]
pub(super) fn memory_stop_prevents_restart() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    if env::args().next().as_deref() == Some(REFUSE) {
        use tokio::signal::unix::{SignalKind, signal};
        runtime.block_on(async {
            let mut term = signal(SignalKind::terminate()).unwrap();
            io::stderr().write_all(b"R").unwrap();
            tokio::time::timeout(crate::WAIT, term.recv())
                .await
                .unwrap()
                .unwrap();
            io::stderr().write_all(b"T").unwrap();
        });
        let mut release = [0; 6];
        io::stdin().read_exact(&mut release).unwrap();
        assert_eq!(&release, b"finish");
        return;
    }
    let root = required("OA_STOP_DIR");
    let root = Path::new(&root);
    assert_eq!(root.canonicalize().unwrap(), root);
    #[cfg(target_os = "macos")]
    assert_eq!(root.parent(), Some(Path::new("/private/tmp")));
    #[cfg(target_os = "linux")]
    assert_eq!(root.parent(), Some(Path::new("/tmp")));
    let uid = process::geteuid().as_raw();
    let meta = root.symlink_metadata().unwrap();
    assert!(meta.is_dir() && meta.uid() == uid && meta.mode() & 0o7777 == 0o700);
    let batch = required("OA_STOP_BATCH");
    onlyalpha::admission::CommandId::parse(&batch).unwrap();
    let nonce = required("OA_STOP_NONCE");
    assert_eq!(nonce.len(), 32);
    assert!(
        nonce
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    let parent: i32 = required("OA_STOP_PARENT").parse().unwrap();
    assert!(parent > 1 && std::process::id() > 1);
    assert_eq!(process::getpgrp(), process::getpid());
    let mut file = fs::File::open(env::current_exe().unwrap()).unwrap();
    let mut hash = Sha256::new();
    let mut block = [0; 32768];
    loop {
        let n = file.read(&mut block).unwrap();
        if n == 0 {
            break;
        }
        hash.update(&block[..n]);
    }
    let target: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(target, required("OA_STOP_TARGET"));
    for scenario in [
        "wrong_binding",
        "late_grant",
        "queued",
        "normal",
        "front_exit",
        "broken",
        "missed",
        "paused",
        "refuse",
        "replay",
        "reconnect",
        "log_failure",
    ] {
        let path = root.join(scenario);
        let meta = path.symlink_metadata().unwrap();
        assert!(meta.file_type().is_socket() && meta.uid() == uid);
        let stream = runtime
            .block_on(tokio::net::UnixStream::connect(&path))
            .unwrap();
        let peer = stream.peer_cred().unwrap();
        assert_eq!(peer.uid(), uid);
        assert_eq!(peer.pid(), Some(parent));
        assert_eq!(process::getppid().unwrap().as_raw_pid(), parent);
        let mut channel = stream.into_std().unwrap();
        channel.set_nonblocking(false).unwrap();
        channel.set_write_timeout(Some(LIMIT)).unwrap();
        let pid = std::process::id();
        let identity = format!("{NAME} {batch} {nonce} {parent} {pid} {target} {scenario}");
        let identity: [u8; 32] = Sha256::digest(identity).into();
        channel.write_all(&identity).unwrap();
        exercise(
            Watch {
                channel,
                identity,
                sequence: 0,
                child: 0,
            },
            scenario,
        );
    }
}
