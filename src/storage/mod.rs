//! Backend storage connections and read-only environment checks.

mod clickhouse;
mod config;
mod migrations;
mod postgres;
pub(crate) mod protected_files;

pub(crate) use clickhouse::{
    Connection as ClickHouseConnection, expected_partition, physical_fields,
};
pub(crate) use postgres::admission::{
    OriginalPreparation, PREPARATION_LIMIT, admission_receipt, backtest_run_id, canonical,
    consume_backtest_reservation, consume_research_reservation, finish_research_preparation,
    insert_command, insert_receipt, observe_original_command, preparation_identity_taken,
    prepare_original, read_backtest_preparation_by_id, read_preparation, read_preparation_record,
    read_research_preparation_by_id, research_run_id, stamp,
};
pub(crate) use postgres::factor_build::{
    build_factor, read_build_state, read_ready_factor, read_ready_factors, research_parameters,
};
pub(crate) use postgres::{AuthoritySession, AuthorityTransaction, StorageError};
pub(crate) use postgres::{ControlWriter, WriteTurn};
pub(crate) use postgres::{attempt, publication};

use reqwest::Url;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fmt, net::IpAddr, time::Duration};

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) struct PostgresSettings {
    dsn: String,
    builder_dsn: String,
    reader_dsn: String,
    database: String,
    semantic_store: String,
}

impl PostgresSettings {
    pub(crate) fn semantic_store(&self) -> &str {
        &self.semantic_store
    }

    pub(crate) fn from_env() -> Result<Self, PreflightError> {
        Self::read(&config::from_env()?)
    }

