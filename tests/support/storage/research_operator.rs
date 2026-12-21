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
        let mut child = process
            .args(["research", "operator"])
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

    pub(super) async fn receive(&mut self) -> (String, Result<Value, Value>) {
        let mut frame = Vec::new();
        let mut bounded = (&mut self.output).take(FRAME_LIMIT as u64 + 1);
        timeout(WAIT, bounded.read_until(b'\n', &mut frame))
            .await
            .expect("等待正式 Backend 响应超时")
            .expect("无法读取正式 Backend 响应");
        assert_eq!(frame.pop(), Some(b'\n'), "正式 Backend 响应帧不完整");
        let response = parse_record(&frame, FRAME_LIMIT).expect("正式 Backend 响应格式无效");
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

    pub(super) async fn close(mut self) {
        self.input.take();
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
