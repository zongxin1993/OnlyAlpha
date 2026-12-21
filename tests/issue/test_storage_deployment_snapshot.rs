#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "仅外层向独立签发视图投递原件和快照操作"]
async fn storage_deployment_revoked_snapshots() {
    deployment_issuance::revoked_snapshots().await;
}
