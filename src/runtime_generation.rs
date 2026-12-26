//! Deployment-owned artifact, Generation and original work-binding authority.

mod build_evidence;
pub(crate) mod diagnostic;
mod ledger;
mod market_rules;
mod minute;
mod native;
mod operator;
mod release;
mod storage;
mod work;

use std::{
    fmt,
    path::{Path, PathBuf},
};

use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_json::{Value, encode_record, json, parse_record};
use rustix::io::Errno;

use crate::{
    admission::{AuthenticatedSubject, CommandId, RunCommandKind},
    factor_build::ReadyFactorBinding,
    factor_confirmation::PublishedFactor,
    storage::{sha256_hex, uuid4},
};
use build_evidence::BuildEvidence;
use ledger::{Event, EventKind, Journal};
use native::LoadedRuntime;
use storage::{Access, Directory};
use work::work_reason;
pub(crate) use work::{ExecutionHold, VerifiedExecution};

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use minute::verify_minute_probes;
pub(crate) use minute::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
pub use native::{backtest_execution_advertised, describe_native_runtime, execution_advertised};
pub use operator::{GenerationOperatorCommand, run_generation_operator};
mod deployment;
pub(crate) use deployment::{require_business_view, require_issued};
pub(crate) use release::BACKTEST_PROFILE;

const LIMIT: usize = 8 * 1024 * 1024;
const NAMESPACE_RECORD: &str = ".semantic-store.json";
const LEDGER: &str = "generation-events.jsonl";
const LIFECYCLE_LOCK: &str = ".generation-authority.lock";

// 研究绑定在数据库事务外追加台账。仅协调本宿主的追加和执行权复核，
// 不替代跨进程文件锁、数据库锁、身份复核和单个控制位置的截止时间。
pub(crate) static WORK_BINDING: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// 仅 Worker 启动需要在建立控制会话前核准本次程序。描述命令仍可供部署方独立核对。
pub(crate) fn approved_worker() -> Result<Value> {
    require_business_view()?;
    let loaded = LoadedRuntime::capture()?;
    BuildEvidence::approval(&loaded.build_handoff, None)?;
    Ok(loaded.installed)
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    UnauthorizedIssuer,
    RuleInstallation,
    RuleExecution,
    Invalid,
    Missing,
    Unavailable,
    Corrupt,
    Busy,
    Limit,
    OutcomeUnknown,
    WrongImage,
    UnprovenBuild,
    ActivationConflict,
    CommandConflict,
    NotReady,
    WorkBindingConflict,
}

impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::RuleInstallation => "BACKTEST_MARKET_RULE_INSTALLATION_INVALID",
            Self::RuleExecution => "BACKTEST_MARKET_RULE_EXECUTION_UNAVAILABLE",
            Self::UnauthorizedIssuer => "BACKTEST_DEPLOYMENT_ISSUER_DENIED",
            Self::Invalid => "RESEARCH_RUNTIME_PROOF_INVALID",
            Self::Missing => "RESEARCH_RUNTIME_ORIGINAL_MISSING",
            Self::Unavailable => "RESEARCH_RUNTIME_UNAVAILABLE",
            Self::Corrupt => "RESEARCH_RUNTIME_HISTORY_CORRUPT",
            Self::Busy => "RESEARCH_RUNTIME_INVENTORY_LOCK_BUSY",
            Self::Limit => "RESEARCH_RUNTIME_RESOURCE_BUDGET",
            Self::OutcomeUnknown => "RUNTIME_GENERATION_OUTCOME_UNKNOWN",
            Self::WrongImage => "RESEARCH_RUNTIME_LOADED_IMAGE_MISMATCH",
            Self::UnprovenBuild => "RESEARCH_RUNTIME_BUILD_PROOF_UNAVAILABLE",
            Self::ActivationConflict => "GENERATION_ACTIVATION_CONFLICT",
            Self::CommandConflict => "RUNTIME_GENERATION_COMMAND_CONFLICT",
            Self::NotReady => "RUNTIME_GENERATION_NOT_READY",
            Self::WorkBindingConflict => "RUNTIME_WORK_GENERATION_BINDING_CONFLICT",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(self.code())
    }
}

