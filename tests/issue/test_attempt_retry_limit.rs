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
    queue.close().await;
}
