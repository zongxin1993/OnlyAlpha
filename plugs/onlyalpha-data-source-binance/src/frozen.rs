//! GLOBAL installation reading the verified public minutes.
use crate::{
    spot_archive::{OfficialSpotDayPins, SpotMinuteArchive},
    spot_normalize,
    usdm_archive::{ContractPages, OfficialUsdmDayPins, UsdmArchiveKind, UsdmMinuteArchive},
};
use onlyalpha_domain::{
    base::OnlyDomainModel, instrument::OnlyInstrument, market::OnlyBar, time::OnlyTimestamp,
};
use onlyalpha_json::{Value, json, parse_record};
use onlyalpha_wasm_guest::frozen::{
    FrozenReader, Request, Result, digest, exact, field, pins, valid_sha,
};
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "tests/frozen_usdm_tests.rs"]
mod usdm_tests;

pub enum Reader {
    Archive {
        archive: SpotMinuteArchive,
        instrument: OnlyInstrument,
        start_ms: i64,
    },
    Http(Vec<OnlyBar>),
    Contract {
        archive: ContractPages,
        instrument: OnlyInstrument,
    },
}
const CONTRACT_VERSION: &str = "BINANCE_USDM_BTCUSDT_KLINE_1M_CSV@1";
const CONTRACT_SOURCE: &str = "BINANCE_USDM_BTCUSDT_KLINE_1M_PUBLIC_ARCHIVE";
const CONTRACT_NORMALIZER: &str = "binance.usdm.contract.minute.archive";

fn contract_source() -> String {
    crate::reference_capture::original_sha256(CONTRACT_SOURCE.as_bytes())
}

impl Reader {
    fn contract_day(
        c: &Value,
        request: &Request,
        objects: &BTreeMap<String, Vec<u8>>,
    ) -> Result<(Self, Value)> {
        let profile = Self::profile(c)?;
        let day = c["day_start_ms"].as_i64().ok_or("UTC day missing")?;
        if request.instrument != "BTCUSDT-PERP.BINANCE"
            || request.minutes != 1
            || request.start_ms != day
            || Some(request.end_ms) != day.checked_add(crate::official_day::DAY_MS)
        {
            return Err("expected a full UTC day of BTCUSDT perpetual trade bars".into());
        }
        let get = |role: &str| objects.get(role).ok_or("missing USD-M original");
        let record =
            parse_record(get("instrument")?, 64 * 1024).map_err(|_| "invalid instrument")?;
        let instrument = OnlyInstrument::from_record(&record).map_err(|_| "invalid instrument")?;
        UsdmMinuteArchive::validate_instrument(&instrument).map_err(|e| e.to_string())?;
        let pins = OfficialUsdmDayPins {
            zip_uri: field(c, "zip_uri")?,
            archive_sha256: field(&c["objects"], "archive")?,
            checksum_sha256: field(&c["objects"], "checksum")?,
            member_sha256: field(c, "member_sha256")?,
        };
        let archive = ContractPages::open(get("archive")?, get("checksum")?, &pins, day)
            .map_err(|e| e.to_string())?;
        let mut provenance = profile["frozen_scope"].clone();
        provenance.as_object_mut().ok_or("invalid USD-M scope")?.extend(
            json!({"provider":"BINANCE","venue":"BINANCE","normalizer_id":CONTRACT_NORMALIZER,
                "normalizer_version":"1","codec":"BINANCE_OFFICIAL_DAILY_ZIP",
                "provider_schema":CONTRACT_VERSION,"provider_event_type":"OFFICIAL_DAILY_KLINE_ARCHIVE",
                "stream":format!("{}:1m:archive",request.instrument),
                "clock":"UTC_MILLISECOND_INCLUSIVE_CLOSE_TO_EXCLUSIVE_MINUTE_END",
                "objects":c["objects"],"member_sha256":pins.member_sha256,"zip_uri":pins.zip_uri})
                .as_object().ok_or("invalid USD-M provenance")?.clone()
        );
        Ok((
            Self::Contract {
                archive,
                instrument,
            },
            provenance,
        ))
    }
}

fn spot_symbol(c: &Value) -> Result<&str> {
    if matches!(c["schema_version"].as_u64(), Some(1 | 2)) {
        return Ok("BTCUSDT");
    }
    let symbol = field(c, "instrument_id")?
        .strip_suffix(".BINANCE")
        .ok_or("invalid venue")?;
    let base = symbol.strip_suffix("USDT").ok_or("unsupported quote")?;
    if base.is_empty()
        || base == "USDT"
        || symbol.len() > 64
        || !base
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err("invalid spot symbol".into());
    }
    Ok(symbol)
}

