//! 仅首个真实派发受测试屏障控制。后续三个作业完全由同一宿主调度。
use super::{Fault, Queue, WAIT, Worker, cancel, frame};
use crate::{
    control::{FrozenChild, all_stopped},
    required,
    runtime_generation::diagnostic_jobs,
    sha256,
};
use onlyalpha::research_dataset::{DatasetInput, observe_dataset};
use onlyalpha_calculation::factor_expr::FactorExpr;
use onlyalpha_domain::{base::OnlyDomainModel, time::OnlyTimestamp};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use onlyalpha_runtime::{
    OnlyAlphaRuntime, ResearchPanel,
    research::time_series::{Sampling, Study},
};
use std::collections::{BTreeMap, VecDeque};
use tokio::time::{Instant, timeout, timeout_at};

const KIND: &str = "RESEARCH";

// 在宿主启动前就按各自授权、冻结输入和原始行情算出预期成员，避免占用 D 的暂停时间。
async fn candidate(queue: &Queue, mut request: Value, receipt: &Value) -> (String, usize) {
    const LIMIT: usize = 8 * 1024 * 1024;
    let run = receipt["run_id"].as_str().unwrap();
    let command = receipt["command_id"].as_str().unwrap();
    let row = queue
        .client
        .query_one(
            "SELECT a.payload,a.fingerprint,r.specification_payload
         FROM public.research_factor_study_authorization a JOIN public.research_run r USING(run_id)
         WHERE a.run_id=$1::text::uuid AND a.command_id=$2::text::uuid
         AND r.state='QUEUED' AND r.revision=0 AND r.specification_fingerprint=$3",
            &[
                &run,
                &command,
                &receipt["specification_fingerprint"].as_str().unwrap(),
            ],
        )
        .await
        .unwrap();
    let bytes = row.get::<_, &str>(0).as_bytes();
    assert_eq!(sha256(bytes), row.get::<_, &str>(1));
    let auth = parse_record(bytes, LIMIT).unwrap();
    assert_eq!(encode_record(&auth, LIMIT).unwrap(), bytes);
    for key in [
        "run_id",
        "command_id",
        "command_fingerprint",
        "specification_fingerprint",
        "accepted_at",
    ] {
        assert_eq!(auth[key], receipt[key]);
    }
    assert_eq!(auth["actor_id"], "onlyalpha-storage-operator");
    assert_eq!(
        auth["semantic_store_id"],
        required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")
    );
    let original = request
        .as_object_mut()
        .unwrap()
        .remove("command_id")
        .unwrap();
    assert_eq!(original, command);
    request["research_command_id"] = original;
    assert_eq!(auth["request"], request);
    let frozen = &auth["prepared_inputs"];
    let spec = &frozen["specification"];
    let encoded = encode_record(spec, LIMIT).unwrap();
    assert_eq!(encoded, row.get::<_, &str>(2).as_bytes());
    assert_eq!(receipt["specification_fingerprint"], sha256(&encoded));
    assert_eq!(
        receipt["binding_fingerprint"],
        sha256(&encode_record(&frozen["frozen_binding"], LIMIT).unwrap())
    );
    assert_eq!(
        spec["runtime_generation_fingerprint"],
        request["runtime_generation_fingerprint"]
    );
    assert_eq!(
        spec["revision"]["revision_fingerprint"],
        auth["factor_revision_fingerprint"]
    );
    assert_eq!(request["parameters"], json!({}));
    assert_eq!(request["forecast_bars"], 1);
    assert_eq!(frozen["warmup_rows"], 2);
    let start = request["observations_start_ns"].as_i64().unwrap();
    let end = request["observations_end_ns"].as_i64().unwrap();
    let source = crate::research_novelty::single_source(&request);
    let dataset = observe_dataset(
        frozen["materialization_id"].as_str().unwrap(),
        DatasetInput {
            scope: &source["source_scope"],
            source_revision_fingerprint: source["source_revision_fingerprint"].as_str().unwrap(),
            observations_start_ns: start,
            observations_end_ns: end,
            warmup_rows: 2,
            forecast_bars: 1,
        },
    )
    .await
    .unwrap();
    assert_eq!(dataset.manifest(), &frozen["dataset_manifest"]);
    assert_eq!(dataset.lineage(), &frozen["dataset_lineage"]);
    assert_eq!(
        spec["dataset_snapshot_fingerprint"],
        dataset.snapshot_fingerprint()
    );
    assert_eq!(dataset.bars().len(), 12);
    let instrument = dataset.bars()[0].instrument_id();
    assert_eq!(instrument.to_string(), "BTCUSDT.BINANCE");
    let mut times = Vec::new();
    let mut close = Vec::new();
    for bar in dataset.bars() {
        assert_eq!(bar.instrument_id(), instrument);
        let at = i64::try_from(bar.bar_end().timestamp().total_nanoseconds()).unwrap();
        times.push(OnlyTimestamp::from_unix_nanos(at.into()));
        close.push(Some(
            bar.to_record()["close"]["value"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
        ));
    }
    let panel = ResearchPanel::new(
        dataset.snapshot_fingerprint(),
        vec![(
            instrument.clone(),
            times,
            BTreeMap::from([("close".into(), close)]),
        )],
        2,
    )
    .unwrap();
    let factor = FactorExpr::compile("Mean($close, 3)").unwrap();
    assert_eq!(spec["candidate"]["expression"], factor.canonical());
    assert_eq!(spec["candidate"]["graph_fingerprint"], factor.fingerprint());
    let study = Study::new(
        start,
        end,
        60_000_000_000,
        1,
        Sampling {
            expected_block_length: 5,
            replicates: 4096,
            confidence_bps: 9500,
            seed: [0xa4; 32],
        },
    )
    .unwrap();
    assert_eq!(spec["study"], study.to_record());
    let result = OnlyAlphaRuntime::new()
        .unwrap()
        .run_time_series(
            &panel,
            &factor,
            spec["revision"]["revision_fingerprint"].as_str().unwrap(),
            &study,
        )
        .unwrap();
    let members = encode_record(&result.into_members(), frame::OUTPUT).unwrap();
    (sha256(&members), members.len())
}

async fn lease(queue: &Queue, claim: &Value, published: bool) -> (i64, i64, i64) {
    let row = queue
        .client
        .query_one(
            "SELECT (extract(epoch FROM a.claimed_at)*1000000)::bigint,
                (extract(epoch FROM a.last_heartbeat_at)*1000000)::bigint,
                (extract(epoch FROM a.lease_expires_at)*1000000)::bigint
         FROM public.research_run_attempt a JOIN public.research_run r USING(run_id)
         WHERE a.run_id=$1::text::uuid AND a.attempt_id=$2::text::uuid
           AND a.worker_instance_id=$3::text::uuid AND a.attempt_number::bigint=$4
           AND (CASE WHEN $5 THEN r.state='COMPLETED' AND r.revision=2
                AND r.finished_at>=r.started_at AND r.started_at>=r.queued_at
                AND a.state='SUCCEEDED' AND a.finished_at>=a.last_heartbeat_at AND a.finished_at<a.lease_expires_at
            ELSE r.state='RUNNING' AND r.revision=1 AND r.finished_at IS NULL
                AND a.state='ACTIVE' AND a.finished_at IS NULL AND a.lease_expires_at>clock_timestamp() END)",
            &[
                &claim["run_id"].as_str().unwrap(),
                &claim["attempt_id"].as_str().unwrap(),
                &claim["worker_id"].as_str().unwrap(),
                &claim["fencing_token"].as_i64().unwrap(),
                &published,
            ],
        )
        .await
        .unwrap();
    let observed: (i64, i64, i64) = (row.get(0), row.get(1), row.get(2));
    assert_eq!(observed.2 - observed.1, 120_000_000);
    observed
}

async fn failed_start(queue: &Queue, claim: &Value) -> String {
    let id = claim["attempt_id"].as_str().unwrap();
    let run = claim["run_id"].as_str().unwrap();
    let attempts = queue.attempts(run, &["FAILED"]).await;
    assert_eq!(attempts[0].0, id);
    assert_eq!(claim["worker_id"], attempts[0].1);
    // 与 Queue::controls 的原 Attempt 集合采用相同表示，取消、恢复后仍须逐字段相同。
    queue
        .client
        .query_one(
            "SELECT jsonb_build_array(to_jsonb(a))::text
             FROM public.research_run_attempt a JOIN public.research_run r USING(run_id)
             WHERE a.attempt_id=$1::text::uuid AND a.run_id=$2::text::uuid AND a.state='FAILED'
               AND a.attempt_number=1 AND a.worker_instance_id=$3::text::uuid
               AND r.state='RUNNING' AND r.revision=1 AND r.finished_at IS NULL
               AND a.failure_phase='OPERATIONAL' AND a.failure_code='WORKER_START_FAILED'
               AND a.failure_detail='无法启动计算进程'",
            &[&id, &run, &attempts[0].1],
        )
        .await
        .unwrap()
        .get(0)
}

fn success(child: &FrozenChild, event: &Value) {
    child.assert_reaped(event);
    assert_eq!(event["exit_code"], 0);
    assert!(event["elapsed_ms"].as_u64().unwrap() < 120_000);
}

fn host_event(worker: &Value, name: &str) -> Value {
    let id = crate::CommandId::parse(worker["worker_id"].as_str().unwrap()).unwrap();
    json!({"event":name,"worker_id":id.as_str(),
           "generation":required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")})
}

async fn execute(
    queue: &Queue,
    mut worker: Worker,
    runs: [&str; 4],
    candidates: &BTreeMap<&str, (String, usize)>,
) -> (Value, String, Vec<Value>) {
    let host = worker.events[0].clone();
    assert_eq!(host, host_event(&host, "worker_ready"));
    let first = worker.frame().await;
    assert_eq!(first["event"], "claimed");
    assert_eq!(first["run_id"], runs[0]);
    let deadline = Instant::from_std(worker.launch_resume_by());
    // 认领后立即取基线。每笔握手期续租在下一次屏障前查回，保留原帧供下方按时隙核对。
    let mut last = timeout_at(deadline, lease(queue, &first, false))
        .await
        .expect("未在 D 暂停保护期内查回认领");
    assert_eq!(last.0, last.1);
    let claimed_at = last.0;
    let mut handshake = VecDeque::new();
    let d = timeout_at(deadline, async {
        let started = worker.frame().await;
        assert_eq!(started["event"], "child_started");
        let child = worker.identify(queue, runs[0], &first, &started).await;
        loop {
            if let Some(gate) = worker.launch_gate(&child).await {
                return worker.freeze_at_dispatch(queue, child, gate).await;
            }
            handshake.push_back(lease(queue, &first, false).await);
        }
    })
    .await
    .expect("D 未在原保护期内完成握手、派发与暂停");
    let mut guard = d.resume_guard();
    let paused_at = Instant::now();
    // 暂停期间的每一次读帧和查库都受同一单调时钟保护，异常退出由原 pidfd 恢复。
    let mut claims = vec![first.clone()];
    let mut children: [Option<FrozenChild>; 4] = [None, None, None, None];
    let mut stopped: [Option<Value>; 4] = [None, None, None, None];
    let mut steps = [0usize; 4];
    let mut cursor = 1;
    let mut paused_ms = None;
    let mut failure = None;
    let mut index = 1;
    let mut renewals = 0i64;
    let mut paused_renewals = 0;
    let mut before_failure = false;
    let mut after_failure = false;
    while steps != [6, 6, 2, 6] {
        // 释放 D 后，原监督者仍独立约束 120 秒，候选交接可落在后续控制时隙。
        let until = if paused_ms.is_some() {
            Instant::now() + WAIT
        } else {
            deadline
        };
        timeout_at(until, async {
            let event = if index < worker.events.len() {
                worker.events[index].clone()
            } else {
                worker.frame().await
            };
            index += 1;
            let i = runs
                .iter()
                .position(|id| event["run_id"] == *id)
                .expect("未知 Run");
            assert_eq!(event["worker_id"], host["worker_id"]);
            assert_eq!(event["generation"], host["generation"]);
            assert_eq!(event["kind"], KIND);
            assert_eq!(event["slot"], usize::from(i != 0));
            assert_eq!(event["attempt_number"], 1);
            assert_eq!(event["fencing_token"], 1);
            let name = event["event"].as_str().unwrap();
            if paused_ms.is_none() {
                assert!(Instant::now() < deadline && all_stopped(d.pid).unwrap());
            }
            if name == "claimed" && i != 0 {
                assert_eq!(steps[0], 3, "槽 0 须由原 D 持续占用");
                assert_eq!(i, cursor);
                assert_eq!(i, claims.len());
                assert!(
                    claims
                        .iter()
                        .all(|c| c["attempt_id"] != event["attempt_id"])
                );
                claims.push(event.clone());
            }
            assert_eq!(event["attempt_id"], claims[i]["attempt_id"]);
            if i == 2 || name == "claimed" || (name == "renewed" && steps[i] < 2) {
                assert!(event.get("pid").is_none());
            }
            for key in ["reaped", "exit_code", "signal", "elapsed_ms"] {
                if let Some(exit) = &stopped[i] {
                    assert_eq!(event.get(key), exit.get(key));
                } else if name != "stopped" {
                    assert!(event.get(key).is_none());
                }
            }
            for key in ["content_sha256", "body_bytes"] {
                assert_eq!(event.get(key).is_some(), name == "candidate_verified");
            }
            assert_eq!(
                event.get("publication_fingerprint").is_some(),
                name == "published"
            );
            if i == 0 && name == "published" {
                // D 的原许可仍在受限宿主内。第二个事务必须只读回同一组结果。
                assert_eq!(
                    event["replay_fingerprint"],
                    event["publication_fingerprint"]
                );
                assert_eq!(event["replay_outcome"], "AlreadyPublished");
            } else {
                assert!(event.get("replay_fingerprint").is_none());
                assert!(event.get("replay_outcome").is_none());
            }
            for key in ["spawn_error", "stage"] {
                assert_eq!(event.get(key).is_some(), name == "attempt_failed");
            }
            if name == "renewed" {
                assert!(steps[i] > 0 && steps[i] < 5 && !(i == 2 && failure.is_some()));
                if i == 0 {
                    d.check(&event);
                    renewals += 1;
                    let now = if steps[0] == 2 {
                        handshake.pop_front().expect("握手期续租缺少原查回记录")
                    } else {
                        assert!(steps[0] >= 3 && handshake.is_empty());
                        lease(queue, &first, false).await
                    };
                    // 首笔 claim 最多占用 5 秒。后续是相对原时钟的固定位置，
                    // 允许 1 秒唤醒和原有的 5 秒动作预算，不累加漂移。
                    assert_eq!(now.0, claimed_at);
                    let delta = now.1 - claimed_at - 30_000_000 * renewals;
                    assert!(now.1 > last.1 && (-5_000_000..=6_000_000).contains(&delta));
                    last = now;
                    // 派发后、确认暂停前已提交的续租也占原时隙，但不能补作暂停期的证据。
                    if steps[0] >= 3
                        && paused_ms.is_none()
                        && worker.launch_renewed_at() >= paused_at.into_std()
                    {
                        paused_renewals += 1;
                        before_failure |= failure.is_none();
                        after_failure |= failure.is_some();
                    }
                    eprintln!(
                        "D 心跳 {renewals} 原领取 {claimed_at} 续租 {} 截止 {}",
                        last.1, last.2
                    );
                }
                if steps[i] >= 2 {
                    let child = if i == 0 {
                        &d
                    } else {
                        children[i].as_ref().unwrap()
                    };
                    child.check(&event);
                    assert_eq!(event["pid"], child.pid);
                } else {
                    assert!(event.get("pid").is_none());
                }
                return;
            }
            if i == 2 {
                assert_eq!(name, ["claimed", "attempt_failed"][steps[i]]);
                if name == "attempt_failed" {
                    assert_eq!(event["stage"], "Start");
                    assert_eq!(
                        event["spawn_error"],
                        json!({"raw_os_error":20,"kind":"NotADirectory"})
                    );
                    failure = Some(failed_start(queue, &event).await);
                    assert!(before_failure);
                    assert_eq!(lease(queue, &first, false).await, last);
                    cursor = 3;
                }
            } else {
                assert_eq!(
                    name,
                    [
                        "claimed",
                        "child_started",
                        "dispatched",
                        "stopped",
                        "candidate_verified",
                        "published"
                    ][steps[i]]
                );
                if name == "child_started" && i != 0 {
                    children[i] = Some(worker.identify(queue, runs[i], &claims[i], &event).await);
                }
                if name != "claimed" {
                    let child = if i == 0 {
                        &d
                    } else {
                        children[i].as_ref().unwrap()
                    };
                    child.check(&event);
                    assert_eq!(event["pid"], child.pid);
                    if matches!(name, "stopped" | "candidate_verified") {
                        success(child, &event);
                        if name == "stopped" {
                            assert!(stopped[i].replace(event.clone()).is_none());
                        }
                        if i == 3 && name == "stopped" {
                            assert!(failure.is_some() && after_failure && renewals >= 3);
                            assert!(paused_renewals >= 3, "D 暂停期间续租不足三轮");
                            assert!(Instant::now() < deadline);
                            paused_ms = Some(paused_at.elapsed().as_millis());
                            guard.resume().unwrap();
                            assert!(Instant::now() < deadline);
                        }
                        if i == 0 {
                            let elapsed = u128::from(event["elapsed_ms"].as_u64().unwrap());
                            assert!(elapsed >= paused_ms.expect("D 在恢复前已退出"));
                        }
                    }
                    if name == "candidate_verified" {
                        let (digest, bytes) = &candidates[runs[i]];
                        assert_eq!(event["content_sha256"], digest.as_str());
                        assert_eq!(event["body_bytes"], *bytes);
                        eprintln!("Run {} Attempt {} 候选 {digest}", runs[i], child.attempt);
                    }
                    if i == 1 && name == "published" {
                        cursor = 2;
                    }
                }
            }
            steps[i] += 1;
        })
        .await
        .expect("D 暂停保护期或原控制帧响应期限已到");
    }
    assert!(before_failure && after_failure && paused_ms.is_some());
    let original_failure = failure.unwrap();
    let events = worker.finish(false).await;
    assert_eq!(events.len(), index);
    assert_eq!(lease(queue, &first, true).await, last);
    for (i, id) in runs.iter().enumerate() {
        if i == 2 {
            assert_eq!(failed_start(queue, &claims[i]).await, original_failure);
        } else {
            let attempt = queue.attempts(id, &["SUCCEEDED"]).await;
            assert_eq!(claims[i]["attempt_id"], attempt[0].0);
            assert_eq!(claims[i]["worker_id"], attempt[0].1);
        }
    }
    (host, original_failure, events)
}

pub(super) async fn run() {
    let jobs = diagnostic_jobs("launch");
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    for job in &jobs {
        assert!(!queue.consumed(job).await, "预分配命令已使用");
    }
    let mut fixtures = Vec::new();
    for (i, job) in jobs.iter().enumerate() {
        let queued: Vec<_> = fixtures
            .iter()
            .map(|(_, r): &(_, Value)| (KIND, r["run_id"].as_str().unwrap(), "QUEUED"))
            .collect();
        fixtures.push(
            queue
                .admit_for(&queued, Some((job, &jobs[(i + 1) % 4])))
                .await,
        );
    }
    let runs: [&str; 4] = std::array::from_fn(|i| fixtures[i].1["run_id"].as_str().unwrap());
    let mut candidates = BTreeMap::new();
    for i in [0, 1, 3] {
        let (fixture, receipt) = &fixtures[i];
        let expected = candidate(&queue, fixture.request_for(&jobs[i]), receipt).await;
        assert!(candidates.insert(runs[i], expected).is_none());
    }
    let expected = |state: &'static str| runs.map(|id| (KIND, id, state));
    let worker = Worker::start(&queue, &expected("QUEUED"), Fault::FirstDispatch).await;
    let (host, original_failure, events) = execute(&queue, worker, runs, &candidates).await;
    queue.writer(0).await;
    let mut states = expected("COMPLETED");
    states[2].2 = "RUNNING";
    queue.verify_all(&states).await;
    let mut attempts = Vec::new();
    for (i, (fixture, receipt)) in fixtures.iter().enumerate() {
        let attempt = queue
            .attempts(runs[i], &[if i == 2 { "FAILED" } else { "SUCCEEDED" }])
            .await;
        if i == 2 {
            queue.unpublished(receipt).await;
            cancel(fixture, receipt).await;
        } else {
            let event = events
                .iter()
                .find(|e| e["event"] == "published" && e["run_id"] == runs[i])
                .unwrap();
            crate::attempt::assert_published(KIND, receipt, &attempt[0].0, event).await;
        }
        attempts.push(attempt);
    }
    states[2].2 = "CANCEL_REQUESTED";
    let cancelled = queue.controls(&states).await;
    assert!(cancelled.iter().all(|(revision, _)| *revision == 2));
    assert_eq!(cancelled[2].1, original_failure);
    let recovery = Worker::start(&queue, &states, Fault::None)
        .await
        .finish(true)
        .await;
    assert_eq!(recovery.len(), 2);
    assert_eq!(recovery[0], host_event(&recovery[0], "worker_ready"));
    assert_eq!(recovery[1], host_event(&recovery[0], "idle"));
    assert_eq!(recovery[0]["generation"], host["generation"]);
    assert_ne!(recovery[0]["worker_id"], host["worker_id"]);
    queue.writer(0).await;
    states[2].2 = "CANCELLED";
    let recovered = queue.controls(&states).await;
    assert_eq!(recovered[2].0, 3);
    assert_eq!(recovered[2].1, original_failure);
    for i in [0, 1, 3] {
        assert_eq!(recovered[i], cancelled[i]);
        assert_eq!(queue.attempts(runs[i], &["SUCCEEDED"]).await, attempts[i]);
    }
    queue.unpublished(&fixtures[2].1).await;
    queue.close().await;
}
