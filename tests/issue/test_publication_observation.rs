#[tokio::test]
async fn storage_publication_observes_missing_and_busy_original() {
    use onlyalpha::publication::{self, Error, Observation};
    use tokio_postgres::{Transaction, error::SqlState};

    async fn denied(tx: &Transaction<'_>, sql: &str) {
        tx.batch_execute("SAVEPOINT probe").await.unwrap();
        let error = tx.execute(sql, &[]).await.expect_err("越权操作成功");
        assert_eq!(
            error.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{sql}"
        );
        tx.batch_execute("ROLLBACK TO SAVEPOINT probe; RELEASE SAVEPOINT probe")
            .await
            .unwrap();
    }

    async fn rejected_orphan(
        tx: &Transaction<'_>,
        statement: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) {
        tx.batch_execute("SAVEPOINT orphan").await.unwrap();
        let error = tx
            .execute(statement, params)
            .await
            .expect_err("缺少冻结原件仍可写入");
        assert_eq!(error.code(), Some(&SqlState::FOREIGN_KEY_VIOLATION));
        tx.batch_execute("ROLLBACK TO SAVEPOINT orphan; RELEASE SAVEPOINT orphan")
            .await
            .unwrap();
    }

    let database = required(DATABASE);
    let configs = [
        NODE_DSN,
        "ONLYALPHA_POSTGRES_BUILDER_DSN",
        "ONLYALPHA_POSTGRES_READER_DSN",
    ]
    .map(|key| postgres_fixture::fixture_config(&database, key));
    postgres_fixture::verify_logins(&configs);
    let [node, _, reader] = configs;
    let (mut node, connection) = timeout(WAIT, node.connect(NoTls))
        .await
        .expect("等待控制连接超时")
        .unwrap_or_else(|_| panic!("无法建立控制连接"));
    let node_driver = tokio::spawn(connection);
    let actor = subject();
    let runs =
        [RunCommandKind::Research, RunCommandKind::Backtest].map(|kind| (kind, unique_command()));

    // 只占用原单写锁。独立读者仍能报告缺证，恢复者不能据此签发未发布证明。
    let lock = node.transaction().await.unwrap();
    assert!(
        lock.query_one("SELECT pg_try_advisory_xact_lock(1329199301,5)", &[])
            .await
            .unwrap()
            .get::<_, bool>(0),
        "隔离测试库已有写者"
    );
    for (kind, id) in &runs {
        assert_eq!(
            publication::read(&actor, *kind, id).await.err(),
            Some(Error::MissingEvidence),
            "{kind:?} 缺少冻结绑定"
        );
        assert_eq!(
            publication::observe_readonly(&actor, *kind, id).await.err(),
            Some(Error::MissingEvidence),
            "{kind:?} 缺失作业不能当作已有作业的未决快照"
        );
        assert!(
            matches!(
                publication::observe(&actor, *kind, id).await.unwrap(),
                Observation::Unresolved
            ),
            "{kind:?} 写锁争用时只能保持未决"
        );
    }
    lock.rollback().await.unwrap();
    for (kind, id) in &runs {
        assert_eq!(
            publication::observe(&actor, *kind, id).await.err(),
            Some(Error::MissingEvidence),
            "{kind:?} 取得写锁后仍须查证原 Run"
        );
    }

    // 以真实身份执行零行写入。即使意外放行，也不会创建或改动任何正式事实。
    let (mut reader, connection) = timeout(WAIT, reader.connect(NoTls))
        .await
        .expect("等待读者连接超时")
        .unwrap_or_else(|_| panic!("无法建立读者连接"));
    let reader_driver = tokio::spawn(connection);
    let read = reader.transaction().await.unwrap();
    let publish = node.transaction().await.unwrap();
    let publisher_role = "SET LOCAL ROLE onlyalpha_job_publisher";
    denied(&read, publisher_role).await;
    read.batch_execute("SET LOCAL ROLE onlyalpha_job_reader")
        .await
        .unwrap();
    publish.batch_execute(publisher_role).await.unwrap();
    // 执行生产 SQL，绑定不存在的 Run。外键必须拦住孤立正文，收尾不能凭空产生赢家。
    for (kind, run) in &runs {
        let (_, job) = claim_sql::tables(*kind);
        let id = run.as_str();
        let attempt = unique_command();
        let worker = unique_command();
        let digest = sha256(b"{}");
        rejected_orphan(
            &publish,
            publication_sql::INSERT_MEMBER,
            &[
                &job,
                &id,
                &"causal_evidence",
                &r#"{"key":"causal_evidence"}"#,
                &"{}",
                &digest,
            ],
        )
        .await;
        rejected_orphan(
            &publish,
            publication_sql::INSERT_PUBLICATION,
            &[
                &job,
                &id,
                &attempt.as_str(),
                &worker.as_str(),
                &1_i32,
                &1_i64,
                &digest,
                &digest,
                &"{}",
            ],
        )
        .await;
        let owner = lease::Identity {
            kind: *kind,
            run: id,
            attempt: attempt.as_str(),
            worker: worker.as_str(),
            number: 1,
            revision: 1,
            state: "RUNNING",
            fence: 1,
        };
        assert!(
            publish
                .query_opt(&owner.finish_sql(), &owner.args())
                .await
                .unwrap()
                .is_none()
        );
        let now = std::time::SystemTime::now();
        assert_eq!(
            publish
                .execute(
                    &publication_sql::finish_run(*kind),
                    &[
                        &id,
                        &1_i64,
                        &now,
                        &digest,
                        &digest,
                        &digest,
                        &attempt.as_str(),
                        &now
                    ]
                )
                .await
                .unwrap(),
            0
        );
    }
    for table in ["job_frozen_binding", "job_result_member", "job_publication"] {
        let insert = format!("INSERT INTO public.{table}(job_kind) SELECT 'RESEARCH' WHERE FALSE");
        denied(&read, &insert).await;
        assert_eq!(publish.execute(&insert, &[]).await.unwrap(), 0);
        denied(&publish, &format!("DELETE FROM public.{table} WHERE FALSE")).await;
        denied(
            &publish,
            &format!("UPDATE public.{table} SET job_kind=job_kind WHERE FALSE"),
        )
        .await;
    }
    read.rollback().await.unwrap();
    publish.rollback().await.unwrap();
    drop((reader, node));
    for driver in [reader_driver, node_driver] {
        timeout(WAIT, driver)
            .await
            .expect("等待夹具连接退出超时")
            .expect("夹具驱动异常退出")
            .expect("夹具连接出错");
    }
}
