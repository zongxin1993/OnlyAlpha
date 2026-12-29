use super::{Error, boundary, err, fields, hash, sha};
use crate::{ResearchPanel, research::Cohort};
use onlyalpha_clock::BigInt;
use onlyalpha_domain::{
    base::OnlyDomainModel, identifiers::OnlyInstrumentId, market::OnlyBar, time::OnlyTimestamp,
    value::OnlyPrice,
};
use onlyalpha_market_data::observations::FrozenMarketObservations;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

#[path = "minute_replay.rs"]
mod minute_replay;
pub use minute_replay::{MinuteReplay, MinuteReplayCursor, PagedMinuteReplay};
pub(super) use minute_replay::{MinuteView, SharedMinuteCursor};

const PAGE: usize = 1440;
const MINUTE_NS: i64 = 60_000_000_000;
const FLAT_ROWS: usize = 65_536;
// 大窗口仅适用于非负 i64 纳秒范围内连续的原生一分钟柱。
const MINUTE_ROWS: u64 = (i64::MAX / MINUTE_NS) as u64;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    record: Value,
}
impl Source {
    pub fn new(
        id: &str,
        snapshot: &str,
        binding: &str,
        data_version: &str,
        priority: u32,
        rows: u64,
    ) -> Result<Self, Error> {
        for s in [id, snapshot, binding] {
            sha(s)?;
        }
        version(data_version)?;
        if rows > MINUTE_ROWS {
            return Err(err("SOURCE_BOUND"));
        }
        Ok(Self {
            record: json!({"schema_version":if rows>FLAT_ROWS as u64 {2}else{1},"source":id,"snapshot":snapshot,"dataset_binding":binding,"data_version":data_version,"priority":priority,"rows":rows}),
        })
    }
    pub fn id(&self) -> &str {
        self.record["source"].as_str().expect("validated")
    }
    pub fn record(&self) -> Value {
        self.record.clone()
    }
    fn from_record(v: &Value) -> Result<Self, Error> {
        fields(
            v,
            &[
                "schema_version",
                "source",
                "snapshot",
                "dataset_binding",
                "data_version",
                "priority",
                "rows",
            ],
        )?;
        let text = |k: &str| v[k].as_str().ok_or_else(|| err("SOURCE"));
        let s = Self::new(
            text("source")?,
            text("snapshot")?,
            text("dataset_binding")?,
            text("data_version")?,
            u32::try_from(v["priority"].as_u64().ok_or_else(|| err("PRIORITY"))?)
                .map_err(|_| err("PRIORITY"))?,
            v["rows"].as_u64().ok_or_else(|| err("ROWS"))?,
        )?;
        if s.record != *v {
            return Err(err("SOURCE_CANONICAL"));
        }
        Ok(s)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketInput {
    source: Arc<str>,
    sequence: u64,
    data_version: Arc<str>,
    bar: OnlyBar,
}
impl MarketInput {
    pub fn new(
        source: &str,
        sequence: u64,
        data_version: &str,
        bar: OnlyBar,
    ) -> Result<Self, Error> {
        sha(source)?;
        version(data_version)?;
        Self::from_source(source.into(), sequence, data_version.into(), bar)
    }
    fn from_source(
        source: Arc<str>,
        sequence: u64,
        data_version: Arc<str>,
        bar: OnlyBar,
    ) -> Result<Self, Error> {
        if sequence == 0
            || sequence > MINUTE_ROWS
            || !bar.is_closed()
            || bar.ts_event() != bar.bar_end()
            || *bar.revision() != 0.into()
            || bar.adjustment_type() != &onlyalpha_domain::enums::OnlyAdjustmentType::Raw
            || bar.ts_init() < bar.ts_event()
        {
            return Err(err("MARKET_INPUT"));
        }
        Ok(Self {
            source,
            sequence,
            data_version,
            bar,
        })
    }
    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn data_version(&self) -> &str {
        &self.data_version
    }
    pub fn bar(&self) -> &OnlyBar {
        &self.bar
    }
    pub fn event_ns(&self) -> BigInt {
        OnlyTimestamp::from_datetime(*self.bar.ts_event()).to_unix_nanos()
    }
    /// First proved observation of the original closed bar.
    pub fn visible_ns(&self) -> BigInt {
        OnlyTimestamp::from_datetime(*self.bar.ts_init()).to_unix_nanos()
    }
    /// A causal opening view deliberately contains no high, low, close or volume.
    pub fn opening(&self) -> OpeningInput {
        let time = OnlyTimestamp::from_datetime(*self.bar.bar_start());
        let mut record = json!({
            "schema_version": 1, "source": self.source(), "sequence": self.sequence,
            "data_version": self.data_version(), "instrument_id": self.bar.instrument_id().to_record(),
            "open": self.bar.open().to_record(), "time": time.to_record(),
            "trading_day": self.bar.trading_day().to_string(),
        });
        record["input_identity"] = json!(hash(&record));
        OpeningInput {
            record,
            event_ns: time.to_unix_nanos(),
            instrument: self.bar.instrument_id().clone(),
            open: self.bar.open().clone(),
        }
    }
    pub fn record(&self) -> Value {
        let mut record = json!({"schema_version":1,"source":self.source(),"sequence":self.sequence,"data_version":self.data_version()});
        record["bar"] = self.bar.to_record();
        record
    }
    pub fn identity(&self) -> String {
        hash(&self.record())
    }
    fn from_record(v: &Value) -> Result<Self, Error> {
        fields(
            v,
            &[
                "schema_version",
                "source",
                "sequence",
                "data_version",
                "bar",
            ],
        )?;
        let s = Self::new(
            v["source"].as_str().ok_or_else(|| err("SOURCE"))?,
            v["sequence"].as_u64().ok_or_else(|| err("SEQUENCE"))?,
            v["data_version"]
                .as_str()
                .ok_or_else(|| err("DATA_VERSION"))?,
            boundary(OnlyBar::from_record(&v["bar"]))?,
        )?;
        if s.record() != *v {
            return Err(err("MARKET_CANONICAL"));
        }
        Ok(s)
    }
}

fn ohlcv(bar: &OnlyBar) -> [(&'static str, &onlyalpha_domain::numeric::OnlyDecimal); 5] {
    [
        ("open", bar.open().value()),
        ("high", bar.high().value()),
        ("low", bar.low().value()),
        ("close", bar.close().value()),
        ("volume", bar.volume().value()),
    ]
}

fn append_values(cohort: &mut Cohort, bar: &OnlyBar) -> Result<(), Error> {
    for (field, value) in ohlcv(bar) {
        cohort
            .entry(field.into())
            .or_default()
            .push(Some(boundary(value.to_string().parse())?));
    }
    Ok(())
}

fn minute_input_pin(source: &Source, pages: &[String]) -> String {
    hash(&json!([
        "ONLYALPHA_MINUTE_INPUT_PAGES_V1",
        source.record(),
        pages
    ]))
}

fn check_minute_rows(
    source: &Source,
    rows: &[MarketInput],
    first_type: &onlyalpha_domain::market::OnlyBarType,
    mut start: i64,
    offset: usize,
) -> Result<(), Error> {
    if start < 0
        || start % MINUTE_NS != 0
        || first_type.semantic()
            != &boundary(onlyalpha_domain::market::OnlyBarSemantic::fixed_duration(
                1.into(),
                None,
            ))?
    {
        return Err(err("CALLBACK_SAMPLE_WINDOW"));
    }
    // 按全窗序号核对原序，跨页不重置时钟，也不能通过排序或去重掩盖缺口。
    for (i, f) in rows.iter().enumerate() {
        let end = start
            .checked_add(MINUTE_NS)
            .ok_or_else(|| err("CALLBACK_INPUT_TIME"))?;
        if f.source() != source.id()
            || source.record["data_version"] != f.data_version()
            || f.sequence() != (offset + i) as u64 + 1
            || f.bar().bar_type() != first_type
            || OnlyTimestamp::from_datetime(*f.bar().bar_start()).unix_nanos()
                != &BigInt::from(start)
            || f.event_ns() != BigInt::from(end)
            || f.visible_ns() != f.event_ns()
        {
            return Err(err("SOURCE_ORDER_OR_GAP"));
        }
        start = end;
    }
    Ok(())
}
/// Immutable opening projection of an admitted closed occurrence. No closed values are exposed.
#[derive(Clone, Debug)]
pub struct OpeningInput {
    record: Value,
    event_ns: BigInt,
    instrument: OnlyInstrumentId,
    open: OnlyPrice,
}
impl OpeningInput {
    pub(super) fn projection(&self) -> &Value {
        &self.record
    }

    pub fn source(&self) -> &str {
        self.record["source"].as_str().expect("derived source")
    }
    pub fn sequence(&self) -> u64 {
        self.record["sequence"].as_u64().expect("derived sequence")
    }
    pub fn instrument_id(&self) -> &OnlyInstrumentId {
        &self.instrument
    }
    pub fn price(&self) -> &OnlyPrice {
        &self.open
    }
    pub fn event_ns(&self) -> BigInt {
        self.event_ns.clone()
    }
    pub fn identity(&self) -> String {
        self.record["input_identity"]
            .as_str()
            .expect("derived identity")
            .into()
    }
    pub fn record(&self) -> Value {
        self.record.clone()
    }
}
#[derive(Clone, Debug)]
pub struct Inputs {
    sources: Vec<Source>,
    records: Arc<Vec<MarketInput>>,
    // 来源和有序原件在构造后不可变，克隆共享同一份派生摘要，不从外部记录导入。
    fingerprint: Arc<OnceLock<String>>,
}
impl Inputs {
    pub fn new(mut sources: Vec<Source>, facts: Vec<MarketInput>) -> Result<Self, Error> {
        if sources
            .iter()
            .any(|source| source.record["schema_version"] == 2)
        {
            let [source] = sources.as_slice() else {
                return Err(err("INPUT_BOUND"));
            };
            if source.record["rows"] != facts.len() {
                return Err(err("SOURCE_COMPLETENESS"));
            }
            let first = facts
                .first()
                .ok_or_else(|| err("SOURCE_COMPLETENESS"))?
                .bar();
            let start =
                i64::try_from(OnlyTimestamp::from_datetime(*first.bar_start()).unix_nanos())
                    .map_err(|_| err("CALLBACK_INPUT_TIME"))?;
            check_minute_rows(source, &facts, first.bar_type(), start, 0)?;
            return Ok(Self {
                sources,
                records: Arc::new(facts),
                fingerprint: Arc::default(),
            });
        }
        if sources.is_empty() || sources.len() > 64 || facts.len() > 131072 {
            return Err(err("INPUT_BOUND"));
        }
        sources.sort_by_key(|s| s.id().to_owned());
        let mut by_source = BTreeMap::new();
        for s in &sources {
            if by_source.insert(s.id().to_owned(), s).is_some() {
                return Err(err("DUPLICATE_SOURCE"));
            }
        }
        let mut unique = BTreeMap::new();
        for f in facts {
            let s = by_source
                .get(f.source())
                .ok_or_else(|| err("FOREIGN_SOURCE"))?;
            if s.record["data_version"] != f.data_version() {
                return Err(err("DATA_VERSION"));
            }
            let key = (f.source.clone(), f.sequence);
            match unique.entry(key) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(f);
                }
                std::collections::btree_map::Entry::Occupied(entry) => {
                    if entry.get().record() != f.record() {
                        return Err(err("CONFLICTING_INPUT"));
                    }
                }
            }
        }
        let mut records: Vec<_> = unique.into_values().collect();
        if records.len() > 65536 {
            return Err(err("INPUT_BOUND"));
        }
        // 事件时刻是首排序键。严格递增时次级键不参与比较，同刻或乱序仍按完整规则排序。
        if !records
            .windows(2)
            .all(|pair| pair[0].bar.ts_event() < pair[1].bar.ts_event())
        {
            // BAR is the only admitted family. Exact semantic BarType precedes declared Source priority.
            records.sort_by_key(|f| {
                (
                    f.event_ns(),
                    f.bar.instrument_id().to_string(),
                    onlyalpha_json::compact_text(&f.bar.bar_type().to_record()),
                    by_source[f.source()].record["priority"]
                        .as_u64()
                        .expect("priority"),
                    f.source.clone(),
                    f.sequence,
                    f.identity(),
                )
            });
        }
        let mut counts = BTreeMap::<Arc<str>, u64>::new();
        for f in &records {
            let count = counts.entry(f.source.clone()).or_default();
            *count += 1;
            if f.sequence != *count {
                return Err(err("SOURCE_ORDER_OR_GAP"));
            }
        }
        for s in &sources {
            if counts.get(s.id()).copied().unwrap_or(0) != s.record["rows"].as_u64().expect("rows")
            {
                return Err(err("SOURCE_COMPLETENESS"));
            }
        }
        Ok(Self {
            sources,
            records: Arc::new(records),
            fingerprint: Arc::default(),
        })
    }
    pub(crate) fn matches_snapshot(&self, snapshot: &str) -> bool {
        self.sources
            .iter()
            .all(|source| source.record["snapshot"] == snapshot)
    }
    pub fn records(&self) -> &[MarketInput] {
        &self.records
    }
    pub fn record(&self) -> Value {
        if self.records.len() > FLAT_ROWS {
            let mut record = json!({"schema_version":2,"sources":[self.sources[0].record()]});
            record["pages"] = Value::Array(
                self.records
                    .chunks(PAGE)
                    .map(|rows| Value::Array(rows.iter().map(MarketInput::record).collect()))
                    .collect(),
            );
            return record;
        }
        let mut record = json!({"schema_version":1,"sources":self.sources.iter().map(Source::record).collect::<Vec<_>>()});
        record["records"] = Value::Array(self.records.iter().map(MarketInput::record).collect());
        record
    }
    pub fn fingerprint(&self) -> String {
        self.fingerprint
            .get_or_init(|| self.compute_fingerprint())
            .clone()
    }
    fn compute_fingerprint(&self) -> String {
        if self.records.len() > FLAT_ROWS {
            let pages = self
                .records
                .chunks(PAGE)
                .map(|rows| {
                    hash(&Value::Array(
                        rows.iter().map(MarketInput::record).collect(),
                    ))
                })
                .collect::<Vec<_>>();
            return minute_input_pin(&self.sources[0], &pages);
        }
        hash(&self.record())
    }
    pub fn from_record(v: &Value) -> Result<Self, Error> {
        if v["schema_version"] == 2 {
            fields(v, &["schema_version", "sources", "pages"])?;
            let [raw] = v["sources"]
                .as_array()
                .ok_or_else(|| err("SOURCES"))?
                .as_slice()
            else {
                return Err(err("SOURCES"));
            };
            let source = Source::from_record(raw)?;
            let n = usize::try_from(source.record["rows"].as_u64().ok_or_else(|| err("ROWS"))?)
                .map_err(|_| err("ROWS"))?;
            let pages = v["pages"].as_array().ok_or_else(|| err("INPUT_FORMAT"))?;
            if n <= FLAT_ROWS || pages.len() != n.div_ceil(PAGE) {
                return Err(err("INPUT_FORMAT"));
            }
            let mut facts = Vec::new();
            for page in pages {
                let rows = page
                    .as_array()
                    .filter(|r| r.len() == PAGE.min(n - facts.len()))
                    .ok_or_else(|| err("INPUT_FORMAT"))?;
                onlyalpha_json::measure(page, 128 << 20).map_err(|_| err("INPUT_BOUND"))?;
                facts
                    .try_reserve(rows.len())
                    .map_err(|_| err("INPUT_BOUND"))?;
                for row in rows {
                    facts.push(MarketInput::from_record(row)?);
                }
            }
            return Self::new(vec![source], facts);
        }
        fields(v, &["schema_version", "sources", "records"])?;
        if v["schema_version"] != 1 || onlyalpha_json::compact_len(v) > 128 * 1024 * 1024 {
            return Err(err("INPUT_FORMAT"));
        }
        let sources = v["sources"]
            .as_array()
            .ok_or_else(|| err("SOURCES"))?
            .iter()
            .map(Source::from_record)
            .collect::<Result<Vec<_>, _>>()?;
        let records = v["records"]
            .as_array()
            .ok_or_else(|| err("RECORDS"))?
            .iter()
            .map(MarketInput::from_record)
            .collect::<Result<Vec<_>, _>>()?;
        let result = Self::new(sources, records)?;
        if result.record() != *v {
            return Err(err("INPUT_CANONICAL"));
        }
        Ok(result)
    }
}

pub struct SingleInstrumentReplay {
    pub(super) inputs: Inputs,
    pub(super) panel: ResearchPanel,
    pub(super) initial_ns: i64,
    pub(super) start_ns: i64,
    pub(super) end_ns: i64,
    pub(super) report_window: Option<[i64; 2]>,
}

impl SingleInstrumentReplay {
    /// Assemble the declared report window from the original closed Bars in a verified cut.
    /// Revisions remain queryable on the cut and cannot enter trading replay.
    pub fn from_frozen_bars(
        mut source: Source,
        observations: &FrozenMarketObservations,
        sample_start: &OnlyTimestamp,
        sample_end: &OnlyTimestamp,
        visible_through: &OnlyTimestamp,
    ) -> Result<Self, Error> {
        let bars = observations
            .original_bars_through(visible_through)
            .map_err(|_| err("CALLBACK_INPUT_VISIBILITY_ORDER"))?;
        source.record["dataset_binding"] = json!(hash(&json!([
            "FROZEN_BAR_OBSERVATIONS_V1",
            source.record["dataset_binding"],
            observations.fingerprint(),
        ])));
        Self::new_for_window(source, bars, sample_start, sample_end)
    }