impl std::error::Error for Error {}

impl From<Errno> for Error {
    fn from(value: Errno) -> Self {
        match value {
            Errno::NOENT => Self::Missing,
            Errno::EXIST => Self::CommandConflict,
            Errno::LOOP | Errno::NOTDIR => Self::Corrupt,
            _ => Self::Unavailable,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Unavailable
    }
}

/// Access to the existing deployment's sole Runtime Generation ledger.
/// Lifecycle mutation methods must be hosted only by the authenticated deployment operator.
pub(crate) struct RuntimeGenerations {
    semantic_root: PathBuf,
    namespace: String,
}

/// Live shared lifecycle lock and verified original binding for a formal submission.
/// Keep this returned value alive through the PostgreSQL outcome, including an unknown outcome.
pub(crate) struct RuntimeInputHold {
    journal: Journal,
    loaded: LoadedRuntime,
    kind: RunCommandKind,
    work_id: CommandId,
    work_owner: String,
    generation: String,
    artifact: String,
    installed_proof: String,
    artifact_manifest: String,
    tested_core: String,
    catalog: String,
    provider: Value,
}

impl RuntimeInputHold {
    pub(crate) fn require_backtest_execution(&self, profile: &str) -> Result<()> {
        if self.kind != RunCommandKind::Backtest {
            return Err(Error::WorkBindingConflict);
        }
        self.loaded.require_backtest_execution(profile)
    }

    pub(crate) fn require_execution(&self) -> Result<()> {
        self.loaded.require_execution(self.kind)
    }

    pub(crate) fn verify(&self) -> Result<()> {
        self.journal.verify()?;
        verify_installed(&self.journal, &self.loaded)?;
        self.journal.verify()
    }

    pub(crate) fn work_id(&self) -> &CommandId {
        &self.work_id
    }

    /// Derive the Authoring Generation from the immutable published factor and a
    /// freshly verified READY binding. Repository owners mint both typed inputs.
    pub(crate) fn authoring_generation(
        &self,
        subject: &AuthenticatedSubject,
        factor: &PublishedFactor,
        ready: &ReadyFactorBinding,
    ) -> Result<AuthoringGeneration> {
        if self.kind != RunCommandKind::Research
            || self.work_owner != subject.id()
            || factor.owner_subject_id() != subject.id()
            || factor.factor_id() != ready.factor_id()
            || factor.revision_fingerprint() != ready.revision_fingerprint()
            || factor.source_sha256() != ready.source_sha256()
            || self.artifact != ready.builder_artifact()
            || self.artifact != ready.primitive_artifact()
        {
            return Err(Error::WorkBindingConflict);
        }
        self.verify()?;
        let proof = signed(
            json!({
                "schema_version": 2,
                "contract": "ONLYALPHA_NATIVE_AUTHORING_GENERATION_V2",
                "factor": research_factor_record(factor),
                "ready": {
                    "program_fingerprint": ready.program_fingerprint(),
                    "parameters_fingerprint": ready.parameters_fingerprint(),
                    "certificate_fingerprint": ready.certificate_fingerprint(),
                    "proof_fingerprint": ready.proof_fingerprint(),
                    "interface_fingerprint": ready.interface_fingerprint()
                },
                "provider": self.provider,
                "catalog_generation_fingerprint": self.catalog,
                "execution_binding": {
                    "runtime_generation_fingerprint": self.generation,
                    "artifact_manifest_fingerprint": self.artifact_manifest,
                    "artifact_sha256": self.artifact,
                    "core_execution_fingerprint": self.tested_core,
                    "installed_proof_fingerprint": self.installed_proof
                }
            }),
            "authoring_generation_fingerprint",
        )?;
        Ok(AuthoringGeneration {
            fingerprint: text(&proof, "authoring_generation_fingerprint")?.into(),
            record: proof,
        })
    }
}

/// 准备预约与最终 Authoring Generation 必须引用同一份已确认发布。
pub(crate) fn research_factor_record(factor: &PublishedFactor) -> Value {
    json!({
        "factor_id": factor.factor_id(),
        "proposal_fingerprint": factor.proposal_fingerprint(),
        "confirmation_command_id": factor.confirmation_command_id().as_str(),
        "publication_command_id": factor.publication_command_id().as_str(),
        "revision_fingerprint": factor.revision_fingerprint(),
        "source_sha256": factor.source_sha256()
    })
}

pub(crate) struct AuthoringGeneration {
    fingerprint: String,
    record: Value,
}

impl AuthoringGeneration {
    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(crate) fn record(&self) -> &Value {
        &self.record
    }
}

impl RuntimeGenerations {
    /// Called by the explicit fresh deployment command with the verified PG namespace.
    fn initialize(semantic_root: &Path, namespace: &str) -> Result<Self> {
        let registry = Self::target(semantic_root, namespace)?;
        let parent = Directory::open(semantic_root)?;
        parent.require_private()?;
        let namespace = canonical_line(&registry.namespace_record())?;
        parent.publish_directory("runtime", |staging| {
            staging.create(NAMESPACE_RECORD, &namespace, Access::Record)?;
            staging.create(LEDGER, b"", Access::Ledger)?;
            staging.create(LIFECYCLE_LOCK, b"", Access::Ledger)
        })?;
        registry.journal(false)?.verify()?;
        Ok(registry)
    }

