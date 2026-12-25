use std::{
    fmt,
    ops::AsyncFnOnce,
    sync::atomic::{AtomicBool, Ordering},
};

use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::time::{Instant, timeout_at};
use tokio::{task::JoinHandle, time::timeout};
use tokio_postgres::{Client, GenericClient, IsolationLevel, Transaction, error::SqlState};

use super::{
    CONNECT_TIMEOUT, ConnectionPurpose, INSPECTION_TIMEOUT, Login, PostgresSettings,
    PreflightError, connect, isolated_config, verify_semantic_store, verify_transaction,
};

mod limits;

#[derive(Clone, Copy, Eq, PartialEq)]
enum AuthorityLogin {
    Control,
    Writer,
    Builder,
    Reader,
    Deployment,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StorageError {
    Startup(PreflightError),
    Unavailable,
    Denied,
    WriterAlreadyHeld,
    WriterClosed,
    DurabilityUnavailable,
    CommitRejected,
    OutcomeUnknown,
}

impl fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Startup(error) => error.fmt(formatter),
            Self::Unavailable => formatter.write_str("PostgreSQL 权威连接不可用"),
            Self::Denied => formatter.write_str("PostgreSQL 会话角色或作用域不可用"),
            Self::WriterAlreadyHeld => formatter.write_str("已有 Backend 持有 PostgreSQL 写入权"),
            Self::WriterClosed => formatter.write_str("原 Backend 写入会话已关闭"),
            Self::DurabilityUnavailable => formatter.write_str("PostgreSQL 无法保证当前事务持久性"),
            Self::CommitRejected => formatter.write_str("PostgreSQL 明确拒绝事务提交"),
            Self::OutcomeUnknown => formatter.write_str("PostgreSQL 提交结果未知"),
        }
    }
}

impl std::error::Error for StorageError {}

fn role_error(error: tokio_postgres::Error) -> StorageError {
    match super::access_failure(error) {
        PreflightError::PostgresPermissions => StorageError::Denied,
        _ => StorageError::Unavailable,
    }
}

// 强制检查仍在 COMMIT 之前，锁等待、语句取消等操作性错误不能算作约束拒绝。
fn constraint_error(code: Option<&SqlState>) -> StorageError {
    match code {
        Some(&SqlState::INSUFFICIENT_PRIVILEGE) => StorageError::Denied,
        Some(state) if *state == SqlState::RAISE_EXCEPTION || state.code().starts_with("23") => {
            StorageError::CommitRejected
        }
        _ => StorageError::Unavailable,
    }
}

// Once COMMIT may have gone to the server, a driver error alone cannot
// distinguish a refusal from a late error after CommandComplete("COMMIT").
fn commit_outcome(status: Option<&str>) -> Result<(), StorageError> {
    match status {
        Some("committed") => Ok(()),
        Some("aborted") => Err(StorageError::CommitRejected),
        _ => Err(StorageError::OutcomeUnknown),
    }
}

pub(crate) struct AuthoritySession {
    client: Client,
    connection: ConnectionState,
    identity: SessionIdentity,
    login: AuthorityLogin,
    commit_pending: bool,
}

enum WriterState {
    Dormant,
    Active(Box<AuthoritySession>),
    Closed,
}

/// Single control connection shared by operations in the same Backend host.
pub(crate) struct ControlWriter {
    state: Mutex<WriterState>,
    scheduler: Option<mpsc::Sender<WriteTurn>>,
}

// 常驻模式的应用请求不持有数据库登录。调度器只在普通控制位转交原连接，
// 到期或交还失败时终止同一连接，绝不允许下一请求隐式重连。
pub(crate) struct WriteTurn {
    pub(crate) finishing: bool,
    grant: oneshot::Sender<(Box<AuthoritySession>, Instant)>,
    returned: oneshot::Receiver<Box<AuthoritySession>>,
}

impl WriteTurn {
    pub(crate) async fn serve(
        self,
        owner: &mut Option<Box<AuthoritySession>>,
        deadline: Instant,
    ) -> Result<(), StorageError> {
        let session = owner.take().ok_or(StorageError::WriterClosed)?;
        let driver = session.connection.driver.abort_handle();
        if let Err((session, _)) = self.grant.send((session, deadline)) {
            *owner = Some(session);
            return Ok(());
        }
        let Ok(Ok(session)) = timeout_at(deadline, self.returned).await else {
            driver.abort();
            return Err(StorageError::OutcomeUnknown);
        };
        session.connection.ensure_active()?;
        *owner = Some(session);
        Ok(())
    }
}

