//! 只在实际 SQL、派发许可和进程状态边界施加故障，业务命令走原控制管道。
mod memory_stop;

#[test]
fn memory_stop_prevents_restart() {
    memory_stop::memory_stop_prevents_restart();
}

use super::{
    WAIT,
    attempt::{Barrier, Fault, Queue, cancel, proxied, table_for},
    required,
    worker::diagnostics::Supervisor,
};
use onlyalpha_json::{Value, encode_record, json};
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
use std::{
    fs,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Take},
    net::unix::pipe::{Receiver, Sender},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{timeout, timeout_at},
};
use tokio_postgres::error::SqlState;

const RESEARCH: &str = "RESEARCH";

// 只在内存记下相对时间。控制屏障释放、宿主退出后才写观察管道。
pub(super) struct EventTimes {
    start: Instant,
    observations: Vec<(&'static str, Duration)>,
}

impl Default for EventTimes {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            observations: Vec::new(),
        }
    }
}

impl EventTimes {
    pub(super) fn observe(&mut self, event: &Value) {
        let mark = match event["event"].as_str() {
            Some("claimed") => "claimed",
            Some("renewed") => "renewed",
            Some("child_started") => "child_started",
            Some("dispatched") => "dispatched",
            Some("attempt_failed") if event.get("spawn_error").is_some() => "not_created",
            Some("candidate_verified") => "verified",
            Some("cancelled") => "cancelled",
            Some("stopped") if event["reaped"] == true => {
                if let Some(ms) = event["elapsed_ms"].as_u64() {
                    self.observations
                        .push(("child_lifetime", Duration::from_millis(ms)));
                }
                "reaped"
            }
            Some("worker_ready") => "worker_ready",
            _ => return,
        };
        self.observations.push((mark, self.start.elapsed()));
    }

    pub(super) fn report(&self) {
        let exit = self.start.elapsed();
        for (name, elapsed) in &self.observations {
            if *name == "child_lifetime" {
                super::Stage::record(name, *elapsed);
            } else {
                super::report(format_args!("offset {name} {}", elapsed.as_micros()));
            }
        }
        super::Stage::record("worker_exit", exit);
    }
}

pub(super) struct Worker {
    pub(super) process: Supervisor,
    pub(super) events: Vec<Value>,
    pub(super) input: Sender,
    pub(super) output: BufReader<Take<Receiver>>,
    host: OwnedFd,
    barriers: mpsc::Receiver<Barrier>,
    proxy: Option<JoinHandle<()>>,
    started: Instant,
    timings: EventTimes,
    spot: Option<SpotClock>,
    launch: Option<LaunchClock>,
}

#[derive(Default)]
struct LaunchClock {
    first: Option<Instant>,
    renewals: u32,
    last_renewal: Option<Instant>,
}

impl LaunchClock {
    fn check(
        &mut self,
        frame: &Value,
        barriers: &mut mpsc::Receiver<Barrier>,
        observed: Option<Barrier>,
    ) {
        let name = frame["event"].as_str().unwrap();
        if !matches!(
            name,
            "claimed" | "renewed" | "dispatched" | "candidate_verified" | "attempt_failed"
        ) {
            assert!(observed.is_none(), "D 的续租提交与控制帧不符");
            return;
        }
        let barrier =
            observed.unwrap_or_else(|| barriers.try_recv().expect("控制帧前缺少原提交回执"));
        let Barrier::LaunchCommit(action, committed) = barrier else {
            panic!("启动诊断的原会话提交顺序不符");
        };
        assert_eq!(name, action.event);
        assert_eq!(frame["kind"], RESEARCH);
        assert_eq!(frame["run_id"], action.run);
        assert_eq!(frame["attempt_id"], action.attempt);
        assert_eq!(frame["worker_id"], action.worker);
        assert_eq!(frame["attempt_number"], 1);
        assert_eq!(frame["fencing_token"], 1);
        assert!(action.began <= committed && committed <= action.began + Duration::from_secs(5));
        assert!(committed.elapsed() <= WAIT);
        if self.first.is_none() {
            assert_eq!(name, "claimed");
            assert_eq!(frame["slot"], 0);
            self.first = Some(action.began);
        }
        if frame["slot"] == 0 && matches!(name, "renewed" | "candidate_verified") {
            let due = self.first.unwrap() + Duration::from_secs(30 * u64::from(self.renewals + 1));
            // 认领事务在调度起点之后至多 5 秒可见。每一轮都对齐同一起点。
            assert!(
                committed <= due + Duration::from_secs(1 + 5),
                "D 错过原续租时隙"
            );
            if name == "renewed" {
                assert!(
                    action.began + Duration::from_secs(5) >= due,
                    "D 在时隙前续租"
                );
                self.renewals += 1;
                self.last_renewal = Some(committed);
            }
        }
    }

    fn resume_by(&self) -> Instant {
        // 首次写事务早于子进程启动。至少留下一个原动作预算给恢复、回收与父复核。
        self.first.expect("未见首笔认领") + Duration::from_secs(120 - 5)
    }
}

// 单槽回测从认领开始计时。握手跨过续租时隙后，交接仍沿用同一轮次。
struct SpotClock {
    first: Instant,
    round: u64,
}

impl SpotClock {
    fn due(&self) -> Instant {
        self.first + Duration::from_secs(30 * self.round)
    }

    fn deadline(&self) -> Instant {
        self.due() + Duration::from_secs(1 + 5)
    }

    fn commit(&mut self, began: Instant, committed: Instant, renewal: bool) -> Instant {
        assert!(began <= committed && committed <= self.deadline());
        assert!(committed.duration_since(began) <= Duration::from_secs(5));
        if renewal {
            // 写事务在调度起点之后才可见，认领本身至多占用 5 秒。
            assert!(self.round <= 4 && began + Duration::from_secs(5) >= self.due());
            self.round += 1;
        }
        committed + WAIT
    }
}

