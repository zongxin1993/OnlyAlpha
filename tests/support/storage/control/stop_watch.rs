//! 独立 rustc 引导的无业务看护。每次只允许一个固定样本。
#![forbid(unsafe_code)]

use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::{fs::MetadataExt, process::CommandExt},
    process::{self, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(2);
const PERIOD: Duration = Duration::from_millis(500);
const IMAGE: &str = "/stop-watch";
const READY: &[u8] = b"sample ready\n";
const END: &[u8] = b"sample eof\n";
type Frame = [u8; 114];

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn require(ok: bool) -> io::Result<()> {
    if ok { Ok(()) } else { Err(invalid()) }
}

fn remaining(end: Instant) -> io::Result<Duration> {
    end.checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn identity(pid: u32, parent: u32, group: u32) -> io::Result<()> {
    let dir = format!("/proc/{pid}");
    let stat = fs::read_to_string(format!("{dir}/stat"))?;
    let fields: Vec<_> = stat.split_whitespace().collect();
    let image = fs::metadata(IMAGE)?;
    let actual = fs::metadata(format!("{dir}/exe"))?;
    require(
        pid > 1
            && fields.len() >= 22
            && fields[0] == pid.to_string()
            && fields[2] != "Z"
            && fields[3] == parent.to_string()
            && fields[4] == group.to_string()
            && fs::metadata(dir)?.uid() == 65534
            && (image.dev(), image.ino()) == (actual.dev(), actual.ino()),
    )
}

fn group() -> io::Result<u32> {
    fs::read_to_string("/proc/self/stat")?
        .split_whitespace()
        .nth(4)
        .and_then(|v| v.parse().ok())
        .ok_or_else(invalid)
}

fn sample() -> io::Result<()> {
    let pid = process::id();
    require(group()? == pid)?;
    io::stdout().write_all(READY)?;
    let mut input = [0];
    require(io::stdin().read(&mut input)? == 0)?;
    io::stderr().write_all(END)
}

// 阻塞的 stdio 永远不持有许可或 Child。输入和输出各只容纳一帧。
struct Wire {
    incoming: Receiver<io::Result<Frame>>,
    outgoing: SyncSender<Frame>,
    sent: Receiver<io::Result<()>>,
    frame: Frame,
    sequence: u32,
    expires: Instant,
    tree: bool,
    released: bool,
    dequeued: Option<Frame>,
}

impl Wire {
    fn connect(expires: Instant, tree: bool) -> io::Result<Self> {
        let (input, incoming) = mpsc::sync_channel(0);
        thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            loop {
                let mut frame: Frame = [0; 114];
                let result = stdin.read_exact(&mut frame).map(|_| frame);
                let failed = result.is_err();
                if input.send(result).is_err() || failed {
                    return;
                }
            }
        });
        let (outgoing, output) = mpsc::sync_channel::<Frame>(1);
        let (ack, sent) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut stdout = io::stdout().lock();
            for frame in output {
                let result = stdout.write_all(&frame).and_then(|_| stdout.flush());
                if ack.send(result).is_err() {
                    return;
                }
            }
        });
        let mut frame = incoming
            .recv_timeout(remaining(expires)?)
            .map_err(|_| invalid())??;
        require(
            &frame[..10] == b"OA01MI\0\0\0\0"
                && frame[106..] == [0; 8]
                && hex(&frame[10..42])
                    == env::var(if tree {
                        "OA_TREE_BINDING"
                    } else {
                        "OA_STOP_BINDING"
                    })
                    .map_err(|_| invalid())?
                && hex(&frame[42..48]) == fs::read_to_string("/etc/hostname")?.trim()
                && frame[74..90] != [0; 16]
                && frame[90..106] != [0; 16],
        )?;
        frame[106..110].copy_from_slice(&process::id().to_be_bytes());
        Ok(Self {
            incoming,
            outgoing,
            sent,
            frame,
            sequence: 0,
            expires,
            tree,
            released: false,
            dequeued: None,
        })
    }

    fn idle(&self, until: Instant) -> io::Result<()> {
        match self
            .incoming
            .recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
            _ => Err(invalid()),
        }
    }

    fn request(&mut self, action: u8, child: u32) -> io::Result<(u8, Instant)> {
        self.idle(Instant::now())?;
        let deadline = self.expires.min(Instant::now() + LIMIT);
        self.sequence = self.sequence.checked_add(1).ok_or_else(invalid)?;
        require(self.sequence <= 128)?;
        self.frame[4] = b'L';
        self.frame[5] = action;
        self.frame[6..10].copy_from_slice(&self.sequence.to_be_bytes());
        fs::File::open("/dev/urandom")?.read_exact(&mut self.frame[90..106])?;
        self.frame[110..].copy_from_slice(&child.to_be_bytes());
        self.outgoing.try_send(self.frame).map_err(|_| invalid())?;
        self.sent
            .recv_timeout(remaining(deadline)?)
            .map_err(|_| invalid())??;
        let reply = match self.incoming.recv_timeout(remaining(deadline)?) {
            Ok(Ok(frame)) => frame,
            Ok(Err(error)) => {
                if self.tree {
                    tree::log(format!("input_closed {}\n", char::from(action)))?;
                } else {
                    writeln!(io::stderr(), "input_closed {}", char::from(action))?;
                }
                return Err(error);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                require(Instant::now() >= deadline)?;
                if self.tree {
                    tree::log(format!("expired {}\n", char::from(action)))?;
                } else {
                    writeln!(io::stderr(), "expired {}", char::from(action))?;
                }
                return Err(io::ErrorKind::TimedOut.into());
            }
            Err(_) => return Err(invalid()),
        };
        self.frame[4] = b'M';
        let decision = reply[5];
        if self.tree && action == b'C' && self.dequeued == Some(reply) {
            remaining(deadline)?;
            tree::log("replay C\n".to_owned())?;
            return Err(invalid());
        }
        self.frame[5] = decision;
        require(
            self.frame == reply
                && (action == decision
                    || decision == b'X'
                    || (action == b'T'
                        && ((decision == b'F' && !self.released)
                            || (self.tree && decision == b'D' && self.released)))),
        )?;
        remaining(deadline)?;
        if self.tree {
            if decision == b'A' {
                self.dequeued = Some(reply);
            }
            if decision == b'F' {
                self.released = true;
            }
            if decision == b'X' {
                tree::log(format!("revoked {}\n", char::from(action)))?;
            }
        }
        Ok((decision, deadline))
    }

    fn confirm(&mut self, action: u8, pid: u32) -> io::Result<Instant> {
        let (decision, end) = self.request(action, pid)?;
        require(decision == action)?;
        Ok(end)
    }
}

