//! Mac-hosted deployment tests over the paired Linux ELF and PostgreSQL store.
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Output, Stdio},
};

use onlyalpha_json::{Value, encode_record, json, parse_record};
use tokio::{
    io::{AsyncBufReadExt, BufReader as AsyncReader},
    net::unix::pipe::Receiver,
    time::timeout,
};
use tokio_postgres::{Client, Config, IsolationLevel, NoTls, config::Host, error::SqlState};

use super::{
    DATABASE, NODE_DSN, WAIT, confirmation_commit_reply::relay_dsn, isolated_config, required,
    research_operator::Operator, unique_command,
};

const IMAGE: &str = "docker.io/library/rust@sha256:0a555e8b51945db91fd7b8411b4272bb5b8bfa04261d31eaeb2ada564bc02632";
const BINARY: &str = "/artifacts/OnlyAlpha-A";
const ACTOR: &str = "onlyalpha-storage-operator";
const RELEASE_DIRECTORY: &str = "runtime/backtest-release-manifests";
const CONFIG_LIMIT: usize = 16 * 1024;
const UNAVAILABLE: &str = "RESEARCH_RUNTIME_UNAVAILABLE";
const MISSING: &str = "RESEARCH_RUNTIME_ORIGINAL_MISSING";

pub(super) async fn verify(
    runner: &str,
    artifacts: &Path,
    issuer: &Path,
    namespace: &str,
    context: &Value,
) {
    let fixture = Fixture::open(runner, artifacts, issuer, namespace);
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

    let issuer_config = read_json(&fixture.issuer_file, CONFIG_LIMIT);
    assert_eq!(issuer_config["subject"], issuer_subject);
    let issuer_dsn = field(&issuer_config, "dsn")
        .parse::<Config>()
        .ok()
        .expect("隔离签发连接配置无效");
    assert_eq!(issuer_config["semantic_store_id"], namespace);
    assert_eq!(issuer_dsn.get_dbname(), Some(fixture.database.as_str()));
    assert_eq!(issuer_dsn.get_user(), Some(login));
    assert_eq!(issuer_dsn.get_hosts(), &[Host::Tcp("127.0.0.1".into())]);
    assert!(issuer_dsn.get_ports().len() <= 1);
    let linux_port = issuer_dsn.get_ports().first().copied().unwrap_or(5432);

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
        let invalid = fixture.scratch.0.join("application-login.json");
        write_config(
            &invalid,
            &json!({"semantic_store_id":namespace,"subject":issuer_subject,
            "database":fixture.database,"dsn":relay_dsn(&role, linux_port)}),
        );
        let operation = unique_command();
        let grant = source_args(operation.as_str(), source);
        for args in [&release[..], &grant[..]] {
            let output = fixture.deployment(&invalid).args(args).output().unwrap();
            assert_error(output, UNAVAILABLE);
        }
        fixture.assert_source_absent(operation.as_str());
        fs::remove_file(invalid).unwrap();
    }
    assert_eq!(authority_counts(&oracle, namespace).await, counts);
    assert_eq!(fixture.releases(), files);

    let mut revocation = Registration::new(&fixture.database, namespace, oid);
    let operation = unique_command();
    let grant = source_args(operation.as_str(), source);
    let mut denied = fixture.ready(&grant);
    let mut admin = revocation.session().unwrap();
    let blocker = admin.begin(&revocation.lock()).unwrap();
    start(&mut denied);
    wait_for_issuer(&oracle, login, blocker).await;
    // The real issuer connection has already passed its startup checks and reached the lock.
    revocation.restore = true;
    admin.execute(&revocation.change(false)).unwrap();
    assert_error(
        denied.wait_with_output().unwrap(),
        "BACKTEST_DEPLOYMENT_ISSUER_DENIED",
    );
    assert_error(
        fixture
            .deployment(&fixture.issuer_file)
            .args(release)
            .output()
            .unwrap(),
        UNAVAILABLE,
    );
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
    revocation.restore_registration().unwrap();
    assert_eq!(fixture.read_release(field(context, "release")), original);
    assert_eq!(authority_counts(&oracle, namespace).await, counts);
    assert_eq!(fixture.releases(), files);

    let mut interrupted = fixture.ready(&release);
    let mut admin = revocation.session().unwrap();
    let blocker = admin
        .begin("LOCK TABLE public.backtest_release_issuance IN SHARE MODE;")
        .unwrap();
    start(&mut interrupted);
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
    assert_eq!(candidate["release_manifest_fingerprint"], fingerprint);
    assert_eq!(
        candidate["runtime_generation_fingerprint"],
        context["generation"]
    );
    admin.execute(&format!("DO $fixture$ BEGIN
        IF NOT EXISTS (SELECT FROM pg_stat_activity WHERE pid={writing} AND usesysid={oid}::oid AND datname=current_database()
            AND pg_backend_pid()=ANY(pg_blocking_pids(pid))) OR NOT pg_terminate_backend({writing}, 5000)
        THEN RAISE EXCEPTION 'fixture writer is not blocked'; END IF; END $fixture$; ROLLBACK;"
    )).unwrap();
    assert_error(interrupted.wait_with_output().unwrap(), UNAVAILABLE);
    assert_eq!(authority_counts(&oracle, namespace).await, counts);
    assert_error(fixture.observe(fingerprint), MISSING);

    verify_snapshot_revocation(
        &fixture,
        &mut revocation,
        &issuer_dsn,
        &oracle,
        &candidate,
        source,
    )
    .await;
    assert_eq!(authority_counts(&oracle, namespace).await, counts);
    assert_error(fixture.observe(fingerprint), MISSING);

    fixture
        .withhold_commit_reply(&issuer_config, &issuer_dsn, linux_port, &release)
        .await;
    let read_back = fixture.read_release(fingerprint);
    assert_eq!(read_back, candidate);
    let retry = successful_json(
        fixture
            .deployment(&fixture.issuer_file)
            .args(release)
            .output()
            .unwrap(),
    );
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