    pub(crate) fn open(semantic_root: &Path, namespace: &str) -> Result<Self> {
        let registry = Self::target(semantic_root, namespace)?;
        registry.journal(false)?.verify()?;
        Ok(registry)
    }

    fn target(semantic_root: &Path, namespace: &str) -> Result<Self> {
        diagnostic::namespace(namespace)?;
        if !uuid4(namespace) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            semantic_root: semantic_root.into(),
            namespace: namespace.into(),
        })
    }

    fn namespace_record(&self) -> Value {
        json!({"schema_version": 1, "semantic_store_id": self.namespace})
    }

    fn journal(&self, exclusive: bool) -> Result<Journal> {
        Journal::open(&self.semantic_root, self.namespace_record(), exclusive)
    }

    /// A native write-capable host starts from one physically installed, READY
    /// image. A draining image can serve its existing work after activation
    /// moves on. New work and its exact binding are checked by their own owner.
    pub(crate) fn verify_current_image(&self) -> Result<()> {
        diagnostic::primary()?;
        let journal = self.journal(false)?;
        let loaded = LoadedRuntime::capture()?;
        let generation = text(&loaded.manifest, "runtime_generation_fingerprint")?;
        journal
            .history()
            .require_activation_candidate_or_active(generation)?;
        verify_installed(&journal, &loaded)?;
        journal.verify()
    }

    /// Verify the actual executable's installation, then publish its exact current candidate.
    /// Actual file artifacts and validation documents are put-once. A partial installation has
    /// no READY event, and may be resumed only under the same identity.
    fn install_current(
        &self,
        operator: &AuthenticatedSubject,
        at: OnlyUtcDateTime,
        build_handoff: &Path,
    ) -> Result<String> {
        let loaded = LoadedRuntime::capture()?;
        let witness = BuildEvidence::load_release(build_handoff, &loaded.build_handoff)?;
        let generation = text(&loaded.manifest, "runtime_generation_fingerprint")?.to_owned();
        let mut journal = self.journal(true)?;
        install(&journal, &loaded, &witness)?;
        witness.verify_approval()?;
        if !journal.history().contains_generation(&generation) {
            journal.append(operator, at, Event::new(EventKind::Prepared, &generation))?;
        }
        if journal.history().is_preparing(&generation) {
            let mut event = Event::new(EventKind::Validated, &generation);
            event.validation = loaded.validation["validation_evidence_fingerprint"].clone();
            journal.append(operator, at, event)?;
        }
        journal
            .history()
            .require_activation_candidate_or_active(&generation)?;
        verify_installed(&journal, &loaded)?;
        journal.verify()?;
        witness.verify_approval()?;
        Ok(generation)
    }

    /// Resolve a previous exact activation receipt before checking the current active generation.
    fn activate(
        &self,
        operator: &AuthenticatedSubject,
        command: &CommandId,
        generation: &str,
        expected: Option<&str>,
        at: OnlyUtcDateTime,
    ) -> Result<Value> {
        diagnostic::primary()?;
        require_digest(generation)?;
        if let Some(expected) = expected {
            require_digest(expected)?;
        }
        let fingerprint = digest(&json!({
            "operation": "ACTIVATE", "target": generation,
            "expected_current": expected, "actor": operator.id(),
        }))?;
        let reason = json!({
            "contract": "ONLYALPHA_GENERATION_COMMAND_V1",
            "command_id": command.as_str(), "request_fingerprint": fingerprint,
        });
        let reason = String::from_utf8(encode_record(&reason, LIMIT).map_err(|_| Error::Corrupt)?)
            .map_err(|_| Error::Corrupt)?;
        let mut journal = self.journal(true)?;
        if let Some(prior) = journal.history().activation_receipt(command.as_str()) {
            if prior["generation_fingerprint"] == generation
                && prior["expected_current"] == json!(expected)
                && prior["actor"] == operator.id()
                && prior["reason"] == reason
            {
                verify_retained_native(&journal, generation)?;
                journal.verify()?;
                return Ok(prior.clone());
            }
            return Err(Error::CommandConflict);
        }
        if journal.history().active() != expected || Some(generation) == expected {
            return Err(Error::ActivationConflict);
        }
        journal.history().require_activation_candidate(generation)?;
        let loaded = LoadedRuntime::capture()?;
        if loaded.manifest["runtime_generation_fingerprint"] != generation {
            return Err(Error::WrongImage);
        }
        verify_installed(&journal, &loaded)?;
        let mut event = Event::new(EventKind::Activated, generation);
        event.expected_current = json!(expected);
        event.reason = reason.into();
        journal.append(operator, at, event)
    }

    /// Read the original activation receipt without holding the Node writer lock or
    /// pretending that the old executable is still running.
    fn observe_activation(
        &self,
        operator: &AuthenticatedSubject,
        command: &CommandId,
    ) -> Result<Value> {
        let journal = self.journal(false)?;
        let original = journal
            .history()
            .activation_receipt(command.as_str())
            .ok_or(Error::Missing)?;
        if original["actor"] != operator.id() {
            return Err(Error::Missing);
        }
        verify_retained_native(&journal, text(original, "generation_fingerprint")?)?;
        journal.verify()?;
        Ok(original.clone())
    }

    fn check_assignment(
        journal: &Journal,
        kind: RunCommandKind,
        owner: &AuthenticatedSubject,
        id: &CommandId,
        generation: &str,
    ) -> Result<()> {
        require_digest(generation)?;
        diagnostic::work(owner.id(), kind, id.as_str())?;
        if journal.history().binding(id.as_str()).is_some() {
            journal
                .history()
                .verify_work_binding(kind, id.as_str(), owner.id(), generation)
        } else if journal.history().active() == Some(generation) {
            Ok(())
        } else {
            Err(Error::WorkBindingConflict)
        }
    }

    pub(crate) fn prepare_binding(
        &self,
        kind: RunCommandKind,
        owner: &AuthenticatedSubject,
        id: &CommandId,
        generation: &str,
    ) -> Result<work::VerifiedImage> {
        let loaded = LoadedRuntime::capture()?;
        let journal = self.journal(false)?;
        Self::check_assignment(&journal, kind, owner, id, generation)?;
        if loaded.manifest["runtime_generation_fingerprint"] != generation {
            return Err(Error::WrongImage);
        }
        loaded.require_execution(kind)?;
        work::VerifiedImage::capture(&journal, loaded)
    }

    /// 每次在排它锁下重新核对当前代际和原工作。已绑定的任务可以沿用排空中的代际。
    pub(crate) fn bind_work(
        &self,
        image: &work::VerifiedImage,
        kind: RunCommandKind,
        owner: &AuthenticatedSubject,
        work: &CommandId,
        generation: &str,
        at: OnlyUtcDateTime,
    ) -> Result<Value> {
        let _binding = WORK_BINDING.try_write().map_err(|_| Error::Busy)?;
        let mut journal = self.journal(true)?;
        Self::check_assignment(&journal, kind, owner, work, generation)?;
        image.check_binding(journal.directory(), kind, generation)?;
        if let Some(original) = journal.history().binding(work.as_str()) {
            journal.verify()?;
            return Ok(original.clone());
        }
        let mut event = Event::new(EventKind::Bound, generation);
        event.reason = work_reason(kind).into();
        event.work = work.as_str().into();
        journal.append(owner, at, event)
    }

    /// Release after the owning application has durably resolved the work and dropped its holds.
    pub(crate) fn release_work(
        &self,
        kind: RunCommandKind,
        operator: &AuthenticatedSubject,
        work: &CommandId,
        generation: &str,
        at: OnlyUtcDateTime,
    ) -> Result<Value> {
        require_digest(generation)?;
        let _binding = WORK_BINDING.try_write().map_err(|_| Error::Busy)?;
        let mut journal = self.journal(true)?;
        if let Some(prior) =
            journal
                .history()
                .release_receipt(kind, work.as_str(), operator.id(), generation)?
        {
            journal.verify()?;
            return Ok(prior.clone());
        }
        journal
            .history()
            .verify_work_binding(kind, work.as_str(), operator.id(), generation)?;
        let mut event = Event::new(EventKind::Released, generation);
        event.work = work.as_str().into();
        event.reason = work_reason(kind).into();
        journal.append(operator, at, event)
    }

    /// Prove absence from the complete lifecycle history, including a binding
    /// whose database transaction never returned. A missing journal is an error.
    pub(crate) fn reserved_backtest(
        &self,
        owner: &AuthenticatedSubject,
        work: &CommandId,
        generation: &str,
    ) -> Result<Option<Value>> {
        let journal = self.journal(false)?;
        require_digest(generation)?;
        let history = journal.history();
        if !history.contains_generation(generation) {
            return Err(Error::Missing);
        }
        let Some(binding) = history.binding(work.as_str()) else {
            journal.verify()?;
            return Ok(None);
        };
        let release = history.release_receipt(
            RunCommandKind::Backtest,
            work.as_str(),
            owner.id(),
            generation,
        )?;
        journal.verify()?;
        Ok(Some(json!({"binding":binding,"release":release})))
    }

    /// Independently read the original retained occurrence, including a released binding.
    /// This read is available without the old ELF actually running and grants no execution.
    pub(crate) fn observe_work(
        &self,
        kind: RunCommandKind,
        owner: &AuthenticatedSubject,
        work: &CommandId,
        generation: &str,
    ) -> Result<Value> {
        self.observe_binding(Some(kind), owner, work, generation)
    }

    fn observe_binding(
        &self,
        expected: Option<RunCommandKind>,
        owner: &AuthenticatedSubject,
        work: &CommandId,
        generation: &str,
    ) -> Result<Value> {
        require_digest(generation)?;
        let journal = self.journal(false)?;
        let binding = journal
            .history()
            .binding(work.as_str())
            .filter(|binding| binding["actor"] == owner.id())
            .ok_or(Error::Missing)?;
        let kind = match text(binding, "reason")? {
            "research" => RunCommandKind::Research,
            "backtest" => RunCommandKind::Backtest,
            _ => return Err(Error::WorkBindingConflict),
        };
        if expected.is_some_and(|expected| expected != kind) {
            return Err(Error::WorkBindingConflict);
        }
        let release =
            journal
                .history()
                .release_receipt(kind, work.as_str(), owner.id(), generation)?;
        verify_retained_native(&journal, generation)?;
        journal.verify()?;
        Ok(json!({"binding": binding, "release": release}))
    }

    /// Formal new-work check of the exact original binding and this process' current image.
    pub(crate) fn hold_work(
        &self,
        kind: RunCommandKind,
        owner: &AuthenticatedSubject,
        work: &CommandId,
        generation: &str,
    ) -> Result<RuntimeInputHold> {
        require_digest(generation)?;
        let journal = self.journal(false)?;
        journal
            .history()
            .verify_work_binding(kind, work.as_str(), owner.id(), generation)?;
        let loaded = LoadedRuntime::capture()?;
        if loaded.manifest["runtime_generation_fingerprint"] != generation {
            return Err(Error::WrongImage);
        }
        verify_installed(&journal, &loaded)?;
        journal.verify()?;
        Ok(RuntimeInputHold {
            journal,
            kind,
            work_id: work.clone(),
            work_owner: owner.id().into(),
            generation: generation.into(),
            artifact: text(&loaded.artifact, "artifact_sha256")?.into(),
            installed_proof: text(&loaded.installed, "installed_proof_fingerprint")?.into(),
            artifact_manifest: text(&loaded.artifact, "manifest_fingerprint")?.into(),
            tested_core: text(&loaded.artifact, "tested_core_execution_fingerprint")?.into(),
            catalog: text(&loaded.manifest, "catalog_generation_fingerprint")?.into(),
            provider: loaded.manifest["providers"][0].clone(),
            loaded,
        })
    }
}

