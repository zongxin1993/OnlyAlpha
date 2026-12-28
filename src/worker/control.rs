//! 单批接管与常驻服务共用控制调度器。写连接只在普通控制位独占移交。
mod cancellation;
mod finish;
use super::{
    channel::{Commands, Reporter},
    job_memory::{self, JobMemory},
    pipe::TransferError,
    process::{self, Event, Ready},
    schedule::{Control, Operation, Schedule},
    server::{self, Server},
};
use crate::{
    admission::{
        AdmissionError, AdmissionService, CommandId, Execution, OperatorRequest, RunCommandKind,
        admission_error, cancellation_command, semantic_root,
    },
    memory::{MemoryError, MemoryManager},
    runtime_generation::{RuntimeGenerations, VerifiedExecution, WORK_BINDING},
    storage::{
        self, AuthoritySession, WriteTurn,
        attempt::{self, Candidate, Claim, Ownership, Stopped},
    },
};
use cancellation::Cancellation;
use onlyalpha_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{sleep_until, timeout_at},
};

type Result<T> = std::result::Result<T, String>;
const TIMEOUT: &str = "控制会话超过时限，停止派发并按原命令查证。";
const BUDGET: Duration = Duration::from_secs(5);
fn message(e: impl std::fmt::Display) -> String {
    e.to_string()
}

struct Pending {
    candidate: Candidate,
    input: Option<(Execution, JobMemory)>,
    proof: Arc<VerifiedExecution>,
}

struct Active {
    #[cfg(feature = "worker-launch-diagnostic")]
    slot: usize,
    claim: Claim,
    proof: Arc<VerifiedExecution>,
    stop: Option<oneshot::Sender<()>>,
    supervisor: Option<tokio::task::JoinHandle<()>>,
    pid: Option<u32>,
    inputs: Option<(crate::publication::Inputs, Arc<job_memory::AttemptMemory>)>,
    result: Option<std::result::Result<Ready, Stopped>>,
    spawn_error: Option<process::SpawnError>,
    cancelled: bool,
    dispatched: bool,
    pending: bool,
    exit: Option<process::Exit>,
}

impl Active {
    fn awaiting_dispatch(&self) -> bool {
        self.pid.is_some()
            && self.exit.is_none()
            && self.result.is_none()
            && !self.pending
            && !self.cancelled
            && !self.dispatched
    }

    async fn join(&mut self, release: &process::Release) -> Result<()> {
        if !release.matches(self.pid, self.exit.as_ref()) {
            return Err("缺少与原启动对应的释放证明。".into());
        }
        // 收到结束事件时启动、回收和复核已经汇合。这里仅确认监督任务本身退出。
        self.supervisor
            .take()
            .ok_or("原监督任务丢失。")?
            .await
            .map_err(message)?;
        self.stop.take();
        Ok(())
    }

    fn event(&self, generation: &str, name: &str) -> Value {
        let mut value = json!({"event":name,"worker_id":self.claim.worker(),"generation":generation,
            "run_id":self.claim.run_id().as_str(),"attempt_id":self.claim.attempt_id().as_str(),
            "attempt_number":self.claim.number(),"fencing_token":self.claim.fence(),
            "kind":match self.claim.kind(){ RunCommandKind::Research=>"RESEARCH",RunCommandKind::Backtest=>"BACKTEST" }});
        #[cfg(feature = "worker-launch-diagnostic")]
        {
            value["slot"] = json!(self.slot);
            if let Some(pid) = self.pid {
                value["pid"] = json!(pid);
            }
        }
        if let Some(exit) = &self.exit {
            exit.record(&mut value);
        }
        value
    }

    fn update(&mut self, owned: Ownership) -> Result<()> {
        match owned {
            Ownership::Lost | Ownership::Stopped(_) => {
                return Err("执行权已失效，停止原尝试。".into());
            }
            Ownership::CancelRequested => {
                // 回收后接收端可能已退出，持权取消仍需按锁内意图收尾。
                let _ = process::confirm_cancel(&mut self.cancelled, &mut self.stop);
            }
            Ownership::Active => {}
        }
        Ok(())
    }
}

enum PreparationError {
    Admission(AdmissionError),
    Memory(MemoryError),
}

impl From<AdmissionError> for PreparationError {
    fn from(error: AdmissionError) -> Self {
        Self::Admission(error)
    }
}

impl PreparationError {
    fn skip_reason(self) -> Result<&'static str> {
        match self {
            Self::Memory(error) if crate::runtime_generation::diagnostic::ENABLED => {
                Err(format!("输入资源检查未通过 {error:?}"))
            }
            Self::Memory(_) => Ok("INPUT_BUDGET"),
            Self::Admission(error) if crate::runtime_generation::diagnostic::ENABLED => {
                Err(message(error))
            }
            Self::Admission(error) => match error {
                AdmissionError::Unavailable
                | AdmissionError::Configuration(_)
                | AdmissionError::OutcomeUnknown => Err(message(error)),
                AdmissionError::MissingEvidence => Ok("MISSING_EVIDENCE"),
                AdmissionError::Denied => Ok("DENIED"),
                AdmissionError::InputBudgetExceeded => Ok("INPUT_BUDGET"),
                AdmissionError::Corrupt => Ok("CORRUPT"),
                AdmissionError::Invalid => Ok("INVALID"),
                AdmissionError::NoveltyExtensionMissing => Ok("NOVELTY_EXTENSION_MISSING"),
                AdmissionError::Conflict => Ok("MISMATCH"),
            },
        }
    }
}

type PreparedRows = Vec<(CommandId, std::result::Result<Pending, PreparationError>)>;

// 只有已完成准备的候选能进入下一步认领。可隔离的错误按 Run 报告，
// 存储暂不可用或结果未知则中止这一批。
fn enqueue_prepared(
    queue: &mut VecDeque<Pending>,
    row: std::result::Result<Pending, PreparationError>,
) -> Result<Option<&'static str>> {
    match row {
        Ok(job) => {
            queue.push_back(job);
            Ok(None)
        }
        Err(error) => error.skip_reason().map(Some),
    }
}

struct Deferred {
    locator: Candidate,
    finish_only: bool,
}

impl Deferred {
    fn cancelled(&mut self, command: &CommandId) {
        if &self.locator.command_id == command {
            self.finish_only = true;
        }
    }