async fn verify_snapshot_revocation(
    fixture: &Fixture<'_>,
    registration: &mut Registration<'_>,
    issuer: &Config,
    observer: &Client,
    candidate: &Value,
    source: &Value,
) {
    let local_port = isolated_config()
        .get_ports()
        .first()
        .copied()
        .unwrap_or(5432);
    let config = relay_dsn(issuer, local_port)
        .parse::<Config>()
        .ok()
        .expect("隔离签发连接配置无效");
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
    let namespace = registration.namespace;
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
        assert_eq!(before.get::<_, &str>(1), fixture.database);
        assert_eq!(before.get::<_, &str>(2), issuer.get_user().unwrap());
        assert_eq!(&before.get::<_, &str>(3), isolation);
        assert!(before.get::<_, bool>(4));
        assert!(before.get::<_, bool>(5));
    }
    let mut admin = registration.session().unwrap();
    let administrator = admin.begin(&registration.lock()).unwrap();
    assert!(sessions.insert(administrator));
    registration.restore = true;
    admin.execute(&registration.change(false)).unwrap();
    let enabled = observer.query_one(
        "SELECT enabled FROM public.backtest_deployment_issuer WHERE semantic_store_id=$1::text::uuid AND login_oid=$2::text::oid",
        &[&namespace, &registration.oid.to_string()],
    ).await.unwrap().get::<_, bool>(0);
    assert!(!enabled);

    let mut source_operations = Vec::new();
    for (mut snapshot, _) in snapshots {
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

        let operation = unique_command();
        assert_isolation_denied(snapshot.execute(
            "INSERT INTO public.backtest_source_authorization
              (semantic_store_id,operation_id,subject_id,integration_id,integration_revision,source_id,environment,instrument_id,purpose,authorized)
             VALUES ($1::text::uuid,$2::text::uuid,$3,$4::text::uuid,$5,$6,$7,$8,$9,true)",
            &[&namespace,&operation.as_str(),&ACTOR,&field(source,"integration_id"),&field(source,"integration_revision_fingerprint"),
              &field(source,"source_id"),&field(source,"environment"),&field(source,"instrument_id"),&field(candidate,"purpose")],
        ).await);
        snapshot.rollback().await.unwrap();
        source_operations.push(operation);
    }
    drop((repeatable, serializable));
    repeatable_driver.await.unwrap().unwrap();
    serializable_driver.await.unwrap().unwrap();
    registration.restore_registration().unwrap();
    for operation in source_operations {
        fixture.assert_source_absent(operation.as_str());
    }
    println!("REPEATABLE READ 与 SERIALIZABLE 撤权旧快照的发布和来源授权均被原数据库触发器拒绝");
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

