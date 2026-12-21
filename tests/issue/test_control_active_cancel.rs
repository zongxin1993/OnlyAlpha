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
