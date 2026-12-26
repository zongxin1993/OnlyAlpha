//! 宿主在派发后退出。新宿主必须在原租约内只读查回，取消收尾后仍能读到唯一的原尝试。
use super::{Api, Operator, Queue, ResearchFixture, RunCommandKind, Stage, WAIT, admitted, string};
use onlyalpha_json::{Value, json};
use std::time::Duration;
use tokio::time::{interval, timeout};

const KIND: &str = "BACKTEST";

// 以原命令和原 Run 独立查询。未发布时连同错误也要核对，不能把不可用误当成没有发布。
async fn observe(
    api: &Api,
    host: &Operator,
    queue: &mut Queue,
    worker: &str,
    receipt: &Value,
    status: &Value,
) {
    let run = string(&receipt["run_id"]);
    let command = string(&receipt["command_id"]);
    let state = string(&status["state"]);
    let expected = [(KIND, run, state)];
    let before = queue.controls(&expected).await;
    let processes = host.compute_snapshot();
    assert_eq!(processes, [0; 4], "查回宿主启动时执行了计算");
    let writers = queue.writer_sessions().await;
    assert_eq!(writers.len(), 1);
    assert_ne!(api.worker, worker);

    assert_eq!(
        api.get(&format!("backtests/submissions/{command}")).await,
        json!({"state":"ACCEPTED","receipt":receipt})
    );
    assert_eq!(api.get(&format!("backtests/{run}")).await, *status);
    let pin = "0".repeat(64);
    assert_eq!(
        api.call(
            &api.reader,
            &format!("backtests/{run}/publications/{pin}/statistics"),
            None,
            409
        )
        .await,
        json!({"code":"MISSING_EVIDENCE"})
    );
    let reader = api.reopen_publication(receipt, status).await;
    reader
        .reject(
            "statistics",
            &json!({"run_id":run,"fingerprint":pin}),
            "MISSING_EVIDENCE",
        )
        .await;
    reader.close().await;
    for (args, message) in [
        (["--run-id", run], format!("{state} Run ID {run:?}\n")),
        (
            ["--lookup-submission-id", command],
            format!("{state} 提交 ID {command:?} Run ID {run}\n"),
        ),
    ] {
        let output = api.cli(api.address, &api.reader, &args).await;
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, message.as_bytes());
    }

    api.verify_attempt_for(
        worker,
        queue,
        KIND,
        receipt,
        status,
        string(&status["attempt_state"]),
    )
    .await;
    assert_eq!(queue.writer_sessions().await, writers);
    assert_eq!(host.compute_snapshot(), processes, "查回期间启动了子进程");
    assert_eq!(
        queue.controls(&expected).await,
        before,
        "查询改变了原作业或尝试"
    );
}

pub(super) async fn interrupt(
    api: Api,
    mut host: Operator,
    queue: &mut Queue,
    prep: &Value,
    research: &[ResearchFixture],
) {
    let _stage = Stage::start("reopen");
    let body = api.ready_backtest(prep).await;
    let (held, receipt) = tokio::join!(biased;
        host.hold_compute_eof(RunCommandKind::Backtest),
        api.post("backtests", &body)
    );
    admitted(KIND, &receipt);
    assert_eq!(receipt["command_id"], prep["command_id"]);
    let run = string(&receipt["run_id"]);
    let path = format!("backtests/{run}");
    let active = api.get(&path).await;
    assert_eq!(active["state"], "RUNNING");
    assert_eq!(active["revision"], "1");
    assert_eq!(active["terminal"], false);
    assert_eq!(active["cancel_requested"], false);
    api.verify_attempt(queue, KIND, &receipt, &active, "ACTIVE")
        .await;
    let attempt = string(&active["attempt_id"]);
    api.agents.close().await;
    queue.writer(1).await;
    host.interrupt_http(held).await;
    let mut poll = interval(Duration::from_millis(20));
    timeout(WAIT, async {
        while !queue.writer_sessions().await.is_empty() {
            poll.tick().await;
        }
    })
    .await
    .expect("原控制会话未释放");

    // 原宿主已退出，原租约还未到期。新宿主查回时不能认领或推进作业。
    let running = [(KIND, run, "RUNNING")];
    let original = queue.controls(&running).await;
    let start = || Api::serve(api.slot, &api.generation, research);
    let (observer, host) = Box::pin(start()).await;
    Box::pin(observe(
        &observer,
        &host,
        queue,
        &api.worker,
        &receipt,
        &active,
    ))
    .await;
    assert_eq!(queue.controls(&running).await, original);
    assert!(
        queue
            .client
            .query_one(
                "SELECT lease_expires_at > clock_timestamp() FROM public.backtest_run_attempt
                  WHERE attempt_id=$1::text::uuid AND state='ACTIVE'",
                &[&attempt],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
    );

    let cancel = json!({"command_id":receipt["command_id"]});
    assert_eq!(
        observer.post("backtests/cancellations", &cancel).await,
        json!({"command_id":receipt["command_id"],"cancellation_recorded":true})
    );
    let mut requested = active.clone();
    requested["state"] = "CANCEL_REQUESTED".into();
    requested["revision"] = "2".into();
    requested["cancel_requested"] = true.into();
    assert_eq!(observer.get(&path).await, requested);
    observer.agents.close().await;
    host.shutdown_http().await;
    queue.writer(0).await;

    let pending = queue.controls(&[(KIND, run, "CANCEL_REQUESTED")]).await;
    assert_eq!(pending[0].0, 2);
    assert_eq!(pending[0].1, original[0].1, "新宿主改变了原尝试或租约");

    // 没有宿主争抢过期行。按 PostgreSQL 的时钟等到截止，下一次启动只允许确认原尝试过期并收尾。
    queue.expiry(KIND, attempt).await;
    let (finisher, host) = Box::pin(start()).await;
    assert_ne!(finisher.worker, api.worker);
    assert_ne!(finisher.worker, observer.worker);
    let mut cancelled = requested;
    cancelled["state"] = "CANCELLED".into();
    cancelled["revision"] = "3".into();
    cancelled["terminal"] = true.into();
    cancelled["attempt_state"] = "EXPIRED".into();
    assert_eq!(finisher.get(&path).await, cancelled);
    finisher
        .verify_attempt_for(&api.worker, queue, KIND, &receipt, &cancelled, "EXPIRED")
        .await;
    assert!(
        queue
            .client
            .query_one(
                "SELECT finished_at>=lease_expires_at AND failure_code='LEASE_EXPIRED'
                   FROM public.backtest_run_attempt WHERE attempt_id=$1::text::uuid",
                &[&attempt],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    assert_eq!(host.compute_snapshot(), [0; 4], "过期收尾时发生重算");
    finisher.agents.close().await;
    host.shutdown_http().await;
    queue.writer(0).await;

    let terminal = [(KIND, run, "CANCELLED")];
    let before = queue.controls(&terminal).await;
    let (reader, host) = Box::pin(start()).await;
    assert_ne!(reader.worker, finisher.worker);
    assert_ne!(reader.worker, observer.worker);
    Box::pin(observe(
        &reader,
        &host,
        queue,
        &api.worker,
        &receipt,
        &cancelled,
    ))
    .await;
    reader.agents.close().await;
    host.shutdown_http().await;
    assert_eq!(queue.controls(&terminal).await, before);
}