fn read_json(path: &Path, limit: usize) -> Value {
    parse_record(fs::read(path).unwrap().trim_ascii_end(), limit)
        .ok()
        .expect("隔离测试配置无效")
}

fn write_config(path: &Path, record: &Value) {
    let bytes = encode_record(record, CONFIG_LIMIT)
        .ok()
        .expect("隔离测试配置无效");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(path)
        .unwrap()
        .write_all(&bytes)
        .unwrap();
}

fn start(child: &mut Child) {
    child.stdin.take().unwrap().write_all(b"START\n").unwrap();
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture<'a> {
    runner: &'a str,
    artifacts: &'a Path,
    issuer_file: PathBuf,
    owner: PathBuf,
    database: String,
    scratch: Scratch,
}

impl<'a> Fixture<'a> {
    fn open(runner: &'a str, artifacts: &'a Path, issuer: &Path, namespace: &str) -> Self {
        assert_digest(runner);
        onlyalpha::admission::CommandId::parse(namespace).expect("无效语义库身份");
        let database = required(DATABASE);
        assert_eq!(isolated_config().get_dbname(), Some(database.as_str()));
        assert!(
            database.ends_with("_test")
                && database
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        );
        let mounts = successful_json(
            Command::new("docker")
                .args([
                    "inspect",
                    "--type",
                    "container",
                    "--format",
                    "{{json .Mounts}}",
                    runner,
                ])
                .output()
                .unwrap(),
        );
        let owner = mounts
            .as_array()
            .unwrap()
            .iter()
            .find(|mount| {
                mount["Destination"] == "/owners" && mount["Type"] == "bind" && mount["RW"] == true
            })
            .map(|mount| PathBuf::from(field(mount, "Source")))
            .expect("缺少原配对语义库挂载");
        assert!(owner.is_absolute());

        let scratch = Scratch(
            env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("onlyalpha-issuance-{}", unique_command().as_str())),
        );
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&scratch.0)
            .unwrap();
        let rule = artifacts.parent().unwrap().join("rule-choice-A");
        let mut choice = read_json(&rule.join("backtest-market-rule.json"), CONFIG_LIMIT);
        assert_eq!(choice["semantic_store_id"], namespace);
        assert_eq!(choice["configuration"]["basis"], "FROZEN_SIMULATION");
        choice["configuration"]["rule_version"] =
            json!(format!("issuance-{}", unique_command().as_str()));
        write_config(&scratch.0.join("backtest-market-rule.json"), &choice);
        write_config(&scratch.0.join("issuer.json"), &Value::Null);
        let destination = scratch.0.join("market-rule-inputs");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&destination)
            .unwrap();
        for (key, extension) in [("artifact_sha256", "wasm"), ("snapshot_sha256", "json")] {
            let digest = field(&choice, key);
            assert_digest(digest);
            let name = format!("{digest}.{extension}");
            fs::copy(
                rule.join("market-rule-inputs").join(&name),
                destination.join(&name),
            )
            .unwrap();
        }
        let issuer_file = issuer.join("issuer.json");
        assert!(issuer_file.is_file());
        Self {
            runner,
            artifacts,
            issuer_file,
            owner,
            database,
            scratch,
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

    fn deployment(&self, issuer: &Path) -> Command {
        let mut command = self.deployment_base(issuer);
        command.args([IMAGE, BINARY, "runtime-generation"]);
        command
    }

    fn deployment_base(&self, issuer: &Path) -> Command {
        let mut command = Command::new("docker");
        command
            .args([
                "run",
                "--rm",
                "--read-only",
                "--platform",
                "linux/arm64",
                "--network",
                &format!("container:{}", self.runner),
                "--mount",
                &format!(
                    "type=bind,src={},dst=/artifacts,readonly",
                    self.artifacts.display()
                ),
                "--mount",
                &format!("type=bind,src={},dst=/owners", self.owner.display()),
                "--mount",
                &format!(
                    "type=bind,src={},dst=/run/onlyalpha-deployment,readonly",
                    self.scratch.0.display()
                ),
                "--mount",
                &format!(
                    "type=bind,src={},dst=/run/onlyalpha-deployment/issuer.json,readonly",
                    issuer.display()
                ),
                "--env",
                "ONLYALPHA_SEMANTIC_STORE_ROOT=/owners",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn ready(&self, arguments: &[&str]) -> Child {
        let mut child = self
            .deployment_base(&self.issuer_file)
            .args([
                "-i",
                IMAGE,
                "/bin/sh",
                "-ec",
                r#"echo READY && IFS= read -r start && [ "$start" = START ] && exec "$@""#,
                "issuer",
                BINARY,
                "runtime-generation",
            ])
            .args(arguments)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert_eq!(line, "READY\n", "部署容器未启动");
        child.stdout = Some(output.into_inner());
        child
    }

    async fn withhold_commit_reply(
        &self,
        issuer_config: &Value,
        issuer_dsn: &Config,
        upstream: u16,
        arguments: &[&str],
    ) {
        let mut relay = Command::new("docker")
            .args([
                "exec",
                "--env",
                &format!("ONLYALPHA_TEST_ISSUER_COMMIT_UPSTREAM_PORT={upstream}"),
                self.runner,
                "/artifacts/storage",
                "--ignored",
                "--exact",
                "storage_deployment_commit_reply_relay",
                "--nocapture",
                "--format",
                "terse",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = Receiver::from_owned_fd(relay.stdout.take().unwrap().into()).unwrap();
        let mut lines = AsyncReader::new(input).lines();
        let port = timeout(WAIT, async {
            while let Some(line) = lines.next_line().await.unwrap() {
                if let Some(port) = line.strip_prefix("release relay listening ") {
                    return port.parse::<u16>().unwrap();
                }
            }
            panic!("未获得 Linux 签发故障代理的实际回环端口");
        })
        .await
        .unwrap();

        let path = self.scratch.0.join("commit-reply-issuer.json");
        let mut redirected = issuer_config.clone();
        redirected["dsn"] = json!(relay_dsn(issuer_dsn, port));
        write_config(&path, &redirected);
        let mut issue = self.deployment(&path);
        issue.args(arguments);
        let issue = tokio::task::spawn_blocking(move || issue.output().unwrap());
        let caught = timeout(WAIT, async {
            let mut caught = false;
            while let Some(line) = lines.next_line().await.unwrap() {
                caught |= line == "release COMMIT withheld";
            }
            caught
        })
        .await
        .expect("等待真实签发 COMMIT 回执截断超时");
        assert!(relay.wait().unwrap().success());
        assert!(caught, "隔离代理未确认截断签发 COMMIT 回执");
        let reply = timeout(WAIT, issue).await.unwrap().unwrap();
        fs::remove_file(&path).unwrap();
        assert_error(reply, "RUNTIME_GENERATION_OUTCOME_UNKNOWN");
        println!(
            "原 PostgreSQL 签发 COMMIT 回执已截留，Linux CLI 返回 RUNTIME_GENERATION_OUTCOME_UNKNOWN"
        );
    }

    fn observer(&self) -> Command {
        let mut command = Command::new("docker");
        command
            .args([
                "exec",
                "-i",
                "--env",
                "ONLYALPHA_OPERATOR_SUBJECT_ID",
                self.runner,
                BINARY,
            ])
            .env("ONLYALPHA_OPERATOR_SUBJECT_ID", ACTOR);
        command
    }

    fn operator(&self) -> Operator {
        Operator::spawn(&mut self.observer(), ACTOR)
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

struct Registration<'a> {
    database: &'a str,
    namespace: &'a str,
    oid: u32,
    restore: bool,
}

impl<'a> Registration<'a> {
    fn new(database: &'a str, namespace: &'a str, oid: u32) -> Self {
        Self {
            database,
            namespace,
            oid,
            restore: false,
        }
    }

    fn session(&self) -> io::Result<Admin> {
        let mut child = Command::new("docker")
            .args([
                "compose",
                "-p",
                "onlyalpha-dev",
                "-f",
                "deploy/docker-compose.dev.yml",
                "exec",
                "-T",
                "--user",
                "postgres",
                "postgres",
                "sh",
                "-ec",
                r#"PGPASSWORD="${POSTGRES_PASSWORD:?}" exec psql -XqAtw -v ON_ERROR_STOP=1 -U "${POSTGRES_USER:?}" -d "$1""#,
                "onlyalpha-storage-fixture",
                self.database,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let output = BufReader::new(child.stdout.take().unwrap());
        Ok(Admin {
            child,
            output,
            namespace: self.namespace.to_owned(),
            database: self.database.to_owned(),
        })
    }

    fn lock(&self) -> String {
        format!(
            "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.backtest-issuer:{}', 0));",
            self.namespace
        )
    }

    fn change(&self, enabled: bool) -> String {
        format!(
            "DO $fixture$ BEGIN UPDATE public.backtest_deployment_issuer SET enabled={enabled}
                  WHERE semantic_store_id='{namespace}'::uuid AND login_oid={oid}::oid;
                  IF NOT FOUND THEN RAISE EXCEPTION 'missing fixture issuer'; END IF;
                 END $fixture$; COMMIT;",
            namespace = self.namespace,
            oid = self.oid
        )
    }

    fn restore_registration(&mut self) -> io::Result<()> {
        let mut admin = self.session()?;
        admin.begin(&self.lock())?;
        admin.execute(&self.change(true))?;
        self.restore = false;
        Ok(())
    }
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if self.restore && self.restore_registration().is_err() {
            eprintln!(
                "部署签发夹具未能恢复数据库 {} 的原登记 {}",
                self.database, self.oid
            );
        }
    }
}

struct Admin {
    child: Child,
    output: BufReader<ChildStdout>,
    namespace: String,
    database: String,
}

impl Admin {
    fn begin(&mut self, lock: &str) -> io::Result<i32> {
        let (database, namespace) = (&self.database, &self.namespace);
        self.send(&format!("BEGIN; SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='8s';
            DO $fixture$ BEGIN
              IF current_database()<>'{database}' OR NOT EXISTS (
                 SELECT FROM public.research_deployment_semantic_store_binding WHERE semantic_store_id='{namespace}'::uuid)
              THEN RAISE EXCEPTION 'wrong isolated fixture database'; END IF;
            END $fixture$; {lock} SELECT pg_backend_pid();"))?;
        loop {
            let line = self.line()?;
            if !line.trim().is_empty() {
                return line.trim().parse().map_err(io::Error::other);
            }
        }
    }

    fn execute(&mut self, sql: &str) -> io::Result<()> {
        self.send(&format!("{sql}\n\\echo fixture-done"))?;
        loop {
            if self.line()?.trim_end() == "fixture-done" {
                return Ok(());
            }
        }
    }

    fn send(&mut self, sql: &str) -> io::Result<()> {
        writeln!(self.child.stdin.as_mut().unwrap(), "{sql}")
    }

    fn line(&mut self) -> io::Result<String> {
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "隔离 PostgreSQL 夹具异常退出",
            ));
        }
        Ok(line)
    }
}

impl Drop for Admin {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}
