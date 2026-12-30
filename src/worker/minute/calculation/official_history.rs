//! 已留存的 BTCUSDT 日档与月档。行情和结算来自官方原件，观察时钟、费率模型和策略参数受控。
//! 仅供离线回测测试，不提供来源授权、安装或签发。
use super::{TIMING, Value, json, sha256_hex};
use crate::memory::{MemoryCharge, MemoryError, MemoryManager, MemoryReservation};
use onlyalpha_data_source_binance::{
    reference_capture::read_json,
    spot_archive::{OfficialSpotDayPins, SpotMinuteArchive},
    spot_normalize,
    usdm_archive::{
        OfficialUsdmDayPins, OfficialUsdmMonthPins, UsdmArchiveKind, UsdmMinuteArchive,
    },
    usdm_funding_replay::OfficialFundingHistory,
};
use onlyalpha_domain::{
    base::OnlyDomainModel, funding::FundingTiming, instrument::OnlyInstrument, market::OnlyBar,
    time::OnlyTimestamp,
};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/test-data/crypto-backtest");
const DECEMBER: i64 = 1_796_083_200_000;
const DAY_MS: i64 = 86_400_000;
pub(crate) const VERSION: &str = "official-minute-usdm-2026-12-01-v1";

// 仅给本组固定摘要的离线输入计逻辑字节，未计分配器、树节点空位和调用方另存的历史。
// 与插件的 official_day::verified_csv 一致。解压时同时保留 ZIP、校验文件和临时 CSV，
// 日档 open 还会复制 CSV。归档本身按成员上限和最长月份的分钟索引单独预留。
const MEMBER: usize = 16 << 20;
const CHECKSUM: usize = 4096;
const OPEN: MemoryCharge = MemoryCharge {
    workspace: MEMBER + 1,
    transfer: MEMBER + CHECKSUM,
    candidate: 0,
};
const ARCHIVE: usize = MEMBER
    + (31_usize * 1440).next_power_of_two() * size_of::<i64>()
    + 64
    + size_of::<UsdmMinuteArchive>();
// 清单 54,351 字节，最大资金费响应 94,968 字节。每个输入字节至多对应一个 JSON 节点。
const DOCUMENT: usize = 128 << 10;
const SLOT: usize = size_of::<(String, Value)>();
const PARSED: usize = DOCUMENT * (SLOT + 2);
const CATALOG: usize = 4 * PARSED;
// 固定模型每行最多按 128 个键值槽和 4 KiB 文本计，交付前再逐行核实。
// 同时覆盖规范页、成交柱转码时的类型对象及参考价配对复核时的副本。
pub(super) use super::super::market_memory::{BAR_WINDOW, ROW, slots_and_text};
const DAY: MemoryCharge = MemoryCharge {
    workspace: BAR_WINDOW + (2 * 1440 + 3) * ROW,
    transfer: (3 * 1440 + 3) * ROW,
    candidate: 0,
};

// 调用方先持有对应的预留。限制打开的同一文件，拒绝读取期间的截断和追加。
fn bounded(path: impl AsRef<Path>, limit: usize) -> Vec<u8> {
    let path = path.as_ref();
    let mut file = fs::File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let len = usize::try_from(file.metadata().unwrap().len()).unwrap();
    assert!(len <= limit);
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes).unwrap();
    assert_eq!(file.read(&mut [0]).unwrap(), 0);
    bytes
}

fn document(path: impl AsRef<Path>, pin: &str) -> Value {
    let bytes = bounded(path, DOCUMENT);
    assert_eq!(sha256_hex(&bytes), pin);
    let value = read_json(&bytes).unwrap();
    assert!(bytes.len() + slots_and_text(&value) <= PARSED);
    value
}

