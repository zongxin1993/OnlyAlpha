//! Each supervisor keeps the original Child until the OS confirms its exit.
mod lifecycle;
mod terminal;

use super::{job_memory::AttemptMemory, pipe};
use crate::{
    admission::{Execution, RunCommandKind},
    runtime_generation::VerifiedExecution,
    storage::attempt::{Claim, Failure},
};
pub(super) use lifecycle::{Dispatch, confirm_cancel};
use lifecycle::{Pipes, Purpose, Supervisor};
use onlyalpha_json::{Value, json};
use pipe::TransferError;
use std::{
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{
        Semaphore, SemaphorePermit,
        mpsc::{self, Sender},
        oneshot,
    },
    task,
};

pub(super) struct Response {
    members: pipe::Members,
    digest: String,
    economics: Option<pipe::EconomicDigests>,
    memory: Option<Arc<AttemptMemory>>,
}

pub(super) struct Completed {
    response: Response,
    _reservation: SemaphorePermit<'static>,
}

/// 只有完成实际回收、复核和原尝试归属核对后才可交给发布层。
pub(crate) struct Joined(Value);
impl Joined {
    pub(crate) fn into_record(self) -> Value {
        self.0
    }
}

pub(super) struct Ready {
    pub(super) prepared: crate::publication::Prepared,
    pub(super) event: Value,
    memory: Arc<AttemptMemory>,
    _reservation: SemaphorePermit<'static>,
}

impl Ready {
    pub(super) fn belongs_to(&self, claim: &Claim) -> bool {
        self.memory.matches(claim)
    }
}

impl Completed {
    pub(super) fn join_record(&self, claim: &Claim) -> Result<Joined, &'static str> {
        if !self.belongs_to(claim) {
            return Err("候选资源不属于原尝试。");
        }
        Ok(Joined(
            json!({"run_id":claim.run_id().as_str(),"attempt_id":claim.attempt_id().as_str(),
            "worker_id":claim.worker(),"attempt_number":claim.number(),"fence":claim.fence(),
            "generation":claim.generation()}),
        ))
    }

    pub(super) fn prepare(
        self,
        inputs: crate::publication::Inputs,
        joined: Joined,
        mut event: Value,
    ) -> Result<Ready, crate::publication::Error> {
        use crate::publication::{Error, Prepared};
        self.record_content(&mut event);
        let memory = self.response.memory.ok_or(Error::MissingEvidence)?;
        let size = self.response.members.len();
        // 回测边拆边释放原块，除一份正文工作区，传输只需覆盖尚未释放的块尾。
        // 单帧研究保留原计费规则。实际堆开销另测，不能把逻辑容量当作 RSS。
        let transfer = match &self.response.members {
            pipe::Members::Spot(_) => pipe::SPOT_CHUNK,
            pipe::Members::Single(_) => size,
        };
        let extra = inputs
            .bytes()
            .checked_mul(2)
            .and_then(|n| n.checked_add(1 << 20))
            .and_then(|n| n.checked_add(size))
            .ok_or(Error::BudgetExceeded)?;
        memory
            .publication(size, transfer, extra)
            .map_err(|_| Error::BudgetExceeded)?;
        let payload = self
            .response
            .members
            .into_payload()
            .map_err(|_| Error::Integrity)?;
        let prepared = Prepared::seal(inputs, payload, joined)?;
        let total =
            crate::publication::member_bytes(prepared.members.iter().map(|m| m.content.len()))?;
        let largest = prepared
            .members
            .iter()
            .map(|m| m.content.len())
            .max()
            .ok_or(Error::Integrity)?;
        // 发布逐块比对，额外计入有序目录和物理行传输缓冲。
        let (directories, buffer) = prepared.inventory.storage_bytes(largest)?;
        memory
            .publication(
                total,
                buffer,
                directories
                    .checked_add(1 << 20)
                    .ok_or(Error::BudgetExceeded)?,
            )
            .map_err(|_| Error::BudgetExceeded)?;
        Ok(Ready {
            prepared,
            event,
            memory,
            _reservation: self._reservation,
        })
    }
    pub(super) fn belongs_to(&self, claim: &Claim) -> bool {
        self.response
            .memory
            .as_ref()
            .is_some_and(|memory| memory.matches(claim))
    }

    pub fn record_content(&self, event: &mut Value) {
        event["content_sha256"] = json!(self.response.digest);
        event["body_bytes"] = json!(self.response.members.len());
        if let Some(hashes) = &self.response.economics {
            hashes.record(event);
        }
    }

    pub fn members(&self) -> &pipe::Members {
        &self.response.members
    }
}

