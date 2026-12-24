#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_takeover_fences_late_worker() {
    let _stage = super::Stage::start("late_worker");
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (_fixture, receipt) = queue.admit().await;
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
    let published = replacement.event("published").await;
    let events = replacement.finish(true).await;
    let recovery = Worker::start(&queue, &[(JOB, run, "COMPLETED")], Fault::None).await;
    assert!(
        !recovery
            .finish(true)
            .await
            .iter()
            .any(|e| e["event"] == "claimed")
    );
    queue.verify(run, "COMPLETED").await;
    assert_eq!(
        queue.attempts(run, &["EXPIRED", "SUCCEEDED"]).await,
        expected
    );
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
            &[("EXPIRED", counts[0]), ("SUCCEEDED", counts[1])],
        )
        .await;
    super::attempt::assert_published(JOB, &receipt, &owner.attempt, &published).await;
    queue.close().await;
}