fn drain(mut pipe: impl Read, expected: &[u8]) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut pipe).take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        io::copy(&mut pipe, &mut io::sink())?;
        return Err(invalid());
    }
    require(bytes == expected)?;
    Ok(bytes)
}

fn hold(wire: &mut Wire, pid: u32) -> io::Result<()> {
    identity(pid, process::id(), pid)?;
    wire.confirm(b'B', pid)?;
    loop {
        let start = Instant::now();
        identity(pid, process::id(), pid)?;
        match wire.request(b'T', pid)?.0 {
            b'F' => return Ok(()),
            b'T' => wire.idle(start + PERIOD)?,
            _ => return Err(invalid()),
        }
    }
}

fn memory(stage: &str) -> io::Result<()> {
    sample_memory(stage, false)
}

fn sample_memory(stage: &str, tree: bool) -> io::Result<()> {
    fn field(name: &str) -> io::Result<u64> {
        fs::read_to_string(format!("/sys/fs/cgroup/memory.{name}"))?
            .trim()
            .parse()
            .map_err(|_| invalid())
    }
    let cap = field("max")?;
    let current = field("current")?;
    let peak = field("peak")?;
    let events = fs::read_to_string("/sys/fs/cgroup/memory.events")?;
    let mem = fs::read_to_string("/proc/meminfo")?;
    let mut available = mem.lines().filter_map(|s| s.strip_prefix("MemAvailable:"));
    let line = available.next().ok_or_else(invalid)?;
    let kib = line
        .trim()
        .strip_suffix(" kB")
        .ok_or_else(invalid)?
        .parse::<u64>()
        .map_err(|_| invalid())?;
    require(available.next().is_none() && events.len() <= 512)?;
    if tree {
        let total = mem
            .lines()
            .find_map(|s| s.strip_prefix("MemTotal:"))
            .and_then(|s| s.split_whitespace().next())
            .ok_or_else(invalid)?;
        require(
            total.len() <= 16
                && total.bytes().all(|b| b.is_ascii_digit())
                && kib.to_string().len() <= 16,
        )?;
        tree::log(format!(
            "memory {stage} {cap} {current} {peak} {kib} {} {total}\n",
            tree::base64(events.as_bytes(), 512)?
        ))?;
    } else {
        writeln!(
            io::stderr(),
            "memory {stage} {cap} {current} {peak} {kib} {}",
            hex(events.as_bytes())
        )?;
    }
    require(
        cap == (if tree { 640 } else { 384 }) << 20
            && current > 0
            && current <= peak
            && peak < cap
            && kib > cap / 1024,
    )?;
    let mut keys = std::collections::BTreeSet::new();
    for line in events.lines() {
        let (name, value) = line.split_once(' ').ok_or_else(invalid)?;
        require(keys.insert(name) && value == "0")?;
    }
    for key in ["low", "high", "max", "oom", "oom_kill", "oom_group_kill"] {
        require(keys.contains(key))?;
    }
    Ok(())
}

fn run_watch() -> io::Result<()> {
    memory("ready")?;
    let result = supervise();
    memory("exit")?;
    writeln!(
        io::stderr(),
        "end {}",
        if result.is_ok() { "ok" } else { "rejected" }
    )?;
    result
}

