// Linux 现货与研究双槽取消用例的 Future 布局计算超过 rustc 默认的 128 层。
#![cfg_attr(target_os = "linux", recursion_limit = "256")]

// 组合和单场景共用同一份调用表。只有完整返回才报告结束，故障时保留最后的阶段。
#[cfg(target_os = "linux")]
macro_rules! takeover_cases {
    ($suite:ident $(, $stage:literal)? { $($case:ident => $work:path),+ $(,)? }) => {
        #[tokio::test]
        async fn $suite() {
            $(let _stage = crate::Stage::start($stage);)?
            $(crate::scenario(stringify!($case), $work()).await;)+
        }

        $(
            #[tokio::test]
            async fn $case() {
                crate::scenario(stringify!($case), $work()).await;
            }
        )+
    };
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn scenario(name: &'static str, work: impl Future<Output = ()>) {
    report(format_args!("scenario start {name}"));
    work.await;
    report(format_args!("scenario end {name}"));
}

#[cfg(target_os = "linux")]
mod attempt;
#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "macos")]
#[path = "control/memory_stop.rs"]
mod control;
mod factor_confirmation;
#[path = "../postgres_fixture.rs"]
mod postgres_fixture;
mod research_dataset;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod supervision;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_takeover_recovers_original_run() {
    attempt::recovers_original_run().await;
}

#[cfg(target_os = "linux")]
mod receipt_observation;
#[cfg(target_os = "linux")]
mod research_novelty;
#[cfg(target_os = "linux")]
mod research_operator;
#[cfg(target_os = "linux")]
mod runtime_generation;

use std::{
    env,
    fmt::Write,
    fs::File,
    io::Read,
    net::{IpAddr, Ipv4Addr},
    process::Command,
    time::Duration,
};

use onlyalpha::admission::{
    AdmissionError, AdmissionService, AuthenticatedSubject, CommandId, RunCommandKind,
};
use tokio::{net::TcpListener, time::timeout};
use tokio_postgres::{Config, NoTls, config::Host};

mod factor_build;

const DATABASE: &str = "ONLYALPHA_POSTGRES_TEST_DATABASE";
const NODE_DSN: &str = "ONLYALPHA_POSTGRES_DSN";
const DENIED_CASE: &str = "storage_admission_denies_unprepared_original_command";
const WAIT: Duration = Duration::from_secs(30);

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(target_os = "linux")]
fn derived_run(kind: &str, command: &str) -> String {
    CommandId::parse(command).expect("作业命令不是规范 UUID4");
    let domain = match kind {
        "RESEARCH" => "ONLYALPHA_NOVELTY_GATED_RESEARCH_RUN_ID_V4",
        "BACKTEST" => "ONLYALPHA_NEXT_OPEN_BACKTEST_RUN_ID_V1",
        _ => panic!("未知作业类型"),
    };
    let digest = crate::sha256(format!("{domain}\x1f{command}").as_bytes());
    let mut bytes = u128::from_str_radix(&digest[..32], 16)
        .unwrap()
        .to_be_bytes();
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

#[cfg(target_os = "linux")]
fn preparation_fixture() -> onlyalpha_json::Value {
    let path = required("ONLYALPHA_BACKTEST_PREPARATION_FIXTURE");
    let fixture = onlyalpha_json::parse_record(
        &std::fs::read(path).expect("缺已签发清单与精确来源选择的只读夹具"),
        131_072,
    )
    .unwrap();
    assert_eq!(fixture["schema_version"], 1);
    assert_ne!(fixture["release_a"], fixture["release_b"]);
    assert_ne!(
        fixture["sources"]["recorded_a"]["market_data_revision_fingerprint"],
        fixture["sources"]["recorded_b"]["market_data_revision_fingerprint"]
    );
    fixture
}

#[cfg(target_os = "linux")]
fn preparation_context_id(directory: &std::path::Path) -> String {
    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        directory.canonicalize().unwrap().as_os_str(),
        directory.as_os_str()
    );
    let meta = directory.symlink_metadata().unwrap();
    assert!(meta.is_dir());
    assert_eq!(meta.uid(), rustix::process::geteuid().as_raw());
    assert_eq!(meta.mode() & 0o7777, 0o700);
    let id = directory.file_name().unwrap().to_str().unwrap().to_owned();
    CommandId::parse(&id).expect("准备上下文身份无效");
    id
}

// libtest 独占 stdout。只有固定字段的观测和耗时走独立管道。
fn report(fields: std::fmt::Arguments<'_>) {
    use std::io::Write;
    // 仅私有监督单例绑定 libtest 进程和全名，配对作业沿用原记录。
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(name) = env::args().skip_while(|arg| arg != "--exact").nth(1)
        && supervision::is_private_probe(&name)
    {
        writeln!(
            std::io::stderr().lock(),
            "ONLYALPHA_TEST probe {} {name} {fields}",
            std::process::id()
        )
        .expect("私有监督测试观察通道中断");
        return;
    }
    writeln!(std::io::stderr().lock(), "ONLYALPHA_TEST {fields}").expect("测试观察通道中断");
}

struct Stage(&'static str, std::time::Instant);

impl Stage {
    fn start(name: &'static str) -> Self {
        Self(name, std::time::Instant::now())
    }

    fn record(name: &'static str, elapsed: Duration) {
        report(format_args!("duration {name} {}", elapsed.as_micros()));
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            Self::record(self.0, self.1.elapsed());
        }
    }
}

