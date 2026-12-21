//! 受理进程只观察业务结果。独立部署进程与管理员夹具由外层按具名步骤调度。
use super::{
    DATABASE, NODE_DSN, WAIT, isolated_config, required, research_operator::Operator,
    unique_command,
};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use std::{
    fs,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tokio::time::timeout;
use tokio_postgres::{Client, Config, IsolationLevel, NoTls, config::Host, error::SqlState};

pub(super) const BINARY: &str = "/artifacts/OnlyAlpha-A";
const ACTOR: &str = "onlyalpha-storage-operator";
const RELEASE_DIRECTORY: &str = "runtime/backtest-release-manifests";
const CONFIG_LIMIT: usize = 16 * 1024;
const UNAVAILABLE: &str = "RESEARCH_RUNTIME_UNAVAILABLE";
const MISSING: &str = "RESEARCH_RUNTIME_ORIGINAL_MISSING";

fn read_message() -> Value {
    let mut data = Vec::new();
    io::stdin()
        .lock()
        .take(262145)
        .read_until(b'\n', &mut data)
        .unwrap();
    assert_eq!(data.pop(), Some(b'\n'));
    parse_record(&data, 262143).expect("独立执行方未返回有效回执")
}

fn request(message: Value) -> Value {
    let bytes = encode_record(&message, 16384).unwrap();
    let mut output = io::stderr().lock();
    output.write_all(b"ONLYALPHA_ISSUANCE ").unwrap();
    output.write_all(&bytes).unwrap();
    output.write_all(b"\n").unwrap();
    drop(output);
    read_message()
}

/// 每次只有一项待执行操作。START 不能更改已就绪的命令。
pub(super) struct Pending {
    started: bool,
}
impl Pending {
    pub(super) fn ready(role: &str, args: &[&str]) -> Self {
        assert_eq!(request(json!(["ready", role, args])), "READY");
        Self { started: false }
    }
    pub(super) fn start(&mut self) {
        assert!(!self.started);
        assert_eq!(request(json!(["start"])), "STARTED");
        self.started = true;
    }
    fn run(role: &str, args: &[&str]) -> Self {
        let mut pending = Self::ready(role, args);
        pending.start();
        pending
    }
    fn finish(self) -> Value {
        assert!(self.started);
        request(json!(["finish"]))
    }
    pub(super) fn success(self) -> Value {
        let result = self.finish();
        assert_eq!(result["code"], 0);
        assert!(result["receipt"].is_object());
        result["receipt"].clone()
    }
    fn denied(self, code: &str) {
        assert_eq!(self.finish(), json!({"code":1,"error":code}));
    }
}
pub(super) async fn verify(namespace: &str, context: &Value) {
    let _stage = super::Stage::start("issuance");
    let fixture = Fixture::open(namespace);
    let (oracle, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let registration = oracle
        .query_one(
            "SELECT login_oid::text, login_name::text, subject_id FROM public.backtest_deployment_issuer
             WHERE semantic_store_id = $1::text::uuid AND enabled",
            &[&namespace],
        )
        .await
        .unwrap();
    let oid: u32 = registration.get::<_, &str>(0).parse().unwrap();
    let login: &str = registration.get(1);
    let issuer_subject: &str = registration.get(2);
    let counts = authority_counts(&oracle, namespace).await;
    let files = fixture.releases();
    let original = fixture.read_release(field(context, "release"));
    assert_eq!(original["schema_version"], 3);
    assert_eq!(original["contract"], "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V3");
    assert_eq!(
        original["runtime_generation_fingerprint"],
        context["generation"]
    );
    let release = ["issue-backtest-release", field(context, "generation")];
    let original_request = &context["accepted_a"];
    let original_receipt = &context["receipt_a"];
    assert_eq!(
        original_request["input"]["release_manifest_fingerprint"],
        context["release"]
    );
    let source = &context["query"];

    assert_eq!(
        request(json!(["registration", oid, login, issuer_subject])),
        "MATCH"
    );
    let mut application_logins = std::collections::BTreeSet::new();
    for (key, capability, access) in [
        (NODE_DSN, "onlyalpha_node_control", "USAGE"),
        (
            "ONLYALPHA_POSTGRES_BUILDER_DSN",
            "onlyalpha_factor_builder",
            "SET",
        ),
        (
            "ONLYALPHA_POSTGRES_READER_DSN",
            "onlyalpha_job_reader",
            "SET",
        ),
    ] {
        let role = required(key)
            .parse::<Config>()
            .ok()
            .expect("测试角色连接配置无效");
        assert!(application_logins.insert(role.get_user().unwrap().to_owned()));
        verify_application_login(&role, &fixture.database, login, capability, access).await;
        let operation = unique_command();
        let grant = source_args(operation.as_str(), source);
        for args in [&release[..], &grant[..]] {
            Pending::run(key, args).denied(UNAVAILABLE);
        }
        fixture.assert_source_absent(operation.as_str());
    }
    assert_eq!(authority_counts(&oracle, namespace).await, counts);
    assert_eq!(fixture.releases(), files);
    let operation = unique_command();
    let grant = source_args(operation.as_str(), source);
    let mut denied = Pending::ready("issuer", &grant);
    let blocker = lock("registration_lock");
    denied.start();
    wait_for_issuer(&oracle, login, blocker).await;
    assert_eq!(request(json!(["disable"])), "DISABLED");
    denied.denied("BACKTEST_DEPLOYMENT_ISSUER_DENIED");
    Pending::run("issuer", &release).denied(UNAVAILABLE);
    fixture.assert_source_absent(operation.as_str());
    assert_eq!(fixture.read_release(field(context, "release")), original);
    let mut observer = fixture.operator();
    let receipt = observer
        .call("observe_backtest_preparation", original_request)
        .await
        .unwrap();
    assert_eq!(receipt["state"], "ACCEPTED");
    assert_eq!(&receipt["receipt"], original_receipt);
    observer.close().await;
    assert_eq!(request(json!(["restore"])), "RESTORED");
    assert_eq!(fixture.read_release(field(context, "release")), original);
    assert_eq!(authority_counts(&oracle, namespace).await, counts);
    assert_eq!(fixture.releases(), files);
    for invalid in [
        "swapped",
        "incomplete",
        "fuel",
        "product",
        "fee",
        "period",
        "imprecise",
        "extra",
    ] {
        Pending::run(invalid, &release).denied("BACKTEST_MARKET_RULE_INSTALLATION_INVALID");
    }
    assert_eq!(authority_counts(&oracle, namespace).await, counts);
    assert_eq!(fixture.releases(), files);
    let mut interrupted = Pending::ready("issuer", &release);
    let blocker = lock("publication_lock");
    interrupted.start();
    let writing = wait_for_issuer(&oracle, login, blocker).await;
    // The application publishes its file before attempting to insert the PostgreSQL proof.
    let all = fixture.releases();
    let new = all
        .iter()
        .filter(|name| !files.contains(name))
        .collect::<Vec<_>>();
    assert_eq!(new.len(), 1);
    let fingerprint = new[0].strip_suffix(".json").unwrap();
    assert_digest(fingerprint);
    let original_bytes = fs::read(fixture.owner.join(RELEASE_DIRECTORY).join(new[0])).unwrap();
    let candidate = parse_record(&original_bytes, 131_072).unwrap();
    assert_eq!(candidate["schema_version"], 3);
    assert_eq!(candidate["contract"], "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V3");
    assert_eq!(candidate["execution_market"], original["execution_market"]);
    assert_eq!(candidate["simulation"], original["simulation"]);
    assert_ne!(
        candidate["market_rule"]["rule_version"],
        original["market_rule"]["rule_version"]
    );
    assert_eq!(candidate["release_manifest_fingerprint"], fingerprint);
    assert_eq!(
        candidate["runtime_generation_fingerprint"],
        context["generation"]
    );
    assert_eq!(request(json!(["interrupt", writing])), "INTERRUPTED");
    interrupted.denied(UNAVAILABLE);
    assert_eq!(authority_counts(&oracle, namespace).await, counts);
    assert_error(fixture.observe(fingerprint), MISSING);
    let operations = [unique_command(), unique_command()];
    assert_eq!(
        request(json!([
            "snapshots",
            fingerprint,
            operations[0].as_str(),
            operations[1].as_str()
        ])),
        "SNAPSHOTS"
    );
    for operation in operations {
        fixture.assert_source_absent(operation.as_str());
    }
    assert_eq!(authority_counts(&oracle, namespace).await, counts);
    assert_error(fixture.observe(fingerprint), MISSING);
    Pending::run("withhold", &release).denied("RUNTIME_GENERATION_OUTCOME_UNKNOWN");
    let read_back = fixture.read_release(fingerprint);
    assert_eq!(read_back, candidate);
    let retry = Pending::run("issuer", &release).success();
    assert_eq!(retry, read_back);
    assert_eq!(
        authority_counts(&oracle, namespace).await,
        (counts.0 + 1, counts.1)
    );
    assert_eq!(
        fs::read(fixture.owner.join(RELEASE_DIRECTORY).join(new[0])).unwrap(),
        original_bytes
    );
    drop(oracle);
    driver.await.unwrap().unwrap();
}

fn lock(action: &str) -> i32 {
    let pid = i32::try_from(request(json!([action])).as_i64().unwrap()).unwrap();
    assert!(pid > 0);
    pid
}

// 在断网的独立部署视图中核对专用原件。仅回传非秘密的回环监听端口。
pub(super) fn verify_role_inputs() {
    let input = read_message();
    let mut deployment_password = None;
    let mut port = None;
    for name in ["issuer", "node", "builder", "reader", "withhold"] {
        let path = Path::new("/run/onlyalpha-deployment").join(format!("{name}.json"));
        let bytes = fs::read(path).unwrap();
        let record = parse_record(&bytes, CONFIG_LIMIT).expect("部署原件格式错误");
        assert_eq!(record.as_object().unwrap().len(), 4);
        for key in ["subject", "database", "semantic_store_id"] {
            assert!(field(&record, key) == field(&input, key));
        }
        if matches!(name, "node" | "builder" | "reader") {
            let digest = crate::sha256(field(&record, "dsn").as_bytes());
            assert!(digest == field(&input["bindings"], name));
        }
        let config = field(&record, "dsn")
            .parse::<Config>()
            .ok()
            .expect("部署连接配置无效");
        assert!(config.get_dbname() == Some(field(&input, "database")));
        assert!(config.get_user() == Some(field(&input["logins"], name)));
        assert_eq!(config.get_hosts(), &[Host::Tcp("127.0.0.1".into())]);
        assert!(config.get_hostaddrs().is_empty() && config.get_options().is_none());
        assert_eq!(
            config.get_ssl_mode(),
            tokio_postgres::config::SslMode::Disable
        );
        let password = config
            .get_password()
            .filter(|p| !p.is_empty())
            .expect("未投递本次登录");
        if name == "withhold" {
            let [listener] = config.get_ports() else {
                panic!("缺少独立故障端口")
            };
            assert!(*listener >= 49152);
            assert!(deployment_password.as_deref() == Some(password));
            port = Some(*listener);
        } else {
            assert_eq!(config.get_ports(), &[25433]);
            if name == "issuer" {
                deployment_password = Some(password.to_vec());
            }
        }
    }
    writeln!(io::stderr().lock(), "ROLE_INPUTS {}", port.unwrap()).unwrap();
}

// 仅独立签发测试进程可见原件。两笔旧快照均已建立后才允许撤权。
pub(super) async fn revoked_snapshots() {
    let input = read_message();
    let namespace = field(&input, "namespace");
    let database = field(&input, "database");
    let candidate = &input["candidate"];
    let source = &input["source"];
    let credential = fs::read("/run/onlyalpha-deployment/issuer.json").unwrap();
    let record = parse_record(&credential, CONFIG_LIMIT).unwrap();
    assert_eq!(record["semantic_store_id"], namespace);
    assert_eq!(record["database"], database);
    let config = field(&record, "dsn")
        .parse::<Config>()
        .ok()
        .expect("隔离签发连接配置无效");
    assert_eq!(config.get_dbname(), Some(database));
    assert_eq!(config.get_user(), Some(field(&input, "login")));
    assert_eq!(config.get_hosts(), &[Host::Tcp("127.0.0.1".into())]);
    assert_eq!(config.get_ports(), &[25433]);
    let (mut repeatable, repeatable_driver) = config.connect(NoTls).await.unwrap();
    let repeatable_driver = tokio::spawn(repeatable_driver);
    let (mut serializable, serializable_driver) = config.connect(NoTls).await.unwrap();
    let serializable_driver = tokio::spawn(serializable_driver);
    let snapshots = [
        (
            repeatable
                .build_transaction()
                .isolation_level(IsolationLevel::RepeatableRead)
                .start()
                .await
                .unwrap(),
            "repeatable read",
        ),
        (
            serializable
                .build_transaction()
                .isolation_level(IsolationLevel::Serializable)
                .start()
                .await
                .unwrap(),
            "serializable",
        ),
    ];

    let snapshot_sql = "SELECT pg_backend_pid(), current_database()::text, session_user::text,
          current_setting('transaction_isolation'), enabled, system_user IS NOT NULL
        FROM public.backtest_deployment_issuer
        WHERE semantic_store_id=$1::text::uuid AND login_name=session_user";
    let mut sessions = std::collections::BTreeSet::new();
    for (snapshot, isolation) in &snapshots {
        let before = snapshot
            .query_one(snapshot_sql, &[&namespace])
            .await
            .unwrap();
        assert!(sessions.insert(before.get::<_, i32>(0)));
        assert_eq!(before.get::<_, &str>(1), database);
        assert_eq!(before.get::<_, &str>(2), config.get_user().unwrap());
        assert_eq!(&before.get::<_, &str>(3), isolation);
        assert!(before.get::<_, bool>(4));
        assert!(before.get::<_, bool>(5));
    }
    writeln!(
        io::stderr().lock(),
        "SNAPSHOTS {} {}",
        sessions.first().unwrap(),
        sessions.last().unwrap()
    )
    .unwrap();
    assert_eq!(read_message(), "DISABLED");
    for (index, (mut snapshot, _)) in snapshots.into_iter().enumerate() {
        let original = snapshot
            .query_one(snapshot_sql, &[&namespace])
            .await
            .unwrap();
        assert!(original.get::<_, bool>(4), "旧事务必须仍看到启用的登记");
        let release = snapshot.transaction().await.unwrap();
        assert_isolation_denied(
            release
                .execute(
                    "INSERT INTO public.backtest_release_issuance
              (semantic_store_id,purpose,profile,release_fingerprint,generation_fingerprint)
             VALUES ($1::text::uuid,$2,$3,$4,$5)",
                    &[
                        &namespace,
                        &field(candidate, "purpose"),
                        &field(candidate, "profile"),
                        &field(candidate, "release_manifest_fingerprint"),
                        &field(candidate, "runtime_generation_fingerprint"),
                    ],
                )
                .await,
        );
        release.rollback().await.unwrap();

        let operation = input["operations"][index].as_str().unwrap();
        super::CommandId::parse(operation).unwrap();
        assert_isolation_denied(snapshot.execute(
            "INSERT INTO public.backtest_source_authorization
              (semantic_store_id,operation_id,subject_id,integration_id,integration_revision,source_id,environment,instrument_id,purpose,authorized)
             VALUES ($1::text::uuid,$2::text::uuid,$3,$4::text::uuid,$5,$6,$7,$8,$9,true)",
            &[&namespace,&operation,&ACTOR,&field(source,"integration_id"),&field(source,"integration_revision_fingerprint"),
              &field(source,"source_id"),&field(source,"environment"),&field(source,"instrument_id"),&field(candidate,"purpose")],
        ).await);
        snapshot.rollback().await.unwrap();
    }
    drop((repeatable, serializable));
    repeatable_driver.await.unwrap().unwrap();
    serializable_driver.await.unwrap().unwrap();
}
fn assert_isolation_denied(result: Result<u64, tokio_postgres::Error>) {
    let failure = result.expect_err("原数据库允许撤权前快照直接追加签发记录");
    let denial = failure.as_db_error().expect("必须由原 PostgreSQL 返回拒绝");
    assert_eq!(denial.code(), &SqlState::INSUFFICIENT_PRIVILEGE);
    assert_eq!(
        denial.message(),
        "authenticated deployment transaction required"
    );
}

async fn verify_application_login(
    role: &Config,
    database: &str,
    issuer: &str,
    capability: &str,
    access: &str,
) {
    assert_eq!(role.get_dbname(), Some(database));
    let user = role.get_user().unwrap();
    assert_ne!(user, issuer);
    let (client, driver) = role.connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let connected = client
        .query_one(
            "SELECT session_user::text, current_database()::text, system_user IS NOT NULL,
                pg_has_role(session_user, $1::text, $2::text)",
            &[&capability, &access],
        )
        .await
        .unwrap();
    assert_eq!(connected.get::<_, &str>(0), user);
    assert_eq!(connected.get::<_, &str>(1), database);
    assert!(connected.get::<_, bool>(2));
    assert!(connected.get::<_, bool>(3));
    drop(client);
    driver.await.unwrap().unwrap();
}

async fn authority_counts(oracle: &Client, namespace: &str) -> (i64, i64) {
    let row = oracle.query_one(
        "SELECT (SELECT count(*) FROM public.backtest_release_issuance WHERE semantic_store_id=$1::text::uuid),
                (SELECT count(*) FROM public.backtest_source_authorization WHERE semantic_store_id=$1::text::uuid)",
        &[&namespace],
    ).await.unwrap();
    (row.get(0), row.get(1))
}

async fn wait_for_issuer(oracle: &Client, login: &str, blocker: i32) -> i32 {
    timeout(WAIT, async {
        loop {
            if let Some(row) = oracle.query_opt(
                "SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND usename=$1::text
                 AND $2::int=ANY(pg_blocking_pids(pid))", &[&login, &blocker],
            ).await.unwrap() {
                return row.get(0);
            }
        }
    }).await.expect("部署会话未进入预期数据库屏障")
}

fn source_args<'a>(operation: &'a str, source: &'a Value) -> [&'a str; 8] {
    [
        "grant-backtest-source",
        operation,
        ACTOR,
        field(source, "integration_id"),
        field(source, "integration_revision_fingerprint"),
        field(source, "source_id"),
        field(source, "environment"),
        field(source, "instrument_id"),
    ]
}

fn field<'a>(record: &'a Value, name: &str) -> &'a str {
    record[name]
        .as_str()
        .unwrap_or_else(|| panic!("缺少字段 {name}"))
}

