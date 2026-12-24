//! 两个 Worker 观察端使用相同的逐帧协议，各自保留原管道的总预算。
use crate::{CommandId, WAIT};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use std::{
    process::{Child, ExitStatus},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader, Take},
    time::timeout,
};

const FRAME: usize = 2048;

pub(crate) struct Supervisor(pub(crate) Child);

impl Supervisor {
    // EOF 只证明输出关闭。等待期间仍要让同一线程上的转发任务处理剩余请求。
    pub(crate) async fn wait_for_exit(
        &mut self,
        limit: Duration,
    ) -> Result<ExitStatus, tokio::time::error::Elapsed> {
        timeout(limit, async {
            loop {
                if let Some(status) = self.0.try_wait().expect("无法查询 Worker 退出状态") {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            self.0.wait().expect("无法回收本次 Worker");
        }
    }
}

pub(crate) fn worker_exit(events: &[Value], success: bool) -> Result<(), &'static str> {
    let (ready, rest) = events.split_first().ok_or("缺少 Worker 就绪帧")?;
    let worker = ready["worker_id"].as_str().ok_or("缺少 Worker 身份")?;
    let generation = ready["generation"].as_str().ok_or("缺少 Generation")?;
    if !only_ready(std::slice::from_ref(ready), worker, generation)
        || rest.iter().any(|event| {
            event["event"] == "worker_ready"
                || (event["event"] == "claimed"
                    && (event["worker_id"] != worker || event["generation"] != generation))
        })
    {
        return Err("就绪帧重复、缺失或与原认领不符");
    }
    exit_order(rest, success)
}

// 只核对已经观察到的关联。中断可以留下未决尝试，不能据此推断已回收。
fn exit_order(events: &[Value], success: bool) -> Result<(), &'static str> {
    struct Attempt<'a> {
        claim: &'a Value,
        pid: Option<u64>,
        dispatched: bool,
        stopped: Option<&'a Value>,
        pending: bool,
        verified: bool,
    }
    let mut claimed = std::collections::BTreeSet::new();
    let mut active = std::collections::BTreeMap::<&str, Attempt<'_>>::new();
    for event in events {
        let Some(
            name @ ("claimed"
            | "child_started"
            | "dispatched"
            | "stopped"
            | "renewed"
            | "supervision_pending"
            | "reap_unconfirmed"
            | "attempt_failed"
            | "cancelled"
            | "candidate_verified"
            | "publication_unknown"
            | "published"),
        ) = event["event"].as_str()
        else {
            continue;
        };
        let id = event["attempt_id"].as_str().ok_or("缺少 Attempt")?;
        if name == "claimed" {
            if !claimed.insert(id) {
                return Err("重复认领同一 Attempt");
            }
            // 普通映像只能观察在管总数，启动诊断映像还能逐槽核对。
            let slot = event.get("slot");
            if active.len() >= 2
                || slot.is_some_and(|v| !matches!(v.as_u64(), Some(0 | 1)))
                || active.values().any(|other| {
                    other.pending
                        || other.claim.get("slot").is_some() != slot.is_some()
                        || (slot.is_some() && other.claim.get("slot") == slot)
                })
            {
                return Err("监督未决、槽位不符或原槽尚未收尾");
            }
            let attempt = Attempt {
                claim: event,
                pid: None,
                dispatched: false,
                stopped: None,
                pending: false,
                verified: false,
            };
            active.insert(id, attempt);
            continue;
        }
        let pid = event["pid"].as_u64().filter(|pid| *pid > 1);
        if name == "child_started"
            && pid.is_some()
            && active
                .values()
                .any(|other| other.pid == pid && other.stopped.is_none())
        {
            return Err("同一在管进程重复启动");
        }
        let trace = active.get_mut(id).ok_or("缺少原认领或已收尾")?;
        // 未决后仍可能收到迟到的原句柄和实际 wait，不能续租、派发或交接。
        if (trace.pending && !matches!(name, "child_started" | "stopped"))
            || (trace.verified
                && !matches!(name, "published" | "publication_unknown" | "cancelled"))
            || event.get("slot") != trace.claim.get("slot")
            || [
                "run_id",
                "kind",
                "worker_id",
                "generation",
                "attempt_number",
                "fencing_token",
            ]
            .iter()
            .any(|&key| event.get(key).is_none() || event[key] != trace.claim[key])
        {
            return Err("原认领身份或槽位不符，或监督未决");
        }
        if name == "child_started" {
            if trace.pid.is_some() || pid.is_none() {
                return Err("重复启动或进程身份缺失");
            }
            trace.pid = pid;
            continue;
        }
        if event.get("pid").is_some() && (pid.is_none() || pid != trace.pid) {
            return Err("进程与原启动不符");
        }
        match name {
            "supervision_pending" => trace.pending = true,
            "reap_unconfirmed" => {
                if pid.is_none() || trace.stopped.is_some() {
                    return Err("待回收事件缺少在管进程");
                }
                trace.pending = true;
            }
            "renewed" => {}
            "dispatched" => {
                if trace.pid.is_none() || trace.dispatched || trace.stopped.is_some() {
                    return Err("未启动、重复或回收后派发");
                }
                trace.dispatched = true;
            }
            "stopped" => {
                let exited = match (event.get("exit_code"), event.get("signal")) {
                    (Some(code), Some(Value::Null)) => code.as_u64().is_some_and(|n| n <= 255),
                    (Some(Value::Null), Some(signal)) => signal.as_u64().is_some_and(|n| n > 0),
                    _ => false,
                };
                if pid.is_none()
                    || event["reaped"] != true
                    || event["elapsed_ms"].as_u64().is_none()
                    || !exited
                    || trace.stopped.replace(event).is_some()
                {
                    return Err("缺少原进程退出证明或重复回收");
                }
            }
            _ => {
                if success && name == "attempt_failed" {
                    return Err("尝试失败后 Worker 却成功退出");
                }
                if trace.pid.is_none() && name == "attempt_failed" && event["stage"] == "Start" {
                    active.remove(id);
                    continue;
                }
                let stopped = trace.stopped.ok_or("回收前收尾")?;
                for key in ["pid", "exit_code", "signal", "elapsed_ms", "reaped"] {
                    if event.get(key).is_none() || event[key] != stopped[key] {
                        return Err("收尾与原退出证明不符");
                    }
                }
                if name == "candidate_verified"
                    && (!trace.dispatched || event["exit_code"] != 0 || !event["signal"].is_null())
                {
                    return Err("未派发或异常退出仍交接候选");
                }
                if name == "published"
                    && (!trace.verified
                        || !event["publication_fingerprint"]
                            .as_str()
                            .is_some_and(|pin| {
                                pin.len() == 64
                                    && pin
                                        .bytes()
                                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                            }))
                {
                    return Err("未复核的候选或发布指纹无效");
                }
                if name == "publication_unknown"
                    && (!trace.verified
                        || success
                        || event.get("publication_fingerprint").is_some())
                {
                    return Err("未决发布的候选或退出状态不符");
                }
                if name == "candidate_verified" {
                    trace.verified = true;
                } else {
                    active.remove(id);
                }
            }
        }
    }
    if success && !active.is_empty() {
        return Err("Worker 成功退出但仍有未收尾的认领");
    }
    Ok(())
}