fn archive_identity(c: &Value) -> Result<(String, &'static str, i64)> {
    let symbol = spot_symbol(c)?;
    let units = match c["time_unit"].as_str() {
        None if c["schema_version"] == 1 => 1000,
        Some("MICROSECOND") => 1000,
        Some("MILLISECOND") => 1,
        _ => return Err("archive time unit required".into()),
    };
    let id = onlyalpha_market_crypto::reference::raw_sha256(
        format!("BINANCE_SPOT_{symbol}_KLINE_1M_PUBLIC_ARCHIVE").as_bytes(),
    );
    let version = match (symbol, units) {
        ("BTCUSDT", 1) => "BINANCE_SPOT_BTCUSDT_KLINE_1M_CSV@1",
        ("BTCUSDT", _) => "BINANCE_SPOT_BTCUSDT_KLINE_1M_CSV@2",
        (_, 1) => "BINANCE_SPOT_KLINE_1M_CSV@1",
        _ => "BINANCE_SPOT_KLINE_1M_CSV@2",
    };
    Ok((id, version, units))
}

// 只冻结限价模拟实际使用的字段。缺失过滤规则仍可读行情，回测装配拒绝缺证。
fn simulation(raw: &Value, instrument: &OnlyInstrument) -> Option<Value> {
    let filter = |name: &str| {
        let mut items = raw["filters"]
            .as_array()?
            .iter()
            .filter(|r| r["filterType"] == name);
        let item = items.next()?;
        items.next().is_none().then_some(item)
    };
    let price = filter("PRICE_FILTER")?;
    let lot = filter("LOT_SIZE")?;
    let notional = filter("NOTIONAL").or_else(|| filter("MIN_NOTIONAL"))?;
    if raw["isSpotTradingAllowed"] != true
        || !raw["orderTypes"].as_array()?.iter().any(|v| v == "LIMIT")
    {
        return None;
    }
    let mut model = instrument.to_record();
    model["base_currency"]["precision"] = raw["baseAssetPrecision"].clone();
    model["quote_currency"]["precision"] = raw["quoteAssetPrecision"].clone();
    model["settlement_currency"] = model["quote_currency"].clone();
    let model = OnlyInstrument::from_record(&model).ok()?;
    Some(
        json!({"instrument":model.to_record(),"minimum_price":price["minPrice"].as_str()?,
        "maximum_price":price["maxPrice"].as_str()?,"minimum_quantity":lot["minQty"].as_str()?,
        "maximum_quantity":lot["maxQty"].as_str()?,"minimum_notional":notional["minNotional"].as_str()?,
        "maximum_notional":notional["maxNotional"]}),
    )
}