    fn reserve(
        &self,
        manager: &MemoryManager,
    ) -> std::result::Result<Option<JobMemory>, MemoryError> {
        if self.finish_only {
            return Ok(None);
        }
        JobMemory::prepare(manager, &self.locator.run_id, self.locator.kind).map(Some)
    }
}

struct Assembly {
    deadline: Instant,
    task: tokio::task::JoinHandle<Result<PreparedRows>>,
}

// Retain the join handle on timeout. Losing a select race to a heartbeat
// must not restart the page budget or detach a blocked reader.
async fn next_page(pending: &mut Option<Assembly>) -> Result<PreparedRows> {
    let assembly = pending.as_mut().ok_or(TIMEOUT)?;
    let deadline = assembly.deadline;
    let result = timeout_at(deadline.into(), &mut assembly.task)
        .await
        .map_err(|_| TIMEOUT)?;
    pending.take();
    if Instant::now() >= deadline {
        return Err(TIMEOUT.into());
    }
    result.map_err(message)?
}

#[derive(Default)]
struct BatchStatus {
    failed: bool,
    rescan: bool,
}

impl BatchStatus {
    // 仅在原尝试的失败已经提交后调用。常驻宿主继续服务，重试仍须走队列和锁内认领。
    fn attempt_failed(&mut self, resident: bool, failure: attempt::Failure, number: i32) {
        if resident {
            self.rescan |= !Stopped::Failed(failure).finishes_run(number);
        } else {
            self.failed = true;
        }
    }
}

struct Batch {
    shutdown: super::Shutdown,
    scan: attempt::Scan,
    memory: MemoryManager,
    deferred: VecDeque<Deferred>,
    assembling: Option<Assembly>,
    publishing:
        tokio::task::JoinSet<(usize, std::result::Result<Ready, crate::publication::Error>)>,
    worker: String,
    generation: String,
    queue: VecDeque<Pending>,
    slots: [Option<Active>; super::SLOTS],
    events: mpsc::Sender<Event>,
    ready: Option<(usize, Arc<process::Dispatch>)>,
    status: BatchStatus,
    output: Reporter,
    commands: Option<Commands>,
    cancel: Option<Cancellation>,
    http_cancel: Option<crate::http::CancelCall>,
    server: Option<Server>,
    writing: Option<WriteTurn>,
    finishing: Option<WriteTurn>,
}

impl Batch {
    fn has_more(&self) -> bool {
        !self.deferred.is_empty() || !self.scan.exhausted()
    }

    fn skip(&mut self, id: &CommandId, reason: &str) {
        self.status.failed = true;
        self.output
            .report(json!({"event":"candidate_skipped","run_id":id.as_str(),"reason":reason}));
    }

    fn request(&mut self, request: OperatorRequest, schedule: Option<&mut Schedule>) {
        if self.output.is_draining() {
            self.output.report(json!({"request_id":request.id,"error":admission_error(AdmissionError::Unavailable)}));
            return;
        }
        let request = if let Some(server) = self.server.as_mut() {
            let Some(cancel) = server.dispatch(
                request,
                &self.output,
                self.cancel.as_ref().map(Cancellation::request_id),
            ) else {
                return;
            };
            cancel
        } else {
            request
        };
        let id = request.id;
        let (original, kind) = match (cancellation_command(&request.body), request.op.as_str()) {
            (Ok(original), "cancel_research") => (original, RunCommandKind::Research),
            (Ok(original), "cancel_backtest") => (original, RunCommandKind::Backtest),
            _ => {
                self.output.report(
                    json!({"request_id":id,"error":admission_error(AdmissionError::Invalid)}),
                );
                return;
            }
        };
        if self.cancel.is_some()
            || self.writing.is_some()
            || self.ready.is_some()
            || schedule.is_some_and(|s| s.enqueue(Control::Command).is_err())
        {
            self.output.report(
                json!({"request_id":id,"error":admission_error(AdmissionError::Unavailable)}),
            );
            return;
        }
        self.cancel = Some(Cancellation::new(id, original, kind));
    }

    fn receive_command(
        &mut self,
        frame: Result<Option<OperatorRequest>>,
        schedule: Option<&mut Schedule>,
    ) -> bool {
        match frame {
            Ok(Some(request)) => {
                self.request(request, schedule);
                true
            }
            Ok(None) => {
                if self.server.is_some() {
                    self.output.drain();
                }
                false
            }
            Err(_) => {
                self.output.report(json!({"event":"control_rejected","error":admission_error(AdmissionError::Invalid)}));
                self.status.failed = true;
                if self.server.is_some() {
                    self.output.drain();
                }
                false
            }
        }
    }

    async fn cancel(&mut self, session: &mut AuthoritySession) -> Result<()> {
        let subject = self
            .http_cancel
            .as_ref()
            .map(|c| &c.subject)
            .or_else(|| self.commands.as_ref().map(|c| &c.subject))
            .ok_or("认证主体缺失。")?;
        let (id, command, result) =
            Cancellation::submit(&mut self.cancel, async |command, kind| {
                attempt::request_cancel(session, subject, command, kind).await
            })
            .await?;
        match result {
            Ok(()) => {
                if let Some(call) = self.http_cancel.take() {
                    call.answer(Ok(()));
                } else {
                    self.output.report(json!({"request_id":id,"result":{"command_id":command.as_str(),"cancellation_recorded":true}}));
                }
                for queued in &mut self.deferred {
                    queued.cancelled(&command);
                }
                for slot in self.slots.iter_mut().flatten() {
                    if slot.claim.command_id() == &command {
                        slot.update(Ownership::CancelRequested)?;
                    }
                }
                // 保留原队序。预读过的 RUNNING 可能已无活动尝试，仍须锁内核对并
                // 收尾。排队时已经取消的作业由同一检查跳过，不派发新尝试。
            }
            Err(e) => {
                let fatal = match &e {
                    attempt::Error::Storage(_) => Some(TIMEOUT.to_owned()),
                    attempt::Error::OutsideScope => Some(message(&e)),
                    _ => None,
                };
                if let Some(call) = self.http_cancel.take() {
                    call.answer(Err(e.into()));
                } else {
                    self.output
                        .report(json!({"request_id":id,"error":admission_error(e.into())}));
                }
                if let Some(reason) = fatal {
                    return Err(reason);
                }
            }
        }
        Ok(())
    }

