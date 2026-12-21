#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_observes_exact_backtest_v2_preparation() {
    let _stage = Stage::start("verify");
    backtest_preparation::exact_preparation().await;
}
