//! 策略先封存每日摘要，再按需重开原件。独立持有基准不执行策略、撮合或发布。
use super::{
    MINUTE, Result, Source, Timing, Value, checked, curve, number,
    official_history::{self, Catalog, Prices, ROW, VERSION, slots_and_text, visit_days},
    require, text, timestamp,
};
use crate::memory::{MemoryCharge, MemoryManager, MemoryReservation};
use onlyalpha_data_source_binance::usdm_archive::UsdmArchiveKind;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    execution_history::{
        ECONOMIC_PAGE_ROWS as WIDTH, EconomicPages, digest_hex, record_array_digest, record_digest,
    },
};
use onlyalpha_json::json;
use onlyalpha_runtime::trading::backtest::{MinuteReplay, PagedMinuteReplay};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};

const ROLES: [&str; 3] = ["MARK", "INDEX", "FUNDING"];
const DECODE: usize = WIDTH * ROW + 2 * (1 << 20);

struct Seal {
    day: i64,
    bars: String,
    prices: [String; 3],
}

struct History {
    days: Vec<Seal>,
    catalog: Catalog,
    _memory: MemoryReservation,
}

pub(crate) struct Frozen {
    pub(crate) pin: String,
    pool: MemoryManager,
    history: Arc<History>,
    // 每轮只交付一份参考页。上一轮消费完成才可从原件重新构造下一份。
    references: RefCell<Option<MemoryReservation>>,
}

impl Drop for Frozen {
    fn drop(&mut self) {
        let usage = self.pool.usage();
        if !std::thread::panicking() {
            writeln!(
                std::io::stderr().lock(),
                "usdm_days={} loader_peak_bytes={} refs_cache_bytes={}",
                self.history.days.len(),
                usage.peak_bytes,
                usage.reserved.candidate
            )
            .unwrap();
        }
    }
}

#[derive(Default)]
struct BarDigest {
    hash: Sha256,
    count: usize,
}
impl BarDigest {
    fn append(&mut self, bytes: &[u8], count: usize) {
        self.hash.update(if self.count == 0 { b"[" } else { b"," });
        self.hash.update(bytes);
        self.count += count;
    }
    fn push(&mut self, bar: &Value) {
        self.append(&onlyalpha_json::compact_bytes(bar), 1);
    }
    fn finish(mut self, count: usize) -> Result<String> {
        require(self.count != 0 && self.count == count, "MINUTE_BAR_COUNT")?;
        self.hash.update(b"]");
        Ok(digest_hex(&self.hash.finalize()))
    }
}

// 暂存一页规范行、紧凑原文、zlib 中间结果及 Base64，接收端另留一页解码空间。
// 页内字节使用既有编码器，目录中 first 使用全窗位置，不能在角色或日界提前截页。
struct ReferencePages<'a> {
    pages: Vec<Value>,
    pending: Vec<Value>,
    count: usize,
    held: &'a mut MemoryReservation,
    _scratch: MemoryReservation,
}

impl<'a> ReferencePages<'a> {
    fn new(pool: &MemoryManager, held: &'a mut MemoryReservation, count: usize) -> Result<Self> {
        let capacity = count.div_ceil(WIDTH);
        let _scratch =
            checked(pool.try_reserve(MemoryCharge::workspace(WIDTH * ROW + 4 * (1 << 20))))?;
        checked(held.resize(MemoryCharge {
            workspace: DECODE,
            candidate: ROW + capacity * size_of::<Value>(),
            ..MemoryCharge::default()
        }))?;
        Ok(Self {
            pages: Vec::with_capacity(capacity),
            pending: Vec::with_capacity(WIDTH),
            count: 0,
            held,
            _scratch,
        })
    }

    fn append(&mut self, rows: Vec<Value>, expected: &str) -> Result<()> {
        require(
            record_array_digest(&rows) == expected,
            "MINUTE_REFERENCE_SOURCE",
        )?;
        for row in rows {
            self.pending.push(row);
            if self.pending.len() == WIDTH {
                self.seal()?;
            }
        }
        Ok(())
    }

