use std::{net::IpAddr, time::Duration};

use tokio::time::timeout;
use tokio_postgres::{
    Client, Config, Connection, IsolationLevel, Socket, Transaction,
    config::{Host, SslMode},
    error::SqlState,
    tls::{NoTls, NoTlsStream},
};

use super::{
    PostgresSettings, PreflightError,
    migrations::{POSTGRES, verify_ledger},
};

pub(super) mod admission;
pub(crate) mod attempt;
pub(super) mod factor_build;
pub(crate) mod publication;
mod session;
pub(crate) use session::{AuthoritySession, AuthorityTransaction, ControlWriter, StorageError, WriteTurn};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const INSPECTION_TIMEOUT: Duration = Duration::from_secs(15);

const SESSION: &str = "SELECT current_database()::text, session_user::text, current_user::text, \
    current_setting('server_version_num')::int / 10000, \
    current_setting('transaction_read_only') = 'on', NOT pg_is_in_recovery(), \
    system_user IS NOT NULL, current_setting('session_replication_role') = 'origin'";

// Select the last defining migration for each guard. Compare its raw dollar-
// quoted body with pg_proc.prosrc, independently of the recorded ledger hash.
const GUARD_MIGRATIONS: &[(&str, &str)] = &[
    (
        "manual_backtest_content_guard",
        "0098_manual_backtest_evidence",
    ),
    (
        "manual_qualification_source_capture",
        "0098_manual_backtest_evidence",
    ),
    (
        "strategy_validation_publication_relation_guard",
        "0097_backtest_recorded_preparation",
    ),
    (
        "backtest_source_scope_guard",
        "0096_market_acquisition_source",
    ),
    (
        "backtest_deployment_registration_guard",
        "0094_backtest_deployment_authority",
    ),
    (
        "backtest_deployment_issuance_guard",
        "0094_backtest_deployment_authority",
    ),
    (
        "native_factor_research_relation_guard",
        "0073_native_factor_authoring_generation",
    ),
    ("job_content_immutable", "0077_factor_program_bindings"),
    (
        "private_asset_revision_immutable",
        "0027_private_asset_authoring_authority",
    ),
    ("factor_build_request_guard", "0079_factor_build_requests"),
    ("factor_enqueue_default_build", "0079_factor_build_requests"),
    ("job_publication_closure_guard", "0099_job_result_plan"),
    (
        "research_publication_causal_reference_guard",
        "0084_research_result_scientific_identity",
    ),
    (
        "job_serialize_successful_attempt",
        "0085_job_successful_attempt_publication",
    ),
    (
        "job_successful_attempt_publication_guard",
        "0085_job_successful_attempt_publication",
    ),
];

