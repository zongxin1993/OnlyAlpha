//! Put-once Snapshot and materialization publication under the Dataset owner.

use std::{fs::File, io::Write, path::Path};

use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_json::Value;
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use super::{
    Candidate, DatasetError as Error, DatasetWindow, LIMIT, MaterializedDataset, Result, columnar,
    record::{canonical, decode, digest_text, row_bar, text},
};
use crate::{
    market_source::VerifiedDatasetSource,
    storage::{
        protected_files::{ProtectedDirectory, ProtectedFileError, Publish, read_bounded},
        sha256_hex,
    },
};

const LOCK: &str = ".dataset.lock";
const MANIFEST: &str = "manifest.json";
const PARTITION: &str = "p-000000.parquet";

pub(crate) struct DatasetStore {
    root: ProtectedDirectory,
}

// 同一宿主的准备和重开共享一个 Dataset 根目录。只协调本地文件访问，
// 跨进程锁仍为非阻塞。字段按声明顺序释放，先关闭文件再唤醒本地等待者。
static DATASET_ACCESS: RwLock<()> = RwLock::const_new(());

struct DatasetLock<G> {
    file: File,
    _access: G,
}

impl DatasetStore {
    async fn write_lock(&self) -> Result<DatasetLock<RwLockWriteGuard<'static, ()>>> {
        let access = DATASET_ACCESS.write().await;
        Ok(DatasetLock {
            file: self.root.lock_file(LOCK, true, true)?,
            _access: access,
        })
    }

    async fn read_lock(&self) -> Result<DatasetLock<RwLockReadGuard<'static, ()>>> {
        let access = DATASET_ACCESS.read().await;
        Ok(DatasetLock {
            file: self.root.lock_file(LOCK, false, false)?,
            _access: access,
        })
    }

    /// The deployment owner provisions the Dataset directory once. Opening a
    /// root never initializes missing semantic storage.
    pub(crate) fn open(root: &Path) -> Result<Self> {
        let root = ProtectedDirectory::open_root(root)
            .and_then(|root| root.open_dir("research"))
            .and_then(|research| research.open_dir("datasets"))
            .map_err(|error| {
                if error == ProtectedFileError::Missing {
                    Error::Unavailable
                } else {
                    error.into()
                }
            })?;
        Ok(Self { root })
    }

    pub(crate) async fn materialize(
        &self,
        window: DatasetWindow,
        source: &VerifiedDatasetSource,
        created_at: &str,
    ) -> Result<MaterializedDataset> {
        let created_at = created_at
            .parse::<OnlyUtcDateTime>()
            .map_err(|_| Error::Invalid)?;
        let candidate = Candidate::from_source(window, source)?;
        let id = candidate.materialization_id()?;
        let lock = self.write_lock().await?;
        let snapshot_prefix = prefix(&self.root, &candidate.snapshot, true)?;
        if !snapshot_prefix.exists(&candidate.snapshot)? {
            write_snapshot(&snapshot_prefix, &candidate, created_at, &id)?;
        }
        // A racing or recovered Snapshot can only be reused after verifying its
        // original identity, immutable Source proof, physical bytes and rows.
        let (manifest, bars) = read_snapshot(&snapshot_prefix, &candidate, &id)?;
        let materializations = self.root.open_dir("materializations")?;
        let lineage_prefix = prefix(&materializations, lineage_digest(&id)?, true)?;
        let name = format!("{}.json", lineage_digest(&id)?);
        if !lineage_prefix.exists(&name)? {
            let stage = stage_name()?;
            write_document(
                &lineage_prefix,
                &stage,
                &candidate.lineage(created_at)?,
                LIMIT,
            )?;
            publish(&lineage_prefix, &stage, &name, &id)?;
        }
        let lineage = read_lineage(&lineage_prefix, &name, &candidate, &id)?;
        self.root.verify_file(LOCK, &lock.file)?;
        Ok(MaterializedDataset {
            manifest,
            lineage,
            bars,
            eligible_labels: candidate.grid.eligible_labels,
            label_end_exclusive_ns: candidate.grid.label_end_exclusive_ns,
            snapshot: candidate.snapshot,
            id,
        })
    }

    /// Open the original lineage only. The Source owner re-proves the exact
    /// retained Revision independently before passing it to Dataset storage.
    pub(crate) async fn load_exact(
        &self,
        id: &str,
        window: DatasetWindow,
        source: &VerifiedDatasetSource,
    ) -> Result<MaterializedDataset> {
        let requested = lineage_digest(id)?;
        let candidate = Candidate::from_source(window, source)?;
        if candidate.materialization_id()? != id {
            return Err(Error::SourceMismatch);
        }
        let lock = self.read_lock().await?;
        let materializations = self.root.open_dir("materializations")?;
        let lineage_prefix = prefix(&materializations, requested, false)?;
        let lineage = read_lineage(
            &lineage_prefix,
            &format!("{requested}.json"),
            &candidate,
            id,
        )?;
        let snapshot_prefix =
            prefix(&self.root, &candidate.snapshot, false).map_err(missing_link)?;
        let (manifest, bars) =
            read_snapshot(&snapshot_prefix, &candidate, id).map_err(missing_link)?;
        self.root.verify_file(LOCK, &lock.file)?;
        Ok(MaterializedDataset {
            manifest,
            lineage,
            bars,
            eligible_labels: candidate.grid.eligible_labels,
            label_end_exclusive_ns: candidate.grid.label_end_exclusive_ns,
            snapshot: candidate.snapshot,
            id: id.to_owned(),
        })
    }
}

