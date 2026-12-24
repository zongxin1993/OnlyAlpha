#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_backtest_consumes_only_original_reservation() {
    let _stage = Stage::start("verify");
    backtest_preparation::consumes_only_original_reservation().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_backtest_executes_original_sources_consistently() {
    use std::time::{Duration, Instant};

    let _stage = Stage::start("verify");
    let started = Instant::now();
    // 五路共用一个窗口。为计算、发布和独立读回预留时间，首次确认前仍核对剩余预算。
    let remaining = |elapsed| Duration::from_secs(1080).saturating_sub(elapsed);
    let can_confirm = |elapsed| remaining(elapsed) > Duration::from_secs(270);
    let can_prepare = |elapsed| remaining(elapsed) > Duration::from_secs(300);

    // 上一轮四路完成时刻。用同一判断覆盖两处停派边界，不改变真实时钟。
    assert!(can_prepare(Duration::from_micros(739_185_900)));
    assert!(can_prepare(Duration::from_nanos(779_999_999_999)));
    assert!(!can_prepare(Duration::from_secs(780)));
    assert!(can_confirm(Duration::from_nanos(809_999_999_999)));
    assert!(!can_confirm(Duration::from_secs(810)));
    assert!(!can_prepare(Duration::from_secs(1081)));
    assert!(!can_confirm(Duration::from_secs(1081)));

    let mut queue = tokio::time::timeout(WAIT, attempt::Queue::open())
        .await
        .unwrap();
    let origin = backtest_preparation::private_strategy(
        &runtime_generation::binary("A"),
        &required("ONLYALPHA_OPERATOR_SUBJECT_ID"),
    )
    .await;
    let mut baseline = None;
    let mut seen = std::collections::BTreeSet::new();
    for key in ["query", "csv", "jsonl", "parquet", "recorded_a"] {
        queue.verify_all(&[]).await;
        assert!(
            can_prepare(started.elapsed()),
            "{key} 剩余窗口不足，停止新增预约"
        );
        let (req, accepted, ready) = backtest_preparation::verified_source(&origin, key).await;
        let outputs = &ready["outputs"];
        let source = &outputs["source"];
        let pins = (
            outputs["strategy_fingerprint"].clone(),
            outputs["promotion_fingerprint"].clone(),
            req["input"]["release_manifest_fingerprint"].clone(),
        );
        assert_eq!(baseline.get_or_insert_with(|| pins.clone()), &pins);
        for id in [
            &req["preparation_command_id"],
            &req["input"]["backtest_command_id"],
            &source["integration_id"],
            &source["integration_revision_fingerprint"],
            &source["market_data_revision_fingerprint"],
            &accepted["runtime_work_id"],
        ] {
            assert!(
                seen.insert(id.as_str().unwrap().to_owned()),
                "来源或预约身份重复"
            );
        }
        // READY 可能耗时，首次入队前重查。入队后核对发布、独立读回和原命令重放。
        assert!(
            can_confirm(started.elapsed()),
            "{key} 剩余窗口不足，停止确认入队"
        );
        let receipt = backtest_preparation::confirm_manual(&req, &ready).await;
        backtest_preparation::queued_once(&req, &accepted, &receipt).await;
        let candidate = attempt::spot::execute_original(&mut queue, &receipt).await;
        assert!(seen.insert(candidate["attempt_id"].as_str().unwrap().to_owned()));
        assert_eq!(
            backtest_preparation::confirm_manual(&req, &ready).await,
            receipt
        );
        queue.verify_all(&[]).await;
        report(format_args!(
            "source {key} {} {} {} {} {} {} {} {}",
            req["preparation_command_id"].as_str().unwrap(),
            source["integration_revision_fingerprint"].as_str().unwrap(),
            source["market_data_revision_fingerprint"].as_str().unwrap(),
            receipt["command_id"].as_str().unwrap(),
            receipt["run_id"].as_str().unwrap(),
            candidate["attempt_id"].as_str().unwrap(),
            candidate["content_sha256"].as_str().unwrap(),
            candidate["economic_trace_v1_sha256"].as_str().unwrap(),
        ));
    }
    queue.close().await;
}
