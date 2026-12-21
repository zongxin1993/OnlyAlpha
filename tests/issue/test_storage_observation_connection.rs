#[tokio::test]
async fn storage_admission_observation_rejects_connection_failure() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("无法绑定隔离回环端口");
    let port = listener.local_addr().expect("无法查询回环端口").port();
    let database = required(DATABASE);
    let mut child = Command::new(env::current_exe().expect("无法查询测试入口"));
    child.args(["--exact", DENIED_CASE, "--nocapture"]);
    for (key, user) in [
        (NODE_DSN, "observation_node"),
        ("ONLYALPHA_POSTGRES_BUILDER_DSN", "observation_builder"),
        ("ONLYALPHA_POSTGRES_READER_DSN", "observation_reader"),
    ] {
        child.env(
            key,
            format!("host=127.0.0.1 port={port} dbname={database} user={user} sslmode=disable"),
        );
    }
    let result = tokio::task::spawn_blocking(move || child.output());
    // Confirm a real attempt by the backend driver before closing the stream.
    let (stream, _) = timeout(WAIT, listener.accept())
        .await
        .expect("Backend 未连接至隔离回环端口")
        .expect("无法接收 Backend 连接");
    drop(stream);
    drop(listener);
    let result = timeout(WAIT, result)
        .await
        .expect("等待 Backend 退出超时")
        .expect("隔离测试任务异常退出")
        .expect("无法运行隔离测试进程");
    assert_eq!(result.status.code(), Some(101));
    let expected = format!("Backend 观察失败 {:?}", AdmissionError::Unavailable);
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .lines()
            .any(|line| line == expected),
        "连接失败应由公开查询报告 Unavailable",
    );
}