    async fn claim(
        &mut self,
        session: &mut AuthoritySession,
        index: usize,
        deadline: Instant,
    ) -> Result<()> {
        let Some(next) = self.queue.pop_front() else {
            return Ok(());
        };
        let decision = match attempt::claim(
            session,
            &next.candidate,
            &next.proof,
            &self.worker,
            #[cfg(feature = "worker-launch-diagnostic")]
            index,
            next.input
                .as_ref()
                .map(|(input, _)| (input.specification.as_str(), input.admission.as_str())),
            &mut self.shutdown,
        )
        .await
        {
            Ok(result) => result,
            Err(
                error @ (attempt::Error::Unresolved
                | attempt::Error::Missing
                | attempt::Error::Denied
                | attempt::Error::Mismatch),
            ) => {
                if crate::runtime_generation::diagnostic::ENABLED {
                    return Err(message(error));
                }
                self.skip(
                    &next.candidate.run_id,
                    match error {
                        attempt::Error::Unresolved => "UNRESOLVED",
                        attempt::Error::Missing => "MISSING_EVIDENCE",
                        attempt::Error::Denied => "DENIED",
                        _ => "MISMATCH",
                    },
                );
                return Ok(());
            }
            Err(error) => return Err(message(error)),
        };
        let Some(claim) = decision else { return Ok(()) };
        if Instant::now() >= deadline || claim.valid_until() <= deadline {
            return Err(TIMEOUT.into());
        }
        let (mut input, memory) = next.input.ok_or("收尾作业没有计算输入。")?;
        let inputs = input.publication.take().ok_or("缺少原冻结结果计划。")?;
        let memory = memory.bind(&claim)?;
        let (send, stop) = oneshot::channel();
        let slot = self.slots[index].insert(Active {
            #[cfg(feature = "worker-launch-diagnostic")]
            slot: index,
            claim,
            proof: next.proof,
            stop: Some(send),
            supervisor: None,
            pid: None,
            inputs: Some((inputs, memory.clone())),
            result: None,
            spawn_error: None,
            cancelled: false,
            dispatched: false,
            pending: false,
            exit: None,
        });
        self.output.report(slot.event(&self.generation, "claimed"));
        slot.supervisor = Some(process::launch(
            index,
            &slot.claim,
            (input, memory),
            &self.generation,
            slot.proof.clone(),
            (self.events.clone(), stop),
            deadline,
        ));
        Ok(())
    }

    async fn receive(&mut self, event: Event, schedule: &mut Schedule) -> Result<()> {
        match event {
            Event::Started(index, pid) => self.started(index, pid)?,
            Event::Ready(index, release) => {
                if !self.slots[index]
                    .as_ref()
                    .is_some_and(Active::awaiting_dispatch)
                {
                    release.revoke();
                    return Ok(());
                }
                if self.ready.is_some() {
                    release.revoke();
                    return Err("派发位置已占用。".into());
                }
                self.ready = Some((index, release));
                if self.cancel.is_none() && self.writing.is_none() {
                    schedule.enqueue(Control::Command).map_err(|_| TIMEOUT)?;
                }
            }
            Event::Pending(index) => self.quarantine(index, None, None)?,
            Event::Reaped(index, exit) => self.reaped(index, exit)?,
            Event::Released(index, release) => {
                let slot = self.slots[index].as_mut().ok_or("未找到待收尾的原尝试。")?;
                slot.join(&release).await?;
                if slot.pending {
                    self.slots[index] = None;
                    return Ok(());
                }
                #[cfg(feature = "worker-launch-diagnostic")]
                if crate::runtime_generation::diagnostic::launch_failure(&slot.claim, index)
                    .map_err(message)?
                    && !release.confirmed_not_directory()
                {
                    return Err("缺少原 B 启动未创建的系统证明".into());
                }
                if let process::Release::NotCreated { spawn, .. } = &release {
                    slot.spawn_error = *spawn;
                }
                let joined = release.joined_on_cancel(slot.cancelled);
                match finish::decide(joined, release.outcome()) {
                    Ok(Ok(done)) => {
                        if !slot.dispatched {
                            return Err("未派发的尝试不得交接候选。".into());
                        }
                        let joined = done.join_record(&slot.claim)?;
                        let event = slot.event(&self.generation, "candidate_verified");
                        let (inputs, _hold) = slot.inputs.take().ok_or("缺少原冻结绑定。")?;
                        // 规范编码和复核不占用控制会话，另一个槽仍可续租或取消。
                        self.publishing
                            .spawn_blocking(move || (index, done.prepare(inputs, joined, event)));
                        return Ok(());
                    }
                    Ok(Err(stopped)) => {
                        drop(slot.inputs.take());
                        slot.result = Some(Err(stopped));
                    }
                    Err(reason) => {
                        self.quarantine(index, None, Some(reason))?;
                        // 已联结原监督任务，不再等待第二次 Released。
                        self.slots[index] = None;
                        return Ok(());
                    }
                }
                schedule
                    .enqueue(Control::Finish(index))
                    .map_err(|_| TIMEOUT)?;
            }
            Event::Unreaped(index, pid) => self.quarantine(index, Some(pid), None)?,
        }
        Ok(())
    }

    fn started(&mut self, index: usize, pid: u32) -> Result<()> {
        let slot = self.slots[index].as_mut().ok_or("未找到原启动请求。")?;
        if slot.pid.is_some() || slot.exit.is_some() {
            return Err("重复的启动身份。".into());
        }
        slot.pid = Some(pid);
        let mut event = slot.event(&self.generation, "child_started");
        event["pid"] = json!(pid);
        self.output.report(event);
        Ok(())
    }

    fn reaped(&mut self, index: usize, exit: process::Exit) -> Result<()> {
        let slot = self.slots[index].as_mut().ok_or("回收身份丢失")?;
        if slot.pid != Some(exit.pid()) || slot.exit.is_some() {
            return Err("回收证明与原进程不符。".into());
        }
        slot.exit = Some(exit);
        self.output.report(slot.event(&self.generation, "stopped"));
        Ok(())
    }

