//! 每次独立查询按抓取标识保存一条经宿主核验的原始观察。
use onlyalpha_wasm_host::{
    Error, Result,
    io::{Receipt, Routes},
    source_plugin::{OperationRequest, SourceObservation, SourceRecorder, WasmSourceSession},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub struct HistoricalLookupArchive {
    directory: PathBuf,
    destination: PathBuf,
    capture: String,
    limit: usize,
    routes: Routes,
    staged: Option<PathBuf>,
}

fn invalid() -> Error {
    Error::InvalidHostInput("TUSHARE_LOOKUP_ARCHIVE_EVIDENCE".into())
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl HistoricalLookupArchive {
    /// 用同一安装和抓取标识重新打开。重复写入只接受原记录的完全相同字节。
    pub fn open(
        directory: PathBuf,
        capture: String,
        limit: usize,
        session: &WasmSourceSession,
    ) -> Result<Self> {
        if limit == 0 || !directory.is_dir() || capture.trim().is_empty() {
            return Err(invalid());
        }
        let destination = directory.join(format!("{}.lookup", digest(capture.as_bytes())));
        Ok(Self {
            directory,
            destination,
            capture,
            limit,
            routes: session.observation_routes(),
            staged: None,
        })
    }

    fn read(&self, path: &Path) -> Result<Vec<u8>> {
        let file = File::open(path).map_err(|_| invalid())?;
        let meta = file.metadata().map_err(|_| invalid())?;
        if !meta.is_file() || meta.len() > self.limit as u64 {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        file.take((self.limit as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        if bytes.len() > self.limit {
            return Err(invalid());
        }
        Ok(bytes)
    }
}

impl SourceRecorder for HistoricalLookupArchive {
    fn capture_id(&self) -> &str {
        &self.capture
    }

    fn append(&mut self, observation: &SourceObservation) -> Result<Receipt> {
        if self.staged.is_some()
            || observation.capture != self.capture
            || observation.installation_sha256.is_none()
            || !matches!(
                observation.operation,
                OperationRequest::HistoricalCalendar(_) | OperationRequest::HistoricalSecurities(_)
            )
        {
            return Err(invalid());
        }
        let bytes = observation.encode(self.limit)?;
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let staged = self.directory.join(format!(
            ".lookup-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&staged)
            .map_err(|_| invalid())?;
        self.staged = Some(staged);
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| invalid())?;
        Ok(Receipt {
            sequence: 1,
            sha256: digest(&bytes),
        })
    }

    fn read_confirmed(&mut self, receipt: &Receipt) -> Result<SourceObservation> {
        let path = self.staged.as_deref().unwrap_or(&self.destination);
        let bytes = self.read(path)?;
        if receipt.sequence != 1 || receipt.sha256 != digest(&bytes) {
            return Err(invalid());
        }
        let observation = SourceObservation::decode(&bytes, &self.routes, self.limit)?;
        if observation.capture != self.capture {
            return Err(invalid());
        }
        Ok(observation)
    }

    fn finish(&mut self, request: &OperationRequest, receipts: &[Receipt]) -> Result<()> {
        let [receipt] = receipts else {
            return Err(invalid());
        };
        if self.read_confirmed(receipt)?.operation != *request {
            return Err(invalid());
        }
        let staged = self.staged.as_ref().ok_or_else(invalid)?;
        match fs::hard_link(staged, &self.destination) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if self.read(staged)? != self.read(&self.destination)? {
                    return Err(invalid());
                }
            }
            Err(_) => return Err(invalid()),
        }
        File::open(&self.directory)
            .and_then(|file| file.sync_all())
            .map_err(|_| invalid())?;
        if fs::remove_file(staged).is_ok() {
            self.staged = None;
        }
        Ok(())
    }

    fn confirm_stream_ready(
        &mut self,
        _: &OperationRequest,
        _: &[Receipt],
        _: Option<i64>,
    ) -> Result<()> {
        Err(invalid())
    }
}

impl Drop for HistoricalLookupArchive {
    fn drop(&mut self) {
        if let Some(staged) = self.staged.take() {
            let _ = fs::remove_file(staged);
        }
    }
}
