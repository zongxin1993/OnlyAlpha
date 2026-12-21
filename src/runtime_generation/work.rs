//! Exact work verification outside the writer, then a bounded lifecycle check
//! under the already acquired PostgreSQL Run/Attempt locks.

use std::fs::File;

use onlyalpha_json::Value;
use rustix::fs::{Stat, fstat};

use crate::admission::{CommandId, RunCommandKind};

use super::{
    Access, BuildEvidence, Directory, Error, LEDGER, LIFECYCLE_LOCK, LoadedRuntime,
    NAMESPACE_RECORD, Result, RuntimeGenerations, installation_records, native, require_digest,
    storage::{PinnedFile, same_stat},
    text, verify_installed,
};

pub(super) fn work_reason(kind: RunCommandKind) -> &'static str {
    match kind {
        RunCommandKind::Research => "research",
        RunCommandKind::Backtest => "backtest",
    }
}

/// Observed originals only. This token is neither an Attempt nor dispatch authority.
pub(crate) struct VerifiedExecution {
    binding: Value,
    installed: Value,
    image_stat: Stat,
    directory: Directory,
    originals: Vec<PinnedFile>,
}

/// Retain across the control transaction's commit outcome, never between
/// transactions. In particular, a running child must not block activation.
#[must_use]
pub(crate) struct ExecutionHold {
    _lock: File,
}

impl RuntimeGenerations {
    pub(crate) fn verify_execution(
        &self,
        kind: RunCommandKind,
        work: &CommandId,
        owner: &str,
        generation: &str,
        original_binding: &Value,
    ) -> Result<VerifiedExecution> {
        super::diagnostic::work(owner,kind,work.as_str())?;
        require_digest(generation)?;
        let loaded = LoadedRuntime::capture()?;
        if loaded.manifest["runtime_generation_fingerprint"] != generation {
            return Err(Error::WrongImage);
        }
        loaded.require_execution(kind)?;
        let journal = self.journal(false)?;
        let history = journal.history();
        history.verify_work_binding(kind, work.as_str(), owner, generation)?;
        let binding = history.binding(work.as_str()).ok_or(Error::Missing)?;
        if binding != original_binding {
            return Err(Error::WorkBindingConflict);
        }

        // Pin BEFORE verifying bytes. The final stat and path checks cover
        // concurrent writes and substitutions during the content comparison.
        let root = journal.directory();
        let sha = text(&loaded.artifact, "artifact_sha256")?;
        let artifact = root.open_path(&["artifacts", &sha[..2], sha], false)?;
        let mut originals = BuildEvidence::pin_retained(&artifact)?;
        originals.extend([
            artifact.pin("manifest.json", Access::Record)?,
            artifact.pin("artifact.elf", Access::Executable)?,
            root.pin(NAMESPACE_RECORD, Access::Record)?,
            root.pin(LIFECYCLE_LOCK, Access::Ledger)?,
            root.pin(LEDGER, Access::Ledger)?,
        ]);
        for (path, name, _) in installation_records(&loaded)? {
            originals.push(
                root.open_path(&path, false)?
                    .pin(&format!("{name}.json"), Access::Record)?,
            );
        }
        originals.extend(verify_installed(&journal, &loaded)?);
        journal.verify()?;
        let verified = VerifiedExecution {
            binding: binding.clone(),
            installed: loaded.installed,
            image_stat: loaded.image_stat,
            directory: root.clone(),
            originals,
        };
        verified.verify_originals()?;
        Ok(verified)
    }
}

impl VerifiedExecution {
    /// Compare the actual, locked business identity to the preflight selection.
    pub(crate) fn verify_identity(
        &self,
        kind: RunCommandKind,
        work: &CommandId,
        owner: &str,
        generation: &str,
        original_binding: &Value,
    ) -> Result<()> {
        if self.binding["reason"] != work_reason(kind)
            || self.binding["work_id"] != work.as_str()
            || self.binding["actor"] != owner
            || self.binding["generation_fingerprint"] != generation
            || &self.binding != original_binding
        {
            return Err(Error::WorkBindingConflict);
        }
        if self.installed["runtime_generation_fingerprint"] != generation
            || !native::execution_advertised(kind, &self.installed)?
        {
            return Err(Error::WrongImage);
        }
        Ok(())
    }

    fn verify_originals(&self) -> Result<()> {
        let executable = File::open("/proc/self/exe").map_err(|_| Error::WrongImage)?;
        if !same_stat(&self.image_stat, &fstat(executable)?) {
            return Err(Error::WrongImage);
        }
        self.directory.require_private()?;
        for pin in &self.originals {
            pin.verify()?;
        }
        Ok(())
    }

    /// A changed ledger, including an unrelated activation, invalidates this
    /// observation. Revalidate outside the writer before any further claim.
    pub(crate) fn hold(&self) -> Result<ExecutionHold> {
        let lock = self.directory.lock(false)?;
        self.verify_originals()?;
        self.directory
            .verify_file(LIFECYCLE_LOCK, Access::Ledger, &lock)?;
        Ok(ExecutionHold { _lock: lock })
    }

    /// Use the PID from the supervisor's live Child handle, never a message.
    pub(crate) fn verify_process(&self, pid: u32) -> Result<()> {
        native::verify_process(pid, &self.installed)
    }

    pub(crate) fn verify_child(&self, descriptor: &Value) -> Result<()> {
        if descriptor != &self.installed {
            return Err(Error::WrongImage);
        }
        Ok(())
    }
}