// 依次固定日档清单和含左右邻的资金费整页。六份响应的分页与游标由插件独立核对。
const PINS: [(&str, &str); 5] = [
    (
        "9573ac6768bd7b737a3023bb5d424348544a7431b72a5c6bc13f55519df2f7ce",
        "480fb0679d7953eba1593cc3368e7e4d945072ed5ef03eaef431f2b42db7eed5",
    ),
    (
        "fe27ddbee744d3505197fbef909ca52d089623b73a5c204673ac039a89bf3b4d",
        "0ccbbfb399f328608156c6b0d0dfa114234aa850cd6737de8889e4109a59c669",
    ),
    (
        "b6a9854b1b976f48cf48096c41f3aa69af583fd4eaaca8621aab318ebc1bf904",
        "1523351cc2ef3597643ef37a77d8bc15890d4423db7929fb6d7b7ea4f8f7d075",
    ),
    (
        "3e0e48e96f428a9897f1ceb91f1d454a016633302f0f10f9e3d7f283f08c885c",
        "6f3b6ed92fb8c021d95a8542b4d2699cefe3c6a6e0725577ae737ce2912776d4",
    ),
    (
        "b352d2db8affeb86ed66a5918b2d293fe1e56e79bf65b19fdf52943371e1b29d",
        "eeb8ea97680dd46122395c0417043384aafad61069cf663d3d11e3708e586baa",
    ),
];

struct Day {
    dir: PathBuf,
    manifest: Value,
    start: i64,
    end: i64,
    funding_sha: &'static str,
}

fn days() -> impl Iterator<Item = Day> {
    PINS.into_iter().enumerate().map(|(i, (pin, funding_sha))| {
        let date = format!("2026-12-{:02}", i + 1);
        let dir = Path::new(ROOT).join(format!("binance-{date}"));
        let path = if i == 0 {
            Path::new(ROOT).join("usdm-official-day-sources-2026-12-01.json")
        } else {
            dir.join("archives.json")
        };
        let manifest = document(path, pin);
        assert_eq!(manifest["utc_day"], date);
        let start = DECEMBER + i as i64 * DAY_MS;
        Day {
            dir,
            manifest,
            start,
            end: start + DAY_MS,
            funding_sha,
        }
    })
}

impl Day {
    fn archive(&self, role: &str) -> (Vec<u8>, Vec<u8>, &Value) {
        let dir = self.dir.join(role);
        (
            bounded(dir.join("official-zip.body"), MEMBER),
            bounded(dir.join("official-checksum.body"), CHECKSUM),
            &self.manifest["archives"][role],
        )
    }

    fn futures(
        &self,
        pool: &MemoryManager,
        kind: UsdmArchiveKind,
    ) -> Result<UsdmMinuteArchive, MemoryError> {
        let role = match kind {
            UsdmArchiveKind::Contract => "contract",
            UsdmArchiveKind::Mark => "mark",
            UsdmArchiveKind::Index => "index",
        };
        let _open = pool.try_reserve(OPEN)?;
        let (zip, checksum, pin) = self.archive(role);
        Ok(UsdmMinuteArchive::open_official_day(
            &zip,
            &checksum,
            &OfficialUsdmDayPins {
                zip_uri: pin["zip_uri"].as_str().unwrap(),
                archive_sha256: pin["zip_sha256"].as_str().unwrap(),
                checksum_sha256: pin["checksum_sha256"].as_str().unwrap(),
                member_sha256: pin["csv_sha256"].as_str().unwrap(),
            },
            self.start,
            kind,
        )
        .unwrap())
    }

    fn visit(
        &self,
        pool: &MemoryManager,
        instrument: &OnlyInstrument,
        consume: &mut impl FnMut(i64, Vec<Value>, Value),
    ) -> Result<(), MemoryError> {
        let _archives = pool.try_reserve(MemoryCharge::workspace(3 * ARCHIVE))?;
        let _page = pool.try_reserve(DAY)?;
        let mut funding = Vec::with_capacity(3);
        self.append_funding(instrument, &mut funding);
        consume_day(
            instrument,
            self.start,
            &self.futures(pool, UsdmArchiveKind::Contract)?,
            &self.futures(pool, UsdmArchiveKind::Mark)?,
            &self.futures(pool, UsdmArchiveKind::Index)?,
            funding,
            consume,
        );
        Ok(())
    }

