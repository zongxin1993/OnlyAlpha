#[tokio::test]
async fn storage_takeover_rechecks_research_attempt_history() {
    use super::control::Worker;
    use rustix::process::Signal;
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let original = ResearchFixture::new().await;
    let mut operator = original.operator();
    let request = original.prepare(&mut operator).await;
    let decision = operator
        .call("issue_research_novelty", &request)
        .await
        .unwrap();
    assert_eq!(decision["outcome"], "ADMIT");
    let receipt = operator.call("admit_research", &request).await.unwrap();
    assert_eq!(receipt["command_id"], request["command_id"]);
    admitted("RESEARCH", &receipt);
    operator.close().await;
    let run = receipt["run_id"].as_str().unwrap();
    let mut first = Worker::start(&queue, &[("RESEARCH", run, "QUEUED")], Fault::Dispatch).await;
    let child = first.dispatch_frozen(&queue, run).await;
    child.check(&first.event("renewed").await);
    child.signal(Signal::KILL);
    let failed = first.event("attempt_failed").await;
    child.assert_reaped(&failed);
    assert_eq!(failed["signal"], Signal::KILL.as_raw());
    first.finish(false).await;
    queue.verify(run, "RUNNING").await;
    let prior = queue.attempts(run, &["FAILED"]).await;
    assert_eq!(prior[0].0, child.attempt);
    let events = worker(&queue, run, "RUNNING", "A", Fault::None).await;
    let attempts = queue.attempts(run, &["FAILED", "SUCCEEDED"]).await;
    assert_eq!(prior, attempts[..1]);
    assert_ne!(attempts[0].1, attempts[1].1);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["event"] == "claimed")
            .count(),
        1
    );
    assert!(events.iter().any(
        |event| event["event"] == "candidate_verified" && event["attempt_id"] == attempts[1].0
    ));
    let mut published = events.iter().filter(|event| event["event"] == "published");
    let event = published.next().expect("缺少正式发布结果");
    assert!(published.next().is_none());
    queue.verify(run, "COMPLETED").await;
    assert_published("RESEARCH", &receipt, &attempts[1].0, event).await;
    let transitions = queue
        .client
        .query(
            "SELECT source_family,operation,source_row->>'state',source_row->>'revision',
            source_row->>'attempt_number' FROM public.research_source_history
         WHERE source_family IN ('RESEARCH_RUN','RESEARCH_ATTEMPT') AND source_row->>'run_id'=$1
         ORDER BY event_index",
            &[&run],
        )
        .await
        .unwrap();
    let actual = transitions
        .iter()
        .map(|r| {
            (
                r.get::<_, &str>(0),
                r.get::<_, &str>(1),
                r.get::<_, &str>(2),
                r.get::<_, Option<&str>>(3),
                r.get::<_, Option<&str>>(4),
            )
        })
        .collect::<Vec<_>>();
    const RUN: &str = "RESEARCH_RUN";
    const ATT: &str = "RESEARCH_ATTEMPT";
    assert_eq!(
        actual,
        [
            (RUN, "INSERT", "QUEUED", Some("0"), None),
            (RUN, "UPDATE", "RUNNING", Some("1"), None),
            (ATT, "INSERT", "ACTIVE", None, Some("1")),
            (ATT, "UPDATE", "ACTIVE", None, Some("1")),
            (ATT, "UPDATE", "FAILED", None, Some("1")),
            (ATT, "INSERT", "ACTIVE", None, Some("2")),
            (ATT, "UPDATE", "SUCCEEDED", None, Some("2")),
            (RUN, "UPDATE", "COMPLETED", Some("2"), None),
        ]
    );
    queue
        .research_heartbeats(run, &attempts, &[("FAILED", 1), ("SUCCEEDED", 0)])
        .await;
    // New cuts must admit unrelated work, still reject the original intent,
    // and leave the original pre-claim proof exactly observable.
    let (other, second) = queue.admit_next(&[("RESEARCH", run, "COMPLETED")]).await;
    let projected = super::research_novelty::completed_record(&second, run);
    assert_eq!(projected["attempt_id"], attempts[1].0);
    assert_eq!(
        projected["publication_fingerprint"],
        event["publication_fingerprint"]
    );
    let mut operator = original.operator();
    let same = original.prepare(&mut operator).await;
    assert_eq!(
        operator
            .call("issue_research_novelty", &same)
            .await
            .unwrap_err()["code"],
        "CONFLICT"
    );
    assert_eq!(
        operator
            .call("observe_research_novelty", &request)
            .await
            .unwrap(),
        decision
    );
    assert_eq!(
        operator.call("admit_research", &request).await.unwrap(),
        receipt
    );
    operator.close().await;
    cancel(&other, &second).await;
    queue
        .verify_all(&[
            ("RESEARCH", run, "COMPLETED"),
            ("RESEARCH", second["run_id"].as_str().unwrap(), "CANCELLED"),
        ])
        .await;
    assert_eq!(
        attempts,
        queue.attempts(run, &["FAILED", "SUCCEEDED"]).await
    );
    queue.unpublished(&second).await;
    queue.close().await;
}
