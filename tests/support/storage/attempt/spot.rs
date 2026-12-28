//! 同一个正式 READY 预约只消费一次。重算使用既有 Run，逐次比对真实控制行。

use super::super::{
    backtest_preparation::{
        cancel_manual, confirm_manual, ready_below_notional, ready_completion, ready_manual,
    },
    control::Worker,
    runtime_generation::diagnostic_jobs,
    supervision::Rejection,
};
use super::{Fault, Queue, WAIT, required};
use base64::{Engine, engine::general_purpose::STANDARD};
use onlyalpha_json::{Value, encode_record, json};
use rustix::process::Signal;
use std::{fs::OpenOptions, io::Write};
use tokio::{io::AsyncWriteExt, time::timeout};

const JOB: &str = "BACKTEST";
const DAY_TRACE: &str = "7ad8eede5aa73fcd7b14064558a3be8f10ed335e85ad9fe9eba053ccc5434478";
const WINDOW_TRACE: &str = "44e46f8a83e3dd567448fbc7e0194c0664903983bebf9847de728714f61d4c64";
const DIAGNOSTIC: u64 = 65_536;

fn completion_error(maximum: u64) -> Value {
    json!({"category":"RESOURCE_LIMIT","stage":"ENCODE","resource":"COMPLETION","unit":"BYTES",
        "maximum":maximum,"measurement":"LOWER_BOUND","required":maximum+1})
}

pub(crate) async fn admit(queue: &Queue) -> Value {
    let (req, ready) = ready_manual().await;
    confirm(queue, &req, &ready).await
}

