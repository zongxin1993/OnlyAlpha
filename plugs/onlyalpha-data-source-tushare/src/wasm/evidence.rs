//! 每个批次一个不可变文件。完整写入并同步后才发布，重开时按原工件和回执核对。
use onlyalpha_wasm_host::{
    Error, Result,
    io::{IoBudget, Receipt},
    source_plugin::{
        ConfirmedDailyBatch, ConfirmedDailyObservation, DailyEvidence, DailyEvidenceBinding,
        DailyObservation, DailyQuery, DailyResult, DayHistory, WasmSourceSession,
        types::HistoryPolicy,
    },
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub struct DailyArchive {
    directory: PathBuf,
    limit: usize,
}
fn rejected() -> Error {
    Error::InvalidHostInput("TUSHARE_DAILY_ARCHIVE_EVIDENCE".into())
}
fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes)
}
fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
fn receipt<'a>(
    data_version: &str,
    batch: &str,
    observations: impl IntoIterator<Item = &'a DailyObservation>,
) -> Receipt {
    let mut hash = Sha256::new();
    hash.update(b"onlyalpha.tushare.daily-batch.v1\0");
    field(&mut hash, data_version.as_bytes());
    field(&mut hash, batch.as_bytes());
    for row in observations {
        field(&mut hash, row.query.api.as_bytes());
        field(&mut hash, row.query.fields.as_bytes());
        hash.update((row.query.parameters.len() as u64).to_be_bytes());
        for (k, v) in &row.query.parameters {
            field(&mut hash, k.as_bytes());
            field(&mut hash, v.as_bytes());
        }
        field(&mut hash, row.producer_started.as_bytes());
        field(&mut hash, row.received_at.as_bytes());
        field(&mut hash, &row.bytes);
    }
    Receipt {
        sequence: 1,
        sha256: hex(hash),
    }
}
struct Captured(Option<ConfirmedDailyBatch>);
impl DailyEvidence for Captured {
    fn read_confirmed_batch(
        &mut self,
        binding: &DailyEvidenceBinding,
        _: &[DailyQuery],
        _: IoBudget,
    ) -> Result<ConfirmedDailyBatch> {
        self.0
            .take()
            .filter(|batch| *batch.binding == *binding)
            .ok_or_else(rejected)
    }
}
impl DailyArchive {
    pub fn open(directory: PathBuf, limit: usize) -> Result<Self> {
        if limit == 0 || !directory.is_dir() {
            return Err(rejected());
        }
        Ok(Self { directory, limit })
    }
    fn path(&self, version: &str, batch: &str) -> PathBuf {
        let mut hash = Sha256::new();
        field(&mut hash, version.as_bytes());
        field(&mut hash, batch.as_bytes());
        self.directory.join(format!("{}.batch", hex(hash)))
    }
    /// 按会话冻结策略复用外部持有的原确认，或采集并核验后原子发布新批次。
    pub async fn load<
        D: onlyalpha_wasm_host::io::TransportDriver,
        C: onlyalpha_wasm_host::io::IoClock,
    >(
        &mut self,
        session: &mut WasmSourceSession,
        request: &DayHistory,
        version: &str,
        batch: &str,
        confirmed: Option<&DailyEvidenceBinding>,
        driver: &mut D,
        clock: &C,
    ) -> Result<(DailyEvidenceBinding, DailyResult)> {
        use onlyalpha_wasm_host::source_plugin::{OperationRequest, OperationResult, SourceOutput};
        let budget = session.io_budget();
        let deadline = clock
            .monotonic_ns()
            .checked_add(budget.timeout_ns)
            .ok_or_else(rejected)?;
        let timeout = || Error::InvalidHostInput("TUSHARE_DAILY_CAPTURE_DEADLINE".into());
        let check_time = || {
            if clock.monotonic_ns() < deadline {
                Ok(())
            } else {
                Err(timeout())
            }
        };
        let utc_now = || {
            let utc = clock.received_at_ns();
            if utc < 0 {
                return Err(rejected());
            }
            onlyalpha_domain::time::OnlyTimestamp::from_unix_nanos(utc.into())
                .to_datetime()
                .map(|t| t.to_string())
                .map_err(|_| rejected())
        };
        let (_, policy) = session.historical_day_semantic()?.ok_or_else(rejected)?;
        if policy != HistoryPolicy::ForceRefresh {
            if let Some(binding) = confirmed {
                if binding.data_version != version || binding.batch_id != batch {
                    return Err(rejected());
                }
                check_time()?;
                let day = session.replay_day(request, &utc_now()?, binding, self)?;
                check_time()?;
                return Ok((binding.clone(), day));
            }
            if policy == HistoryPolicy::CacheOnly {
                return Err(Error::InvalidHostInput("TUSHARE_CACHE_MISS".into()));
            }
        }
        let queries = session.day_queries(request)?;
        if queries.len() > budget.requests as usize {
            return Err(rejected());
        }
        let mut originals = Vec::with_capacity(queries.len());
        let mut size = 0usize;
        for query in &queries {
            check_time()?;
            let mut op = session.start(
                OperationRequest::FetchDay(query.clone()),
                driver,
                clock,
                None,
            )?;
            let output = tokio::select! { biased;
                _=clock.until(deadline)=>return Err(timeout()),
                output=op.next()=>output?
            };
            check_time()?;
            let SourceOutput::Finished(OperationResult::RawDay(row)) = output else {
                return Err(rejected());
            };
            size = size
                .checked_add(row.bytes.len())
                .filter(|n| *n <= self.limit.min(budget.output_bytes))
                .ok_or_else(rejected)?;
            originals.push(row);
        }
        let confirmation = receipt(version, batch, &originals);
        let binding =
            Arc::new(session.bind_daily_evidence(request, version, batch, &confirmation)?);
        let prepared = ConfirmedDailyBatch {
            binding: binding.clone(),
            observations: originals
                .into_iter()
                .map(|observation| ConfirmedDailyObservation {
                    binding: binding.clone(),
                    observation,
                })
                .collect(),
        };
        let content = prepared.encode(self.limit)?;
        let day = session.replay_day(
            request,
            &utc_now()?,
            &binding,
            &mut Captured(Some(prepared)),
        )?;
        check_time()?;
        let dest = self.path(version, batch);
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let temp = self.directory.join(format!(
            ".capture-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)
            .map_err(|_| rejected())?;
        let result = (|| {
            output.write_all(&content).map_err(|_| rejected())?;
            output.sync_all().map_err(|_| rejected())?;
            // 在同一提交区内发布或撤销新建的目录项，避免重试采用尚未确认的文件。
            let directory = File::open(&self.directory).map_err(|_| rejected())?;
            directory.try_lock().map_err(|_| rejected())?;
            check_time()?;
            match fs::hard_link(&temp, &dest) {
                Ok(()) => {
                    let committed = directory
                        .sync_all()
                        .map_err(|_| rejected())
                        .and_then(|()| check_time());
                    if committed.is_err() {
                        fs::remove_file(&dest).map_err(|_| rejected())?;
                        directory.sync_all().map_err(|_| rejected())?;
                    }
                    committed
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if self.read_file(&dest)? != content {
                        return Err(rejected());
                    }
                    directory.sync_all().map_err(|_| rejected())?;
                    check_time()
                }
                Err(_) => Err(rejected()),
            }
        })();
        let _ = fs::remove_file(&temp);
        result?;
        Ok(((*binding).clone(), day))
    }
    fn read_file(&self, path: &std::path::Path) -> Result<Vec<u8>> {
        let source = File::open(path).map_err(|_| rejected())?;
        let metadata = source.metadata().map_err(|_| rejected())?;
        if !metadata.is_file() || metadata.len() > self.limit as u64 {
            return Err(rejected());
        }
        let mut bytes = Vec::new();
        source
            .take((self.limit as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| rejected())?;
        if bytes.len() > self.limit {
            return Err(rejected());
        }
        Ok(bytes)
    }
}
impl DailyEvidence for DailyArchive {
    fn read_confirmed_batch(
        &mut self,
        binding: &DailyEvidenceBinding,
        queries: &[DailyQuery],
        budget: IoBudget,
    ) -> Result<ConfirmedDailyBatch> {
        let bytes = self.read_file(&self.path(&binding.data_version, &binding.batch_id))?;
        let restored = ConfirmedDailyBatch::decode(&bytes, binding, self.limit)?;
        if restored
            .observations
            .iter()
            .map(|row| &row.observation.query)
            .ne(queries.iter())
        {
            return Err(rejected());
        }
        let total = restored.observations.iter().try_fold(0usize, |n, row| {
            if row.observation.bytes.len() > budget.response_bytes {
                return Err(rejected());
            }
            n.checked_add(row.observation.bytes.len())
                .filter(|n| *n <= budget.output_bytes)
                .ok_or_else(rejected)
        })?;
        if total > self.limit {
            return Err(rejected());
        }
        let actual = restored.observations.iter().map(|row| &row.observation);
        if receipt(&binding.data_version, &binding.batch_id, actual) != binding.confirmation {
            return Err(rejected());
        }
        Ok(restored)
    }
}