fn installation_records(loaded: &LoadedRuntime) -> Result<[(Vec<&str>, &str, &Value); 3]> {
    let generation = text(&loaded.manifest, "runtime_generation_fingerprint")?;
    let proof = text(&loaded.installed, "installed_proof_fingerprint")?;
    Ok([
        (vec!["runtime-generations"], generation, &loaded.manifest),
        (
            vec!["runtime-generation-validation"],
            generation,
            &loaded.validation,
        ),
        (
            vec!["runtime-generation-installed-proof", generation],
            proof,
            &loaded.installed,
        ),
    ])
}

fn install(journal: &Journal, loaded: &LoadedRuntime, witness: &BuildEvidence) -> Result<()> {
    let sha = text(&loaded.artifact, "artifact_sha256")?;
    let artifact = journal
        .directory()
        .open_path(&["artifacts", &sha[..2]], true)?;
    let manifest_bytes = canonical_line(&loaded.artifact)?;
    match artifact.open_path(&[sha], false) {
        Ok(_) => {}
        Err(Error::Missing) => {
            artifact.publish_directory(sha, |staging| {
                staging.create("manifest.json", &manifest_bytes, Access::Record)?;
                staging.create("artifact.elf", &loaded.bytes, Access::Executable)?;
                witness.retain(staging)
            })?;
        }
        Err(error) => return Err(error),
    }
    verify_artifact(journal, loaded)?;
    for (parts, name, value) in installation_records(loaded)? {
        let directory = journal.directory().open_path(&parts, true)?;
        let bytes = canonical_line(value)?;
        directory.put(&format!("{name}.json"), &bytes, Access::Record, LIMIT)?;
    }
    journal.verify()
}

