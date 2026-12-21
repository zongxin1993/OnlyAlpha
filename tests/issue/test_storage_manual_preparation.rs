#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_manual_preparation_reopens_evidence() {
    let _stage = Stage::start("verify");
    backtest_preparation::reopens_evidence().await;
}
