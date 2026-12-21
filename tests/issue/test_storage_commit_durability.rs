#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_rejects_partial_commit_and_preserves_durability() {
    let _stage = Stage::start("verify");
    admission_recovery::interrupted_transaction().await;
    admission_recovery::preserves_session_durability().await;
    admission_recovery::rejects_unavailable_durability().await;
}