const SOURCE_HISTORY_MIGRATIONS: &[(&str, &str)] = &[
    (
        "research_source_history_immutable",
        "0023_research_source_closed_cut",
    ),
    ("job_research_source_capture", "0078_job_publication"),
    (
        "research_source_capture_change",
        "0050_chart_native_execution_entry",
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Login {
    Node,
    Builder,
    Reader,
    Deployment,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectionPurpose {
    Preflight,
    Runtime,
}

impl Login {
    fn profile(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Builder => "builder",
            Self::Reader => "reader",
            Self::Deployment => "deployment",
        }
    }

    fn role_switches(self) -> &'static [(&'static str, &'static str)] {
        const READER: (&str, &str) = (
            "SET LOCAL ROLE onlyalpha_job_reader",
            "onlyalpha_job_reader",
        );
        match self {
            Self::Node => &[
                READER,
                (
                    "SET LOCAL ROLE onlyalpha_job_publisher",
                    "onlyalpha_job_publisher",
                ),
            ],
            Self::Builder => &[(
                "SET LOCAL ROLE onlyalpha_factor_builder",
                "onlyalpha_factor_builder",
            )],
            Self::Reader => &[READER],
            Self::Deployment => &[],
        }
    }
}

pub(super) async fn verify(settings: &PostgresSettings) -> Result<(), PreflightError> {
    let node = isolated_config(&settings.dsn, &settings.database)?;
    let builder = isolated_config(&settings.builder_dsn, &settings.database)?;
    let reader = isolated_config(&settings.reader_dsn, &settings.database)?;
    if node.get_user() == builder.get_user()
        || node.get_user() == reader.get_user()
        || builder.get_user() == reader.get_user()
        || [&builder, &reader]
            .iter()
            .any(|config| config.get_hosts() != node.get_hosts() || port(config) != port(&node))
    {
        return Err(PreflightError::PostgresIdentity);
    }

    for (config, login) in [
        (node, Login::Node),
        (builder, Login::Builder),
        (reader, Login::Reader),
    ] {
        verify_login(&config, login, settings).await?;
    }
    Ok(())
}

fn port(config: &Config) -> u16 {
    config.get_ports().first().copied().unwrap_or(5432)
}

fn isolated_config(dsn: &str, database: &str) -> Result<Config, PreflightError> {
    let mut config: Config = dsn
        .parse()
        .map_err(|_| PreflightError::PostgresConnection)?;
    if !super::postgres_database(database)
        || config.get_dbname() != Some(database)
        || config.get_user().is_none_or(str::is_empty)
    {
        return Err(PreflightError::PostgresIdentity);
    }

    let isolated_host = match config.get_hosts() {
        [Host::Tcp(host)] => host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback()),
        #[cfg(unix)]
        [Host::Unix(path)] => path.is_absolute(),
        _ => false,
    };
    if !isolated_host
        || !config.get_hostaddrs().is_empty()
        || config.get_ports().len() > 1
        || config.get_ssl_mode() != SslMode::Disable
        || config.get_options().is_some()
    {
        return Err(PreflightError::PostgresConnection);
    }
    config.connect_timeout(CONNECT_TIMEOUT);
    Ok(config)
}

