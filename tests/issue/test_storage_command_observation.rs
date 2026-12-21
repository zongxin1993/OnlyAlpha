#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_observes_absent_original_command() {
    let _stage = Stage::start("verify");
    admission_recovery::observes_absent().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_observes_held_original_command() {
    let _stage = Stage::start("verify");
    admission_recovery::observes_held().await;
}