    fn seal(&mut self) -> Result<()> {
        let count = self.pending.len();
        if count == 0 {
            return Ok(());
        }
        let mut page = EconomicPages::encode(self.pending.drain(..))["pages"][0].take();
        page["first"] = self.count.into();
        require(
            page["body"]["bytes"].as_u64().is_some_and(|n| n <= 1 << 20),
            "MINUTE_PAGE_SIZE",
        )?;
        // 组装中的页由 scratch 覆盖。移入目录前预留正文，外层槽位已随目录计入。
        checked(
            self.held
                .grow_candidate(slots_and_text(&page) - size_of::<Value>()),
        )?;
        self.pages.push(page);
        self.count += count;
        Ok(())
    }

    fn finish(mut self, expected: usize) -> Result<Value> {
        self.seal()?;
        require(self.count == expected, "MINUTE_REFERENCE_COUNT")?;
        let mut result = EconomicPages::default().finish();
        result["count"] = expected.into();
        result["pages"] = Value::Array(self.pages);
        checked(self.held.resize(MemoryCharge {
            workspace: DECODE,
            candidate: slots_and_text(&result),
            ..MemoryCharge::default()
        }))?;
        Ok(result)
    }
}

impl Frozen {
    pub(crate) fn references(&self) -> Result<Value> {
        let history = &self.history;
        let count = history.days.len() * (2 * 1440 + 3);
        self.references.borrow_mut().take();
        let mut held = checked(self.pool.try_reserve(MemoryCharge::default()))?;
        let mut pages = ReferencePages::new(&self.pool, &mut held, count)?;
        for (i, kind) in [UsdmArchiveKind::Mark, UsdmArchiveKind::Index]
            .into_iter()
            .enumerate()
        {
            let _day = checked(self.pool.try_reserve(MemoryCharge::workspace(1440 * ROW)))?;
            let mut prices = Prices::new(kind);
            for seal in &history.days {
                let rows = prices.references(&history.catalog, seal.day);
                require(rows.len() == 1440, "MINUTE_REFERENCE_COUNT")?;
                pages.append(rows, &seal.prices[i])?;
            }
        }
        let mut seals = history.days.iter();
        let mut status = Ok(());
        history.catalog.funding(history.days.len(), |day, rows| {
            let seal = seals.next().unwrap();
            assert_eq!((day, rows.len()), (seal.day, 3));
            if status.is_ok() {
                status = pages.append(rows, &seal.prices[2]);
            }
        });
        status?;
        assert!(seals.next().is_none());
        let result = pages.finish(count)?;
        *self.references.borrow_mut() = Some(held);
        Ok(result)
    }

    pub(crate) fn replay(&self, request: &Value) -> Result<Box<dyn MinuteReplay>> {
        let start = number(request, "start_ns")?;
        let end = number(request, "end_ns")?;
        let count = checked(usize::try_from((end - start) / MINUTE))?;
        let raw = &request["source"];
        let revision = text(request, "bar_revision")?;
        let source = checked(Source::new(
            text(raw, "source")?,
            revision,
            text(raw, "dataset_binding")?,
            revision,
            0,
            count as u64,
        ))?;
        require(
            source.record() == *raw && text(request, "data_version")? == VERSION,
            "MINUTE_SOURCE",
        )?;
        let history = Arc::clone(&self.history);
        require(
            self.pin == revision
                && history.days.len() * 1440 == count
                && start == history.days[0].day * 1_000_000
                && end == start + count as i64 * MINUTE,
            "MINUTE_BAR_SOURCE",
        )?;
        let prices = Mutex::new(Prices::new(UsdmArchiveKind::Contract));
        // 策略及券商共用一页，校验/估值游标可能同时持有第二页。
        let window = checked(self.pool.try_reserve(MemoryCharge::workspace(
            super::super::market_memory::runtime_workspace(count).ok_or("MINUTE_BAR_COUNT")?,
        )))?;
        let loader = move |index: usize| {
            let _window = &window;
            let seal = history
                .days
                .get(index)
                .ok_or_else(|| onlyalpha_runtime::Error("MINUTE_PAGE_BAR".into()))?;
            let bars = prices.lock().unwrap().bars(&history.catalog, seal.day);
            let mut digest = BarDigest::default();
            for bar in &bars {
                digest.push(&bar.to_record());
            }
            if digest.finish(1440).as_ref() != Ok(&seal.bars) {
                return Err(onlyalpha_runtime::Error("MINUTE_BAR_SOURCE".into()));
            }
            Ok(bars)
        };
        let replay = checked(PagedMinuteReplay::try_for_window(
            source,
            loader,
            &timestamp(start),
            &timestamp(end),
        ))?;
        Ok(Box::new(replay))
    }
}