fn prefix(root: &ProtectedDirectory, digest: &str, create: bool) -> Result<ProtectedDirectory> {
    let family = root.open_dir("sha256")?;
    let short = digest.get(..2).ok_or(Error::Invalid)?;
    let prefix = if create {
        family.ensure_dir(short)?
    } else {
        family.open_dir(short)?
    };
    Ok(prefix)
}

fn lineage_digest(id: &str) -> Result<&str> {
    let digest = id
        .strip_prefix("dataset-materialization:")
        .ok_or(Error::Invalid)?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(Error::Invalid);
    }
    Ok(digest)
}

fn stage_name() -> Result<String> {
    let mut entropy = [0_u8; 32];
    getrandom::fill(&mut entropy).map_err(|_| Error::Unavailable)?;
    Ok(format!(".stage-{}", sha256_hex(&entropy)))
}

fn unknown(id: &str) -> Error {
    Error::OutcomeUnknown {
        materialization_id: id.to_owned(),
    }
}

// 只有目录链确认持久化后才能交付已核对的原件。确认失败时保留原身份，
// 不能向上层交付样本，也不能将确认失败解释为原件不存在。
fn confirm_durable<T>(directory: &ProtectedDirectory, id: &str, value: T) -> Result<T> {
    directory.sync_chain().map_err(|_| unknown(id))?;
    Ok(value)
}

fn missing_link(error: Error) -> Error {
    if error == Error::Missing {
        Error::Corrupt
    } else {
        error
    }
}

fn publish(prefix: &ProtectedDirectory, stage: &str, target: &str, id: &str) -> Result<Publish> {
    let result = prefix.publish(stage, target).map_err(|error| {
        if error == ProtectedFileError::OutcomeUnknown {
            unknown(id)
        } else {
            error.into()
        }
    })?;
    confirm_durable(prefix, id, result)
}

fn write_document(
    dir: &ProtectedDirectory,
    name: &str,
    document: &Value,
    budget: usize,
) -> Result<()> {
    let bytes = canonical(document)?;
    if bytes.len() > budget {
        return Err(Error::BudgetExceeded);
    }
    let mut file = dir.write_new(name)?;
    file.write_all(&bytes).map_err(|_| Error::Unavailable)?;
    file.sync_all().map_err(|_| Error::Unavailable)?;
    dir.verify_file(name, &file)?;
    Ok(())
}

fn write_snapshot(
    prefix: &ProtectedDirectory,
    candidate: &Candidate,
    created_at: OnlyUtcDateTime,
    materialization_id: &str,
) -> Result<()> {
    let stage_name = stage_name()?;
    let stage = prefix.create_dir(&stage_name)?;
    let data = stage.create_dir("data")?;
    let mut file = data.write_new(PARTITION)?;
    columnar::write(&file, &candidate.rows)?;
    let physical = read_bounded(&mut file, LIMIT)?;
    let actual = columnar::read(
        file.try_clone().map_err(|_| Error::Unavailable)?,
        LIMIT as u64,
        candidate.rows.len(),
    )?;
    if actual != candidate.rows {
        return Err(Error::Corrupt);
    }
    check_file(&data, PARTITION, &mut file, &physical, LIMIT)?;
    let manifest = candidate.manifest(&sha256_hex(&physical), created_at)?;
    write_document(&stage, MANIFEST, &manifest, LIMIT - physical.len())?;
    data.sync_chain()?;
    let result = publish(prefix, &stage_name, &candidate.snapshot, materialization_id)?;
    if result == Publish::Published {
        let target = prefix.open_dir(&candidate.snapshot)?;
        let data = target.open_dir("data")?;
        data.verify_file(PARTITION, &file)?;
    }
    Ok(())
}

