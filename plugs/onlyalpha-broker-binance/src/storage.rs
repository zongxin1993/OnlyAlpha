//! 一个宿主实例独占持有 Broker Journal 和原始观察文件。跨重启重新验证记录与位置。
use onlyalpha_broker::{
    AppendIntent, Broker, Error as BrokerError, Journal, JournalPrefix, Record, Scope,
};
use onlyalpha_wasm_host::{
    Error, Result,
    broker_plugin::{
        BrokerObservation, BrokerObservationReader, BrokerObservationStore, WasmBrokerSession,
    },
};
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    rc::Rc,
};

fn corrupt() -> Error {
    Error::InvalidHostInput("BINANCE_DURABLE_RECORD".into())
}
fn journal_error() -> BrokerError {
    BrokerError::new("BINANCE_DURABLE_JOURNAL")
}
const ZERO: &str = "0000000000000000000000000000000000000000000000000000000000000000";
struct Log {
    dir: PathBuf,
    _lock: File,
    rows: u64,
    cap: u64,
    max_bytes: usize,
    uncertain: bool,
}
impl Log {
    fn open(dir: PathBuf, cap: u64, max_bytes: usize) -> Result<Self> {
        if cap == 0 || max_bytes == 0 {
            return Err(corrupt());
        }
        fs::create_dir_all(&dir).map_err(|_| corrupt())?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("owner.lock"))
            .map_err(|_| corrupt())?;
        lock.try_lock().map_err(|_| corrupt())?;
        let mut max = 0;
        let mut count = 0;
        for e in fs::read_dir(&dir).map_err(|_| corrupt())? {
            let e = e.map_err(|_| corrupt())?;
            let name = e.file_name();
            let name = name.to_str().ok_or_else(corrupt)?;
            if matches!(name, "owner.lock" | "pending") {
                continue;
            }
            let n = name.parse::<u64>().map_err(|_| corrupt())?;
            if n == 0
                || n > cap
                || format!("{n:020}") != name
                || !e.file_type().map_err(|_| corrupt())?.is_file()
            {
                return Err(corrupt());
            }
            max = max.max(n);
            count += 1;
        }
        if max != count {
            return Err(corrupt());
        }
        Ok(Self {
            dir,
            _lock: lock,
            rows: count,
            cap,
            max_bytes,
            uncertain: false,
        })
    }
    fn read(&self, n: u64) -> Result<Vec<u8>> {
        if self.uncertain || n == 0 || n > self.rows {
            return Err(corrupt());
        }
        let file = File::open(self.dir.join(format!("{n:020}"))).map_err(|_| corrupt())?;
        if file.metadata().map_err(|_| corrupt())?.len() > self.max_bytes as u64 {
            return Err(corrupt());
        }
        let mut out = Vec::new();
        file.take(self.max_bytes.saturating_add(1) as u64)
            .read_to_end(&mut out)
            .map_err(|_| corrupt())?;
        if out.len() > self.max_bytes {
            return Err(corrupt());
        }
        Ok(out)
    }
    fn append(&mut self, n: u64, data: &[u8]) -> Result<()> {
        if self.uncertain
            || n != self.rows.checked_add(1).ok_or_else(corrupt)?
            || n > self.cap
            || data.len() > self.max_bytes
        {
            return Err(corrupt());
        }
        let pending = self.dir.join("pending");
        match fs::remove_file(&pending) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(corrupt()),
        }
        let mut f = File::create_new(&pending).map_err(|_| corrupt())?;
        f.write_all(data)
            .and_then(|_| f.sync_all())
            .map_err(|_| corrupt())?;
        self.uncertain = true;
        // Linking an already fsynced file publishes exactly once and never replaces an existing record.
        fs::hard_link(&pending, self.dir.join(format!("{n:020}"))).map_err(|_| corrupt())?;
        fs::remove_file(pending)
            .and_then(|_| File::open(&self.dir)?.sync_all())
            .map_err(|_| corrupt())?;
        self.rows = n;
        self.uncertain = false;
        Ok(())
    }
}
#[derive(Clone)]
pub struct FileJournal(Rc<RefCell<JournalState>>);
struct JournalState {
    scope: Scope,
    log: Log,
    head: Option<Record>,
}
impl FileJournal {
    fn open(dir: PathBuf, scope: Scope, cap: u64, max_bytes: usize) -> Result<Self> {
        let log = Log::open(dir, cap, max_bytes)?;
        let head = if log.rows > 0 {
            Some(Self::decode(&log.read(log.rows)?)?)
        } else {
            None
        };
        Ok(Self(Rc::new(RefCell::new(JournalState {
            scope,
            log,
            head,
        }))))
    }
    fn decode(data: &[u8]) -> Result<Record> {
        let n = data.len();
        let limits = onlyalpha_json::JsonLimits {
            max_input_bytes: n,
            max_output_bytes: n,
            max_depth: 127,
            max_nodes: n,
            max_object_members: n,
            max_errors: 1,
            max_number_bytes: n,
            max_abs_exponent: None,
        };
        let row = onlyalpha_json::parse_value_with_work_limit(data, &limits, n.saturating_mul(16))
            .map_err(|_| corrupt())?;
        Record::decode(&row).map_err(|_| corrupt())
    }
}
impl Journal for FileJournal {
    fn records(&self) -> std::result::Result<Vec<Record>, BrokerError> {
        let s = self.0.try_borrow().map_err(|_| journal_error())?;
        (1..=s.log.rows)
            .map(|n| {
                s.log
                    .read(n)
                    .and_then(|b| Self::decode(&b))
                    .map_err(|_| journal_error())
            })
            .collect()
    }
    fn append(&mut self, intent: &AppendIntent) -> std::result::Result<(), BrokerError> {
        let mut s = self.0.try_borrow_mut().map_err(|_| journal_error())?;
        let row = Record::new(intent);
        let v = row.record();
        let previous = s
            .head
            .as_ref()
            .and_then(|r| r.record()["hash"].as_str().map(str::to_owned))
            .unwrap_or_else(|| ZERO.into());
        if v["scope"] != s.scope.record() || v["previous"] != previous {
            return Err(journal_error());
        }
        let n = v["sequence"].as_u64().ok_or_else(journal_error)?;
        let data = serde_json::to_vec(&v).map_err(|_| journal_error())?;
        s.log.append(n, &data).map_err(|_| journal_error())?;
        s.head = Some(row);
        Ok(())
    }
    fn matches_current_head(&self, head: &JournalPrefix) -> std::result::Result<bool, BrokerError> {
        let s = self.0.try_borrow().map_err(|_| journal_error())?;
        Ok(!s.log.uncertain && head.matches_last_record(s.head.as_ref()))
    }
}
pub struct FileObservations {
    log: Log,
    reader: BrokerObservationReader,
    journal: FileJournal,
    broker: Broker,
    binding: Option<String>,
    head: String,
}
impl FileObservations {
    fn read_row(&mut self, n: u64) -> Result<BrokerObservation> {
        let row = self.reader.decode(
            &self.log.read(n)?,
            self.log.max_bytes,
            &mut self.broker,
            &self.journal,
        )?;
        if row.receipt.sequence != n {
            return Err(corrupt());
        }
        Ok(row)
    }
}
impl BrokerObservationStore for FileObservations {
    fn length(&mut self, binding: &str) -> Result<u64> {
        if self.log.uncertain || self.binding.as_deref().is_some_and(|id| id != binding) {
            return Err(corrupt());
        }
        Ok(self.log.rows)
    }
    fn read(&mut self, binding: &str, n: u64) -> Result<BrokerObservation> {
        self.length(binding)?;
        let row = self.read_row(n)?;
        if row.binding != binding {
            return Err(corrupt());
        }
        Ok(row)
    }
    fn append(&mut self, row: &BrokerObservation) -> Result<()> {
        self.length(&row.binding)?;
        if row.previous != self.head {
            return Err(corrupt());
        }
        let bytes = row.encode(self.log.max_bytes)?;
        self.reader
            .decode(&bytes, self.log.max_bytes, &mut self.broker, &self.journal)?;
        self.log.append(row.receipt.sequence, &bytes)?;
        self.head = row.receipt.sha256.clone();
        self.binding = Some(row.binding.clone());
        Ok(())
    }
}
pub fn open(
    session: &WasmBrokerSession,
    root: &Path,
    max_records: u64,
    max_record_bytes: usize,
    pending_facts: usize,
) -> Result<(FileJournal, FileObservations)> {
    let journal = FileJournal::open(
        root.join("journal"),
        session.scope().clone(),
        max_records,
        max_record_bytes,
    )?;
    let broker =
        Broker::recover(session.scope().clone(), &journal, pending_facts).map_err(|_| corrupt())?;
    let mut store = FileObservations {
        log: Log::open(root.join("observations"), max_records, max_record_bytes)?,
        reader: session.observation_reader(),
        journal: journal.clone(),
        broker,
        binding: None,
        head: ZERO.into(),
    };
    for n in 1..=store.log.rows {
        let row = store.read_row(n)?;
        if row.previous != store.head {
            return Err(corrupt());
        }
        store.head = row.receipt.sha256;
        store.binding = Some(row.binding)
    }
    Ok((journal, store))
}