async fn confirm(queue: &Queue, req: &Value, ready: &Value) -> Value {
    queue.verify_all(&[]).await;
    let receipt = confirm_manual(req, ready).await;
    super::admitted(JOB, &receipt);
    queue
        .verify_all(&[(JOB, receipt["run_id"].as_str().unwrap(), "QUEUED")])
        .await;
    receipt
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Case {
    Deterministic,
    PreviousAttempt,
    Contradiction,
    Limit,
    Mismatch,
}

fn assert_failure_events(events: &[Value], committed: bool) {
    for name in [
        "claimed",
        "child_started",
        "dispatched",
        "stopped",
        "attempt_failed",
    ] {
        assert_eq!(
            events.iter().filter(|event| event["event"] == name).count(),
            usize::from(committed || name != "attempt_failed"),
            "{name}"
        );
    }
    assert!(events.iter().all(|event| {
        event["event"] != "candidate_verified"
            && event["event"] != "published"
            && event["event"] != "cancelled"
            && event.get("economic_trace_v1_sha256").is_none()
            && event.get("content_sha256").is_none()
    }));
}

async fn previous(queue: &mut Queue, receipt: &Value) -> (Value, Rejection) {
    let run = receipt["run_id"].as_str().unwrap();
    let mut worker = Worker::start(queue, &[(JOB, run, "QUEUED")], Fault::HoldSpotFailure).await;
    let child = worker.dispatch_frozen(queue, run).await;
    let reply = Rejection::capture(&worker, &child, false).await;
    // 先证实父端对原请求复算成立，再撤销写会话。原事务不会收到 COMMIT。
    let hold = worker.hold_rejection(&child).await;
    worker.disconnect().await;
    drop(hold);
    super::renewal::revoked(queue, worker.writer_pid()).await;
    let events = worker.finish(false).await;
    assert_failure_events(&events, false);
    let stopped = events
        .into_iter()
        .find(|event| event["event"] == "stopped")
        .unwrap();
    child.assert_reaped(&stopped);
    assert_eq!(stopped["exit_code"], 1);
    assert!(stopped["elapsed_ms"].as_u64().unwrap() < 120_000);
    queue.writer(0).await;
    queue.verify_all(&[(JOB, run, "RUNNING")]).await;
    attempts(queue, run, &[(&stopped, "ACTIVE")]).await;
    queue.unpublished_job(JOB, receipt).await;
    queue.expiry(JOB, &child.attempt).await;
    (stopped, reply)
}

pub(super) async fn failure(case: Case) {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (req, ready) = match case {
        Case::Limit | Case::Mismatch => {
            let jobs = diagnostic_jobs("completion");
            let index = usize::from(case == Case::Mismatch);
            assert!(!queue.consumed(&jobs[index]).await, "预分配命令已使用");
            ready_completion(Some((&queue, &jobs[index], &jobs[1 - index]))).await
        }
        _ => ready_below_notional().await,
    };
    let receipt = confirm(&queue, &req, &ready).await;
    let run = receipt["run_id"].as_str().unwrap();
    let prior = if case == Case::PreviousAttempt {
        Some(previous(&mut queue, &receipt).await)
    } else {
        None
    };
    let state = if prior.is_some() { "RUNNING" } else { "QUEUED" };
    let mut worker =
        Worker::start(&queue, &[(JOB, run, state)], Fault::DispatchAndSpotFailure).await;
    let parent = worker.process.0.id();
    let child = worker.dispatch_frozen(&queue, run).await;
    let reply = match case {
        Case::Limit | Case::Mismatch => {
            Rejection::capture_expected(
                &worker,
                &child,
                completion_error(DIAGNOSTIC),
                (case == Case::Mismatch).then(|| completion_error(DIAGNOSTIC + 1)),
            )
            .await
        }
        _ => Rejection::capture(&worker, &child, case == Case::Contradiction).await,
    };
    let failed = worker.spot_failure(&child).await;
    child.assert_reaped(&failed);
    assert_eq!(failed["exit_code"], 1);
    let (stage, code, detail) = if matches!(case, Case::Contradiction | Case::Mismatch) {
        (
            "Protocol",
            "WORKER_PROTOCOL_REJECTED",
            "计算结果或传输协议不符合冻结要求",
        )
    } else {
        (
            "Execution",
            "BACKTEST_EXECUTION_REJECTED",
            "回测执行未通过确定性校验",
        )
    };
    assert_eq!(failed["stage"], stage);
    assert!(failed["elapsed_ms"].as_u64().unwrap() < 120_000);
    let events = worker.finish(false).await;
    assert_failure_events(&events, true);
    if matches!(case, Case::Limit | Case::Mismatch) {
        // 身份取自独立查回的受理、准备及原 Attempt。可与实际派发头的 scope 和 input 分项核对。
        let producer = &ready["outputs"]["producer"];
        assert_eq!(producer["run"], run);
        assert_eq!(producer["generation"], failed["generation"]);
        writeln!(std::io::stderr().lock(),
            "SPOT_COMPLETION_REQUEST parent={parent} child={} run={run} attempt={} number={} worker={} generation={} binding={} input_sha256={}",
            failed["pid"].as_u64().unwrap(),
            child.attempt, failed["attempt_number"].as_i64().unwrap(), failed["worker_id"].as_str().unwrap(),
            failed["generation"].as_str().unwrap(), receipt["binding_fingerprint"].as_str().unwrap(),
            producer["input_fingerprint"].as_str().unwrap()).expect("未留存原预约和执行请求身份");
        reply.assert_completion_counterexamples(&completion_error(DIAGNOSTIC));
    }
    let mut history = Vec::new();
    if let Some((stopped, old)) = &prior {
        assert_ne!(stopped["attempt_id"], child.attempt);
        assert!(stopped["fencing_token"].as_i64().unwrap() < child.fence);
        reply.reject_previous(old);
        history.push((stopped, "EXPIRED"));
    }
    history.push((&failed, "FAILED"));
    let terminal = [(JOB, run, "FAILED")];
    let before = queue.controls(&terminal).await;
    for restart in [false, true] {
        if restart {
            let events = Worker::start(&queue, &terminal, Fault::None)
                .await
                .finish(true)
                .await;
            assert!(events.iter().all(|e| e.get("attempt_id").is_none()));
            assert_eq!(queue.controls(&terminal).await, before);
        }
        let _stage = crate::Stage::start("failure_readback");
        attempts(&queue, run, &history).await;
        let row = queue.client.query_one(
            "SELECT r.state='FAILED' AND r.failure_phase='EXECUTION'
                AND r.failure_code=$3 AND r.failure_detail=$4
                AND r.finished_at IS NOT NULL AND r.last_attempt_number=a.attempt_number
                AND r.evidence_fingerprint IS NULL AND r.result_fingerprint IS NULL
                AND r.determinism_fingerprint IS NULL
                AND a.state='FAILED' AND a.failure_code=r.failure_code AND a.failure_detail=r.failure_detail
                AND a.finished_at>=a.last_heartbeat_at AND a.finished_at<a.lease_expires_at
                AND a.lease_expires_at=a.last_heartbeat_at+interval '120 seconds'
             FROM public.backtest_run r JOIN public.backtest_run_attempt a USING(run_id)
             WHERE r.run_id=$1::text::uuid AND a.attempt_id=$2::text::uuid",
            &[&run, &child.attempt, &code, &detail],
        ).await.unwrap();
        assert!(row.get::<_, bool>(0));
        queue.unpublished_job(JOB, &receipt).await;
    }
    queue.close().await;
}

pub(crate) async fn attempts(queue: &Queue, run: &str, expected: &[(&Value, &str)]) {
    let rows=queue.client.query(
        "SELECT a.attempt_id::text, a.worker_instance_id::text, a.attempt_number,
                a.fencing_token, a.state, r.last_attempt_number,
                (a.attempt_number=1 OR lag(a.finished_at) OVER (ORDER BY a.attempt_number)<=a.claimed_at) AND
                a.last_heartbeat_at>=a.claimed_at AND a.lease_expires_at=a.last_heartbeat_at+interval '120 seconds' AND
                CASE WHEN a.state='ACTIVE' THEN a.finished_at IS NULL AND a.lease_expires_at>clock_timestamp()
                     WHEN a.state='EXPIRED' THEN a.finished_at>=a.lease_expires_at AND a.failure_code='LEASE_EXPIRED'
                          AND a.failure_detail='租约已过期'
                     WHEN a.state IN ('FAILED','CANCELLED') THEN a.finished_at>=a.last_heartbeat_at
                          AND a.finished_at<a.lease_expires_at
                     WHEN a.state='SUCCEEDED' THEN a.finished_at>=a.last_heartbeat_at
                          AND a.finished_at<a.lease_expires_at AND a.failure_code IS NULL AND a.failure_detail IS NULL
                     ELSE false END
         FROM public.backtest_run_attempt a JOIN public.backtest_run r USING(run_id)
         WHERE a.run_id=$1::text::uuid ORDER BY a.attempt_number",
         &[&run]).await.unwrap();
    assert_eq!(rows.len(), expected.len());
    let mut previous = 0_i64;
    for (index, (row, &(event, state))) in rows.iter().zip(expected).enumerate() {
        let fence: i64 = row.get(3);
        assert!(fence > previous);
        previous = fence;
        assert_eq!(event["kind"], JOB);
        assert_eq!(
            event["generation"],
            required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
        );
        assert_eq!(event["run_id"], run);
        assert_eq!(event["attempt_id"], row.get::<_, &str>(0));
        assert_eq!(event["worker_id"], row.get::<_, &str>(1));
        assert_eq!(row.get::<_, i32>(2) as usize, index + 1);
        assert_eq!(event["attempt_number"], row.get::<_, i32>(2));
        assert_eq!(event["fencing_token"], fence);
        assert_eq!(row.get::<_, &str>(4), state);
        assert_eq!(row.get::<_, i32>(5) as usize, expected.len());
        assert!(row.get::<_, bool>(6));
        for &(earlier, _) in &expected[..index] {
            assert_ne!(event["attempt_id"], earlier["attempt_id"]);
            assert_ne!(event["worker_id"], earlier["worker_id"]);
        }
    }
}

fn candidate<'a>(events: &'a [Value], trace: &str) -> &'a Value {
    let mut result = None;
    for name in [
        "claimed",
        "child_started",
        "dispatched",
        "stopped",
        "candidate_verified",
    ] {
        let mut matches = events.iter().filter(|e| e["event"] == name);
        let entry = matches.next().unwrap();
        assert!(matches.next().is_none());
        result = Some(entry);
    }
    let result = result.unwrap();
    assert_eq!(result["exit_code"], 0);
    assert!(result["elapsed_ms"].as_u64().unwrap() < 120_000);
    assert_eq!(result["reaped"], true);
    assert!(result["body_bytes"].as_u64().unwrap() > 0);
    assert_eq!(result["economic_trace_v1_sha256"], trace);
    for key in [
        "content_sha256",
        "economic_sha256",
        "economic_trace_v1_sha256",
    ] {
        let digest = result[key].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert!(
            digest
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        );
    }
    result
}