async fn verify_login(
    config: &Config,
    login: Login,
    settings: &PostgresSettings,
) -> Result<(), PreflightError> {
    let user = config.get_user().ok_or(PreflightError::PostgresIdentity)?;
    let (mut client, connection) = connect(config).await?;

    // The connection driver lives in this future. Failure, timeout and dropped
    // callers all close the physical session without leaving a role in use.
    tokio::select! {
        _ = connection => Err(PreflightError::PostgresConnection),
        result = timeout(INSPECTION_TIMEOUT, async {
            let transaction = client
                .build_transaction()
                .isolation_level(IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()
                .await
                .map_err(|_| PreflightError::PostgresConnection)?;
            verify_transaction(
                &transaction, user, login, &settings.database, &settings.semantic_store,
                ConnectionPurpose::Preflight,
            ).await?;
            transaction.rollback().await.map_err(|_| PreflightError::PostgresConnection)
        }) => result.map_err(|_| PreflightError::PostgresConnection)?,
    }
}

async fn connect(
    config: &Config,
) -> Result<(Client, Connection<Socket, NoTlsStream>), PreflightError> {
    timeout(CONNECT_TIMEOUT, config.connect(NoTls))
        .await
        .map_err(|_| PreflightError::PostgresConnection)?
        .map_err(|_| PreflightError::PostgresConnection)
}

async fn verify_transaction(
    tx: &Transaction<'_>,
    user: &str,
    login: Login,
    database: &str,
    semantic_store: &str,
    purpose: ConnectionPurpose,
) -> Result<(), PreflightError> {
    tx.batch_execute(
        "SET LOCAL search_path = pg_catalog; SET LOCAL TIME ZONE 'UTC'; \
        SET LOCAL statement_timeout = '5s'; SET LOCAL lock_timeout = '2s';",
    )
    .await
    .map_err(|_| PreflightError::PostgresConnection)?;
    let identity = tx.query_one(SESSION, &[]).await.map_err(access_failure)?;
    if identity.get::<_, &str>(0) != database
        || identity.get::<_, &str>(1) != user
        || identity.get::<_, &str>(2) != user
        || identity.get::<_, i32>(3) != 18
        || !identity.get::<_, bool>(4)
        || !identity.get::<_, bool>(5)
        || !identity.get::<_, bool>(6)
    {
        return Err(PreflightError::PostgresIdentity);
    }
    if !identity.get::<_, bool>(7) {
        return Err(PreflightError::PostgresPermissions);
    }

    if login == Login::Deployment {
        verify_semantic_store(tx, semantic_store).await?;
        return verify_deployment_grants(tx, user, semantic_store).await;
    }
    let valid_login = tx
        .query_one(
            include_str!("postgres/login.sql"),
            &[&user, &login.profile()],
        )
        .await
        .map_err(access_failure)?;
    if !valid_login.get::<_, bool>(0) {
        return Err(PreflightError::PostgresPermissions);
    }

    if login == Login::Node {
        verify_schema(tx).await?;
        let grants = tx
            .query_one(include_str!("postgres/grants.sql"), &[])
            .await
            .map_err(access_failure)?;
        if !grants.get::<_, bool>(0) {
            return Err(PreflightError::PostgresPermissions);
        }
        verify_semantic_store(tx, semantic_store).await?;
        verify_migrations(tx).await?;
        let issuer = tx
            .query_opt(
                "SELECT login_name::text FROM public.backtest_deployment_issuer
                 WHERE semantic_store_id=$1::text::uuid AND enabled",
                &[&semantic_store],
            )
            .await
            .map_err(access_failure)?;
        if let Some(issuer) = issuer {
            verify_deployment_grants(tx, issuer.get(0), semantic_store).await?;
        } else if purpose == ConnectionPurpose::Preflight {
            return Err(PreflightError::PostgresPermissions);
        }
    }

    for (statement, role) in login.role_switches() {
        tx.batch_execute(statement).await.map_err(access_failure)?;
        verify_role(tx, user, role).await?;
        verify_semantic_store(tx, semantic_store).await?;
        tx.batch_execute("SET LOCAL ROLE NONE")
            .await
            .map_err(access_failure)?;
        verify_role(tx, user, user).await?;
    }
    Ok(())
}

async fn verify_deployment_grants(
    tx: &Transaction<'_>,
    user: &str,
    namespace: &str,
) -> Result<(), PreflightError> {
    let valid: bool = tx
        .query_one(
            include_str!("postgres/deployment_login.sql"),
            &[&user, &namespace],
        )
        .await
        .map_err(access_failure)?
        .get(0);
    valid
        .then_some(())
        .ok_or(PreflightError::PostgresPermissions)
}

async fn verify_schema(tx: &Transaction<'_>) -> Result<(), PreflightError> {
    let (mut names, mut sources): (Vec<_>, Vec<_>) = GUARD_MIGRATIONS
        .iter()
        .chain(SOURCE_HISTORY_MIGRATIONS)
        .map(|&(name, migration)| guard_body(name, migration).map(|body| (name, body)))
        .collect::<Option<Vec<_>>>()
        .ok_or(PreflightError::PostgresSchema)?
        .into_iter()
        .unzip();
    names.push("research_source_record");
    sources.push(
        function_body(
            "FUNCTION public.research_source_record(",
            "0050_chart_native_execution_entry",
        )
        .ok_or(PreflightError::PostgresSchema)?,
    );
    let manual = POSTGRES
        .iter()
        .find(|(id, _)| *id == "0098_manual_backtest_evidence")
        .and_then(|(_, bytes)| std::str::from_utf8(bytes).ok())
        .ok_or(PreflightError::PostgresSchema)?;
    let schema = tx
        .query_one(
            include_str!("postgres/schema.sql"),
            &[&names, &sources, &manual],
        )
        .await
        .map_err(|_| PreflightError::PostgresSchema)?;
    if !schema.get::<_, bool>(0) {
        return Err(PreflightError::PostgresSchema);
    }
    Ok(())
}

fn guard_body(name: &str, migration: &str) -> Option<&'static str> {
    function_body(
        &format!("FUNCTION public.{name}() RETURNS trigger"),
        migration,
    )
    .or_else(|| function_body(&format!("FUNCTION {name}() RETURNS trigger"), migration))
}

