#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_generation_binds_loaded_linux_artifact_and_exact_work() {
    let _stage = Stage::start("verify");
    runtime_generation::binds_loaded_linux_artifact_and_exact_work().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_generation_rejects_mismatched_or_released_binding() {
    let _stage = Stage::start("verify");
    runtime_generation::rejects_mismatched_or_released_binding().await;
}
