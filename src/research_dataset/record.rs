//! Dataset V2 logical schema and canonical content identity.

use bigdecimal::BigDecimal;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    identifiers::OnlyInstrumentId,
    market::{OnlyBar, OnlyBarSemantic},
    time::{OnlyTimestamp, OnlyUtcDateTime},
};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use sha2::{Digest, Sha256};

use super::{DatasetError, LIMIT, Result};

pub(super) const COLUMNS: &[(&str, &str, bool, &str)] = &[
    ("instrument_id", "utf8", false, "instrument_identity"),
    ("bar_semantic_json", "utf8", false, "bar_semantic"),
    ("bar_start_ns", "int64", false, "utc_timestamp"),
    ("bar_end_ns", "int64", false, "utc_timestamp"),
    ("ts_event_ns", "int64", false, "utc_timestamp"),
    ("ts_init_ns", "int64", false, "utc_timestamp"),
    ("trading_day", "date32", false, "trading_day"),
    ("session_type", "utf8", false, "session"),
    ("open", "decimal128(38,18)", false, "price"),
    ("high", "decimal128(38,18)", false, "price"),
    ("low", "decimal128(38,18)", false, "price"),
    ("close", "decimal128(38,18)", false, "price"),
    ("price_precision", "int32", false, "precision"),
    ("volume", "decimal128(38,18)", false, "quantity"),
    ("volume_precision", "int32", false, "precision"),
    ("quote_volume", "decimal128(38,18)", true, "quantity"),
    ("quote_volume_precision", "int32", true, "precision"),
    ("turnover_amount", "decimal128(38,18)", true, "money"),
    ("turnover_currency", "utf8", true, "currency"),
    ("turnover_currency_precision", "int32", true, "precision"),
    ("turnover_currency_type", "utf8", true, "currency_type"),
    ("trade_count", "int64", true, "count"),
    ("open_interest", "decimal128(38,18)", true, "quantity"),
    ("open_interest_precision", "int32", true, "precision"),
    ("is_closed", "bool", false, "lifecycle"),
    ("revision", "int64", false, "revision"),
    ("adjustment_type", "utf8", false, "adjustment"),
];

pub(super) fn schema() -> Value {
    let columns: Vec<_> = COLUMNS
        .iter()
        .map(|(name, kind, nullable, role)| {
            json!({"name": name, "logical_type": kind, "nullable": nullable, "semantic_role": role})
        })
        .collect();
    json!({"schema_id": "onlyalpha.research.historical_bar", "schema_version": 2, "columns": columns})
}

pub(super) fn definition(
    instrument: &OnlyInstrumentId,
    semantic: &OnlyBarSemantic,
    start: i64,
    end: i64,
) -> Result<Value> {
    Ok(json!({
        "schema_version": 2,
        "dataset_type": "HISTORICAL_BAR",
        "instruments": [instrument.to_string()],
        "bar_semantic": semantic.to_record(),
        "time_range": {"start": utc_record(datetime(start)?), "end": utc_record(datetime(end)?)},
        "quality_policy": "STRICT",
        "closed_only": true,
    }))
}

pub(super) fn utc_record(time: OnlyUtcDateTime) -> String {
    let text = time.to_string();
    format!("{}+00:00", text.strip_suffix('Z').unwrap_or(&text))
}

pub(super) fn datetime(time: i64) -> Result<OnlyUtcDateTime> {
    OnlyTimestamp::from_unix_nanos(time.into())
        .to_datetime_exact()
        .map_err(|_| DatasetError::Invalid)
}

pub(super) fn nanos(time: OnlyUtcDateTime) -> Result<i64> {
    i64::try_from(time.timestamp().total_nanoseconds()).map_err(|_| DatasetError::Invalid)
}

pub(super) fn text(value: &Value) -> Result<&str> {
    value.as_str().ok_or(DatasetError::Corrupt)
}

pub(super) fn integer(value: &Value) -> Result<i64> {
    value.as_i64().ok_or(DatasetError::Corrupt)
}

pub(super) fn digest_text(value: &Value) -> Result<&str> {
    let value = text(value)?;
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(DatasetError::Corrupt);
    }
    Ok(value)
}

pub(super) fn canonical(record: &Value) -> Result<Vec<u8>> {
    encode_record(record, LIMIT).map_err(|error| match error {
        onlyalpha_json::JsonError::ResourceLimit => DatasetError::BudgetExceeded,
        _ => DatasetError::Corrupt,
    })
}

pub(super) fn fingerprint(record: &Value) -> Result<String> {
    Ok(crate::storage::sha256_hex(&canonical(record)?))
}

pub(super) fn decode(bytes: &[u8]) -> Result<Value> {
    let record = parse_record(bytes, LIMIT).map_err(|error| match error {
        onlyalpha_json::JsonError::ResourceLimit => DatasetError::BudgetExceeded,
        _ => DatasetError::Corrupt,
    })?;
    if canonical(&record)? != bytes {
        return Err(DatasetError::Corrupt);
    }
    Ok(record)
}