pub(super) type Exit = lifecycle::Exit;
pub(super) type SpawnError = lifecycle::SpawnError;
pub(super) type Event = lifecycle::Event<Option<Response>, TransferError>;
pub(super) type Release = lifecycle::Release<Option<Response>, TransferError>;

impl SpawnError {
    pub(super) fn record(self, event: &mut Value) {
        event["spawn_error"] = json!({
            "raw_os_error":self.raw_os_error,
            "kind":format!("{:?}", self.kind),
        });
    }
}

impl Exit {
    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    pub(super) fn record(&self, event: &mut Value) {
        event["pid"] = json!(self.pid);
        event["exit_code"] = json!(self.status.code());
        event["signal"] = json!(self.status.signal());
        event["elapsed_ms"] = json!(self.elapsed.as_millis());
        event["reaped"] = json!(true);
    }
}

impl Release {
    #[cfg(feature = "worker-launch-diagnostic")]
    pub(super) fn confirmed_not_directory(&self) -> bool {
        matches!(
            self,
            Self::NotCreated {
                reason: Some(TransferError::Confirmed(Failure::Start)),
                spawn: Some(SpawnError {
                    raw_os_error: Some(20),
                    kind: std::io::ErrorKind::NotADirectory
                })
            }
        )
    }
    pub(super) fn outcome(self) -> Result<Completed, TransferError> {
        let (exit, operation, reservation) = match self {
            Self::NotCreated { reason, .. } => return Err(reason.unwrap_or(Failure::Start.into())),
            Self::Joined {
                exit,
                operation,
                reservation,
            } => (exit, operation, reservation),
        };
        match terminal::classify(exit.status, operation) {
            terminal::Decision::Candidate(response) => Ok(Completed {
                response,
                _reservation: reservation,
            }),
            terminal::Decision::Execution => Err(Failure::Execution.into()),
            terminal::Decision::Protocol => Err(Failure::Protocol.into()),
            terminal::Decision::Process => Err(Failure::Process.into()),
            terminal::Decision::Unverified => {
                Err(TransferError::Unverified("VERIFICATION_MISSING".into()))
            }
            terminal::Decision::Failed(error) => Err(error),
        }
    }
}

pub(super) fn launch(
    slot: usize,
    claim: &Claim,
    input: (Execution, Arc<AttemptMemory>),
    generation: &str,
    proof: Arc<VerifiedExecution>,
    (events, stop): (Sender<Event>, oneshot::Receiver<()>),
    deadline: Instant,
) -> task::JoinHandle<()> {
    let (job, memory) = input;
    let started = Instant::now();
    let scope = json!({"run":claim.run_id().as_str(),"attempt":claim.attempt_id().as_str(),
        "worker":claim.worker(),"number":claim.number(),"generation":generation,"binding":job.binding});
    let dispatch = Supervisor {
        slot,
        started,
        events,
        stop,
        reservations: &RESERVATIONS,
        runtime_limit: execution_limit(&job.input),
        purpose: Purpose::Execution,
    };
    let kind = claim.kind();
    #[cfg(feature = "worker-launch-diagnostic")]
    let inject = crate::runtime_generation::diagnostic::launch_failure(claim, slot);
    supervise(dispatch, proof, Some(memory), deadline, move || {
        #[cfg(feature = "worker-launch-diagnostic")]
        let directory = if inject.map_err(|_| Failure::Protocol)? {
            use std::os::unix::fs::FileTypeExt;
            if !std::fs::symlink_metadata("/dev/null").is_ok_and(|m| m.file_type().is_char_device())
            {
                return Err(Failure::Protocol);
            }
            "/dev/null"
        } else {
            "/"
        };
        #[cfg(not(feature = "worker-launch-diagnostic"))]
        let directory = "/";
        if matches!(kind, RunCommandKind::Backtest) != job.objects.is_some() {
            return Err(Failure::Protocol);
        }
        pipe::Transfer::new(scope, job.input, job.objects, false)
            .map(|t| (t, directory))
            .map_err(|_| Failure::Protocol)
    })
}

pub(super) const LIMIT: Duration = lifecycle::LIMIT;
pub(super) const REAP_WINDOW: Duration = lifecycle::REAP_WINDOW;

fn execution_limit(input: &Value) -> Duration {
    if super::minute::selected(input) {
        minute_time_limit(&input["minute"]["dataset"]["selection"])
    } else {
        LIMIT
    }
}

