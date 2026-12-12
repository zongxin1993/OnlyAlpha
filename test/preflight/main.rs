use std::{env, net::TcpListener, process::Command};

use onlyalpha::storage::{PreflightError, preflight};

const NODE_DSN: &str = "ONLYALPHA_POSTGRES_DSN";
const BUILDER_DSN: &str = "ONLYALPHA_POSTGRES_BUILDER_DSN";
const READER_DSN: &str = "ONLYALPHA_POSTGRES_READER_DSN";
const POSTGRES_DATABASE: &str = "ONLYALPHA_POSTGRES_TEST_DATABASE";
const POSTGRES_STORE: &str = "ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID";
const CLICKHOUSE_DATABASE: &str = "ONLYALPHA_CLICKHOUSE_TEST_DATABASE";
const PREFLIGHT_CASE: &str = "configured_isolated_databases_pass_backend_preflight";

#[tokio::test]
async fn configured_isolated_databases_pass_backend_preflight() {
    preflight()
        .await
        .unwrap_or_else(|error| panic!("Backend 预检错误 {error:?}\n{error}"));
}

#[test]
fn preflight_rejects_missing_postgres_configuration() {
    let mut command = preflight_command();
    command.env_clear();
    assert_preflight_rejection(command, PreflightError::MissingSetting(NODE_DSN));
}

#[test]
fn preflight_rejects_non_test_database_configuration() {
    let mut command = preflight_command();
    command.env_clear().envs([
        (NODE_DSN, "host=127.0.0.1"),
        (BUILDER_DSN, "host=127.0.0.1"),
        (READER_DSN, "host=127.0.0.1"),
        (POSTGRES_DATABASE, "onlyalpha"),
    ]);
    assert_preflight_rejection(command, PreflightError::InvalidSetting(POSTGRES_DATABASE));
}

#[test]
fn preflight_rejects_wrong_postgres_store() {
    let wrong_store = "c14cc270-d1a5-4b87-8c42-3bc0c44437ac";
    assert!(required_fixture_setting(POSTGRES_STORE) != wrong_store);
    let mut command = preflight_command();
    command.env(POSTGRES_STORE, wrong_store);
    assert_preflight_rejection(command, PreflightError::PostgresIdentity);
}

#[test]
fn preflight_rejects_underprivileged_postgres_login() {
    assert_postgres_login_rejected("ONLYALPHA_PREFLIGHT_PG_UNDERPRIVILEGED_DSN");
}

#[test]
fn preflight_rejects_overprivileged_postgres_login() {
    assert_postgres_login_rejected("ONLYALPHA_PREFLIGHT_PG_OVERPRIVILEGED_DSN");
}

#[test]
fn preflight_rejects_mismatched_postgres_migration_digest() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_BAD_LEDGER_DATABASE",
        PreflightError::PostgresMigrations,
    );
}

#[test]
fn preflight_rejects_disabled_research_history_trigger() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_DISABLED_HISTORY_DATABASE",
        PreflightError::PostgresSchema,
    );
}

#[test]
fn preflight_rejects_disabled_factor_build_enqueue() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_DISABLED_FACTOR_ENQUEUE_DATABASE",
        PreflightError::PostgresSchema,
    );
}

#[test]
fn preflight_rejects_unprivileged_factor_build_enqueue() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_UNPRIVILEGED_FACTOR_ENQUEUE_DATABASE",
        PreflightError::PostgresSchema,
    );
}

#[test]
fn preflight_rejects_deferrable_factor_build_request_key() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_DEFERRABLE_FACTOR_REQUEST_DATABASE",
        PreflightError::PostgresSchema,
    );
}

#[test]
fn preflight_rejects_unprotected_research_source_history() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_UNPROTECTED_HISTORY_DATABASE",
        PreflightError::PostgresSchema,
    );
}

#[test]
fn preflight_rejects_missing_research_history_frontier() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_MISSING_HISTORY_FRONTIER_DATABASE",
        PreflightError::PostgresSchema,
    );
}

#[test]
fn preflight_rejects_research_history_without_event_key() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_HISTORY_WITHOUT_KEY_DATABASE",
        PreflightError::PostgresSchema,
    );
}

#[test]
fn preflight_rejects_closed_cut_without_identity_key() {
    assert_postgres_database_rejected(
        "ONLYALPHA_PREFLIGHT_PG_CLOSED_CUT_WITHOUT_KEY_DATABASE",
        PreflightError::PostgresSchema,
    );
}

#[test]
fn preflight_rejects_wrong_clickhouse_database() {
    let mut command = preflight_command();
    command.env(
        CLICKHOUSE_DATABASE,
        format!("onlyalpha_preflight_absent_{}", std::process::id()),
    );
    assert_preflight_rejection(command, PreflightError::ClickHouseIdentity);
}