    fn read(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, PreflightError> {
        let required = required_setting(lookup);
        let dsn = required("ONLYALPHA_POSTGRES_DSN")?;
        let builder_dsn = required("ONLYALPHA_POSTGRES_BUILDER_DSN")?;
        let (reader_dsn, database, semantic_store) = Self::reader(lookup)?;
        Ok(Self {
            dsn,
            builder_dsn,
            reader_dsn,
            database,
            semantic_store,
        })
    }

    /// 独立结果读取进程只接收读者登录与目标数据库、命名空间。
    fn reader(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<(String, String, String), PreflightError> {
        let required = required_setting(lookup);
        let reader_dsn = required("ONLYALPHA_POSTGRES_READER_DSN")?;
        let database = required("ONLYALPHA_POSTGRES_DATABASE")?;
        if !postgres_database(&database)
            || !crate::runtime_generation::diagnostic::database_allowed(&database)
        {
            return Err(PreflightError::InvalidSetting(
                "ONLYALPHA_POSTGRES_DATABASE",
            ));
        }
        let semantic_store = required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")?;
        if !uuid4(&semantic_store)
            || crate::runtime_generation::diagnostic::DEVELOPMENT_STORE
                .is_some_and(|id| id != semantic_store)
        {
            return Err(PreflightError::InvalidSetting(
                "ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID",
            ));
        }
        Ok((reader_dsn, database, semantic_store))
    }
}

pub(crate) struct ClickHouseSettings {
    url: Url,
    database: String,
    user: String,
    password: String,
    roles: BTreeSet<String>,
    storage_policy: String,
    policy_reader_user: String,
    policy_reader_password: String,
    ingest: Option<(String, String)>,
}

struct Settings {
    postgres: PostgresSettings,
    clickhouse: ClickHouseSettings,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreflightError {
    MissingSetting(&'static str),
    InvalidSetting(&'static str),
    PostgresConnection,
    PostgresIdentity,
    PostgresPermissions,
    PostgresSchema,
    PostgresMigrations,
    ClickHouseConnection,
    ClickHouseIdentity,
    ClickHousePermissions,
    ClickHouseRowPolicy,
    ClickHouseSchema,
    ClickHouseMigrations,
}

impl fmt::Display for PreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSetting(key) => write!(f, "缺少预检配置 {key}"),
            Self::InvalidSetting(key) => write!(f, "预检配置无效 {key}"),
            Self::PostgresConnection => f.write_str("PostgreSQL 连接不可用或传输方式不受支持"),
            Self::PostgresIdentity => {
                f.write_str("PostgreSQL 数据库、登录身份或语义命名空间不匹配")
            }
            Self::PostgresPermissions => f.write_str("PostgreSQL 登录角色或有效权限不匹配"),
            Self::PostgresSchema => f.write_str("PostgreSQL 现行存储结构未通过核验"),
            Self::PostgresMigrations => f.write_str("PostgreSQL 迁移账本缺失、无法读取或不匹配"),
            Self::ClickHouseConnection => f.write_str("ClickHouse 连接不可用或请求超时"),
            Self::ClickHouseIdentity => f.write_str("ClickHouse 命名空间、用户或角色不匹配"),
            Self::ClickHousePermissions => f.write_str("ClickHouse 有效权限不匹配"),
            Self::ClickHouseRowPolicy => f.write_str("ClickHouse 正式存储范围存在行策略"),
            Self::ClickHouseSchema => f.write_str("ClickHouse 行情表结构未通过核验"),
            Self::ClickHouseMigrations => f.write_str("ClickHouse 迁移账本缺失、无法读取或不匹配"),
        }
    }
}

impl std::error::Error for PreflightError {}

/// Check the configured isolation, authority and migration state over read-only connections.
pub async fn preflight() -> Result<(), PreflightError> {
    let settings = Settings::read(config::from_env()?)?;
    let limit = Duration::from_secs(30);
    let postgres = async {
        tokio::time::timeout(limit, postgres::verify(&settings.postgres))
            .await
            .map_err(|_| PreflightError::PostgresConnection)?
    };
    let clickhouse = async {
        tokio::time::timeout(limit, clickhouse::verify(&settings.clickhouse))
            .await
            .map_err(|_| PreflightError::ClickHouseConnection)?
    };
    tokio::try_join!(postgres, clickhouse)?;
    Ok(())
}

impl Settings {
    fn read(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, PreflightError> {
        Ok(Self {
            postgres: PostgresSettings::read(&lookup)?,
            clickhouse: ClickHouseSettings::read(&lookup)?,
        })
    }
}

impl ClickHouseSettings {
    pub(crate) fn from_env() -> Result<Self, PreflightError> {
        Self::read(&config::from_env()?)
    }

    fn read(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, PreflightError> {
        let required = required_setting(lookup);

        let url = clickhouse_url(&required("ONLYALPHA_CLICKHOUSE_URL")?)?;
        let database = required("ONLYALPHA_CLICKHOUSE_DATABASE")?;
        if !identifier(&database)
            || !crate::runtime_generation::diagnostic::database_allowed(&database)
            || ["default", "system", "information_schema"]
                .iter()
                .any(|name| database.eq_ignore_ascii_case(name))
        {
            return Err(PreflightError::InvalidSetting(
                "ONLYALPHA_CLICKHOUSE_DATABASE",
            ));
        }
        let user = required("ONLYALPHA_CLICKHOUSE_USER")?;
        let password = required("ONLYALPHA_CLICKHOUSE_PASSWORD")?;
        let roles = lookup("ONLYALPHA_CLICKHOUSE_ROLES")
            .ok_or(PreflightError::MissingSetting("ONLYALPHA_CLICKHOUSE_ROLES"))?;
        let mut expected_roles = BTreeSet::new();
        for role in roles.split(',').filter(|_| !roles.is_empty()) {
            if !identifier(role) || !expected_roles.insert(role.to_owned()) {
                return Err(PreflightError::InvalidSetting("ONLYALPHA_CLICKHOUSE_ROLES"));
            }
        }
        let storage_policy = required("ONLYALPHA_CLICKHOUSE_STORAGE_POLICY")?;
        let policy_reader_user = required("ONLYALPHA_CLICKHOUSE_POLICY_READER_USER")?;
        if policy_reader_user == user {
            return Err(PreflightError::InvalidSetting(
                "ONLYALPHA_CLICKHOUSE_POLICY_READER_USER",
            ));
        }
        let policy_reader_password = required("ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD")?;
        Ok(Self {
            url,
            database,
            user,
            password,
            roles: expected_roles,
            storage_policy,
            policy_reader_user,
            policy_reader_password,
            // 与已验证的端点共用同一次读取，发布时不能改用另一份文件中的登录。
            ingest: lookup("ONLYALPHA_CLICKHOUSE_INGEST_USER")
                .zip(lookup("ONLYALPHA_CLICKHOUSE_INGEST_PASSWORD")),
        })
    }
}

fn required_setting(
    lookup: &impl Fn(&str) -> Option<String>,
) -> impl Fn(&'static str) -> Result<String, PreflightError> + '_ {
    move |key| {
        lookup(key)
            .filter(|value| !value.trim().is_empty())
            .ok_or(PreflightError::MissingSetting(key))
    }
}

fn clickhouse_url(value: &str) -> Result<Url, PreflightError> {
    let invalid = PreflightError::InvalidSetting("ONLYALPHA_CLICKHOUSE_URL");
    let url = Url::parse(value).map_err(|_| invalid)?;
    if !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(invalid);
    }
    match url.scheme() {
        "https" => Ok(url),
        "http"
            if url
                .host_str()
                .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
                .is_some_and(|address| address.is_loopback()) =>
        {
            Ok(url)
        }
        _ => Err(invalid),
    }
}

fn postgres_database(value: &str) -> bool {
    identifier(value)
        && value.len() <= 63
        && !["postgres", "template0", "template1", "_test"]
            .iter()
            .any(|name| value.eq_ignore_ascii_case(name))
}

fn identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn uuid4(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes[14] == b'4'
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b')
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}
