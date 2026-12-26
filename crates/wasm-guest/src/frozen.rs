//! Versioned, bounded frozen-source guest ABI shared by independently installed worlds.
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar};
use onlyalpha_json::{Value, encode_record, parse_record};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub type Result<T> = std::result::Result<T, String>;
pub const PAGE_ROWS: u16 = 8;
pub const MAX_ROWS: usize = 1440;
pub const MAX_ORIGINAL_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct Request {
    pub instrument: String,
    pub minutes: u16,
    pub start_ms: i64,
    pub end_ms: i64,
}

impl Request {
    pub fn count(&self) -> Result<usize> {
        let stride = i64::from(self.minutes) * 60_000;
        let duration = self
            .end_ms
            .checked_sub(self.start_ms)
            .ok_or("window overflow")?;
        if self.instrument.is_empty()
            || self.instrument.len() > 128
            || stride == 0
            || self.start_ms < 0
            || duration <= 0
            || duration % stride != 0
        {
            return Err("invalid frozen history request".into());
        }
        let count = usize::try_from(duration / stride).map_err(|_| "window overflow")?;
        if count > MAX_ROWS {
            return Err("window row limit".into());
        }
        Ok(count)
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
pub fn digest(value: &Value) -> Result<String> {
    Ok(sha256(
        &encode_record(value, 16_384).map_err(|_| "canonical record limit")?,
    ))
}
pub fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| format!("invalid {name}"))
}
pub fn exact(value: &Value, names: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == names.len() && names.iter().all(|k| o.contains_key(*k)))
}
pub fn pins(value: &Value) -> Result<&onlyalpha_json::Map<String, Value>> {
    value["objects"]
        .as_object()
        .filter(|o| {
            !o.is_empty()
                && o.len() <= 8
                && o.iter().all(|(k, v)| {
                    !k.is_empty() && k.len() <= 64 && v.as_str().is_some_and(valid_sha)
                })
        })
        .ok_or_else(|| "invalid original manifest".into())
}
pub trait FrozenReader: Sized {
    const PLUGIN: &'static str;
    const VERSION: &'static str;
    fn profile(config: &Value) -> Result<Value>;
    fn open(
        config: &Value,
        request: &Request,
        objects: BTreeMap<String, Vec<u8>>,
    ) -> Result<(Self, Value)>;
    fn rows(&mut self, offset: usize, count: usize) -> Result<Vec<(String, OnlyBar)>>;
}

/// 冻结组件公用的有界分页。参考行须由独立的 reference world 导出。
pub trait FrozenPages: Sized {
    const PLUGIN: &'static str;
    const VERSION: &'static str;
    fn profile(config: &Value) -> Result<Value>;
    fn open_pages(
        config: &Value,
        request: &Request,
        objects: BTreeMap<String, Vec<u8>>,
    ) -> Result<(Self, Value, usize)>;
    fn read_rows(&mut self, offset: usize, count: usize) -> Result<Vec<(String, String)>>;
}

impl<R: FrozenReader> FrozenPages for R {
    const PLUGIN: &'static str = R::PLUGIN;
    const VERSION: &'static str = R::VERSION;
    fn profile(config: &Value) -> Result<Value> {
        R::profile(config)
    }
    fn open_pages(
        config: &Value,
        request: &Request,
        objects: BTreeMap<String, Vec<u8>>,
    ) -> Result<(Self, Value, usize)> {
        let (reader, provenance) = R::open(config, request, objects)?;
        Ok((reader, provenance, request.count()?))
    }
    fn read_rows(&mut self, offset: usize, count: usize) -> Result<Vec<(String, String)>> {
        Ok(self
            .rows(offset, count)?
            .into_iter()
            .map(|(id, bar)| (id, bar.to_record().to_string()))
            .collect())
    }
}