#[test]
fn preflight_rejects_clickhouse_row_policy() {
    let database = required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_DATABASE");
    assert!(required_fixture_setting(CLICKHOUSE_DATABASE) != database);
    let mut command = preflight_command();
    command
        .env(CLICKHOUSE_DATABASE, database)
        .env("ONLYALPHA_CLICKHOUSE_ROLES", "")
        .env(
            "ONLYALPHA_CLICKHOUSE_USER",
            required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_USER"),
        )
        .env(
            "ONLYALPHA_CLICKHOUSE_PASSWORD",
            required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_PASSWORD"),
        )
        .env(
            "ONLYALPHA_CLICKHOUSE_POLICY_READER_USER",
            required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_AUDIT_USER"),
        )
        .env(
            "ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD",
            required_fixture_setting("ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_AUDIT_PASSWORD"),
        );
    assert_preflight_rejection(command, PreflightError::ClickHouseRowPolicy);
}

#[test]
fn preflight_rejects_unreachable_postgres() {
    let listener = unresponsive_loopback();
    let port = listener.local_addr().expect("回环监听地址").port();
    let database = required_fixture_setting(POSTGRES_DATABASE);
    let mut command = preflight_command();
    for (key, user) in [
        (NODE_DSN, "preflight_node"),
        (BUILDER_DSN, "preflight_builder"),
        (READER_DSN, "preflight_reader"),
    ] {
        command.env(
            key,
            format!("host=127.0.0.1 port={port} user={user} dbname={database} sslmode=disable"),
        );
    }
    assert_preflight_rejection(command, PreflightError::PostgresConnection);
}

#[test]
fn preflight_rejects_unreachable_clickhouse() {
    let listener = unresponsive_loopback();
    let address = listener.local_addr().expect("回环监听地址");
    let mut command = preflight_command();
    command.env("ONLYALPHA_CLICKHOUSE_URL", format!("http://{address}"));
    assert_preflight_rejection(command, PreflightError::ClickHouseConnection);
}

fn unresponsive_loopback() -> TcpListener {
    // Hold the address until the real driver ends its bounded attempt. No reply is sent.
    TcpListener::bind(("127.0.0.1", 0)).expect("为不可达场景保留回环地址")
}

fn assert_postgres_login_rejected(fixture_dsn: &str) {
    let fixture_dsn = required_fixture_setting(fixture_dsn);
    let config: tokio_postgres::Config = fixture_dsn.parse().expect("预检角色夹具 DSN 无效");
    let database = config.get_dbname().expect("预检角色夹具缺少显式库名");
    let mut command = preflight_command();
    configure_fixture_database(&mut command, database);
    command.env(NODE_DSN, fixture_dsn);
    assert_preflight_rejection(command, PreflightError::PostgresPermissions);
}

fn assert_postgres_database_rejected(fixture_database: &str, expected: PreflightError) {
    let database = required_fixture_setting(fixture_database);
    assert_ne!(required_fixture_setting(POSTGRES_DATABASE), database);
    let mut command = preflight_command();
    configure_fixture_database(&mut command, &database);
    assert_preflight_rejection(command, expected);
}

fn configure_fixture_database(command: &mut Command, database: &str) {
    assert!(database.ends_with("_test"));
    assert!(
        database
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    );
    command.env(POSTGRES_DATABASE, database);
    if let Ok(store) = env::var("ONLYALPHA_PREFLIGHT_PG_FIXTURE_STORE_ID") {
        command.env(POSTGRES_STORE, store);
    }
    for (key, fixture_key) in [
        (NODE_DSN, "ONLYALPHA_PREFLIGHT_PG_FIXTURE_NODE_DSN"),
        (BUILDER_DSN, "ONLYALPHA_PREFLIGHT_PG_FIXTURE_BUILDER_DSN"),
        (READER_DSN, "ONLYALPHA_PREFLIGHT_PG_FIXTURE_READER_DSN"),
    ] {
        let dsn = env::var(fixture_key).unwrap_or_else(|_| required_fixture_setting(key));
        // Both driver DSN forms apply the last dbname parameter.
        let separator = if dsn.starts_with("postgres://") || dsn.starts_with("postgresql://") {
            if dsn.contains('?') { "&" } else { "?" }
        } else {
            " "
        };
        command.env(key, format!("{dsn}{separator}dbname={database}"));
    }
}

fn required_fixture_setting(key: &str) -> String {
    env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| panic!("缺少预检测试夹具配置 {key}"))
}

fn preflight_command() -> Command {
    // A new process allows per-case settings without changing the test process environment.
    let mut command = Command::new(env::current_exe().expect("预检测试二进制路径"));
    command.args(["--exact", PREFLIGHT_CASE, "--nocapture"]);
    command
}

fn assert_preflight_rejection(mut command: Command, expected: PreflightError) {
    let output = command.output().expect("启动隔离预检用例");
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