fn verify_artifact(journal: &Journal, loaded: &LoadedRuntime) -> Result<Vec<storage::PinnedFile>> {
    let sha = text(&loaded.artifact, "artifact_sha256")?;
    let artifact = journal
        .directory()
        .open_path(&["artifacts", &sha[..2], sha], false)?;
    let manifest = artifact.read("manifest.json", Access::Record, LIMIT)?;
    if parse_line(&manifest)? != loaded.artifact {
        return Err(Error::Corrupt);
    }
    let bytes = artifact.read("artifact.elf", Access::Executable, native::MAX_ELF_BYTES)?;
    if bytes != loaded.bytes {
        return Err(Error::WrongImage);
    }
    BuildEvidence::verify_retained(&artifact, &loaded.build_handoff)
}

fn verify_installed(journal: &Journal, loaded: &LoadedRuntime) -> Result<Vec<storage::PinnedFile>> {
    let approval = verify_artifact(journal, loaded)?;
    for (parts, name, expected) in installation_records(loaded)? {
        let directory = journal.directory().open_path(&parts, false)?;
        let bytes = directory.read(&format!("{name}.json"), Access::Record, LIMIT)?;
        if parse_line(&bytes)? != *expected {
            return Err(Error::Corrupt);
        }
    }
    approval.iter().try_for_each(storage::PinnedFile::verify)?;
    Ok(approval)
}

