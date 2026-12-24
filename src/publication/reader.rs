//! 可信宿主边界。调用方从认证上下文提供主体，不能从结果请求中读取 owner。
use super::{
    Error, Result,
    storage::{self, AuthoritySession, StorageError, publication as pg},
};
use crate::admission::{AuthenticatedSubject, CommandId, RunCommandKind};
use onlyalpha_json::Value;

impl From<StorageError> for Error {
    fn from(e: StorageError) -> Self {
        match e {
            StorageError::Denied
            | StorageError::Startup(storage::PreflightError::PostgresPermissions) => Self::Denied,
            StorageError::Startup(storage::PreflightError::PostgresIdentity) => Self::Mismatch,
            StorageError::OutcomeUnknown => Self::OutcomeUnknown,
            _ => Self::Unavailable,
        }
    }
}
impl From<pg::Error> for Error {
    fn from(e: pg::Error) -> Self {
        match e {
            pg::Error::Storage(e) => e.into(),
            pg::Error::Unresolved => Self::Unavailable,
            pg::Error::Denied => Self::Denied,
            pg::Error::MissingEvidence | pg::Error::NotPublished => Self::MissingEvidence,
            pg::Error::Mismatch => Self::Mismatch,
            pg::Error::Integrity => Self::Integrity,
            pg::Error::Conflict => Self::Conflict,
            pg::Error::OwnershipLost => Self::OwnershipLost,
            pg::Error::BudgetExceeded => Self::BudgetExceeded,
        }
    }
}

/// 低权限读者核过全部原件和唯一获胜者后交付的不可变结果。
pub struct Published(pg::Published);

impl Published {
    pub fn fingerprint(&self) -> &str {
        &self.0.fingerprint
    }
    pub fn attempt(&self) -> &CommandId {
        &self.0.attempt
    }
    pub fn binding(&self) -> &Value {
        &self.0.binding
    }
    pub fn member(&self, key: &str) -> Option<&str> {
        super::content(&self.0.members, key).ok()
    }
    pub fn descriptor(&self, key: &str) -> Option<&str> {
        self.0
            .members
            .iter()
            .find(|m| m.key == key)
            .map(|m| m.descriptor.as_str())
    }
}

/// 观察只陈述当前证据。未发布的观察不授予认领、派发或重试权限。
pub enum Observation {
    Published(Published),
    Unpublished {
        binding_fingerprint: String,
        revision: i64,
        state: String,
    },
    Unresolved,
}

/// 使用独立 reader 登录和同一只读快照。读取缺失不证明发布事务已回滚。
pub async fn read(
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Published> {
    let mut session = AuthoritySession::connect_publication_reader().await?;
    Ok(Published(pg::read(&mut session, subject, kind, run).await?))
}

/// 原控制会话失效时按原 Run 查证。单写锁或原行忙时保留未决。
pub async fn observe(
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Observation> {
    let settings = storage::PostgresSettings::from_env().map_err(|_| Error::Unavailable)?;
    Ok(match pg::recover(&settings, subject, kind, run).await? {
        pg::Observation::Unresolved => Observation::Unresolved,
        pg::Observation::Published(record) => Observation::Published(Published(record)),
        pg::Observation::Unpublished(row) => Observation::Unpublished {
            binding_fingerprint: row.binding_fingerprint,
            revision: row.revision,
            state: row.state,
        },
    })
}

/// 独立低权限观察。原作业存在且当前快照无结果时只能保持未决，不能签发未发布证明。
pub async fn observe_readonly(
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Observation> {
    let mut session = AuthoritySession::connect_publication_reader().await?;
    match pg::read(&mut session, subject, kind, run).await {
        Ok(record) => Ok(Observation::Published(Published(record))),
        Err(pg::Error::NotPublished) => Ok(Observation::Unresolved),
        Err(error) => Err(error.into()),
    }
}
