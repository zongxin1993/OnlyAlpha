#[tokio::test]
async fn storage_admission_denies_held_command_without_observation_grant() {
    let service = service();
    let subject = subject();
    let command = unique_command();
    let (mut client, connection) = timeout(WAIT, isolated_config().connect(NoTls))
        .await
        .expect("等待 PostgreSQL 夹具连接超时")
        .unwrap_or_else(|_| panic!("无法建立 PostgreSQL 夹具连接"));
    let driver = tokio::spawn(connection);
    let lock_key = format!("onlyalpha.product-command:{}", command.as_str());
    // The fixture holds a transaction lock only. The application is the sole
    // reader of outcomes, and no admission or receipt is prepared by the test.
    timeout(WAIT, async {
        let lock = client.transaction().await.expect("无法启动夹具事务");
        lock.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&lock_key],
        )
        .await
        .expect("无法获取夹具命令锁");
        for kind in [RunCommandKind::Research, RunCommandKind::Backtest] {
            assert_eq!(
                service.observe(&subject, command.clone(), kind).await,
                Err(AdmissionError::Denied)
            );
        }
        lock.rollback().await.expect("无法释放夹具命令锁");
        assert_eq!(
            service
                .observe(&subject, command, RunCommandKind::Research)
                .await,
            Err(AdmissionError::Denied)
        );
    })
    .await
    .expect("等待真实命令锁交互超时");
    drop(client);
    timeout(WAIT, driver)
        .await
        .expect("等待夹具连接退出超时")
        .expect("PostgreSQL 夹具驱动异常退出")
        .expect("PostgreSQL 夹具驱动错误");
}
