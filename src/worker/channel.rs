//! Only the control host receives authenticated commands. A blocked diagnostic
//! pipe must not park the current-thread runtime or keep its writer lock alive.
use crate::admission::{AuthenticatedSubject, OperatorRequest};
use crate::memory::MemoryReservation;
use onlyalpha_json::{Value, encode_record, json};
use std::{
    io::{self, Write},
    os::fd::AsFd,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::unix::pipe::{Receiver, Sender},
    signal::unix::{SignalKind, signal},
    sync::{Notify, mpsc, oneshot},
};

type Result<T> = std::result::Result<T, String>;

pub(super) struct Frame(pub Vec<u8>, pub Option<MemoryReservation>);

#[derive(Clone)]
pub(super) struct Reporter {
    tx: mpsc::Sender<Frame>,
    pub draining: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    pub wake: Arc<Notify>,
    resident: bool,
}

/// A separate receiver at the BEGIN barrier observes pending signals even
/// when the diagnostic task has not yet been scheduled.
pub(crate) struct Shutdown {
    term: tokio::signal::unix::Signal,
    interrupt: tokio::signal::unix::Signal,
    output: Reporter,
}

impl Shutdown {
    pub(super) fn open(output: Reporter) -> Result<Self> {
        Ok(Self {
            term: signal(SignalKind::terminate()).map_err(|e| e.to_string())?,
            interrupt: signal(SignalKind::interrupt()).map_err(|e| e.to_string())?,
            output,
        })
    }
    pub(crate) async fn before_begin(&mut self) -> bool {
        tokio::select! {
            biased;
            _=self.term.recv()=>self.output.shutdown("SIGTERM"),
            _=self.interrupt.recv()=>self.output.shutdown("SIGINT"),
            _=std::future::ready(())=>{},
        }
        self.output.is_draining()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_json::json;

    #[tokio::test]
    async fn partial_frames_resume_at_the_last_byte_and_keep_the_next_request() {
        let (mut writer, input) = tokio::net::unix::pipe::pipe().unwrap();
        let mut commands = Commands {
            input,
            subject: AuthenticatedSubject::from_authenticated_identity("test").unwrap(),
            bytes: Vec::new(),
            scanned: 0,
            limit: OperatorRequest::FRAME_LIMIT + 1,
        };
        let first = json!({"request_id":"1","op":"read_run","body":{"value":"a".repeat(8192)}});
        let frame = onlyalpha_json::compact_bytes(&first);
        for part in frame.chunks(1024) {
            writer.write_all(part).await.unwrap();
            assert!(commands.try_next().unwrap().is_pending());
            assert_eq!(commands.scanned, commands.bytes.len());
        }
        writer
            .write_all(b"\n{\"request_id\":\"2\",\"op\":\"read_run\",\"body\":{}}\n")
            .await
            .unwrap();
        assert_eq!(commands.next().await.unwrap().unwrap().id, "1");
        assert_eq!(commands.next().await.unwrap().unwrap().id, "2");
        writer.write_all(b"{").await.unwrap();
        drop(writer);
        assert!(commands.next().await.is_err());
    }
}

impl Reporter {
    fn shutdown(&self, name: &str) {
        if !self.draining.swap(true, Ordering::AcqRel) {
            self.report(json!({"event":"draining","signal":name}));
        }
    }
    pub fn open(resident: bool) -> Result<(Self, oneshot::Receiver<io::Result<()>>)> {
        let (tx, mut rx) = mpsc::channel::<Frame>(64);
        let (done, receipt) = oneshot::channel();
        let fd = io::stdout()
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| e.to_string())?;
        let mode = rustix::fs::fstat(&fd).map_err(|e| e.to_string())?.st_mode;
        if rustix::fs::FileType::from_raw_mode(mode) == rustix::fs::FileType::Fifo {
            let mut output = Sender::from_owned_fd(fd).map_err(|e| e.to_string())?;
            tokio::spawn(async move {
                let result = async {
                    while let Some(Frame(frame, _hold)) = rx.recv().await {
                        output.write_all(&frame).await?;
                    }
                    output.flush().await
                }
                .await;
                let _ = done.send(result);
            });
        } else {
            // Regular files cannot use the Unix pipe reactor. Keep synchronous
            // writes off the scheduler and bound the final acknowledgement.
            std::thread::Builder::new()
                .name("worker-output".into())
                .spawn(move || {
                    let mut out = std::fs::File::from(fd);
                    let result = std::iter::from_fn(|| rx.blocking_recv()).try_for_each(
                        |Frame(frame, _hold)| out.write_all(&frame).and_then(|_| out.flush()),
                    );
                    let _ = done.send(result);
                })
                .map_err(|e| e.to_string())?;
        }
        Ok((
            Self {
                tx,
                draining: Arc::default(),
                failed: Arc::default(),
                wake: Arc::default(),
                resident,
            },
            receipt,
        ))
    }

    pub fn accepts_input(&self) -> bool {
        !self.failed.load(Ordering::Acquire) && self.tx.capacity() > 16
    }

