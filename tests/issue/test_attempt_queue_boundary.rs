#[tokio::test]
async fn storage_observes_queue_boundary() {
    let _stage = super::Stage::start("observe");
    let queue = timeout(WAIT, Queue::open()).await.unwrap();
    queue.writer(0).await;
    let row = queue
        .client
        .query_one(
            "SELECT current_database()::text, NOT EXISTS (
            SELECT FROM pg_catalog.pg_stat_activity
            WHERE datname=current_database() AND pid<>pg_backend_pid() AND usename IS NOT NULL
         )",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, &str>(0), required(super::DATABASE));
    assert!(row.get::<_, bool>(1), "存在未退出的测试会话");
    let store = required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID");
    let count = queue.baseline.len();
    super::report(format_args!("snapshot {store} {count}"));
    let closure = std::fs::read_to_string("/artifacts/handoff-A.closure").unwrap();
    if let Some(raw) = closure
        .lines()
        .find_map(|line| line.strip_prefix("diagnostic_scope="))
    {
        let scope = parse_record(raw.as_bytes(), 4096).unwrap();
        for job in super::runtime_generation::diagnostic_jobs(scope["purpose"].as_str().unwrap()) {
            let preparation = job["preparation_command_id"].as_str().unwrap();
            super::CommandId::parse(preparation).expect("准备命令不是规范 UUID4");
            assert_ne!(preparation, job["command_id"].as_str().unwrap());
            assert!(
                queue.baseline.values().all(|entry| entry.3 != preparation),
                "准备命令与历史作业命令冲突"
            );
            let used = queue.consumed(&job).await;
            super::report(format_args!(
                "allocation {} {} {}",
                job["role"].as_str().unwrap(),
                job["command_id"].as_str().unwrap(),
                u8::from(used)
            ));
        }
    }
    for ((kind, run), (state, revision, attempts, command)) in &queue.baseline {
        let digest = super::sha256(format!("{state}\0{revision}\0{attempts}").as_bytes());
        super::report(format_args!("row {kind} {run} {command} {digest}"));
    }
    queue.close().await;
    super::report(format_args!("end {store} {count}"));
}