// 提交前断连后，Worker 退出不证明 PostgreSQL 已回滚。保留转发端，
// 等原写会话消失且单写锁释放，随后仍须用 NOWAIT 核实原 Run。
async fn interrupted_publication(queue: &Queue, mut worker: Worker) -> Vec<Value> {
    worker.event("publication_unknown").await;
    super::renewal::revoked(queue, worker.writer_pid()).await;
    worker.finish(false).await
}

async fn first_candidate(queue: &mut Queue, receipt: &Value, trace: &str, fault: Fault) -> Value {
    let run = receipt["run_id"].as_str().unwrap();
    assert!(matches!(fault, Fault::None | Fault::BeforePublish));
    let mut first = Worker::start(queue, &[(JOB, run, "QUEUED")], fault).await;
    let claim = first.event("claimed").await;
    let started = first.event("child_started").await;
    let original_child = first.identify(queue, run, &claim, &started).await;
    first.spot_dispatched(&original_child).await;
    assert!(first.spot_handoff(&original_child).await.is_none());
    let first = if fault == Fault::BeforePublish {
        interrupted_publication(queue, first).await
    } else {
        first.finish(true).await
    };
    let original = candidate(&first, trace);
    original_child.assert_reaped(original);
    if fault == Fault::None {
        queue.writer(0).await;
        queue.verify_all(&[(JOB, run, "COMPLETED")]).await;
        attempts(queue, run, &[(original, "SUCCEEDED")]).await;
        let event = publication(&first);
        original_child.check(event);
        super::assert_published(JOB, receipt, &original_child.attempt, event).await;
    } else {
        attempts(queue, run, &[(original, "ACTIVE")]).await;
        queue.unpublished_job(JOB, receipt).await;
    }
    original.clone()
}

