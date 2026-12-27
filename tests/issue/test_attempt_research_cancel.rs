#[tokio::test]
async fn storage_takeover_research_cancel_without_attempt() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    rejects_unprepared_run(&mut queue, &receipt).await;
    for _ in 0..2 {
        cancel(&fixture, &receipt).await;
        queue.verify(run, "CANCELLED").await;
        let row = queue
            .client
            .query_one(
                "SELECT revision=1 AND started_at IS NULL AND cancel_requested_at IS NULL
                    AND finished_at IS NOT NULL AND NOT EXISTS
                    (SELECT FROM public.research_run_attempt WHERE run_id=r.run_id)
             FROM public.research_run r WHERE run_id=$1::text::uuid",
                &[&run],
            )
            .await
            .unwrap();
        assert!(row.get::<_, bool>(0));
        queue.unpublished(&receipt).await;
    }
    queue.close().await;
}