    fn append_funding(&self, instrument: &OnlyInstrument, rows: &mut Vec<Value>) {
        let body = bounded(self.dir.join("funding/www-funding-rate.body"), DOCUMENT);
        assert_eq!(sha256_hex(&body), self.funding_sha);
        let history = OfficialFundingHistory::open(&body, self.funding_sha, "BTCUSDT").unwrap();
        let raw = read_json(&body).unwrap();
        let entries = raw.as_array().unwrap();
        assert_eq!(entries.len(), 5);
        // 左右邻仅对照原件，不得在相邻日重复结算。首笔可能晚于 UTC 零点。
        for (i, entry) in entries[1..4].iter().enumerate() {
            let slot = self.start + i as i64 * SLOT_MS;
            let exact = entry["fundingTime"].as_i64().unwrap();
            rows.push(funding_row(&history, instrument, slot, exact));
        }
    }
}

fn funding_row(
    history: &OfficialFundingHistory<'_>,
    instrument: &OnlyInstrument,
    slot: i64,
    exact: i64,
) -> Value {
    assert!((slot..slot + 60_000).contains(&exact));
    let ns = exact * 1_000_000;
    let timing = FundingTiming::from_record(&json!({
        "version":1, "kind":"CONTROLLED_REPLAY", "slot_ns":slot * 1_000_000,
        "exact_ns":ns, "observed_ns":ns, "cutoff_ns":ns,
        "rule_version":TIMING,"before":[],"after":[]
    }))
    .unwrap();

    history
        .controlled_source_row(instrument.specification().instrument_id(), VERSION, &timing)
        .unwrap()
}

const SPOT_EXCHANGE_SHA256: &str =
    "d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8";

fn spot_symbol() -> Value {
    let raw = fs::read(Path::new(ROOT).join("binance-2026-12-01/spot/exchangeInfo.json")).unwrap();
    assert_eq!(sha256_hex(&raw), SPOT_EXCHANGE_SHA256);
    let mut snapshot = read_json(&raw).unwrap();
    let symbol = snapshot["symbols"][0].take();
    assert_eq!(symbol["symbol"], "BTCUSDT");
    symbol
}

impl Day {
    fn spot(&self) -> SpotMinuteArchive {
        let (zip, checksum, pin) = self.archive("spot");
        SpotMinuteArchive::open_official_day(
            &zip,
            &checksum,
            &OfficialSpotDayPins {
                archive_sha256: pin["zip_sha256"].as_str().unwrap(),
                checksum_sha256: pin["checksum_sha256"].as_str().unwrap(),
                member_sha256: pin["csv_sha256"].as_str().unwrap(),
            },
            self.start,
        )
        .unwrap()
    }
}

pub(crate) fn spot() -> Vec<OnlyBar> {
    let instrument = spot_normalize::instrument(&spot_symbol()).unwrap();
    days()
        .flat_map(|day| {
            day.spot()
                .bars(&instrument, day.start, day.end)
                .unwrap()
                .into_bars()
        })
        .collect()
}

/// 只提供已按官方 ZIP、校验文件和 CSV 摘要重开的成交柱。研究不使用资金费或标记价。
pub(crate) fn research_days(perpetual: bool) -> Vec<Vec<OnlyBar>> {
    let instrument = if perpetual {
        usdm_instrument()
    } else {
        spot_normalize::instrument(&spot_symbol()).unwrap()
    };
    let memory = pool();
    days()
        .skip(2)
        .map(|day| {
            if perpetual {
                day.futures(&memory, UsdmArchiveKind::Contract)
                    .unwrap()
                    .bars(&instrument, day.start, day.end)
                    .unwrap()
            } else {
                day.spot()
                    .bars(&instrument, day.start, day.end)
                    .unwrap()
                    .into_bars()
            }
        })
        .collect()
}

fn usdm_instrument() -> OnlyInstrument {
    let record = document(
        Path::new(ROOT).join("usdm-instrument-v1.json"),
        "635595644baf34b88c85972eae5be1b8839dd56adaa39b8520e5c026db615e0e",
    );
    OnlyInstrument::from_record(&record).unwrap()
}

// 同一清单绑定 24 个月、两份补日、三个完整结算响应。末五日保留原日档及分页身份。
const MANIFEST: &str = "cea9c80b42f347f467b656c15bf91e2e64ebc6827a7f78f269a0bfd085c46284";
const SLOT_MS: i64 = 28_800_000;

