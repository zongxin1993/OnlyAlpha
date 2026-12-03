//! Tushare's authentication, connectivity and historical-data checks share one daily query.
use super::*;
use onlyalpha_domain::{
    numeric::OnlyDecimal,
    time::{OnlyTimeZone, OnlyTimestamp},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
#[path = "tests/source_probe_day_tests.rs"]
mod tests;

const FIELDS: [&str; 8] = [
    "ts_code",
    "trade_date",
    "open",
    "high",
    "low",
    "close",
    "vol",
    "amount",
];
const INVALID: &str = "TUSHARE_RESPONSE_INVALID";
const PERMISSION: &str = "TUSHARE_PERMISSION_DENIED";
const TOO_LARGE: &str = "TUSHARE_RESPONSE_TOO_LARGE";

struct DailyProbe {
    symbol: String,
    dates: BTreeSet<String>,
}

impl DailyProbe {
    fn for_target(target: &str, started_ns: i64) -> Option<Self> {
        let (code, venue) = target.rsplit_once('.')?;
        if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let suffix = match venue {
            "XSHG" => "SH",
            "XSHE" => "SZ",
            "XBSE" => "BJ",
            _ => return None,
        };
        let started = OnlyTimestamp::from_unix_nanos(started_ns.into())
            .to_datetime()
            .ok()?;
        let zone = OnlyTimeZone::new("Asia/Shanghai").ok()?;
        let mut date = zone.to_civil(started).ok()?.date();
        let mut dates = BTreeSet::new();
        for _ in 0..15 {
            date = date.yesterday().ok()?;
            dates.insert(format!(
                "{:04}{:02}{:02}",
                date.year(),
                date.month(),
                date.day()
            ));
        }
        Some(Self {
            symbol: format!("{code}.{suffix}"),
            dates,
        })
    }

    fn request(&self) -> Value {
        json!({
            "api_name": "daily",
            "params": {"ts_code": self.symbol, "start_date": self.dates.first(), "end_date": self.dates.last()},
            "fields": FIELDS.join(","),
        })
    }

    fn bars(&self, fields: &[&str], rows: &[Value]) -> bool {
        let [
            Some(symbol),
            Some(date),
            Some(open),
            Some(high),
            Some(low),
            Some(close),
            Some(volume),
            Some(amount),
        ] = FIELDS.map(|field| fields.iter().position(|name| *name == field))
        else {
            return false;
        };
        let mut seen = BTreeMap::new();
        !rows.is_empty()
            && rows.iter().all(|row| {
                let day = row[date].as_str().unwrap_or_default();
                if row[symbol].as_str() != Some(self.symbol.as_str())
                    || !self.dates.contains(day)
                    || seen.insert(day, row).is_some_and(|old| old != row)
                {
                    return false;
                }
                let (Some(open), Some(high), Some(low), Some(close)) = (
                    decimal(&row[open]),
                    decimal(&row[high]),
                    decimal(&row[low]),
                    decimal(&row[close]),
                ) else {
                    return false;
                };
                !low.is_negative()
                    && !low.is_zero()
                    && low <= open
                    && low <= close
                    && high >= open
                    && high >= close
                    && decimal(&row[volume]).is_some_and(|n| !n.is_negative() || n.is_zero())
                    && (row[amount].is_null()
                        || decimal(&row[amount]).is_some_and(|n| !n.is_negative() || n.is_zero()))
            })
    }
}

fn decimal(value: &Value) -> Option<OnlyDecimal> {
    let raw = match value {
        Value::String(text) => text.as_str(),
        Value::Number(number) => number.as_str(),
        _ => return None,
    };
    if raw.len() > 128 || !raw.is_ascii() {
        return None;
    }
    let (mantissa, exponent) = match raw.split_once(['e', 'E']) {
        Some((base, power)) => (base, power.parse::<i64>().ok()?),
        None => (raw, 0),
    };
    let unsigned = mantissa.strip_prefix(['+', '-']).unwrap_or(mantissa);
    if unsigned.trim_start_matches('.').starts_with('_')
        || !unsigned
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'_'))
    {
        return None;
    }
    let places = unsigned.split_once('.').map_or(0, |(_, fraction)| {
        fraction.bytes().filter(|b| *b != b'_').count() as i64
    });
    if places.checked_sub(exponent)?.unsigned_abs() > 128 {
        return None;
    }
    raw.parse().ok()
}