pub struct Session<R> {
    pub config: Value,
    reader: Option<R>,
    binding: String,
    ordinal: u32,
    offset: usize,
    total: usize,
}
impl<R: FrozenPages> Session<R> {
    pub fn create(body: &str) -> Result<(Self, String)> {
        let config = parse_record(body.as_bytes(), 32_768).map_err(|_| "invalid configuration")?;
        pins(&config)?;
        let profile = R::profile(&config)?;
        Ok((
            Self {
                config,
                reader: None,
                binding: String::new(),
                ordinal: 0,
                offset: 0,
                total: 0,
            },
            profile.to_string(),
        ))
    }
    pub fn begin(
        &mut self,
        request: Request,
        binding: String,
        originals: Vec<(String, String, Vec<u8>)>,
    ) -> Result<String> {
        if self.reader.is_some() || !valid_sha(&binding) {
            return Err("invalid binding".into());
        }
        let expected = pins(&self.config)?;
        if originals.len() != expected.len() {
            return Err("original manifest mismatch".into());
        }
        let mut objects = BTreeMap::new();
        let mut size = 0usize;
        for (role, pin, bytes) in originals {
            size = size
                .checked_add(bytes.len())
                .ok_or("original size overflow")?;
            if bytes.is_empty()
                || size > MAX_ORIGINAL_BYTES
                || expected.get(&role).and_then(Value::as_str) != Some(&pin)
                || sha256(&bytes) != pin
                || objects.insert(role, bytes).is_some()
            {
                return Err("original identity mismatch".into());
            }
        }
        let maximum = request.count()?;
        let (reader, provenance, total) = R::open_pages(&self.config, &request, objects)?;
        if total == 0 || total > maximum {
            return Err("invalid frozen row count".into());
        }
        self.total = total;
        self.binding = binding;
        self.reader = Some(reader);
        Ok(provenance.to_string())
    }
    pub fn page(
        &mut self,
        binding: &str,
        ordinal: u32,
        limit: u16,
    ) -> Result<(Vec<(String, String)>, bool)> {
        if binding != self.binding
            || ordinal != self.ordinal
            || limit == 0
            || limit > PAGE_ROWS
            || self.offset >= self.total
        {
            return Err("frozen page sequence".into());
        }
        let count = usize::from(limit).min(self.total - self.offset);
        let rows = self
            .reader
            .as_mut()
            .ok_or("reader unavailable")?
            .read_rows(self.offset, count)?;
        if rows.len() != count {
            return Err("incomplete frozen page".into());
        }
        self.offset += count;
        self.ordinal += 1;
        Ok((rows, self.offset == self.total))
    }
}

#[macro_export]
macro_rules! implement_frozen_history {
    ($reader:ty) => {
        $crate::implement_frozen_history!($reader, bar);
    };
    ($reader:ty, $field:ident) => {
        struct Guest;
        use $crate::frozen::{FrozenPages, Request, Session};
        std::thread_local! {
            static SESSION: std::cell::RefCell<Option<Session<$reader>>> = const { std::cell::RefCell::new(None) };
        }
        impl history::Guest for Guest {
            fn metadata() -> (String,String) {
                (<$reader>::PLUGIN.into(),<$reader>::VERSION.into())
            }
            fn validate_configuration(body:String)->bool { Session::<$reader>::create(&body).is_ok() }
            fn create(body:String)->Result<String,String> {
                let (session, profile)=Session::<$reader>::create(&body)?;
                SESSION.with(|s| *s.borrow_mut()=Some(session));
                Ok(profile)
            }
            fn begin(request:history::HistoryRequest,binding:String,originals:Vec<history::Original>)->Result<String,String>{
                SESSION.with(|s| s.borrow_mut().as_mut().ok_or("session missing")?.begin(
                    Request{instrument:request.instrument,minutes:request.minutes,start_ms:request.start_ms,end_ms:request.end_ms},
                    binding,originals.into_iter().map(|o|(o.role,o.sha256,o.bytes)).collect()))
            }
            fn read_page(binding:String,ordinal:u32,limit:u16)->Result<history::Page,String>{
                let (rows,complete)=SESSION.with(|s|s.borrow_mut().as_mut().ok_or("session missing")?.page(&binding,ordinal,limit))?;
                Ok(history::Page{binding,ordinal,complete,observations:rows.into_iter().map(|(fact_id,body)|history::Observation{fact_id,$field:body}).collect()})
            }
        }
    }
}

#[macro_export]
macro_rules! export_frozen_component {
    ($reader:ty) => {
        use $crate::frozen_execution::exports::onlyalpha::provider::frozen_history as history;
        $crate::implement_frozen_history!($reader);
        $crate::frozen_execution::export!(Guest with_types_in $crate::frozen_execution);
    }
}
#[macro_export]
macro_rules! export_frozen_verifier {
    ($reader:ty) => {
        use $crate::frozen_verification::exports::onlyalpha::provider::frozen_verification as history;
        $crate::implement_frozen_history!($reader);
        $crate::frozen_verification::export!(Guest with_types_in $crate::frozen_verification);
    }
}

#[macro_export]
macro_rules! export_frozen_reference {
    ($reader:ty) => {
        use $crate::frozen_reference::exports::onlyalpha::provider::frozen_reference_history as history;
        $crate::implement_frozen_history!($reader, source_row);
        $crate::frozen_reference::export!(Guest with_types_in $crate::frozen_reference);
    }
}

#[macro_export]
macro_rules! export_frozen_reference_verifier {
    ($reader:ty) => {
        use $crate::frozen_reference_verification::exports::onlyalpha::provider::frozen_reference_verification as history;
        $crate::implement_frozen_history!($reader, source_row);
        $crate::frozen_reference_verification::export!(Guest with_types_in $crate::frozen_reference_verification);
    }
}