fn publication(events: &[Value]) -> &Value {
    let mut published = events.iter().filter(|e| e["event"] == "published");
    let event = published.next().expect("缺少正式回测发布回执");
    assert!(published.next().is_none());
    event
}

fn assert_same_computation(original: &Value, recomputed: &Value) {
    for key in [
        "economic_sha256",
        "economic_trace_v1_sha256",
        "content_sha256",
        "body_bytes",
    ] {
        assert_eq!(original[key], recomputed[key]);
    }
}

pub(super) async fn budget_control() {
    diagnostic_jobs("spot");
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (req, ready) = ready_completion(None).await;
    let receipt = confirm(&queue, &req, &ready).await;
    let run = receipt["run_id"].as_str().unwrap();
    let original = first_candidate(&mut queue, &receipt, WINDOW_TRACE, Fault::BeforePublish).await;
    assert_eq!(original["attempt_number"], 1);
    assert_eq!(original["fencing_token"], 1);
    let bytes = original["body_bytes"].as_u64().unwrap();
    let candidate = encode_record(&original, 2047).expect("候选控制帧无法规范编码");
    let child_lifetime = original["elapsed_ms"]
        .as_u64()
        .expect("候选控制帧缺少子进程生命周期")
        .checked_mul(1_000)
        .expect("候选子进程生命周期溢出");
    writeln!(std::io::stderr().lock(),
        "SPOT_COMPLETION_CONTROL run={run} attempt={} child={} worker={} generation={} number={} fence={} exit_code={} signal={} reaped={} child_lifetime={child_lifetime} bytes={bytes} content_sha256={} economic_sha256={} economic_trace_v1_sha256={} candidate_b64={}",
        original["attempt_id"].as_str().unwrap(),
        original["pid"].as_u64().unwrap(),
        original["worker_id"].as_str().unwrap(),
        original["generation"].as_str().unwrap(),
        original["attempt_number"].as_i64().unwrap(),
        original["fencing_token"].as_i64().unwrap(),
        original["exit_code"].as_i64().unwrap(),
        original["signal"],
        original["reaped"].as_bool().unwrap(),
        original["content_sha256"].as_str().unwrap(),
        original["economic_sha256"].as_str().unwrap(),
        original["economic_trace_v1_sha256"].as_str().unwrap(),
        STANDARD.encode(candidate))
        .expect("未留存 12 根现货对照正文实长和摘要");
    assert!(
        bytes > DIAGNOSTIC,
        "现货对照正文 {bytes} 字节未触发诊断预算"
    );
    cancel_candidate(&mut queue, &receipt, &original).await;
    queue.close().await;
}

