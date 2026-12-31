//! 逐路重开冻结的官方归档或资金费响应。仅在全日完成独立复读后交付。
use crate::{
    official_day::{DAY_MS, basename},
    usdm_archive::{OfficialUsdmDayPins, UsdmArchiveKind, UsdmMinuteArchive},
    usdm_funding_replay::{OfficialFundingHistory, SOURCE},
};
use onlyalpha_domain::{base::OnlyDomainModel, funding::FundingTiming, instrument::OnlyInstrument};
use onlyalpha_json::{Value, json, parse_record};
use onlyalpha_wasm_guest::frozen::{
    FrozenPages, Request, Result, exact, field, pins, sha256, valid_sha,
};
use std::collections::BTreeMap;

const MINUTE: i64 = 60_000;
const INTERVAL: i64 = 8 * 60 * MINUTE;
const FUNDING: [&str; 6] = [
    "www-funding-rate",
    "funding-paged-1",
    "funding-paged-2",
    "funding-paged-3",
    "funding-after-right",
    "funding-exact-slot",
];
type Objects = BTreeMap<String, Vec<u8>>;

pub enum Reader {
    Archive {
        archive: UsdmMinuteArchive,
        instrument: Box<OnlyInstrument>,
        day: i64,
        version: String,
    },
    Funding(Vec<Value>),
}

fn role(c: &Value) -> Result<Option<UsdmArchiveKind>> {
    match field(c, "kind")? {
        "MARK" => Ok(Some(UsdmArchiveKind::Mark)),
        "INDEX" => Ok(Some(UsdmArchiveKind::Index)),
        "FUNDING" => Ok(None),
        _ => Err("invalid reference role".into()),
    }
}

fn day_start(c: &Value) -> Result<i64> {
    let day = c["day_start_ms"].as_i64().ok_or("missing UTC day")?;
    basename(day).map_err(|e| e.to_string())?;
    day.checked_add(DAY_MS + MINUTE)
        .and_then(|t| t.checked_mul(1_000_000))
        .ok_or("day overflow")?;
    Ok(day)
}

fn funding_times(c: &Value, day: i64) -> Result<[i64; 3]> {
    let mut times = [0; 3];
    let explicit = c["exact_ms"]
        .as_array()
        .filter(|a| a.len() == 3)
        .ok_or("missing settlements")?;
    for (index, value) in explicit.iter().enumerate() {
        let slot = day + index as i64 * INTERVAL;
        times[index] = value
            .as_i64()
            .filter(|ms| (slot..slot + INTERVAL).contains(ms))
            .ok_or("invalid funding slot")?;
    }
    Ok(times)
}

