#[tokio::test]
async fn storage_factor_confirmation_recovers_after_lost_commit_reply() {
    let config = isolated_config();
    if let Ok(original) = env::var(CHILD_COMMAND) {
        let original = CommandId::parse(&original).expect("确认命令身份无效");
        let confirmation = FactorConfirmationService::from_env().expect("确认入口不可用");
        let human = subject();
        let proposal = super::factor_confirmation::stage_factor(&confirmation, &human).await;
        assert_eq!(
            confirmation.confirm(&human, original, &proposal).await,
            Err(FactorConfirmationError::OutcomeUnknown),
        );
        // 单线程 libtest 会在 stdout 的同一行先写用例名。让父进程单独核对回执。
        eprintln!("已发送确认的原因子提案 {proposal}");
        return;
    }

    let [Host::Tcp(host)] = config.get_hosts() else {
        panic!("需要 PostgreSQL 回环连接");
    };
    let target = (
        host.parse::<IpAddr>().expect("PG 回环地址无效"),
        config.get_ports().first().copied().unwrap_or(5432),
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("无法绑定测试回环端口");
    let original = unique_command();
    let mut child = Command::new(env::current_exe().expect("无法读取测试进程入口"));
    child.args(["--exact", CASE, "--nocapture"]);
    child.env(CHILD_COMMAND, original.as_str());
    child.env(
        NODE_DSN,
        relay_dsn(&config, listener.local_addr().expect("读取回环端口").port()),
    );
    let child = tokio::task::spawn_blocking(move || child.output());

    timeout(WAIT, async {
        let (client, _) = listener.accept().await.expect("未收到 Backend 数据库连接");
        let server = TcpStream::connect(target)
            .await
            .expect("无法连接隔离 PostgreSQL");
        withhold_confirmation_commit(client, server)
            .await
            .expect("未捕获确认 COMMIT 回执");
    })
    .await
    .expect("等待真实 PostgreSQL COMMIT 回执超时");
    let child = timeout(WAIT, child)
        .await
        .expect("等待 Backend 测试进程退出超时")
        .expect("Backend 测试任务退出异常")
        .expect("无法启动 Backend 测试进程");
    assert!(
        child.status.success(),
        "Backend 确认调用未报告 OutcomeUnknown"
    );

    let independent = FactorConfirmationService::from_env().expect("独立确认查询不可用");
    let confirmation = independent
        .observe_confirmation(&subject(), &original)
        .await
        .expect("独立观察未找到原确认");
    assert_eq!(confirmation.command_id(), &original);
    let expected = format!(
        "已发送确认的原因子提案 {}\n",
        confirmation.proposal_fingerprint()
    );
    assert!(
        child.stderr == expected.as_bytes(),
        "子进程发送的原提案与独立观察到的确认不符"
    );
}
