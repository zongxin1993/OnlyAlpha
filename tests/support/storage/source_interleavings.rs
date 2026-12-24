//! 业务视图只启动当前映像，独立签发方在指定屏障后执行冻结的来源决定。
use super::{
    WAIT,
    deployment_issuance::{BINARY, Pending},
    isolated_config, required,
    research_operator::Operator,
    unique_command,
};
use onlyalpha_json::{Value, json, parse_record};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tokio::time::timeout;
use tokio_postgres::{Client, NoTls, Transaction};

const ACTOR: &str = "onlyalpha-storage-operator";
const NO_PREPARATION: &str = "NO_PREPARATION_FOR_SUBJECT";

fn id() -> String {
    unique_command().as_str().to_owned()
}
fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_else(|| panic!("缺少字段 {key}"))
}
fn output(result: Output) -> Value {
    assert!(
        result.status.success(),
        "正式入口失败 {}",
        String::from_utf8_lossy(&result.stderr)
    );
    parse_record(result.stdout.trim_ascii_end(), 131_072).unwrap()
}

struct Deployment {
    namespace: String,
    context: Value,
}

fn read_context() -> (Value, String, String) {
    use std::{
        fs::File,
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let path = PathBuf::from(required("ONLYALPHA_STORAGE_TEST_PREPARATION_CONTEXT"));
    let directory = path.parent().unwrap();
    let id = super::preparation_context_id(directory);
    let mut files = directory.read_dir().unwrap();
    assert_eq!(files.next().unwrap().unwrap().path(), path);
    assert!(files.next().is_none());
    let mut file = File::options()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(&path)
        .unwrap();
    let meta = file.metadata().unwrap();
    assert!(meta.is_file() && meta.nlink() == 1 && meta.len() <= 131_072);
    assert_eq!(meta.uid(), rustix::process::geteuid().as_raw());
    assert_eq!(meta.mode() & 0o7777, 0o400);
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(131_073)
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes.len() as u64, meta.len());
    for after in [file.metadata().unwrap(), path.symlink_metadata().unwrap()] {
        assert_eq!(
            (after.dev(), after.ino(), after.ctime(), after.ctime_nsec()),
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        );
    }
    let digest = crate::sha256(&bytes);
    assert_eq!(path, directory.join(format!("{digest}.json")));
    let context = parse_record(&bytes, 131_072).unwrap();
    assert_eq!(
        onlyalpha_json::encode_record(&context, 131_072).unwrap(),
        bytes
    );
    assert_eq!(context["context_id"], id);
    assert_eq!(
        context["semantic_store_id"],
        required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")
    );
    assert_eq!(
        context["generation"],
        required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
    );
    let fixture = super::preparation_fixture();
    assert_eq!(context["release"], fixture["release_a"]);
    for (key, source) in [
        ("a", "recorded_a"),
        ("b", "recorded_b"),
        ("local", "csv"),
        ("query", "query"),
    ] {
        assert!(context[key].is_object());
        assert_eq!(context[key], fixture["sources"][source]);
    }
    for key in ["release", "generation"] {
        let hash = field(&context, key);
        assert!(
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }
    assert_eq!(context["origin"]["kind"], "MANUAL_STRATEGY");
    assert_eq!(context["peer_origin"]["kind"], "MANUAL_STRATEGY");
    assert_ne!(context["origin"], context["peer_origin"]);
    let peer = field(&context, "peer_subject")
        .strip_prefix("onlyalpha-storage-observer-")
        .unwrap();
    super::CommandId::parse(peer).unwrap();
    let request = &context["accepted_a"];
    let receipt = &context["receipt_a"];
    let command = field(request, "preparation_command_id");
    super::CommandId::parse(command).unwrap();
    let input = &request["input"];
    assert_eq!(input["schema_version"], 2);
    assert_eq!(input["profile"], "BTC_SPOT_NEXT_OPEN_BACKTEST_V1");
    assert_eq!(input["initialize_fresh_runtime"], false);
    let future = field(input, "backtest_command_id");
    assert_ne!(command, future);
    assert_eq!(receipt["command_id"], command);
    assert_eq!(
        receipt["runtime_work_id"],
        super::derived_run("BACKTEST", future)
    );
    assert_eq!(input["expected_active_generation"], context["generation"]);
    assert_eq!(input["release_manifest_fingerprint"], context["release"]);
    assert_eq!(input["origin"], context["origin"]);
    assert_eq!(input["source"], context["query"]);
    let accepted = json!({
        "schema_version":2,"contract":"ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V2",
        "semantic_store_id":context["semantic_store_id"],"owner":ACTOR,
        "command_id":command,"input":input,"runtime_work_id":receipt["runtime_work_id"],
        "accepted_at":receipt["accepted_at"]
    });
    assert_eq!(
        receipt["accepted_fingerprint"],
        crate::sha256(&onlyalpha_json::compact_bytes(&accepted))
    );
    (context, id, digest)
}

impl Deployment {
    fn open(context: Value) -> Self {
        assert_eq!(required("ONLYALPHA_LINUX_RESEARCH_BIN_A"), BINARY);
        assert_eq!(required("ONLYALPHA_SEMANTIC_STORE_ROOT"), "/owners");
        assert!(
            matches!(std::fs::symlink_metadata("/run/onlyalpha-deployment"), Err(e) if e.kind()==std::io::ErrorKind::NotFound)
        );
        Self {
            namespace: required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"),
            context,
        }
    }
    fn operator(&self) -> Operator {
        self.operator_for(ACTOR)
    }
    fn operator_for(&self, subject: &str) -> Operator {
        Operator::open(Path::new(BINARY), subject)
    }
    fn request(&self, source: &Value) -> Value {
        json!({"preparation_command_id":id(),"input":{"schema_version":2,"profile":"BTC_SPOT_NEXT_OPEN_BACKTEST_V1",
            "origin":self.context["origin"],"source":source,"release_manifest_fingerprint":self.context["release"],
            "expected_active_generation":self.context["generation"],"initialize_fresh_runtime":false,"backtest_command_id":id()}})
    }

    fn issuer_ready(&self, source: &Value, operation: &str, subject: &str, grant: bool) -> Pending {
        Pending::ready(
            "issuer",
            &[
                if grant {
                    "grant-backtest-source"
                } else {
                    "revoke-backtest-source"
                },
                operation,
                subject,
                field(source, "integration_id"),
                field(source, "integration_revision_fingerprint"),
                field(source, "source_id"),
                field(source, "environment"),
                field(source, "instrument_id"),
            ],
        )
    }
    fn decision(
        &self,
        child: Pending,
        operation: &str,
        source: &Value,
        subject: &str,
        allowed: bool,
    ) -> Value {
        let receipt = child.success();
        let observed = output(
            Command::new(BINARY)
                .args(["runtime-generation", "observe-backtest-source", operation])
                .env("ONLYALPHA_OPERATOR_SUBJECT_ID", subject)
                .output()
                .unwrap(),
        );
        assert_eq!(observed, receipt);
        assert_eq!(receipt["operation_id"], operation);
        assert_eq!(receipt["semantic_store_id"], self.namespace);
        assert_eq!(receipt["subject"], subject);
        assert_eq!(receipt["purpose"], "BACKTEST_PREPARATION");
        assert_eq!(receipt["authorized"], allowed);
        for key in [
            "integration_id",
            "integration_revision_fingerprint",
            "source_id",
            "environment",
            "instrument_id",
        ] {
            assert_eq!(receipt[key], source[key]);
        }
        assert_ne!(
            field(&receipt, "issuer_login"),
            isolated_config().get_user().unwrap()
        );
        receipt
    }
    fn set(&self, source: &Value, operation: &str, grant: bool) -> Value {
        self.set_for(source, operation, ACTOR, grant)
    }
    fn set_for(&self, source: &Value, operation: &str, subject: &str, grant: bool) -> Value {
        let mut child = self.issuer_ready(source, operation, subject, grant);
        child.start();
        self.decision(child, operation, source, subject, grant)
    }
}

async fn config(op: &mut Operator, original: &Value) -> Value {
    let result = op
        .call(
            "observe_data_source",
            &json!({"integration_id":original["integration_id"],
        "integration_revision_fingerprint":original["integration_revision_fingerprint"]}),
        )
        .await
        .unwrap();
    assert_eq!(result["publication"]["type_id"], "binance.spot.market_data");
    result["publication"]["command"]["configuration"].clone()
}
fn selection(revision: &Value) -> Value {
    let original = &revision["publication"];
    let profile = &original["installation"]["profile"];
    assert_eq!(profile["environment"], "GLOBAL");
    assert_eq!(profile["source_id"], "binance.spot.market_data.live");
    assert_eq!(original["type_id"], "binance.spot.market_data");
    assert_eq!(original["author"], ACTOR);
    json!({"integration_id":revision["integration_id"],"integration_revision_fingerprint":revision["integration_revision_fingerprint"],
        "expected_type_id":original["type_id"],"source_id":profile["source_id"],"environment":profile["environment"],"instrument_id":"BTCUSDT.BINANCE"})
}
async fn seal_source_sample(op: &mut Operator, source: &Value) {
    let result=op.call("import_frozen_bars",&json!({"integration_id":source["integration_id"],
        "integration_revision_fingerprint":source["integration_revision_fingerprint"],"instrument_id":"BTCUSDT.BINANCE",
        "minutes":1,"start_ms":1796083200000_i64,"end_ms":1796083320000_i64,
        "files":{"archive":"archive","checksum":"checksum","exchange_info":"exchange_info"}})).await.unwrap();
    assert!(result["seal_id"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(result["scope"]["start_ns"], 1_796_083_200_000_000_000_i64);
    assert_eq!(result["scope"]["end_ns"], 1_796_083_320_000_000_000_i64);
}
async fn fresh_source(op: &mut Operator, config: &Value) -> Value {
    let integration = id();
    op.call("register_data_source",&json!({"command_id":id(),"integration_id":integration,"type_id":"binance.spot.market_data"})).await.unwrap();
    let revision = op
        .call(
            "publish_data_source",
            &json!({"command_id":id(),"integration_id":integration,
        "expected_revision":null,"configuration":config}),
        )
        .await
        .unwrap();
    let source = selection(&revision);
    assert_eq!(source["integration_id"], integration);
    seal_source_sample(op, &source).await;
    source
}

/// The requested database login must be waiting on this fixture or the named business session.
async fn waiter(tx: &Transaction<'_>, login: &str, predecessor: Option<i32>) -> i32 {
    timeout(WAIT, async {
        loop {
            tx.query_one("SELECT pg_stat_clear_snapshot()", &[])
                .await
                .unwrap();
            let waits = tx
                .query(
                    "SELECT DISTINCT w.pid FROM pg_catalog.pg_locks w
                JOIN pg_catalog.pg_stat_activity a ON a.pid=w.pid
                WHERE NOT w.granted AND a.datname=current_database() AND a.usename::text=$1
                AND coalesce($2::integer, pg_backend_pid())=ANY(pg_blocking_pids(w.pid))",
                    &[&login, &predecessor],
                )
                .await
                .unwrap();
            if let [row] = waits.as_slice() {
                let pid: i32 = row.get(0);
                writeln!(
                    std::io::stderr().lock(),
                    "来源验收观察到锁等待 login={login} pid={pid} 前序业务会话={predecessor:?}"
                )
                .unwrap();
                return pid;
            }
            assert!(waits.is_empty(), "精确锁上存在未预期的多个请求");
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("未观察到指定登录和前序事务的 PostgreSQL 锁等待")
}

async fn hold_integration<'a>(client: &'a mut Client, source: &Value) -> Transaction<'a> {
    let tx = client.transaction().await.unwrap();
    tx.query_one(
        "SELECT integration_id FROM public.integration WHERE integration_id=$1::text::uuid FOR UPDATE",
        &[&field(source, "integration_id")],
    ).await.unwrap();
    tx
}

async fn verify_single_writer(
    host: &Deployment,
    client: &Client,
    primary: Operator,
    source: &Value,
) {
    let held: bool = client.query_one(
        "SELECT EXISTS (SELECT FROM pg_catalog.pg_locks
         WHERE locktype='advisory' AND database=(SELECT oid FROM pg_database WHERE datname=current_database())
           AND classid=1329199301::oid AND objid=5::oid AND objsubid=2
           AND mode='ExclusiveLock' AND granted AND pid<>pg_backend_pid())",
        &[],
    ).await.unwrap().get(0);
    assert!(held, "首个 Backend 必须实际持有单写会话租约");
    let request = host.request(source);
    let mut contender = host.operator();
    assert_eq!(
        contender
            .call("prepare_backtest", &request)
            .await
            .unwrap_err()["code"],
        "UNAVAILABLE"
    );
    assert_eq!(
        contender
            .call("observe_backtest_preparation", &request)
            .await
            .unwrap()["state"],
        NO_PREPARATION
    );
    primary.close().await;
    let result = contender.call("prepare_backtest", &request).await;
    contender.close().await;
    verify_result(host, &request, result, None).await;
}

async fn verify_subject_observation(host: &Deployment, client: &mut Client, source: &Value) {
    let peer = field(&host.context, "peer_subject");
    host.set_for(source, &id(), peer, true);
    let mut writer = host.operator();
    let mut observer = host.operator_for(peer);
    let mut baseline = host.request(source);
    baseline["input"]["origin"] = host.context["peer_origin"].clone();
    let empty = observer
        .call("observe_backtest_preparation", &baseline)
        .await
        .unwrap();
    assert_eq!(empty["state"], NO_PREPARATION);
    assert!(empty["observed_at_unix_ms"].as_i64().is_some());
    assert_eq!(empty.as_object().unwrap().len(), 2);
    let node = isolated_config().get_user().unwrap().to_owned();

    for same_preparation in [true, false] {
        let original = host.request(source);
        let mut query = baseline.clone();
        if same_preparation {
            query["preparation_command_id"] = original["preparation_command_id"].clone();
        } else {
            query["input"]["backtest_command_id"] =
                original["input"]["backtest_command_id"].clone();
        }
        let tx = hold_integration(client, source).await;
        let sent = writer.send("prepare_backtest", &original).await;
        waiter(&tx, &node, None).await;
        let pending = observer.call("observe_backtest_preparation", &query).await;
        tx.rollback().await.unwrap();
        let (received, outcome) = writer.receive().await;
        assert_eq!(received, sent);
        let receipt = outcome.unwrap();
        assert_eq!(
            writer
                .call("observe_backtest_preparation", &original)
                .await
                .unwrap(),
            json!({"state":"ACCEPTED","receipt":receipt})
        );
        let committed = observer
            .call("observe_backtest_preparation", &query)
            .await
            .unwrap();
        for scoped in [pending.unwrap(), committed] {
            assert_eq!(scoped["state"], empty["state"]);
            assert!(scoped["observed_at_unix_ms"].as_i64().is_some());
            assert_eq!(
                scoped.as_object().unwrap().len(),
                empty.as_object().unwrap().len()
            );
        }
    }

    writer.close().await;
    let peer_receipt = observer.call("prepare_backtest", &baseline).await.unwrap();
    assert_eq!(
        observer
            .call("observe_backtest_preparation", &baseline)
            .await
            .unwrap(),
        json!({"state":"ACCEPTED","receipt":peer_receipt})
    );
    observer.close().await;
    verify_source_authorization_isolation(host, source, peer).await;
}

async fn verify_source_authorization_isolation(host: &Deployment, binance: &Value, peer: &str) {
    let local = &host.context["local"];
    let mut local_request = host.request(local);
    local_request["input"]["origin"] = host.context["peer_origin"].clone();
    let mut binance_request = host.request(binance);
    binance_request["input"]["origin"] = host.context["peer_origin"].clone();

    let mut operator = host.operator_for(peer);
    assert_eq!(
        operator
            .call("prepare_backtest", &local_request)
            .await
            .unwrap_err()["code"],
        "DENIED"
    );
    operator.close().await;
    host.set_for(binance, &id(), peer, false);
    host.set_for(local, &id(), peer, true);

    let mut operator = host.operator_for(peer);
    assert_eq!(
        operator
            .call("observe_backtest_preparation", &local_request)
            .await
            .unwrap()["state"],
        NO_PREPARATION
    );
    let receipt = operator
        .call("prepare_backtest", &local_request)
        .await
        .unwrap();
    assert_eq!(
        operator
            .call("observe_backtest_preparation", &local_request)
            .await
            .unwrap(),
        json!({"state":"ACCEPTED","receipt":receipt})
    );
    assert_eq!(
        operator
            .call("prepare_backtest", &binance_request)
            .await
            .unwrap_err()["code"],
        "DENIED"
    );
    operator.close().await;
    host.set_for(local, &id(), peer, false);
    host.set_for(binance, &id(), peer, true);

    let mut observer = host.operator_for(peer);
    assert_eq!(
        observer
            .call("observe_backtest_preparation", &binance_request)
            .await
            .unwrap()["state"],
        NO_PREPARATION
    );
    observer.close().await;
}

async fn verify_result(
    host: &Deployment,
    req: &Value,
    result: Result<Value, Value>,
    error: Option<&str>,
) {
    let mut observer = host.operator();
    let observed = observer
        .call("observe_backtest_preparation", req)
        .await
        .unwrap();
    if let Some(error) = error {
        assert_eq!(result.unwrap_err()["code"], error);
        assert_eq!(observed["state"], NO_PREPARATION);
    } else {
        let receipt = result.unwrap();
        assert_eq!(observed["state"], "ACCEPTED");
        assert_eq!(observed["receipt"], receipt);
        assert_eq!(
            observer.call("prepare_backtest", req).await.unwrap(),
            receipt
        );
        assert_eq!(receipt["command_id"], req["preparation_command_id"]);
        assert!(receipt["runtime_work_id"].is_string());
        let mut reused = req.clone();
        reused["preparation_command_id"] = json!(id());
        assert_eq!(
            observer
                .call("observe_backtest_preparation", &reused)
                .await
                .unwrap_err()["code"],
            "DENIED"
        );
    }
    writeln!(
        std::io::stderr().lock(),
        "独立查回准备命令 {} 预约 {} 状态 {}",
        req["preparation_command_id"],
        req["input"]["backtest_command_id"],
        observed["state"]
    )
    .unwrap();
    observer.close().await;
}

async fn revoke_race(
    host: &Deployment,
    client: &mut Client,
    mut op: Operator,
    source: &Value,
    grant: &Value,
    prepare_first: bool,
) {
    let req = host.request(source);
    assert_eq!(
        op.call("observe_backtest_preparation", &req).await.unwrap()["state"],
        NO_PREPARATION
    );
    let operation = id();
    let mut child = host.issuer_ready(source, &operation, ACTOR, false);
    let node = isolated_config().get_user().unwrap().to_owned();
    let issuer = field(grant, "issuer_login");
    let (mut commands, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let command = commands.transaction().await.unwrap();
    let sent = if prepare_first {
        // 启动器就绪时签发映像尚未加载。在本次操作锁上确认签发事务已到达，
        // 再让准备方等待 Integration，避免用真实的行锁时限等待进程启动。
        command.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.backtest-source-operation:' || $1::text,0))",
            &[&operation],
        ).await.unwrap();
        child.start();
        let revoking = waiter(&command, issuer, None).await;
        let row = hold_integration(client, source).await;
        let sent = op.send("prepare_backtest", &req).await;
        // The preparation has taken its shared source lock and reached the Integration row.
        let preparing = waiter(&row, &node, None).await;
        command.rollback().await.unwrap();
        assert_eq!(waiter(&row, issuer, Some(preparing)).await, revoking);
        row.rollback().await.unwrap();
        sent
    } else {
        let key: i64 = client.query_one("SELECT hashtextextended(jsonb_build_array(
            'onlyalpha.backtest-source',$1::text::uuid,$2::text,$3::text::uuid,$4::text,$5::text,$6::text,$7::text,
            'BACKTEST_PREPARATION')::text,0)",&[&host.namespace,&ACTOR,&field(source,"integration_id"),
            &field(source,"integration_revision_fingerprint"),&field(source,"source_id"),&field(source,"environment"),
            &field(source,"instrument_id")]).await.unwrap().get(0);
        command.query_one("SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.product-command:' || $1::text,0))",
            &[&field(&req,"preparation_command_id")]).await.unwrap();
        let scope = client.transaction().await.unwrap();
        scope
            .query_one("SELECT pg_advisory_xact_lock($1)", &[&key])
            .await
            .unwrap();
        child.start();
        waiter(&scope, issuer, None).await;
        let sent = op.send("prepare_backtest", &req).await;
        waiter(&command, &node, None).await;
        // Both real transactions have started. PostgreSQL grants the exact scope
        // to the queued issuer before our next transaction can acquire it again.
        scope.rollback().await.unwrap();
        let after_decision = client.transaction().await.unwrap();
        after_decision
            .query_one("SELECT pg_advisory_xact_lock($1)", &[&key])
            .await
            .unwrap();
        command.rollback().await.unwrap();
        // The request finishes its ordinary strategy checks before reaching the
        // original source scope. The issuer's committed decision is checked below.
        waiter(&after_decision, &node, None).await;
        after_decision.rollback().await.unwrap();
        sent
    };
    drop(commands);
    driver.await.unwrap().unwrap();
    let (received, result) = op.receive().await;
    assert_eq!(sent, received);
    let revoked = host.decision(child, &operation, source, ACTOR, false);
    assert_eq!(
        revoked["revision"].as_i64().unwrap(),
        grant["revision"].as_i64().unwrap() + 1
    );
    assert_eq!(host.set(source, &operation, false), revoked);
    assert_eq!(
        op.call("prepare_backtest", &host.request(source))
            .await
            .unwrap_err()["code"],
        "DENIED"
    );
    op.close().await;
    if prepare_first {
        verify_result(host, &req, result, None).await;
        host.set(source, &id(), true);
    } else {
        let mut observer = host.operator();
        assert_eq!(
            observer
                .call("observe_backtest_preparation", &req)
                .await
                .unwrap_err()["code"],
            "DENIED"
        );
        observer.close().await;
        // Restore the exact grant before using the independent no-reservation observation.
        host.set(source, &id(), true);
        verify_result(host, &req, result, Some("DENIED")).await;
    }
}

