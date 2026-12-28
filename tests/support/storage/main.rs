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
fn scenario(name: &'static str, work: impl Future<Output = ()>) -> impl Future<Output = ()> {
    // 在构造组合用例的 Future 前固定场景，避免外层轮询帧继续携带整个场景。
    let work = Box::pin(work);
    async move {
        report(format_args!("scenario start {name}"));
        work.await;
        report(format_args!("scenario end {name}"));
    }
}

#[cfg(target_os = "linux")]
mod attempt;
#[cfg(target_os = "linux")]
mod control;
mod factor_confirmation;
#[path = "../postgres_fixture.rs"]
mod postgres_fixture;
mod research_dataset;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod supervision;

include!("../../issue/test_storage_run_recovery.rs");

#[cfg(target_os = "linux")]
mod minute_strategy;
#[cfg(target_os = "linux")]
mod receipt_observation;
#[cfg(target_os = "linux")]
mod research_day;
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

const DATABASE: &str = "ONLYALPHA_POSTGRES_DATABASE";
const NODE_DSN: &str = "ONLYALPHA_POSTGRES_DSN";
const DENIED_CASE: &str = "storage_admission_denies_unprepared_original_command";
const WAIT: Duration = Duration::from_secs(30);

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
        postgres_fixture::check_test_databases().expect("测试登录未隔离");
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
#[path = "../../../src/storage/postgres/attempt/claim_sql.rs"]
mod claim_sql;
use claim_sql::tables;
mod confirmation_commit_reply;
#[cfg(target_os = "linux")]
mod deployment_issuance;
#[cfg(target_os = "linux")]
mod deployment_pg_fault;
mod generation_capabilities;
#[path = "../../../src/storage/postgres/attempt/lease.rs"]
mod lease;
mod manual_migration;
#[cfg(target_os = "linux")]
mod market_rule_fixture;
#[path = "../../../src/storage/postgres/publication/sql.rs"]
mod publication_sql;
#[cfg(target_os = "linux")]
#[path = "../../../src/storage/postgres/attempt/renewal.rs"]
mod renewal;
#[cfg(target_os = "linux")]
mod source_interleavings;
#[cfg(target_os = "linux")]
mod source_negative_evidence;
#[path = "attempt/wire.rs"]
mod wire;
mod worker;

include!("../../issue/test_storage_manual_preparation.rs");

include!("../../issue/test_storage_backtest_reservation.rs");

include!("../../release/test_storage_installation.rs");

include!("../../release/test_storage_admission_upgrade.rs");

include!("../../issue/test_storage_deployment_inputs.rs");

include!("../../issue/test_storage_deployment_snapshot.rs");

include!("../../issue/test_storage_deployment_receipt.rs");

include!("../../issue/test_storage_preparation_observation.rs");

include!("../../issue/test_storage_preparation_recheck.rs");

include!("../../issue/test_storage_command_observation.rs");

include!("../../issue/test_storage_receipt_recovery.rs");

include!("../../issue/test_storage_commit_durability.rs");

include!("../../issue/test_storage_dataset_sealing.rs");

include!("../../issue/test_storage_dataset_validation.rs");

include!("../../issue/test_storage_novelty_decision.rs");

include!("../../issue/test_storage_novelty_cut.rs");

include!("../../issue/test_storage_generation_binding.rs");

include!("../../issue/test_storage_admission_replay.rs");

include!("../../issue/test_storage_admission_identity.rs");

include!("../../issue/test_storage_admission_preparation.rs");

include!("../../issue/test_storage_observation_grant.rs");

include!("../../issue/test_storage_observation_connection.rs");

include!("../../issue/test_publication_observation.rs");

fn isolated_config() -> Config {
    postgres_fixture::fixture_config(&required(DATABASE), NODE_DSN)
}

fn required(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("缺少测试配置 {name}"))
}

fn spot_probe_path() -> std::path::PathBuf {
    let path = std::path::PathBuf::from(required("ONLYALPHA_BACKTEST_MARKET_WASM"));
    assert_eq!(path, path.canonicalize().unwrap());
    assert_eq!(path.file_name().unwrap(), "spot-probe.wasm");
    path
}

fn service() -> AdmissionService {
    postgres_fixture::check_test_databases().expect("测试登录未隔离");
    AdmissionService::from_env()
        .unwrap_or_else(|error| panic!("Backend 受理入口加载失败 {error:?}"))
}

fn subject() -> AuthenticatedSubject {
    postgres_fixture::check_test_databases().expect("测试登录未隔离");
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
