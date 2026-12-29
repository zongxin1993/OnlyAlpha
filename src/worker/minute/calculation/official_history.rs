//! 已留存的 BTCUSDT 日档与月档。行情和结算来自官方原件，观察时钟、费率模型和策略参数受控。
//! 仅供离线回测测试，不提供来源授权、安装或签发。
use super::{TIMING, Value, json, sha256_hex};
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
    path::{Path, PathBuf},
};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/test-data/crypto-backtest");
const DECEMBER: i64 = 1_796_083_200_000;
const DAY_MS: i64 = 86_400_000;
pub(crate) const VERSION: &str = "official-minute-usdm-2026-12-01-v1";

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
        let raw = fs::read(path).unwrap();
        assert_eq!(sha256_hex(&raw), pin);
        let manifest = read_json(&raw).unwrap();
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
            fs::read(dir.join("official-zip.body")).unwrap(),
            fs::read(dir.join("official-checksum.body")).unwrap(),
            &self.manifest["archives"][role],
        )
    }

    fn futures(&self, kind: UsdmArchiveKind) -> UsdmMinuteArchive {
        let role = match kind {
            UsdmArchiveKind::Contract => "contract",
            UsdmArchiveKind::Mark => "mark",
            UsdmArchiveKind::Index => "index",
        };
        let (zip, checksum, pin) = self.archive(role);
        UsdmMinuteArchive::open_official_day(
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
        .unwrap()
    }

    fn append_funding(&self, instrument: &OnlyInstrument, rows: &mut Vec<Value>) {
        let body = fs::read(self.dir.join("funding/www-funding-rate.body")).unwrap();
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

pub(crate) fn spot() -> Vec<OnlyBar> {
    let raw = fs::read(Path::new(ROOT).join("binance-2026-12-01/spot/exchangeInfo.json")).unwrap();
    assert_eq!(
        sha256_hex(&raw),
        "d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8"
    );
    let snapshot = read_json(&raw).unwrap();
    let instrument = spot_normalize::instrument(&snapshot["symbols"][0]).unwrap();
    let mut bars = Vec::with_capacity(7200);
    for day in days() {
        let (zip, checksum, pin) = day.archive("spot");
        let archive = SpotMinuteArchive::open_official_day(
            &zip,
            &checksum,
            &OfficialSpotDayPins {
                archive_sha256: pin["zip_sha256"].as_str().unwrap(),
                checksum_sha256: pin["checksum_sha256"].as_str().unwrap(),
                member_sha256: pin["csv_sha256"].as_str().unwrap(),
            },
            day.start,
        )
        .unwrap();
        bars.extend(
            archive
                .bars(&instrument, day.start, day.end)
                .unwrap()
                .into_bars(),
        );
    }
    bars
}

fn usdm_instrument() -> OnlyInstrument {
    let raw = fs::read(Path::new(ROOT).join("usdm-instrument-v1.json")).unwrap();
    assert_eq!(
        sha256_hex(&raw),
        "635595644baf34b88c85972eae5be1b8839dd56adaa39b8520e5c026db615e0e"
    );
    OnlyInstrument::from_record(&read_json(&raw).unwrap()).unwrap()
}

pub(crate) fn usdm(root: Option<&Path>, count: usize) -> (Vec<Value>, Value) {
    let mut bars = Vec::with_capacity(count * 1440);
    let mut references = json!({"MARK":[],"INDEX":[],"FUNDING":[]});
    visit_days(root, count, |_, batch, mut prices| {
        bars.extend(batch);
        for role in ["MARK", "INDEX", "FUNDING"] {
            references[role]
                .as_array_mut()
                .unwrap()
                .append(prices[role].as_array_mut().unwrap());
        }
    });
    (bars, references)
}

// 同一清单绑定 24 个月、两份补日、三个完整结算响应。末五日保留原日档及分页身份。
const MANIFEST: &str = "cea9c80b42f347f467b656c15bf91e2e64ebc6827a7f78f269a0bfd085c46284";
const SLOT_MS: i64 = 28_800_000;

// 按 UTC 日对齐四路原件。月档先整件核验，消费端返回后才构造并交付次日规范行。
fn visit_days(root: Option<&Path>, count: usize, mut consume: impl FnMut(i64, Vec<Value>, Value)) {
    let instrument = usdm_instrument();
    if let Some(root) = root {
        prefix(root, &instrument, count, &mut consume);
    } else {
        assert_eq!(count, 5);
    }
    for day in days() {
        let mut funding = Vec::with_capacity(3);
        day.append_funding(&instrument, &mut funding);
        consume_day(
            &instrument,
            day.start,
            &day.futures(UsdmArchiveKind::Contract),
            &day.futures(UsdmArchiveKind::Mark),
            &day.futures(UsdmArchiveKind::Index),
            funding,
            &mut consume,
        );
    }
}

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
    let bars: Vec<_> = contract
        .bars(instrument, day, end)
        .unwrap()
        .iter()
        .map(OnlyBar::to_record)
        .collect();
    assert_eq!(bars.len(), 1440);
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
    consume(day, bars, references)
}

fn prefix(
    root: &Path,
    instrument: &OnlyInstrument,
    count: usize,
    consume: &mut impl FnMut(i64, Vec<Value>, Value),
) {
    let bytes = fs::read(root.join("manifest.json")).unwrap();
    assert_eq!(sha256_hex(&bytes), MANIFEST);
    let manifest = read_json(&bytes).unwrap();
    let start = DECEMBER - (count as i64 - 5) * DAY_MS;
    // 保留三份资金费原始响应、解析记录和时点索引。按当天实际毫秒生成结算记录。
    let pages = manifest["funding"].as_array().unwrap();
    let bodies: Vec<_> = pages
        .iter()
        .map(|page| {
            fs::read(
                root.join(page["file"].as_str().unwrap())
                    .with_extension("body"),
            )
            .unwrap()
        })
        .collect();
    let mut expected = DECEMBER - 725 * DAY_MS;
    let mut tail = Vec::new();
    let mut times = Vec::new();
    let mut histories = Vec::new();
    for (page, body) in pages.iter().zip(&bodies) {
        let history =
            OfficialFundingHistory::open(body, page["body_sha256"].as_str().unwrap(), "BTCUSDT")
                .unwrap();
        let raw = read_json(body).unwrap();
        let entries = raw.as_array().unwrap();
        assert_eq!(entries.len() as u64, page["rows"]);
        for entry in entries {
            let exact = entry["fundingTime"].as_i64().unwrap();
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
    let (groups, rest) = tail.as_chunks::<3>();
    assert!(rest.is_empty());
    assert_eq!(groups.len(), PINS.len());
    for (day, chunk) in days().zip(groups) {
        let raw = fs::read(day.dir.join("funding/www-funding-rate.body")).unwrap();
        assert_eq!(sha256_hex(&raw), day.funding_sha);
        assert_eq!(&read_json(&raw).unwrap().as_array().unwrap()[1..4], chunk);
    }
    let mut times = times.into_iter();
    let mut from = start;
    while from < DECEMBER {
        let date = OnlyTimestamp::from_unix_millis(from.into())
            .to_datetime_exact()
            .unwrap()
            .date();
        let month = format!("{:04}-{:02}", date.year(), date.month());
        let first = from - i64::from(date.day() - 1) * DAY_MS;
        let end = first + i64::from(date.days_in_month()) * DAY_MS;
        let open = |period: &str, day: Option<i64>, role: &str, kind: UsdmArchiveKind| {
            let key = format!("{period}/{}", role.to_ascii_lowercase());
            let dir = root.join(&key);
            let pin = &manifest["archives"][&key];
            let zip = fs::read(dir.join("official-zip.body")).unwrap();
            let checksum = fs::read(dir.join("official-checksum.body")).unwrap();
            let zip_uri = pin["archive"].as_str().unwrap();
            let archive_sha256 = pin["zip_sha256"].as_str().unwrap();
            let checksum_sha256 = pin["checksum_sha256"].as_str().unwrap();
            let member_sha256 = pin["csv_sha256"].as_str().unwrap();
            match day {
                Some(day) => UsdmMinuteArchive::open_official_day(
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
                ),
                None => UsdmMinuteArchive::open_official_month(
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
                ),
            }
            .unwrap_or_else(|err| panic!("{key}: {err:?}"))
        };

        let contract = open(&month, None, "contract", UsdmArchiveKind::Contract);
        let mark = open(&month, None, "mark", UsdmArchiveKind::Mark);
        let index = open(&month, None, "index", UsdmArchiveKind::Index);
        for day in (from..end).step_by(DAY_MS as usize) {
            let funding = (0..3)
                .map(|i| {
                    let (page, exact) = times.next().unwrap();
                    funding_row(&histories[page], instrument, day + i * SLOT_MS, exact)
                })
                .collect();
            // 官方 6 月 MARK 和 INDEX 月档均缺 29 日，成交价仍来自完整月档。
            let supplement;
            let (m, i) = if month == "2026-06" && day == first + 28 * DAY_MS {
                supplement = (
                    open("2026-06-29", Some(day), "mark", UsdmArchiveKind::Mark),
                    open("2026-06-29", Some(day), "index", UsdmArchiveKind::Index),
                );
                (&supplement.0, &supplement.1)
            } else {
                (&mark, &index)
            };
            consume_day(instrument, day, &contract, m, i, funding, consume);
        }
        from = end;
    }
    assert!(times.next().is_none());
}

// 只累计已经规范化的实际记录，逐日释放。不包含分配器、树节点空位及副本。
fn value_bytes(value: &Value) -> usize {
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
    visit_days(Some(root), 730, |day, bars, refs| {
        assert_eq!(day, next);
        next += DAY_MS;
        // 与连续回测共用实际的分钟、可见时点和结算配对校验，日末即释放该片。
        let rows = super::curve::reference_rows(&refs, day * 1_000_000, next * 1_000_000, VERSION)
            .unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 2883);
        drop(rows);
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
        "usdm_slices=730 largest_day_value_min_bytes={largest}"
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
