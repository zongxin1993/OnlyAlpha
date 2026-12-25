#[tokio::test]
async fn storage_takeover_rejects_a_fourth_attempt_after_reply_loss() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (_fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    let mut previous = Vec::new();
    for number in 1..=3 {
        let state = if number == 1 { "QUEUED" } else { "RUNNING" };
        worker(&queue, run, state, "A", Fault::AfterCommit).await;
        let mut states = vec!["EXPIRED"; number - 1];
        states.push("ACTIVE");
        let attempts = queue.attempts(run, &states).await;
        assert_eq!(attempts[..number - 1], previous);
        let (id, owner) = attempts.last().unwrap();
        assert!(
            previous
                .iter()
                .all(|(prior, worker)| prior != id && worker != owner)
        );
        queue.verify(run, "RUNNING").await;
        queue.unpublished(&receipt).await;
        queue.wait_for_expiry(id).await;
        previous = attempts;
    }
    let events = worker(&queue, run, "RUNNING", "A", Fault::None).await;
    assert!(only_idle(
        &events,
        &required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
    ));
    assert_eq!(previous, queue.attempts(run, &["EXPIRED"; 3]).await);
    queue
        .research_heartbeats(run, &previous, &[("EXPIRED", 0); 3])
        .await;
    queue.verify(run, "FAILED").await;
    queue.unpublished(&receipt).await;
    let terminal = queue
        .client
        .query_one(
            "SELECT revision=2 AND finished_at IS NOT NULL AND failure_phase='OPERATIONAL'
            AND failure_code='ATTEMPT_LIMIT_EXHAUSTED'
         FROM public.research_run WHERE run_id=$1::text::uuid",
            &[&run],
        )
        .await
        .unwrap();
    assert!(terminal.get::<_, bool>(0));

    // 只有三次租约均已到期、失败收尾已确认后才启动新的宿主。让调用方放弃接收
    // 这次查询的答复，再从另一进程按原命令查证，禁止因交付失败再次派发。
    let bin = binary("A");
    let actor = "onlyalpha-storage-operator";
    let lookup = json!({"kind":"RESEARCH", "command_id":receipt["command_id"]});
    queue.writer(0).await;
    let before = queue.ledger().await;
    let mut process = Command::new(&bin);
    process.stderr(Stdio::piped());
    let mut reader = Operator::serve_command(&mut process, actor, false).await;
    let padding = reader.saturate_output();
    reader.send("observe_run", &lookup).await;
    reader.finish_input();
    reader.expect_delivery_failure(padding).await;
    queue.writer(0).await;
    assert_eq!(queue.ledger().await, before);

    let mut recovered = Operator::serve(&bin, actor, false).await;
    let observed = recovered.call("observe_run", &lookup).await.unwrap();
    assert_eq!(observed["state"], "ACCEPTED");
    assert_eq!(observed["receipt"], receipt);
    let identity = json!({"kind":"RESEARCH", "run_id":run});
    assert_eq!(
        recovered.call("read_run", &identity).await.unwrap(),
        json!({
            "kind":"RESEARCH", "run_id":run, "revision":2, "state":"FAILED",
            "cancel_requested":false, "terminal":true, "attempt_id":previous[2].0,
            "attempt_number":3, "attempt_state":"EXPIRED", "publication_fingerprint":null,
        })
    );
    recovered.close().await;
    queue.writer(0).await;
    assert_eq!(queue.ledger().await, before);
    assert_eq!(previous, queue.attempts(run, &["EXPIRED"; 3]).await);
    queue.unpublished(&receipt).await;
    queue.close().await;
}