async fn integration_race(
    host: &Deployment,
    client: &mut Client,
    mut op: Operator,
    source: &Value,
    b: Option<&Value>,
    prepare_first: bool,
) {
    let req = host.request(source);
    assert_eq!(
        op.call("observe_backtest_preparation", &req).await.unwrap()["state"],
        NO_PREPARATION
    );
    let mut mutation = json!({"command_id":id(),"integration_id":source["integration_id"],"expected_revision":source["integration_revision_fingerprint"]});
    let action = if let Some(cfg) = b {
        mutation["configuration"] = cfg.clone();
        "publish_data_source"
    } else {
        "disable_data_source"
    };
    let tx = hold_integration(client, source).await;
    let node = isolated_config().get_user().unwrap().to_owned();
    let (prep, change) = if prepare_first {
        let prep = op.send("prepare_backtest", &req).await;
        waiter(&tx, &node, None).await;
        (prep, op.send(action, &mutation).await)
    } else {
        let change = op.send(action, &mutation).await;
        waiter(&tx, &node, None).await;
        (op.send("prepare_backtest", &req).await, change)
    };
    // This declared read request is rejected during field validation. Receiving it
    // proves the real operator has dispatched past both in-flight request frames.
    let fence = op.send("observe_data_source", &json!({})).await;
    let (received, reply) = op.receive().await;
    assert_eq!(received, fence);
    assert_eq!(reply.unwrap_err()["code"], "INVALID");
    tx.rollback().await.unwrap();
    let mut replies = BTreeMap::new();
    for _ in 0..2 {
        let (id, result) = op.receive().await;
        assert!(replies.insert(id, result).is_none());
    }
    let changed = replies.remove(&change).unwrap().unwrap();
    let result = replies.remove(&prep).unwrap();
    assert_eq!(changed["integration_id"], source["integration_id"]);
    assert_eq!(op.call(action, &mutation).await.unwrap(), changed);
    assert_eq!(
        op.call("prepare_backtest", &host.request(source))
            .await
            .unwrap_err()["code"],
        "CONFLICT"
    );
    op.close().await;
    verify_result(
        host,
        &req,
        result,
        if prepare_first {
            None
        } else {
            Some("CONFLICT")
        },
    )
    .await;
    if let Some(config) = b {
        assert_eq!(changed["publication"]["command"]["configuration"], *config);
        let target = selection(&changed);
        assert_ne!(
            target["integration_revision_fingerprint"],
            source["integration_revision_fingerprint"]
        );
        let next = host.request(&target);
        let mut op = host.operator();
        seal_source_sample(&mut op, &target).await;
        assert_eq!(
            op.call("prepare_backtest", &next).await.unwrap_err()["code"],
            "DENIED"
        );
        host.set(&target, &id(), true);
        assert_eq!(
            op.call("observe_backtest_preparation", &next)
                .await
                .unwrap()["state"],
            NO_PREPARATION
        );
        let accepted = op.call("prepare_backtest", &next).await;
        op.close().await;
        verify_result(host, &next, accepted, None).await;
    }
}

