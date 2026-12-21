#[tokio::test]
async fn storage_takeover_drains_on_signals() {
    for signal in [Signal::TERM, Signal::INT] {
        let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
        let (first, a) = queue.admit().await;
        let a_id = a["run_id"].as_str().unwrap();
        let (second, b) = queue.admit_next(&[(RESEARCH, a_id, "QUEUED")]).await;
        let b_id = b["run_id"].as_str().unwrap();
        let queued = [(RESEARCH, a_id, "QUEUED"), (RESEARCH, b_id, "QUEUED")];

        // 同步提交设置已查到，最后一条 DataRow 尚未送达。禁止任何认领事务。
        let mut before = Worker::start(&queue, &queued, Fault::BeforeBegin).await;
        let setting = before.locked().await;
        before.drain(signal).await;
        setting.send(()).unwrap();
        before.event("idle").await;
        let events = before.finish(true).await;
        assert_eq!(events.len(), 3);
        queue.writer(0).await;
        queue.verify_all(&queued).await;
        queue.attempts(a_id, &[]).await;
        queue.attempts(b_id, &[]).await;

        // Both the signal and the real synchronous_commit reply are ready
        // when the runtime resumes. Do not wait for a diagnostic before release.
        let mut concurrent = Worker::start(&queue, &queued, Fault::SignalAndSetting).await;
        let setting = concurrent.locked().await;
        concurrent.signal(Signal::STOP);
        concurrent.signal(signal);
        setting.send(()).unwrap();
        assert!(matches!(
            timeout(WAIT, concurrent.barriers.recv()).await.unwrap(),
            Some(Barrier::SettingReady)
        ));
        concurrent.signal(Signal::CONT);
        let events = concurrent.finish(true).await;
        assert_eq!(events.len(), 3);
        assert_eq!(events[1]["event"], "draining");
        assert_eq!(
            events[1]["signal"],
            if signal == Signal::TERM {
                "SIGTERM"
            } else {
                "SIGINT"
            }
        );
        assert_eq!(events[2]["event"], "idle");
        queue.verify_all(&queued).await;
        queue.attempts(a_id, &[]).await;
        queue.attempts(b_id, &[]).await;

        // 事务已持锁且发送了 COMMIT，信号不能让在途提交变成撤销。
        let mut pending = Worker::start(&queue, &queued, Fault::InFlight).await;
        let commit = pending.locked().await;
        let error = queue.client.query_one(
            "SELECT run_id FROM public.research_run WHERE run_id=$1::text::uuid FOR UPDATE NOWAIT",
            &[&a_id],
        ).await.unwrap_err();
        assert_eq!(error.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
        queue.attempts(a_id, &[]).await;
        pending.drain(signal).await;
        commit.send(()).unwrap();
        let claimed = pending.event("claimed").await;
        let started = pending.event("child_started").await;
        let identity = pending.identify(&queue, a_id, &claimed, &started).await;
        let dispatch = pending.event("dispatched").await;
        identity.check(&dispatch);
        let result = pending.event("candidate_verified").await;
        identity.assert_success(&result);
        let events = pending.finish(true).await;
        identity.only_work(&events);
        queue.writer(0).await;
        queue
            .verify_all(&[(RESEARCH, a_id, "RUNNING"), queued[1]])
            .await;
        queue.attempts(b_id, &[]).await;
        queue.unpublished(&a).await;
        cancel(&first, &a).await;

        // 已获派发许可的真实进程在管。排空后仍须续租，恢复计算并确认回收。
        let paused = [(RESEARCH, a_id, "CANCEL_REQUESTED"), queued[1]];
        let mut running = Worker::start(&queue, &paused, Fault::Dispatch).await;
        let child = running.dispatch_frozen(&queue, b_id).await;
        running.drain(signal).await;
        let renewed = running.event("renewed").await;
        child.check(&renewed);
        queue.writer(1).await;
        assert!(
            queue
                .client
                .query_one(
                    "SELECT last_heartbeat_at>claimed_at AND lease_expires_at>clock_timestamp()
             FROM public.research_run_attempt WHERE attempt_id=$1::text::uuid AND state='ACTIVE'",
                    &[&child.attempt],
                )
                .await
                .unwrap()
                .get::<_, bool>(0)
        );
        child.signal(Signal::CONT);
        let result = running.event("candidate_verified").await;
        child.assert_success(&result);
        let events = running.finish(true).await;
        child.only_work(&events);
        queue.writer(0).await;
        queue
            .verify_all(&[paused[0], (RESEARCH, b_id, "RUNNING")])
            .await;
        queue.unpublished(&b).await;
        cancel(&second, &b).await;

        queue.wait_for_expiry(&identity.attempt).await;
        queue.wait_for_expiry(&child.attempt).await;
        let cancelling = [paused[0], (RESEARCH, b_id, "CANCEL_REQUESTED")];
        let mut recovery = Worker::start(&queue, &cancelling, Fault::None).await;
        recovery.event("idle").await;
        assert_eq!(recovery.finish(true).await.len(), 2);
        queue
            .verify_all(&[(RESEARCH, a_id, "CANCELLED"), (RESEARCH, b_id, "CANCELLED")])
            .await;
        for (receipt, original) in [(&a, identity), (&b, child)] {
            assert_eq!(
                queue.attempts(&original.run, &["EXPIRED"]).await,
                [(original.attempt, original.worker)]
            );
            queue.unpublished(receipt).await;
        }
        queue.close().await;
    }
}