    fn quarantine(
        &mut self,
        index: usize,
        unreaped: Option<u32>,
        reason: Option<String>,
    ) -> Result<()> {
        let slot = self.slots[index].as_mut().ok_or("未找到原监督身份。")?;
        let mut event = if let Some(pid) = unreaped {
            if slot.pid != Some(pid) || slot.exit.is_some() {
                return Err("待回收身份与原进程不符。".into());
            }
            let mut event = slot.event(&self.generation, "reap_unconfirmed");
            event["pid"] = json!(pid);
            event
        } else {
            slot.event(&self.generation, "supervision_pending")
        };
        if let Some(reason) = reason {
            event["reason"] = json!(reason);
        }
        slot.pending = true;
        slot.stop.take();
        self.output.report(event);
        self.output
            .draining
            .store(true, std::sync::atomic::Ordering::Release);
        self.status.failed = true;
        Ok(())
    }

    async fn step(
        &mut self,
        session: &mut AuthoritySession,
        op: Operation,
        deadline: Instant,
        publication_identity: &mut Option<Value>,
    ) -> Result<()> {
        match op {
            Operation::Idle => {
                // Only one ordinary control position is available for dispatch.
                // The child runs in parallel once its handshake is complete.
                if !self.output.is_draining()
                    && self.slots.iter().flatten().all(|s| s.dispatched)
                    && let Some(index) = self.slots.iter().position(Option::is_none)
                {
                    if self.status.rescan
                        && self.queue.is_empty()
                        && !self.has_more()
                        && self.assembling.is_none()
                    {
                        self.status.rescan = false;
                        self.scan = attempt::Scan::new(&self.generation);
                    }
                    if self.queue.is_empty() && self.has_more() && self.assembling.is_none() {
                        self.page(session).await?;
                    } else {
                        self.claim(session, index, deadline).await?;
                    }
                }
            }
            Operation::Renew(index) => {
                if let Some(slot) = &mut self.slots[index]
                    && !slot.pending
                {
                    let ownership = attempt::renew(session, &mut slot.claim, &slot.proof)
                        .await
                        .map_err(message)?;
                    slot.update(ownership)?;
                    if !slot.cancelled {
                        self.output.report(slot.event(&self.generation, "renewed"));
                    }
                }
            }
            Operation::Control(Control::Command) => {
                if self.cancel.is_some() {
                    return self.cancel(session).await;
                }
                let (index, release) = self.ready.take().ok_or("派发事件缺失。")?;
                let Some(slot) = self.slots[index].as_mut() else {
                    release.revoke();
                    if self.output.is_draining() {
                        return Ok(());
                    }
                    return Err("派发身份缺失。".into());
                };
                if !slot.awaiting_dispatch() {
                    release.revoke();
                    return Ok(());
                }
                let ownership = attempt::check(session, &mut slot.claim, &slot.proof)
                    .await
                    .map_err(message)?;
                slot.update(ownership)?;
                if slot.awaiting_dispatch() {
                    let until = deadline.min(slot.claim.valid_until());
                    if Instant::now() >= until {
                        return Err(TIMEOUT.into());
                    }
                    // 执行权检查期间原进程可能已退出。仍由原监督者报告回收和
                    // 汇合，单槽停止等待本身不代表写会话失权。
                    if release.grant(until) {
                        slot.dispatched = true;
                        self.output
                            .report(slot.event(&self.generation, "dispatched"));
                    }
                } else {
                    release.revoke();
                }
            }
            Operation::Control(Control::Finish(index)) => {
                let mut slot = self.slots[index].take().ok_or("收尾身份缺失。")?;
                let reported = match slot.result.take().ok_or("回收记录缺失。")? {
                    _ if slot.cancelled => Stopped::Cancelled,
                    Err(stopped) => stopped,
                    Ok(done) => {
                        if !done.belongs_to(&slot.claim) {
                            return Err("候选资源不属于原尝试。".into());
                        }
                        if !slot.dispatched {
                            return Err("未派发的尝试不得交接候选。".into());
                        }
                        // 交接事务须先确认原资格。已见发布时只允许仓储复验同一赢家，
                        // 核准前不报告候选，也不据此重新派发。
                        let replay =
                            match attempt::check(session, &mut slot.claim, &slot.proof).await {
                                Ok(owned) => {
                                    slot.update(owned)?;
                                    false
                                }
                                Err(attempt::Error::PublicationUnverified) => true,
                                Err(error) => return Err(message(error)),
                            };
                        if slot.cancelled {
                            // Cancellation discovered at handoff needs its own control slot.
                            slot.result = Some(Ok(done));
                            self.slots[index] = Some(slot);
                            return Ok(());
                        }
                        if Instant::now() >= deadline.min(slot.claim.valid_until()) {
                            return Err(TIMEOUT.into());
                        }
                        if !replay {
                            self.output.report(done.event.clone());
                            *publication_identity =
                                Some(slot.event(&self.generation, "publication_unknown"));
                        }
                        use storage::publication::{Outcome, publish};
                        let outcome = publish(session, &slot.claim, &slot.proof, &done.prepared)
                            .await
                            .map_err(|error| {
                                if matches!(
                                    error,
                                    storage::publication::Error::Storage(
                                        storage::StorageError::OutcomeUnknown
                                    )
                                ) && let Some(event) = publication_identity.take()
                                {
                                    self.output.report(event);
                                }
                                message(error)
                            })?;
                        #[cfg(feature = "worker-launch-diagnostic")]
                        let rechecked =
                            if slot.slot == 0 && matches!(&outcome, Outcome::Published(_)) {
                                // 隔离范围内只有 D 使用槽 0。首次事务已确认，仍持有原许可和候选。
                                // 复验失败不能反过来把已确认的首次发布报告为提交未知。
                                *publication_identity = None;
                                let repeated =
                                    publish(session, &slot.claim, &slot.proof, &done.prepared)
                                        .await
                                        .map_err(message)?;
                                let Outcome::AlreadyPublished(fingerprint) = repeated else {
                                    return Err("原赢家复验未命中已确认的发布。".into());
                                };
                                Some(fingerprint)
                            } else {
                                None
                            };
                        match outcome {
                            Outcome::Published(digest) | Outcome::AlreadyPublished(digest) => {
                                if replay {
                                    self.output.report(done.event);
                                }
                                let mut event = slot.event(&self.generation, "published");
                                #[cfg(feature = "worker-launch-diagnostic")]
                                if let Some(fingerprint) = rechecked {
                                    event["replay_outcome"] = json!("AlreadyPublished");
                                    event["replay_fingerprint"] = json!(fingerprint);
                                }
                                event["publication_fingerprint"] = json!(digest);
                                self.output.report(event);
                            }
                            Outcome::OwnershipLost => return Err("发布时原尝试已经失权。".into()),
                            Outcome::CancelRequested => {
                                slot.cancelled = true;
                                slot.result = Some(Err(Stopped::Cancelled));
                                self.slots[index] = Some(slot);
                            }
                        }
                        return Ok(());
                    }
                };
                // 只报告已提交的判定。收尾时才查到的取消优先于进程错误。
                match attempt::finish_stopped(session, &mut slot.claim, &slot.proof, reported)
                    .await
                    .map_err(message)?
                {
                    Stopped::Cancelled => self
                        .output
                        .report(slot.event(&self.generation, "cancelled")),
                    Stopped::Failed(failure) => {
                        self.status.attempt_failed(
                            self.server.is_some(),
                            failure,
                            slot.claim.number(),
                        );
                        let mut event = slot.event(&self.generation, "attempt_failed");
                        event["stage"] = json!(format!("{failure:?}"));
                        if let Some(error) = slot.spawn_error {
                            error.record(&mut event);
                        }
                        self.output.report(event);
                    }
                }
            }
        }
        Ok(())
    }

