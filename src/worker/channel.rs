//! Only the control host receives authenticated commands. A blocked diagnostic
//! pipe must not park the current-thread runtime or keep its writer lock alive.
use crate::admission::{AuthenticatedSubject, OperatorRequest};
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
    sync::{mpsc, oneshot},
};

type Result<T> = std::result::Result<T, String>;

#[derive(Clone)]
pub(super) struct Reporter {
    tx: mpsc::Sender<Vec<u8>>,
    pub draining: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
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

impl Reporter {
    fn shutdown(&self, name: &str) {
        if !self.draining.swap(true, Ordering::AcqRel) {
            self.report(json!({"event":"draining","signal":name}));
        }
    }
    pub fn open() -> Result<(Self, oneshot::Receiver<io::Result<()>>)> {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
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
                    while let Some(frame) = rx.recv().await {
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
                    let result = std::iter::from_fn(|| rx.blocking_recv())
                        .try_for_each(|frame| out.write_all(&frame).and_then(|_| out.flush()));
                    let _ = done.send(result);
                })
                .map_err(|e| e.to_string())?;
        }
        Ok((
            Self {
                tx,
                draining: Arc::default(),
                failed: Arc::default(),
            },
            receipt,
        ))
    }

    pub fn accepts_input(&self) -> bool {
        !self.failed.load(Ordering::Acquire) && self.tx.capacity() > 16
    }

    pub fn report(&self, event: Value) {
        // 64 bounded frames for two slots. In case of backpressure refuse
        // more commands and drain the existing work, without marking it failed.
        if self.tx.capacity() <= 16
            && matches!(
                event["event"].as_str(),
                Some("renewed" | "candidate_skipped" | "idle")
            )
        {
            self.draining.store(true, Ordering::Release);
            return;
        }
        if let Ok(mut frame) = encode_record(&event, 2047) {
            frame.push(b'\n');
            if self.tx.try_send(frame).is_ok() {
                // Reserve the tail for the two outstanding jobs, an accepted
                // command and shutdown. A full pipe cannot stall the writer.
                if self.tx.capacity() <= 16 {
                    self.draining.store(true, Ordering::Release);
                }
                return;
            }
        }
        self.failed.store(true, Ordering::Release);
        self.draining.store(true, Ordering::Release);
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
                _=term.recv()=>"SIGTERM",
                _=interrupt.recv()=>"SIGINT",
            };
            monitor.shutdown(name);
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
}

impl Commands {
    pub fn open() -> Result<Option<Self>> {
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
        }))
    }

    // 认领和空闲退出前直接核对非阻塞管道，不能依赖异步就绪通知已送达。
    pub fn try_next(&mut self) -> Result<Poll<Option<OperatorRequest>>> {
        loop {
            if let Some(end) = self.bytes.iter().position(|b| *b == b'\n') {
                let frame = self.bytes.drain(..=end).collect();
                return OperatorRequest::decode(frame)
                    .map(|request| Poll::Ready(Some(request)))
                    .map_err(str::to_owned);
            }
            if self.bytes.len() >= 1024 {
                return Err("Worker 控制帧超限。".into());
            }
            let mut buf = [0; 1024];
            match rustix::io::read(&self.input, &mut buf[..1024 - self.bytes.len()]) {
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
            let n = self
                .input
                .read(&mut buf[..1024 - self.bytes.len()])
                .await
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return self.eof();
            }
            self.bytes.extend_from_slice(&buf[..n]);
        }
    }
}