pub(super) async fn verify() {
    let (context, context_id, digest) = read_context();
    let host = Deployment::open(context);
    let mut op = host.operator();
    let original = op
        .call("observe_backtest_preparation", &host.context["accepted_a"])
        .await
        .unwrap();
    assert_eq!(original["state"], "ACCEPTED");
    assert_eq!(original["receipt"], host.context["receipt_a"]);
    let a = config(&mut op, &host.context["a"]).await;
    let b = config(&mut op, &host.context["b"]).await;
    let mut expected = a.clone();
    assert_ne!(expected["timeout_ns"], b["timeout_ns"]);
    expected["timeout_ns"] = b["timeout_ns"].clone();
    assert_eq!(expected, b);
    op.close().await;
    let (mut client, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    for prepare_first in [false, true] {
        for switch in [false, true] {
            let mut op = host.operator();
            let source = fresh_source(&mut op, &a).await;
            let grant = host.set(&source, &id(), true);
            if !switch {
                revoke_race(&host, &mut client, op, &source, &grant, prepare_first).await;
                op = host.operator();
            }
            integration_race(
                &host,
                &mut client,
                op,
                &source,
                switch.then_some(&b),
                prepare_first,
            )
            .await;
        }
    }
    let mut writer = host.operator();
    let source = fresh_source(&mut writer, &a).await;
    host.set(&source, &id(), true);
    verify_single_writer(&host, &client, writer, &source).await;
    verify_subject_observation(&host, &mut client, &source).await;
    drop(client);
    driver.await.unwrap().unwrap();
    super::deployment_issuance::verify(&host.namespace, &host.context).await;
    super::report(format_args!("preparation rechecked {context_id} {digest}"));
}
