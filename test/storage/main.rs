mod factor_confirmation;
mod research_dataset;

#[cfg(target_os = "linux")]
mod receipt_observation;
#[cfg(target_os = "linux")]
mod research_novelty;
#[cfg(any(target_os = "linux", target_os = "macos"))]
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
use tokio_postgres::{
    Config, NoTls,
    config::{Host, SslMode},
};

mod factor_build;

const DATABASE: &str = "ONLYALPHA_POSTGRES_TEST_DATABASE";
const NODE_DSN: &str = "ONLYALPHA_POSTGRES_DSN";
const DENIED_CASE: &str = "storage_admission_denies_unprepared_original_command";
const WAIT: Duration = Duration::from_secs(30);

#[cfg(target_os = "linux")]
mod admission_recovery;
#[cfg(target_os = "linux")]
mod backtest_preparation;
#[cfg(target_os = "linux")]
mod backtest_release_generation;
#[cfg(target_os = "linux")]
mod market_rule_fixture;
#[cfg(target_os = "linux")]
mod source_negative_evidence;
#[cfg(target_os = "macos")]
mod deployment_issuance;
#[cfg(target_os = "linux")]
mod deployment_pg_fault;
#[cfg(target_os = "macos")]
mod source_interleavings;
mod confirmation_commit_reply;

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "由宿主部署故障用例显式启动"]
async fn storage_deployment_commit_reply_relay() {
    deployment_pg_fault::run().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_observes_exact_backtest_v2_preparation() {
    backtest_preparation::exact_preparation().await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn storage_admission_observes_exact_backtest_v2_preparation() {
    source_interleavings::verify().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_observes_absent_original_command() {
    admission_recovery::observes_absent().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_observes_held_original_command() {
    admission_recovery::observes_held().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_recovers_original_receipt_after_lost_commit_reply() {
    admission_recovery::lost_commit_reply().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_rejects_partial_commit_and_preserves_durability() {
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
    research_novelty::rechecks_original_decision().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_novelty_rejects_incomplete_or_superseded_cut() {
    research_novelty::rejects_incomplete_or_superseded_cut().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_generation_binds_loaded_linux_artifact_and_exact_work() {
    runtime_generation::binds_loaded_linux_artifact_and_exact_work().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_generation_rejects_mismatched_or_released_binding() {
    runtime_generation::rejects_mismatched_or_released_binding().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_concurrent_duplicate_replays_original_receipt() {
    research_novelty::concurrent_duplicate_replays_original_receipt().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn storage_admission_rejects_identity_conflicts() {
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
    let database = required(DATABASE);
    assert!(database.ends_with("_test") && database != "_test");
    let config: Config = required(NODE_DSN)
        .parse()
        .unwrap_or_else(|_| panic!("PostgreSQL 夹具连接配置无效"));
    let [Host::Tcp(host)] = config.get_hosts() else {
        panic!("夹具需要 PostgreSQL 本机回环连接");
    };
    assert!(host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()));
    assert!(config.get_hostaddrs().is_empty());
    assert!(config.get_ports().len() <= 1);
    assert_eq!(config.get_dbname(), Some(database.as_str()));
    assert_eq!(config.get_ssl_mode(), SslMode::Disable);
    config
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
