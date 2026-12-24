#[tokio::test]
async fn configured_isolated_databases_pass_backend_preflight() {
    if let Err(error) = async {
        postgres_fixture::check_test_databases()?;
        preflight().await
    }
    .await
    {
        panic!("Backend 预检错误 {error:?}\n{error}");
    }
}