    /// Assemble a replay whose report bounds come from the frozen run input.
    /// The supplied bars must cover the declared window exactly, without warmup or gaps.
    pub fn new_for_window(
        source: Source,
        bars: Vec<OnlyBar>,
        sample_start: &OnlyTimestamp,
        sample_end: &OnlyTimestamp,
    ) -> Result<Self, Error> {
        Self::try_for_window(source, bars.into_iter().map(Ok), sample_start, sample_end)
    }

    /// 从已冻结、按原序逐条解码的柱构造同一个回放面板。首个读取错误立即中止。
    /// 行数、连续性、可见顺序和样本区间仍由 Runtime 逐项核对。
    pub fn try_for_window(
        source: Source,
        bars: impl Iterator<Item = Result<OnlyBar, Error>>,
        sample_start: &OnlyTimestamp,
        sample_end: &OnlyTimestamp,
    ) -> Result<Self, Error> {
        let end_ns =
            i64::try_from(sample_end.unix_nanos()).map_err(|_| err("CALLBACK_INPUT_TIME"))?;
        if sample_start >= sample_end {
            return Err(err("CALLBACK_SAMPLE_WINDOW"));
        }
        let mut replay = Self::assemble(source, bars, sample_start, true)?;
        if replay.initial_ns != replay.start_ns || replay.end_ns != end_ns {
            return Err(err("CALLBACK_SAMPLE_WINDOW"));
        }
        replay.report_window = Some([replay.start_ns, end_ns]);
        Ok(replay)
    }