impl Default for ControlWriter {
    fn default() -> Self {
        Self {
            state: Mutex::new(WriterState::Dormant),
            scheduler: None,
        }
    }
}

impl ControlWriter {
    pub(crate) fn scheduled() -> (Self, mpsc::Receiver<WriteTurn>) {
        let (tx, rx) = mpsc::channel(1);
        (
            Self {
                state: Mutex::new(WriterState::Dormant),
                scheduler: Some(tx),
            },
            rx,
        )
    }

    pub(crate) async fn run<T, E>(
        &self,
        settings: &PostgresSettings,
        operation: impl AsyncFnOnce(&mut AuthoritySession) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        self.run_turn(settings, operation, false).await
    }

    // 只供已登记且收到确切退出证据的验证任务收尾。验证监督者上限为两份，
    // 证据留在原 Future 中等待普通位置，不能让其他请求抢占后丢失唯一证据。
    pub(crate) async fn finish_validation<T, E>(
        &self,
        settings: &PostgresSettings,
        operation: impl AsyncFnOnce(&mut AuthoritySession) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        self.run_turn(settings, operation, true).await
    }

    async fn run_turn<T, E>(
        &self,
        settings: &PostgresSettings,
        operation: impl AsyncFnOnce(&mut AuthoritySession) -> Result<T, E>,
        finishing: bool,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        if let Some(scheduler) = &self.scheduler {
            let open = if finishing {
                self.state.lock().await
            } else {
                self.state
                    .try_lock()
                    .map_err(|_| StorageError::Unavailable)?
            };
            if matches!(*open, WriterState::Closed) {
                return Err(StorageError::WriterClosed.into());
            }
            let (grant, begin) = oneshot::channel();
            let (done, returned) = oneshot::channel();
            scheduler
                .try_send(WriteTurn {
                    finishing,
                    grant,
                    returned,
                })
                .map_err(|_| StorageError::Unavailable)?;
            let (mut session, deadline) = begin.await.map_err(|_| StorageError::Unavailable)?;
            if Instant::now() >= deadline {
                session.revoke();
                return Err(StorageError::Unavailable.into());
            }
            let result = match timeout_at(deadline, operation(&mut session)).await {
                Ok(result) => result,
                Err(_) => {
                    session.revoke();
                    return Err(StorageError::OutcomeUnknown.into());
                }
            };
            if done.send(session).is_err() {
                return Err(StorageError::OutcomeUnknown.into());
            }
            return result;
        }
        let mut writer = self.state.lock().await;
        if matches!(*writer, WriterState::Dormant) {
            *writer =
                WriterState::Active(Box::new(AuthoritySession::connect_writer(settings).await?));
        }
        let WriterState::Active(session) = &mut *writer else {
            return Err(StorageError::WriterClosed.into());
        };
        let result = operation(session).await;
        if session.connection.ensure_active().is_err() {
            *writer = WriterState::Closed;
        }
        result
    }

    pub(crate) async fn close(&self) -> Result<(), StorageError> {
        let mut writer = self.state.lock().await;
        if let WriterState::Active(session) = std::mem::replace(&mut *writer, WriterState::Closed) {
            session.release_writer().await?;
        }
        Ok(())
    }
}

struct ConnectionState {
    driver: JoinHandle<Result<(), tokio_postgres::Error>>,
    revoked: AtomicBool,
}

impl ConnectionState {
    fn ensure_active(&self) -> Result<(), StorageError> {
        if self.revoked.load(Ordering::Acquire) || self.driver.is_finished() {
            return Err(StorageError::Unavailable);
        }
        Ok(())
    }

    fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
        self.driver.abort();
    }
}

impl Drop for ConnectionState {
    fn drop(&mut self) {
        self.revoke();
    }
}

struct RevokeOnDrop<'a>(Option<&'a ConnectionState>);

impl RevokeOnDrop<'_> {
    fn restored(mut self) {
        self.0 = None;
    }
}

impl Drop for RevokeOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(connection) = self.0 {
            connection.revoke();
        }
    }
}