// 只从已冻结的分钟选择推导，外部请求不能直接指定执行秒数。
// 已有整链路样本约 7.6 秒/日。首日保留启动保护，此后按完整或部分日留出 10 秒。
pub(crate) fn minute_time_limit(source: &Value) -> Duration {
    const MINUTE: i64 = 60_000_000_000;
    let Some((start, end)) = source["start_ns"].as_i64().zip(source["end_ns"].as_i64()) else {
        return LIMIT;
    };
    if !matches!(
        source["kind"].as_str(),
        Some("RECORDED_RANGE" | "RECORDED_REVISION")
    ) || start < 0
        || end <= start
        || start % MINUTE != 0
        || end % MINUTE != 0
    {
        return LIMIT;
    }
    let days = ((end - start) as u64).div_ceil(1440 * MINUTE as u64);
    LIMIT + Duration::from_secs(10 * (days - 1))
}

#[cfg(test)]
#[test]
fn frozen_minute_duration_extends_only_the_execution_window() {
    let minute = 60_000_000_000_i64;
    let mut source = json!({"kind":"RECORDED_RANGE","start_ns":0,"end_ns":1440*minute});
    assert_eq!(minute_time_limit(&source), Duration::from_secs(120));
    source["end_ns"] = (1441 * minute).into();
    assert_eq!(minute_time_limit(&source), Duration::from_secs(130));
    source["end_ns"] = (731 * 1440 * minute).into();
    assert_eq!(minute_time_limit(&source), Duration::from_secs(7420));
    let mut job = json!({"minute":{"dataset":{"selection":source}}});
    assert_eq!(execution_limit(&job), LIMIT);
    job["release"] = json!({"profile":crate::runtime_generation::MINUTE_SPOT_PROFILE});
    assert_eq!(execution_limit(&job), minute_time_limit(&source));
    source["kind"] = "RECORDED_REVISION".into();
    assert_eq!(minute_time_limit(&source), Duration::from_secs(7420));
    source["kind"] = "OTHER".into();
    assert_eq!(minute_time_limit(&source), LIMIT);
    source["kind"] = "RECORDED_RANGE".into();
    for invalid in [0, -minute, 1440 * minute + 1, i64::MAX] {
        source["end_ns"] = invalid.into();
        assert_eq!(minute_time_limit(&source), LIMIT);
    }
    assert_eq!(minute_time_limit(&Value::Null), LIMIT);
}

// Reserve a complete execution, including retained response, before encoding
// or opening pipes. A late join and an unpublished candidate both keep a permit.
static RESERVATIONS: Semaphore = Semaphore::const_new(super::SLOTS);

