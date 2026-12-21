#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_recovers_original_receipt_after_lost_commit_reply() {
    let _stage = Stage::start("verify");
    admission_recovery::lost_commit_reply().await;
}