fn read_snapshot(
    prefix: &ProtectedDirectory,
    candidate: &Candidate,
    materialization_id: &str,
) -> Result<(Value, Vec<onlyalpha_domain::market::OnlyBar>)> {
    let snapshot = prefix.open_dir(&candidate.snapshot)?;
    let mut manifest_file = snapshot.open_file(MANIFEST)?;
    let bytes = read_bounded(&mut manifest_file, LIMIT)?;
    let manifest = decode(&bytes)?;
    let partition = &manifest["partitions"][0];
    let partition_digest = digest_text(&partition["byte_sha256"])?;
    let created_at = text(&manifest["created_at"])?
        .parse()
        .map_err(|_| Error::Corrupt)?;
    if candidate.manifest(partition_digest, created_at)? != manifest {
        return Err(Error::SourceMismatch);
    }
    let data = snapshot.open_dir("data")?;
    let mut file = data.open_file(PARTITION)?;
    let remaining = LIMIT - bytes.len();
    let physical = read_bounded(&mut file, remaining)?;
    if sha256_hex(&physical) != partition_digest {
        return Err(Error::Corrupt);
    }
    let rows = columnar::read(
        file.try_clone().map_err(|_| Error::Unavailable)?,
        LIMIT as u64,
        candidate.rows.len(),
    )?;
    if rows != candidate.rows {
        return Err(Error::SourceMismatch);
    }
    let bars = rows.iter().map(row_bar).collect::<Result<Vec<_>>>()?;
    check_file(&data, PARTITION, &mut file, &physical, remaining)?;
    check_file(&snapshot, MANIFEST, &mut manifest_file, &bytes, LIMIT)?;
    // The data and manifest were synced before rename. Re-sync exact opened
    // directories so a reader can converge after loss of the final metadata
    // fsync acknowledgement and still return an affirmative durable result.
    confirm_durable(&data, materialization_id, (manifest, bars))
}

fn read_lineage(
    prefix: &ProtectedDirectory,
    name: &str,
    candidate: &Candidate,
    id: &str,
) -> Result<Value> {
    let mut file = prefix.open_file(name)?;
    let bytes = read_bounded(&mut file, LIMIT)?;
    let lineage = decode(&bytes)?;
    let created_at = text(&lineage["created_at"])?
        .parse()
        .map_err(|_| Error::Corrupt)?;
    if candidate.lineage(created_at)? != lineage {
        return Err(Error::SourceMismatch);
    }
    check_file(prefix, name, &mut file, &bytes, LIMIT)?;
    confirm_durable(prefix, id, lineage)
}

fn check_file(
    parent: &ProtectedDirectory,
    name: &str,
    file: &mut File,
    expected: &[u8],
    budget: usize,
) -> Result<()> {
    parent.verify_file(name, file)?;
    if read_bounded(file, budget)? != expected {
        return Err(Error::Corrupt);
    }
    parent.verify_file(name, file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::DirBuilderExt,
        pin::pin,
        task::{Context, Waker},
    };

    #[test]
    fn unconfirmed_reopen_keeps_the_original_materialization() {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(stage_name().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let root = ProtectedDirectory::open_root(&path).unwrap();
        let original = root.create_dir("data").unwrap();
        let id = format!("dataset-materialization:{}", "a".repeat(64));
        assert_eq!(confirm_durable(&original, &id, 1), Ok(1));
        // 模拟原件核对完成之后，目录链确认前发生的替换。原句柄仍然打开。
        fs::rename(path.join("data"), path.join("held")).unwrap();
        root.create_dir("data").unwrap();
        assert_eq!(
            confirm_durable(&original, &id, 1),
            Err(Error::OutcomeUnknown {
                materialization_id: id
            })
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[tokio::test]
    async fn local_reopen_waits_for_publication_but_foreign_file_lock_stays_busy() {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(stage_name().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let open = || DatasetStore {
            root: ProtectedDirectory::open_root(&path).unwrap(),
        };
        let publisher = open();
        let worker = open();
        let writing = publisher.write_lock().await.unwrap();
        let mut reading = pin!(worker.read_lock());
        let mut context = Context::from_waker(Waker::noop());
        assert!(reading.as_mut().poll(&mut context).is_pending());
        drop(writing);
        let first = reading.await.unwrap();
        let second = worker.read_lock().await.unwrap();
        let mut next = pin!(publisher.write_lock());
        assert!(next.as_mut().poll(&mut context).is_pending());
        drop((first, second));
        drop(next.await.unwrap());
        let foreign = publisher.root.lock_file(LOCK, true, false).unwrap();
        assert!(matches!(worker.read_lock().await, Err(Error::Busy)));
        drop(foreign);
        fs::remove_file(path.join(LOCK)).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