fn successful_json(output: Output) -> Value {
    assert!(output.status.success(), "正式部署命令未成功");
    parse_record(output.stdout.trim_ascii_end(), 131_072).unwrap()
}

fn assert_error(output: Output, code: &str) {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        output.stderr.trim_ascii_end() == code.as_bytes(),
        "正式部署命令错误码与预期不符: {code}"
    );
}

fn assert_digest(digest: &str) {
    assert!(
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
}

struct Fixture {
    owner: PathBuf,
    database: String,
}
impl Fixture {
    fn open(namespace: &str) -> Self {
        onlyalpha::admission::CommandId::parse(namespace).expect("无效语义库身份");
        let database = required(DATABASE);
        assert_eq!(isolated_config().get_dbname(), Some(database.as_str()));
        assert!(
            database.ends_with("_test")
                && database
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        );
        Self {
            owner: PathBuf::from("/owners"),
            database,
        }
    }
    fn releases(&self) -> Vec<String> {
        let mut names = fs::read_dir(self.owner.join(RELEASE_DIRECTORY))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".json"))
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    fn observer(&self) -> Command {
        let mut command = Command::new(BINARY);
        command.env("ONLYALPHA_OPERATOR_SUBJECT_ID", ACTOR);
        command
    }
    fn operator(&self) -> Operator {
        Operator::open(Path::new(BINARY), ACTOR)
    }
    fn observe(&self, fingerprint: &str) -> Output {
        self.observer()
            .args([
                "runtime-generation",
                "observe-backtest-release",
                fingerprint,
            ])
            .output()
            .unwrap()
    }

    fn read_release(&self, fingerprint: &str) -> Value {
        successful_json(self.observe(fingerprint))
    }

    fn assert_source_absent(&self, operation: &str) {
        assert_error(
            self.observer()
                .args(["runtime-generation", "observe-backtest-source", operation])
                .output()
                .unwrap(),
            MISSING,
        );
    }
}