pub(crate) fn execute_timed(
    mut input: Value,
    replay: Box<dyn MinuteReplay>,
    timer: &mut Timing,
) -> Result<Value> {
    let references = input["references"].take();
    super::execute(&input, false, 1440, Some((replay, references)), Some(timer))
}

// 完整绑定四路原件。仅持有日序和各路摘要，重开时按相同日界再次核对。
pub(crate) fn freeze(root: Option<&Path>, days: usize) -> Frozen {
    assert!(matches!(days, 3 | 5..=730));
    let pool = official_history::pool();
    let memory = pool
        .try_reserve(MemoryCharge::workspace(
            days * (size_of::<Seal>() + 4 * 64) + 64,
        ))
        .unwrap();
    let mut digest = BarDigest::default();
    let mut seals = Vec::with_capacity(days);
    official_history::read(&pool, root, days, |day, batch, prices| {
        let len = batch.len();
        let raw = onlyalpha_json::compact_bytes(&Value::Array(batch));
        digest.append(&raw[1..raw.len() - 1], len);
        seals.push(Seal {
            day,
            bars: digest_hex(&Sha256::digest(&raw)),
            prices: ROLES.map(|k| record_digest(&prices[k])),
        });
    });
    assert_eq!(seals.len(), days);
    let catalog = Catalog::new(&pool, root);
    Frozen {
        pin: digest.finish(days * 1440).unwrap(),
        pool,
        history: Arc::new(History {
            days: seals,
            catalog,
            _memory: memory,
        }),
        references: RefCell::new(None),
    }
}

#[derive(Debug, PartialEq)]
struct Day {
    at: i64,
    bars: String,
    references: String,
    maintenance: String,
    reference_bytes: usize,
    bar_bytes: usize,
}

// 每日只保留四路原件及连续估值的摘要。第二遍重开归档，逐日核对，再比对窗口尾部与全部结算。
fn holding(
    root: Option<&Path>,
    days: usize,
    model: &Value,
    mut emit: impl FnMut(Day),
) -> (Value, usize) {
    let mut state = None;
    let peak = visit_days(root, days, |day, bars, refs| {
        let start = day * 1_000_000;
        curve::check_references(&refs, start, start + 1440 * MINUTE, VERSION).unwrap();
        let current = state.get_or_insert_with(|| {
            curve::benchmark::Holding::new(model, start, &bars[0]["open"]).unwrap()
        });
        let mut funding = refs["FUNDING"].as_array().unwrap().iter().peekable();
        let mut maintenance = Vec::with_capacity(1440);
        for (i, row) in refs["MARK"].as_array().unwrap().iter().enumerate() {
            let at = start + (i as i64 + 1) * MINUTE;
            maintenance.push(current.mark(at, row).unwrap());
            if funding
                .peek()
                .is_some_and(|r| r["funding_timing"]["slot_ns"] == at - MINUTE)
            {
                current.settle(funding.next().unwrap(), at).unwrap();
            }
        }
        assert!(funding.next().is_none());
        emit(Day {
            at: start,
            reference_bytes: ROLES
                .iter()
                .flat_map(|role| refs[*role].as_array().unwrap())
                .map(super::official_history::value_bytes)
                .sum(),
            bar_bytes: bars.iter().map(super::official_history::value_bytes).sum(),
            bars: record_array_digest(&bars),
            references: record_digest(&refs),
            maintenance: record_array_digest(&maintenance),
        });
    });
    (state.unwrap().finish().unwrap(), peak)
}