async fn cancel_candidate(queue: &mut Queue, receipt: &Value, original: &Value) {
    let run = receipt["run_id"].as_str().unwrap();
    cancel_manual(receipt).await;
    let cancelling = [(JOB, run, "CANCEL_REQUESTED")];
    queue.verify_all(&cancelling).await;
    queue
        .expiry(JOB, original["attempt_id"].as_str().unwrap())
        .await;
    let events = Worker::start(queue, &cancelling, Fault::None)
        .await
        .finish(true)
        .await;
    assert!(events.iter().all(|e| e.get("attempt_id").is_none()));
    assert!(super::only_idle(
        &events,
        original["generation"].as_str().unwrap()
    ));
    queue.verify_all(&[(JOB, run, "CANCELLED")]).await;
    attempts(queue, run, &[(original, "EXPIRED")]).await;
    queue.unpublished_job(JOB, receipt).await;
}

/// 每条来源只处理一次原预约，原写进程退出后，重新读取正式发布及全部成员。
pub(crate) async fn execute_original(queue: &mut Queue, receipt: &Value) -> Value {
    let run = receipt["run_id"].as_str().unwrap();
    assert_eq!(
        run,
        super::derived_run(JOB, receipt["command_id"].as_str().unwrap())
    );
    queue.verify_all(&[(JOB, run, "QUEUED")]).await;
    let candidate = first_candidate(queue, receipt, DAY_TRACE, Fault::None).await;
    assert_eq!(candidate["attempt_number"], 1);
    assert_eq!(candidate["fencing_token"], 1);
    queue.writer(0).await;

    // 在同一独占会话下只追加刚核过的终态，前几笔的回执和 Attempt 历史必须原样保留。
    let mut history = Queue::history(&queue.client, &[]).await;
    let id = (JOB.to_owned(), run.to_owned());
    let row = history.remove(&id).unwrap();
    assert_eq!(history, queue.baseline);
    assert_eq!(row.0, "COMPLETED");
    assert_eq!(row.3, receipt["command_id"].as_str().unwrap());
    assert!(queue.baseline.insert(id, row).is_none());
    candidate
}

