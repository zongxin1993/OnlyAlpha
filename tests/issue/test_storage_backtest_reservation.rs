#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_backtest_consumes_only_original_reservation() {
    let _stage = Stage::start("verify");
    backtest_preparation::consumes_only_original_reservation().await;
}