pub(super) fn check_exit_order() {
    let mut events = [
        "claimed",
        "child_started",
        "dispatched",
        "stopped",
        "candidate_verified",
        "published",
    ]
    .map(|event| {
        json!({"event":event,"attempt_id":"a","run_id":"r","worker_id":"w",
            "generation":"g","attempt_number":1,"kind":"RESEARCH","fencing_token":1,"slot":0})
    });
    events[1]["pid"] = json!(42);
    for event in &mut events[3..] {
        event["pid"] = json!(42);
        event["reaped"] = json!(true);
        event["exit_code"] = json!(0);
        event["signal"] = Value::Null;
        event["elapsed_ms"] = json!(83);
    }
    events[5]["publication_fingerprint"] = json!("a".repeat(64));
    exit_order(&events, true).unwrap();
    exit_order(&events[..5], false).unwrap();
    assert!(
        exit_order(&events[..5], true).is_err(),
        "候选复核不能代替发布"
    );
    let mut early = events.to_vec();
    early.remove(4);
    assert!(exit_order(&early, false).is_err(), "未复核就发布");
    let mut twice = events.to_vec();
    twice.push(events[5].clone());
    assert!(exit_order(&twice, false).is_err(), "同一次认领重复发布");
    let mut unknown = events.clone();
    unknown[5]["event"] = json!("publication_unknown");
    assert!(
        exit_order(&unknown, false).is_err(),
        "提交未知仍签发正式指纹"
    );
    unknown[5]
        .as_object_mut()
        .unwrap()
        .remove("publication_fingerprint");
    exit_order(&unknown, false).unwrap();
    assert!(exit_order(&unknown, true).is_err(), "提交未知却成功退出");
    assert!(
        exit_order(&events[..4], true).is_err(),
        "正常退出时缺失候选交接"
    );
    let interrupted = |frames: &[Value]| exit_order(frames, false);
    interrupted(&events[..4]).unwrap();
    let mut next = events[0].clone();
    next["attempt_id"] = json!("b");
    next["run_id"] = json!("s");
    let mut overlapping = events.to_vec();
    overlapping.insert(4, next.clone());
    // 已 wait 仍可能在等独立复核，只有原槽收尾后才可复用。
    assert!(
        interrupted(&overlapping).is_err(),
        "回收后未收尾就复用了原槽"
    );
    let mut pending = events[1].clone();
    pending["event"] = json!("supervision_pending");
    let mut quarantined = events.to_vec();
    quarantined.insert(2, pending);
    assert!(interrupted(&quarantined).is_err(), "未决后仍允许派发");
    let mut reused = events.to_vec();
    reused.push(next.clone());
    interrupted(&reused).unwrap();
    let mut late = quarantined[..3].to_vec();
    late.swap(1, 2);
    late[1].as_object_mut().unwrap().remove("pid");
    late.push(events[3].clone());
    interrupted(&late).unwrap();
    next["slot"] = json!(1);
    late.push(next.clone());
    assert!(interrupted(&late).is_err(), "未决后继续认领");

    let mut second = next.clone();
    second["event"] = json!("child_started");
    second["pid"] = json!(42);
    let mut concurrent = events[..3].to_vec();
    concurrent.extend([next, second]);
    assert!(interrupted(&concurrent).is_err(), "同一 PID 同时归属两个槽");
    concurrent[4]["pid"] = json!(43);
    let mut waiting = events[1].clone();
    waiting["event"] = json!("reap_unconfirmed");
    concurrent.push(waiting);
    let mut renewed = concurrent[4].clone();
    renewed["event"] = json!("renewed");
    concurrent.push(renewed);
    concurrent.push(events[3].clone());
    interrupted(&concurrent).unwrap();
    concurrent.push(events[4].clone());
    assert!(interrupted(&concurrent).is_err(), "待回收后仍交接候选");
    let mut signalled = events[..4].to_vec();
    signalled[3]["signal"] = json!(9);
    assert!(interrupted(&signalled).is_err());
    signalled[3]["exit_code"] = Value::Null;
    interrupted(&signalled).unwrap();
    signalled[3].as_object_mut().unwrap().remove("exit_code");
    assert!(interrupted(&signalled).is_err());
    for (index, key, value) in [
        (1, "slot", json!(1)),
        (1, "worker_id", json!("w2")),
        (2, "generation", json!("g2")),
        (2, "attempt_id", json!("other")),
        (3, "pid", json!(43)),
        (3, "fencing_token", json!(2)),
        (4, "elapsed_ms", json!(84)),
        (4, "attempt_number", json!(2)),
        (4, "run_id", json!("other")),
        (5, "attempt_id", json!("other")),
        (5, "publication_fingerprint", json!("bad")),
    ] {
        let mut changed = events.clone();
        changed[index][key] = value;
        assert!(interrupted(&changed).is_err(), "{key}");
    }
    for pair in [(1, 3), (2, 3), (3, 4)] {
        let mut changed = events.clone();
        changed.swap(pair.0, pair.1);
        assert!(interrupted(&changed).is_err());
    }
    let mut ordinary = events.clone();
    for event in &mut ordinary {
        event.as_object_mut().unwrap().remove("slot");
    }
    exit_order(&ordinary, true).unwrap();
    let mut unnumbered = ordinary[..1].to_vec();
    for id in ["b", "c"] {
        let mut next = ordinary[0].clone();
        next["attempt_id"] = json!(id);
        next["run_id"] = json!(id);
        unnumbered.push(next);
    }
    interrupted(&unnumbered[..2]).unwrap();
    assert!(interrupted(&unnumbered).is_err());
    for event in &mut ordinary[3..] {
        event["exit_code"] = json!(2);
    }
    assert!(interrupted(&ordinary).is_err());
    let mut failed = events[0].clone();
    failed["event"] = json!("attempt_failed");
    failed["stage"] = json!("Start");
    interrupted(&[events[0].clone(), failed.clone()]).unwrap();
    assert!(exit_order(&[events[0].clone(), failed.clone()], true).is_err());
    assert!(interrupted(&[events[0].clone(), events[1].clone(), failed]).is_err());
}