pub(super) async fn recover_and_publish() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let receipt = admit(&queue).await;
    let run = receipt["run_id"].as_str().unwrap();
    // 代理已见真实 INSERT，发布 COMMIT 尚未转发。原宿主报告未知并退出。
    let original = first_candidate(&mut queue, &receipt, DAY_TRACE, Fault::BeforePublish).await;
    queue.writer(0).await;
    super::renewal::spot_ownership(&mut queue, &original).await;
    queue
        .expiry(JOB, original["attempt_id"].as_str().unwrap())
        .await;
    super::renewal::reject_expired_spot(&mut queue, &original).await;

    let mut fresh = Worker::start(&queue, &[(JOB, run, "RUNNING")], Fault::Dispatch).await;
    let child = fresh.dispatch_frozen(&queue, run).await;
    let claimed = fresh
        .events
        .iter()
        .find(|e| e["event"] == "claimed")
        .unwrap();
    child.check(claimed);
    attempts(&queue, run, &[(&original, "EXPIRED"), (claimed, "ACTIVE")]).await;
    super::renewal::check_spot_takeover(&mut queue, &original, claimed).await;
    queue.unpublished_job(JOB, &receipt).await;
    child.signal(Signal::CONT);
    assert!(fresh.spot_handoff(&child).await.is_none());
    let events = fresh.finish(true).await;
    let recomputed = candidate(&events, DAY_TRACE);
    child.assert_reaped(recomputed);
    assert_same_computation(&original, recomputed);
    let published = publication(&events);
    child.check(published);

    let terminal = [(JOB, run, "COMPLETED")];
    queue.writer(0).await;
    attempts(
        &queue,
        run,
        &[(&original, "EXPIRED"), (recomputed, "SUCCEEDED")],
    )
    .await;
    let before = queue.controls(&terminal).await;
    assert_eq!(before[0].0, 3);
    // 按原 Run 查全部发布，不能过滤掉旧 Attempt 的异常记录。
    let tx = queue.client.transaction().await.unwrap();
    tx.batch_execute("SET LOCAL ROLE onlyalpha_job_reader")
        .await
        .unwrap();
    let winner = tx
        .query_one(
            "SELECT p.attempt_id::text, p.worker_id::text, p.attempt_number, p.fence,
                p.binding_fingerprint, p.publication_fingerprint,
                (SELECT count(*) FROM public.job_result_member m
                 WHERE m.job_kind=p.job_kind AND m.run_id=p.run_id)
         FROM public.job_publication p WHERE p.job_kind=$1 AND p.run_id=$2::text::uuid",
            &[&JOB, &run],
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(child.attempt, winner.get::<_, &str>(0));
    assert_eq!(published["worker_id"], winner.get::<_, &str>(1));
    assert_eq!(winner.get::<_, i32>(2), 2);
    assert_eq!(winner.get::<_, i64>(3), child.fence);
    assert_eq!(receipt["binding_fingerprint"], winner.get::<_, &str>(4));
    assert_eq!(
        published["publication_fingerprint"],
        winner.get::<_, &str>(5)
    );
    assert_eq!(winner.get::<_, i64>(6), 4);
    let restarted = Worker::start(&queue, &terminal, Fault::None)
        .await
        .finish(true)
        .await;
    assert!(super::only_idle(
        &restarted,
        published["generation"].as_str().unwrap()
    ));
    queue.writer(0).await;
    assert_eq!(queue.controls(&terminal).await, before);
    super::assert_published(JOB, &receipt, &child.attempt, published).await;
    queue.close().await;
}