/// Observe the original archived bytes and conclusions without opening the new-work capability.
fn verify_retained_native(journal: &Journal, generation: &str) -> Result<Value> {
    let root = journal.directory();
    let manifest = ledger::load_manifest(root, generation)?;
    let image = text(&manifest["core_execution"], "artifact_sha256")?;
    if !is_digest(image) || manifest["artifact_sha256s"] != json!([image]) {
        return Err(Error::Corrupt);
    }
    let directory = root.open_path(&["artifacts", &image[..2], image], false)?;
    let artifact = parse_line(&directory.read("manifest.json", Access::Record, LIMIT)?)?;
    let artifact_id = checked_digest(&artifact, "manifest_fingerprint")?;
    let bytes = directory.read("artifact.elf", Access::Executable, native::MAX_ELF_BYTES)?;
    let core = digest(&manifest["core_execution"])?;
    if artifact["schema_version"] != 2
        || artifact["role"] != "BACKEND_RUNTIME"
        || artifact["tested_core_execution_fingerprint"] != core
        || artifact["artifact_sha256"] != image
        || artifact["artifact_size"] != bytes.len()
        || hash(&bytes) != image
        || manifest["artifact_manifest_fingerprints"] != json!([artifact_id])
        || artifact["implementations"] != manifest["implementations"]
        || manifest["providers"]
            != json!([{
                "provider_id": artifact["provider_id"], "provider_version": artifact["provider_version"],
                "provider_content_fingerprint": artifact["provider_content_fingerprint"], "artifact_sha256": image,
            }])
    {
        return Err(Error::Corrupt);
    }
    let proof_dir = root.open_path(&["runtime-generation-installed-proof", generation], false)?;
    let names = proof_dir.record_names()?;
    let [proof_name] = names.as_slice() else {
        return Err(Error::Corrupt);
    };
    let proof = parse_line(&proof_dir.read(proof_name, Access::Record, LIMIT)?)?;
    let proof_id = checked_digest(&proof, "installed_proof_fingerprint")?;
    let catalog = &proof["catalog"];
    let tested = &proof["tested_core"];
    let handoff = &proof["build_handoff"];
    let target = text(catalog, "target")?;
    native::verify_static_elf(&bytes, target)?;
    let capabilities = native::verified_declarations(&proof)?;
    let validation = root.open_path(&["runtime-generation-validation"], false)?;
    let validation =
        parse_line(&validation.read(&format!("{generation}.json"), Access::Record, LIMIT)?)?;
    if proof_name != &format!("{proof_id}.json")
        || proof["contract"] != "ONLYALPHA_INSTALLED_NATIVE_RUST_RESEARCH_ENVIRONMENT_V1"
        || proof["schema_version"] != 1
        || tested["schema_version"] != 1
        || tested["contract"] != "ONLYALPHA_NATIVE_RUST_TESTED_CORE_V1"
        || catalog["schema_version"] != 1
        || catalog["contract"] != "ONLYALPHA_NATIVE_RUST_RESEARCH_CATALOG_V1"
        || proof["runtime_generation_fingerprint"] != generation
        || proof["artifact_manifest_fingerprint"] != artifact_id
        || proof["validation_evidence_fingerprint"]
            != checked_digest(&validation, "validation_evidence_fingerprint")?
        || proof["loaded_image"]["artifact_sha256"] != image
        || proof["loaded_image"]["artifact_size"] != bytes.len()
        || artifact["execution_capabilities"] != capabilities
        || proof["loaded_image"]["version"] != artifact["distribution_version"]
        || proof["loaded_image"]["target"] != catalog["target"]
        || !matches!(
            (
                handoff["schema_version"].as_u64(),
                handoff["contract"].as_str()
            ),
            (Some(1), Some("ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V1"))
                | (Some(2), Some(build_evidence::ELF_HANDOFF))
        )
        || handoff["source"] != catalog["native_build"]
        || (target == "x86_64-unknown-linux-musl" && handoff["schema_version"] != 2)
        || (tested["probe"]["executions"].is_array() && handoff["schema_version"] != 2)
        || handoff["image"]
            != json!({
                "artifact_sha256": image, "artifact_size": bytes.len(),
                "target": catalog["target"], "version": artifact["distribution_version"]
            })
        || catalog["build_handoff_fingerprint"] != digest(handoff)?
        || catalog["core_execution_fingerprint"] != core
        || tested["core_execution_fingerprint"] != core
        || tested["artifact_sha256"] != image
        || tested["catalog_generation_fingerprint"] != manifest["catalog_generation_fingerprint"]
        || tested["source"] != catalog["native_build"]
        || tested["numeric_policy"] != catalog["numeric_policy"]
        || tested["operator_semantic_version"] != catalog["operator_semantic_version"]
        || tested["target"] != catalog["target"]
        || checked_digest(catalog, "catalog_generation_fingerprint")?
            != manifest["catalog_generation_fingerprint"]
    {
        return Err(Error::Corrupt);
    }
    checked_digest(tested, "closure_fingerprint")?;
    if handoff["schema_version"] == 2 {
        BuildEvidence::observe_elf(&directory, handoff)?;
        native::verify_post_link(&bytes, text(&handoff["source"], "build_profile")?)?;
    }
    Ok(proof)
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(Error::Corrupt)
}