/// 四路共享一个读取池，返回逻辑预留峰值。消费端同步返回后才构造次日规范行。
/// 消费端如继续持有收到的数据，须自行计入后续阶段。
pub(super) fn visit_days(
    root: Option<&Path>,
    count: usize,
    consume: impl FnMut(i64, Vec<Value>, Value),
) -> usize {
    let pool = pool();
    read(&pool, root, count, consume);
    let usage = pool.usage();
    assert_eq!(usage.reserved, MemoryCharge::default());
    usage.peak_bytes
}

pub(super) fn pool() -> MemoryManager {
    MemoryManager::new(super::super::market_memory::BUDGET).unwrap()
}

pub(super) fn read(
    pool: &MemoryManager,
    root: Option<&Path>,
    count: usize,
    mut consume: impl FnMut(i64, Vec<Value>, Value),
) {
    assert!((5..=730).contains(&count));
    let catalog = Catalog::new(pool, root);
    let mut next = DECEMBER - (count as i64 - 5) * DAY_MS;
    let mut deliver = |day, bars, references| {
        assert_eq!(day, next);
        consume(day, bars, references);
        next += DAY_MS;
    };
    if root.is_some() {
        let mut contract = Prices::new(UsdmArchiveKind::Contract);
        let mut mark = Prices::new(UsdmArchiveKind::Mark);
        let mut index = Prices::new(UsdmArchiveKind::Index);
        catalog.prefix_funding(count, |day, funding| {
            let _page = pool.try_reserve(DAY).unwrap();
            consume_day(
                &catalog.instrument,
                day,
                contract.open(&catalog, day),
                mark.open(&catalog, day),
                index.open(&catalog, day),
                funding,
                &mut deliver,
            );
        });
    } else {
        assert_eq!(count, 5);
    }
    for day in days() {
        day.visit(pool, &catalog.instrument, &mut deliver).unwrap();
    }
    assert_eq!(next, DECEMBER + 5 * DAY_MS);
}

#[test]
fn four_sources_share_one_day_budget_until_delivery() {
    let needed = CATALOG + 3 * ARCHIVE + DAY.total().unwrap() + OPEN.total().unwrap();
    let pool = MemoryManager::new(needed + 1).unwrap();
    let mut other = pool.try_reserve(MemoryCharge::workspace(2)).unwrap();
    {
        let _catalog = pool.try_reserve(MemoryCharge::workspace(CATALOG)).unwrap();
        let instrument = usdm_instrument();
        let day = days().next().unwrap();
        // 少一字节时不得交付不完整的一天，已经取得的临时预留也要归还。
        let before = pool.usage().reserved;
        assert_eq!(
            day.visit(&pool, &instrument, &mut |_, _, _| panic!("不应交付")),
            Err(MemoryError::CapacityUnavailable)
        );
        assert_eq!(pool.usage().reserved, before);
        for spare in [0, 1] {
            other.resize(MemoryCharge::workspace(1 - spare)).unwrap();
            let mut delivered = 0;
            day.visit(&pool, &instrument, &mut |at, bars, prices| {
                assert_eq!((at, bars.len()), (DECEMBER, 1440));
                assert_eq!(prices["FUNDING"].as_array().unwrap().len(), 3);
                assert_eq!(
                    pool.usage().available_bytes(),
                    OPEN.total().unwrap() + spare
                );
                delivered += 1;
            })
            .unwrap();
            assert_eq!(delivered, 1);
            assert_eq!(
                pool.usage().reserved,
                MemoryCharge::workspace(CATALOG + 1 - spare)
            );
        }
    }
    assert_eq!(pool.usage().peak_bytes, needed + 1);
    assert_eq!(pool.usage().reserved, MemoryCharge::default());
}

// 按键值槽及实际文本容量复核固定夹具的预留。数组计入未使用的槽位。

