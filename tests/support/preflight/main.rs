use std::{env, process::Command};

use onlyalpha::storage::{PreflightError, preflight};

#[path = "../postgres_fixture.rs"]
mod postgres_fixture;
mod unreachable;
use postgres_fixture::{fixture_config, verify_logins};
use unreachable::Fault;

const NODE_DSN: &str = "ONLYALPHA_POSTGRES_DSN";
const BUILDER_DSN: &str = "ONLYALPHA_POSTGRES_BUILDER_DSN";
const READER_DSN: &str = "ONLYALPHA_POSTGRES_READER_DSN";
const POSTGRES_DATABASE: &str = "ONLYALPHA_POSTGRES_TEST_DATABASE";
const POSTGRES_STORE: &str = "ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID";
const CLICKHOUSE_DATABASE: &str = "ONLYALPHA_CLICKHOUSE_TEST_DATABASE";
const PREFLIGHT_CASE: &str = "configured_isolated_databases_pass_backend_preflight";
// 只允许存储预检实际读取的字段。反例使用同名覆盖，不传递夹具目录或其他登录。
const SETTINGS: [&str; 13] = [
    NODE_DSN,
    BUILDER_DSN,
    READER_DSN,
    POSTGRES_DATABASE,
    POSTGRES_STORE,
    CLICKHOUSE_DATABASE,
    "ONLYALPHA_CLICKHOUSE_URL",
    "ONLYALPHA_CLICKHOUSE_USER",
    "ONLYALPHA_CLICKHOUSE_PASSWORD",
    "ONLYALPHA_CLICKHOUSE_ROLES",
    "ONLYALPHA_CLICKHOUSE_STORAGE_POLICY",
    "ONLYALPHA_CLICKHOUSE_POLICY_READER_USER",
    "ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD",
];

include!("../../issue/test_preflight_isolated_databases.rs");

include!("../../issue/test_preflight_postgres_config.rs");

include!("../../issue/test_preflight_postgres_store.rs");

include!("../../issue/test_preflight_postgres_login.rs");

include!("../../issue/test_preflight_migration_digest.rs");

include!("../../issue/test_preflight_history_trigger.rs");

include!("../../issue/test_preflight_factor_enqueue.rs");

include!("../../issue/test_preflight_factor_key.rs");

include!("../../issue/test_preflight_source_history.rs");

include!("../../issue/test_preflight_history_frontier.rs");

include!("../../issue/test_preflight_history_key.rs");

include!("../../issue/test_preflight_identity_key.rs");

include!("../../issue/test_preflight_clickhouse_database.rs");

include!("../../issue/test_preflight_clickhouse_policy.rs");

include!("../../issue/test_preflight_postgres_connection.rs");

include!("../../issue/test_preflight_clickhouse_connection.rs");

fn assert_postgres_login_rejected(fixture_dsn: &str) {
    let database = required_fixture_setting(POSTGRES_DATABASE);
    verify_logins(
        &[NODE_DSN, BUILDER_DSN, READER_DSN, fixture_dsn].map(|key| fixture_config(&database, key)),
    );
    let mut command = preflight_command();
    command.env(NODE_DSN, required_fixture_setting(fixture_dsn));
    assert_preflight_rejection(command, PreflightError::PostgresPermissions);
}

fn assert_postgres_database_rejected(fixture_database: &str, expected: PreflightError) {
    let database = required_fixture_setting(fixture_database);
    let base = required_fixture_setting(POSTGRES_DATABASE);
    assert_ne!(base, database);
    let prefix = fixture_database.strip_suffix("_DATABASE").unwrap();
    let mut configs = [NODE_DSN, BUILDER_DSN, READER_DSN]
        .map(|key| fixture_config(&base, key))
        .to_vec();
    let mut command = preflight_command();
    command.env(POSTGRES_DATABASE, &database);
    for (key, role) in [
        (NODE_DSN, "NODE"),
        (BUILDER_DSN, "BUILDER"),
        (READER_DSN, "READER"),
    ] {
        let fixture_key = format!("{prefix}_{role}_DSN");
        configs.push(fixture_config(&database, &fixture_key));
        command.env(key, required_fixture_setting(&fixture_key));
    }
    verify_logins(&configs);
    assert_preflight_rejection(command, expected);
}

fn required_fixture_setting(key: &str) -> String {
    env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| panic!("缺少预检测试夹具配置 {key}"))
}

fn preflight_command() -> Command {
    let mut command = empty_preflight_command();
    command.envs(
        SETTINGS
            .into_iter()
            .filter_map(|key| env::var_os(key).map(|value| (key, value))),
    );
    command
}

fn empty_preflight_command() -> Command {
    let mut command = Command::new(env::current_exe().expect("预检测试二进制路径"));
    command.env_clear();
    command.args(["--exact", PREFLIGHT_CASE, "--nocapture"]);
    if env::var("RUST_TEST_THREADS").as_deref() == Ok("1") {
        command.arg("--test-threads=1");
    }
    command
}

fn assert_preflight_rejection(command: Command, expected: PreflightError) {
    observe_rejection(command, expected, None);
}

fn observe_rejection(
    mut command: Command,
    expected: PreflightError,
    listener: Option<&std::net::TcpListener>,
) {
    assert!(
        command
            .get_envs()
            .all(|(key, _)| SETTINGS.iter().any(|name| key == *name))
    );
    assert_eq!(
        command
            .get_args()
            .filter(|arg| *arg == "--test-threads=1")
            .count(),
        usize::from(env::var("RUST_TEST_THREADS").as_deref() == Ok("1")),
    );
    let output = match listener {
        Some(listener) => unreachable::observe(command, listener),
        None => command.output().expect("启动隔离预检用例"),
    };
    assert_eq!(output.status.code(), Some(101), "预检应以失败退出");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 failed"));
    let diagnosis = format!("Backend 预检错误 {expected:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .any(|line| line == diagnosis),
        "预检应返回 {expected:?}"
    );
}