/// 异常、取消和超时退出也要唤醒本次暂停的原进程。只使用已核实的 pidfd。
pub(super) struct Resume<'a>(Option<&'a OwnedFd>);

impl Resume<'_> {
    pub(super) fn resume(&mut self) -> std::io::Result<()> {
        pidfd_send_signal(self.0.expect("尚未恢复的原进程"), Signal::CONT)?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for Resume<'_> {
    fn drop(&mut self) {
        if let Some(fd) = self.0
            && let Err(error) = pidfd_send_signal(fd, Signal::CONT)
        {
            use std::io::Write;
            let _ = writeln!(std::io::stderr().lock(), "恢复原测试进程失败 {error}");
        }
    }
}

impl Worker {
    pub(super) async fn start(
        queue: &Queue,
        expected: &[(&str, &str, &str)],
        fault: Fault,
    ) -> Self {
        Self::start_batch(queue, expected, fault, None).await
    }

    pub(super) async fn cancel_before_claim(
        queue: &Queue,
        expected: &[(&str, &str, &str)],
        op: &str,
        receipt: &Value,
    ) {
        let id = &receipt["command_id"];
        let mut batch = Vec::new();
        for request in ["before-claim", "extra"] {
            batch.extend(
                encode_record(
                    &json!({"request_id":request,"op":op,"body":{"command_id":id}}),
                    1023,
                )
                .unwrap(),
            );
            batch.push(b'\n');
        }
        let worker = Self::start_batch(queue, expected, Fault::None, Some(&batch)).await;
        let events = worker.finish(true).await;
        assert_eq!(events.len(), 4, "{events:?}");
        assert_eq!(events[1]["request_id"], "extra");
        assert_eq!(events[1]["error"]["code"], "UNAVAILABLE");
        assert_eq!(
            events[2],
            json!({"request_id":"before-claim","result":{"command_id":id,"cancellation_recorded":true}})
        );
        assert_eq!(events[3]["event"], "idle");
    }