fn funding_rows(
    c: &Value,
    objects: &Objects,
    instrument: &OnlyInstrument,
    day: i64,
) -> Result<Vec<Value>> {
    let receipts = parse_record(&objects["receipts"], 32_768).map_err(|_| "funding receipts")?;
    if !exact(&receipts, &FUNDING) {
        return Err("funding receipt roles".into());
    }
    let page = |role: &str, start: i64, end: i64, limit: u16| {
        let proof = &receipts[role];
        if !exact(proof, &["receipt", "headers"]) {
            return Err("funding proof shape".to_owned());
        }
        let raw = proof["receipt"].as_str().ok_or("missing receipt")?;
        let receipt = parse_record(raw.as_bytes(), 4096).map_err(|_| "invalid receipt")?;
        let headers = proof["headers"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("missing headers")?;
        let body = &objects[role];
        let url = format!(
            "https://www.binance.com/fapi/v1/fundingRate?symbol=BTCUSDT&startTime={start}&endTime={end}&limit={limit}"
        );
        if receipt["url"] != url
            || receipt["method"] != "GET"
            || receipt["curl_exit"] != 0
            || receipt["ssl_verify_result"] != 0
            || receipt["status"] != format!("200 {}", body.len())
            || receipt["headers_sha256"] != sha256(headers.as_bytes())
            || receipt["body_sha256"] != c["objects"][role]
        {
            return Err("funding receipt mismatch".into());
        }
        OfficialFundingHistory::open(body, field(&c["objects"], role)?, "BTCUSDT")
            .map_err(|e| e.to_string())
    };
    let first = day - INTERVAL - MINUTE;
    let last = day + DAY_MS + MINUTE;
    let [a, b, d] = funding_times(c, day)?;
    let range = page(FUNDING[0], first, last, 1000)?;
    // 以官方毫秒为准，两个相邻结算都必须落在各自槽位的首分钟。
    // 空尾页从右邻实际记录的下一毫秒开始，不能跳过或重复原始行。
    let mut times = range.times();
    let left = times.next().ok_or("missing previous funding slot")?;
    let slots = [times.next(), times.next(), times.next()];
    let right = times.next().ok_or("missing next funding slot")?;
    if !(day - INTERVAL..day - INTERVAL + MINUTE).contains(&left)
        || slots != [Some(a), Some(b), Some(d)]
        || !(day + DAY_MS..last).contains(&right)
        || times.next().is_some()
    {
        return Err("funding neighbors or exact slot mismatch".into());
    }
    for (role, start, indices) in [
        (FUNDING[1], first, 0..2),
        (FUNDING[2], a + 1, 2..4),
        (FUNDING[3], d + 1, 4..5),
        (FUNDING[4], right + 1, 5..5),
    ] {
        if !range.matches_page(&page(role, start, last, 2)?, indices) {
            return Err("funding pagination mismatch".into());
        }
    }
    if !range.matches_page(&page(FUNDING[5], d, d, 2)?, 3..4) {
        return Err("funding exact response mismatch".into());
    }
    [a,b,d].into_iter().enumerate().map(|(index, exact)| {
        let slot_ns = (day + index as i64 * INTERVAL) * 1_000_000;
        let exact_ns = exact * 1_000_000;
        let timing = FundingTiming::from_record(&json!({
            "version":1,"kind":"CONTROLLED_REPLAY","slot_ns":slot_ns,"exact_ns":exact_ns,
            "cutoff_ns":exact_ns,"observed_ns":exact_ns,"rule_version":c["rule_version"],"before":[],"after":[]
        })).map_err(|e| e.to_string())?;
        range.controlled_source_row(instrument.specification().instrument_id(), field(c,"data_version")?, &timing)
            .map_err(|e| e.to_string())
    }).collect()
}

#[cfg(test)]
fn funding_fixture(day: i64) -> (OnlyInstrument, Value, Objects, Value) {
    use std::fs;
    let data =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/crypto-backtest");
    let name = basename(day).unwrap();
    let date = name.strip_prefix("BTCUSDT-1m-").unwrap();
    let directory = data.join(format!("binance-{date}"));
    let dir = directory.join("funding");
    // 前两日的清单只登记行情归档，后三日另有资金费的精确时刻和六份回执摘要。
    let funding = match date {
        "2026-12-01" => json!({"exact_ms":[day, day + INTERVAL, day + 2 * INTERVAL + 7]}),
        "2026-12-02" => json!({"exact_ms":[day, day + INTERVAL, day + 2 * INTERVAL]}),
        _ => {
            let raw = fs::read(directory.join("archives.json")).unwrap();
            let mut manifest = parse_record(&raw, 16_384).unwrap();
            assert_eq!(manifest["utc_day"], date);
            assert!(exact(&manifest["funding"]["receipts_sha256"], &FUNDING));
            manifest["funding"].take()
        }
    };
    let instrument = OnlyInstrument::from_record(
        &parse_record(
            &fs::read(data.join("usdm-instrument-v1.json")).unwrap(),
            65536,
        )
        .unwrap(),
    )
    .unwrap();
    let mut objects = Objects::new();
    let mut bundle = json!({});
    let mut config = json!({"day_start_ms":day,"exact_ms":funding["exact_ms"],
        "rule_version":"ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V1",
        "data_version":"official-minute-usdm-2026-12-01-v1","objects":{}});
    for role in FUNDING {
        let body = fs::read(dir.join(format!("{role}.body"))).unwrap();
        config["objects"][role] = json!(sha256(&body));
        objects.insert(role.to_string(), body);
        let receipt = fs::read_to_string(dir.join(format!("{role}.json"))).unwrap();
        if let Some(pins) = funding.get("receipts_sha256") {
            assert_eq!(pins[role], sha256(receipt.as_bytes()));
        }
        bundle[role] = json!({"receipt":receipt,
            "headers":fs::read_to_string(dir.join(format!("{role}.headers"))).unwrap()});
    }
    objects.insert("receipts".into(), onlyalpha_json::compact_bytes(&bundle));
    (instrument, config, objects, bundle)
}

#[test]
fn next_day_accepts_exact_funding_neighbors_and_rejects_shifted_cursors() {
    let day = 1_796_169_600_000i64;
    let (instrument, config, mut objects, mut bundle) = funding_fixture(day);
    assert_eq!(
        funding_rows(&config, &objects, &instrument, day)
            .unwrap()
            .len(),
        3
    );
    let old = bundle[FUNDING[4]]["receipt"].as_str().unwrap();
    // 右邻记录延迟 1 ms。从名义零点加 1 ms 起查会再次读到右邻记录。
    bundle[FUNDING[4]]["receipt"] = json!(old.replace("1796256000002", "1796256000001"));
    objects.insert("receipts".into(), onlyalpha_json::compact_bytes(&bundle));
    assert!(funding_rows(&config, &objects, &instrument, day).is_err());
}

#[test]
fn five_official_days_keep_fifteen_funding_slots_and_exact_controlled_cutoffs() {
    use onlyalpha_domain::market_source::funding_mark_matches;

    // 费率和结算 MARK 来自五日官方原件。八小时名义槽、观察与仓位截点按受控规则回放。
    let start = 1_796_083_200_000i64;
    let mut rows = Vec::new();
    for index in 0..5 {
        let day = start + index * DAY_MS;
        let (instrument, mut config, objects, _) = funding_fixture(day);
        assert_eq!(day_start(&config).unwrap(), day);
        rows.extend(funding_rows(&config, &objects, &instrument, day).unwrap());
        if index == 0 {
            config["exact_ms"][2] = json!(day + 2 * INTERVAL);
            assert!(funding_rows(&config, &objects, &instrument, day).is_err());
        } else if index >= 2 {
            // 首笔实际结算晚于零点，不得据此移动整个 UTC 日界。
            config["day_start_ms"] = config["exact_ms"][0].clone();
            assert!(day_start(&config).is_err());
        }
    }
    let delays_ms = [0, 0, 7, 0, 0, 0, 1, 0, 0, 6, 0, 2, 3, 3, 2];
    assert_eq!(rows.len(), delays_ms.len());
    for (i, row) in rows.iter().enumerate() {
        let slot = (start + i as i64 * INTERVAL) * 1_000_000;
        let exact = slot + delays_ms[i] * 1_000_000;
        let timing = &row["funding_timing"];
        assert_eq!(timing["slot_ns"], slot);
        for key in ["exact_ns", "cutoff_ns", "observed_ns"] {
            assert_eq!(timing[key], exact);
        }
        let mark = &row["facts"][0];
        let rate = &row["facts"][1];
        assert!(funding_mark_matches(mark, rate));
        assert_eq!(rate["source"], SOURCE);
        assert_eq!(rate["source_sequence"], slot / (MINUTE * 1_000_000));
    }
    for (i, time, rate, price) in [
        (
            2,
            "2026-12-01T16:00:00.007000Z",
            "0.00008935",
            "60998.32397826",
        ),
        (3, "2026-12-02T00:00:00Z", "0.00002097", "59673.00000000"),
        (
            12,
            "2026-12-05T00:00:00.003000Z",
            "0.00001304",
            "45466.80000000",
        ),
        (
            13,
            "2026-12-05T08:00:00.003000Z",
            "-0.00002168",
            "44842.27117391",
        ),
    ] {
        let facts = &rows[i]["facts"];
        assert_eq!(facts[1]["funding_time"], time);
        assert_eq!(facts[1]["rate"], rate);
        assert_eq!(facts[0]["value"]["value"], price);
    }
}

impl FrozenPages for Reader {
    const PLUGIN: &'static str = "onlyalpha-data-source-binance";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    fn profile(c: &Value) -> Result<Value> {
        let objects = pins(c)?;
        let day = day_start(c)?;
        let version = field(c, "data_version")?;
        if c["schema_version"] != 4
            || c["environment"] != "GLOBAL"
            || version.trim().is_empty()
            || c["timeout_ns"].as_u64().is_none_or(|ns| ns == 0)
        {
            return Err("invalid frozen reference configuration".into());
        }
        let mut keys = vec![
            "schema_version",
            "objects",
            "environment",
            "timeout_ns",
            "day_start_ms",
            "kind",
            "data_version",
        ];
        if let Some(kind) = role(c)? {
            keys.extend(["zip_uri", "member_sha256"]);
            kind.validate_uri(day, field(c, "zip_uri")?)
                .map_err(|e| e.to_string())?;
            if !exact(&c["objects"], &["archive", "checksum", "instrument"])
                || !valid_sha(field(c, "member_sha256")?)
            {
                return Err("invalid reference archive manifest".into());
            }
        } else {
            keys.extend(["exact_ms", "rule_version"]);
            if objects.len() != 8
                || !objects.contains_key("instrument")
                || !objects.contains_key("receipts")
                || FUNDING.iter().any(|key| !objects.contains_key(*key))
                || field(c, "rule_version")?.trim().is_empty()
            {
                return Err("invalid funding manifest".into());
            }
            funding_times(c, day)?;
        }
        if !exact(c, &keys) {
            return Err("reference configuration fields".into());
        }
        Ok(
            json!({"plugin_id":Self::PLUGIN,"version":Self::VERSION,"provider":"binance","venue":"BINANCE",
            "market":"USDM","environment":"GLOBAL","source_id":SOURCE,"kind":c["kind"],"data_version":version}),
        )
    }

    fn open_pages(c: &Value, q: &Request, objects: Objects) -> Result<(Self, Value, usize)> {
        let mut provenance = Self::profile(c)?;
        let day = day_start(c)?;
        if q.instrument != "BTCUSDT-PERP.BINANCE"
            || q.minutes != 1
            || q.start_ms != day
            || q.end_ms != day + DAY_MS
            || objects.len() != pins(c)?.len()
            || objects.keys().any(|key| c["objects"].get(key).is_none())
        {
            return Err("frozen reference scope".into());
        }
        let instrument = OnlyInstrument::from_record(
            &parse_record(&objects["instrument"], 64 * 1024).map_err(|_| "instrument JSON")?,
        )
        .map_err(|e| e.to_string())?;
        UsdmMinuteArchive::validate_instrument(&instrument).map_err(|e| e.to_string())?;
        provenance["objects"] = c["objects"].clone();
        provenance["day_start_ms"] = json!(day);
        if let Some(kind) = role(c)? {
            let pins = OfficialUsdmDayPins {
                zip_uri: field(c, "zip_uri")?,
                archive_sha256: field(&c["objects"], "archive")?,
                checksum_sha256: field(&c["objects"], "checksum")?,
                member_sha256: field(c, "member_sha256")?,
            };
            let archive = UsdmMinuteArchive::open_reference_pages(
                &objects["archive"],
                &objects["checksum"],
                &pins,
                day,
                kind,
            )
            .map_err(|e| e.to_string())?;
            provenance["zip_uri"] = json!(pins.zip_uri);
            provenance["member_sha256"] = json!(pins.member_sha256);
            Ok((
                Self::Archive {
                    archive,
                    instrument: Box::new(instrument),
                    day,
                    version: field(c, "data_version")?.into(),
                },
                provenance,
                1440,
            ))
        } else {
            let rows = funding_rows(c, &objects, &instrument, day)?;
            provenance["exact_ms"] = c["exact_ms"].clone();
            provenance["rule_version"] = c["rule_version"].clone();
            Ok((Self::Funding(rows), provenance, 3))
        }
    }

    fn read_rows(&mut self, offset: usize, count: usize) -> Result<Vec<(String, String)>> {
        let end = offset
            .checked_add(count)
            .filter(|n| *n <= 1440)
            .ok_or("reference page limit")?;
        let rows = match self {
            Self::Archive {
                archive,
                instrument,
                day,
                version,
            } => archive
                .funding_sim_reference_rows(
                    instrument,
                    *day + offset as i64 * MINUTE,
                    *day + end as i64 * MINUTE,
                    version,
                    0,
                )
                .map_err(|e| e.to_string())?,
            Self::Funding(rows) => rows.get(offset..end).ok_or("funding page range")?.to_vec(),
        };
        rows.into_iter()
            .map(|row| {
                let id = row["facts"]
                    .as_array()
                    .and_then(|f| f.last())
                    .and_then(|f| f["fact_id"].as_str())
                    .ok_or("missing fact identity")?;
                Ok((id.into(), row.to_string()))
            })
            .collect()
    }
}