    pub fn new(
        source: Source,
        bars: Vec<OnlyBar>,
        sample_start: &OnlyTimestamp,
    ) -> Result<Self, Error> {
        Self::assemble(source, bars.into_iter().map(Ok), sample_start, false)
    }

    fn assemble(
        source: Source,
        mut bars: impl Iterator<Item = Result<OnlyBar, Error>>,
        sample_start: &OnlyTimestamp,
        contiguous: bool,
    ) -> Result<Self, Error> {
        let first = bars.next().ok_or_else(|| err("CALLBACK_INPUT_BINDING"))??;
        let instrument = first.instrument_id().clone();
        let semantic = first.bar_type().semantic().clone();
        let initial_ns =
            i64::try_from(OnlyTimestamp::from_datetime(*first.bar_start()).unix_nanos())
                .map_err(|_| err("CALLBACK_INPUT_TIME"))?;
        let start_ns =
            i64::try_from(sample_start.unix_nanos()).map_err(|_| err("CALLBACK_INPUT_TIME"))?;
        let sample_start = boundary(sample_start.to_datetime_exact())?;
        let mut warmup = None;
        let snapshot = source.record["snapshot"]
            .as_str()
            .expect("validated snapshot");
        let version = source.record["data_version"]
            .as_str()
            .expect("validated data version");
        let id: Arc<str> = source.id().into();
        let version: Arc<str> = version.into();
        let count = usize::try_from(source.record["rows"].as_u64().expect("validated"))
            .map_err(|_| err("SOURCE_BOUND"))?;
        let mut axis = Vec::new();
        let mut cohort = Cohort::new();
        let mut facts = Vec::<MarketInput>::new();
        // 来源行数只用于核对，不按未经读取的声明一次申请整窗。
        for (row, bar) in std::iter::once(Ok(first)).chain(bars).enumerate() {
            let bar = bar?;
            if row >= count {
                return Err(err("SOURCE_COMPLETENESS"));
            }
            if bar.instrument_id() != &instrument || bar.bar_type().semantic() != &semantic {
                return Err(err("CALLBACK_INPUT_BINDING"));
            }
            if let Some(previous) = facts.last().map(MarketInput::bar) {
                if contiguous && previous.bar_end() != bar.bar_start() {
                    return Err(err("CALLBACK_SAMPLE_WINDOW"));
                }
                if previous.bar_end() > bar.bar_start() {
                    return Err(err("CALLBACK_INPUT_BINDING"));
                }
                if previous.ts_init() >= bar.ts_init() {
                    return Err(err("CALLBACK_INPUT_VISIBILITY_ORDER"));
                }
            }
            if bar.bar_start() == &sample_start && warmup.is_none() {
                warmup = Some(row);
            }
            if facts.len() == facts.capacity() {
                let additional = (count - row).min(facts.capacity().max(PAGE));
                facts
                    .try_reserve_exact(additional)
                    .map_err(|_| err("SOURCE_BOUND"))?;
                axis.try_reserve_exact(additional)
                    .map_err(|_| err("SOURCE_BOUND"))?;
            }
            axis.push(OnlyTimestamp::from_datetime(*bar.ts_init()));
            append_values(&mut cohort, &bar)?;
            facts.push(MarketInput::from_source(
                id.clone(),
                row as u64 + 1,
                version.clone(),
                bar,
            )?);
        }
        if facts.len() != count {
            return Err(err("SOURCE_COMPLETENESS"));
        }
        let warmup = warmup.ok_or_else(|| err("CALLBACK_SAMPLE_START"))?;
        let end_ns = i64::try_from(facts.last().expect("nonempty bars").event_ns())
            .map_err(|_| err("CALLBACK_INPUT_TIME"))?;
        let panel = if facts.len() > FLAT_ROWS {
            if warmup != 0 {
                return Err(err("CALLBACK_SAMPLE_START"));
            }
            ResearchPanel::minute_replay(snapshot, instrument, axis, cohort)?
        } else {
            ResearchPanel::new(snapshot, vec![(instrument, axis, cohort)], warmup)?
        };
        let inputs = Inputs::new(vec![source], facts)?;
        Ok(Self {
            inputs,
            panel,
            initial_ns,
            start_ns,
            end_ns,
            report_window: None,
        })
    }

    pub fn panel(&self) -> &ResearchPanel {
        &self.panel
    }

    /// The same frozen inputs used to derive the research panel and venue binding.
    pub fn inputs(&self) -> &Inputs {
        &self.inputs
    }
}

fn version(value: &str) -> Result<(), Error> {
    if value.trim().is_empty() || value.len() > 256 {
        return Err(err("DATA_VERSION"));
    }
    Ok(())
}