pub(super) fn decimal(value: &Value, scale: i64) -> Result<BigDecimal> {
    let value = text(value)?;
    if value.len() > 128 {
        return Err(DatasetError::Corrupt);
    }
    let value: BigDecimal = value.parse().map_err(|_| DatasetError::Corrupt)?;
    let (_, exponent) = value.as_bigint_and_exponent();
    if !(-128..=128).contains(&exponent) {
        return Err(DatasetError::Corrupt);
    }
    let scaled = value.with_scale(scale);
    if scaled != value
        || scaled
            .as_bigint_and_exponent()
            .0
            .to_string()
            .trim_start_matches('-')
            .len()
            > 38
    {
        return Err(DatasetError::Corrupt);
    }
    Ok(scaled)
}

fn column_decimal(value: &Value) -> Result<Value> {
    if value.is_null() {
        Ok(Value::Null)
    } else {
        Ok(decimal(value, 18)?.to_string().into())
    }
}

pub(super) fn bar_row(bar: &OnlyBar) -> Result<Value> {
    let value = bar.to_record();
    let semantic = String::from_utf8(canonical(&bar.bar_type().semantic().to_record())?)
        .map_err(|_| DatasetError::Corrupt)?;
    let mut row = json!({
        "instrument_id": bar.instrument_id().to_string(),
        "bar_semantic_json": semantic,
        "bar_start_ns": nanos(*bar.bar_start())?,
        "bar_end_ns": nanos(*bar.bar_end())?,
        "ts_event_ns": nanos(*bar.ts_event())?,
        "ts_init_ns": nanos(*bar.ts_init())?,
        "trading_day": value["trading_day"],
        "session_type": value["session_type"],
        "price_precision": value["open"]["precision"],
        "volume_precision": value["volume"]["precision"],
        "is_closed": value["is_closed"],
        "revision": integer(&value["revision"])?,
        "adjustment_type": value["adjustment_type"],
        "trade_count": value["trade_count"],
    });
    if !row["trade_count"].is_null() {
        integer(&row["trade_count"])?;
    }
    for name in [
        "open",
        "high",
        "low",
        "close",
        "volume",
        "quote_volume",
        "open_interest",
    ] {
        row[name] = column_decimal(&value[name]["value"])?;
    }
    for name in ["quote_volume", "open_interest"] {
        row[format!("{name}_precision")] = value[name]["precision"].clone();
    }
    row["turnover_amount"] = column_decimal(&value["turnover"]["amount"])?;
    row["turnover_currency"] = value["turnover"]["currency"]["code"].clone();
    row["turnover_currency_precision"] = value["turnover"]["currency"]["precision"].clone();
    row["turnover_currency_type"] = value["turnover"]["currency"]["currency_type"].clone();
    Ok(row)
}

pub(super) fn row_bar(row: &Value) -> Result<OnlyBar> {
    let instrument: OnlyInstrumentId = text(&row["instrument_id"])?
        .parse()
        .map_err(|_| DatasetError::Corrupt)?;
    let semantic = decode(text(&row["bar_semantic_json"])?.as_bytes())?;
    let mut value = json!({
        "schema_version": 1,
        "bar_type": {"schema_version": 2, "instrument_id": instrument.to_record(), "semantic": semantic},
        "trading_day": row["trading_day"],
        "session_type": row["session_type"],
        "is_closed": row["is_closed"],
        "revision": row["revision"],
        "adjustment_type": row["adjustment_type"],
        "trade_count": row["trade_count"],
    });
    for name in ["bar_start", "bar_end", "ts_event", "ts_init"] {
        value[name] = datetime(integer(&row[format!("{name}_ns")])?)?
            .to_string()
            .into();
    }
    for name in [
        "open",
        "high",
        "low",
        "close",
        "volume",
        "quote_volume",
        "open_interest",
    ] {
        let precision = if matches!(name, "open" | "high" | "low" | "close") {
            &row["price_precision"]
        } else {
            &row[format!("{name}_precision")]
        };
        value[name] = if row[name].is_null() && precision.is_null() {
            Value::Null
        } else {
            let scale = precision_at(precision)?;
            json!({"schema_version": 1, "value": decimal(&row[name], scale)?.to_string(), "precision": scale})
        };
    }
    value["turnover"] = if row["turnover_amount"].is_null() {
        if [
            "turnover_currency",
            "turnover_currency_precision",
            "turnover_currency_type",
        ]
        .iter()
        .any(|name| !row[*name].is_null())
        {
            return Err(DatasetError::Corrupt);
        }
        Value::Null
    } else {
        let scale = precision_at(&row["turnover_currency_precision"])?;
        json!({
            "schema_version": 1,
            "amount": decimal(&row["turnover_amount"], scale)?.to_string(),
            "currency": {
                "schema_version": 1, "code": row["turnover_currency"],
                "precision": scale, "currency_type": row["turnover_currency_type"],
            },
        })
    };
    let result = OnlyBar::from_record(&value).map_err(|_| DatasetError::Corrupt)?;
    if bar_row(&result)? != *row {
        return Err(DatasetError::Corrupt);
    }
    Ok(result)
}

fn precision_at(value: &Value) -> Result<i64> {
    let scale = integer(value)?;
    if (0..=18).contains(&scale) {
        Ok(scale)
    } else {
        Err(DatasetError::Corrupt)
    }
}

pub(super) fn content_fingerprint(rows: &[Value]) -> Result<String> {
    let mut digest = Sha256::new();
    let mut total = 0_usize;
    for row in rows {
        let bytes = canonical(row)?;
        total = total
            .checked_add(bytes.len() + 8)
            .filter(|total| *total <= LIMIT)
            .ok_or(DatasetError::BudgetExceeded)?;
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}
