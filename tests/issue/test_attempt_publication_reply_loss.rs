// https://github.com/apache/iceberg/issues/18743
// https://github.com/rust-postgres/rust-postgres/issues/1417
// 提交已生效但回执丢失时，按原 Run 观察，重启不得清理或再执行。
#[tokio::test]
async fn storage_takeover_publication_reply_loss() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    let events = worker(&queue, run, "QUEUED", "A", Fault::AfterPublish).await;
    let attempts = queue.attempts(run, &["SUCCEEDED"]).await;
    assert!(events.iter().any(
        |event| event["event"] == "candidate_verified" && event["attempt_id"] == attempts[0].0
    ));
    let terminal = [("RESEARCH", run, "COMPLETED")];
    let before = queue.controls(&terminal).await;
    queue.reject_result_mutation("RESEARCH", run).await;
    let id = crate::CommandId::parse(run).unwrap();
    let published = publication::read(&crate::subject(), RunCommandKind::Research, &id)
        .await
        .unwrap();
    // T9 先按原作业查证，再由正式取消入口尝试覆盖赢家。
    let mut operator = fixture.operator();
    let rejected = operator
        .call(
            "cancel_research",
            &json!({"command_id":receipt["command_id"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(rejected["code"], "CONFLICT");
    operator.close().await;
    assert_eq!(queue.controls(&terminal).await, before);
    let idle = worker(&queue, run, "COMPLETED", "A", Fault::None).await;
    assert!(only_idle(
        &idle,
        &required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
    ));
    assert_eq!(queue.controls(&terminal).await, before);
    let result = publication::read(&crate::subject(), RunCommandKind::Research, &id)
        .await
        .unwrap();
    assert_eq!(result.attempt().as_str(), attempts[0].0);
    assert_eq!(published.fingerprint(), result.fingerprint());
    assert_eq!(published.attempt(), result.attempt());
    assert_eq!(
        receipt["binding_fingerprint"],
        crate::sha256(&onlyalpha_json::compact_bytes(result.binding()))
    );
    queue.close().await;
}