fn consume_day(
    instrument: &OnlyInstrument,
    day: i64,
    contract: &UsdmMinuteArchive,
    mark: &UsdmMinuteArchive,
    index: &UsdmMinuteArchive,
    funding: Vec<Value>,
    consume: &mut impl FnMut(i64, Vec<Value>, Value),
) {
    let end = day + DAY_MS;
    let bars = contract.bars(instrument, day, end).unwrap();
    assert_eq!(bars.len(), 1440);
    let bars: Vec<_> = bars
        .into_iter()
        .enumerate()
        .map(|(i, bar)| {
            let open = day + i as i64 * 60_000;
            assert_eq!(
                bar.bar_start().timestamp().total_nanoseconds(),
                i128::from(open) * 1_000_000
            );
            assert_eq!(
                bar.bar_end().timestamp().total_nanoseconds(),
                i128::from(open + 60_000) * 1_000_000
            );
            assert_eq!(bar.ts_init(), bar.bar_end());
            bar.to_record()
        })
        .collect();
    let mut references = json!({});
    for (role, archive) in [("MARK", mark), ("INDEX", index)] {
        let rows = archive
            .funding_sim_reference_rows(instrument, day, end, VERSION, 0)
            .unwrap();
        assert_eq!(rows.len(), 1440);
        references[role] = Value::Array(rows);
    }
    assert_eq!(funding.len(), 3);
    references["FUNDING"] = Value::Array(funding);
    for rows in [
        &bars,
        references["MARK"].as_array().unwrap(),
        references["INDEX"].as_array().unwrap(),
        references["FUNDING"].as_array().unwrap(),
    ] {
        assert!(rows.iter().all(|row| slots_and_text(row) <= ROW));
    }
    consume(day, bars, references)
}

// 日档和月档都从固定清单重开。共享清单与标的，不保留解码后的整窗。
pub(super) struct Catalog {
    pool: MemoryManager,
    root: Option<PathBuf>,
    manifest: Value,
    instrument: OnlyInstrument,
    _memory: MemoryReservation,
}

impl Catalog {
    pub(super) fn new(pool: &MemoryManager, root: Option<&Path>) -> Self {
        let _memory = pool
            .try_reserve(MemoryCharge::workspace(
                CATALOG + usize::from(root.is_some()) * PARSED,
            ))
            .unwrap();
        Self {
            pool: pool.clone(),
            root: root.map(Path::to_owned),
            manifest: root
                .map(|dir| document(dir.join("manifest.json"), MANIFEST))
                .unwrap_or(Value::Null),
            instrument: usdm_instrument(),
            _memory,
        }
    }

    pub(super) fn funding(&self, count: usize, mut consume: impl FnMut(i64, Vec<Value>)) {
        if self.root.is_some() {
            self.prefix_funding(count, &mut consume);
        }
        for day in days() {
            let _page = self
                .pool
                .try_reserve(MemoryCharge::workspace(3 * ROW))
                .unwrap();
            let mut rows = Vec::with_capacity(3);
            day.append_funding(&self.instrument, &mut rows);
            consume(day.start, rows);
        }
    }

    fn prefix_funding(&self, count: usize, mut consume: impl FnMut(i64, Vec<Value>)) {
        let root = self.root.as_ref().unwrap();
        let instrument = &self.instrument;
        let manifest = &self.manifest;
        // 三页持久解析对象、一页临时对照、三页原件、结算索引、15 个重叠槽与在途的三个槽。
        let _pages = self
            .pool
            .try_reserve(MemoryCharge::workspace(
                4 * PARSED + 3 * DOCUMENT + 2190 * size_of::<(usize, i64)>() + 18 * ROW,
            ))
            .unwrap();
        let start = DECEMBER - (count as i64 - 5) * DAY_MS;
        // 保留三份资金费原始响应、解析记录和时点索引。按当天实际毫秒生成结算记录。
        let pages = manifest["funding"].as_array().unwrap();
        assert_eq!(pages.len(), 3);
        let bodies: Vec<_> = pages
            .iter()
            .map(|page| {
                let bytes = bounded(
                    root.join(page["file"].as_str().unwrap())
                        .with_extension("body"),
                    DOCUMENT,
                );
                assert_eq!(sha256_hex(&bytes), page["body_sha256"]);
                bytes
            })
            .collect();
        let mut expected = DECEMBER - 725 * DAY_MS;
        let mut tail = Vec::new();
        let mut times = Vec::with_capacity((count - 5) * 3);
        let mut histories = Vec::new();
        let mut negative = 0;
        for (page, body) in pages.iter().zip(&bodies) {
            let history = OfficialFundingHistory::open(
                body,
                page["body_sha256"].as_str().unwrap(),
                "BTCUSDT",
            )
            .unwrap();
            let raw = read_json(body).unwrap();
            assert!(slots_and_text(&raw) <= PARSED);
            let entries = raw.as_array().unwrap();
            assert_eq!(entries.len() as u64, page["rows"]);
            for entry in entries {
                let exact = entry["fundingTime"].as_i64().unwrap();
                negative += usize::from(entry["fundingRate"].as_str().unwrap().starts_with('-'));
                assert!((expected..expected + 60_000).contains(&exact));
                if expected >= DECEMBER {
                    tail.push(entry.clone());
                } else if expected >= start {
                    times.push((histories.len(), exact));
                }
                expected += SLOT_MS;
            }
            histories.push(history);
        }
        assert_eq!(expected, DECEMBER + 5 * DAY_MS);
        assert_eq!(negative as u64, manifest["negative_funding_slots"]);
        let (groups, rest) = tail.as_chunks::<3>();
        assert!(rest.is_empty());
        assert_eq!(groups.len(), PINS.len());
        for (day, chunk) in days().zip(groups) {
            let rows = document(
                day.dir.join("funding/www-funding-rate.body"),
                day.funding_sha,
            );
            assert_eq!(&rows.as_array().unwrap()[1..4], chunk);
        }
        let mut times = times.into_iter();

        for day in (start..DECEMBER).step_by(DAY_MS as usize) {
            let funding = (0..3)
                .map(|i| {
                    let (page, exact) = times.next().unwrap();
                    funding_row(&histories[page], instrument, day + i * SLOT_MS, exact)
                })
                .collect();
            consume(day, funding);
        }
        assert!(times.next().is_none());
    }
}