pub(super) async fn replay() {
    let _stage = super::super::Stage::start("replay");
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let receipt = admit(&queue).await;
    let run = receipt["run_id"].as_str().unwrap();
    let running = [(JOB, run, "RUNNING")];
    let original = &first_candidate(&mut queue, &receipt, DAY_TRACE, Fault::BeforePublish).await;
    queue
        .reject_orphan_success(JOB, run, original["attempt_id"].as_str().unwrap())
        .await;
    super::renewal::spot_ownership(&mut queue, original).await;
    queue
        .expiry(JOB, original["attempt_id"].as_str().unwrap())
        .await;

    // 第二次计算正常退出，提交交接检查前丢失原连接。即使迟到结果已完整也不能交接。
    let mut old = Worker::start(&queue, &running, Fault::DispatchAndHandoff).await;
    let stale = old.dispatch_frozen(&queue, run).await;
    stale.signal(Signal::CONT);
    let handoff = old.spot_handoff(&stale).await.unwrap();
    let stopped = old
        .events
        .iter()
        .find(|e| e["event"] == "stopped")
        .unwrap()
        .clone();
    stale.assert_reaped(&stopped);
    assert_eq!(stopped["exit_code"], 0);
    assert!(stopped["elapsed_ms"].as_u64().unwrap() < 120_000);
    old.signal(Signal::STOP);
    old.disconnect().await;
    drop(handoff);
    super::renewal::revoked(&queue, old.writer_pid()).await;
    attempts(&queue, run, &[(original, "EXPIRED"), (&stopped, "ACTIVE")]).await;
    queue.expiry(JOB, &stale.attempt).await;

    let mut fresh = Worker::start(&queue, &running, Fault::DispatchBeforePublish).await;
    let child = fresh.dispatch_frozen(&queue, run).await;
    assert!(child.fence > stale.fence);
    let owned = queue.controls(&running).await;
    old.signal(Signal::CONT);
    let late = old.finish(false).await;
    assert!(
        late.iter()
            .all(|event| event.get("economic_trace_v1_sha256").is_none())
    );
    assert!(!late.iter().any(|e| matches!(
        e["event"].as_str(),
        Some("candidate_verified" | "published" | "attempt_failed" | "cancelled")
    )));
    assert_eq!(owned, queue.controls(&running).await);
    assert_eq!(queue.writer_sessions().await, [fresh.writer_pid()]);
    queue.unpublished_job(JOB, &receipt).await;
    child.signal(Signal::CONT);
    assert!(fresh.spot_handoff(&child).await.is_none());
    let events = interrupted_publication(&queue, fresh).await;
    let recomputed = candidate(&events, DAY_TRACE);
    child.assert_reaped(recomputed);
    attempts(
        &queue,
        run,
        &[
            (original, "EXPIRED"),
            (&stopped, "EXPIRED"),
            (recomputed, "ACTIVE"),
        ],
    )
    .await;
    assert_same_computation(original, recomputed);
    queue.unpublished_job(JOB, &receipt).await;
    cancel_manual(&receipt).await;
    queue.expiry(JOB, &child.attempt).await;
    let recovery = Worker::start(&queue, &[(JOB, run, "CANCEL_REQUESTED")], Fault::None)
        .await
        .finish(true)
        .await;
    assert!(!recovery.iter().any(|e| e["event"] == "claimed"));
    queue.verify_all(&[(JOB, run, "CANCELLED")]).await;
    attempts(
        &queue,
        run,
        &[
            (original, "EXPIRED"),
            (&stopped, "EXPIRED"),
            (recomputed, "EXPIRED"),
        ],
    )
    .await;
    queue.unpublished_job(JOB, &receipt).await;
    observe_cancelled(&mut queue, &receipt, &child.attempt).await;
    queue.close().await;
}

async fn observe_cancelled(queue: &mut Queue, receipt: &Value, attempt: &str) {
    let run = receipt["run_id"].as_str().unwrap();
    let status = json!({"kind":JOB, "run_id":run});
    let member = json!({
        "kind":JOB, "run_id":run, "publication_fingerprint":"0".repeat(64), "key":"close_curve",
    });
    // 只有队列全部终结且原写会话退出后，才可启动下一宿主。核对本例及历史作业的回执和尝试。
    queue.writer(0).await;
    let before = Queue::history(&queue.client, &[]).await;
    let row = &before[&(JOB.to_owned(), run.to_owned())];
    assert_eq!(row.0, "CANCELLED");
    assert_eq!(row.1, 5);
    assert_eq!(row.3, receipt["command_id"].as_str().unwrap());
    let binary = super::binary("A");
    let mut owner = super::Operator::serve(&binary, "onlyalpha-storage-operator", false).await;
    assert_eq!(
        owner.call("read_run", &status).await.unwrap(),
        json!({
            "kind":JOB, "run_id":run, "revision":5, "state":"CANCELLED",
            "cancel_requested":true, "terminal":true, "attempt_id":attempt,
            "attempt_number":3, "attempt_state":"EXPIRED", "publication_fingerprint":null,
        })
    );
    assert_eq!(
        owner.call("read_member", &member).await.unwrap_err(),
        json!({"code":"MISSING_EVIDENCE"})
    );
    owner.close().await;
    queue.writer(0).await;
    assert_eq!(Queue::history(&queue.client, &[]).await, before);

    let mut other = super::Operator::serve(&binary, "unrelated-operator", false).await;
    for (op, body) in [("read_run", &status), ("read_member", &member)] {
        assert_eq!(
            other.call(op, body).await.unwrap_err(),
            json!({"code":"DENIED"})
        );
    }
    other.close().await;
    queue.writer(0).await;
    assert_eq!(Queue::history(&queue.client, &[]).await, before);
    queue.unpublished_job(JOB, receipt).await;
}