fn supervise(
    supervisor: Supervisor<Option<Response>, TransferError>,
    proof: Arc<VerifiedExecution>,
    memory: Option<Arc<AttemptMemory>>,
    deadline: Instant,
    prepare: impl FnOnce() -> Result<(pipe::Transfer, &'static str), Failure> + Send + 'static,
) -> task::JoinHandle<()> {
    let purpose = supervisor.purpose;
    // 收发可能早于回收结束。监督者与候选共同持有一份预留，独立准备验证没有 Run。
    let supervision = memory.clone();
    let task = supervisor.start(
        deadline,
        move |launch| {
            let (transfer, directory) = prepare()?;
            #[cfg(target_os = "macos")]
            let mut command = Command::new(std::env::current_exe().map_err(|_| Failure::Start)?);
            #[cfg(not(target_os = "macos"))]
            let mut command = Command::new("/proc/self/exe");
            command
                .arg0(transfer.name())
                .env_clear()
                .current_dir(directory)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            #[cfg(target_os = "macos")]
            launch
                .spawn_compute(&mut command)
                .map_err(|_| Failure::Start)?;
            #[cfg(not(target_os = "macos"))]
            launch
                .spawn(|| command.stderr(Stdio::null()).spawn())
                .map_err(|_| Failure::Start)?;
            Ok(transfer)
        },
        move |transfer,
              Pipes {
                  pid,
                  input,
                  mut output,
                  gate,
              }| {
            let actual = pipe::read_frame(&mut output, pipe::DESCRIPTOR, false).map_err(
                |error| match error.kind() {
                    std::io::ErrorKind::OutOfMemory => {
                        TransferError::Unverified("DESCRIPTOR_ALLOCATION".into())
                    }
                    std::io::ErrorKind::InvalidData => Failure::Handshake.into(),
                    _ => Failure::Process.into(),
                },
            )?;
            proof
                .verify_child(&actual)
                .map_err(|_| Failure::Handshake)?;
            proof.verify_process(pid).map_err(|error| match error {
                crate::runtime_generation::Error::Missing
                | crate::runtime_generation::Error::Unavailable => Failure::Process,
                _ => Failure::Handshake,
            })?;
            let image = actual["loaded_image"]["artifact_sha256"]
                .as_str()
                .ok_or(Failure::Handshake)?;
            if purpose == Purpose::Validation {
                // 该握手在阻塞线程中，等待短暂的本宿主工作绑定，不能把正常追加判成错误映像。
                let _binding = crate::runtime_generation::WORK_BINDING.blocking_read();
                drop(proof.hold().map_err(|_| Failure::Handshake)?);
            }
            let finish_dispatch = gate.begin().ok_or(Failure::Process)?;
            Ok(transfer
                .exchange(input, output, image, finish_dispatch, memory.as_deref())?
                .map(|(members, economics)| Response {
                    digest: members.digest(),
                    members,
                    economics,
                    memory,
                }))
        },
        Child::try_wait,
    );
    tokio::spawn(async move {
        task.await;
        drop(supervision);
    })
}

/// A late supervisor still belongs to this host. Its outcome cannot be
/// promoted to a business proof, even if it eventually terminates cleanly.
pub(crate) enum UnconfirmedValidation {
    Ended,
    Draining(task::JoinHandle<()>),
}

/// Uses a private event channel for a single registered preparation. No claim,
/// attempt, execution authorization or economic result is produced.
pub(crate) async fn validate_preparation(
    scope: Value,
    input: Value,
    objects: [Vec<u8>; 4],
    proof: Arc<VerifiedExecution>,
    stop: oneshot::Receiver<()>,
) -> Result<(Result<Value, Failure>, Value), UnconfirmedValidation> {
    let started = Instant::now();
    let (events, mut rx) = mpsc::channel(5);
    let runtime_limit = execution_limit(&input);
    let supervisor = Supervisor {
        runtime_limit,
        slot: 0,
        started,
        events,
        stop,
        reservations: &RESERVATIONS,
        purpose: Purpose::Validation,
    };
    let handle = supervise(supervisor, proof, None, started + LIMIT, move || {
        pipe::Transfer::new(scope, input, Some(objects), true)
            .map(|t| (t, "/"))
            .map_err(|_| Failure::Protocol)
    });
    let mut started_pid = None;
    let mut observed = None;
    while let Some(event) = rx.recv().await {
        match event {
            Event::Started(0, pid) if started_pid.is_none() => started_pid = Some(pid),
            Event::Reaped(0, exit) if started_pid == Some(exit.pid()) && observed.is_none() => {
                observed = Some(exit);
            }
            Event::Released(0, release) => {
                handle.await.map_err(|_| UnconfirmedValidation::Ended)?;
                if !release.matches(started_pid, observed.as_ref())
                    || started.elapsed() >= runtime_limit
                {
                    return Err(UnconfirmedValidation::Ended);
                }
                let Some(exit) = observed else {
                    return Ok((Err(Failure::Start), Value::Null));
                };
                let mut evidence = json!({});
                exit.record(&mut evidence);
                let outcome = match release.outcome() {
                    Ok(value) => Ok(value),
                    Err(TransferError::Confirmed(failure)) => Err(failure),
                    Err(TransferError::Unverified(_)) => return Err(UnconfirmedValidation::Ended),
                };
                let result = outcome.and_then(|value| {
                    value.record_content(&mut evidence);
                    let pipe::Members::Single(bytes) = value.members() else {
                        return Err(Failure::Protocol);
                    };
                    onlyalpha_json::parse_record(bytes, 256 * 1024).map_err(|_| Failure::Protocol)
                });
                return Ok((result, evidence));
            }
            unresolved => {
                // Report the unresolved operation now. Keep its only supervisor,
                // receiver and any late child alive, without a result channel.
                return Err(UnconfirmedValidation::Draining(tokio::spawn(
                    quarantine_validation(unresolved, rx, handle),
                )));
            }
        }
    }
    let _ = handle.await;
    Err(UnconfirmedValidation::Ended)
}

async fn quarantine_validation(
    first: Event,
    mut rx: mpsc::Receiver<Event>,
    handle: task::JoinHandle<()>,
) {
    let mut next = Some(first);
    while let Some(event) = next {
        match event {
            Event::Released(..) => break,
            Event::Ready(_, permit) => permit.revoke(),
            _ => {}
        }
        next = rx.recv().await;
    }
    let _ = handle.await;
}