struct Archive {
    from: i64,
    end: i64,
    data: UsdmMinuteArchive,
    _memory: MemoryReservation,
}

// 每个价格序列最多保留当前月。缺日补件与当月档并存，29 日之后继续使用原月档。
pub(super) struct Prices {
    kind: UsdmArchiveKind,
    month: Option<Archive>,
    daily: Option<Archive>,
}

impl Prices {
    pub(super) fn new(kind: UsdmArchiveKind) -> Self {
        Self {
            kind,
            month: None,
            daily: None,
        }
    }

    pub(super) fn bars(&mut self, catalog: &Catalog, day: i64) -> Vec<OnlyBar> {
        self.open(catalog, day)
            .bars(&catalog.instrument, day, day + DAY_MS)
            .unwrap()
    }

    pub(super) fn references(&mut self, catalog: &Catalog, day: i64) -> Vec<Value> {
        self.open(catalog, day)
            .funding_sim_reference_rows(&catalog.instrument, day, day + DAY_MS, VERSION, 0)
            .unwrap()
    }

    fn open(&mut self, catalog: &Catalog, day: i64) -> &UsdmMinuteArchive {
        self.daily = None;
        if self
            .month
            .as_ref()
            .is_some_and(|m| !(m.from..m.end).contains(&day))
        {
            self.month = None;
        }
        let pool = &catalog.pool;
        if day >= DECEMBER {
            let _memory = pool.try_reserve(MemoryCharge::workspace(ARCHIVE)).unwrap();
            let daily = days().nth(((day - DECEMBER) / DAY_MS) as usize).unwrap();
            assert_eq!(daily.start, day);
            let data = daily.futures(pool, self.kind).unwrap();
            return &self
                .daily
                .insert(Archive {
                    from: day,
                    end: day + DAY_MS,
                    data,
                    _memory,
                })
                .data;
        }
        let date = OnlyTimestamp::from_unix_millis(day.into())
            .to_datetime_exact()
            .unwrap()
            .date();
        let first = day - i64::from(date.day() - 1) * DAY_MS;
        let supplement = self.kind != UsdmArchiveKind::Contract
            && (date.year(), date.month(), date.day()) == (2026, 6, 29);
        let target = if supplement {
            &mut self.daily
        } else {
            &mut self.month
        };
        let kind = self.kind;
        &target
            .get_or_insert_with(|| {
                let _memory = pool.try_reserve(MemoryCharge::workspace(ARCHIVE)).unwrap();
                let period = if supplement {
                    "2026-06-29".to_owned()
                } else {
                    format!("{:04}-{:02}", date.year(), date.month())
                };
                let role = match kind {
                    UsdmArchiveKind::Contract => "contract",
                    UsdmArchiveKind::Mark => "mark",
                    UsdmArchiveKind::Index => "index",
                };
                let key = format!("{period}/{role}");
                let dir = catalog.root.as_ref().unwrap().join(&key);
                let pin = &catalog.manifest["archives"][&key];
                let _open = pool.try_reserve(OPEN).unwrap();
                let zip = bounded(dir.join("official-zip.body"), MEMBER);
                let checksum = bounded(dir.join("official-checksum.body"), CHECKSUM);
                let zip_uri = pin["archive"].as_str().unwrap();
                let archive_sha256 = pin["zip_sha256"].as_str().unwrap();
                let checksum_sha256 = pin["checksum_sha256"].as_str().unwrap();
                let member_sha256 = pin["csv_sha256"].as_str().unwrap();
                let data = if supplement {
                    UsdmMinuteArchive::open_official_day(
                        &zip,
                        &checksum,
                        &OfficialUsdmDayPins {
                            zip_uri,
                            archive_sha256,
                            checksum_sha256,
                            member_sha256,
                        },
                        day,
                        kind,
                    )
                } else {
                    UsdmMinuteArchive::open_official_month(
                        &zip,
                        &checksum,
                        &OfficialUsdmMonthPins {
                            zip_uri,
                            archive_sha256,
                            checksum_sha256,
                            member_sha256,
                        },
                        first,
                        kind,
                    )
                }
                .unwrap_or_else(|err| panic!("{key}: {err:?}"));
                Archive {
                    from: first,
                    end: first + i64::from(date.days_in_month()) * DAY_MS,
                    data,
                    _memory,
                }
            })
            .data
    }
}

