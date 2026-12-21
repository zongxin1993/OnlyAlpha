#[tokio::test]
async fn configured_isolated_databases_pass_backend_preflight() {
    preflight()
        .await
        .unwrap_or_else(|error| panic!("Backend 预检错误 {error:?}\n{error}"));
}