#[cfg(target_os = "linux")]
mod admission_recovery;
#[cfg(target_os = "linux")]
mod backtest_preparation;
#[cfg(target_os = "linux")]
mod backtest_release_generation;
mod claim_schedule;
#[path = "../../src/storage/postgres/attempt/claim_sql.rs"]
mod claim_sql;
mod confirmation_commit_reply;
#[cfg(target_os = "linux")]
mod deployment_issuance;
#[cfg(target_os = "linux")]
mod deployment_pg_fault;
mod generation_capabilities;
mod manual_migration;
#[cfg(target_os = "linux")]
mod market_rule_fixture;
#[cfg(target_os = "linux")]
mod source_interleavings;
#[cfg(target_os = "linux")]
mod source_negative_evidence;
#[path = "attempt/wire.rs"]
mod wire;
mod worker;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_manual_preparation_reopens_evidence() {
    let _stage = Stage::start("verify");
    backtest_preparation::reopens_evidence().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_backtest_consumes_only_original_reservation() {
    let _stage = Stage::start("verify");
    backtest_preparation::consumes_only_original_reservation().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_novelty_rechecks_manual_decision_history() {
    let _stage = Stage::start("verify");
    research_novelty::rechecks_manual_decision_history().await;
}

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

#[cfg(target_os = "linux")]
#[test]
#[ignore = "仅独立部署方离线核对本次角色原件"]
fn storage_deployment_role_inputs() {
    deployment_issuance::verify_role_inputs();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "仅外层向独立签发视图投递原件和快照操作"]
async fn storage_deployment_revoked_snapshots() {
    deployment_issuance::revoked_snapshots().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "仅外层为签发回执丢失用例启动"]
async fn storage_deployment_commit_reply_relay() {
    deployment_pg_fault::run().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_observes_exact_backtest_v2_preparation() {
    let _stage = Stage::start("verify");
    backtest_preparation::exact_preparation().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_rechecks_exact_backtest_v2_preparation() {
    let _stage = Stage::start("verify");
    source_interleavings::verify().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_observes_absent_original_command() {
    let _stage = Stage::start("verify");
    admission_recovery::observes_absent().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_observes_held_original_command() {
    let _stage = Stage::start("verify");
    admission_recovery::observes_held().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_recovers_original_receipt_after_lost_commit_reply() {
    let _stage = Stage::start("verify");
    admission_recovery::lost_commit_reply().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_rejects_partial_commit_and_preserves_durability() {
    let _stage = Stage::start("verify");
    admission_recovery::interrupted_transaction().await;
    admission_recovery::preserves_session_durability().await;
    admission_recovery::rejects_unavailable_durability().await;
}

#[tokio::test]
async fn storage_dataset_v2_seals_and_recovers_official_input() {
    research_dataset::seals_and_recovers_official_input().await;
}

#[tokio::test]
async fn storage_dataset_v2_rejects_inexact_source_or_content() {
    research_dataset::rejects_inexact_source_or_content().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_novelty_issues_and_rechecks_original_decision() {
    let _stage = Stage::start("verify");
    research_novelty::rechecks_original_decision().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_novelty_rejects_incomplete_or_superseded_cut() {
    let _stage = Stage::start("verify");
    research_novelty::rejects_incomplete_or_superseded_cut().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_generation_binds_loaded_linux_artifact_and_exact_work() {
    let _stage = Stage::start("verify");
    runtime_generation::binds_loaded_linux_artifact_and_exact_work().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_generation_rejects_mismatched_or_released_binding() {
    let _stage = Stage::start("verify");
    runtime_generation::rejects_mismatched_or_released_binding().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_concurrent_duplicate_replays_original_receipt() {
    let _stage = Stage::start("verify");
    research_novelty::concurrent_duplicate_replays_original_receipt().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_rejects_identity_conflicts() {
    let _stage = Stage::start("verify");
    research_novelty::rejects_identity_conflicts().await;
    receipt_observation::rejects_mismatched_outcome().await;
}

#[tokio::test]
async fn storage_admission_denies_unprepared_original_command() {
    let service = service();
    let subject = subject();
    let command = unique_command();
    match service
        .observe(&subject, command, RunCommandKind::Research)
        .await
    {
        Err(AdmissionError::Denied) => {}
        Err(error) => panic!("Backend 观察失败 {error:?}"),
        Ok(observation) => panic!("未经授权获得命令状态 {observation:?}"),
    }
}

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

fn isolated_config() -> Config {
    postgres_fixture::fixture_config(&required(DATABASE), NODE_DSN)
}

fn required(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("缺少测试配置 {name}"))
}

fn service() -> AdmissionService {
    AdmissionService::from_env()
        .unwrap_or_else(|error| panic!("Backend 受理入口加载失败 {error:?}"))
}

fn subject() -> AuthenticatedSubject {
    AuthenticatedSubject::from_authenticated_identity("onlyalpha-storage-operator")
        .expect("受信测试主体无效")
}

fn unique_command() -> CommandId {
    let mut bytes = [0_u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bytes))
        .expect("无法生成隔离命令身份");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut command_id = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if [4, 6, 8, 10].contains(&index) {
            command_id.push('-');
        }
        write!(command_id, "{byte:02x}").expect("写入命令身份");
    }
    CommandId::parse(&command_id).expect("生成的命令身份无效")
}