fn function_body(header: &str, migration: &str) -> Option<&'static str> {
    let &(_, source) = POSTGRES.iter().find(|(id, _)| *id == migration)?;
    let source = std::str::from_utf8(source).ok()?;
    let (_, declaration) = source.split_once(header)?;
    let (attributes, body) = declaration.split_once("AS $$")?;
    if attributes.contains(';') {
        return None;
    }
    body.split_once("$$;").map(|(body, _)| body)
}

async fn verify_role(tx: &Transaction<'_>, user: &str, role: &str) -> Result<(), PreflightError> {
    let row = tx
        .query_one(
            "SELECT session_user::text, current_user::text, system_user IS NOT NULL, \
             current_setting('session_replication_role') = 'origin'",
            &[],
        )
        .await
        .map_err(access_failure)?;
    if row.get::<_, &str>(0) != user
        || row.get::<_, &str>(1) != role
        || !row.get::<_, bool>(2)
        || !row.get::<_, bool>(3)
    {
        return Err(PreflightError::PostgresPermissions);
    }
    Ok(())
}

// 只有成功查回的身份或权限事实才能证明不匹配。锁超时、取消和断线均保持不可用。
fn identity_query_error(code: Option<&SqlState>) -> PreflightError {
    match code {
        Some(&SqlState::INSUFFICIENT_PRIVILEGE) => PreflightError::PostgresPermissions,
        _ => PreflightError::PostgresConnection,
    }
}

fn access_failure(error: tokio_postgres::Error) -> PreflightError {
    identity_query_error(error.code())
}

async fn verify_semantic_store(tx: &Transaction<'_>, expected: &str) -> Result<(), PreflightError> {
    let rows = tx.query(
        "SELECT singleton, semantic_store_id::text FROM public.research_deployment_semantic_store_binding LIMIT 2",
        &[],
    ).await.map_err(access_failure)?;
    let [row] = rows.as_slice() else {
        return Err(PreflightError::PostgresIdentity);
    };
    if row.try_get::<_, bool>(0).ok() != Some(true)
        || row.try_get::<_, &str>(1).ok() != Some(expected)
    {
        return Err(PreflightError::PostgresIdentity);
    }
    Ok(())
}

async fn verify_migrations(tx: &Transaction<'_>) -> Result<(), PreflightError> {
    let limit =
        i64::try_from(POSTGRES.len() + 1).map_err(|_| PreflightError::PostgresMigrations)?;
    let rows = tx
        .query(
            "SELECT migration_id, checksum_sha256 FROM public.onlyalpha_schema_migration \
            ORDER BY migration_id COLLATE \"C\" LIMIT $1",
            &[&limit],
        )
        .await
        .map_err(|_| PreflightError::PostgresMigrations)?;
    let entries: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .collect::<Result<_, tokio_postgres::Error>>()
        .map_err(|_| PreflightError::PostgresMigrations)?;
    if !verify_ledger(POSTGRES, entries) {
        return Err(PreflightError::PostgresMigrations);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publication::Error;

    #[test]
    fn identity_query_failure_cannot_prove_an_identity_mismatch() {
        let reported = |error| Error::from(StorageError::Startup(error));
        for code in [
            Some(&SqlState::LOCK_NOT_AVAILABLE),
            Some(&SqlState::QUERY_CANCELED),
            Some(&SqlState::T_R_DEADLOCK_DETECTED),
            None,
        ] {
            let error = identity_query_error(code);
            assert_eq!(error, PreflightError::PostgresConnection);
            assert_eq!(reported(error), Error::Unavailable);
        }
        let denied = identity_query_error(Some(&SqlState::INSUFFICIENT_PRIVILEGE));
        assert_eq!(denied, PreflightError::PostgresPermissions);
        assert_eq!(reported(denied), Error::Denied);
        assert_eq!(reported(PreflightError::PostgresIdentity), Error::Mismatch);
    }
}
