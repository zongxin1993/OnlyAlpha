#[cfg(target_os = "linux")]
#[test]
#[ignore = "仅独立部署方离线核对本次角色原件"]
fn storage_deployment_role_inputs() {
    deployment_issuance::verify_role_inputs();
}