    async fn page(&mut self, session: &mut AuthoritySession) -> Result<()> {
        let free = self.slots.iter().filter(|s| s.is_none()).count();
        let rows = if self.deferred.is_empty() {
            attempt::candidates(session, &mut self.scan, free)
                .await
                .map_err(message)?
        } else {
            self.deferred
                .drain(..)
                .map(|c| (c.locator.run_id.clone(), Ok((c.locator, c.finish_only))))
                .collect()
        };
        // Scan 已前移。预算暂满时保留原定位，不重新扫描、不占用 Attempt。
        let mut admitted = Vec::with_capacity(rows.len());
        for (id, row) in rows {
            let next = match row {
                Ok((locator, finish_only)) => {
                    let queued = Deferred {
                        locator,
                        finish_only,
                    };
                    match queued.reserve(&self.memory) {
                        Ok(memory) => Ok((queued.locator, memory)),
                        Err(MemoryError::CapacityUnavailable) => {
                            self.deferred.push_back(queued);
                            continue;
                        }
                        Err(_) => return Err("无法计算作业的准备额度。".into()),
                    }
                }
                Err(e) => Err(e),
            };
            admitted.push((id, next));
        }
        if admitted.is_empty() {
            if !self.deferred.is_empty() && self.slots.iter().all(Option::is_none) {
                let usage = self.memory.usage();
                return Err(format!(
                    "单项准备超过宿主可用预算。可用 {} 字节，预留峰值 {} 字节。",
                    usage.available_bytes(),
                    usage.peak_bytes
                ));
            }
            return Ok(());
        }
        // No writer, control slot or scheduler thread during dataset and image checks.
        // 同一页串行装配。只对需要执行的已冻结分钟区间累计额外时间。
        let mut allowance = process::LIMIT;
        for (_, item) in &admitted {
            if let Ok((candidate, Some(_))) = item
                && let Some(source) = &candidate.minute_source
            {
                let extra = process::minute_time_limit(source).saturating_sub(process::LIMIT);
                allowance = allowance.checked_add(extra).ok_or(TIMEOUT)?;
            }
        }
        let deadline = Instant::now().checked_add(allowance).ok_or(TIMEOUT)?;
        let task = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(async move {
                let service = AdmissionService::from_env().map_err(message)?;
                let root = semantic_root().map_err(message)?;
                let registry = {
                    let _binding = WORK_BINDING.read().await;
                    RuntimeGenerations::open(&root, service.settings.semantic_store())
                        .map_err(message)?
                };
                let mut prepared = Vec::new();
                for (id, row) in admitted {
                    if Instant::now() >= deadline {
                        return Err(TIMEOUT.into());
                    }
                    let candidate = match row {
                        Ok((locator, memory)) => {
                            prepare(&service, &registry, locator, memory).await
                        }
                        Err(e) => Err(AdmissionError::from(e).into()),
                    };
                    prepared.push((id, candidate));
                }
                Ok(prepared)
            })
        });
        self.assembling = Some(Assembly { deadline, task });
        Ok(())
    }

    fn accept_page(&mut self, rows: PreparedRows) -> Result<()> {
        for (id, pending) in rows {
            if let Some(reason) = enqueue_prepared(&mut self.queue, pending)? {
                self.skip(&id, reason);
            }
        }
        Ok(())
    }

    fn application_event(&mut self, event: server::Event, schedule: Option<&mut Schedule>) {
        match event {
            server::Event::Recheck => self.status.rescan = true,
            server::Event::Completed => {}
            server::Event::Cancel(call) => {
                if self.output.is_draining()
                    || self.cancel.is_some()
                    || self.writing.is_some()
                    || self.ready.is_some()
                    || schedule.is_some_and(|s| s.enqueue(Control::Command).is_err())
                {
                    call.answer(Err(AdmissionError::Unavailable));
                } else {
                    self.cancel = Some(Cancellation::new(
                        call.command.as_str().to_owned(),
                        call.command.clone(),
                        call.kind,
                    ));
                    self.http_cancel = Some(call);
                }
            }
            server::Event::Write(turn) => {
                if self.cancel.is_none()
                    && self.writing.is_none()
                    && self.ready.is_none()
                    && schedule.is_none_or(|s| s.enqueue(Control::Command).is_ok())
                {
                    self.writing = Some(turn);
                } else if turn.finishing {
                    self.finishing = Some(turn);
                }
                // 普通调用未取得位置即返回不可用。已登记的验证保留原证据，
                // 等待已排入的取消或派发完成后再占普通位置。
            }
        }
    }

    async fn execute(
        &mut self,
        owner: &mut Option<Box<AuthoritySession>>,
        rx: &mut mpsc::Receiver<Event>,
    ) -> Result<()> {
        let mut read = self.commands.is_some();
        let mut idle = false;
        let mut wake_at = tokio::time::Instant::now() + Duration::from_secs(30);
        // 首次认领前没有续租时钟。等待原件时也响应控制管道，仍只允许一个普通请求。
        let first = loop {
            while read && self.output.accepts_input() && !self.output.is_draining() {
                let frame = match self
                    .commands
                    .as_mut()
                    .expect("active command pipe")
                    .try_next()
                {
                    Ok(std::task::Poll::Pending) => break,
                    Ok(std::task::Poll::Ready(command)) => Ok(command),
                    Err(error) => Err(error),
                };
                read = self.receive_command(frame, None);
                if self.server.is_some() {
                    break;
                }
            }
            if let Some(turn) = self.writing.take() {
                let deadline = tokio::time::Instant::now() + BUDGET;
                turn.serve(owner, deadline).await.map_err(message)?;
                continue;
            }
            let session = owner.as_deref_mut().ok_or(TIMEOUT)?;
            if self.cancel.is_some() {
                tokio::time::timeout(BUDGET, self.cancel(session))
                    .await
                    .map_err(|_| TIMEOUT)??;
                continue;
            }
            if self.assembling.is_some() {
                tokio::select! {
                    prepared = next_page(&mut self.assembling) => self.accept_page(prepared?)?,
                    event = async { self.server.as_mut().unwrap().next(&self.output).await },
                        if self.server.is_some() => self.application_event(event?, None),
                    request = async { self.commands.as_mut().expect("active command pipe").next().await },
                        if read && self.output.accepts_input() && !self.output.is_draining() => {
                            read = self.receive_command(request, None);
                        }
                }
                continue;
            }
            if self.queue.is_empty() && self.has_more() && !self.output.is_draining() {
                tokio::time::timeout(BUDGET, self.page(session))
                    .await
                    .map_err(|_| TIMEOUT)??;
                continue;
            }
            if self.queue.is_empty() || self.output.is_draining() {
                if self.status.failed && !self.output.is_draining() {
                    self.output.drain();
                }
                if self.server.is_none() {
                    if !self.status.failed {
                        self.output.report(json!({"event":"idle","worker_id":self.worker,"generation":self.generation}));
                    }
                    return Ok(());
                }
                if self.output.is_draining() && !self.server.as_ref().unwrap().pending() {
                    return Ok(());
                }
                if self.status.rescan && !self.output.is_draining() {
                    self.status.rescan = false;
                    self.scan = attempt::Scan::new(&self.generation);
                    wake_at = tokio::time::Instant::now() + Duration::from_secs(30);
                    continue;
                }
                if !idle && !self.output.is_draining() {
                    self.output.report(json!({"event":"idle","worker_id":self.worker,"generation":self.generation}));
                    idle = true;
                }
                // 受理成功立即重新开一轮有界扫描。无流量时也要发现过期的原租约。
                tokio::select! {
                    biased;
                    _ = self.output.wake.notified() => {},
                    _ = tokio::time::sleep_until(wake_at), if !self.output.is_draining() => self.status.rescan = true,
                    event = async { self.server.as_mut().unwrap().next(&self.output).await } =>
                        self.application_event(event?, None),
                    request = async {self.commands.as_mut().unwrap().next().await},
                        if read && self.output.accepts_input() && !self.output.is_draining() => {
                            read = self.receive_command(request, None);
                        }
                }
                continue;
            }
            let start = Instant::now();
            let limit = start + BUDGET;
            let _binding = timeout_at(limit.into(), WORK_BINDING.read())
                .await
                .map_err(|_| TIMEOUT)?;
            timeout_at(limit.into(), self.claim(session, 0, limit))
                .await
                .map_err(|_| TIMEOUT)??;
            if self.slots[0].is_some() {
                break start;
            }
        };
        let mut schedule = Schedule::after_first_claim(first);
        while self.slots.iter().flatten().any(|s| !s.pending)
            || self.cancel.is_some()
            || self.writing.is_some()
            || self.finishing.is_some()
            || (!self.output.is_draining()
                && (!self.queue.is_empty() || self.has_more() || self.assembling.is_some()))
        {
            tokio::select! {
                biased;
                event=rx.recv()=>{
                    self.receive(event.ok_or("监督通道已关闭。")?,&mut schedule).await?;
                }
                _=sleep_until(schedule.next_start().into())=>{
                    let window=schedule.begin(Instant::now()).map_err(|_|TIMEOUT)?;
                    let deadline=window.deadline();
                    if self.slots.iter().flatten().any(|s|!s.pending && s.claim.valid_until()<=deadline){
                        return Err(TIMEOUT.into());
                    }
                    let op=window.operation();
                    let mut publication_identity=None;
                    if op == Operation::Control(Control::Command) && let Some(turn) = self.writing.take() {
                        turn.serve(owner, deadline.into()).await.map_err(message)?;
                    } else {
                        let _binding = timeout_at(deadline.into(), WORK_BINDING.read()).await.map_err(|_|TIMEOUT)?;
                        let session = owner.as_deref_mut().ok_or(TIMEOUT)?;
                        timeout_at(deadline.into(),self.step(session,op,deadline,&mut publication_identity)).await.map_err(|_|{
                            if session.commit_pending() {
                                if let Some(event)=publication_identity { self.output.report(event); }
                                "事务提交结果未知，停止派发并按原身份查证。"
                            } else {TIMEOUT}
                        })??;
                    }
                    schedule.complete(window,Instant::now()).map_err(|_|TIMEOUT)?;
                    if op == Operation::Control(Control::Command) {
                        process::Dispatch::requeue_after_command(&mut self.ready, &mut schedule, |index| {
                            self.slots[index].as_ref().is_some_and(Active::awaiting_dispatch)
                        }).map_err(|_| TIMEOUT)?;
                        if self.ready.is_none() && let Some(finish) = self.finishing.take() {
                            schedule.enqueue(Control::Command).map_err(|_| TIMEOUT)?;
                            self.writing = Some(finish);
                        }
                    }
                    if let Operation::Control(Control::Finish(index))=op
                        && self.slots[index].as_ref().is_some_and(|slot|slot.cancelled && slot.result.is_some()){
                        schedule.enqueue(Control::Finish(index)).map_err(|_|TIMEOUT)?;
                    }
                }
                Some(completed)=self.publishing.join_next(), if !self.publishing.is_empty()=>{
                    let (index,result)=completed.map_err(message)?;
                    match result {
                        Ok(ready)=>{
                            let slot=self.slots[index].as_mut().ok_or("原候选槽位丢失。")?;
                            if !ready.belongs_to(&slot.claim) {return Err("原候选归属变更。".into());}
                            slot.result=Some(Ok(ready));
                            schedule.enqueue(Control::Finish(index)).map_err(|_|TIMEOUT)?;
                        }
                        Err(error)=>{
                            self.quarantine(index,None,Some(format!("PUBLICATION_{error:?}")))?;
                            self.slots[index]=None;
                        }
                    }
                }
                prepared=next_page(&mut self.assembling), if self.assembling.is_some()=>{
                    self.accept_page(prepared?)?;
                }
                event=async {self.server.as_mut().unwrap().next(&self.output).await},if self.server.is_some()=>{
                    self.application_event(event?,Some(&mut schedule));
                }
                request=async {self.commands.as_mut().expect("active command pipe").next().await},if read && self.output.accepts_input() && !self.output.is_draining()=>{
                    read = self.receive_command(request, Some(&mut schedule));
                }
            }
        }
        Ok(())
    }

    async fn stop(&mut self, rx: &mut mpsc::Receiver<Event>) -> Result<()> {
        if let Some((_, permit)) = self.ready.take() {
            permit.revoke();
        }
        if let Some(cancel) = self.cancel.take() {
            let (id, error) = cancel.interrupted();
            if let Some(call) = self.http_cancel.take() {
                call.answer(Err(error));
            } else {
                self.output
                    .report(json!({"request_id":id,"error":admission_error(error)}));
            }
        }
        let mut pending = self.slots.each_mut().map(|slot| {
            slot.as_mut().is_some_and(|s| {
                s.stop.take();
                s.supervisor.is_some()
            })
        });
        while pending.contains(&true) {
            match rx.recv().await.ok_or("回收证明缺失。")? {
                Event::Started(index, pid) => self.started(index, pid)?,
                Event::Ready(_, release) => release.revoke(),
                Event::Pending(index) => self.quarantine(index, None, None)?,
                Event::Reaped(index, exit) => self.reaped(index, exit)?,
                Event::Released(index, release) => {
                    let slot = self.slots[index].as_mut().ok_or("未找到待排空的原尝试。")?;
                    slot.join(&release).await?;
                    pending[index] = false;
                }
                Event::Unreaped(index, pid) => self.quarantine(index, Some(pid), None)?,
            }
        }
        if let Some(work) = self.assembling.take() {
            work.task.await.map_err(message)??;
        }
        let mut drained = Ok(());
        while let Some(done) = self.publishing.join_next().await {
            let outcome = done.map_err(message).and_then(|(_, result)| {
                result
                    .map(drop)
                    .map_err(|error| format!("收尾时准备发布失败，{error:?}"))
            });
            drained = drained.and(outcome);
        }
        drained
    }
}