pub(crate) fn verify_holding(root: Option<&Path>, days: usize, model: &Value) -> Value {
    let begin = Instant::now();
    let mut seals = Vec::with_capacity(days);
    let (first, peak) = holding(root, days, model, |day| seals.push(day));
    let generated = begin.elapsed();
    assert_eq!(seals.len(), days);
    let reference_bytes = seals.iter().map(|d| d.reference_bytes).sum::<usize>();
    let bar_bytes = seals.iter().map(|d| d.bar_bytes).sum::<usize>();
    let mut seals = seals.into_iter();
    let (second, second_peak) =
        holding(root, days, model, |day| assert_eq!(Some(day), seals.next()));
    assert!(seals.next().is_none());
    assert_eq!(first, second);
    assert_eq!(
        first["funding"]["slots"].as_array().unwrap().len(),
        days * 3
    );
    let total = begin.elapsed();
    writeln!(std::io::stderr().lock(),"holding_days={days} bars={} slots={} loader_peak_bytes={} reference_min_bytes={reference_bytes} bar_min_bytes={bar_bytes} generate={generated:?} verify={:?} total={total:?} funding={} equity={} summary_sha256={}",days*1440,days*3,peak.max(second_peak),total-generated,first["funding"]["net"],first["final_equity"],record_digest(&first)).unwrap();
    first
}

#[test]
fn reference_pages_share_the_daily_boundaries_and_charge_only_one_cache() {
    let groups = [(WIDTH + 1, "MARK"), (WIDTH + 1, "INDEX"), (3, "FUNDING")].map(|(n, role)| {
        (0..n)
            .map(|i| json!({"role":role,"i":i}))
            .collect::<Vec<_>>()
    });
    let count = groups.iter().map(Vec::len).sum();
    let expected = EconomicPages::encode(groups.iter().flatten().cloned());
    let pool = official_history::pool();
    {
        let mut held = pool.try_reserve(MemoryCharge::default()).unwrap();
        let mut packed = ReferencePages::new(&pool, &mut held, count).unwrap();
        assert!(
            packed
                .append(groups[0].clone(), &record_array_digest(&groups[1]))
                .is_err()
        );
        for series in groups {
            for day in series.chunks(77) {
                packed
                    .append(day.to_vec(), &record_array_digest(day))
                    .unwrap();
            }
        }
        let actual = packed.finish(count).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(
            pool.usage().reserved,
            MemoryCharge {
                workspace: DECODE,
                transfer: 0,
                candidate: slots_and_text(&actual),
            }
        );
    }
    assert_eq!(pool.usage().reserved, MemoryCharge::default());
}

#[test]
fn bar_pin_binds_every_page_boundary_and_the_full_tail() {
    let rows = (0..1451)
        .map(|n| json!({"n":n,"source":"原件"}))
        .collect::<Vec<_>>();
    let expected = record_array_digest(&rows);
    for width in [1, 128, 1440] {
        let mut digest = BarDigest::default();
        for chunk in rows.chunks(width) {
            let raw = onlyalpha_json::compact_bytes(&Value::Array(chunk.to_vec()));
            digest.append(&raw[1..raw.len() - 1], chunk.len());
        }
        assert_eq!(digest.finish(rows.len()).unwrap(), expected);
    }
    let mut partial = BarDigest::default();
    for row in &rows[..1440] {
        partial.push(row);
    }
    assert!(partial.finish(rows.len()).is_err());
    let mut altered = BarDigest::default();
    for (i, row) in rows.iter().enumerate() {
        altered.push(if i == 1440 { &rows[1439] } else { row });
    }
    assert_ne!(altered.finish(rows.len()).unwrap(), expected);
}