impl FrozenReader for Reader {
    const PLUGIN: &'static str = "onlyalpha-data-source-binance";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");
    fn profile(c: &Value) -> Result<Value> {
        let manifest = pins(c)?;
        if c["schema_version"] == 3 {
            if !exact(
                c,
                &[
                    "schema_version",
                    "objects",
                    "environment",
                    "timeout_ns",
                    "day_start_ms",
                    "member_sha256",
                    "zip_uri",
                ],
            ) || c["environment"] != "GLOBAL"
                || c["timeout_ns"].as_u64().is_none_or(|v| v == 0)
                || !valid_sha(field(c, "member_sha256")?)
                || !exact(&c["objects"], &["archive", "checksum", "instrument"])
            {
                return Err("invalid USD-M contract archive configuration".into());
            }
            let day = c["day_start_ms"].as_i64().ok_or("UTC day missing")?;
            UsdmArchiveKind::Contract
                .validate_uri(day, field(c, "zip_uri")?)
                .map_err(|e| e.to_string())?;
            return Ok(
                json!({"plugin_id":Self::PLUGIN,"version":Self::VERSION,"provider":"binance","venue":"BINANCE",
                "market":"USDM","environment":"GLOBAL","source_id":"binance.usdm.contract.archive",
                "normalizer":CONTRACT_NORMALIZER,"historical_trade_minutes":[1],
                "frozen_scope":{"source_id":contract_source(),"data_version":CONTRACT_VERSION,
                    "market":"USDM","source_definition":"BINANCE_USDM_1M_LAST_RAW","primary_object_role":"archive",
                    "calendar_fingerprint":digest(&json!(["UTC_24X7_UNINTERRUPTED_MINUTE_GRID",1]))?}}),
            );
        }
        if matches!(c["schema_version"].as_u64(), Some(2 | 6)) {
            spot_symbol(c)?;
            let mut fields = vec!["schema_version", "objects", "environment", "timeout_ns"];
            if c["schema_version"] == 6 {
                fields.push("instrument_id");
            }
            if !exact(c, &fields)
                || c["environment"] != "GLOBAL"
                || c["timeout_ns"].as_u64().is_none_or(|v| v == 0)
                || manifest.len() != 2
                || !manifest.contains_key("exchange_info")
                || !manifest.contains_key("klines")
            {
                return Err("invalid captured HTTP source configuration".into());
            }
            return Ok(
                json!({"plugin_id":Self::PLUGIN,"version":Self::VERSION,"provider":"binance","venue":"BINANCE","market":"SPOT",
                "environment":"GLOBAL","source_id":"binance.spot.market_data.live","normalizer":"binance.spot.native","historical_trade_minutes":[1],
                "frozen_scope":{"source_id":"binance.spot.market_data.live","data_version":"BINANCE_SPOT_REST_KLINES_MS@1","market":"SPOT",
                "source_definition":"BINANCE_SPOT_1M_LAST_RAW","primary_object_role":"klines",
                "calendar_fingerprint":digest(&json!(["UTC_24X7_UNINTERRUPTED_MINUTE_GRID",1]))?}}),
            );
        }

        let mut fields = vec![
            "schema_version",
            "objects",
            "environment",
            "timeout_ns",
            "day_start_ms",
            "member_sha256",
        ];
        if c["schema_version"] == 5 {
            fields.extend(["instrument_id", "time_unit"]);
        }
        if !exact(c, &fields)
            || !matches!(c["schema_version"].as_u64(), Some(1 | 5))
            || c["environment"] != "GLOBAL"
            || c["timeout_ns"].as_u64().is_none_or(|v| v == 0)
            || !valid_sha(field(c, "member_sha256")?)
            || c["day_start_ms"]
                .as_i64()
                .is_none_or(|t| t < 0 || t % 86_400_000 != 0)
            || manifest.len() != 3
            || ["archive", "checksum", "exchange_info"]
                .iter()
                .any(|k| !manifest.contains_key(*k))
        {
            return Err("unsupported Binance frozen configuration".into());
        }
        let (canonical_source, version, _) = archive_identity(c)?;
        Ok(
            json!({"plugin_id":Self::PLUGIN,"version":Self::VERSION,"provider":"binance","venue":"BINANCE","market":"SPOT",
            "environment":"GLOBAL","source_id":"binance.spot.market_data.live","normalizer":"binance.spot.minute.archive","historical_trade_minutes":[1], "frozen_scope":{"source_id":canonical_source,"data_version":version,
            "market":"SPOT","source_definition":"BINANCE_SPOT_1M_LAST_RAW","primary_object_role":"archive",
            "calendar_fingerprint":digest(&json!(["UTC_24X7_UNINTERRUPTED_MINUTE_GRID",1]))?}}),
        )
    }
    fn open(
        c: &Value,
        q: &Request,
        mut originals: BTreeMap<String, Vec<u8>>,
    ) -> Result<(Self, Value)> {
        if c["schema_version"] == 3 {
            return Self::contract_day(c, q, &originals);
        }
        let exchange = originals
            .remove("exchange_info")
            .ok_or("exchangeInfo missing")?;
        let exchange = parse_record(&exchange, 1024 * 1024).map_err(|_| "invalid exchangeInfo")?;
        let symbol = spot_symbol(c)?;
        if q.instrument != format!("{symbol}.BINANCE") {
            return Err("unbound spot symbol".into());
        }
        let mut symbols = exchange["symbols"]
            .as_array()
            .ok_or("missing symbols")?
            .iter()
            .filter(|s| s["symbol"] == symbol);
        let raw = symbols.next().ok_or("missing instrument")?;
        if raw["quoteAsset"] != "USDT" || format!("{}USDT", field(raw, "baseAsset")?) != symbol {
            return Err("invalid spot pair".into());
        }
        let instrument = spot_normalize::instrument(raw).map_err(|e| e.to_string())?;
        if symbols.next().is_some() {
            return Err("duplicate instrument".into());
        }
        if matches!(c["schema_version"].as_u64(), Some(2 | 6)) {
            let mut provenance = Self::profile(c)?["frozen_scope"].clone();
            if q.instrument != instrument.specification().instrument_id().to_string()
                || q.minutes != 1
            {
                return Err("unsupported HTTP instrument or interval".into());
            }
            let rows = crate::wire::decode_json(&originals["klines"]).map_err(|e| e.to_string())?;
            let rows = rows
                .as_array()
                .filter(|rows| !rows.is_empty() && rows.len() <= 1440)
                .ok_or("invalid HTTP rows")?;
            let mut bars = Vec::with_capacity(rows.len());
            let mut open = q.start_ms;
            for row in rows {
                if row.get(0).and_then(Value::as_i64) != Some(open) {
                    return Err("HTTP minute continuity mismatch".into());
                }
                bars.push(spot_normalize::rest_bar(row, &instrument).map_err(|e| e.to_string())?);
                open = open.checked_add(60_000).ok_or("invalid minute")?;
            }
            if open != q.end_ms {
                return Err("HTTP window mismatch".into());
            }
            for (key,value) in json!({"provider":"BINANCE","venue":"BINANCE","normalizer_id":"binance.spot.native",
                "normalizer_version":"1","codec":"BINANCE_SPOT_REST_JSON","provider_schema":"BINANCE_SPOT_REST_KLINES_MS@1",
                "provider_event_type":"REST_KLINE_PAGE","stream":format!("{}:1m:rest",q.instrument),
                "clock":"UTC_MILLISECOND_INCLUSIVE_CLOSE_TO_EXCLUSIVE_MINUTE_END","objects":c["objects"]}).as_object().ok_or("invalid HTTP provenance")? {
                provenance[key]=value.clone();
            }
            provenance["simulation"] = json!(simulation(raw, &instrument));
            return Ok((Self::Http(bars), provenance));
        }
        let day = c["day_start_ms"].as_i64().ok_or("UTC day missing")?;
        if q.instrument != instrument.specification().instrument_id().to_string()
            || q.minutes != 1
            || q.start_ms % 60_000 != 0
            || q.start_ms < day
            || q.end_ms > day.checked_add(86_400_000).ok_or("invalid day")?
        {
            return Err("unsupported archive request".into());
        }
        let (id, version, units) = archive_identity(c)?;
        let archive = SpotMinuteArchive::open_symbol_day(
            &originals["archive"],
            &originals["checksum"],
            &OfficialSpotDayPins {
                archive_sha256: field(&c["objects"], "archive")?,
                checksum_sha256: field(&c["objects"], "checksum")?,
                member_sha256: field(c, "member_sha256")?,
            },
            day,
            symbol,
            units,
        )
        .map_err(|e| e.to_string())?;
        let provenance = json!({"source_id":id,"data_version":version,"provider":"BINANCE","venue":"BINANCE","market":"SPOT",
            "normalizer_id":"binance.spot.minute.archive","normalizer_version":"1","codec":"BINANCE_OFFICIAL_DAILY_ZIP",
            "provider_schema":version,"provider_event_type":"OFFICIAL_DAILY_KLINE_ARCHIVE","stream":format!("{}:1m:archive",q.instrument),
            "calendar_fingerprint":digest(&json!(["UTC_24X7_UNINTERRUPTED_MINUTE_GRID",1]))?,
            "source_definition":"BINANCE_SPOT_1M_LAST_RAW","primary_object_role":"archive",
            "clock":if units==1 {"UTC_MILLISECOND_INCLUSIVE_CLOSE_TO_EXCLUSIVE_MINUTE_END"}else{"UTC_MICROSECOND_INCLUSIVE_CLOSE_TO_EXCLUSIVE_MINUTE_END"},
            "simulation":simulation(raw,&instrument),"objects":c["objects"],"member_sha256":c["member_sha256"]});
        Ok((
            Self::Archive {
                archive,
                instrument,
                start_ms: q.start_ms,
            },
            provenance,
        ))
    }
    fn rows(&mut self, offset: usize, count: usize) -> Result<Vec<(String, OnlyBar)>> {
        let (bars, source, version, domain) = match self {
            Self::Http(bars) => (
                bars.get(offset..offset + count)
                    .ok_or("HTTP page range")?
                    .to_vec(),
                "binance.spot.market_data.live".to_owned(),
                "BINANCE_SPOT_REST_KLINES_MS@1",
                "BINANCE_CLOSED_REST_BAR_V1",
            ),
            Self::Contract {
                archive,
                instrument,
            } => {
                let bars = archive
                    .bars(instrument, offset, count)
                    .map_err(|e| e.to_string())?;
                (
                    bars,
                    contract_source(),
                    CONTRACT_VERSION,
                    "BINANCE_USDM_OFFICIAL_CLOSED_MINUTE_BAR_V1",
                )
            }
            Self::Archive {
                start_ms,
                archive,
                instrument,
            } => {
                let start = *start_ms + i64::try_from(offset).map_err(|_| "offset")? * 60_000;
                let window = archive
                    .bars(
                        instrument,
                        start,
                        start + i64::try_from(count).map_err(|_| "count")? * 60_000,
                    )
                    .map_err(|e| e.to_string())?;
                let source = window.id().to_owned();
                let version = window.data_version();
                (
                    window.into_bars(),
                    source,
                    version,
                    "BINANCE_OFFICIAL_CLOSED_MINUTE_BAR_V1",
                )
            }
        };
        bars.into_iter()
            .map(|bar| {
                let event =
                    i64::try_from(OnlyTimestamp::from_datetime(*bar.ts_event()).to_unix_nanos())
                        .map_err(|_| "event overflow")?;
                let payload = json!({"kind":"BAR","value":bar.to_record()});
                let id = digest(&json!([
                    domain,
                    source,
                    version,
                    bar.instrument_id().to_string(),
                    event,
                    payload
                ]))?;
                Ok((id, bar))
            })
            .collect()
    }
}

