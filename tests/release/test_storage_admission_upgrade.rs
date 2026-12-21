#[tokio::test]
async fn storage_manual_authority_preserves_ownership() {
    let _stage = Stage::start("verify");
    onlyalpha::storage::preflight()
        .await
        .expect("准备证据库的迁移或权限不匹配");
    manual_migration::check_fixtures().await;
    let (mut client, conn) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(conn);
    let tx = client.transaction().await.unwrap();
    tx.batch_execute("SET LOCAL ROLE onlyalpha_job_reader")
        .await
        .unwrap();
    for (table, column) in [
        ("strategy_catalog", "source_payload"),
        ("strategy_validation_publication", "validation_payload"),
        ("qualification_command_admission", "decision_payload"),
    ] {
        let row = tx
            .query_one(
                "SELECT has_column_privilege('onlyalpha_node_control',$1::text,$2::text,'INSERT')
             AND NOT has_column_privilege('onlyalpha_node_control',$1::text,$2::text,'UPDATE')
             AND NOT has_column_privilege(current_user,$1::text,$2::text,'INSERT,UPDATE,REFERENCES')
             AND NOT has_table_privilege(current_user,$1::text,'DELETE,TRUNCATE')",
                &[&format!("public.{table}"), &column],
            )
            .await
            .unwrap();
        assert!(row.get::<_, bool>(0), "{table}.{column} 的权限超出原边界");
    }
    let error = tx
        .execute(
            "UPDATE public.qualification_command_admission SET decision_payload=NULL WHERE false",
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.code(),
        Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
    );
    tx.rollback().await.unwrap();
    drop(client);
    driver.await.unwrap().unwrap();
}