async fn prepare(
    service: &AdmissionService,
    registry: &RuntimeGenerations,
    candidate: Candidate,
    memory: Option<JobMemory>,
) -> std::result::Result<Pending, PreparationError> {
    // 重开过程中会多次取得生命周期文件共享锁，禁止本宿主在两次读取之间切换台账。
    let _binding = WORK_BINDING.read().await;
    let input = if let Some(mut memory) = memory {
        let input = match candidate.kind {
            RunCommandKind::Research => service.reopen_research(&candidate).await?,
            RunCommandKind::Backtest => {
                service
                    .reopen_backtest(&candidate, &mut memory.reservation)
                    .await?
            }
        };
        memory
            .loaded(
                &input.input,
                input.objects.as_ref(),
                input
                    .publication
                    .as_ref()
                    .ok_or(AdmissionError::MissingEvidence)?
                    .bytes(),
            )
            .map_err(PreparationError::Memory)?;
        Some((input, memory))
    } else {
        None
    };
    let proof = registry
        .verify_execution(
            candidate.kind,
            &candidate.run_id,
            &candidate.owner,
            &candidate.generation,
            &candidate.original_binding,
        )
        .map_err(AdmissionError::from)?;
    if candidate.kind == RunCommandKind::Backtest {
        let profile = candidate
            .backtest_profile
            .as_deref()
            .ok_or(AdmissionError::Corrupt)?;
        proof
            .require_backtest_execution(profile)
            .map_err(AdmissionError::from)?;
        if let Some((job, _)) = &input
            && job.input["release"]["profile"] != profile
        {
            return Err(AdmissionError::Corrupt.into());
        }
    }
    Ok(Pending {
        candidate,
        input,
        proof: Arc::new(proof),
    })
}