pub(crate) async fn next_frame<R: AsyncRead + Unpin>(
    output: &mut BufReader<Take<R>>,
) -> Result<Option<Value>, &'static str> {
    let mut line = Vec::new();
    let mut bounded = (&mut *output).take(FRAME as u64 + 1);
    let size = timeout(WAIT, bounded.read_until(b'\n', &mut line))
        .await
        .map_err(|_| "等待 Worker 帧超时")?
        .map_err(|_| "Worker 帧读取失败")?;
    if size == 0 {
        // Take 到达上限同样会返回零，不能用它证明真实 EOF。
        return (output.get_ref().limit() > 0)
            .then_some(None)
            .ok_or("Worker 输出总预算耗尽");
    }
    if size > FRAME || line.pop() != Some(b'\n') {
        return Err("Worker 帧过长或缺少换行");
    }
    let event = parse_record(&line, FRAME - 1).map_err(|_| "Worker 帧无法解析")?;
    if encode_record(&event, FRAME - 1).map_err(|_| "Worker 帧无法重编码")? != line {
        return Err("Worker 帧不是规范编码");
    }
    Ok(Some(event))
}

// 认领中断时须传入从启动到 EOF 的全部记录。实际提交与进程副作用由独立观察核对。
pub(crate) fn only_ready(events: &[Value], worker: &str, generation: &str) -> bool {
    CommandId::parse(worker).is_ok()
        && events == [json!({"event":"worker_ready","worker_id":worker,"generation":generation})]
}

