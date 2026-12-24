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

#[path = "../../../src/worker/pipe/frame.rs"]
mod frame;
#[cfg(target_os = "linux")]
mod interrupt;
#[cfg(target_os = "linux")]
mod launch;
#[path = "../../../src/worker/process/lifecycle.rs"]
pub(super) mod lifecycle;
mod lifecycle_faults;
#[path = "../../../src/worker/pipe/research_result.rs"]
mod research_result;
mod research_terminal;
#[path = "../../../src/worker/pipe/spot_frames.rs"]
mod spot_frames;
#[cfg(target_os = "linux")]
mod spot_rejection;
#[cfg(target_os = "linux")]
pub(super) use spot_rejection::Rejection;
mod spot_terminal;
mod spot_vector;
#[path = "../../../src/worker/process/terminal.rs"]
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

include!("../../issue/test_supervision_launch_failure.rs");

include!("../../issue/test_supervision_success_exit.rs");

include!("../../issue/test_supervision_rejection_exit.rs");

include!("../../issue/test_supervision_launch_interrupt.rs");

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

include!("../../issue/test_worker_process_lifecycle.rs");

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

include!("../../issue/test_storage_takeover_survives_control_pressure.rs");

#[cfg(target_os = "linux")]
async fn renew_both_slots() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (_first, a) = queue.admit().await;
    let a_id = a["run_id"].as_str().unwrap();
    let (_second, b) = queue.admit_next(&[(JOB, a_id, "QUEUED")]).await;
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
    let renewed = heartbeat(&queue, &other.attempt).await;
    assert!(renewed > previous[1] && renewed > original_deadline);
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
    let committed = [(JOB, a_id, "CANCELLED"), (JOB, b_id, "COMPLETED")];
    queue.verify_all(&committed).await;
    assert_eq!(
        queue.attempts(a_id, &["CANCELLED"]).await[0].0,
        first.attempt
    );
    let winner = queue.attempts(b_id, &["SUCCEEDED"]).await;
    assert_eq!(winner[0].0, other.attempt);
    queue
        .research_heartbeats(b_id, &winner, &[("SUCCEEDED", 4)])
        .await;
    let recovery = Worker::start(&queue, &committed, Fault::None).await;
    assert!(
        !recovery
            .finish(true)
            .await
            .iter()
            .any(|e| e["event"] == "claimed")
    );
    queue.verify_all(&committed).await;
    queue.unpublished(&a).await;
    let published = events.iter().find(|e| e["event"] == "published").unwrap();
    super::attempt::assert_published(JOB, &b, &other.attempt, published).await;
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

include!("../../issue/test_storage_takeover_verifies_child_exit.rs");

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

include!("../../issue/test_supervision_late_worker.rs");