async fn run_batch(
    generation: String,
    output: Reporter,
    shutdown: super::Shutdown,
    resident: bool,
    http: bool,
) -> Result<()> {
    let commands = if http {
        None
    } else {
        Commands::open(resident)?
    };
    let server = if resident && !http {
        let operator = commands
            .as_ref()
            .ok_or("常驻宿主需要受信主体和专用输入输出管道。")?;
        Some(Server::open(&operator.subject)?)
    } else {
        None
    };
    storage::preflight().await.map_err(message)?;
    let service = AdmissionService::from_env().map_err(message)?;
    let root = semantic_root().map_err(message)?;
    let registry =
        RuntimeGenerations::open(&root, service.settings.semantic_store()).map_err(message)?;
    registry.verify_current_image().map_err(message)?;
    let worker = attempt::new_worker().map_err(message)?;
    let (events, mut rx) = mpsc::channel(10);
    let mut batch = Batch {
        scan: attempt::Scan::new(&generation),
        memory: job_memory::manager(),
        deferred: VecDeque::new(),
        shutdown,
        assembling: None,
        publishing: tokio::task::JoinSet::new(),
        generation,
        worker,
        queue: VecDeque::new(),
        slots: [None, None],
        events,
        ready: None,
        commands,
        cancel: None,
        http_cancel: None,
        server,
        writing: None,
        finishing: None,
        output,
        status: BatchStatus::default(),
    };
    let session = AuthoritySession::connect_writer(&service.settings)
        .await
        .map_err(message)?;
    let mut owner = Some(Box::new(session));
    let ready = if resident {
        "serve_ready"
    } else {
        "worker_ready"
    };
    let mut notice = json!({"event":ready,"worker_id":batch.worker,"generation":batch.generation});
    if http {
        let (server, address) = Server::http().await?;
        batch.server = Some(server);
        notice["http_address"] = address.to_string().into();
    }
    batch.output.report(notice);
    let outcome = loop {
        let result = batch.execute(&mut owner, &mut rx).await;
        if batch.status.failed && resident {
            batch.output.drain();
        }
        if !resident
            || result.is_err()
            || (batch.output.is_draining() && !batch.server.as_ref().is_some_and(Server::pending))
        {
            break result;
        }
        batch.scan = attempt::Scan::new(&batch.generation);
        batch.status.rescan = false;
    };
    batch.writing.take();
    batch.finishing.take();
    // 失权先停派、撤销许可和回收进程，不能等慢查询结束才通知监督端。
    let release = match owner {
        Some(session) if outcome.is_ok() => session.release_writer().await.map_err(message),
        Some(session) => {
            session.revoke();
            Ok(())
        }
        None => Err(TIMEOUT.into()),
    };
    let server = batch.server.take();
    let output = batch.output.clone();
    let (stopped, closed) = tokio::join!(batch.stop(&mut rx), async {
        if let Some(server) = server {
            server.close(&output).await
        } else {
            Ok(())
        }
    });
    stopped?;
    outcome?;
    release?;
    closed?;
    if batch.status.failed {
        return Err("部分作业未能执行，请核对原作业和尝试记录。".into());
    }
    Ok(())
}