pub(super) async fn cancel_active() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let receipt = admit(&queue).await;
    let run = receipt["run_id"].as_str().unwrap();
    let (_fixture, other) = queue.admit_next(&[(JOB, run, "QUEUED")]).await;
    let research = other["run_id"].as_str().unwrap();
    let mut worker = Worker::start(
        &queue,
        &[(JOB, run, "QUEUED"), ("RESEARCH", research, "QUEUED")],
        Fault::Dispatch,
    )
    .await;
    let child = worker.dispatch_frozen(&queue, run).await;
    let finished = worker.dispatch_frozen(&queue, research).await;
    // 仅对本例已核实的第二个计算进程保留一个写端。它的原始成功帧可被读取，
    // 但在 EOF 到达前验证不能完成，更不能据退出码 0 交接或回收槽位。
    let mut tail = OpenOptions::new()
        .write(true)
        .open(format!("/proc/{}/fd/1", finished.pid))
        .unwrap();
    finished.signal(Signal::CONT);
    let (mut stopped, mut first, mut second) = (false, false, false);
    while !(stopped && first && second) {
        let event = worker.frame().await;
        match event["event"].as_str() {
            Some("stopped") => {
                finished.assert_reaped(&event);
                assert_eq!(event["exit_code"], 0);
                stopped = true;
            }
            Some("renewed") if event["attempt_id"] == child.attempt => first = true,
            Some("renewed") if event["attempt_id"] == finished.attempt => second = true,
            _ => panic!("计算输入完成后 EOF 未到达，出现意外业务交接"),
        }
    }
    assert!(
        worker
            .events
            .iter()
            .all(|e| e["event"] != "candidate_verified")
    );
    queue
        .verify_all(&[(JOB, run, "RUNNING"), ("RESEARCH", research, "RUNNING")])
        .await;
    let mut request=encode_record(&json!({"request_id":"spot","op":"cancel_backtest","body":{"command_id":receipt["command_id"]}}),1023).unwrap();
    request.push(b'\n');
    timeout(WAIT, worker.input.write_all(&request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        worker.frame().await,
        json!({"request_id":"spot","result":{"command_id":receipt["command_id"],"cancellation_recorded":true}})
    );
    // 末帧之后必须是 EOF。追加第二个终止帧，原进程仍保留真实退出证据。
    let extra = encode_record(&json!({"end":true}), 1023).unwrap();
    let mut frame = (extra.len() as u32).to_be_bytes().to_vec();
    frame.extend(extra);
    tail.write_all(&frame).unwrap();
    drop(tail);
    let events = worker.finish(false).await;
    let cancelled = events.iter().find(|e| e["event"] == "cancelled").unwrap();
    child.assert_reaped(cancelled);
    assert_eq!(cancelled["signal"], Signal::KILL.as_raw());
    let rejected = events
        .iter()
        .find(|e| e["event"] == "attempt_failed")
        .unwrap();
    finished.assert_reaped(rejected);
    assert_eq!(rejected["stage"], "Protocol");
    assert_eq!(rejected["exit_code"], 0);
    assert!(!events.iter().any(|e| e["event"] == "candidate_verified"));
    queue
        .verify_all(&[(JOB, run, "CANCELLED"), ("RESEARCH", research, "FAILED")])
        .await;
    attempts(&queue, run, &[(cancelled, "CANCELLED")]).await;
    assert_eq!(
        queue.attempts(research, &["FAILED"]).await[0].0,
        finished.attempt
    );
    queue.unpublished(&other).await;
    queue.unpublished_job(JOB, &receipt).await;
    queue.close().await;
}