// 仅用于没有发信号或控制请求、也不应派发计算的整次 Worker 观察。
pub(crate) fn only_idle(events: &[Value], generation: &str) -> bool {
    let [ready, idle] = events else {
        return false;
    };
    let Some(worker) = ready["worker_id"].as_str() else {
        return false;
    };
    only_ready(std::slice::from_ref(ready), worker, generation)
        && *idle == json!({"event":"idle","worker_id":worker,"generation":generation})
}

pub(super) async fn check_interrupted_claim() {
    #[cfg(target_os = "linux")]
    crate::wire::check_member_stream().await;
    let worker = "22222222-2222-4222-8222-222222222222";
    let generation = "a".repeat(64);
    let ready = json!({"event":"worker_ready","worker_id":worker,"generation":generation});
    let idle = json!({"event":"idle","worker_id":worker,"generation":generation});
    let idle_frames = [ready.clone(), idle.clone()];
    assert!(only_idle(&idle_frames, &generation));
    for (field, value) in [
        ("worker_id", "33333333-3333-4333-8333-333333333333"),
        ("generation", "other"),
        ("attempt_id", worker),
    ] {
        let mut changed = idle_frames.clone();
        changed[1][field] = json!(value);
        assert!(!only_idle(&changed, &generation), "空闲答复错绑 {field}");
    }
    assert!(!only_idle(&idle_frames, &"b".repeat(64)));
    assert!(!only_idle(&idle_frames[1..], &generation));
    assert!(!only_idle(
        &[ready.clone(), idle.clone(), idle],
        &generation
    ));
    let mut claimed = ready.clone();
    claimed["event"] = json!("claimed");
    claimed["attempt_id"] = json!("a");
    let frames = [ready.clone(), claimed];
    worker_exit(&frames, false).unwrap();
    assert!(worker_exit(&frames, true).is_err());
    assert!(worker_exit(&[ready.clone(), ready.clone()], false).is_err());
    for key in ["worker_id", "generation"] {
        let mut changed = frames.clone();
        changed[1][key] = json!("other");
        assert!(worker_exit(&changed, false).is_err());
    }
    let valid = |events: &[Value]| only_ready(events, worker, &generation);
    assert!(valid(std::slice::from_ref(&ready)));
    assert!(!valid(&[]));
    for event in [
        "worker_ready",
        "claimed",
        "child_started",
        "dispatched",
        "renewed",
        "attempt_failed",
        "cancelled",
        "candidate_verified",
        "publication_unknown",
        "published",
        "idle",
    ] {
        let mut extra = ready.clone();
        extra["event"] = json!(event);
        assert!(!valid(&[ready.clone(), extra]), "{event}");
    }
    for (key, value) in [
        ("event", "dispatched"),
        ("worker_id", "33333333-3333-4333-8333-333333333333"),
        ("generation", &"b".repeat(64)),
        ("attempt_id", worker),
    ] {
        let mut changed = ready.clone();
        changed[key] = json!(value);
        assert!(!valid(&[changed]), "{key}");
    }
    let mut malformed = ready;
    malformed["worker_id"] = json!("invalid");
    assert!(!only_ready(&[malformed], "invalid", &generation));

    let frame = |len| format!("{{\"x\":\"{}\"}}\n", "a".repeat(len - 9));
    let maximum = frame(FRAME);
    assert_eq!(maximum.len(), FRAME);
    for budget in [64 * 1024, 512 * 1024] {
        let mut reader = BufReader::new(maximum.as_bytes().take(budget));
        assert_eq!(
            next_frame(&mut reader).await.unwrap().unwrap()["x"],
            "a".repeat(FRAME - 9)
        );
        assert_eq!(next_frame(&mut reader).await, Ok(None));
        let full = maximum.repeat(budget as usize / FRAME);
        let mut reader = BufReader::new(full.as_bytes().take(budget));
        for _ in 0..full.len() / FRAME {
            assert!(next_frame(&mut reader).await.unwrap().is_some());
        }
        assert_eq!(next_frame(&mut reader).await, Err("Worker 输出总预算耗尽"));
    }
    for invalid in [frame(FRAME + 1).as_str(), "{}", "{\n", "{ }\n", "{}\r\n"] {
        let mut reader = BufReader::new(invalid.as_bytes().take(64 * 1024));
        assert!(next_frame(&mut reader).await.is_err());
    }
    check_early_eof().await;
}

// 用空输出模拟提前 EOF，另持真实子进程的输入写端，保证它尚未退出。
async fn check_early_eof() {
    use std::process::{Command, Stdio};

    let mut child = Supervisor(
        Command::new("/bin/cat")
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let input = child.0.stdin.take().unwrap();
    let mut output = BufReader::new(tokio::io::empty().take(64 * 1024));
    assert_eq!(next_frame(&mut output).await, Ok(None));
    assert!(child.wait_for_exit(Duration::ZERO).await.is_err());
    assert!(child.0.try_wait().unwrap().is_none());
    drop(input);
    assert_eq!(child.wait_for_exit(WAIT).await.unwrap().code(), Some(0));
}