pub(super) async fn run(generation: String, resident: bool, http: bool) -> Result<()> {
    let (output, receipt) = Reporter::open(resident)?;
    let shutdown = super::Shutdown::open(output.clone())?;
    let watcher = output.watch_shutdown()?;
    let outcome = run_batch(generation, output.clone(), shutdown, resident, http).await;
    watcher.abort();
    if let Err(error) = watcher.await
        && !error.is_cancelled()
    {
        return Err(message(error));
    }
    let flushed = output.flush(receipt).await;
    outcome.and(flushed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_attempt_failure_keeps_the_resident_host_available() {
        use attempt::Failure::{Execution, Handshake, Process, Protocol, Start};

        for (failure, number, retry) in [
            (Start, 1, true),
            (Process, 2, true),
            (Process, 3, false),
            (Handshake, 1, false),
            (Protocol, 1, false),
            (Execution, 1, false),
        ] {
            let mut resident = BatchStatus::default();
            resident.attempt_failed(true, failure, number);
            assert!(!resident.failed, "{failure:?} #{number}");
            assert_eq!(resident.rescan, retry, "{failure:?} #{number}");

            let mut batch = BatchStatus::default();
            batch.attempt_failed(false, failure, number);
            assert!(batch.failed);
            assert!(!batch.rescan);
        }

        // 一次业务失败不能清除其他请求已触发的扫描或监督故障。
        let mut draining = BatchStatus {
            failed: true,
            rescan: true,
        };
        draining.attempt_failed(true, Execution, 1);
        assert!(draining.failed && draining.rescan);
    }

    #[test]
    fn reopening_inputs_preserves_budget_corruption_and_unknown_outcomes() {
        use crate::research_dataset::DatasetError;
        let mut queue = VecDeque::new();
        let mut reopen = |error: DatasetError| {
            let failure = PreparationError::from(AdmissionError::from(error));
            let outcome = enqueue_prepared(&mut queue, Err(failure));
            assert!(queue.is_empty(), "准备失败不得进入认领队列");
            outcome
        };
        for (error, reason) in [
            (DatasetError::BudgetExceeded, "INPUT_BUDGET"),
            (DatasetError::Corrupt, "CORRUPT"),
            (DatasetError::Missing, "MISSING_EVIDENCE"),
            (DatasetError::SourceMismatch, "MISMATCH"),
        ] {
            let expected = if crate::runtime_generation::diagnostic::ENABLED {
                Err(AdmissionError::from(error.clone()).to_string())
            } else {
                Ok(Some(reason))
            };
            assert_eq!(reopen(error), expected);
        }
        assert_eq!(
            reopen(DatasetError::Unavailable),
            Err(AdmissionError::Unavailable.to_string())
        );
        assert_eq!(
            reopen(DatasetError::OutcomeUnknown {
                materialization_id: "original".into()
            }),
            Err(AdmissionError::OutcomeUnknown.to_string())
        );
    }

    #[test]
    fn confirmed_cancel_of_deferred_run_needs_no_input_or_memory() {
        let run_id = CommandId::parse("f2c410fb-8174-4ad2-8a63-b76e2c1a363d").unwrap();
        let command_id = CommandId::parse("7a0178eb-ebfa-4fc1-93f0-09af2d0d1200").unwrap();
        let mut queued = Deferred {
            locator: Candidate {
                backtest_profile: None,
                minute_source: None,
                run_id: run_id.clone(),
                command_id: command_id.clone(),
                kind: RunCommandKind::Research,
                owner: "subject".into(),
                generation: "1".repeat(64),
                original_binding: json!({}),
                specification_fingerprint: "2".repeat(64),
                admission_fingerprint: "3".repeat(64),
                binding_fingerprint: "4".repeat(64),
                authorization_fingerprint: "5".repeat(64),
                revision: 0,
            },
            finish_only: false,
        };
        let pool = job_memory::manager();
        let occupied = pool
            .try_reserve(crate::memory::MemoryCharge::workspace(
                pool.usage().limit_bytes,
            ))
            .unwrap();
        assert!(matches!(
            queued.reserve(&pool),
            Err(MemoryError::CapacityUnavailable)
        ));
        queued.cancelled(&run_id);
        assert!(matches!(
            queued.reserve(&pool),
            Err(MemoryError::CapacityUnavailable)
        ));
        queued.cancelled(&command_id);
        assert!(queued.reserve(&pool).unwrap().is_none());
        drop(occupied);
        assert!(queued.reserve(&pool).unwrap().is_none());
        assert_eq!(queued.locator.run_id, run_id);
    }
}