struct SessionIdentity {
    database: String,
    namespace: String,
    user: String,
    backend: (i32, String),
}

const BACKEND_IDENTITY: &str = "SELECT pg_catalog.pg_backend_pid(), \
    (SELECT extract(epoch FROM backend_start)::text FROM pg_catalog.pg_stat_activity \
        WHERE pid = pg_catalog.pg_backend_pid()), \
    pg_catalog.current_database()::text, session_user::text, current_user::text, \
    system_user IS NOT NULL, pg_catalog.current_setting('session_replication_role') = 'origin'";

const WRITER_LOCK: &str = "SELECT EXISTS (
    SELECT 1 FROM pg_catalog.pg_locks
    WHERE locktype = 'advisory' AND database = (
        SELECT oid FROM pg_catalog.pg_database WHERE datname = pg_catalog.current_database()
    ) AND pid = pg_catalog.pg_backend_pid() AND classid = 1329199301::oid
      AND objid = 5::oid AND objsubid = 2 AND mode = 'ExclusiveLock' AND granted)";

impl SessionIdentity {
    async fn verify(
        &self,
        client: &(impl GenericClient + Sync),
        role: &str,
    ) -> Result<(), StorageError> {
        let row = client
            .query_one(BACKEND_IDENTITY, &[])
            .await
            .map_err(role_error)?;
        if row.get::<_, i32>(0) != self.backend.0
            || (role == self.user || row.get::<_, Option<&str>>(1).is_some())
                && row.get::<_, Option<&str>>(1) != Some(self.backend.1.as_str())
            || row.get::<_, &str>(2) != self.database
            || row.get::<_, &str>(3) != self.user
            || row.get::<_, &str>(4) != role
            || !row.get::<_, bool>(5)
            || !row.get::<_, bool>(6)
        {
            return Err(StorageError::Denied);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EffectiveRole {
    Control,
    Builder,
    Reader,
}

impl EffectiveRole {
    fn name(self, login: &str) -> &str {
        match self {
            Self::Control => login,
            Self::Builder => "onlyalpha_factor_builder",
            Self::Reader => "onlyalpha_job_reader",
        }
    }

    async fn select(self, tx: &Transaction<'_>) -> Result<(), StorageError> {
        let sql = match self {
            Self::Control => "SET LOCAL ROLE NONE",
            Self::Builder => "SET LOCAL ROLE onlyalpha_factor_builder",
            Self::Reader => "SET LOCAL ROLE onlyalpha_job_reader",
        };
        tx.batch_execute(sql).await.map_err(role_error)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransactionUse {
    Durable,
    Observation,
    ControlSnapshot,
    Snapshot,
}

pub(crate) struct AuthorityTransaction<'client, 'scope> {
    tx: &'scope Transaction<'client>,
    connection: &'scope ConnectionState,
    identity: &'scope SessionIdentity,
    role: EffectiveRole,
    writer: bool,
}

impl AuthorityTransaction<'_, '_> {
    pub(super) fn backend(&self) -> &(i32, String) {
        &self.identity.backend
    }

    pub(crate) fn semantic_store(&self) -> &str {
        &self.identity.namespace
    }

    pub(crate) fn sql(&self) -> &Transaction<'_> {
        self.tx
    }

    pub(crate) async fn lock_command(
        &self,
        command: &crate::admission::CommandId,
    ) -> Result<(), StorageError> {
        super::admission::lock_product_command(self.tx, command).await
    }

    pub(crate) async fn lock_commands<const N: usize>(
        &self,
        mut commands: [&crate::admission::CommandId; N],
    ) -> Result<(), StorageError> {
        commands.sort_unstable_by_key(|command| command.as_str());
        for command in commands {
            self.lock_command(command).await?;
        }
        Ok(())
    }

    pub(crate) async fn try_lock_command(
        &self,
        command: &crate::admission::CommandId,
    ) -> Result<bool, StorageError> {
        let row = self.tx.query_one(
            "SELECT pg_try_advisory_xact_lock(hashtextextended('onlyalpha.product-command:' || $1::text, 0))",
            &[&command.as_str()],
        ).await.map_err(|_| StorageError::Unavailable)?;
        row.try_get(0).map_err(|_| StorageError::Unavailable)
    }

    pub(crate) async fn job_publisher<T, E>(
        &self,
        operation: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        if !self.writer || self.role != EffectiveRole::Control {
            return Err(StorageError::Denied.into());
        }
        let guard = RevokeOnDrop(Some(self.connection));
        self.verify().await?;
        self.tx
            .batch_execute("SET LOCAL ROLE onlyalpha_job_publisher")
            .await
            .map_err(role_error)?;
        self.identity
            .verify(self.tx, "onlyalpha_job_publisher")
            .await?;
        let result = operation(self.tx).await?;
        self.tx
            .batch_execute("SET LOCAL ROLE NONE")
            .await
            .map_err(role_error)?;
        self.verify().await?;
        guard.restored();
        Ok(result)
    }

    pub(crate) async fn job_read<T, E>(
        &self,
        operation: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        if self.role != EffectiveRole::Control {
            return Err(StorageError::Denied.into());
        }
        let guard = RevokeOnDrop(Some(self.connection));
        self.verify().await?;
        EffectiveRole::Reader.select(self.tx).await?;
        self.identity
            .verify(self.tx, "onlyalpha_job_reader")
            .await?;
        let result = operation(self.tx).await?;
        EffectiveRole::Control.select(self.tx).await?;
        self.verify().await?;
        guard.restored();
        Ok(result)
    }

    pub(crate) async fn verify(&self) -> Result<(), StorageError> {
        self.connection.ensure_active()?;
        self.identity
            .verify(self.tx, self.role.name(&self.identity.user))
            .await?;
        if self.writer {
            verify_writer_lock(self.tx).await?;
        }
        verify_semantic_store(self.tx, &self.identity.namespace)
            .await
            .map_err(StorageError::Startup)
    }
}

impl AuthoritySession {
    /// Remains set if an outer control deadline dropped an in-flight commit.
    pub(crate) fn commit_pending(&self) -> bool {
        self.commit_pending
    }

    pub(super) fn is_reader(&self) -> bool {
        self.login == AuthorityLogin::Reader
    }

    /// Discard the physical session when cancellation leaves ownership of a session lock uncertain.
    pub(crate) fn revoke(&self) {
        self.connection.revoke();
    }

    pub(crate) async fn connect(settings: &PostgresSettings) -> Result<Self, StorageError> {
        Self::connect_as(settings, AuthorityLogin::Control).await
    }

    pub(crate) async fn connect_writer(settings: &PostgresSettings) -> Result<Self, StorageError> {
        let session = Self::connect_as(settings, AuthorityLogin::Writer).await?;
        let locked = timeout(
            CONNECT_TIMEOUT,
            session
                .client
                .query_one("SELECT pg_catalog.pg_try_advisory_lock(1329199301, 5)", &[]),
        )
        .await
        .map_err(|_| StorageError::Unavailable)?
        .map_err(|_| StorageError::Unavailable)?
        .try_get::<_, bool>(0)
        .map_err(|_| StorageError::Unavailable)?;
        if !locked {
            return Err(StorageError::WriterAlreadyHeld);
        }
        timeout(CONNECT_TIMEOUT, session.verify_restored())
            .await
            .map_err(|_| StorageError::Unavailable)??;
        Ok(session)
    }

    pub(crate) async fn release_writer(self) -> Result<(), StorageError> {
        if self.login != AuthorityLogin::Writer {
            return Err(StorageError::Denied);
        }
        timeout(CONNECT_TIMEOUT, async {
            self.connection.ensure_active()?;
            self.verify_restored().await?;
            let unlocked = self
                .client
                .query_one("SELECT pg_catalog.pg_advisory_unlock(1329199301, 5)", &[])
                .await
                .map_err(|_| StorageError::Unavailable)?
                .try_get::<_, bool>(0)
                .map_err(|_| StorageError::Unavailable)?;
            if !unlocked || writer_lock_held(&self.client).await? {
                return Err(StorageError::Denied);
            }
            self.identity
                .verify(&self.client, &self.identity.user)
                .await
        })
        .await
        .map_err(|_| StorageError::Unavailable)?
    }

    pub(crate) async fn connect_builder(settings: &PostgresSettings) -> Result<Self, StorageError> {
        Self::connect_as(settings, AuthorityLogin::Builder).await
    }

    pub(crate) async fn connect_reader(settings: &PostgresSettings) -> Result<Self, StorageError> {
        Self::connect_as(settings, AuthorityLogin::Reader).await
    }

    pub(crate) async fn connect_publication_reader() -> Result<Self, StorageError> {
        crate::runtime_generation::require_business_view().map_err(|_| StorageError::Denied)?;
        // 独立读者只接受显式交付的三个环境变量，不打开可能包含写入登录的配置文件。
        let (dsn, database, namespace) =
            PostgresSettings::reader(&crate::storage::config::environment_only)
                .map_err(StorageError::Startup)?;
        let config = isolated_config(&dsn, &database).map_err(StorageError::Startup)?;
        Self::connect_verified(
            config,
            &database,
            &namespace,
            AuthorityLogin::Reader,
            Login::Reader,
        )
        .await
    }

    pub(crate) async fn connect_deployment(
        dsn: &str,
        database: &str,
        namespace: &str,
    ) -> Result<Self, StorageError> {
        let config = isolated_config(dsn, database).map_err(StorageError::Startup)?;
        Self::connect_verified(
            config,
            database,
            namespace,
            AuthorityLogin::Deployment,
            Login::Deployment,
        )
        .await
    }

    async fn connect_as(
        settings: &PostgresSettings,
        login: AuthorityLogin,
    ) -> Result<Self, StorageError> {
        let (dsn, preflight_login) = match login {
            AuthorityLogin::Control | AuthorityLogin::Writer => (&settings.dsn, Login::Node),
            AuthorityLogin::Builder => (&settings.builder_dsn, Login::Builder),
            AuthorityLogin::Reader => (&settings.reader_dsn, Login::Reader),
            AuthorityLogin::Deployment => return Err(StorageError::Denied),
        };
        let config = isolated_config(dsn, &settings.database).map_err(StorageError::Startup)?;
        if matches!(login, AuthorityLogin::Builder | AuthorityLogin::Reader) {
            let node = isolated_config(&settings.dsn, &settings.database)
                .map_err(StorageError::Startup)?;
            if config.get_user() == node.get_user()
                || config.get_hosts() != node.get_hosts()
                || super::port(&config) != super::port(&node)
            {
                return Err(StorageError::Denied);
            }
        }
        Self::connect_verified(
            config,
            &settings.database,
            &settings.semantic_store,
            login,
            preflight_login,
        )
        .await
    }

    async fn connect_verified(
        config: tokio_postgres::Config,
        database: &str,
        namespace: &str,
        login: AuthorityLogin,
        preflight_login: Login,
    ) -> Result<Self, StorageError> {
        let user = config.get_user().ok_or(StorageError::Denied)?.to_owned();
        let (mut client, driver) = connect(&config).await.map_err(StorageError::Startup)?;
        let connection = ConnectionState {
            driver: tokio::spawn(driver),
            revoked: AtomicBool::new(false),
        };
        let identity = timeout(INSPECTION_TIMEOUT, async {
            let tx = client
                .build_transaction()
                .isolation_level(IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()
                .await
                .map_err(|_| StorageError::Unavailable)?;
            verify_transaction(
                &tx,
                &user,
                preflight_login,
                database,
                namespace,
                ConnectionPurpose::Runtime,
            )
            .await
            .map_err(StorageError::Startup)?;
            if matches!(login, AuthorityLogin::Builder | AuthorityLogin::Reader) {
                let grants = tx
                    .query_one(include_str!("grants.sql"), &[])
                    .await
                    .map_err(role_error)?;
                if !grants.get::<_, bool>(0) {
                    return Err(StorageError::Denied);
                }
            }
            let original = tx
                .query_one(BACKEND_IDENTITY, &[])
                .await
                .map_err(role_error)?;
            let identity = SessionIdentity {
                database: database.to_owned(),
                namespace: namespace.to_owned(),
                user,
                backend: (
                    original.get(0),
                    original
                        .get::<_, Option<String>>(1)
                        .ok_or(StorageError::Denied)?,
                ),
            };
            tx.rollback().await.map_err(|_| StorageError::Unavailable)?;
            identity.verify(&client, &identity.user).await?;
            Ok::<_, StorageError>(identity)
        })
        .await
        .map_err(|_| StorageError::Unavailable)??;
        connection.ensure_active()?;
        Ok(Self {
            client,
            connection,
            identity,
            login,
            commit_pending: false,
        })
    }

    pub(crate) async fn durable<T, E>(
        &mut self,
        operation: impl for<'a, 'b> AsyncFnOnce(&mut AuthorityTransaction<'a, 'b>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        self.transact(TransactionUse::Durable, None, operation)
            .await
    }

    /// A stop observed before BEGIN suppresses only this new claim. In-flight
    /// transactions retain the ordinary durable commit and restoration checks.
    pub(super) async fn durable_claim<T, E>(
        &mut self,
        draining: &mut crate::worker::Shutdown,
        operation: impl for<'a, 'b> AsyncFnOnce(
            &mut AuthorityTransaction<'a, 'b>,
        ) -> Result<Option<T>, E>,
    ) -> Result<Option<T>, E>
    where
        E: From<StorageError>,
    {
        if self.login != AuthorityLogin::Writer {
            return Err(StorageError::Denied.into());
        }
        self.transact(TransactionUse::Durable, Some((draining, None)), operation)
            .await
    }

    pub(crate) async fn observe<T, E>(
        &mut self,
        operation: impl for<'a, 'b> AsyncFnOnce(&mut AuthorityTransaction<'a, 'b>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        self.transact(TransactionUse::Observation, None, operation)
            .await
    }

    pub(crate) async fn snapshot<T, E>(
        &mut self,
        operation: impl for<'a, 'b> AsyncFnOnce(&mut AuthorityTransaction<'a, 'b>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        self.transact(TransactionUse::Snapshot, None, operation)
            .await
    }

    pub(crate) async fn control_snapshot<T, E>(
        &mut self,
        operation: impl for<'a, 'b> AsyncFnOnce(&mut AuthorityTransaction<'a, 'b>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        self.transact(TransactionUse::ControlSnapshot, None, operation)
            .await
    }

    async fn transact<T, E>(
        &mut self,
        purpose: TransactionUse,
        stop_before_begin: Option<(&mut crate::worker::Shutdown, T)>,
        operation: impl for<'a, 'b> AsyncFnOnce(&mut AuthorityTransaction<'a, 'b>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        let role = match (purpose, self.login) {
            (TransactionUse::Durable | TransactionUse::Observation, AuthorityLogin::Writer)
            | (
                TransactionUse::Observation | TransactionUse::ControlSnapshot,
                AuthorityLogin::Control,
            ) => EffectiveRole::Control,
            (TransactionUse::Durable, AuthorityLogin::Builder) => EffectiveRole::Builder,
            (TransactionUse::Durable, AuthorityLogin::Deployment) => EffectiveRole::Control,
            (TransactionUse::Snapshot, AuthorityLogin::Control | AuthorityLogin::Reader) => {
                EffectiveRole::Reader
            }
            _ => return Err(StorageError::Denied.into()),
        };
        let guard = RevokeOnDrop(Some(&self.connection));
        self.connection.ensure_active()?;
        let read_only = purpose != TransactionUse::Durable;
        let synchronous_commit = if read_only {
            None
        } else {
            Some(
                timeout(CONNECT_TIMEOUT, read_synchronous_commit(&self.client))
                    .await
                    .map_err(|_| StorageError::Unavailable)??,
            )
        };
        let isolation = if matches!(
            purpose,
            TransactionUse::ControlSnapshot | TransactionUse::Snapshot
        ) {
            IsolationLevel::RepeatableRead
        } else {
            IsolationLevel::ReadCommitted
        };
        if let Some((draining, stopped)) = stop_before_begin {
            self.connection.ensure_active()?;
            if draining.before_begin().await {
                guard.restored();
                return Ok(stopped);
            }
        }
        let tx = timeout(
            CONNECT_TIMEOUT,
            self.client
                .build_transaction()
                .isolation_level(isolation)
                .read_only(read_only)
                .start(),
        )
        .await
        .map_err(|_| StorageError::Unavailable)?
        .map_err(|_| StorageError::Unavailable)?;

        let result = timeout(INSPECTION_TIMEOUT, async {
            limits::apply(&tx)
                .await
                .map_err(|_| StorageError::Unavailable)?;
            self.identity.verify(&tx, &self.identity.user).await?;
            if role != EffectiveRole::Control {
                role.select(&tx).await?;
            }
            let mut scope = AuthorityTransaction {
                tx: &tx,
                connection: &self.connection,
                identity: &self.identity,
                role,
                writer: self.login == AuthorityLogin::Writer,
            };
            scope.verify().await?;
            if !read_only {
                require_durability(&tx).await?;
            }
            let result = operation(&mut scope).await?;
            scope.verify().await?;
            if !read_only {
                // Drain deferred constraint errors while COMMIT has not been sent. This
                // also catches a callback that attempted to continue an aborted SQL transaction.
                tx.batch_execute("SET CONSTRAINTS ALL IMMEDIATE")
                    .await
                    .map_err(|error| constraint_error(error.code()))?;
                require_durability(&tx).await?;
            }
            if role != EffectiveRole::Control {
                EffectiveRole::Control.select(&tx).await?;
                self.identity.verify(&tx, &self.identity.user).await?;
            }
            Ok::<T, E>(result)
        })
        .await
        .map_err(|_| StorageError::Unavailable)?;

        let committing = result.is_ok() && !read_only;
        if committing {
            self.connection.ensure_active()?;
            let xid = timeout(
                CONNECT_TIMEOUT,
                tx.query_one("SELECT pg_catalog.pg_current_xact_id()::text", &[]),
            )
            .await
            .map_err(|_| StorageError::Unavailable)?
            .map_err(|_| StorageError::Unavailable)?
            .try_get::<_, String>(0)
            .map_err(|_| StorageError::Unavailable)?;
            self.commit_pending = true;
            timeout(CONNECT_TIMEOUT, tx.commit())
                .await
                .map_err(|_| StorageError::OutcomeUnknown)?
                .map_err(|_| StorageError::OutcomeUnknown)?;
            // tokio-postgres returns no command tag from Transaction::commit.
            // Verify the outcome of the exact transaction before returning a receipt.
            let status = timeout(
                CONNECT_TIMEOUT,
                self.client
                    .query_one("SELECT pg_catalog.pg_xact_status($1::text::xid8)", &[&xid]),
            )
            .await
            .map_err(|_| StorageError::OutcomeUnknown)?
            .map_err(|_| StorageError::OutcomeUnknown)?
            .try_get::<_, Option<String>>(0)
            .map_err(|_| StorageError::OutcomeUnknown)?;
            if let Err(error) = commit_outcome(status.as_deref()) {
                self.commit_pending = error == StorageError::OutcomeUnknown;
                return Err(error.into());
            }
        } else {
            if self.connection.ensure_active().is_err() {
                return result.and(Err(StorageError::Unavailable.into()));
            }
            timeout(CONNECT_TIMEOUT, tx.rollback())
                .await
                .map_err(|_| StorageError::Unavailable)?
                .map_err(|_| StorageError::Unavailable)?;
        }

        let restored = timeout(CONNECT_TIMEOUT, async {
            self.verify_restored().await?;
            if let Some(expected) = synchronous_commit
                && read_synchronous_commit(&self.client).await? != expected
            {
                return Err(StorageError::DurabilityUnavailable);
            }
            Ok::<_, StorageError>(())
        })
        .await;
        if !matches!(restored, Ok(Ok(()))) || self.connection.ensure_active().is_err() {
            return Err(if committing {
                StorageError::OutcomeUnknown
            } else {
                StorageError::Unavailable
            }
            .into());
        }
        self.commit_pending = false;
        guard.restored();
        result
    }

    async fn verify_restored(&self) -> Result<(), StorageError> {
        self.identity
            .verify(&self.client, &self.identity.user)
            .await?;
        if self.login == AuthorityLogin::Writer {
            verify_writer_lock(&self.client).await?;
        }
        Ok(())
    }
}

async fn verify_writer_lock(client: &(impl GenericClient + Sync)) -> Result<(), StorageError> {
    if writer_lock_held(client).await? {
        Ok(())
    } else {
        Err(StorageError::Denied)
    }
}

async fn writer_lock_held(client: &(impl GenericClient + Sync)) -> Result<bool, StorageError> {
    client
        .query_one(WRITER_LOCK, &[])
        .await
        .map_err(|_| StorageError::Unavailable)?
        .try_get::<_, bool>(0)
        .map_err(|_| StorageError::Unavailable)
}

async fn require_durability(tx: &Transaction<'_>) -> Result<(), StorageError> {
    let settings = tx
        .query_one(
            "SELECT pg_catalog.current_setting('fsync') = 'on', \
         pg_catalog.current_setting('full_page_writes') = 'on', \
         pg_catalog.current_setting('synchronous_commit')",
            &[],
        )
        .await
        .map_err(|_| StorageError::Unavailable)?;
    if !settings.get::<_, bool>(0) || !settings.get::<_, bool>(1) {
        return Err(StorageError::DurabilityUnavailable);
    }
    match settings.get::<_, &str>(2) {
        "on" | "remote_apply" => Ok(()),
        "off" | "local" | "remote_write" => tx
            .batch_execute("SET LOCAL synchronous_commit = 'on'")
            .await
            .map_err(|_| StorageError::DurabilityUnavailable),
        _ => Err(StorageError::DurabilityUnavailable),
    }
}

async fn read_synchronous_commit(client: &Client) -> Result<String, StorageError> {
    client
        .query_one(
            "SELECT pg_catalog.current_setting('synchronous_commit')",
            &[],
        )
        .await
        .map_err(|_| StorageError::Unavailable)?
        .try_get(0)
        .map_err(|_| StorageError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scheduled_writes_never_queue_behind_a_grant_or_reopen_the_writer() {
        let (writer, mut turns) = ControlWriter::scheduled();
        // 没有有效登录，测试只能走调度，不得回退到自行打开连接。
        let settings = PostgresSettings {
            dsn: String::new(),
            builder_dsn: String::new(),
            reader_dsn: String::new(),
            database: String::new(),
            semantic_store: String::new(),
        };
        let request = || {
            writer.run(&settings, async |_| -> Result<(), StorageError> {
                panic!("尚未取得控制位置");
            })
        };
        let first = request();
        tokio::pin!(first);
        let turn = tokio::select! {
            _ = &mut first => panic!("未获许可却返回"),
            turn = turns.recv() => turn.unwrap(),
        };
        assert_eq!(request().await, Err(StorageError::Unavailable));
        assert!(turns.is_empty());
        let finish = writer.finish_validation(&settings, async |_| -> Result<(), StorageError> {
            panic!("未发放收尾许可");
        });
        tokio::pin!(finish);
        tokio::select! {
            biased;
            _ = &mut finish => panic!("原验证的收尾被挤掉"),
            _ = std::future::ready(()) => {}
        }
        assert!(!turn.finishing);
        drop(turn);
        assert_eq!(first.await, Err(StorageError::Unavailable));
        tokio::select! {
            _ = &mut finish => panic!("收尾尚未获得写会话"),
            turn = turns.recv() => assert!(turn.unwrap().finishing),
        }
        assert_eq!(finish.await, Err(StorageError::Unavailable));
        drop(turns);
        assert_eq!(request().await, Err(StorageError::Unavailable));
        writer.close().await.unwrap();
        assert_eq!(request().await, Err(StorageError::WriterClosed));
    }

    #[test]
    fn precommit_lock_errors_are_not_a_conflict_or_an_ambiguous_commit() {
        for code in [
            SqlState::QUERY_CANCELED,
            SqlState::LOCK_NOT_AVAILABLE,
            SqlState::T_R_DEADLOCK_DETECTED,
        ] {
            assert_eq!(constraint_error(Some(&code)), StorageError::Unavailable);
        }
        for code in [SqlState::CHECK_VIOLATION, SqlState::RAISE_EXCEPTION] {
            assert_eq!(constraint_error(Some(&code)), StorageError::CommitRejected);
        }
    }

    // https://github.com/rust-postgres/rust-postgres/issues/1417
    // https://github.com/rust-postgres/rust-postgres/issues/1334
    #[test]
    fn missing_confirmation_and_aborted_transaction_never_produce_a_receipt() {
        assert_eq!(commit_outcome(Some("committed")), Ok(()));
        assert_eq!(
            commit_outcome(Some("aborted")),
            Err(StorageError::CommitRejected)
        );
        for status in [None, Some("in progress"), Some("unknown")] {
            assert_eq!(commit_outcome(status), Err(StorageError::OutcomeUnknown));
        }
    }
}
