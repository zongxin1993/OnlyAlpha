use std::{
    io,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
};

use onlyalpha_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinSet,
};

use super::{
    confirmation_commit_reply::relay_dsn, isolated_config, research_novelty::ResearchFixture,
    research_operator::Operator, *,
};

mod publication_recheck;

pub(super) use publication_recheck::{missing_read, rejects_partial_backtest_preparation};

pub(super) async fn observes_absent() {
    let fixture = ResearchFixture::new().await;
    let mut operator = fixture.operator();
    let mut missing = fixture.request();
    missing["factor_confirmation_command_id"] = json!(unique_command().as_str());
    assert_eq!(
        operator
            .call("prepare_research", &missing)
            .await
            .unwrap_err()["code"],
        "MISSING_EVIDENCE"
    );
    let mut wrong_image = fixture.request();
    wrong_image["runtime_generation_fingerprint"] = json!("00".repeat(32));
    assert_eq!(
        operator
            .call("prepare_research", &wrong_image)
            .await
            .unwrap_err()["code"],
        "CONFLICT"
    );
    assert_eq!(
        operator
            .call(
                "observe_research_preparation",
                &json!({
                    "preparation_command_id":wrong_image["preparation_command_id"]
                })
            )
            .await
            .unwrap_err()["code"],
        "DENIED",
        "已知代际不匹配不得留下无法接续的预约"
    );

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let config = isolated_config();
    let mut disconnected = fixture.operator_through(role_endpoints(
        &config,
        listener.local_addr().unwrap().port(),
    ));
    let request = fixture.request();
    let (connection, response) = tokio::join!(
        timeout(WAIT, async { drop(listener.accept().await.unwrap()) }),
        disconnected.call("prepare_research", &request),
    );
    connection.expect("正式准备未连接因子读端");
    assert_eq!(response.unwrap_err()["code"], "UNAVAILABLE");
    disconnected.close().await;

    operator.call("prepare_research", &request).await.unwrap();
    let observed = observe(&mut operator, &request).await;
    assert_eq!(observed["state"], "NOT_ACCEPTED");
    assert!(observed["observed_at_unix_ms"].as_i64().is_some());
    operator.close().await;
    publication_recheck::rejects_unreadable_original_publication(&fixture).await;
    resumes_original_research_preparation(&fixture).await;
}

