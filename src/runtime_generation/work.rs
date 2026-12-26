//! Exact work verification outside the writer, then a bounded lifecycle check
//! under the already acquired PostgreSQL Run/Attempt locks.

use std::{
    fs::File,
    sync::{Arc, Mutex, Weak},
};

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

// 进程只登记仍被使用的只读证明。外部换账本、激活、撤销原工作或旧文件
// 本身已变化均不能续用原证明。普通控制事务依旧只作文件身份核对。
static WATCHES: Mutex<Vec<Weak<LedgerWatch>>> = Mutex::new(Vec::new());

pub(super) struct LedgerWatch {
    directory: Directory,
    work: String,
    pin: Mutex<Arc<PinnedFile>>,
}

impl LedgerWatch {
    fn register(directory: &Directory, work: &CommandId) -> Result<Arc<Self>> {
        let watch = Arc::new(Self {
            directory: directory.clone(),
            work: work.as_str().into(),
            pin: Mutex::new(Arc::new(directory.pin(LEDGER, Access::Ledger)?)),
        });
        let mut watches = WATCHES.lock().map_err(|_| Error::Unavailable)?;
        watches.retain(|item| item.strong_count() > 0);
        watches.push(Arc::downgrade(&watch));
        Ok(watch)
    }

    fn verify(&self) -> Result<()> {
        self.pin.lock().map_err(|_| Error::Unavailable)?.verify()
    }

    // 只在原生命周期排它锁内调用。追加前后都由 Journal 核对整条历史。
    pub(super) fn unaffected(directory: &Directory, changed: &str) -> Result<Vec<Arc<Self>>> {
        let watches = WATCHES.lock().map_err(|_| Error::Unavailable)?;
        Ok(watches
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|watch| {
                watch.work != changed
                    && directory.require_same(&watch.directory).is_ok()
                    && watch.verify().is_ok()
            })
            .collect())
    }

    pub(super) fn advance(&self, verified: &Arc<PinnedFile>) -> Result<()> {
        *self.pin.lock().map_err(|_| Error::Unavailable)? = verified.clone();
        Ok(())
    }
}

/// Observed originals only. This token is neither an Attempt nor dispatch authority.
pub(crate) struct VerifiedExecution {
    binding: Value,
    image: VerifiedImage,
    ledger: Arc<LedgerWatch>,
}

/// 读取并核验大文件在原件检查阶段完成，进入写位置后只检查已固定的文件身份。
pub(crate) struct VerifiedImage {
    installed: Value,
    image_stat: Stat,
    directory: Directory,
    originals: Vec<PinnedFile>,
}

impl VerifiedImage {
    pub(super) fn capture(journal: &super::Journal, loaded: LoadedRuntime) -> Result<Self> {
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
        ]);
        for (path, name, _) in installation_records(&loaded)? {
            originals.push(
                root.open_path(&path, false)?
                    .pin(&format!("{name}.json"), Access::Record)?,
            );
        }
        originals.extend(verify_installed(journal, &loaded)?);
        journal.verify()?;
        let image = Self {
            installed: loaded.installed,
            image_stat: loaded.image_stat,
            directory: root.clone(),
            originals,
        };
        image.verify()?;
        Ok(image)
    }

    pub(super) fn check_binding(
        &self,
        root: &Directory,
        kind: RunCommandKind,
        generation: &str,
    ) -> Result<()> {
        self.directory.require_same(root)?;
        self.verify()?;
        if self.installed["runtime_generation_fingerprint"] != generation
            || !native::execution_advertised(kind, &self.installed)?
        {
            return Err(Error::WrongImage);
        }
        Ok(())
    }

    pub(super) fn verify(&self) -> Result<()> {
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
        super::diagnostic::work(owner, kind, work.as_str())?;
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
        let ledger = LedgerWatch::register(journal.directory(), work)?;
        let image = VerifiedImage::capture(&journal, loaded)?;
        ledger.verify()?;
        Ok(VerifiedExecution {
            binding: binding.clone(),
            image,
            ledger,
        })
    }
}

impl VerifiedExecution {
    /// 控制器从已核对的原准备取得 profile，不能仅凭 BACKTEST 工作类别分配执行权。
    pub(crate) fn require_backtest_execution(&self, profile: &str) -> Result<()> {
        if self.binding["reason"] != work_reason(RunCommandKind::Backtest)
            || !native::backtest_execution_advertised(profile, &self.image.installed)?
        {
            return Err(Error::WrongImage);
        }
        Ok(())
    }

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
        if self.image.installed["runtime_generation_fingerprint"] != generation
            || !native::execution_advertised(kind, &self.image.installed)?
        {
            return Err(Error::WrongImage);
        }
        Ok(())
    }

    /// 只有同宿主已复核的其他工作绑定或释放可以传递原证明。
    pub(crate) fn hold(&self) -> Result<ExecutionHold> {
        let lock = self.image.directory.lock(false)?;
        self.image.verify()?;
        self.ledger.verify()?;
        self.image
            .directory
            .verify_file(LIFECYCLE_LOCK, Access::Ledger, &lock)?;
        Ok(ExecutionHold { _lock: lock })
    }

    /// Use the PID from the supervisor's live Child handle, never a message.
    pub(crate) fn verify_process(&self, pid: u32) -> Result<()> {
        native::verify_process(pid, &self.image.installed)
    }

    pub(crate) fn verify_child(&self, descriptor: &Value) -> Result<()> {
        if descriptor != &self.image.installed {
            return Err(Error::WrongImage);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::DirBuilderExt};

    #[test]
    fn ledger_watch_only_follows_verified_other_work_and_never_revives_a_stale_pin() {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(super::super::storage::staging_name().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let root = Directory::open(&path).unwrap();
        root.create(LEDGER, b"initial", Access::Ledger).unwrap();
        let a = CommandId::parse("634293c9-1b31-4466-b567-319b4de067b4").unwrap();
        let b = CommandId::parse("0458000f-9248-4bfd-8bfb-96e2c7e9dc36").unwrap();
        let first = LedgerWatch::register(&root, &a).unwrap();
        let other = LedgerWatch::register(&root, &b).unwrap();
        let watches = LedgerWatch::unaffected(&root, b.as_str()).unwrap();
        assert_eq!(watches.len(), 1);
        assert!(Arc::ptr_eq(&watches[0], &first));
        root.replace_ledger(b"appended").unwrap();
        assert!(first.verify().is_err());
        watches[0]
            .advance(&Arc::new(root.pin(LEDGER, Access::Ledger).unwrap()))
            .unwrap();
        first.verify().unwrap();
        assert!(other.verify().is_err());
        root.replace_ledger(b"external replacement").unwrap();
        assert!(first.verify().is_err());
        assert!(
            LedgerWatch::unaffected(&root, b.as_str())
                .unwrap()
                .is_empty()
        );
        fs::remove_file(path.join(LEDGER)).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
