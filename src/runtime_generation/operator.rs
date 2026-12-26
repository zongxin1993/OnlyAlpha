//! Local deployment operator entry over the same Backend and PostgreSQL authority.

use std::{
    cell::Cell,
    env,
    path::{Path, PathBuf},
};

use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_json::{Value, json};

use crate::{
    admission::{AuthenticatedSubject, CommandId},
    research_novelty::{self, NoveltyAuthority},
    storage::{
        AuthoritySession, AuthorityTransaction, ClickHouseConnection, ClickHouseSettings,
        PostgresSettings, StorageError,
        protected_files::{ProtectedDirectory, Publish},
    },
};

use super::storage::{Directory, staging_name};
use super::{Error, Result, RuntimeGenerations};

pub enum GenerationOperatorCommand<'a> {
    InitializeDeployment,
    ExtendStrategyResearch,
    ExtendManualBacktest,
    Install,
    IssueBacktestRelease {
        generation: &'a str,
        profile: Option<&'a str>,
    },
    SetBacktestSource {
        operation: &'a str,
        subject: &'a str,
        integration: &'a str,
        revision: &'a str,
        selection: [&'a str; 3],
        authorized: bool,
    },
    ObserveBacktestSource {
        operation: &'a str,
    },
    ObserveBacktestRelease {
        fingerprint: &'a str,
    },
    Activate {
        command: &'a str,
        generation: &'a str,
        expected_current: Option<&'a str>,
    },
    Observe {
        work: &'a str,
        generation: &'a str,
    },
    ObserveActivation {
        command: &'a str,
    },
}

impl From<research_novelty::Error> for Error {
    fn from(error: research_novelty::Error) -> Self {
        match error {
            research_novelty::Error::Missing | research_novelty::Error::MissingExtension => {
                Self::Missing
            }
            research_novelty::Error::Invalid => Self::Corrupt,
            research_novelty::Error::Conflict | research_novelty::Error::Stale => {
                Self::CommandConflict
            }
            research_novelty::Error::Unavailable => Self::Unavailable,
            research_novelty::Error::OutcomeUnknown => Self::OutcomeUnknown,
        }
    }
}

impl From<StorageError> for Error {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::WriterAlreadyHeld => Self::Busy,
            StorageError::OutcomeUnknown => Self::OutcomeUnknown,
            _ => Self::Unavailable,
        }
    }
}