fn identity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_digest(value: &str) -> bool {
    value.len() == 64 && lower_hex(value)
}

fn require_digest(value: &str) -> Result<()> {
    if is_digest(value) {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

fn hash(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

fn digest(value: &Value) -> Result<String> {
    encode_record(value, LIMIT)
        .map(|bytes| hash(&bytes))
        .map_err(|_| Error::Corrupt)
}

fn signed(mut value: Value, field: &str) -> Result<Value> {
    let digest = digest(&value)?;
    value
        .as_object_mut()
        .ok_or(Error::Corrupt)?
        .insert(field.into(), digest.into());
    Ok(value)
}

fn checked_digest<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    let mut unsigned = value.clone();
    unsigned
        .as_object_mut()
        .ok_or(Error::Corrupt)?
        .remove(field)
        .ok_or(Error::Corrupt)?;
    let expected = text(value, field)?;
    if !is_digest(expected) || digest(&unsigned)? != expected {
        return Err(Error::Corrupt);
    }
    Ok(expected)
}

fn canonical_line(value: &Value) -> Result<Vec<u8>> {
    let mut bytes = encode_record(value, LIMIT - 1).map_err(|_| Error::Corrupt)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn parse_line(bytes: &[u8]) -> Result<Value> {
    let body = bytes.strip_suffix(b"\n").ok_or(Error::Corrupt)?;
    let value = parse_record(body, LIMIT).map_err(|_| Error::Corrupt)?;
    if canonical_line(&value)? != bytes {
        return Err(Error::Corrupt);
    }
    Ok(value)
}

fn exact_fields(value: &Value, fields: &[&str]) -> Result<()> {
    if value.as_object().is_some_and(|map| {
        map.len() == fields.len() && fields.iter().all(|field| map.contains_key(*field))
    }) {
        Ok(())
    } else {
        Err(Error::Corrupt)
    }
}