    async fn start_batch(
        queue: &Queue,
        expected: &[(&str, &str, &str)],
        fault: Fault,
        early: Option<&[u8]>,
    ) -> Self {
        queue.writer(0).await;
        let before = queue.controls(expected).await;
        let watch_spot = matches!(expected, [("BACKTEST", _, "QUEUED" | "RUNNING")]);
        let (mut command, barriers, proxy) = proxied("A", fault, watch_spot).await;
        let started = Instant::now();
        let mut process = Supervisor(
            command
                .env(
                    "ONLYALPHA_OPERATOR_SUBJECT_ID",
                    "onlyalpha-storage-operator",
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let host = pidfd_open(Pid::from_child(&process.0), PidfdFlags::empty()).unwrap();
        let input = Sender::from_owned_fd(process.0.stdin.take().unwrap().into()).unwrap();
        let output = Receiver::from_owned_fd(process.0.stdout.take().unwrap().into()).unwrap();
        let mut worker = Self {
            process,
            host,
            input,
            output: BufReader::new(output.take(512 * 1024)),
            events: Vec::new(),
            barriers,
            proxy: Some(proxy),
            started,
            timings: EventTimes {
                start: started,
                observations: Vec::new(),
            },
            spot: None,
            launch: (fault == Fault::FirstDispatch).then(LaunchClock::default),
        };
        let ready = worker.event("worker_ready").await;
        assert_eq!(
            ready["generation"],
            required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
        );
        let Some(Barrier::Scheduling(release)) =
            timeout(WAIT, worker.barriers.recv()).await.unwrap()
        else {
            panic!("未截获原宿主排队检查");
        };
        queue.writer(1).await;
        assert_eq!(queue.controls(expected).await, before);
        if fault == Fault::FirstDispatch {
            assert!(
                before
                    .iter()
                    .all(|(revision, rows)| *revision == 0 && rows == "[]")
            );
            let rows = queue
                .client
                .query(
                    "SELECT run_id::text FROM public.research_run
                WHERE state IN ('QUEUED','RUNNING','CANCEL_REQUESTED') ORDER BY queued_at,run_id",
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(rows.len(), 4);
            assert_eq!(expected.len(), 4);
            for (row, &(kind, id, state)) in rows.iter().zip(expected) {
                assert_eq!(
                    (kind, row.get::<_, &str>(0), state),
                    (RESEARCH, id, "QUEUED")
                );
            }
        }
        if let Some(batch) = early {
            // 查询尚未发往数据库。一次写入两个完整请求，首个占位，其余必须明确拒绝。
            assert!(batch.len() <= 512);
            assert_eq!(
                timeout(WAIT, worker.input.write(batch))
                    .await
                    .unwrap()
                    .unwrap(),
                batch.len()
            );
        }
        release.send(()).unwrap();
        if watch_spot {
            let Some(Barrier::SpotClaim(began)) =
                timeout(WAIT, worker.barriers.recv()).await.unwrap()
            else {
                panic!("未观察到原回测认领事务");
            };
            worker.spot = Some(SpotClock {
                first: began,
                round: 1,
            });
        }
        if fault == Fault::InFlight {
            assert!(matches!(
                timeout(WAIT, worker.barriers.recv()).await.unwrap(),
                Some(Barrier::Began)
            ));
            worker.note("认领写事务开始");
        }
        worker
    }

    fn note(&self, event: &str) {
        eprintln!(
            "Worker PID={} +{:?} {event}",
            self.process.0.id(),
            self.started.elapsed()
        );
    }

    pub(super) async fn locked(&mut self) -> oneshot::Sender<()> {
        let Some(Barrier::Locked(release)) = timeout(WAIT, self.barriers.recv()).await.unwrap()
        else {
            panic!("未到达原会话的协议屏障");
        };
        self.note("原会话到达协议屏障");
        release
    }

    pub(super) async fn heartbeat_barrier(&mut self) -> (Instant, oneshot::Sender<()>) {
        let Some(Barrier::Heartbeat { began, release }) =
            timeout(WAIT, self.barriers.recv()).await.unwrap()
        else {
            panic!("未截获原会话续租提交");
        };
        self.note(&format!("续租提交前已用 {:?}", began.elapsed()));
        (began, release)
    }

    /// 输出积压时从原写会话独立观察服务端提交和最后一次设置复核。
    pub(super) async fn confirm_control(&mut self, heartbeat: Option<Instant>, sent: Instant) {
        let Some(Barrier::ControlCommit {
            began,
            committed,
            renewal,
        }) = timeout(WAIT, self.barriers.recv()).await.unwrap()
        else {
            panic!("未收到控制事务提交回执");
        };
        let deadline = began + Duration::from_secs(5);
        let Some(Barrier::Restored(restored)) = timeout_at(deadline.into(), self.barriers.recv())
            .await
            .expect("提交后未在原会话时限内完成设置复核")
        else {
            panic!("未收到原会话设置复核结果");
        };
        self.note(&format!(
            "{}提交 {:?}，恢复复核 {:?}",
            if renewal { "续租" } else { "取消" },
            committed.duration_since(began),
            restored.duration_since(began)
        ));
        assert!(began <= committed && committed <= restored && restored <= deadline);
        assert_eq!(renewal, heartbeat.is_some());
        if let Some(start) = heartbeat {
            assert_eq!(began, start);
            assert!(committed >= sent);
        } else {
            assert!(sent <= began && began <= sent + Duration::from_secs(31));
            assert!(restored <= sent + Duration::from_secs(36));
        }
    }

    /// 单槽回测从认领事务起固定每 30 秒续租。子进程退出后，父进程独立
    /// 重演仍可能跨轮。每次数据库提交都要在原响应时限内收到对应的帧。
    pub(super) async fn spot_handoff(
        &mut self,
        child: &FrozenChild,
    ) -> Option<oneshot::Sender<()>> {
        self.spot_terminal(child, "candidate_verified").await
    }

    pub(super) async fn spot_failure(&mut self, child: &FrozenChild) -> Value {
        assert!(self.spot_terminal(child, "attempt_failed").await.is_none());
        self.events.last().unwrap().clone()
    }

    pub(super) fn pause_for_response(&self) -> Resume<'_> {
        pidfd_send_signal(&self.host, Signal::STOP).unwrap();
        Resume(Some(&self.host))
    }

    pub(super) async fn hold_rejection(&mut self, child: &FrozenChild) -> oneshot::Sender<()> {
        self.spot_terminal(child, "attempt_failed").await.unwrap()
    }

    fn before_dispatch_renewal(&mut self, barrier: Barrier) -> Instant {
        let Barrier::ControlCommit {
            began,
            committed,
            renewal: true,
        } = barrier
        else {
            panic!("派发前缺少原续租提交");
        };
        self.spot.as_mut().unwrap().commit(began, committed, true)
    }

    // 普通重演不拦截派发。若先收到续租帧，代理必已在转发回包前报告提交。
    pub(super) async fn spot_dispatched(&mut self, child: &FrozenChild) {
        assert!(self.spot.is_some());
        loop {
            let frame = self.frame().await;
            child.check(&frame);
            if frame["event"] == "dispatched" {
                return;
            }
            assert_eq!(frame["event"], "renewed");
            let barrier = self.barriers.try_recv().expect("续租帧之前缺少提交");
            let deadline = self.before_dispatch_renewal(barrier);
            assert!(Instant::now() <= deadline, "未在原响应时限内收到续租帧");
        }
    }

    // D 握手可能跨过续租时隙。交回每笔续租让调用方立即查库，再等下一次屏障。
    pub(super) async fn launch_gate(&mut self, child: &FrozenChild) -> Option<oneshot::Sender<()>> {
        let barrier = timeout(WAIT, self.barriers.recv()).await.unwrap().unwrap();
        match barrier {
            Barrier::LaunchDispatch(action, release) => {
                assert_eq!(action.event, "dispatched");
                assert_eq!(action.run, child.run);
                assert_eq!(action.attempt, child.attempt);
                assert_eq!(action.worker, child.worker);
                Some(release)
            }
            Barrier::LaunchCommit(_, committed) => {
                let frame = timeout_at((committed + WAIT).into(), self.next(Some(barrier)))
                    .await
                    .expect("D 派发前续租提交后未收到原控制帧")
                    .unwrap();
                assert_eq!(frame["event"], "renewed");
                assert_eq!(frame["slot"], 0);
                assert_eq!(frame["pid"], child.pid);
                child.check(&frame);
                None
            }
            _ => panic!("未截获 D 的原派发事务或续租提交"),
        }
    }

    async fn dispatch_gate(&mut self, child: &FrozenChild) -> oneshot::Sender<()> {
        assert!(self.launch.is_none());
        if self.spot.is_none() {
            return self.locked().await;
        }
        loop {
            let barrier = timeout(WAIT, self.barriers.recv()).await.unwrap().unwrap();
            if let Barrier::Locked(release) = barrier {
                self.note("原会话到达协议屏障");
                return release;
            }
            let deadline = self.before_dispatch_renewal(barrier);
            let frame = timeout_at(deadline.into(), self.frame())
                .await
                .expect("派发前续租提交后未收到原控制帧");
            child.check(&frame);
            assert_eq!(frame["event"], "renewed");
        }
    }

    async fn spot_barrier(&mut self, child: &FrozenChild, stopped: &mut bool) -> Barrier {
        loop {
            tokio::select! {
                biased;
                barrier = self.barriers.recv() => return barrier.expect("原会话提前结束"),
                ready = self.output.fill_buf() => {
                    // 不取消已消费部分字节的帧读取。代理先通知屏障才转发提交回包，
                    // 二者同时到达时让原逻辑按屏障顺序消费输出。
                    let eof = ready.unwrap().is_empty();
                    if let Ok(barrier) = self.barriers.try_recv() {
                        return barrier;
                    }
                    assert!(!eof, "原 Worker 在续租或终结前退出");
                    let frame = self.frame().await;
                    assert_eq!(frame["event"], "stopped", "屏障前收到意外控制帧");
                    assert!(!*stopped, "重复回收原计算进程");
                    child.assert_reaped(&frame);
                    *stopped = true;
                }
            }
        }
    }

    async fn spot_terminal(
        &mut self,
        child: &FrozenChild,
        terminal: &str,
    ) -> Option<oneshot::Sender<()>> {
        let mut clock = self.spot.take().unwrap();
        let dispatched = self.events.last().unwrap();
        assert_eq!(dispatched["event"], "dispatched");
        child.check(dispatched);
        let mut stopped = false;
        for round in clock.round..=5 {
            let barrier = timeout_at(
                clock.deadline().into(),
                self.spot_barrier(child, &mut stopped),
            )
            .await
            .expect("原会话错过了本轮续租或交接");
            let (response, expected) = match barrier {
                Barrier::ControlCommit {
                    began,
                    committed,
                    renewal,
                } => {
                    let deadline = clock.commit(began, committed, renewal);
                    if renewal {
                        self.note(&format!("第 {round} 轮续租提交"));
                    }
                    (deadline, if renewal { "renewed" } else { terminal })
                }
                Barrier::Locked(release) if terminal == "candidate_verified" => {
                    if !stopped {
                        let frame = self.frame().await;
                        assert_eq!(frame["event"], "stopped");
                        child.assert_reaped(&frame);
                    }
                    self.note("原会话到达候选交接提交屏障");
                    return Some(release);
                }
                Barrier::RejectionCommit {
                    run,
                    attempt,
                    fence,
                    release,
                } if terminal == "attempt_failed" => {
                    assert_eq!(run, child.run);
                    assert_eq!(attempt, child.attempt);
                    assert_eq!(fence, child.fence);
                    if !stopped {
                        let frame = self.frame().await;
                        assert_eq!(frame["event"], "stopped");
                        child.assert_reaped(&frame);
                    }
                    self.note("原计算拒绝已复核，终结事务尚未提交");
                    return Some(release);
                }
                _ => panic!("回测原会话出现意外屏障"),
            };
            loop {
                let frame = timeout_at(response.into(), self.frame())
                    .await
                    .expect("回测控制事务已提交但未收到对应帧");
                child.check(&frame);
                if frame["event"] == "stopped" {
                    assert!(!stopped);
                    child.assert_reaped(&frame);
                    stopped = true;
                    continue;
                }
                assert_eq!(frame["event"], expected);
                if expected == terminal {
                    assert!(stopped);
                    return None;
                }
                break;
            }
        }
        panic!("原计算进程超出 120 秒仍未交接");
    }

    pub(super) fn pending_output(&self) -> u64 {
        rustix::io::ioctl_fionread(self.output.get_ref().get_ref()).unwrap()
    }

    async fn next(&mut self, observed: Option<Barrier>) -> Option<Value> {
        let event = crate::worker::diagnostics::next_frame(&mut self.output)
            .await
            .unwrap()?;
        if let Some(clock) = &mut self.launch {
            clock.check(&event, &mut self.barriers, observed);
        } else {
            assert!(observed.is_none(), "D 的续租提交与控制帧不符");
        }
        self.note(event["event"].as_str().unwrap_or("控制答复"));
        self.timings.observe(&event);
        self.events.push(event.clone());
        Some(event)
    }

    pub(super) async fn frame(&mut self) -> Value {
        self.next(None).await.expect("未收到预期 Worker 帧")
    }

    pub(super) async fn event(&mut self, name: &str) -> Value {
        loop {
            let frame = self.frame().await;
            if frame["event"] == name {
                return frame;
            }
            assert!(
                matches!(frame["event"].as_str(), Some("renewed" | "stopped")),
                "等待 {name} 时遇到意外控制帧"
            );
        }
    }

    pub(super) fn signal(&self, signal: Signal) {
        self.note(&format!("向宿主发送信号 {}", signal.as_raw()));
        pidfd_send_signal(&self.host, signal).unwrap();
        if signal == Signal::STOP {
            wait_stopped(self.process.0.id());
        }
    }

    async fn drain(&mut self, signal: Signal) {
        self.signal(signal);
        let draining = self.event("draining").await;
        assert_eq!(
            draining["signal"],
            if signal == Signal::TERM {
                "SIGTERM"
            } else {
                "SIGINT"
            }
        );
        self.signal(signal);
    }

    pub(super) async fn identify(
        &self,
        queue: &Queue,
        run: &str,
        claimed: &Value,
        started: &Value,
    ) -> FrozenChild {
        let child = self.bind_child(run, claimed, started);
        self.verify_attempt(queue, &child).await;
        child
    }

    // 只用本次宿主的原事件和内核进程身份绑定 pidfd。描述帧前中断必须先暂停，
    // 再查回同一 Attempt，不能把数据库往返放在暂停之前。
    pub(super) fn bind_child(&self, run: &str, claimed: &Value, started: &Value) -> FrozenChild {
        let pid = u32::try_from(started["pid"].as_u64().unwrap()).unwrap();
        let fd = pidfd_open(
            Pid::from_raw(pid.try_into().unwrap()).unwrap(),
            PidfdFlags::empty(),
        )
        .unwrap();
        let kind = claimed["kind"].as_str().unwrap();
        let child = FrozenChild {
            pid,
            fd,
            dispatch_release: None,
            run: run.to_owned(),
            attempt: claimed["attempt_id"].as_str().unwrap().to_owned(),
            worker: claimed["worker_id"].as_str().unwrap().to_owned(),
            number: claimed["attempt_number"]
                .as_i64()
                .unwrap()
                .try_into()
                .unwrap(),
            kind: kind.to_owned(),
            fence: claimed["fencing_token"].as_i64().unwrap(),
        };
        assert_eq!(self.events[0]["worker_id"], child.worker);
        child.check(claimed);
        child.check(started);
        let parent = self.process.0.id();
        let info = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        assert!(info.lines().any(|line| line == format!("PPid:\t{parent}")));
        assert_eq!(
            fs::read(format!("/proc/{pid}/cmdline")).unwrap(),
            match kind {
                RESEARCH => b"onlyalpha-research-compute\0",
                "BACKTEST" => b"onlyalpha-backtest-compute\0",
                _ => panic!("未知计算进程类型"),
            }
        );
        let executable = |id| {
            let file = fs::metadata(format!("/proc/{id}/exe")).unwrap();
            (file.dev(), file.ino())
        };
        assert_eq!(executable(pid), executable(parent));
        child
    }

    pub(super) async fn verify_attempt(&self, queue: &Queue, child: &FrozenChild) {
        let table = table_for(&child.kind);
        let fence = if child.kind == RESEARCH {
            "a.attempt_number::bigint"
        } else {
            "a.fencing_token"
        };
        let active = queue.client.query_one(
            &format!("SELECT a.attempt_id::text,a.worker_instance_id::text,a.attempt_number,
                    a.last_heartbeat_at+interval '120 seconds'=a.lease_expires_at
                    AND a.lease_expires_at>clock_timestamp() AND a.finished_at IS NULL
                    AND (SELECT count(*)=a.attempt_number-1 AND count(DISTINCT p.attempt_number)=count(*)
                         FROM public.{table}_attempt p WHERE p.run_id=a.run_id AND p.attempt_id<>a.attempt_id
                           AND p.attempt_number BETWEEN 1 AND a.attempt_number-1
                           AND p.state IN ('FAILED','EXPIRED') AND p.finished_at IS NOT NULL
                           AND p.worker_instance_id<>a.worker_instance_id),{fence}
             FROM public.{table}_attempt a JOIN public.{table} r USING(run_id)
             WHERE a.run_id=$1::text::uuid AND a.state='ACTIVE' AND r.state='RUNNING'"),
            &[&child.run],
        ).await.unwrap();
        assert!(active.get::<_, bool>(3));
        assert_eq!(active.get::<_, &str>(0), child.attempt);
        assert_eq!(active.get::<_, &str>(1), child.worker);
        assert_eq!(active.get::<_, i32>(2), child.number);
        assert_eq!(active.get::<_, i64>(4), child.fence);
        self.note(&format!(
            "核实在管子进程 PID={} 第 {} 次尝试",
            child.pid, child.number
        ));
    }

    pub(super) fn launch_resume_by(&self) -> Instant {
        self.launch.as_ref().unwrap().resume_by()
    }

    pub(super) fn launch_renewed_at(&self) -> Instant {
        self.launch
            .as_ref()
            .unwrap()
            .last_renewal
            .expect("D 缺少续租提交")
    }

    pub(super) async fn dispatch_frozen(&mut self, queue: &Queue, run: &str) -> FrozenChild {
        let claimed = self.event("claimed").await;
        let started = self.event("child_started").await;
        let child = self.identify(queue, run, &claimed, &started).await;
        let gate = self.dispatch_gate(&child).await;
        self.freeze_at_dispatch(queue, child, gate).await
    }

    pub(super) async fn freeze_at_dispatch(
        &mut self,
        queue: &Queue,
        mut child: FrozenChild,
        gate: oneshot::Sender<()>,
    ) -> FrozenChild {
        let error = queue
            .client
            .query_one(
                &format!(
                    "SELECT attempt_id FROM public.{}_attempt
             WHERE attempt_id=$1::text::uuid AND state='ACTIVE' FOR UPDATE NOWAIT",
                    table_for(&child.kind)
                ),
                &[&child.attempt],
            )
            .await
            .unwrap_err();
        assert_eq!(error.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
        // The compute process has completed the protocol handshake. Its pipes
        // cannot share the control pipes, even through an inherited duplicate.
        let parent = self.process.0.id();
        let control = [0, 1].map(|fd| fs::read_link(format!("/proc/{parent}/fd/{fd}")).unwrap());
        for file in fs::read_dir(format!("/proc/{}/fd", child.pid)).unwrap() {
            let target = fs::read_link(file.unwrap().path()).unwrap();
            assert!(!control.contains(&target));
        }
        let stdin = format!("/proc/{}/fd/0", child.pid);
        // 异常退出时先关本例持有的管道端，再恢复已暂停的计算子进程。
        let mut resume = Resume(None);
        let input = fs::File::open(&stdin).unwrap();
        assert_eq!(rustix::io::ioctl_fionread(&input).unwrap(), 0);
        let pipe = fs::read_link(&stdin).unwrap();
        let parent_has_pipe = || {
            fs::read_dir(format!("/proc/{parent}/fd"))
                .unwrap()
                .any(|entry| {
                    match fs::read_link(entry.unwrap().path()) {
                        Ok(target) => target == pipe,
                        // A concurrent close can remove an entry after read_dir.
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                        Err(e) => panic!("无法检查派发管道 {e}"),
                    }
                })
        };
        assert!(parent_has_pipe());
        let eof_guard = if child.kind == RESEARCH && self.launch.is_none() {
            // Research protocol fault cases need the original small frame
            // still in the pipe for inspection.
            child.signal(Signal::STOP);
            resume = Resume(Some(&child.fd));
            wait_stopped(child.pid);
            None
        } else {
            // 现货大输入和启动诊断的 D 都要先读尽原输入。仅延迟最后的 EOF，
            // 不读写管道数据，待原宿主关写端、原子进程读空后再暂停。
            Some(fs::OpenOptions::new().write(true).open(&stdin).unwrap())
        };
        // 仅给这一次派发计时。首个可派发时隙到来时，握手可能尚未完成。
        child.dispatch_release = Some(Instant::now());
        gate.send(()).unwrap();
        if let Some(guard) = eof_guard {
            let mut deadline = child.response_deadline();
            if let Some(clock) = &self.launch {
                deadline = deadline.min(clock.resume_by());
            }
            let result = timeout_at(deadline.into(), async {
                let dispatched = if self.spot.is_some() || self.launch.is_some() {
                    // 这两个场景都在放行屏障前逐笔核销握手期间的续租。
                    self.frame().await
                } else {
                    self.event("dispatched").await
                };
                assert_eq!(dispatched["event"], "dispatched");
                child.check(&dispatched);
                while parent_has_pipe() || rustix::io::ioctl_fionread(&input).unwrap() != 0 {
                    tokio::task::yield_now().await;
                }
                child.signal(Signal::STOP);
                resume = child.resume_guard();
                while !all_stopped(child.pid)? {
                    tokio::task::yield_now().await;
                }
                Ok::<_, std::io::Error>(())
            })
            .await;
            drop(guard);
            drop(input);
            let frozen = matches!(&result, Ok(Ok(()))) && Instant::now() < deadline;
            if frozen {
                // 只有确认暂停后才把恢复责任交给本例的后续取证步骤。
                resume.0 = None;
            }
            drop(resume);
            assert!(frozen, "未在派发窗口内传完原输入并暂停子进程 {result:?}");
        } else {
            let dispatched = self.event("dispatched").await;
            child.check(&dispatched);
            timeout(WAIT, async {
                while rustix::io::ioctl_fionread(&input).unwrap() <= 4 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            drop(input);
            self.note("研究计算输入已在原管道");
            resume.0 = None;
            drop(resume);
        }
        child
    }

    pub(super) async fn disconnect(&mut self) {
        if let Some(proxy) = self.proxy.take() {
            proxy.abort();
            assert!(proxy.await.unwrap_err().is_cancelled());
        }
    }

    async fn status(&mut self, success: bool) {
        let status = self
            .process
            .wait_for_exit(WAIT)
            .await
            .expect("Worker 未按时退出");
        self.note(&format!("宿主退出 {status}"));
        self.timings.report();
        assert_eq!(status.code(), Some(if success { 0 } else { 1 }));
    }

    pub(super) async fn unread(mut self, size: usize) {
        self.status(false).await;
        assert_eq!(self.pending_output(), size as u64);
        assert!(self.output.buffer().is_empty());
        self.disconnect().await;
        assert!(self.barriers.try_recv().is_err());
    }

    pub(super) async fn finish(mut self, success: bool) -> Vec<Value> {
        while self.next(None).await.is_some() {}
        self.status(success).await;
        crate::worker::diagnostics::worker_exit(&self.events, success).unwrap();
        self.disconnect().await;
        assert!(self.barriers.try_recv().is_err(), "宿主发起了额外事务");
        std::mem::take(&mut self.events)
    }
}

pub(super) fn all_stopped(pid: u32) -> std::io::Result<bool> {
    let mut count = 0;
    for thread in fs::read_dir(format!("/proc/{pid}/task"))? {
        let status = fs::read_to_string(thread?.path().join("status"))?;
        if !status.lines().any(|line| line.starts_with("State:\tT")) {
            return Ok(false);
        }
        count += 1;
    }
    Ok(count > 0)
}

fn wait_stopped(pid: u32) {
    let start = Instant::now();
    loop {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        if status.lines().any(|line| line.starts_with("State:\tT")) {
            return;
        }
        assert!(start.elapsed() < WAIT, "未确认暂停的目标进程");
        std::thread::yield_now();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(proxy) = &self.proxy {
            proxy.abort();
        }
    }
}

pub(super) struct FrozenChild {
    pub(super) pid: u32,
    pub(super) attempt: String,
    fd: OwnedFd,
    dispatch_release: Option<Instant>,
    run: String,
    worker: String,
    number: i32,
    kind: String,
    pub(super) fence: i64,
}

impl FrozenChild {
    pub(super) fn response_deadline(&self) -> Instant {
        // 输入和取证共用一个 5 秒上界，从放开派发 COMMIT 前开始计。
        // 这不是生产时隙的起点。原宿主仍须按自己的时钟按时完成派发、
        // 调度和续租，错过时隙就不会取得终结事务与对应回执。
        self.dispatch_release.expect("已观察真实派发屏障") + Duration::from_secs(5)
    }

    pub(super) fn resume_guard(&self) -> Resume<'_> {
        Resume(Some(&self.fd))
    }

    pub(super) fn signal(&self, signal: Signal) {
        self.try_signal(signal).unwrap();
    }

    pub(super) fn try_signal(&self, signal: Signal) -> std::io::Result<()> {
        pidfd_send_signal(&self.fd, signal).map_err(Into::into)
    }

    pub(super) fn check(&self, event: &Value) {
        assert_eq!(event["kind"], self.kind);
        assert_eq!(event["fencing_token"], self.fence);
        assert_eq!(event["run_id"], self.run);
        assert_eq!(event["attempt_id"], self.attempt);
        assert_eq!(event["attempt_number"], self.number);
        assert_eq!(event["worker_id"], self.worker);
        assert_eq!(
            event["generation"],
            required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
        );
    }

    pub(super) fn assert_reaped(&self, event: &Value) {
        self.check(event);
        assert_eq!(event["pid"], self.pid);
        assert_eq!(event["reaped"], true);
        assert!(event["elapsed_ms"].as_u64().is_some());
        assert_ne!(event["exit_code"].is_null(), event["signal"].is_null());
        self.assert_pidfd_released();
    }

    pub(super) fn assert_pidfd_released(&self) {
        let info =
            fs::read_to_string(format!("/proc/self/fdinfo/{}", self.fd.as_raw_fd())).unwrap();
        assert!(
            info.lines().any(|line| line == "Pid:\t-1"),
            "原计算进程未被正向回收"
        );
    }

    fn assert_success(&self, event: &Value) {
        self.assert_reaped(event);
        assert_eq!(event["exit_code"], 0);
        assert_eq!(event["content_sha256"].as_str().unwrap().len(), 64);
    }

    fn only_work(&self, events: &[Value]) {
        for name in ["draining", "claimed", "child_started", "dispatched"] {
            assert_eq!(events.iter().filter(|e| e["event"] == name).count(), 1);
        }
        for event in events {
            if event.get("run_id").is_some() {
                self.check(event);
            }
        }
        assert_eq!(
            events
                .iter()
                .filter(|e| e["event"] == "stopped" && e["reaped"] == true)
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn storage_takeover_drains_on_signals() {
    for signal in [Signal::TERM, Signal::INT] {
        let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
        let (first, a) = queue.admit().await;
        let a_id = a["run_id"].as_str().unwrap();
        let (second, b) = queue.admit_next(&[(RESEARCH, a_id, "QUEUED")]).await;
        let b_id = b["run_id"].as_str().unwrap();
        let queued = [(RESEARCH, a_id, "QUEUED"), (RESEARCH, b_id, "QUEUED")];

        // 同步提交设置已查到，最后一条 DataRow 尚未送达。禁止任何认领事务。
        let mut before = Worker::start(&queue, &queued, Fault::BeforeBegin).await;
        let setting = before.locked().await;
        before.drain(signal).await;
        setting.send(()).unwrap();
        before.event("idle").await;
        let events = before.finish(true).await;
        assert_eq!(events.len(), 3);
        queue.writer(0).await;
        queue.verify_all(&queued).await;
        queue.attempts(a_id, &[]).await;
        queue.attempts(b_id, &[]).await;

        // Both the signal and the real synchronous_commit reply are ready
        // when the runtime resumes. Do not wait for a diagnostic before release.
        let mut concurrent = Worker::start(&queue, &queued, Fault::SignalAndSetting).await;
        let setting = concurrent.locked().await;
        concurrent.signal(Signal::STOP);
        concurrent.signal(signal);
        setting.send(()).unwrap();
        assert!(matches!(
            timeout(WAIT, concurrent.barriers.recv()).await.unwrap(),
            Some(Barrier::SettingReady)
        ));
        concurrent.signal(Signal::CONT);
        let events = concurrent.finish(true).await;
        assert_eq!(events.len(), 3);
        assert_eq!(events[1]["event"], "draining");
        assert_eq!(
            events[1]["signal"],
            if signal == Signal::TERM {
                "SIGTERM"
            } else {
                "SIGINT"
            }
        );
        assert_eq!(events[2]["event"], "idle");
        queue.verify_all(&queued).await;
        queue.attempts(a_id, &[]).await;
        queue.attempts(b_id, &[]).await;

        // 事务已持锁且发送了 COMMIT，信号不能让在途提交变成撤销。
        let mut pending = Worker::start(&queue, &queued, Fault::InFlight).await;
        let commit = pending.locked().await;
        let error = queue.client.query_one(
            "SELECT run_id FROM public.research_run WHERE run_id=$1::text::uuid FOR UPDATE NOWAIT",
            &[&a_id],
        ).await.unwrap_err();
        assert_eq!(error.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
        queue.attempts(a_id, &[]).await;
        pending.drain(signal).await;
        commit.send(()).unwrap();
        let claimed = pending.event("claimed").await;
        let started = pending.event("child_started").await;
        let identity = pending.identify(&queue, a_id, &claimed, &started).await;
        let dispatch = pending.event("dispatched").await;
        identity.check(&dispatch);
        let result = pending.event("candidate_verified").await;
        identity.assert_success(&result);
        let events = pending.finish(true).await;
        identity.only_work(&events);
        queue.writer(0).await;
        queue
            .verify_all(&[(RESEARCH, a_id, "RUNNING"), queued[1]])
            .await;
        queue.attempts(b_id, &[]).await;
        queue.unpublished(&a).await;
        cancel(&first, &a).await;

        // 已获派发许可的真实进程在管。排空后仍须续租，恢复计算并确认回收。
        let paused = [(RESEARCH, a_id, "CANCEL_REQUESTED"), queued[1]];
        let mut running = Worker::start(&queue, &paused, Fault::Dispatch).await;
        let child = running.dispatch_frozen(&queue, b_id).await;
        running.drain(signal).await;
        let renewed = running.event("renewed").await;
        child.check(&renewed);
        queue.writer(1).await;
        assert!(
            queue
                .client
                .query_one(
                    "SELECT last_heartbeat_at>claimed_at AND lease_expires_at>clock_timestamp()
             FROM public.research_run_attempt WHERE attempt_id=$1::text::uuid AND state='ACTIVE'",
                    &[&child.attempt],
                )
                .await
                .unwrap()
                .get::<_, bool>(0)
        );
        child.signal(Signal::CONT);
        let result = running.event("candidate_verified").await;
        child.assert_success(&result);
        let events = running.finish(true).await;
        child.only_work(&events);
        queue.writer(0).await;
        queue
            .verify_all(&[paused[0], (RESEARCH, b_id, "RUNNING")])
            .await;
        queue.unpublished(&b).await;
        cancel(&second, &b).await;

        queue.wait_for_expiry(&identity.attempt).await;
        queue.wait_for_expiry(&child.attempt).await;
        let cancelling = [paused[0], (RESEARCH, b_id, "CANCEL_REQUESTED")];
        let mut recovery = Worker::start(&queue, &cancelling, Fault::None).await;
        recovery.event("idle").await;
        assert_eq!(recovery.finish(true).await.len(), 2);
        queue
            .verify_all(&[(RESEARCH, a_id, "CANCELLED"), (RESEARCH, b_id, "CANCELLED")])
            .await;
        for (receipt, original) in [(&a, identity), (&b, child)] {
            assert_eq!(
                queue.attempts(&original.run, &["EXPIRED"]).await,
                [(original.attempt, original.worker)]
            );
            queue.unpublished(receipt).await;
        }
        queue.close().await;
    }
}

#[tokio::test]
async fn storage_takeover_cancels_active_run() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (_first, a) = queue.admit().await;
    let a_id = a["run_id"].as_str().unwrap();
    let (second, b) = queue.admit_next(&[(RESEARCH, a_id, "QUEUED")]).await;
    let b_id = b["run_id"].as_str().unwrap();
    let queued = [(RESEARCH, a_id, "QUEUED"), (RESEARCH, b_id, "QUEUED")];
    let mut worker = Worker::start(&queue, &queued, Fault::Dispatch).await;
    let child = worker.dispatch_frozen(&queue, a_id).await;

    // 同一次写入，普通位置只能接纳第一项合法请求。关联另一条命令可查出误取消。
    let mut bytes = Vec::new();
    for (request_id, body) in [
        (
            "forged",
            json!({"command_id":a["command_id"],"attempt_id":child.attempt}),
        ),
        ("accepted", json!({"command_id":a["command_id"]})),
        ("overflow", json!({"command_id":b["command_id"]})),
    ] {
        bytes.extend(
            encode_record(
                &json!({"request_id":request_id,"op":"cancel_research","body":body}),
                1023,
            )
            .unwrap(),
        );
        bytes.push(b'\n');
    }
    assert!(bytes.len() <= 1024);
    timeout(WAIT, worker.input.write_all(&bytes))
        .await
        .unwrap()
        .unwrap();
    for (id, code) in [("forged", "INVALID"), ("overflow", "UNAVAILABLE")] {
        let refused = worker.frame().await;
        assert_eq!(refused["request_id"], id);
        assert_eq!(refused["error"]["code"], code);
        assert!(refused.get("result").is_none());
    }
    // 排空不得丢弃已接收的取消，亦不得再认领被拒绝请求指向的作业。
    worker.drain(Signal::TERM).await;
    let mut late = encode_record(
        &json!({"request_id":"late","op":"cancel_research","body":{"command_id":b["command_id"]}}),
        1023,
    )
    .unwrap();
    late.push(b'\n');
    timeout(WAIT, worker.input.write_all(&late))
        .await
        .unwrap()
        .unwrap();
    let rejected = worker.frame().await;
    assert_eq!(rejected["request_id"], "late");
    assert_eq!(rejected["error"]["code"], "UNAVAILABLE");
    let accepted = worker.frame().await;
    assert_eq!(
        accepted,
        json!({"request_id":"accepted","result":{
            "command_id":a["command_id"],"cancellation_recorded":true
        }})
    );
    queue.writer(1).await;
    queue
        .verify_all(&[(RESEARCH, a_id, "CANCEL_REQUESTED"), queued[1]])
        .await;
    assert_eq!(queue.attempts(a_id, &["ACTIVE"]).await[0].0, child.attempt);
    let cancelled = worker.event("cancelled").await;
    child.assert_reaped(&cancelled);
    assert_eq!(cancelled["signal"], Signal::KILL.as_raw());
    assert!(cancelled.get("stage").is_none());
    let events = worker.finish(true).await;
    child.only_work(&events);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.get("request_id").is_some())
            .count(),
        4
    );
    assert!(
        !events
            .iter()
            .any(|e| e["event"] == "candidate_verified" || e["event"] == "attempt_failed")
    );
    queue.writer(0).await;
    queue
        .verify_all(&[(RESEARCH, a_id, "CANCELLED"), queued[1]])
        .await;
    assert_eq!(
        queue.attempts(a_id, &["CANCELLED"]).await,
        [(child.attempt, child.worker)]
    );
    queue.attempts(b_id, &[]).await;
    cancel(&second, &b).await;
    queue
        .verify_all(&[(RESEARCH, a_id, "CANCELLED"), (RESEARCH, b_id, "CANCELLED")])
        .await;
    queue.attempts(b_id, &[]).await;
    for receipt in [&a, &b] {
        queue.unpublished(receipt).await;
    }
    queue.close().await;
}