/// Run an explicit local operator action. The deployment supplies the authenticated
/// identity and protected configuration to this process. Caller arguments identify
/// transitions, never authority or an executable proof.
pub fn run_generation_operator(command: GenerationOperatorCommand<'_>) -> Result<Value> {
    let root = env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT")
        .map(PathBuf::from)
        .ok_or(Error::Unavailable)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        if let GenerationOperatorCommand::IssueBacktestRelease { generation, profile } = command {
            return super::deployment::issue(&root, generation, profile).await;
        }
        if let GenerationOperatorCommand::SetBacktestSource { operation, subject, integration, revision, selection, authorized } = command {
            return super::deployment::set_source(operation, subject, integration, revision, selection, authorized).await;
        }
        let identity = env::var("ONLYALPHA_OPERATOR_SUBJECT_ID").map_err(|_| Error::Unavailable)?;
        let subject = AuthenticatedSubject::from_authenticated_identity(&identity).map_err(|_| Error::Invalid)?;
        let settings = PostgresSettings::from_env().map_err(|_| Error::Unavailable)?;
        if let GenerationOperatorCommand::ObserveBacktestSource { operation } = command {
            let mut session = AuthoritySession::connect(&settings).await?;
            return session.observe(async |tx| super::deployment::observe_source(tx, operation, &subject).await).await;
        }
        if let GenerationOperatorCommand::ObserveBacktestRelease { fingerprint } = command {
            let owner = RuntimeGenerations::open(&root, settings.semantic_store())?;
            let mut session = AuthoritySession::connect(&settings).await?;
            return session.observe(async |tx| {
                super::deployment::lock_release(tx, fingerprint).await?;
                let release = owner.observe_backtest_release(fingerprint)?;
                super::deployment::require_issued(tx, &release).await?;
                Ok(release)
            }).await;
        }
        if matches!(
            command,
            GenerationOperatorCommand::Observe { .. } | GenerationOperatorCommand::ObserveActivation { .. }
        ) {
            let mut session = AuthoritySession::connect(&settings).await?;
            return session
                .control_snapshot(async |_| {
                    let owner = RuntimeGenerations::open(&root, settings.semantic_store())?;
                    match command {
                        GenerationOperatorCommand::Observe { work, generation } => {
                            let work = CommandId::parse(work).map_err(|_| Error::Invalid)?;
                            owner.observe_binding(None, &subject, &work, generation)
                        }
                        GenerationOperatorCommand::ObserveActivation { command } => {
                            let command = CommandId::parse(command).map_err(|_| Error::Invalid)?;
                            owner.observe_activation(&subject, &command)
                        }
                        _ => Err(Error::Invalid),
                    }
                })
                .await;
        }
        super::diagnostic::namespace(settings.semantic_store())?;
        if !matches!(command, GenerationOperatorCommand::Install) {
            super::diagnostic::primary()?;
        }
        let mut session = AuthoritySession::connect_writer(&settings).await?;
        let reached_journal_receipt = Cell::new(false);
        let mut extension_hold = None;
        // Use the original physical Node authority during the explicit filesystem
        // operation. The journal is its own durable boundary; a lost connection
        // after publication leaves the operation to original receipt observation.
        let result = session
            .durable(async |ctx| {
                let at: String = ctx
                    .sql()
                    .query_one(
                        "SELECT pg_catalog.to_char(pg_catalog.clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
                        &[],
                    )
                    .await
                    .map_err(|_| Error::Unavailable)?
                    .try_get(0)
                    .map_err(|_| Error::Unavailable)?;
                let at: OnlyUtcDateTime = at.parse().map_err(|_| Error::Corrupt)?;
                let namespace = settings.semantic_store();
                let result = match command {
                    GenerationOperatorCommand::InitializeDeployment => {
                        initialize_deployment(&ctx, &root, namespace).await?;
                        Ok(json!({"semantic_store_id":namespace,"owner_profile":"ONLYALPHA_FACTOR_RESEARCH_OWNER_PROFILE_V1"}))
                    }
                    GenerationOperatorCommand::ExtendStrategyResearch => {
                        verify_deployment(&root, namespace)?;
                        NoveltyAuthority::extend_strategy(&ctx, &root, namespace).await?;
                        Ok(json!({"semantic_store_id":namespace,"owner_extension":"ONLYALPHA_STRATEGY_RESEARCH_OWNER_EXTENSION_V1"}))
                    }
                    GenerationOperatorCommand::ExtendManualBacktest => {
                        verify_deployment(&root, namespace)?;
                        extension_hold = Some(NoveltyAuthority::extend_manual(&ctx, &root, namespace).await?);
                        Ok(json!({"semantic_store_id":namespace,"owner_extension":"ONLYALPHA_STRATEGY_RESEARCH_OWNER_EXTENSION_V2"}))
                    }
                    GenerationOperatorCommand::Install => {
                        let owner = RuntimeGenerations::open(&root, namespace)?;
                        let handoff = env::var_os("ONLYALPHA_NATIVE_BUILD_PROOF")
                            .map(PathBuf::from)
                            .ok_or(Error::UnprovenBuild)?;
                        let generation = owner.install_current(&subject, at, &handoff)?;
                        Ok(json!({"runtime_generation_fingerprint": generation}))
                    }
                    GenerationOperatorCommand::Activate {
                        command,
                        generation,
                        expected_current,
                    } => {
                        let owner = RuntimeGenerations::open(&root, namespace)?;
                        let command = CommandId::parse(command).map_err(|_| Error::Invalid)?;
                        owner.activate(&subject, &command, generation, expected_current, at)
                    }
                    GenerationOperatorCommand::Observe { .. } | GenerationOperatorCommand::ObserveActivation { .. }
                        | GenerationOperatorCommand::ObserveBacktestRelease { .. }
                        | GenerationOperatorCommand::SetBacktestSource { .. }
                        | GenerationOperatorCommand::ObserveBacktestSource { .. }
                        | GenerationOperatorCommand::IssueBacktestRelease { .. } => Err(Error::Invalid),
                };
                if result.is_ok() {
                    reached_journal_receipt.set(true);
                }
                result
            })
            .await;
        drop(extension_hold);
        let released = session.release_writer().await;
        match (result, released) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(_), _) if reached_journal_receipt.get() => Err(Error::OutcomeUnknown),
            (Err(error), _) => Err(error),
            (Ok(_), Err(_)) => Err(Error::OutcomeUnknown),
        }
    })
}

