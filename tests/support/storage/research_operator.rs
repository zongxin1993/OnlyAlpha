use std::process::{Child, Command, Stdio};

#[cfg(target_os = "linux")]
use std::path::Path;

use onlyalpha_json::{Value, encode_record, json, parse_record};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::unix::pipe::{Receiver, Sender},
    time::timeout,
};

use super::WAIT;

const FRAME_LIMIT: usize = 1024 * 1024;

/// Test transport for the actual Linux Backend operator. Domain results come
/// directly from the inherited process pipes.
pub(super) struct Operator {
    child: Child,
    input: Option<Sender>,
    output: BufReader<Receiver>,
    next: u64,
    finished: bool,
    idle: bool,
    resident: bool,
}

impl Operator {
    #[cfg(target_os = "linux")]
    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn saturate_output(&self) -> usize {
        assert!(self.output.buffer().is_empty());
        super::supervision::saturate_pipe(self.output.get_ref())
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn expect_delivery_failure(mut self, size: usize) {
        // Keep both pipes open, without draining a single response byte.
        let status = timeout(WAIT, async {
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("响应背压阻塞了验证监督或关闭");
        self.finished = true;
        assert_eq!(status.code(), Some(1));
        if self.resident {
            let stderr = Receiver::from_owned_fd(self.child.stderr.take().unwrap().into()).unwrap();
            let mut reason = Vec::new();
            timeout(WAIT, stderr.take(1024).read_to_end(&mut reason))
                .await
                .unwrap()
                .unwrap();
            assert!(
                reason == "Worker 诊断或控制答复交付未确认，请按原身份查证。\n".as_bytes(),
                "宿主未报告预期的交付失败"
            );
        }
        assert!(self.output.buffer().is_empty());
        assert_eq!(
            rustix::io::ioctl_fionread(self.output.get_ref()).unwrap(),
            size as u64
        );
    }

    #[cfg(target_os = "linux")]
    pub(super) fn open(binary: &Path, subject: &str) -> Self {
        Self::spawn(&mut Command::new(binary), subject)
    }

    pub(super) fn spawn(process: &mut Command, subject: &str) -> Self {
        Self::start(process.args(["research", "operator"]), subject, false)
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn http(
        binary: &Path,
        grants: &Value,
        generation: &str,
    ) -> (Self, std::net::SocketAddr, String) {
        use std::os::unix::fs::MetadataExt;
        let mut process = Command::new(binary);
        process
            .args(["serve", "--http"])
            .env("ONLYALPHA_HTTP_GRANTS", grants.to_string())
            .env("ONLYALPHA_HTTP_LISTEN", "127.0.0.1:0");
        let mut host = Self::start(&mut process, "unused-pipe-actor", true);
        let ready = host.read_frame().await;
        assert_eq!(ready["event"], "serve_ready");
        assert_eq!(ready["generation"], generation);
        let loaded = std::fs::metadata(format!("/proc/{}/exe", host.pid())).unwrap();
        let expected = std::fs::metadata(binary).unwrap();
        assert_eq!(
            (loaded.dev(), loaded.ino()),
            (expected.dev(), expected.ino())
        );
        let worker = ready["worker_id"].as_str().unwrap().to_owned();
        let addr = ready["http_address"].as_str().unwrap().parse().unwrap();
        host.wait_idle().await;
        (host, addr, worker)
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn shutdown_http(mut self) {
        use rustix::process::{Pid, Signal, kill_process};
        kill_process(Pid::from_raw(self.child.id() as i32).unwrap(), Signal::TERM).unwrap();
        let status = self.wait_http().await;
        assert!(status.success(), "HTTP 宿主排空失败 {status}");
    }

    #[cfg(target_os = "linux")]
    async fn wait_http(&mut self) -> std::process::ExitStatus {
        let mut poll = tokio::time::interval(std::time::Duration::from_millis(50));
        timeout(WAIT, async {
            while self.child.try_wait().unwrap().is_none() {
                poll.tick().await;
            }
        })
        .await
        .expect("HTTP 宿主未按时退出");
        let status = self.child.wait().unwrap();
        self.finished = true;
        status
    }

    #[cfg(target_os = "linux")]
    fn children(&self) -> Vec<u32> {
        use std::{fs, io::ErrorKind};
        // 计算进程由阻塞线程创建，须查每个线程的直接子进程。
        let mut children = Vec::new();
        for task in fs::read_dir(format!("/proc/{}/task", self.pid())).unwrap() {
            match fs::read_to_string(task.unwrap().path().join("children")) {
                Ok(ids) => {
                    children.extend(ids.split_whitespace().map(|s| s.parse::<u32>().unwrap()))
                }
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => panic!("无法读取宿主的子进程 {e}"),
            }
        }
        children
    }

    /// 配合原 Run、Attempt 和写会话观察，核对正在运行及两次观察之间已回收的子进程。
    #[cfg(target_os = "linux")]
    pub(super) fn compute_snapshot(&self) -> [u64; 4] {
        assert!(self.children().is_empty(), "查询宿主仍有子进程");
        let row = std::fs::read_to_string(format!("/proc/{}/stat", self.pid())).unwrap();
        // comm 可含空格和括号。从第三列 state 开始数，取 cminflt、cmajflt、cutime、cstime。
        let fields: Vec<_> = row.rsplit_once(')').unwrap().1.split_whitespace().collect();
        assert_ne!(fields[0], "Z");
        [8_usize, 10, 13, 14].map(|i| fields[i].parse::<u64>().unwrap())
    }

    /// 故障注入只终止本例直接启动的宿主。保持输入的 EOF 屏障直至已绑定的计算子进程被回收。
    #[cfg(target_os = "linux")]
    pub(super) async fn interrupt_http(
        mut self,
        (eof, child): (std::fs::File, std::os::fd::OwnedFd),
    ) {
        use std::os::{fd::AsRawFd, unix::process::ExitStatusExt};
        let pid = || {
            std::fs::read_to_string(format!("/proc/self/fdinfo/{}", child.as_raw_fd()))
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix("Pid:\t"))
                .expect("缺少计算进程身份")
                .parse::<i32>()
                .unwrap()
        };
        assert_eq!(self.children(), [u32::try_from(pid()).unwrap()]);
        self.child.kill().unwrap();
        let status = self.wait_http().await;
        assert_eq!(
            status.signal(),
            Some(rustix::process::Signal::KILL.as_raw())
        );
        let mut poll = tokio::time::interval(std::time::Duration::from_millis(10));
        timeout(WAIT, async {
            while pid() != -1 {
                poll.tick().await;
            }
        })
        .await
        .expect("宿主退出后未确认原计算进程回收");
        drop(eof);
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn serve(binary: &Path, subject: &str, writable: bool) -> Self {
        Self::serve_command(&mut Command::new(binary), subject, writable).await
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn serve_command(
        process: &mut Command,
        subject: &str,
        writable: bool,
    ) -> Self {
        process.arg("serve").env(
            "ONLYALPHA_SERVE_ACCESS",
            if writable { "operate" } else { "observe" },
        );
        let mut host = Self::start(process, subject, true);
        let ready = host.read_frame().await;
        assert_eq!(ready["event"], "serve_ready", "{ready:?}");
        assert_eq!(
            ready["generation"],
            super::required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
        );
        host.wait_idle().await;
        host
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn wait_idle(&mut self) {
        if !std::mem::take(&mut self.idle) {
            let status = self.read_frame().await;
            assert_eq!(status["event"], "idle", "{status:?}");
        }
    }

    /// 与 Worker 接管用例相同，只持有原管道的空写端。释放文件即可恢复，包括断言失败时。
    #[cfg(target_os = "linux")]
    pub(super) async fn hold_compute_eof(
        &mut self,
        kind: crate::RunCommandKind,
    ) -> (std::fs::File, std::os::fd::OwnedFd) {
        use rustix::process::{Pid, PidfdFlags, pidfd_open};
        use std::{
            fs,
            io::ErrorKind,
            os::unix::fs::{MetadataExt, OpenOptionsExt},
            time::Duration,
        };
        let expected: &[u8] = match kind {
            crate::RunCommandKind::Research => b"onlyalpha-research-compute\0",
            crate::RunCommandKind::Backtest => b"onlyalpha-backtest-compute\0",
        };
        let parent = self.pid();
        let mut poll = tokio::time::interval(Duration::from_millis(10));
        let pid = timeout(WAIT, async {
            loop {
                poll.tick().await;
                assert!(self.child.try_wait().unwrap().is_none(), "常驻宿主提前退出");
                let children = self.children();
                if let [pid] = children.as_slice()
                    && fs::read(format!("/proc/{pid}/cmdline")).unwrap() == expected
                {
                    break *pid;
                }
                assert!(children.len() <= 1, "原作业应当独占计算进程");
            }
        })
        .await
        .expect("未发现原宿主对应的计算进程");
        let child = pidfd_open(
            Pid::from_raw(pid.try_into().unwrap()).unwrap(),
            PidfdFlags::empty(),
        )
        .unwrap();
        assert_eq!(fs::read(format!("/proc/{pid}/cmdline")).unwrap(), expected);
        let executable = |pid| {
            let file = fs::metadata(format!("/proc/{pid}/exe")).unwrap();
            (file.dev(), file.ino())
        };
        assert_eq!(executable(pid), executable(parent));
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        assert!(
            status
                .lines()
                .any(|line| line == format!("PPid:\t{parent}"))
        );
        let stdin = format!("/proc/{pid}/fd/0");
        let pipe = fs::read_link(&stdin).unwrap();
        for fd in [0, 1] {
            assert_ne!(
                pipe,
                fs::read_link(format!("/proc/{parent}/fd/{fd}")).unwrap()
            );
        }
        let parent_holds = || {
            fs::read_dir(format!("/proc/{parent}/fd"))
                .unwrap()
                .any(|entry| match fs::read_link(entry.unwrap().path()) {
                    Ok(target) => target == pipe,
                    Err(e) if e.kind() == ErrorKind::NotFound => false,
                    Err(e) => panic!("无法核对原派发管道 {e}"),
                })
        };
        let eof = fs::OpenOptions::new()
            .write(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(&stdin)
            .unwrap();
        assert!(parent_holds(), "原派发写端已关闭");
        timeout(Duration::from_secs(30 + 1 + 5), async {
            while parent_holds() || rustix::io::ioctl_fionread(&eof).unwrap() != 0 {
                poll.tick().await;
            }
        })
        .await
        .expect("原宿主未在控制时隙内派发计算输入");
        assert_eq!(fs::read_link(&stdin).unwrap(), pipe);
        (eof, child)
    }

    fn start(process: &mut Command, subject: &str, resident: bool) -> Self {
        let mut child = process
            .env("ONLYALPHA_OPERATOR_SUBJECT_ID", subject)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("无法启动正式 Linux Research operator");
        let input = Sender::from_owned_fd(child.stdin.take().unwrap().into())
            .expect("无法打开正式请求管道");
        let output = Receiver::from_owned_fd(child.stdout.take().unwrap().into())
            .expect("无法打开正式响应管道");
        Self {
            child,
            input: Some(input),
            output: BufReader::new(output),
            next: 0,
            finished: false,
            idle: false,
            resident,
        }
    }

    pub(super) async fn send(&mut self, operation: &str, body: &Value) -> String {
        let id = self.next.to_string();
        self.next += 1;
        let mut frame = encode_record(
            &json!({"request_id":id,"op":operation,"body":body}),
            FRAME_LIMIT,
        )
        .expect("请求超过正式管道帧上限");
        frame.push(b'\n');
        timeout(WAIT, self.input.as_mut().unwrap().write_all(&frame))
            .await
            .expect("发送正式 Backend 请求超时")
            .expect("无法发送正式 Backend 请求");
        id
    }

    async fn read_frame(&mut self) -> Value {
        let mut frame = Vec::new();
        let mut bounded = (&mut self.output).take(FRAME_LIMIT as u64 + 1);
        let limit = if self.resident { WAIT * 3 } else { WAIT };
        timeout(limit, bounded.read_until(b'\n', &mut frame))
            .await
            .expect("等待正式 Backend 响应超时")
            .expect("无法读取正式 Backend 响应");
        assert_eq!(frame.pop(), Some(b'\n'), "正式 Backend 响应帧不完整");
        parse_record(&frame, FRAME_LIMIT).expect("正式 Backend 响应格式无效")
    }

    pub(super) async fn receive(&mut self) -> (String, Result<Value, Value>) {
        let mut response = self.read_frame().await;
        if self.resident && response["event"] == "idle" {
            self.idle = true;
            response = self.read_frame().await;
        }
        let id = response["request_id"].as_str().expect("正式响应缺请求标识");
        let result = match (response.get("result"), response.get("error")) {
            (Some(result), None) => Ok(result.clone()),
            (None, Some(error)) => Err(error.clone()),
            _ => panic!("正式 Backend 响应缺唯一结果"),
        };
        (id.to_owned(), result)
    }

    pub(super) async fn call(&mut self, operation: &str, body: &Value) -> Result<Value, Value> {
        let _stage = super::Stage::start(match operation {
            "prepare_research" | "prepare_backtest" => "prepare",
            "build_factor" | "observe_factor_ready" | "advance_backtest_preparation" => "ready",
            "issue_research_novelty" => "issue",
            "admit_research" | "admit_backtest" => "admit",
            "cancel_research" | "cancel_backtest" | "cancel_backtest_preparation" => "cancel",
            "observe_research_novelty"
            | "observe_backtest_preparation"
            | "read_backtest_preparation"
            | "observe_run" => "reopen",
            "publish_private_strategy_revision" => "publish",
            _ => "operator",
        });
        let sent = self.send(operation, body).await;
        let (received, result) = self.receive().await;
        assert_eq!(received, sent);
        result
    }

    pub(super) fn finish_input(&mut self) {
        self.input.take();
    }

    pub(super) async fn close(mut self) {
        self.finish_input();
        let extra = timeout(WAIT, self.output.read_u8())
            .await
            .expect("关闭正式 Backend operator 超时");
        assert_eq!(extra.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        let exit = self.child.wait().expect("无法回收正式 Backend operator");
        self.finished = true;
        assert!(exit.success(), "正式 Backend operator 异常退出 {exit}");
    }
}

impl Drop for Operator {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