fn table(payload: &Value) -> std::result::Result<(Vec<&str>, &[Value]), &'static str> {
    match payload["code"].as_i64() {
        Some(0) => (),
        Some(2002) => return Err(PERMISSION),
        Some(_) => return Err("TUSHARE_PROVIDER_ERROR"),
        None => return Err(INVALID),
    }
    let data = &payload["data"];
    let fields = data["fields"]
        .as_array()
        .filter(|v| (1..=64).contains(&v.len()))
        .ok_or(INVALID)?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|name| !name.is_empty() && name.len() <= 128)
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(INVALID)?;
    let rows = data["items"].as_array().ok_or(INVALID)?;
    if rows.len() > 6000 {
        return Err(TOO_LARGE);
    }
    if fields.iter().collect::<BTreeSet<_>>().len() != fields.len()
        || rows.iter().any(|row| {
            !row.as_array()
                .is_some_and(|cells| cells.len() == fields.len())
        })
    {
        return Err(INVALID);
    }
    Ok((fields, rows))
}

fn response_table(bytes: &[u8]) -> std::result::Result<Value, &'static str> {
    const MAX_RESPONSE: usize = 8 * 1024 * 1024;
    onlyalpha_json::parse_value(
        bytes,
        &onlyalpha_json::JsonLimits {
            max_input_bytes: MAX_RESPONSE,
            max_output_bytes: MAX_RESPONSE,
            max_depth: 64,
            max_nodes: MAX_RESPONSE,
            max_object_members: MAX_RESPONSE,
            max_errors: 1,
            max_number_bytes: MAX_RESPONSE,
            max_abs_exponent: Some(4096),
        },
    )
    .map_err(|error| match error {
        onlyalpha_json::JsonError::ResourceLimit => TOO_LARGE,
        onlyalpha_json::JsonError::Unavailable => "TUSHARE_RESPONSE_UNAVAILABLE",
        _ => INVALID,
    })
}

fn check_response(
    kind: wit::ProbeCheckKind,
    probe: &DailyProbe,
    response: &Response,
) -> Option<CheckVerdict> {
    use wit::ProbeCheckKind::{Authentication, Connectivity, HistoricalData};
    if !matches!(kind, Authentication | Connectivity | HistoricalData) {
        return None;
    }
    if !(200..300).contains(&response.status) {
        return Some(CheckVerdict::Failed("TUSHARE_HTTP_STATUS"));
    }
    let payload = response_table(&response.bytes);
    let table = payload.as_ref().map_err(|e| *e).and_then(table);
    Some(match (kind, table) {
        (Connectivity, Err(PERMISSION)) => CheckVerdict::Ready,
        (_, Err(code)) => CheckVerdict::Failed(code),
        (HistoricalData, Ok((fields, rows))) if !probe.bars(&fields, rows) => {
            CheckVerdict::Failed("TUSHARE_EMPTY_RESPONSE")
        }
        _ => CheckVerdict::Ready,
    })
}

fn checked_query(
    target: &str,
    route: &str,
    producer_started_ns: i64,
    request: &TransportRequest,
) -> Result<DailyProbe> {
    let invalid = || source_failure("WASM_SOURCE_PROBE_REQUEST_SCOPE");
    let probe = DailyProbe::for_target(target, producer_started_ns).ok_or_else(invalid)?;
    DailyFetch {
        route,
        request_body: probe.request(),
        producer_started_ns,
    }
    .verify_request(request)
    .map_err(|_| invalid())?;
    Ok(probe)
}

pub(super) fn verify_request(
    target: &str,
    route: &str,
    producer_started_ns: i64,
    request: &TransportRequest,
) -> Result<()> {
    checked_query(target, route, producer_started_ns, request).map(|_| ())
}

pub(super) fn ready(
    kind: wit::ProbeCheckKind,
    target: &str,
    route: &str,
    producer_started_ns: i64,
    observations: &[&ProbeObservation],
) -> Option<CheckVerdict> {
    use crate::provider::broker::onlyalpha::provider::authority::TransportError;
    use wit::ProbeCheckKind::{Authentication, Connectivity, HistoricalData};
    let [observed] = observations else {
        return None;
    };
    if !matches!(kind, Authentication | Connectivity | HistoricalData) {
        return None;
    }
    let probe = checked_query(target, route, producer_started_ns, &observed.request).ok()?;
    match &observed.outcome {
        TransportResult::Http(response)
            if (observed.started_ns..=observed.completed_ns).contains(&response.received_at_ns) =>
        {
            check_response(kind, &probe, response)
        }
        TransportResult::Failed(TransportError::Unavailable) => {
            Some(CheckVerdict::Failed("TUSHARE_REQUEST_FAILED"))
        }
        TransportResult::Failed(TransportError::TimedOut) => {
            Some(CheckVerdict::Failed("TUSHARE_DEADLINE_EXCEEDED"))
        }
        _ => None,
    }
}