/// Initialize every owner under one unpublished sibling. A reader can find
/// either the complete pair for the verified PostgreSQL namespace or no pair.
/// An existing root is verified in place, even if some of its owners are absent.
async fn initialize_deployment(
    tx: &AuthorityTransaction<'_, '_>,
    root: &Path,
    namespace: &str,
) -> Result<()> {
    let name = root
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or(Error::Invalid)?;
    let parent_path = root.parent().ok_or(Error::Invalid)?;
    Directory::open(parent_path)?.require_private()?;
    let parent = ProtectedDirectory::open_root(parent_path)?;
    if parent.exists(name)? {
        return verify_deployment(root, namespace);
    }
    require_empty_operational_owners(tx).await?;
    let clickhouse = ClickHouseSettings::from_env().map_err(|_| Error::Unavailable)?;
    let market = ClickHouseConnection::verified(&clickhouse)
        .await
        .map_err(|_| Error::Unavailable)?;
    if !market
        .market_is_empty()
        .await
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::CommandConflict);
    }
    let staging = staging_name()?;
    let staged = parent.create_dir(&staging)?;
    let staging_path = parent_path.join(&staging);
    let original = Directory::open(&staging_path)?;
    RuntimeGenerations::initialize(&staging_path, namespace)?;
    NoveltyAuthority::initialize_fresh(tx, &staging_path, namespace).await?;
    staged
        .create_dir("market-data")?
        .create_dir("wal")?
        .sync_chain()?;
    verify_deployment(&staging_path, namespace)?;
    staged.verify()?;
    match parent.publish(&staging, name)? {
        Publish::Published => {
            Directory::open(root)
                .and_then(|visible| original.require_same(&visible))
                .map_err(|_| Error::OutcomeUnknown)?;
            verify_deployment(root, namespace).map_err(|_| Error::OutcomeUnknown)?;
            parent.sync_chain().map_err(|_| Error::OutcomeUnknown)
        }
        Publish::AlreadyExists => Err(Error::CommandConflict),
    }
}

async fn require_empty_operational_owners(tx: &AuthorityTransaction<'_, '_>) -> Result<()> {
    let empty: bool = tx
        .sql()
        .query_one(
            "SELECT NOT EXISTS (SELECT FROM public.research_preparation)
             AND NOT EXISTS (SELECT FROM public.research_factor_study_authorization)
             AND NOT EXISTS (SELECT FROM public.research_strategy_study_authorization)
             AND NOT EXISTS (SELECT FROM public.backtest_run)
             AND NOT EXISTS (SELECT FROM public.backtest_run_attempt)
             AND NOT EXISTS (SELECT FROM public.market_source)
             AND NOT EXISTS (SELECT FROM public.market_capture_session)
             AND NOT EXISTS (SELECT FROM public.market_ingest_segment)
             AND NOT EXISTS (SELECT FROM public.market_acquisition_intent)
             AND NOT EXISTS (SELECT FROM public.market_data_acquisition_attempt)
             AND NOT EXISTS (SELECT FROM public.market_data_revision)
             AND NOT EXISTS (SELECT FROM public.market_revision_seal)",
            &[],
        )
        .await
        .map_err(|_| Error::Unavailable)?
        .try_get(0)
        .map_err(|_| Error::Corrupt)?;
    if !empty {
        return Err(Error::CommandConflict);
    }
    tx.job_read(async |reader| {
        let empty: bool = reader
            .query_one(
                "SELECT NOT EXISTS (SELECT FROM public.job_frozen_binding)
                 AND NOT EXISTS (SELECT FROM public.job_publication)",
                &[],
            )
            .await
            .map_err(|_| Error::Unavailable)?
            .try_get(0)
            .map_err(|_| Error::Corrupt)?;
        if empty {
            Ok(())
        } else {
            Err(Error::CommandConflict)
        }
    })
    .await
}

fn verify_deployment(root: &Path, namespace: &str) -> Result<()> {
    RuntimeGenerations::open(root, namespace)?;
    NoveltyAuthority::open_history(root, namespace)?;
    let directory = ProtectedDirectory::open_root(root)?;
    directory
        .open_dir("market-data")?
        .open_dir("wal")?
        .verify()?;
    directory.verify().map_err(Into::into)
}
