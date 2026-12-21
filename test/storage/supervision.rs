//! 私有进程监督和配对作业测试。只对已核实的进程、管道及 SQL 交互施加故障。
#[cfg(target_os = "linux")]
use super::{
    attempt::{Fault, Queue, cancel},
    control::Worker,
};
use crate::{WAIT, sha256 as sha256_hex};
#[cfg(target_os = "linux")]
use onlyalpha_json::{encode_record, json, parse_record};
#[cfg(target_os = "linux")]
use rustix::process::Signal;
#[cfg(target_os = "linux")]
use sha2::{Digest, Sha256};
#[cfg(target_os = "linux")]
use std::{
    fs::OpenOptions,
    io::{ErrorKind, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    time::{Duration, Instant},
};
use tokio::time::timeout;
#[cfg(target_os = "linux")]
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::unix::pipe::Receiver,
    time::sleep_until,
};

#[path = "../../src/worker/pipe/frame.rs"]
mod frame;
#[cfg(target_os = "linux")]
mod interrupt;
#[cfg(target_os = "linux")]
mod launch;
#[path = "../../src/worker/process/lifecycle.rs"]
pub(super) mod lifecycle;
mod lifecycle_faults;
#[path = "../../src/worker/pipe/research_result.rs"]
mod research_result;
mod research_terminal;
#[path = "../../src/worker/pipe/spot_frames.rs"]
mod spot_frames;
#[cfg(target_os = "linux")]
mod spot_rejection;
#[cfg(target_os = "linux")]
pub(super) use spot_rejection::Rejection;
mod spot_terminal;
mod spot_vector;
#[path = "../../src/worker/process/terminal.rs"]
mod terminal;