// 只累计已经规范化的实际记录，逐日释放。不包含分配器、树节点空位及副本。
pub(super) fn value_bytes(value: &Value) -> usize {
    std::mem::size_of::<Value>()
        + match value {
            Value::Object(map) => map
                .iter()
                .map(|(key, v)| std::mem::size_of::<String>() + key.len() + value_bytes(v))
                .sum(),
            Value::Array(items) => items.iter().map(value_bytes).sum(),
            Value::String(s) => s.len(),
            _ => 0,
        }
}

pub(crate) fn verify_two_year_inputs(root: &Path) {
    use std::io::Write;
    let begin = std::time::Instant::now();
    let mut stats = std::collections::BTreeMap::<String, (usize, usize, usize)>::new();
    let mut next = DECEMBER - 725 * DAY_MS;
    let mut largest = 0;
    let peak = visit_days(Some(root), 730, |day, bars, refs| {
        assert_eq!(day, next);
        next += DAY_MS;
        // 与连续回测共用实际的分钟、可见时点和结算配对校验，日末即释放该片。
        super::curve::check_references(&refs, day * 1_000_000, next * 1_000_000, VERSION).unwrap();
        let mut size = 0;
        for role in ["CONTRACT", "MARK", "INDEX", "FUNDING"] {
            let values = if role == "CONTRACT" {
                &bars
            } else {
                refs[role].as_array().unwrap()
            };
            let (n, json_bytes, bytes) = stats.entry(role.to_owned()).or_default();
            *n += values.len();
            for row in values {
                *json_bytes += onlyalpha_json::compact_len(row);
                let row_bytes = value_bytes(row);
                *bytes += row_bytes;
                size += row_bytes;
            }
        }
        largest = largest.max(size);
    });
    assert_eq!(next, DECEMBER + 5 * DAY_MS);
    writeln!(
        std::io::stderr().lock(),
        "usdm_slices=730 largest_day_value_min_bytes={largest} loader_reserved_peak_bytes={peak}"
    )
    .unwrap();
    assert_eq!(stats.len(), 4);
    for (role, (n, json_bytes, bytes)) in stats {
        assert_eq!(n, if role == "FUNDING" { 2190 } else { 1_051_200 });
        writeln!(
            std::io::stderr().lock(),
            "usdm_inputs={role} rows={n} compact_bytes={json_bytes} value_min_bytes={bytes}"
        )
        .unwrap();
    }
    writeln!(
        std::io::stderr().lock(),
        "usdm_inputs_elapsed={:?}",
        begin.elapsed()
    )
    .unwrap();
}