    pub fn report(&self, event: Value) {
        // 常驻进程可能监督其他主体的作业。部署诊断不能绕过业务查询授权。
        if self.resident
            && event.get("event").is_some()
            && !matches!(
                event["event"].as_str(),
                Some("serve_ready" | "idle" | "draining" | "control_rejected")
            )
        {
            return;
        }
        // 64 bounded frames for two slots. In case of backpressure refuse
        // more commands and drain the existing work, without marking it failed.
        if self.tx.capacity() <= 16
            && matches!(
                event["event"].as_str(),
                Some("renewed" | "candidate_skipped" | "idle")
            )
        {
            self.drain();
            return;
        }
        if let Ok(mut frame) = encode_record(&event, 2047) {
            frame.push(b'\n');
            self.reply(Frame(frame, None));
        } else {
            self.failed.store(true, Ordering::Release);
            self.drain();
        }
    }

    pub fn drain(&self) {
        self.draining.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    pub fn reply(&self, frame: Frame) {
        if self.tx.try_send(frame).is_ok() {
            // Reserve the tail for the two outstanding jobs, an accepted
            // command and shutdown. A full pipe cannot stall the writer.
            if self.tx.capacity() <= 16 {
                self.drain();
            }
            return;
        }
        self.failed.store(true, Ordering::Release);
        self.drain();
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::Acquire)
    }

    pub fn watch_shutdown(&self) -> Result<tokio::task::JoinHandle<()>> {
        let mut term = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;
        let monitor = self.clone();
        Ok(tokio::spawn(async move {
            let name = tokio::select! {
                _=monitor.tx.closed()=>{
                    monitor.failed.store(true, Ordering::Release);
                    monitor.drain();
                    return;
                },
                _=term.recv()=>"SIGTERM",
                _=interrupt.recv()=>"SIGINT",
            };
            monitor.shutdown(name);
            monitor.wake.notify_one();
        }))
    }

    pub async fn flush(self, receipt: oneshot::Receiver<io::Result<()>>) -> Result<()> {
        let failed = self.failed.load(Ordering::Acquire);
        drop(self);
        match tokio::time::timeout(Duration::from_secs(5), receipt).await {
            Ok(Ok(Ok(()))) if !failed => Ok(()),
            _ => Err("Worker 诊断或控制答复交付未确认，请按原身份查证。".into()),
        }
    }
}

pub(super) struct Commands {
    input: Receiver,
    pub subject: AuthenticatedSubject,
    bytes: Vec<u8>,
    scanned: usize,
    limit: usize,
}

impl Commands {
    pub fn open(resident: bool) -> Result<Option<Self>> {
        let Ok(actor) = std::env::var("ONLYALPHA_OPERATOR_SUBJECT_ID") else {
            return Ok(None);
        };
        for fd in [io::stdin().as_fd(), io::stdout().as_fd()] {
            let mode = rustix::fs::fstat(fd).map_err(|e| e.to_string())?.st_mode;
            if rustix::fs::FileType::from_raw_mode(mode) != rustix::fs::FileType::Fifo {
                return Ok(None);
            }
        }
        let subject =
            AuthenticatedSubject::from_authenticated_identity(&actor).map_err(|e| e.to_string())?;
        let input = Receiver::from_owned_fd(
            io::stdin()
                .as_fd()
                .try_clone_to_owned()
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Ok(Some(Self {
            input,
            subject,
            bytes: Vec::new(),
            scanned: 0,
            limit: if resident {
                OperatorRequest::FRAME_LIMIT + 1
            } else {
                1024
            },
        }))
    }

    // 认领和空闲退出前直接核对非阻塞管道，不能依赖异步就绪通知已送达。
    pub fn try_next(&mut self) -> Result<Poll<Option<OperatorRequest>>> {
        loop {
            if let Some(offset) = self.bytes[self.scanned..].iter().position(|b| *b == b'\n') {
                let end = self.scanned + offset;
                self.scanned = 0;
                let frame = self.bytes.drain(..=end).collect();
                return OperatorRequest::decode(frame)
                    .map(|request| Poll::Ready(Some(request)))
                    .map_err(str::to_owned);
            }
            self.scanned = self.bytes.len();
            if self.bytes.len() >= self.limit {
                return Err("Worker 控制帧超限。".into());
            }
            let mut buf = [0; 1024];
            let available = buf.len().min(self.limit - self.bytes.len());
            match rustix::io::read(&self.input, &mut buf[..available]) {
                Ok(0) => return self.eof().map(Poll::Ready),
                Ok(n) => self.bytes.extend_from_slice(&buf[..n]),
                Err(rustix::io::Errno::AGAIN) => return Ok(Poll::Pending),
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    fn eof(&self) -> Result<Option<OperatorRequest>> {
        if self.bytes.is_empty() {
            Ok(None)
        } else {
            Err("Worker 控制帧不完整。".into())
        }
    }

    // 部分帧只保存在当前读端，select 让位给心跳或预读时不会丢失。
    pub async fn next(&mut self) -> Result<Option<OperatorRequest>> {
        loop {
            if let Poll::Ready(next) = self.try_next()? {
                return Ok(next);
            }
            let mut buf = [0; 1024];
            let available = buf.len().min(self.limit - self.bytes.len());
            let n = self
                .input
                .read(&mut buf[..available])
                .await
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return self.eof();
            }
            self.bytes.extend_from_slice(&buf[..n]);
        }
    }
}
