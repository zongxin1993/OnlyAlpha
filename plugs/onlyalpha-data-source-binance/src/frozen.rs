//! GLOBAL installation reading the immutable BTCUSDT public daily archive.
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
        if c["schema_version"] == 2 {
            if !exact(
                c,
                &["schema_version", "objects", "environment", "timeout_ns"],
            ) || c["environment"] != "GLOBAL"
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

        if !exact(
            c,
            &[
                "schema_version",
                "objects",
                "environment",
                "timeout_ns",
                "day_start_ms",
                "member_sha256",
            ],
        ) || c["schema_version"] != 1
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
        let (canonical_source, version) = SpotMinuteArchive::official_day_source();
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
        let mut symbols = exchange["symbols"]
            .as_array()
            .ok_or("missing symbols")?
            .iter()
            .filter(|s| s["symbol"] == "BTCUSDT");
        let instrument = spot_normalize::instrument(symbols.next().ok_or("missing instrument")?)
            .map_err(|e| e.to_string())?;
        if symbols.next().is_some() {
            return Err("duplicate instrument".into());
        }
        if c["schema_version"] == 2 {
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
            return Ok((Self::Http(bars), provenance));
        }
        let day = c["day_start_ms"].as_i64().ok_or("UTC day missing")?;
        if q.instrument != "BTCUSDT.BINANCE"
            || q.minutes != 1
            || q.start_ms % 60_000 != 0
            || q.start_ms < day
            || q.end_ms > day.checked_add(86_400_000).ok_or("invalid day")?
        {
            return Err("unsupported archive request".into());
        }
        let archive = SpotMinuteArchive::open_official_day(
            &originals["archive"],
            &originals["checksum"],
            &OfficialSpotDayPins {
                archive_sha256: field(&c["objects"], "archive")?,
                checksum_sha256: field(&c["objects"], "checksum")?,
                member_sha256: field(c, "member_sha256")?,
            },
            day,
        )
        .map_err(|e| e.to_string())?;
        let (id, version) = SpotMinuteArchive::official_day_source();
        let provenance = json!({"source_id":id,"data_version":version,"provider":"BINANCE","venue":"BINANCE","market":"SPOT",
            "normalizer_id":"binance.spot.minute.archive","normalizer_version":"1","codec":"BINANCE_OFFICIAL_DAILY_ZIP",
            "provider_schema":version,"provider_event_type":"OFFICIAL_DAILY_KLINE_ARCHIVE","stream":format!("{}:1m:archive",q.instrument),
            "calendar_fingerprint":digest(&json!(["UTC_24X7_UNINTERRUPTED_MINUTE_GRID",1]))?,
            "source_definition":"BINANCE_SPOT_1M_LAST_RAW","primary_object_role":"archive",
            "clock":"UTC_MICROSECOND_INCLUSIVE_CLOSE_TO_EXCLUSIVE_MINUTE_END","objects":c["objects"],"member_sha256":c["member_sha256"]});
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