async fn resumes_original_research_preparation(fixture: &ResearchFixture) {
    let request = fixture.request();
    let (controller, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let (endpoint, reading, relay) = super::research_dataset::fault::hold_physical_read().await;
    let (mut writer, reached, proxy) = through_database_for(
        |settings| {
            let mut process = Command::new(required("ONLYALPHA_LINUX_RESEARCH_BIN_A"));
            process
                .envs(settings)
                .env("ONLYALPHA_CLICKHOUSE_URL", endpoint);
            Operator::spawn(&mut process, "onlyalpha-storage-operator")
        },
        Scenario::BeforeStatement,
        "off",
        b"UPDATE public.research_preparation SET revision=1,state='RUNNING',phase='FREEZING_INPUT'",
    )
    .await;
    let sent = writer.send("prepare_research", &request).await;
    let resume = timeout(WAIT, reading).await.unwrap().unwrap();
    // 全新 operator 的首个请求尚未进入预约写事务。这里只检查首次取得写权的时机，
    // 不要求已持有写权的常驻宿主放弃会话锁。探测锁随这一条查询结束自动释放。
    let available: bool = controller
        .query_one(
            "SELECT pg_catalog.pg_try_advisory_xact_lock(1329199301, 5)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(available, "等待 ClickHouse 分段时不应占用单写会话");
    resume.send(()).unwrap();
    let (received, result) = writer.receive().await;
    assert_eq!(received, sent);
    assert_eq!(result.unwrap_err()["code"], "UNAVAILABLE");
    assert_eq!(
        timeout(WAIT, reached).await.unwrap().unwrap(),
        Trace::Interrupted { raised: true },
    );
    writer.close().await;
    proxy.await.unwrap();
    relay.abort();
    assert!(relay.await.unwrap_err().is_cancelled());
    drop(controller);
    driver.await.unwrap().unwrap();

    let manual = super::backtest_preparation::accepted_manual().await;
    let mut cancel = json!({
        "preparation_command_id":manual["preparation_command_id"],
        "command_id":manual["input"]["backtest_command_id"],
        "cancellation_command_id":request["command_id"]
    });
    let mut reader = fixture.operator();
    let lookup = json!({"preparation_command_id":request["preparation_command_id"]});
    let original = reader
        .call("observe_research_preparation", &lookup)
        .await
        .unwrap();
    assert_eq!(original["state"], "ACCEPTED");
    assert_eq!(original["revision"], 0);
    assert_eq!(original["command_id"], request["command_id"]);
    assert!(original["outputs"].is_null());
    // 研究命令从 ACCEPTED 起已预约，其他准备的取消不得抢占。
    assert_eq!(
        reader
            .call("cancel_backtest_preparation", &cancel)
            .await
            .unwrap_err()["code"],
        "CONFLICT"
    );
    assert_eq!(
        reader
            .call("observe_research_preparation", &lookup)
            .await
            .unwrap(),
        original
    );
    let mut foreign = Operator::open(
        &std::path::PathBuf::from(required("ONLYALPHA_LINUX_RESEARCH_BIN_A")),
        "onlyalpha-storage-unrelated-observer",
    );
    for id in [
        lookup.clone(),
        json!({"preparation_command_id":unique_command().as_str()}),
    ] {
        assert_eq!(
            foreign
                .call("observe_research_preparation", &id)
                .await
                .unwrap_err()["code"],
            "DENIED"
        );
    }
    // 未获因子授权时，单独替换任一命令 ID 都不能探知其他主体的预约。
    let fresh = fixture.request();
    let mut missing = fresh.clone();
    missing["factor_confirmation_command_id"] = json!(unique_command().as_str());
    for (probe, code) in [(&fresh, "DENIED"), (&missing, "MISSING_EVIDENCE")] {
        let refused = foreign.call("prepare_research", probe).await.unwrap_err();
        assert_eq!(refused["code"], code);
        for field in ["preparation_command_id", "command_id"] {
            let mut occupied = probe.clone();
            occupied[field] = request[field].clone();
            assert_eq!(
                foreign
                    .call("prepare_research", &occupied)
                    .await
                    .unwrap_err(),
                refused
            );
        }
    }
    foreign.close().await;
    for field in ["preparation_command_id", "command_id"] {
        let mut occupied = fresh.clone();
        occupied[field] = request[field].clone();
        assert_eq!(
            reader
                .call("prepare_research", &occupied)
                .await
                .unwrap_err()["code"],
            "CONFLICT"
        );
    }
    assert_eq!(
        observe(&mut reader, &request).await["state"],
        "NOT_ACCEPTED"
    );
    assert_eq!(
        reader.call("admit_research", &request).await.unwrap_err()["code"],
        "MISSING_EVIDENCE"
    );
    let mut changed = request.clone();
    changed["forecast_bars"] = json!(2);
    assert_eq!(
        reader.call("prepare_research", &changed).await.unwrap_err()["code"],
        "CONFLICT"
    );
    let recovered = reader.call("prepare_research", &request).await.unwrap();
    assert_eq!(
        recovered["runtime_work_binding"]["actor"],
        "onlyalpha-storage-operator"
    );
    let ready = reader
        .call("observe_research_preparation", &lookup)
        .await
        .unwrap();
    assert_eq!(ready["state"], "READY");
    assert_eq!(ready["revision"], 2);
    assert_eq!(
        ready["accepted_fingerprint"],
        original["accepted_fingerprint"]
    );
    assert_eq!(ready["accepted_at"], original["accepted_at"]);
    assert_eq!(ready["outputs"], recovered);
    assert_eq!(
        reader
            .call("cancel_backtest_preparation", &cancel)
            .await
            .unwrap_err()["code"],
        "CONFLICT"
    );
    cancel["cancellation_command_id"] = json!(unique_command().as_str());
    assert_eq!(
        reader
            .call("cancel_backtest_preparation", &cancel)
            .await
            .unwrap()["state"],
        "CANCELLED"
    );
    assert_eq!(
        reader.call("prepare_research", &request).await.unwrap(),
        recovered
    );
    assert_eq!(
        observe(&mut reader, &request).await["state"],
        "NOT_ACCEPTED"
    );
    reader.close().await;
}

pub(super) async fn observes_held() {
    let fixture = ResearchFixture::new().await;
    let mut operator = fixture.operator();
    let request = fixture.prepare(&mut operator).await;
    let (mut client, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let tx = client.transaction().await.unwrap();
    // Scenario setup controls lock availability only; all business state was
    // prepared through the real application and is read by a different session.
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.product-command:' || $1::text, 0))",
        &[&request["command_id"].as_str().unwrap()],
    ).await.unwrap();
    assert_eq!(
        observe(&mut operator, &request).await["state"],
        "UNRESOLVED"
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        observe(&mut operator, &request).await["state"],
        "NOT_ACCEPTED"
    );
    drop(client);
    driver.await.unwrap().unwrap();
    operator.close().await;
}

pub(super) async fn lost_commit_reply() {
    let fixture = ResearchFixture::new().await;
    let request = prepared_request(&fixture).await;
    let (mut writer, reached, proxy) =
        through_database(&fixture, Scenario::AfterCommit, "off").await;
    let error = writer
        .call("admit_research", &request)
        .await
        .expect_err("Backend wrongly certified a lost COMMIT response");
    assert_eq!(error["code"], "OUTCOME_UNKNOWN");
    let trace = timeout(WAIT, reached)
        .await
        .expect("未观察到原受理 COMMIT 回执")
        .unwrap();
    assert!(matches!(trace, Trace::Interrupted { raised: true }));
    writer.close().await;
    proxy.abort();
    let mut observer = fixture.operator();
    let observed = observe(&mut observer, &request).await;
    assert_eq!(observed["state"], "ACCEPTED");
    assert_eq!(observed["receipt"]["command_id"], request["command_id"]);
    assert_eq!(
        observer.call("admit_research", &request).await.unwrap(),
        observed["receipt"]
    );
    observer.close().await;
}

pub(super) async fn interrupted_transaction() {
    let fixture = ResearchFixture::new().await;
    let request = prepared_request(&fixture).await;
    let (mut writer, reached, proxy) =
        through_database(&fixture, Scenario::BeforeCommit, "remote_apply").await;
    let error = writer
        .call("admit_research", &request)
        .await
        .expect_err("Backend wrongly certified an interrupted pre-COMMIT transaction");
    assert_eq!(error["code"], "UNAVAILABLE");
    let trace = timeout(WAIT, reached)
        .await
        .expect("未观察到原受理提交前屏障")
        .unwrap();
    assert!(matches!(trace, Trace::Interrupted { raised: false }));
    writer.close().await;
    proxy.abort();
    let mut observer = fixture.operator();
    assert_eq!(
        observe(&mut observer, &request).await["state"],
        "NOT_ACCEPTED"
    );
    observer.close().await;
}

pub(super) async fn preserves_session_durability() {
    for (session, raised, in_transaction) in
        [("off", true, "on"), ("remote_apply", false, "remote_apply")]
    {
        let fixture = ResearchFixture::new().await;
        let request = prepared_request(&fixture).await;
        let (mut writer, reached, proxy) =
            through_database(&fixture, Scenario::VerifyCommit, session).await;
        let receipt = writer.call("admit_research", &request).await.unwrap();
        writer.close().await;
        assert_eq!(
            timeout(WAIT, reached).await.unwrap().unwrap(),
            Trace::Committed {
                before: session.into(),
                raised,
                in_transaction: in_transaction.into(),
                restored: session.into(),
            }
        );
        proxy.await.unwrap();

        let mut observer = fixture.operator();
        assert_eq!(
            observe(&mut observer, &request).await,
            json!({"state":"ACCEPTED","receipt":receipt})
        );
        observer.close().await;
    }
}

pub(super) async fn rejects_unavailable_durability() {
    let fixture = ResearchFixture::new().await;
    let request = prepared_request(&fixture).await;
    let (mut writer, reached, proxy) =
        through_database(&fixture, Scenario::FsyncUnavailable, "on").await;
    assert_eq!(
        writer
            .call("admit_research", &request)
            .await
            .expect_err("Backend returned a receipt with noncompliant durability settings",)["code"],
        "UNAVAILABLE"
    );
    writer.close().await;
    assert_eq!(
        timeout(WAIT, reached).await.unwrap().unwrap(),
        Trace::DurabilityRejected,
    );
    proxy.await.unwrap();

    let mut observer = fixture.operator();
    assert_eq!(
        observe(&mut observer, &request).await["state"],
        "NOT_ACCEPTED"
    );
    observer.close().await;
}

async fn observe(operator: &mut Operator, request: &Value) -> Value {
    operator
        .call(
            "observe_run",
            &json!({"command_id":request["command_id"],"kind":"RESEARCH"}),
        )
        .await
        .expect("formal original-command observation failed")
}

async fn prepared_request(fixture: &ResearchFixture) -> Value {
    let mut operator = fixture.operator();
    let request = fixture.prepare(&mut operator).await;
    assert_eq!(
        operator
            .call("issue_research_novelty", &request)
            .await
            .unwrap()["outcome"],
        "ADMIT"
    );
    operator.close().await;
    request
}

#[derive(Clone, Copy)]
enum Scenario {
    BeforeStatement,
    BeforeCommit,
    AfterCommit,
    VerifyCommit,
    FsyncUnavailable,
}

#[derive(Debug, PartialEq, Eq)]
enum Trace {
    Interrupted {
        raised: bool,
    },
    Committed {
        before: String,
        raised: bool,
        in_transaction: String,
        restored: String,
    },
    DurabilityRejected,
}

fn role_endpoints(config: &Config, port: u16) -> [(&'static str, String); 3] {
    [
        NODE_DSN,
        "ONLYALPHA_POSTGRES_BUILDER_DSN",
        "ONLYALPHA_POSTGRES_READER_DSN",
    ]
    .map(|key| {
        let role: Config = required(key).parse().expect("原受理夹具角色 DSN 无效");
        assert_eq!(role.get_hosts(), config.get_hosts());
        assert_eq!(role.get_ports(), config.get_ports());
        assert_eq!(role.get_dbname(), config.get_dbname());
        (key, relay_dsn(&role, port))
    })
}

async fn through_database(
    fixture: &ResearchFixture,
    scenario: Scenario,
    synchronous_commit: &'static str,
) -> (
    Operator,
    oneshot::Receiver<Trace>,
    tokio::task::JoinHandle<()>,
) {
    through_database_for(
        |settings| fixture.operator_through(settings),
        scenario,
        synchronous_commit,
        b"INSERT INTO public.research_run",
    )
    .await
}

async fn through_database_for<T>(
    open: impl FnOnce([(&'static str, String); 3]) -> T,
    scenario: Scenario,
    synchronous_commit: &'static str,
    write_statement: &'static [u8],
) -> (T, oneshot::Receiver<Trace>, tokio::task::JoinHandle<()>) {
    let config = isolated_config();
    let [Host::Tcp(host)] = config.get_hosts() else {
        panic!("PostgreSQL must use loopback")
    };
    let target = (
        host.parse::<IpAddr>().unwrap(),
        config.get_ports().first().copied().unwrap_or(5432),
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let operator = open(role_endpoints(&config, port));
    let (notify, reached) = oneshot::channel();
    let proxy = tokio::spawn(async move {
        let mut sessions = JoinSet::new();
        loop {
            tokio::select! {
                incoming = listener.accept() => {
                    let (client, _) = incoming.unwrap();
                    sessions.spawn(async move {
                        relay(client, TcpStream::connect(target).await?, scenario, synchronous_commit, write_statement).await
                    });
                }
                Some(result) = sessions.join_next() => {
                    if let Ok(Ok(Some(trace))) = result {
                        let _ = notify.send(trace);
                        return;
                    }
                }
            }
        }
    });
    (operator, reached, proxy)
}

async fn relay(
    client: TcpStream,
    server: TcpStream,
    scenario: Scenario,
    synchronous_commit: &str,
    write_statement: &[u8],
) -> io::Result<Option<Trace>> {
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let began = std::time::Instant::now();
    let (mut request, mut response) = client.into_split();
    let (mut reply, mut query) = server.into_split();
    let size = request.read_u32().await?;
    if !(8..=65536).contains(&size) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut startup = vec![0; size as usize - 4];
    request.read_exact(&mut startup).await?;
    // Use the actual database startup settings without changing Backend DSN
    // policy or the running service's global configuration.
    if startup.pop() != Some(0) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    startup.extend_from_slice(b"options\0-c synchronous_commit=");
    startup.extend_from_slice(synchronous_commit.as_bytes());
    startup.extend_from_slice(b"\0\0");
    let mut startup_frame = Vec::with_capacity(4 + startup.len());
    startup_frame.extend_from_slice(&(startup.len() as u32 + 4).to_be_bytes());
    startup_frame.extend_from_slice(&startup);
    query.write_all(&startup_frame).await?;
    let run = AtomicBool::new(false);
    let raised = AtomicBool::new(false);
    // The driver prepares and executes each settings query before advancing.
    // Bind its DataRow to that query on this physical connection.
    const SESSION_SETTINGS: u8 = 1;
    const TRANSACTION_SETTINGS: u8 = 2;
    let settings_query = AtomicU8::new(0);
    let trace = Mutex::new(None);
    let send = async {
        loop {
            let (kind, bytes) = read_frame(&mut request).await?;
            if kind == b'P' || kind == b'Q' {
                let includes =
                    |content: &[u8]| bytes.windows(content.len()).any(|window| window == content);
                if includes(write_statement) {
                    if matches!(scenario, Scenario::BeforeStatement) {
                        return Ok(Some(Trace::Interrupted {
                            raised: raised.load(Ordering::Acquire),
                        }));
                    }
                    run.store(true, Ordering::Release);
                    eprintln!("原受理连接已发出 Run 写入，已用 {:?}", began.elapsed());
                }
                if includes(b"SET LOCAL synchronous_commit = 'on'") {
                    raised.store(true, Ordering::Release);
                }
                if includes(b"SELECT pg_catalog.current_setting('synchronous_commit')") {
                    settings_query.store(SESSION_SETTINGS, Ordering::Release);
                }
                if includes(b"SELECT pg_catalog.current_setting('fsync')") {
                    settings_query.store(TRANSACTION_SETTINGS, Ordering::Release);
                }
                if matches!(scenario, Scenario::BeforeCommit)
                    && run.load(Ordering::Acquire)
                    && includes(b"SET CONSTRAINTS ALL IMMEDIATE")
                {
                    eprintln!("已截断提交前约束核对，已用 {:?}", began.elapsed());
                    return Ok(Some(Trace::Interrupted {
                        raised: raised.load(Ordering::Acquire),
                    }));
                }
            }
            write_frame(&mut query, kind, &bytes).await?;
        }
    };
    let receive = async {
        let mut before = None;
        let mut in_transaction = None;
        let mut committed = false;
        let mut changed_fsync = false;
        loop {
            let (kind, mut bytes) = read_frame(&mut reply).await?;
            if kind == b'E'
                && let Some(code) = bytes
                    .split(|byte| *byte == 0)
                    .find_map(|field| field.strip_prefix(b"C"))
                    .filter(|code| code.len() == 5 && code.iter().all(u8::is_ascii_alphanumeric))
            {
                eprintln!(
                    "隔离 PostgreSQL SQLSTATE {}，已用 {:?}",
                    String::from_utf8_lossy(code),
                    began.elapsed()
                );
            }
            if kind == b'C' && bytes == b"COMMIT\0" && run.load(Ordering::Acquire) {
                committed = true;
                if matches!(scenario, Scenario::AfterCommit) {
                    eprintln!(
                        "已截留 PostgreSQL 的原 COMMIT 回执，已用 {:?}",
                        began.elapsed()
                    );
                    return Ok(Some(Trace::Interrupted {
                        raised: raised.load(Ordering::Acquire),
                    }));
                }
            }
            if kind == b'C'
                && bytes == b"ROLLBACK\0"
                && changed_fsync
                && !run.load(Ordering::Acquire)
                && !committed
            {
                *trace.lock().unwrap() = Some(Trace::DurabilityRejected);
            }
            if kind == b'D' {
                match (settings_query.swap(0, Ordering::AcqRel), scenario) {
                    (SESSION_SETTINGS, Scenario::VerifyCommit) => {
                        let setting = read_setting(&bytes, &[0, 1])?;
                        if committed {
                            *trace.lock().unwrap() = Some(Trace::Committed {
                                before: before.take().ok_or(io::ErrorKind::InvalidData)?,
                                raised: raised.load(Ordering::Acquire),
                                in_transaction: in_transaction
                                    .take()
                                    .ok_or(io::ErrorKind::InvalidData)?,
                                restored: setting,
                            });
                        } else {
                            before = Some(setting);
                        }
                    }
                    (TRANSACTION_SETTINGS, Scenario::VerifyCommit) => {
                        in_transaction =
                            Some(read_setting(&bytes, &[0, 3, 0, 0, 0, 1, 1, 0, 0, 0, 1, 1])?);
                    }
                    (TRANSACTION_SETTINGS, Scenario::FsyncUnavailable) => {
                        let _ = read_setting(&bytes, &[0, 3, 0, 0, 0, 1, 1, 0, 0, 0, 1, 1])?;
                        // Change only the reported fsync value for this admission.
                        // The real service and its global durability stay intact.
                        bytes[6] = 0;
                        changed_fsync = true;
                    }
                    _ => {}
                }
            }
            write_frame(&mut response, kind, &bytes).await?;
        }
    };
    let result: io::Result<Option<Trace>> = tokio::select! {
        result = send => result,
        result = receive => result,
    };
    match result {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            Ok(trace.into_inner().unwrap())
        }
        result => result,
    }
}

fn read_setting(row: &[u8], prefix: &[u8]) -> io::Result<String> {
    let field = row.strip_prefix(prefix).ok_or(io::ErrorKind::InvalidData)?;
    let (length, value) = field
        .split_at_checked(4)
        .ok_or(io::ErrorKind::InvalidData)?;
    if u32::from_be_bytes(length.try_into().unwrap()) as usize != value.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    String::from_utf8(value.to_vec()).map_err(|_| io::ErrorKind::InvalidData.into())
}

pub(super) async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<(u8, Vec<u8>)> {
    let tag = reader.read_u8().await?;
    let length = reader
        .read_u32()
        .await?
        .checked_sub(4)
        .filter(|bytes| *bytes <= 16 * 1024 * 1024)
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut bytes = vec![0; length as usize];
    reader.read_exact(&mut bytes).await?;
    Ok((tag, bytes))
}

pub(super) async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    tag: u8,
    data: &[u8],
) -> io::Result<()> {
    let mut frame = Vec::with_capacity(5 + data.len());
    frame.push(tag);
    frame.extend_from_slice(&(data.len() as u32 + 4).to_be_bytes());
    frame.extend_from_slice(data);
    writer.write_all(&frame).await
}

pub(super) async fn interrupt_manual_extension(binary: &std::path::Path, after_commit: bool) {
    let binary = binary.to_owned();
    let (scenario, query) = if after_commit {
        (Scenario::AfterCommit,&b"SELECT last_index FROM public.research_source_history_frontier WHERE singleton FOR UPDATE"[..])
    } else {
        (
            Scenario::BeforeStatement,
            &b"SELECT last_index FROM public.research_source_history_frontier WHERE singleton\0"[..],
        )
    };
    let (child, reached, relay) = through_database_for(
        |settings| {
            tokio::task::spawn_blocking(move || {
                Command::new(binary)
                    .args(["runtime-generation", "extend-manual-backtest"])
                    .env(
                        "ONLYALPHA_OPERATOR_SUBJECT_ID",
                        "onlyalpha-storage-operator",
                    )
                    .envs(settings)
                    .output()
                    .unwrap()
            })
        },
        scenario,
        "off",
        query,
    )
    .await;
    let result = timeout(WAIT, child).await.unwrap().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(matches!(
        timeout(WAIT, reached).await.unwrap().unwrap(),
        Trace::Interrupted { raised: true }
    ));
    relay.await.unwrap();
}

/// Cut one actual preparation transaction at the PostgreSQL protocol boundary.
pub(super) async fn interrupt_backtest_prepare(
    binary: &std::path::Path,
    request: &Value,
    committed: bool,
) {
    interrupt_backtest_operation(
        binary,
        "prepare_backtest",
        request,
        b"INSERT INTO public.research_preparation",
        committed,
    )
    .await
}

pub(super) async fn interrupt_backtest_operation(
    binary: &std::path::Path,
    operation: &str,
    request: &Value,
    write: &'static [u8],
    committed: bool,
) {
    let scenario = if committed {
        Scenario::AfterCommit
    } else {
        Scenario::BeforeCommit
    };
    let (mut operator, reached, relay) = through_database_for(
        |settings| {
            let mut process = std::process::Command::new(binary);
            process.envs(settings);
            Operator::spawn(&mut process, "onlyalpha-storage-operator")
        },
        scenario,
        "off",
        write,
    )
    .await;
    let error = operator
        .call(operation, request)
        .await
        .expect_err("故障后的调用不应返回成功");
    if committed {
        assert_eq!(error["code"], "OUTCOME_UNKNOWN");
    }
    assert!(matches!(
        timeout(WAIT, reached).await.unwrap().unwrap(),
        Trace::Interrupted { raised: true }
    ));
    operator.close().await;
    relay.abort();
}