fn supervise() -> io::Result<()> {
    let expires = Instant::now() + Duration::from_secs(55);
    let pgid = group()?;
    identity(process::id(), 1, pgid)?;
    let mut wire = Wire::connect(expires, false)?;
    wire.confirm(b'H', 0)?;
    let permit = wire.confirm(b'P', 0)?;
    // P 排队，A 确认出队，C 登记在途。只有本线程能消费，任何错误都永久退出。
    wire.confirm(b'A', 0)?;
    remaining(permit)?;
    wire.confirm(b'C', 0)?;
    identity(process::id(), 1, pgid)?;
    wire.idle(Instant::now())?;
    remaining(permit)?;
    let mut child = Command::new(IMAGE)
        .arg("sample")
        .env_clear()
        .current_dir("/")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let created = writeln!(io::stderr(), "spawn {pid}");
    let (Some(mut out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        drop(child.stdin.take());
        child.wait()?;
        return Err(invalid());
    };
    let (ready, started) = mpsc::sync_channel(1);
    let stdout = thread::Builder::new().spawn(move || {
        let mut head = [0; READY.len()];
        out.read_exact(&mut head)?;
        require(head.as_slice() == READY)?;
        let _ = ready.send(());
        require(io::copy(&mut out, &mut io::sink())? == 0)?;
        Ok::<_, io::Error>(head)
    });
    let stderr = thread::Builder::new().spawn(move || drain(err, END));
    let result = if created.is_ok() && stderr.is_ok() && stdout.is_ok() {
        started
            .recv_timeout(LIMIT)
            .map_err(|_| invalid())
            .and_then(|_| hold(&mut wire, pid))
    } else {
        Err(invalid())
    };
    // 无论控制结果如何都先关闭原输入、等待原进程并查双路 EOF，不留下一次启动路径。
    drop(child.stdin.take());
    let closed = writeln!(io::stderr(), "stdin_closed {pid}");
    let status = child.wait()?;
    let out = stdout?.join().map_err(|_| invalid())?;
    let err = stderr?.join().map_err(|_| invalid())?;
    let head = out?;
    let tail = err?;
    require(status.success() && !fs::exists(format!("/proc/{pid}"))?)?;
    created?;
    closed?;
    let mut trace = io::stderr().lock();
    writeln!(trace, "wait {pid} 0")?;
    writeln!(trace, "stdout {} {} eof", head.len(), hex(&head))?;
    writeln!(trace, "stderr {} {} eof", tail.len(), hex(&tail))?;
    writeln!(trace, "gone {pid}")?;
    drop(trace);
    result?;
    wire.confirm(b'R', pid)?;
    Ok(())
}

// 进程树样本与旧回显样本共享控制帧。进程身份来自各自打开的 proc 目录。
mod tree {
    use super::*;
    use std::{collections::BTreeSet, fs::File, os::fd::AsRawFd, sync::OnceLock};

    // 唯一写线程只持诊断队列。生产者不等 stderr，原 wait、撤销和排空不依赖写成功。
    static TRACE: OnceLock<SyncSender<Option<(String, usize)>>> = OnceLock::new();

    fn enqueue(line: String, payload: usize) -> io::Result<()> {
        let width = line.len().checked_sub(payload).ok_or_else(invalid)?;
        TRACE
            .get()
            .ok_or_else(invalid)?
            .try_send(Some((line, width)))
            .map_err(|_| invalid())
    }

    pub(super) fn log(line: String) -> io::Result<()> {
        enqueue(line, 0)
    }

    pub(super) fn run() -> io::Result<()> {
        let expires = Instant::now() + Duration::from_secs(55);
        let (tx, rx) = mpsc::sync_channel(32);
        TRACE.set(tx).map_err(|_| invalid())?;
        let (done, ack) = mpsc::sync_channel(1);
        thread::Builder::new().spawn(move || -> io::Result<()> {
            // 四个有效内存样本合计至多 3046 字节，live 至多 767。
            // 两路编译输出各自只扣除前缀编码，保留并发失败和退出后超期的空间。
            let mut remaining_meta = 5456usize;
            for item in rx {
                let Some((line, width)) = item else {
                    io::stderr().flush()?;
                    return done.send(()).map_err(|_| invalid());
                };
                remaining_meta = remaining_meta.checked_sub(width).ok_or_else(invalid)?;
                io::stderr().write_all(line.as_bytes())?;
            }
            Err(invalid())
        })?;
        let outcome = supervise_tree(expires).inspect_err(|e| {
            let _ = log(format!(
                "fault watch supervision {}\n",
                e.raw_os_error().unwrap_or(0)
            ));
        });
        TRACE
            .get()
            .ok_or_else(invalid)?
            .try_send(None)
            .map_err(|_| invalid())?;
        ack.recv_timeout(remaining(expires)?)
            .map_err(|_| invalid())?;
        remaining(expires)?;
        outcome?
    }

    const SOURCE: &str = "/source/stop_watch.rs";
    #[cfg(target_arch = "aarch64")]
    const RUSTC: &str = "/usr/local/rustup/toolchains/1.99.1-aarch64-unknown-linux-musl/bin/rustc";
    #[cfg(target_arch = "x86_64")]
    const RUSTC: &str = "/usr/local/rustup/toolchains/1.99.1-x86_64-unknown-linux-musl/bin/rustc";
    const LD: &str = "/usr/bin/ld";
    const TARGET: &str = "/out/tree-probe";
    const SHORT: Duration = Duration::from_secs(12);

    fn tick(end: Instant) -> io::Result<()> {
        thread::park_timeout(remaining(end)?.min(Duration::from_millis(5)));
        Ok(())
    }

    fn ids(path: &str) -> io::Result<BTreeSet<u32>> {
        let mut set = BTreeSet::new();
        for item in fs::read_dir(path)? {
            if let Ok(n) = item?.file_name().to_string_lossy().parse::<u32>() {
                set.insert(n);
            }
        }
        require(set.len() <= 256)?;
        Ok(set)
    }

    fn key(path: &str) -> io::Result<(u64, u64)> {
        let m = fs::metadata(path)?;
        Ok((m.dev(), m.ino()))
    }

    fn arguments(owner: u32, fd: u32) -> Vec<String> {
        [
            "--edition=2024",
            "--forbid",
            "unsafe_code",
            "--target",
            #[cfg(target_arch = "aarch64")]
            "aarch64-unknown-linux-musl",
            #[cfg(target_arch = "x86_64")]
            "x86_64-unknown-linux-musl",
            "-C",
            "codegen-units=1",
            "-C",
            "linker=/usr/bin/ld",
            "-C",
            "linker-flavor=ld",
            "-C",
            "link-self-contained=yes",
            "-C",
            &format!("link-arg=--retain-symbols-file=/proc/{owner}/fd/{fd}"),
            SOURCE,
            "-o",
            TARGET,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    struct Pin {
        pid: u32,
        dir: File,
        id: String,
        original: (u64, u64),
        fd: i32,
        role: &'static str,
    }

    impl Pin {
        fn open(
            pid: u32,
            parent: u32,
            exe: &str,
            pg: Option<u32>,
            why: &mut Cause,
        ) -> io::Result<Self> {
            let role = match exe {
                RUSTC => "rustc",
                LD => "ld",
                _ if parent == 0 => "observer",
                _ => "owner",
            };
            why.at("current", role, pid);
            let path = format!("/proc/{pid}");
            let dir = File::open(&path)?;
            let data = fs::read_to_string(format!("{path}/stat"))?;
            let f: Vec<_> = data.split_whitespace().collect();
            let (dev, ino) = key(&format!("{path}/exe"))?;
            require(
                f.len() > 21
                    && f[0] == pid.to_string()
                    && !matches!(f[2], "Z" | "X" | "x")
                    && f[3] == parent.to_string()
                    && pg.is_none_or(|g| f[4] == g.to_string())
                    && dir.metadata()?.uid() == 65534
                    && key(exe)? == (dev, ino)
                    && fs::read_to_string(format!("{path}/cgroup"))? == "0::/\n",
            )?;
            require(
                pid < 10_000_000 && parent < 10_000_000 && f[4].len() <= 7 && f[21].len() <= 20,
            )?;
            let id = format!("{pid}:{parent}:{}:{}:65534:{dev}:{ino}", f[4], f[21]);
            let meta = dir.metadata()?;
            let pin = Self {
                pid,
                id,
                original: (meta.dev(), meta.ino()),
                fd: dir.as_raw_fd(),
                dir,
                role,
            };
            pin.check_live(why)?;
            Ok(pin)
        }

        // 不重新打开、复制或传递原目录。fd 链接本身的 inode 可以变化。
        fn link(&self, why: &mut Cause) -> io::Result<String> {
            why.at("link_fd", self.role, self.pid);
            require(self.dir.as_raw_fd() == self.fd && self.fd > 2)?;
            let path = format!("/proc/self/fd/{}", self.fd);
            let link = fs::symlink_metadata(&path)?;
            require(link.file_type().is_symlink() && link.dev() == self.original.0)?;
            Ok(path)
        }

        fn current(&self, why: &mut Cause) -> io::Result<()> {
            why.at("current", self.role, self.pid);
            let m = fs::symlink_metadata(format!("/proc/{}", self.pid))?;
            require(m.is_dir() && (m.dev(), m.ino()) == self.original)
        }

        fn present(&self, why: &mut Cause) -> io::Result<bool> {
            match self.current(why) {
                Ok(()) => Ok(true),
                Err(e) if e.raw_os_error() == Some(2) => Ok(false),
                Err(e) => Err(e),
            }
        }

        fn identity(&self, stat: &str, live: bool) -> io::Result<()> {
            let f: Vec<_> = stat.split_whitespace().collect();
            require(
                f.len() > 21
                    && (!live || !matches!(f[2], "X" | "Z" | "x"))
                    && self
                        .id
                        .starts_with(&format!("{}:{}:{}:{}:", f[0], f[3], f[4], f[21])),
            )
        }

        fn check_live(&self, why: &mut Cause) -> io::Result<()> {
            self.current(why)?;
            let link = self.link(why)?;
            require(key(&link)? == self.original)?;
            why.at("stat", self.role, self.pid);
            let base = format!("{link}/stat");
            self.identity(&fs::read_to_string(&base)?, true)?;
            let pinned = key(&base)?;
            why.at("current", self.role, self.pid);
            require(pinned == key(&format!("/proc/{}/stat", self.pid))?)?;
            self.current(why)
        }

        // 标记关闭前只锁存消失。读到退出中的原进程仍要核对父子、组和启动刻度。
        fn transition(&self, absent: &mut bool, why: &mut Cause) -> io::Result<()> {
            let present = self.present(why)?;
            require(!*absent || !present)?;
            let link = self.link(why)?;
            why.at("stat", self.role, self.pid);
            match fs::read_to_string(format!("{link}/stat")) {
                Ok(stat) => {
                    require(present)?;
                    self.identity(&stat, false)?;
                }
                Err(e) if matches!(e.raw_os_error(), Some(2 | 3)) => *absent = true,
                Err(e) => return Err(e),
            }
            self.link(why)?;
            let still = self.present(why)?;
            require(!*absent || !still)?;
            *absent = !still;
            Ok(())
        }

        fn gone(&self, why: &mut Cause) -> io::Result<u8> {
            require(!self.present(why)?)?;
            let link = self.link(why)?;
            why.at("stat", self.role, self.pid);
            let code = match fs::metadata(format!("{link}/stat")) {
                Err(e) => match e.raw_os_error() {
                    Some(n @ (2 | 3)) => n as u8,
                    _ => return Err(e),
                },
                Ok(_) => return Err(invalid()),
            };
            self.link(why)?;
            require(!self.present(why)?)?;
            Ok(code)
        }
    }

    fn cmd(pid: u32) -> io::Result<Vec<String>> {
        let raw = fs::read_to_string(format!("/proc/{pid}/cmdline"))?;
        require(raw.len() <= 65536 && raw.ends_with('\0'))?;
        Ok(raw.split_terminator('\0').map(str::to_owned).collect())
    }

    fn peer(mode: &str, end: Instant, why: &mut Cause) -> io::Result<Pin> {
        loop {
            for p in ids("/proc")? {
                if p == 1 || p == process::id() {
                    continue;
                }
                if cmd(p).is_ok_and(|v| v == [IMAGE, mode]) {
                    return Pin::open(p, if mode == "tree" { 1 } else { 0 }, IMAGE, None, why);
                }
            }
            tick(end)?;
        }
    }

    const CLOEXEC: u32 = 0o2000000; // Linux O_CLOEXEC
    fn flags(pid: u32, fd: u32, inode: Option<u64>) -> io::Result<u32> {
        let info = fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}"))?;
        let field = |key: &str| -> io::Result<&str> {
            let mut values = info.lines().filter_map(|s| s.strip_prefix(key));
            let value = values.next().ok_or_else(invalid)?;
            require(values.next().is_none())?;
            Ok(value.trim())
        };
        let flags = u32::from_str_radix(field("flags:")?, 8).map_err(|_| invalid())?;
        require(flags & 0o10000000 == 0 && flags & 3 <= 1)?;
        if let Some(n) = inode {
            require(n != 0 && field("ino:")? == n.to_string())?;
        }
        Ok(flags)
    }

    fn mode(pid: u32, fd: u32) -> io::Result<u32> {
        Ok(flags(pid, fd, None)? & 3)
    }

    fn marker(pid: u32) -> io::Result<u32> {
        let base = format!("/proc/{pid}/fd");
        let source = key(SOURCE)?;
        let mut found = None;
        for fd in ids(&base)? {
            if key(&format!("{base}/{fd}")).ok() == Some(source) {
                require(fd > 2 && mode(pid, fd)? == 0 && found.replace(fd).is_none())?;
            }
        }
        found.ok_or_else(invalid)
    }

    // 只读链接和 fdinfo，不打开数据端点。第三列为完整 flags。
    type Edge = (u32, u32, u32, u64);

    #[derive(Default)]
    struct Cause {
        stage: &'static str,
        role: &'static str,
        edge: Edge,
        count: usize,
    }

    impl Cause {
        fn at(&mut self, stage: &'static str, role: &'static str, pid: u32) {
            self.stage = stage;
            self.role = role;
            self.edge = (pid, 0, 0, 0);
            self.count = 0;
        }

        fn reset(&mut self, stage: &'static str) {
            self.at(stage, "-", 0);
        }

        fn record(&self, source: &str, e: &io::Error) -> String {
            let (p, f, flags, i) = self.edge;
            format!(
                "fault {source} {} {} {} {} {p}:{f}:{flags}:{i}\n",
                self.stage,
                if self.role.is_empty() { "-" } else { self.role },
                e.raw_os_error().unwrap_or(0),
                self.count
            )
        }
    }

    fn pipes(pid: u32, role: &'static str, why: &mut Cause) -> io::Result<Vec<Edge>> {
        let base = format!("/proc/{pid}/fd");
        why.at("fd", role, pid);
        let mut result = Vec::new();
        let mut seen = BTreeSet::new();
        // 保持枚举句柄在场，不把消失的描述符当成自己的目录句柄。
        for item in fs::read_dir(&base)? {
            let entry = item?;
            let fd: u32 = entry
                .file_name()
                .to_string_lossy()
                .parse()
                .map_err(|_| invalid())?;
            why.edge = (pid, fd, 0, 0);
            require(seen.insert(fd) && seen.len() <= 256)?;
            let path = entry.path();
            let link = fs::read_link(&path)?;
            let s = link.to_string_lossy();
            if let Some(n) = s.strip_prefix("pipe:[").and_then(|v| v.strip_suffix(']')) {
                let ino = n.parse().map_err(|_| invalid())?;
                why.edge.3 = ino;
                why.edge.2 = flags(pid, fd, Some(ino))?;
                require(fs::read_link(&path)? == link)?;
                result.push(why.edge);
                why.count += 1;
            } else {
                require(!s.starts_with("socket:") && !s.starts_with("anon_inode:"))?;
            }
        }
        Ok(result)
    }

    fn endpoint(edges: &[Edge], pid: u32, fd: u32, dir: u32, why: &mut Cause) -> io::Result<u64> {
        why.edge = (pid, fd, 0, 0);
        why.edge = *edges
            .iter()
            .find(|e| (e.0, e.1) == (pid, fd))
            .ok_or_else(invalid)?;
        require(why.edge.2 & 3 == dir)?;
        Ok(why.edge.3)
    }

    fn channels(
        edges: &[Edge],
        owner: u32,
        rust: u32,
        ld: u32,
        symbol: u64,
        why: &mut Cause,
    ) -> io::Result<BTreeSet<u64>> {
        let mut used = BTreeSet::from([symbol]);
        why.reset("symbol");
        require(
            edges.iter().filter(|e| e.3 == symbol).count() == 3
                && edges
                    .iter()
                    .any(|e| e.3 == symbol && e.0 == owner && e.2 & 3 == 1)
                && edges
                    .iter()
                    .any(|e| e.3 == symbol && e.0 == ld && e.1 > 2 && e.2 & 3 == 0),
        )?;
        why.reset("output");
        for (p, n, q) in [
            (rust, 1, owner),
            (rust, 2, owner),
            (ld, 1, rust),
            (ld, 2, rust),
        ] {
            let ino = endpoint(edges, p, n, 1, why)?;
            require(
                used.insert(ino)
                    && edges.iter().filter(|e| e.3 == ino).count() == 2
                    && edges
                        .iter()
                        .any(|e| e.3 == ino && e.0 == q && e.1 > 2 && e.2 & 3 == 0),
            )?;
        }
        why.reset("private");
        let rest: Vec<_> = edges
            .iter()
            .copied()
            .filter(|e| !used.contains(&e.3))
            .collect();
        if let Some(first) = rest.first() {
            why.edge = *first;
            require(
                rest.len() == 2
                    && rest[0].2 & 3 != rest[1].2 & 3
                    && rest
                        .iter()
                        .all(|e| e.0 == rust && e.1 > 2 && e.2 & CLOEXEC != 0 && e.3 == first.3)
                    && used.insert(first.3),
            )?;
        }
        Ok(used)
    }

    fn inventory(pids: &[u32]) -> io::Result<()> {
        let wanted: BTreeSet<_> = pids.iter().copied().collect();
        let group = fs::read_to_string("/sys/fs/cgroup/cgroup.procs")?
            .lines()
            .map(|s| s.parse::<u32>().map_err(|_| invalid()))
            .collect::<io::Result<BTreeSet<_>>>()?;
        require(wanted.len() == pids.len() && group == wanted && ids("/proc")? == wanted)
    }

    struct Live {
        rust: Pin,
        ld: Pin,
        proof: String,
        channels: BTreeSet<u64>,
    }

    impl Live {
        fn capture(owner: u32, observer: u32, why: &mut Cause) -> io::Result<Option<Self>> {
            *why = Cause {
                stage: "discover",
                ..Cause::default()
            };
            let other: Vec<_> = ids("/proc")?
                .into_iter()
                .filter(|p| ![1, owner, observer].contains(p))
                .collect();
            require(other.len() <= 2)?;
            if other.len() != 2 {
                return Ok(None);
            }
            let linker = key(LD)?;
            let mut l = None;
            for &p in &other {
                let exe = key(&format!("/proc/{p}/exe"))?;
                if exe == linker {
                    require(l.replace(p).is_none())?;
                } else {
                    // fork 到 exec 之间仍可能是 rustc。
                    require(exe == key(RUSTC)?)?;
                }
            }
            let Some(l) = l else {
                return Ok(None);
            };
            let r = *other.iter().find(|&&p| p != l).ok_or_else(invalid)?;
            why.reset("identity");
            let rust = Pin::open(r, owner, RUSTC, Some(r), why)?;
            let ld = Pin::open(l, r, LD, Some(r), why)?;
            why.reset("command");
            let arg = cmd(r)?;
            let path = arg
                .iter()
                .find_map(|s| s.strip_prefix("link-arg=--retain-symbols-file="))
                .ok_or_else(invalid)?;
            let fd: u32 = path
                .strip_prefix(&format!("/proc/{owner}/fd/"))
                .ok_or_else(invalid)?
                .parse()
                .map_err(|_| invalid())?;
            let child = cmd(l)?;
            let mut symbols = child.iter().filter(|v| {
                v.trim_start_matches('-').split('=').next() == Some("retain-symbols-file")
            });
            require(
                (3..256).contains(&fd)
                    && arg[0] == RUSTC
                    && arg[1..] == arguments(owner, fd)
                    && child.first().is_some_and(|s| s == LD)
                    && symbols
                        .next()
                        .is_some_and(|s| *s == format!("--retain-symbols-file={path}"))
                    && symbols.next().is_none()
                    && key(&format!("/proc/{r}/fd/0"))? == key("/dev/null")?,
            )?;
            let mut edges = pipes(l, "ld", why)?;
            why.reset("ld_output");
            for n in [1, 2] {
                endpoint(&edges, l, n, 1, why)?;
            }
            if !edges.iter().any(|e| e.1 > 2) {
                return Ok(None);
            }
            let (standard, watch): (Vec<_>, Vec<_>) = pipes(owner, "owner", why)?
                .into_iter()
                .partition(|e| e.1 <= 2);
            why.reset("arrival");
            let symbol = endpoint(&watch, owner, fd, 0, why)?;
            require(
                watch.iter().filter(|e| e.3 == symbol).count() == 2
                    && watch.iter().any(|e| e.3 == symbol && e.2 & 3 == 1),
            )?;
            edges.extend(watch);
            edges.extend(pipes(r, "rustc", why)?);
            why.reset("table");
            edges.sort();
            require(
                edges.iter().all(|e| (1..256).contains(&e.1))
                    && edges
                        .windows(2)
                        .all(|w| w[0].0 != w[1].0 || w[0].1 != w[1].1),
            )?;
            let channels = channels(&edges, owner, r, l, symbol, why)?;
            let mut outside = standard;
            for (p, role) in [(observer, "observer"), (1, "init")] {
                outside.extend(pipes(p, role, why)?);
            }
            why.reset("alias");
            for e in outside {
                why.edge = e;
                require(!channels.contains(&e.3) && e.1 <= 2)?;
            }
            why.reset("inventory");
            inventory(&[1, owner, observer, r, l])?;
            rust.check_live(why)?;
            ld.check_live(why)?;
            let list = edges
                .iter()
                .map(|(p, f, d, i)| format!("{p}:{f}:{d}:{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let proof = format!("live {} {} {fd} {list}", rust.id, ld.id);
            Ok(Some(Self {
                rust,
                ld,
                proof,
                channels,
            }))
        }

        fn gone(&self, owner: u32, observer: u32, why: &mut Cause) -> io::Result<[u8; 2]> {
            let codes = [self.rust.gone(why)?, self.ld.gone(why)?];
            for (p, role) in [(owner, "owner"), (observer, "observer"), (1, "init")] {
                for edge in pipes(p, role, why)? {
                    why.at("residual", role, p);
                    why.edge = edge;
                    require(edge.1 <= 2 && !self.channels.contains(&edge.3))?;
                }
            }
            why.reset("inventory");
            inventory(&[1, owner, observer])?;
            Ok(codes)
        }
    }

    pub(super) fn observe() -> io::Result<()> {
        let mut why = Cause {
            stage: "observe",
            ..Cause::default()
        };
        observe_inner(&mut why).inspect_err(|e| {
            let _ = io::stdout().write_all(why.record("observer", e).as_bytes());
        })
    }

    fn observe_inner(why: &mut Cause) -> io::Result<()> {
        let end = Instant::now() + SHORT;
        let me = process::id();
        let this = Pin::open(me, 0, IMAGE, None, why)?;
        why.reset("peer");
        let watch = peer("tree", end, why)?;
        let owner = watch.pid;
        why.reset("marker");
        let mark = marker(owner)?;
        let file = format!("/proc/{owner}/fd/{mark}");
        let source = key(SOURCE)?;
        why.reset("report");
        writeln!(io::stdout(), "observer {} {} {mark}", this.id, watch.id)?;
        let mut live: Option<Live> = None;
        let mut absent = [false; 2];
        loop {
            watch.check_live(why)?;
            why.reset("marker");
            match key(&file) {
                Ok(k) => require(k == source && mode(owner, mark)? == 0)?,
                Err(e) if e.raw_os_error() == Some(2) => break,
                Err(e) => return Err(e),
            }
            if let Some(tree) = &live {
                tree.rust.transition(&mut absent[0], why)?;
                tree.ld.transition(&mut absent[1], why)?;
            }
            if live.is_none()
                && let Some(tree) = Live::capture(owner, me, why)?
            {
                why.reset("report");
                writeln!(io::stdout(), "{}", tree.proof)?;
                live = Some(tree);
            }
            why.reset("deadline");
            tick(end)?;
        }
        why.reset("inventory");
        inventory(&[1, owner, me])?;
        let result = if let Some(tree) = &live {
            let [x, y] = tree.gone(owner, me, why)?;
            format!("{x}{y}")
        } else {
            "-".to_owned()
        };
        watch.check_live(why)?;
        why.reset("marker");
        match fs::symlink_metadata(file) {
            Err(e) if e.raw_os_error() == Some(2) => (),
            Err(e) => return Err(e),
            Ok(_) => return Err(invalid()),
        }
        why.reset("deadline");
        remaining(end)?;
        why.reset("report");
        writeln!(io::stdout(), "clear {} {mark} {result}", watch.id)
    }

    // 只有原持有者释放写端。控制线程既不持 Child，也不等链接或输出。
    enum Stage {
        Failed,
        Created(u32),
        Linked,
        Clear,
    }
    enum Order {
        Release,
        Cancel,
    }
    struct Output {
        prefix: Vec<u8>,
        total: u64,
        error: Option<io::Error>,
    }

    fn report_pipe(
        mut input: impl Read,
        bad: SyncSender<&'static str>,
        name: &'static str,
    ) -> Output {
        let mut output = Output {
            prefix: Vec::with_capacity(4096),
            total: 0,
            error: None,
        };
        let mut block = [0; 4096];
        loop {
            match input.read(&mut block) {
                Ok(0) => break,
                Ok(n) => {
                    if output.total == 0 {
                        let _ = bad.try_send(name);
                    }
                    let keep = n.min(4096 - output.prefix.len());
                    output.prefix.extend_from_slice(&block[..keep]);
                    if let Some(count) = output.total.checked_add(n as u64) {
                        output.total = count;
                    } else {
                        output.error = Some(invalid());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = bad.try_send(name);
                    output.error = Some(e);
                    break;
                }
            }
        }
        output
    }

    // 只用于编译树内存事件和两路输出前缀。内存行全额计入元数据。
    pub(super) fn base64(bytes: &[u8], limit: usize) -> io::Result<String> {
        require(bytes.len() <= limit && matches!(limit, 512 | 4096))?;
        const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut encoded = String::with_capacity(4 * bytes.len().div_ceil(3));
        for part in bytes.chunks(3) {
            let bits = u32::from_be_bytes([
                0,
                part[0],
                *part.get(1).unwrap_or(&0),
                *part.get(2).unwrap_or(&0),
            ]);
            for index in 0..4 {
                encoded.push(if index > part.len() {
                    '='
                } else {
                    TABLE[((bits >> (18 - index * 6)) & 63) as usize] as char
                });
            }
        }
        Ok(encoded)
    }

    impl Output {
        fn record(&self, name: &str) -> io::Result<()> {
            if self.total == 0 && self.error.is_none() {
                return log(format!("{name} 0  eof\n"));
            }
            let encoded = base64(&self.prefix, 4096)?;
            let end = match &self.error {
                Some(e) => format!("unknown:{}", e.raw_os_error().unwrap_or(0)),
                None => "eof".to_owned(),
            };
            enqueue(
                format!(
                    "{name} {} {} {encoded} {end}\n",
                    self.total,
                    u8::from(self.total > 4096)
                ),
                encoded.len(),
            )?;
            Err(invalid())
        }
    }

    fn drain_output(
        stream: Option<impl Read + Send + 'static>,
        bad: SyncSender<&'static str>,
        name: &'static str,
    ) -> io::Result<thread::JoinHandle<Output>> {
        let input = stream.ok_or_else(invalid)?;
        thread::Builder::new().spawn(move || report_pipe(input, bad, name))
    }

    type Active = (process::Child, io::PipeReader, io::PipeWriter, Instant);

    fn launch(permit: Instant, wire: &Wire) -> io::Result<Active> {
        let owner = process::id();
        let (reader, mut writer) = io::pipe()?;
        writer.write_all(b"main\n")?;
        let fd = reader.as_raw_fd() as u32;
        let mut cmd = Command::new(RUSTC);
        cmd.args(arguments(owner, fd))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", "/tmp")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        require(fs::read_dir("/out")?.next().is_none())?;
        wire.idle(Instant::now())?;
        remaining(permit)?;
        let start = Instant::now();
        let child = cmd.spawn()?;
        Ok((child, reader, writer, start))
    }

    fn compile(
        observer_pid: u32,
        stages: &SyncSender<Stage>,
        orders: Receiver<Order>,
        active: Active,
    ) -> io::Result<()> {
        let (mut child, reader, writer, start) = active;
        let owner = process::id();
        let end = start + SHORT;
        let pid = child.id();
        let (bad, errors) = mpsc::sync_channel(2);
        let out = drain_output(child.stdout.take(), bad.clone(), "stdout");
        let err = drain_output(child.stderr.take(), bad, "stderr");
        let mut live: Option<Live> = None;
        let mut why = Cause {
            stage: "drain",
            ..Cause::default()
        };
        let control = (|| -> io::Result<()> {
            require(out.is_ok() && err.is_ok() && pid < 10_000_000)?;
            why.reset("bound");
            log(format!("spawn {pid}\n"))?;
            sample_memory("bound", true)?;
            stages.send(Stage::Created(pid)).map_err(|_| invalid())?;
            loop {
                if let Ok(name) = errors.try_recv() {
                    why.reset(name);
                    return Err(invalid());
                }
                why.reset("order");
                match orders.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => {}
                    Ok(Order::Release | Order::Cancel) => {
                        why.reset("release");
                        let tree = live.as_ref().ok_or_else(invalid)?;
                        tree.rust.check_live(&mut why)?;
                        tree.ld.check_live(&mut why)?;
                        let snapshot = Live::capture(owner, observer_pid, &mut why)?;
                        why.reset("changed");
                        return require(snapshot.is_some_and(|s| s.proof == tree.proof));
                    }
                    Err(_) => return Err(invalid()),
                }
                if live.is_none()
                    && let Some(tree) = Live::capture(owner, observer_pid, &mut why)?
                {
                    why.reset("link");
                    require(tree.rust.pid == pid)?;
                    log(format!("{}\n", tree.proof))?;
                    sample_memory("link", true)?;
                    live = Some(tree);
                    stages.send(Stage::Linked).map_err(|_| invalid())?;
                }
                why.reset("deadline");
                tick(end)?;
            }
        })();
        if control.is_err() {
            let _ = stages.try_send(Stage::Failed);
        }
        let releasing = start.elapsed().as_nanos();
        drop(writer);
        // 清理不依赖 live，也不依赖任何日志写入。保留每个原句柄的独立结果。
        let primary = match &control {
            Err(e) => log(why.record("watch", e)),
            Ok(()) => Ok(()),
        };
        let released = log(format!("released {pid} {releasing}\n"));
        let waited = child.wait();
        drop(reader);
        let a = out.and_then(|t| t.join().map_err(|_| invalid()));
        let b = err.and_then(|t| t.join().map_err(|_| invalid()));
        let elapsed = start.elapsed();
        let mut clean = true;
        for (name, result) in [("stdout", a), ("stderr", b)] {
            clean &= match result {
                Ok(data) => data.record(name).is_ok(),
                Err(e) => {
                    let _ = log(format!(
                        "fault {name} missing {}\n",
                        e.raw_os_error().unwrap_or(0)
                    ));
                    false
                }
            };
        }
        match &waited {
            Ok(status) => {
                clean &= log(format!(
                    "wait {pid} {} {}\n",
                    status.code().unwrap_or(-1),
                    elapsed.as_nanos()
                ))
                .is_ok();
                clean &= status.success();
            }
            Err(e) => {
                let _ = log(format!(
                    "fault wait missing {}\n",
                    e.raw_os_error().unwrap_or(0)
                ));
                clean = false;
            }
        }
        if elapsed >= SHORT {
            let _ = log("fault drain timeout 0\n".to_owned());
            clean = false;
        }
        if let Some(tree) = live {
            let mut cleanup = Cause::default();
            match tree.gone(owner, observer_pid, &mut cleanup) {
                Ok([x, y]) if clean && control.is_ok() && primary.is_ok() && released.is_ok() => {
                    clean = log(format!("g{x}{y} {pid} {}\n", tree.ld.pid)).is_ok();
                }
                Ok(_) => clean = false,
                Err(e) => {
                    let _ = log(cleanup.record("cleanup", &e));
                    clean = false;
                }
            }
        } else {
            let _ = log("fault cleanup missing_live 0\n".to_owned());
            clean = false;
        }
        control?;
        primary?;
        released?;
        require(clean)
    }

    fn finish(mark: File, observer: Pin, end: Instant) -> io::Result<()> {
        let owner = process::id();
        let mut why = Cause::default();
        let result = (|| -> io::Result<()> {
            observer.check_live(&mut why)?;
            why.reset("inventory");
            inventory(&[1, owner, observer.pid])?;
            why.reset("marker");
            require(marker(owner)? == mark.as_raw_fd() as u32)?;
            drop(mark);
            while observer.present(&mut why)? {
                why.at("deadline", "observer", observer.pid);
                tick(end)?;
            }
            let z = observer.gone(&mut why)?;
            why.reset("inventory");
            inventory(&[1, owner])?;
            why.reset("report");
            log(format!("s{z} {}\n", observer.pid))
        })();
        result.inspect_err(|e| {
            let _ = log(why.record("finish", e));
        })
    }

    fn permit(wire: &mut Wire) -> io::Result<Instant> {
        wire.confirm(b'H', 0)?;
        let first = wire.confirm(b'P', 0)?;
        let queued = wire.confirm(b'A', 0)?;
        remaining(first)?;
        let last = wire.confirm(b'C', 0)?;
        Ok(first.min(queued).min(last))
    }

    fn supervise_tree(expires: Instant) -> io::Result<io::Result<()>> {
        identity(process::id(), 1, group()?)?;
        // 保留低位空槽给 proc 读取。终点关闭高位标记后不再复用。
        let slots = (0..12)
            .map(|_| File::open("/dev/null"))
            .collect::<io::Result<Vec<_>>>()?;
        let mark = File::open(SOURCE)?;
        drop(slots);
        require(process::id() < 10_000_000 && (3..256).contains(&mark.as_raw_fd()))?;
        log(format!("owner {} {}\n", process::id(), mark.as_raw_fd()))?;
        sample_memory("ready", true)?;
        let mut wire = Wire::connect(expires, true)?;
        let mut why = Cause::default();
        why.reset("peer");
        let observer = peer("observe-tree", expires, &mut why).inspect_err(|e| {
            let _ = log(why.record("watch", e));
        })?;
        log(format!("bound {}\n", observer.id))?;
        let result = match permit(&mut wire) {
            Err(e) => {
                require(fs::read_dir("/out")?.next().is_none())?;
                log(format!("empty {}\n", wire.sequence))?;
                finish(mark, observer, expires)?;
                Err(e)
            }
            Ok(until) => {
                let (tx, rx) = mpsc::sync_channel(3);
                let (commands, orders) = mpsc::sync_channel(1);
                let (start, ready) = mpsc::sync_channel(0);
                let observer_pid = observer.pid;
                let worker = thread::Builder::new().spawn(move || -> io::Result<()> {
                    let w = ready.recv().map_err(|_| invalid())?;
                    let outcome = compile(observer_pid, &tx, orders, w);
                    let settled = finish(mark, observer, expires);
                    outcome?;
                    settled?;
                    tx.send(Stage::Clear).map_err(|_| invalid())
                })?;
                let active = launch(until, &wire).inspect_err(|e| {
                    let _ = log(format!(
                        "fault launch spawn {}\n",
                        e.raw_os_error().unwrap_or(0)
                    ));
                })?;
                if let Err(mpsc::SendError(active)) = start.send(active) {
                    // 原句柄未交出。关闭两条本地控制路径，让同一排空路径直接进入失败收尾。
                    let _ = log("fault handoff lost 0\n".to_owned());
                    let (stages, closed) = mpsc::sync_channel(1);
                    drop(closed);
                    let _ = compile(observer_pid, &stages, mpsc::channel().1, active);
                    return Err(invalid());
                }
                let result = (|| -> io::Result<()> {
                    let Stage::Created(pid) =
                        rx.recv_timeout(remaining(until)?).map_err(|_| invalid())?
                    else {
                        return Err(invalid());
                    };
                    wire.confirm(b'B', pid)?;
                    let (mut linked, mut clear) = (false, false);
                    loop {
                        let now = Instant::now();
                        match rx.try_recv() {
                            Ok(Stage::Linked) => linked = true,
                            Ok(Stage::Clear) if wire.released => clear = true,
                            Err(mpsc::TryRecvError::Empty) => {}
                            Err(_) if clear => {}
                            _ => return Err(invalid()),
                        }
                        match wire.request(b'T', pid)?.0 {
                            b'T' => {}
                            b'F' => {
                                if !linked {
                                    require(matches!(rx.try_recv(), Ok(Stage::Linked)))?;
                                    linked = true;
                                }
                                commands.send(Order::Release).map_err(|_| invalid())?
                            }
                            b'D' => {
                                if !clear {
                                    require(matches!(rx.try_recv(), Ok(Stage::Clear)))?;
                                }
                                wire.confirm(b'R', pid)?;
                                return Ok(());
                            }
                            _ => return Err(invalid()),
                        }
                        wire.idle((now + PERIOD).min(expires))?;
                    }
                })();
                if result.is_err() {
                    let _ = commands.try_send(Order::Cancel);
                }
                drop(commands);
                let compiled = worker.join().map_err(|_| invalid())?;
                if let Err(e) = &result
                    && (compiled.is_err() || e.kind() != io::ErrorKind::UnexpectedEof)
                {
                    let _ = log(format!(
                        "fault control wire {}\n",
                        e.raw_os_error().unwrap_or(0)
                    ));
                }
                compiled?;
                result
            }
        };
        sample_memory("exit", true)?;
        remaining(expires)?;
        log(format!(
            "end {}\n",
            if result.is_ok() { "ok" } else { "rejected" }
        ))?;
        // 已记录的撤销、超期或断流单独由宿主按原件核对。
        Ok(result)
    }
}

fn main() {
    let args: Vec<_> = env::args().collect();
    let result = match args.get(1).map(String::as_str) {
        Some("tree") if args.len() == 2 => tree::run(),
        Some("observe-tree") if args.len() == 2 => tree::observe(),
        Some("watch") if args.len() == 2 => run_watch(),
        Some("sample") if args.len() == 2 => sample(),
        _ => Err(invalid()),
    };
    if result.is_err() {
        process::exit(125);
    }
}