#[cfg(test)]
mod spot_tests {
    use super::*;
    #[test]
    fn retained_official_zip_binds_model_filters_and_rejects_relabeling() {
        use onlyalpha_wasm_guest::frozen::{Session, sha256};
        let zip = include_bytes!(
            "../../../test-data/crypto-backtest/binance-2026-12-01/spot/official-zip.body"
        )
        .as_slice();
        let checksum = include_bytes!(
            "../../../test-data/crypto-backtest/binance-2026-12-01/spot/official-checksum.body"
        )
        .as_slice();
        let exchange = include_bytes!(
            "../../../test-data/crypto-backtest/binance-2026-12-01/spot/exchangeInfo.json"
        )
        .as_slice();
        let csv = include_bytes!(
            "../../../test-data/crypto-backtest/binance-2026-12-01/spot/original.csv"
        );
        let start = 1_796_083_200_000_i64;
        let config = json!({"schema_version":5,"environment":"GLOBAL","day_start_ms":start,"instrument_id":"BTCUSDT.BINANCE",
            "time_unit":"MICROSECOND","timeout_ns":1_000_000_000,"member_sha256":sha256(csv),
            "objects":{"archive":sha256(zip),"checksum":sha256(checksum),"exchange_info":sha256(exchange)}});
        let begin = |symbol: &str| {
            let (mut session, _) = Session::<Reader>::create(&config.to_string())?;
            let objects = [
                ("archive", zip),
                ("checksum", checksum),
                ("exchange_info", exchange),
            ]
            .map(|(role, bytes)| (role.to_string(), sha256(bytes), bytes.to_vec()))
            .to_vec();
            let evidence = session.begin(
                Request {
                    instrument: symbol.into(),
                    minutes: 1,
                    start_ms: start + 60_000,
                    end_ms: start + 180_000,
                },
                "a".repeat(64),
                objects,
            )?;
            Ok::<_, String>((session, evidence))
        };
        assert!(begin("ETHUSDT.BINANCE").is_err());
        let (mut session, evidence) = begin("BTCUSDT.BINANCE").unwrap();
        let rules = &parse_record(evidence.as_bytes(), 16_384).unwrap()["simulation"];
        assert_eq!(rules["instrument"]["quote_currency"]["precision"], 8);
        assert_eq!(rules["instrument"]["raw_symbol"]["value"], "BTCUSDT");
        assert!(rules["minimum_notional"].is_string());
        let (rows, done) = session.page(&"a".repeat(64), 0, 2).unwrap();
        assert!(done);
        assert_eq!(rows.len(), 2);
    }
    #[test]
    fn explicit_symbol_binds_archive_identity_units_and_venue() {
        let mut c =
            json!({"schema_version":5,"instrument_id":"ETHUSDT.BINANCE","time_unit":"MILLISECOND"});
        let (id, ver, units) = archive_identity(&c).unwrap();
        assert_eq!(units, 1);
        assert_eq!(ver, "BINANCE_SPOT_KLINE_1M_CSV@1");
        assert_ne!(id, SpotMinuteArchive::official_day_source().0);
        c["time_unit"] = json!("SECOND");
        assert!(archive_identity(&c).is_err());
        for id in [
            "ETHUSDT-PERP.BINANCE",
            "BTCUSDT.OTHER",
            "../ETHUSDT.BINANCE",
            "USDT.BINANCE",
        ] {
            c["instrument_id"] = json!(id);
            assert!(spot_symbol(&c).is_err());
        }
    }
}