// 只验证收尾判据，不能证明子进程产生过合法末帧或完成独立复算。
pub(super) fn check_terminal_decisions() {
    use std::{os::unix::process::ExitStatusExt, process::ExitStatus};
    use terminal::{Decision, classify};

    #[cfg(not(feature = "worker-completion-diagnostic"))]
    spot_terminal::check_lengths();
    let decide = |status, operation| classify::<(), &str>(ExitStatus::from_raw(status), operation);
    let candidate = Some(Ok(Some(())));
    let rejection = Some(Ok(None));
    assert!(matches!(decide(0, candidate), Decision::Candidate(())));
    assert!(matches!(decide(1 << 8, rejection), Decision::Execution));
    assert!(matches!(decide(0, rejection), Decision::Protocol));
    for status in [2 << 8, 9] {
        for result in [candidate, rejection] {
            assert!(matches!(decide(status, result), Decision::Process));
        }
    }
    assert!(matches!(decide(0, None), Decision::Unverified));
    for status in [1 << 8, 2 << 8, 9] {
        assert!(matches!(decide(status, None), Decision::Process));
    }
    for status in [0, 1 << 8, 2 << 8, 9] {
        assert!(matches!(
            decide(status, Some(Err("复算矛盾"))),
            Decision::Failed("复算矛盾")
        ));
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn slot_reused_after_confirmed_launch_failure() {
    crate::scenario("slot_reused_after_confirmed_launch_failure", launch::run()).await;
}

#[tokio::test]
async fn abnormal_exit_after_success() {
    research_terminal::run(research_terminal::Case::Success).await;
}

#[tokio::test]
async fn wrong_exit_after_rejection() {
    research_terminal::run(research_terminal::Case::Rejection).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn interrupt_before_descriptor() {
    crate::scenario(
        "interrupt_before_descriptor",
        interrupt::run(interrupt::Boundary::BeforeDescriptor),
    )
    .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn interrupt_after_handshake() {
    crate::scenario(
        "interrupt_after_handshake",
        interrupt::run(interrupt::Boundary::AfterHandshake),
    )
    .await;
}

// 各例的两份许可只供本例使用。两种用途都通过同一生产监督路径。
macro_rules! process_cases {
    ($($name:ident),+ $(,)?) => {
        pub(super) fn is_private_probe(name: &str) -> bool {
            matches!(name,
                "supervision::abnormal_exit_after_success"
                | "supervision::wrong_exit_after_rejection"
                $(| concat!("supervision::", stringify!($name)))+
            )
        }

        $(
            #[tokio::test]
            async fn $name() {
                static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
                crate::scenario(stringify!($name), async {
                    for purpose in [lifecycle::Purpose::Execution, lifecycle::Purpose::Validation] {
                        let _stage = crate::Stage::start(match purpose {
                            lifecycle::Purpose::Execution => "execution",
                            lifecycle::Purpose::Validation => "validation",
                        });
                        timeout(WAIT, lifecycle_faults::$name(&SLOTS, purpose)).await.unwrap();
                    }
                }).await;
            }
        )+
    }
}

process_cases!(
    launch_task_lost_before_spawn,
    launch_task_lost_after_handoff,
    late_child_gets_no_input,
    wait_error_retains_child,
    exit_waits_for_verifier,
);

#[cfg(target_os = "linux")]
const JOB: &str = "RESEARCH";

/// 填满本例的匿名输出管道，屏障结束后只读回测试写入的原字节。
#[cfg(target_os = "linux")]
fn saturate(worker: &Worker) -> usize {
    assert_eq!(worker.pending_output(), 0);
    assert!(worker.output.buffer().is_empty());
    saturate_pipe(worker.output.get_ref().get_ref())
}

#[cfg(target_os = "linux")]
pub(super) fn saturate_pipe(receiver: &Receiver) -> usize {
    assert_eq!(rustix::io::ioctl_fionread(receiver).unwrap(), 0);
    let fd = receiver.as_raw_fd();
    let mut writer = OpenOptions::new()
        .write(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(format!("/proc/self/fd/{fd}"))
        .unwrap();
    let mut size = 0;
    loop {
        match writer.write(&[b' '; 4096]) {
            Ok(n) => {
                assert!(n > 0);
                size += n;
                assert!(size <= 256 * 1024, "压力管道超过本例预算");
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => panic!("无法验证真实输出背压 {e}"),
        }
    }
    assert!(size >= 4096);
    assert_eq!(
        writer.write(b" ").unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    assert_eq!(rustix::io::ioctl_fionread(receiver).unwrap(), size as u64);
    size
}

#[cfg(target_os = "linux")]
async fn heartbeat(queue: &Queue, attempt: &str) -> i64 {
    let row = queue.client.query_one(
        "SELECT (extract(epoch FROM last_heartbeat_at)*1000000)::bigint,
         lease_expires_at=last_heartbeat_at+interval '120 seconds' AND lease_expires_at>clock_timestamp()
         FROM public.research_run_attempt WHERE attempt_id=$1::text::uuid AND state='ACTIVE'",
        &[&attempt],
    ).await.unwrap();
    assert!(row.get::<_, bool>(1));
    row.get(0)
}

#[cfg(target_os = "linux")]
takeover_cases! {
    storage_takeover_survives_control_pressure, "pressure" {
        pressure_renews_both_slots => renew_both_slots,
        pressure_never_reads_output => never_read,
    }
}

#[cfg(target_os = "linux")]
async fn renew_both_slots() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (_first, a) = queue.admit().await;
    let a_id = a["run_id"].as_str().unwrap();
    let (second, b) = queue.admit_next(&[(JOB, a_id, "QUEUED")]).await;
    let b_id = b["run_id"].as_str().unwrap();
    let mut worker = Worker::start(
        &queue,
        &[(JOB, a_id, "QUEUED"), (JOB, b_id, "QUEUED")],
        Fault::DispatchAndHeartbeats,
    )
    .await;
    let first = worker.dispatch_frozen(&queue, a_id).await;
    let other = worker.dispatch_frozen(&queue, b_id).await;
    let mut previous = [
        heartbeat(&queue, &first.attempt).await,
        heartbeat(&queue, &other.attempt).await,
    ];
    let original_deadline = previous[0] + 120_000_000;
    let size = saturate(&worker);
    let start = Instant::now();
    for round in 1..=3 {
        for (index, child) in [&first, &other].into_iter().enumerate() {
            let (began, locked) = worker.heartbeat_barrier().await;
            let at = Instant::now();
            queue.writer(1).await;
            assert_eq!(worker.pending_output(), size as u64);
            // COMMIT 前独立读端只能看见上次已提交的租约。
            assert_eq!(heartbeat(&queue, &child.attempt).await, previous[index]);
            // 从本次会话首次读取持久性设置起算。SQL 和锁等待占用同一个五秒窗口。
            let release = began + Duration::from_millis(4200);
            assert!(Instant::now() < release, "未能在本轮截止前建立续租屏障");
            sleep_until(release.into()).await;
            locked.send(()).unwrap();
            worker.confirm_control(Some(began), release).await;
            let seen = heartbeat(&queue, &child.attempt).await;
            assert!(seen > previous[index]);
            previous[index] = seen;
            eprintln!(
                "心跳轮次 {round} 槽 {index} 本次提交 {seen} 屏障 {:?}",
                at.duration_since(start)
            );
        }
    }
    let request = format!(
        "{{\"request_id\":\"drain-one\",\"op\":\"cancel_research\",\"body\":{{\"command_id\":\"{}\"}}}}\n",
        a["command_id"].as_str().unwrap()
    );
    let sent = Instant::now();
    timeout(WAIT, worker.input.write_all(request.as_bytes()))
        .await
        .unwrap()
        .unwrap();
    worker.confirm_control(None, sent).await;
    // 首个计算进程在三轮续租后取消。仍保持输出积压，直到另一个实际进程
    // 的下一轮续租，使压力跨过首项最初的数据库期限。第二项仍受 120s 限制。
    let (began, locked) = worker.heartbeat_barrier().await;
    assert_eq!(worker.pending_output(), size as u64);
    assert_eq!(heartbeat(&queue, &other.attempt).await, previous[1]);
    let row = queue
        .client
        .query_one(
            "SELECT (extract(epoch FROM clock_timestamp())*1000000)::bigint>$2,
                (extract(epoch FROM last_heartbeat_at)*1000000)::bigint
         FROM public.research_run_attempt WHERE attempt_id=$1::text::uuid
           AND state='CANCELLED' AND finished_at IS NOT NULL",
            &[&first.attempt, &original_deadline],
        )
        .await
        .unwrap();
    assert!(row.get::<_, bool>(0));
    assert_eq!(row.get::<_, i64>(1), previous[0]);
    first.assert_pidfd_released();
    let release = Instant::now();
    locked.send(()).unwrap();
    worker.confirm_control(Some(began), release).await;
    assert!(heartbeat(&queue, &other.attempt).await > previous[1]);
    other.signal(Signal::CONT);
    let mut padding = vec![0; size];
    timeout(WAIT, worker.output.read_exact(&mut padding))
        .await
        .unwrap()
        .unwrap();
    assert!(padding.iter().all(|&byte| byte == b' '));
    for _ in 0..3 {
        for child in [&first, &other] {
            let event = worker.frame().await;
            assert_eq!(event["event"], "renewed");
            assert_eq!(event["attempt_id"], child.attempt);
        }
    }
    let events = worker.finish(true).await;
    assert!(heartbeat(&queue, &other.attempt).await > original_deadline);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["event"] == "renewed" && e["attempt_id"] == other.attempt)
            .count(),
        4
    );
    let accepted = events
        .iter()
        .find(|event| event["request_id"] == "drain-one")
        .unwrap();
    assert_eq!(accepted["result"]["cancellation_recorded"], true);
    assert_eq!(accepted["result"]["command_id"], a["command_id"]);
    let cancelled = events
        .iter()
        .find(|event| event["event"] == "cancelled")
        .unwrap();
    first.assert_reaped(cancelled);
    assert!(cancelled["elapsed_ms"].as_u64().unwrap() < 120_000);
    assert_eq!(cancelled["signal"], Signal::KILL.as_raw());
    let verified = events
        .iter()
        .find(|event| event["event"] == "candidate_verified")
        .unwrap();
    other.assert_reaped(verified);
    assert!(verified["elapsed_ms"].as_u64().unwrap() < 120_000);
    assert_eq!(verified["exit_code"], 0);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["event"] == "dispatched")
            .count(),
        2
    );
    queue.writer(0).await;
    queue
        .verify_all(&[(JOB, a_id, "CANCELLED"), (JOB, b_id, "RUNNING")])
        .await;
    assert_eq!(
        queue.attempts(a_id, &["CANCELLED"]).await[0].0,
        first.attempt
    );
    assert_eq!(queue.attempts(b_id, &["ACTIVE"]).await[0].0, other.attempt);
    cancel(&second, &b).await;
    queue.wait_for_expiry(&other.attempt).await;
    let recovering = [(JOB, a_id, "CANCELLED"), (JOB, b_id, "CANCEL_REQUESTED")];
    let recovery = Worker::start(&queue, &recovering, Fault::None).await;
    assert!(
        !recovery
            .finish(true)
            .await
            .iter()
            .any(|e| e["event"] == "claimed")
    );
    queue
        .verify_all(&[(JOB, a_id, "CANCELLED"), (JOB, b_id, "CANCELLED")])
        .await;
    queue.unpublished(&a).await;
    queue.unpublished(&b).await;
    queue.close().await;
}

#[cfg(target_os = "linux")]
async fn never_read() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (_fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    let mut worker = Worker::start(&queue, &[(JOB, run, "QUEUED")], Fault::Dispatch).await;
    let child = worker.dispatch_frozen(&queue, run).await;
    let size = saturate(&worker);
    let request = format!(
        "{{\"request_id\":\"unread\",\"op\":\"cancel_research\",\"body\":{{\"command_id\":\"{}\"}}}}\n",
        receipt["command_id"].as_str().unwrap()
    );
    timeout(WAIT, worker.input.write_all(request.as_bytes()))
        .await
        .unwrap()
        .unwrap();
    // 不恢复输出读取。宿主因无法确认诊断交付报错，业务仍按取消收尾。
    worker.unread(size).await;
    child.assert_pidfd_released();
    queue.verify(run, "CANCELLED").await;
    assert_eq!(
        queue.attempts(run, &["CANCELLED"]).await[0].0,
        child.attempt
    );
    queue.unpublished(&receipt).await;
    queue.close().await;
}

#[cfg(target_os = "linux")]
takeover_cases! {
    storage_takeover_verifies_child_exit, "child_exit" {
        exit_stops_after_three_failures => stop_after_three_failures,
        exit_interrupts_after_start => interrupt_after_start,
        exit_rejects_contradictory_response => contradictory_rejection,
    }
}

#[cfg(target_os = "linux")]
async fn stop_after_three_failures() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (_fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    for number in 1..=3 {
        let mut worker = Worker::start(
            &queue,
            &[(JOB, run, if number == 1 { "QUEUED" } else { "RUNNING" })],
            Fault::Dispatch,
        )
        .await;
        let child = worker.dispatch_frozen(&queue, run).await;
        child.signal(Signal::KILL);
        let failed = worker.event("attempt_failed").await;
        child.assert_reaped(&failed);
        assert_eq!(failed["attempt_number"], number);
        assert_eq!(failed["signal"], Signal::KILL.as_raw());
        assert!(failed["exit_code"].is_null());
        assert_eq!(failed["stage"], "Process");
        let events = worker.finish(false).await;
        assert!(!events.iter().any(|e| e["event"] == "candidate_verified"));
        queue.writer(0).await;
        assert_eq!(
            queue.attempts(run, &vec!["FAILED"; number]).await[number - 1].0,
            child.attempt
        );
        queue
            .verify(run, if number < 3 { "RUNNING" } else { "FAILED" })
            .await;
        queue.unpublished(&receipt).await;
    }
    let final_read = Worker::start(&queue, &[(JOB, run, "FAILED")], Fault::None).await;
    assert!(
        !final_read
            .finish(true)
            .await
            .iter()
            .any(|e| e["event"] == "claimed")
    );
    queue.attempts(run, &["FAILED"; 3]).await;
    queue.close().await;
}

#[cfg(target_os = "linux")]
async fn interrupt_after_start() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    let mut worker = Worker::start(&queue, &[(JOB, run, "QUEUED")], Fault::None).await;
    let claimed = worker.event("claimed").await;
    let started = worker.event("child_started").await;
    let child = worker.identify(&queue, run, &claimed, &started).await;
    // Interrupt as soon as the process identity is proven. The descriptor
    // may already have arrived, so do not infer an exact handshake stage.
    child.signal(Signal::KILL);
    let events = worker.finish(false).await;
    let failures = events
        .iter()
        .filter(|e| e["event"] == "attempt_failed")
        .collect::<Vec<_>>();
    assert_eq!(failures.len(), 1);
    let failed = failures[0];
    child.assert_reaped(failed);
    assert_eq!(failed["signal"], Signal::KILL.as_raw());
    assert_eq!(failed["stage"], "Process");
    assert!(!events.iter().any(|e| e["event"] == "candidate_verified"));
    queue.verify(run, "RUNNING").await;
    let prior = queue.attempts(run, &["FAILED"]).await;
    assert_eq!(prior[0].0, child.attempt);
    queue.unpublished(&receipt).await;
    // 原队列页已经选中可重试的旧修订。在线取消必须在本批收尾，不得再认领。
    Worker::cancel_before_claim(
        &queue,
        &[(JOB, run, "RUNNING")],
        "cancel_research",
        &receipt,
    )
    .await;
    queue.verify(run, "CANCELLED").await;
    assert_eq!(queue.attempts(run, &["FAILED"]).await, prior);
    queue.unpublished(&receipt).await;
    // 独立操作端重送同一命令，不能替上一批补做取消。
    cancel(&fixture, &receipt).await;
    queue.verify(run, "CANCELLED").await;
    assert_eq!(queue.attempts(run, &["FAILED"]).await, prior);
    queue.unpublished(&receipt).await;
    queue.close().await;
}

// 只读本例已核实且暂停的计算进程的原始请求，保留完整字节以核对 EOF 和请求摘要。
#[cfg(target_os = "linux")]
pub(super) async fn research_frame(child: &crate::control::FrozenChild) -> Vec<u8> {
    let fd = std::fs::File::open(format!("/proc/{}/fd/0", child.pid)).unwrap();
    let mut input = Receiver::from_owned_fd(fd.into()).unwrap();
    timeout(WAIT, async {
        let size = input.read_u32().await.unwrap() as usize;
        assert!((1..=1_048_576).contains(&size));
        let mut body = vec![0; size];
        input.read_exact(&mut body).await.unwrap();
        assert_eq!(input.read(&mut [0]).await.unwrap(), 0);
        body
    })
    .await
    .unwrap()
}

#[cfg(target_os = "linux")]
async fn contradictory_rejection() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (_fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    let mut worker = Worker::start(&queue, &[(JOB, run, "QUEUED")], Fault::Dispatch).await;
    let child = worker.dispatch_frozen(&queue, run).await;
    // 测试不改变数据库原件。错误响应使用准确的请求摘要和规定的退出码。
    let data = research_frame(&child).await;
    let original = parse_record(&data, 1_048_576).unwrap();
    assert_eq!(original["protocol"], "ONLYALPHA_TIME_SERIES_PIPE_V1");
    assert_eq!(original["scope"]["run"], run);
    assert_eq!(original["scope"]["attempt"], child.attempt);
    let request_sha256: String = Sha256::digest(&data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let response = encode_record(
        &json!({
            "protocol":original["protocol"],"request_sha256":request_sha256,
            "error":"RESEARCH_EXECUTION_REJECTED","end":true
        }),
        1023,
    )
    .unwrap();
    let mut frame = (response.len() as u32).to_be_bytes().to_vec();
    frame.extend(response);
    let mut output = OpenOptions::new()
        .write(true)
        .open(format!("/proc/{}/fd/1", child.pid))
        .unwrap();
    output.write_all(&frame).unwrap();
    drop(output);
    child.signal(Signal::CONT);
    let failed = worker.event("attempt_failed").await;
    child.assert_reaped(&failed);
    assert_eq!(failed["exit_code"], 1);
    assert_eq!(failed["stage"], "Protocol");
    let events = worker.finish(false).await;
    assert!(!events.iter().any(|e| e["event"] == "candidate_verified"));
    queue.verify(run, "FAILED").await;
    assert_eq!(queue.attempts(run, &["FAILED"]).await[0].0, child.attempt);
    let reason = queue
        .client
        .query_one(
            "SELECT failure_code FROM public.research_run_attempt WHERE attempt_id=$1::text::uuid",
            &[&child.attempt],
        )
        .await
        .unwrap();
    assert_eq!(reason.get::<_, &str>(0), "WORKER_PROTOCOL_REJECTED");
    queue.unpublished(&receipt).await;
    queue.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_takeover_fences_late_worker() {
    let _stage = super::Stage::start("late_worker");
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    let mut old = Worker::start(&queue, &[(JOB, run, "QUEUED")], Fault::Dispatch).await;
    let original = old.dispatch_frozen(&queue, run).await;
    old.signal(Signal::STOP);
    let frozen_at = old.events.len();
    old.disconnect().await;
    original.signal(Signal::CONT);
    queue.wait_for_expiry(&original.attempt).await;
    let mut replacement = Worker::start(&queue, &[(JOB, run, "RUNNING")], Fault::Dispatch).await;
    let owner = replacement.dispatch_frozen(&queue, run).await;
    let expected = queue.attempts(run, &["EXPIRED", "ACTIVE"]).await;
    assert_eq!(expected[0].0, original.attempt);
    assert_eq!(expected[1].0, owner.attempt);
    assert_ne!(expected[0].1, expected[1].1);
    assert_eq!((original.fence, owner.fence), (1, 2));
    let [writer]: [i32; 1] = queue.writer_sessions().await.try_into().unwrap();
    old.signal(Signal::CONT);
    let late = old.finish(false).await;
    // 暂停期间可能已跨过子进程时限。待确认通知不能抵扣实际回收。
    let mut reaped = false;
    let mut pending = false;
    for event in &late[frozen_at..] {
        match event["event"].as_str() {
            Some("stopped") if !reaped => {
                original.assert_reaped(event);
                reaped = true;
            }
            Some("supervision_pending") if !pending => {
                original.check(event);
                pending = true;
            }
            other => panic!("旧 Worker 恢复后出现非预期事件 {other:?}"),
        }
    }
    assert!(reaped, "旧 Worker 缺少原子进程的实际回收证明");
    assert_eq!(queue.writer_sessions().await, [writer]);
    assert_eq!(queue.attempts(run, &["EXPIRED", "ACTIVE"]).await, expected);
    queue.unpublished(&receipt).await;
    owner.signal(Signal::CONT);
    let candidate = replacement.event("candidate_verified").await;
    owner.assert_reaped(&candidate);
    assert_eq!(candidate["exit_code"], 0);
    let events = replacement.finish(true).await;
    cancel(&fixture, &receipt).await;
    queue.wait_for_expiry(&owner.attempt).await;
    let recovery = Worker::start(&queue, &[(JOB, run, "CANCEL_REQUESTED")], Fault::None).await;
    assert!(
        !recovery
            .finish(true)
            .await
            .iter()
            .any(|e| e["event"] == "claimed")
    );
    queue.verify(run, "CANCELLED").await;
    assert_eq!(queue.attempts(run, &["EXPIRED", "EXPIRED"]).await, expected);
    // 允许新 Worker 在旧进程退出期间正常续租，只接受各自控制帧对应的写入。
    let mut counts = [0; 2];
    for (i, (child, frames)) in [(&original, &late), (&owner, &events)]
        .into_iter()
        .enumerate()
    {
        for frame in frames.iter().filter(|frame| frame["event"] == "renewed") {
            child.check(frame);
            counts[i] += 1;
        }
    }
    queue
        .research_heartbeats(
            run,
            &expected,
            &[("EXPIRED", counts[0]), ("EXPIRED", counts[1])],
        )
        .await;
    queue.unpublished(&receipt).await;
    queue.close().await;
}
