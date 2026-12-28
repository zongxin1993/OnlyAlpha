//! 从请求启动到释放槽位。这一层不持有写会话，也不能授予执行权。
#[path = "dispatch.rs"]
mod dispatch;
pub(crate) use dispatch::Dispatch;

use std::{
    io,
    process::{Child, ChildStdin, ChildStdout, ExitStatus},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Semaphore, SemaphorePermit, mpsc::Sender, oneshot, watch},
    task,
};

pub(super) const LIMIT: Duration = Duration::from_secs(120);
pub(super) const REAP_WINDOW: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Exit {
    pub(super) pid: u32,
    pub(super) status: ExitStatus,
    pub(super) elapsed: Duration,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SpawnError {
    pub(super) raw_os_error: Option<i32>,
    pub(super) kind: io::ErrorKind,
}

/// 两种释放证明互斥。没有启动任务的正常返回，不能凭空句柄推断未创建。
pub(crate) enum Release<T, E> {
    NotCreated {
        reason: Option<E>,
        spawn: Option<SpawnError>,
    },
    Joined {
        exit: Exit,
        operation: Option<Result<T, E>>,
        reservation: SemaphorePermit<'static>,
    },
}

// 只在持权复核确认取消意图后调用。隔离、失权和排空只关闭通道。
pub(crate) fn confirm_cancel(cancelled: &mut bool, stop: &mut Option<oneshot::Sender<()>>) -> bool {
    *cancelled = true;
    stop.take().is_some_and(|sender| sender.send(()).is_ok())
}

impl<T, E> Release<T, E> {
    // 只核对退出和汇合。控制层还需排除未确证结果，再按锁内意图收尾。
    pub(crate) fn joined_on_cancel(&self, confirmed: bool) -> bool {
        confirmed
            && matches!(
                self,
                Self::Joined { exit, operation: Some(_), .. } if exit.status.success()
            )
    }

    pub(crate) fn matches(&self, pid: Option<u32>, observed: Option<&Exit>) -> bool {
        match self {
            Self::NotCreated { .. } => pid.is_none() && observed.is_none(),
            Self::Joined { exit, .. } => Some(exit.pid) == pid && Some(exit) == observed,
        }
    }
}

pub(crate) enum Event<T, E> {
    Started(usize, u32),
    Ready(usize, Arc<Dispatch>),
    Reaped(usize, Exit),
    Pending(usize),
    Unreaped(usize, u32),
    Released(usize, Release<T, E>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Purpose {
    Execution,
    Validation,
}

pub(super) struct Supervisor<T, E> {
    pub slot: usize,
    pub started: Instant,
    pub runtime_limit: Duration,
    pub events: Sender<Event<T, E>>,
    pub stop: oneshot::Receiver<()>,
    pub purpose: Purpose,
    pub reservations: &'static Semaphore,
}

/// 进程和收发任务共用一个槽位，必须一同交给监督循环，直到两者都已汇合。
struct Running<T, E> {
    child: Child,
    operation: task::JoinHandle<Option<Result<T, E>>>,
    dispatch: Arc<Dispatch>,
    cancelled: Arc<AtomicBool>,
    window: watch::Receiver<Option<Instant>>,
    abort: bool,
    pending: bool,
    reservation: SemaphorePermit<'static>,
}

/// 仅限启动线程使用一次。监督者在提交阻塞工作之前就拥有交接位置。
pub(super) struct Launch<'a> {
    child: &'a Mutex<Option<(Child, Option<io::PipeWriter>)>>,
    spawn_error: &'a mut Option<SpawnError>,
    stopped: &'a AtomicBool,
    deadline: Instant,
}

impl Launch<'_> {
    // Mac 使用独立的只读管道代替子进程的标准错误。父端不写数据，写端与
    // 原 Child 一起交接。请求发完、复核失败或收发线程退出均不能提前关掉它。
    #[cfg(target_os = "macos")]
    pub fn spawn_compute(self, command: &mut std::process::Command) -> io::Result<u32> {
        let (reader, writer) = io::pipe()?;
        command.stderr(reader);
        self.create(|| command.spawn(), Some(writer))
    }

    // macOS 只有启用 backend-test 的 storage 集成测试可注入受控的创建操作。
    #[cfg(any(not(target_os = "macos"), all(test, feature = "backend-test")))]
    pub fn spawn(self, create: impl FnOnce() -> io::Result<Child>) -> io::Result<u32> {
        self.create(create, None)
    }

    fn create(
        self,
        create: impl FnOnce() -> io::Result<Child>,
        liveness: Option<io::PipeWriter>,
    ) -> io::Result<u32> {
        let mut target = self.child.lock().expect("唯一启动线程");
        if self.stopped.load(Ordering::Acquire) || Instant::now() >= self.deadline {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // 只记录创建调用本身的错误。上面的停止或超时也会返回 Interrupted。
        let child = create().inspect_err(|error| {
            *self.spawn_error = Some(SpawnError {
                raw_os_error: error.raw_os_error(),
                kind: error.kind(),
            });
        })?;
        // spawn 一旦成功就写入原槽，之后即使线程异常退出也能取回 Child。
        let pid = child.id();
        target.replace((child, liveness));
        Ok(pid)
    }
}

pub(super) struct Pipes<T, E> {
    pub pid: u32,
    pub input: ChildStdin,
    pub output: ChildStdout,
    pub gate: Gate<T, E>,
}

pub(super) struct Gate<T, E> {
    slot: usize,
    events: Sender<Event<T, E>>,
    purpose: Purpose,
    dispatch: Arc<Dispatch>,
    permission: oneshot::Receiver<Instant>,
    stopped: Arc<AtomicBool>,
    end: Instant,
    window: watch::Sender<Option<Instant>>,
}

impl<T, E> Gate<T, E> {
    /// 仅在握手通过后进入。准备验证没有 Attempt，不得获取派发许可。
    pub fn begin(self) -> Option<impl FnOnce() -> bool> {
        let end = self.end;
        if self.stopped.load(Ordering::Acquire) || Instant::now() >= end {
            return None;
        }
        let until = match self.purpose {
            Purpose::Validation => end,
            Purpose::Execution => {
                self.events
                    .blocking_send(Event::Ready(self.slot, self.dispatch))
                    .ok()?;
                tokio::runtime::Handle::current()
                    .block_on(async {
                        tokio::select! {
                            biased;
                            _=tokio::time::sleep_until(end.into())=>None,
                            permit=self.permission=>permit.ok(),
                        }
                    })?
                    .min(end)
            }
        };
        if self.stopped.load(Ordering::Acquire) || Instant::now() >= until {
            return None;
        }
        self.window.send(Some(until)).ok()?;
        Some(move || {
            !self.stopped.load(Ordering::Acquire)
                && Instant::now() < until
                && self.window.send(None).is_ok()
        })
    }
}

impl<T: Send + 'static, E: Send + 'static> Supervisor<T, E> {
    pub async fn start<P: Send + 'static>(
        mut self,
        deadline: Instant,
        launch: impl FnOnce(Launch<'_>) -> Result<P, E> + Send + 'static,
        operate: impl FnOnce(P, Pipes<T, E>) -> Result<T, E> + Send + 'static,
        wait: impl FnMut(&mut Child) -> io::Result<Option<ExitStatus>>,
    ) {
        let end = self.started + LIMIT;
        let deadline = deadline.min(end);
        let skipped = Release::NotCreated {
            reason: None,
            spawn: None,
        };
        if self.stopped() || Instant::now() >= deadline {
            self.release(skipped).await;
            return;
        }
        let Ok(reservation) = self.reservations.try_acquire() else {
            self.release(skipped).await;
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let stopped = cancelled.clone();
        let handoff = Arc::new(Mutex::new(None));
        let child = handoff.clone();
        // Linux 下 PDEATHSIG 绑定创建线程。长作业单独留住该线程到回收，
        // 避免让整个阻塞线程池都按最长历史区间保活。
        let retain_parent = cfg!(target_os = "linux") && self.runtime_limit > LIMIT;
        let (parent, reaped) = oneshot::channel::<()>();
        let (launched, mut start) = oneshot::channel();
        let launcher = task::spawn_blocking(move || {
            let mut spawn_error = None;
            let result = launch(Launch {
                child: &child,
                spawn_error: &mut spawn_error,
                stopped: &stopped,
                deadline,
            });
            if launched.send((result, spawn_error)).is_ok() && retain_parent {
                let _ = reaped.blocking_recv();
            }
        });
        let mut pending = false;
        let joined = tokio::select! {
            biased;
            _=&mut self.stop=>None,
            _=tokio::time::sleep_until(deadline.into())=>None,
            result=&mut start=>Some(result),
        };
        let mut abort = joined.is_none();
        let joined = if let Some(result) = joined {
            result
        } else {
            cancelled.store(true, Ordering::Release);
            let finish = (Instant::now() + REAP_WINDOW).min(end);
            match tokio::time::timeout_at(finish.into(), &mut start).await {
                Ok(result) => result,
                Err(_) => {
                    pending = true;
                    let _ = self.events.send(Event::Pending(self.slot)).await;
                    start.await
                }
            }
        };
        // 只在启动调用交接或异常退出后读取，控制线程不会等待仍在 spawn 内持有的锁。
        // 中毒反映的是线程异常，不能用它丢弃已交回的原句柄。
        let child = handoff.lock().unwrap_or_else(|e| e.into_inner()).take();
        if !pending && (joined.is_err() || Instant::now() >= end) {
            pending = true;
            let _ = self.events.send(Event::Pending(self.slot)).await;
        }
        let ((mut child, _liveness), prepared) = match (child, joined) {
            (None, Ok((Err(error), spawn))) => {
                self.release(Release::NotCreated {
                    reason: Some(error),
                    spawn,
                })
                .await;
                return;
            }
            (None, _) => {
                // 无创建结论也无可等待的句柄。保留监督者、原槽和许可，绝不
                // 通知控制侧已排空。其他槽继续独立调度，原尝试只能依原权属恢复。
                if !pending {
                    let _ = self.events.send(Event::Pending(self.slot)).await;
                }
                return std::future::pending().await;
            }
            (Some(child), Ok((Ok(prepared), _))) => (child, Some(prepared)),
            (Some(child), _) => (child, None),
        };
        abort |= pending || prepared.is_none() || Instant::now() >= deadline;
        let pid = child.id();
        let _ = self.events.send(Event::Started(self.slot, pid)).await;
        if !abort {
            abort = self.stopped();
        }
        let (dispatch, permission) = Dispatch::new(end);
        // 只有成功发送获准请求后，Gate 才会切换到按历史长度计算的时限。
        let (window_tx, window) = watch::channel(Some(end));
        let gate = Gate {
            slot: self.slot,
            purpose: self.purpose,
            events: self.events.clone(),
            stopped: cancelled.clone(),
            end,
            dispatch: dispatch.clone(),
            permission,
            window: window_tx,
        };
        let input = child.stdin.take();
        let output = child.stdout.take();
        let operation = task::spawn_blocking(move || {
            if abort || gate.stopped.load(Ordering::Acquire) {
                return None;
            }
            Some(operate(
                prepared?,
                Pipes {
                    pid,
                    input: input?,
                    output: output?,
                    gate,
                },
            ))
        });
        let running = Running {
            child,
            operation,
            dispatch,
            cancelled,
            window,
            abort,
            pending,
            reservation,
        };
        self.monitor(running, wait).await;
        drop(parent);
        let _ = launcher.await;
    }

    fn stopped(&mut self) -> bool {
        !matches!(
            self.stop.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        )
    }

    async fn release(&self, proof: Release<T, E>) {
        let _ = self.events.send(Event::Released(self.slot, proof)).await;
    }

    async fn monitor(
        mut self,
        running: Running<T, E>,
        mut wait: impl FnMut(&mut Child) -> io::Result<Option<ExitStatus>>,
    ) {
        let Running {
            mut child,
            mut operation,
            dispatch,
            cancelled,
            mut window,
            mut abort,
            mut pending,
            reservation,
        } = running;
        let end = self.started + self.runtime_limit;
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut completed = None;
        let mut verifier_lost = false;
        let mut cancel_requested = false;
        let mut exit = None;
        let mut killing = None;
        let mut dispatching = true;
        loop {
            if exit.is_none() {
                match wait(&mut child) {
                    Ok(Some(status)) => {
                        // 控制端可能仍在等待数据库复核。先撤销排队的许可再通知回收，
                        // 已交付的请求仍须等待原复核任务汇合。
                        dispatch.revoke();
                        let observed = Exit {
                            pid: child.id(),
                            status,
                            elapsed: self.started.elapsed(),
                        };
                        let _ = self
                            .events
                            .send(Event::Reaped(self.slot, observed.clone()))
                            .await;
                        exit = Some(observed);
                    }
                    Ok(None) => {}
                    Err(_) => abort = true,
                }
            }
            let now = Instant::now();
            let until = (*window.borrow_and_update()).unwrap_or(end);
            if now >= until {
                abort = true;
            }
            if abort || matches!(completed, Some(None | Some(Err(_)))) {
                cancelled.store(true, Ordering::Release);
                if killing.is_none() {
                    dispatch.revoke();
                    if exit.is_none() {
                        let _ = child.kill();
                    }
                    killing = Some(now + REAP_WINDOW);
                }
            }
            // 复核任务异常不证明子进程失败。先撤销许可，再通知控制端隔离原尝试。
            // 即使原进程已正常回收，Pending 也必须先于 Released。
            if (now >= end || verifier_lost) && !pending {
                pending = true;
                let _ = self.events.send(Event::Pending(self.slot)).await;
            }
            if !pending && killing.is_some_and(|deadline| now >= deadline) {
                if exit.is_none() {
                    pending = true;
                    let _ = self
                        .events
                        .send(Event::Unreaped(self.slot, child.id()))
                        .await;
                } else if completed.is_none() {
                    pending = true;
                    let _ = self.events.send(Event::Pending(self.slot)).await;
                }
            }
            if let Some(observed) = &exit
                && let Some(result) = completed.take()
            {
                // 持权取消时原进程可能已退出，复核仍在运行。只保留在窗口内
                // 正常汇合的证明，关闭通道、超时和未决都不能恢复交接。
                let joined_on_cancel = cancel_requested
                    && observed.status.success()
                    && now < until
                    && killing.is_some_and(|deadline| now < deadline)
                    // 正常汇合的错误仍携带确证或未决分类，由控制层裁决。
                    && result.is_some();
                self.release(Release::Joined {
                    exit: observed.clone(),
                    operation: if pending || (abort && !joined_on_cancel) {
                        None
                    } else {
                        result
                    },
                    reservation,
                })
                .await;
                return;
            }
            tokio::select! {
                biased;
                stop=&mut self.stop,if !abort=>{
                    cancel_requested = stop.is_ok() && self.purpose == Purpose::Execution;
                    abort = true;
                },
                _=tokio::time::sleep_until(end.into()),if !pending=>{},
                _=tokio::time::sleep_until(until.into()),if !abort && until<end=>{},
                changed=window.changed(),if dispatching=>dispatching=changed.is_ok(),
                result=&mut operation,if completed.is_none()=>{
                    completed = Some(match result {
                        Ok(value) => value,
                        Err(_) => {
                            verifier_lost = true;
                            None
                        }
                    });
                }
                _=tokio::time::sleep_until(killing.unwrap_or(end).into()),if !pending && killing.is_some()=>{},
                _=tick.tick(),if exit.is_none()=>{},
            }
        }
    }
}
