//! Verify Binance Spot probe claims from the host's bounded transport observations.
use super::*;
use crate::io::{FrameKind, HttpRequest, Method};
use crate::source_plugin::market_facts::{valid_binance_symbol, wire_decimal};
use onlyalpha_domain::{enums::OnlyCurrencyType, value::OnlyCurrency};
use onlyalpha_json::{JsonLimits, Value};

#[cfg(test)]
#[path = "tests/source_probe_spot_tests.rs"]
mod tests;

const PING: &str = "/api/v3/ping";
const TIME: &str = "/api/v3/time";
const REFERENCE: &str = "/api/v3/exchangeInfo";
const HISTORY: &str = "/api/v3/klines";
const MINUTE: i64 = 60_000;

#[derive(Clone, Copy)]
enum ProbeError {
    Missing,
    Unavailable,
    InvalidRange,
    TimedOut,
}
type Checked<T> = std::result::Result<T, ProbeError>;

fn transport_error(outcome: &TransportResult) -> ProbeError {
    use crate::provider::broker::onlyalpha::provider::authority::TransportError;
    match outcome {
        TransportResult::Failed(TransportError::Unavailable) => ProbeError::Unavailable,
        TransportResult::Failed(TransportError::TimedOut) => ProbeError::TimedOut,
        _ => ProbeError::Missing,
    }
}

fn decode(bytes: &[u8]) -> Option<Value> {
    let size = bytes.len();
    onlyalpha_json::parse_value(
        bytes,
        &JsonLimits {
            max_input_bytes: size,
            max_output_bytes: size,
            max_depth: 64,
            max_nodes: size,
            max_object_members: size,
            max_errors: 1,
            max_number_bytes: size,
            max_abs_exponent: Some(4096),
        },
    )
    .ok()
}

fn is_path(row: &ProbeObservation, path: &str) -> bool {
    matches!(&row.request, TransportRequest::Http(req) if req.route().path == path)
}

pub(super) fn belongs(kind: wit::ProbeCheckKind, row: &ProbeObservation) -> bool {
    match kind {
        wit::ProbeCheckKind::Connectivity => is_path(row, PING) || is_path(row, TIME),
        wit::ProbeCheckKind::ReferenceData => is_path(row, REFERENCE),
        wit::ProbeCheckKind::HistoricalData => is_path(row, HISTORY),
        wit::ProbeCheckKind::RealtimeData => !matches!(row.request, TransportRequest::Http(_)),
        _ => false,
    }
}

pub(super) fn permits(
    checks: &[wit::ProbeCheckKind],
    target: &str,
    page_size: u16,
    all: &[ProbeObservation],
    effect: &TransportRequest,
    opening: Option<u32>,
) -> bool {
    use wit::ProbeCheckKind::{Connectivity, HistoricalData, RealtimeData, ReferenceData};
    if let TransportRequest::Http(http) = effect {
        if http.method() != Method::Get || !http.body().is_empty() {
            return false;
        }
        let path = http.route().path.as_str();
        let unused = || !all.iter().any(|row| is_path(row, path));
        return match path {
            PING => checks.contains(&Connectivity) && unused() && http.parameters().is_empty(),
            TIME => {
                checks.contains(&Connectivity)
                    && unused()
                    && http.parameters().is_empty()
                    && all
                        .iter()
                        .find(|row| is_path(row, PING))
                        .is_some_and(|ping| {
                            response(ping)
                                .is_ok_and(|v| v.as_object().is_some_and(|v| v.is_empty()))
                        })
            }
            REFERENCE => {
                checks.contains(&ReferenceData) && unused() && reference_request(http, target)
            }
            HISTORY => {
                if !checks.contains(&HistoricalData)
                    || parameter(http, "limit") != Some(page_size.to_string().as_str())
                {
                    return false;
                }
                let pages: Vec<_> = all.iter().filter(|row| is_path(row, HISTORY)).collect();
                history(all, &pages, target, Some(http)).is_ok()
            }
            _ => false,
        };
    }
    if !checks.contains(&RealtimeData) {
        return false;
    }
    let rows: Vec<_> = all
        .iter()
        .filter(|row| belongs(RealtimeData, row))
        .collect();
    match effect {
        TransportRequest::Open { .. } => {
            rows.is_empty() && depth_subscription(effect, target).is_ok()
        }
        TransportRequest::Receive { .. } | TransportRequest::Close { .. } => {
            let Some(open) = rows.first() else {
                return false;
            };
            if opening != Some(open.id) || !matches!(open.outcome, TransportResult::Opened(_)) {
                return false;
            }
            matches!(effect, TransportRequest::Close { .. })
                || matches!(realtime(&rows, target), Err(ProbeError::Missing))
        }
        _ => false,
    }
}

fn unique_path<'a>(rows: &[&'a ProbeObservation], path: &str) -> Option<&'a ProbeObservation> {
    let mut found = rows.iter().copied().filter(|row| is_path(row, path));
    let row = found.next()?;
    found.next().is_none().then_some(row)
}

fn request(row: &ProbeObservation) -> Checked<&HttpRequest> {
    match &row.request {
        TransportRequest::Http(req) if req.method() == Method::Get && req.body().is_empty() => {
            Ok(req)
        }
        _ => Err(ProbeError::Missing),
    }
}

fn response(row: &ProbeObservation) -> Checked<Value> {
    match &row.outcome {
        TransportResult::Http(reply) if reply.status == 200 => {
            decode(&reply.bytes).ok_or(ProbeError::Unavailable)
        }
        TransportResult::Http(_) => Err(ProbeError::Unavailable),
        other => Err(transport_error(other)),
    }
}

fn parameter<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request
        .parameters()
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn server_time(rows: &[&ProbeObservation]) -> Checked<i64> {
    let ping = unique_path(rows, PING).ok_or(ProbeError::Missing)?;
    if !request(ping)?.parameters().is_empty() {
        return Err(ProbeError::Missing);
    }
    if !response(ping)?
        .as_object()
        .is_some_and(|value| value.is_empty())
    {
        return Err(ProbeError::Unavailable);
    }
    let time = unique_path(rows, TIME).ok_or(ProbeError::Missing)?;
    if ping.id >= time.id
        || ping.completed_ns > time.started_ns
        || !request(time)?.parameters().is_empty()
    {
        return Err(ProbeError::Missing);
    }
    response(time)?["serverTime"]
        .as_i64()
        .filter(|ms| *ms > 0)
        .ok_or(ProbeError::Unavailable)
}

#[derive(Clone, Copy)]
struct Precisions {
    price: u8,
    quantity: u8,
}

fn positive_decimal(field: &Value) -> Option<String> {
    let n = wire_decimal(field).ok()?;
    (!n.is_negative() && !n.is_zero()).then(|| n.to_bounded_plain_string(256, 128))?
}

fn reference_row(raw: &Value, target: &str) -> Option<Precisions> {
    let [instrument] = raw["symbols"].as_array()?.as_slice() else {
        return None;
    };
    if !valid_binance_symbol(target) || instrument["symbol"].as_str()? != target {
        return None;
    }
    let filters = instrument["filters"].as_array()?;
    let unique = |kind: &str| {
        let mut selected = filters.iter().filter(|f| f["filterType"] == kind);
        let item = selected.next()?;
        selected.next().is_none().then_some(item)
    };
    let tick = positive_decimal(&unique("PRICE_FILTER")?["tickSize"])?;
    let lot = unique("LOT_SIZE")?;
    let step = positive_decimal(&lot["stepSize"])?;
    let minimum = positive_decimal(&lot["minQty"])?;
    let places = |plain: &str| u8::try_from(plain.split_once('.').map_or(0, |(_, f)| f.len())).ok();
    let price = places(&tick)?;
    let quantity = places(&step)?;
    if places(&minimum)? > quantity {
        return None;
    }
    for (key, precision) in [("quoteAsset", price), ("baseAsset", quantity)] {
        let symbol = instrument[key].as_str().filter(|code| code.len() <= 128)?;
        OnlyCurrency::new(symbol, precision, OnlyCurrencyType::Crypto).ok()?;
    }
    Some(Precisions { price, quantity })
}

fn reference(rows: &[&ProbeObservation], target: &str) -> Checked<Precisions> {
    let row = unique_path(rows, REFERENCE).ok_or(ProbeError::Missing)?;
    let request = request(row)?;
    if !reference_request(request, target) {
        return Err(ProbeError::Missing);
    }
    reference_row(&response(row)?, target).ok_or(ProbeError::Unavailable)
}

fn reference_request(http: &HttpRequest, target: &str) -> bool {
    http.parameters().len() == 2
        && parameter(http, "showPermissionSets") == Some("false")
        && serde_json::to_string(&[target])
            .is_ok_and(|symbols| parameter(http, "symbols") == Some(&symbols))
}

fn closed_bar(raw: &Value, target: &str, opened_ms: i64, precisions: Precisions) -> Option<()> {
    if raw[0].as_i64()? != opened_ms {
        return None;
    }
    crate::source_plugin::bar::kline(
        raw,
        &format!("{target}.BINANCE"),
        1,
        precisions.price,
        precisions.quantity,
        true,
    )
    .map(|_| ())
}

fn page_limit(http: &HttpRequest, target: &str, cursor: i64, end_ms: i64) -> Checked<usize> {
    let limit = parameter(http, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=1000).contains(n))
        .ok_or(ProbeError::Missing)?;
    if http.parameters().len() != 5
        || parameter(http, "symbol") != Some(target)
        || parameter(http, "interval") != Some("1m")
        || parameter(http, "startTime") != Some(cursor.to_string().as_str())
        || parameter(http, "endTime") != Some((end_ms - 1).to_string().as_str())
        || parameter(http, "limit") != Some(limit.to_string().as_str())
    {
        return Err(ProbeError::Missing);
    }
    Ok(limit)
}

// Before handing off another page, replay the same evidence that verifies a completed window.
fn history(
    all: &[ProbeObservation],
    current: &[&ProbeObservation],
    target: &str,
    next: Option<&HttpRequest>,
) -> Checked<()> {
    let mut pages = current
        .iter()
        .copied()
        .filter(|row| is_path(row, HISTORY))
        .peekable();
    let first = pages.peek().map(|row| row.id);
    let before: Vec<_> = all.iter().take_while(|row| Some(row.id) != first).collect();
    let (time, precisions) = match (server_time(&before), reference(&before, target)) {
        (Ok(time), Ok(precisions)) => (time, precisions),
        (Err(ProbeError::Missing), Ok(_) | Err(ProbeError::Missing))
        | (Ok(_), Err(ProbeError::Missing)) => return Err(ProbeError::Missing),
        _ if first.is_none() => return Err(ProbeError::Unavailable),
        _ => return Err(ProbeError::Missing),
    };
    let end_ms = time.div_euclid(MINUTE) * MINUTE;
    let mut cursor = end_ms
        .checked_sub(2 * MINUTE)
        .filter(|n| *n >= 0)
        .ok_or(ProbeError::InvalidRange)?;
    let mut count = 0;
    while let Some(page) = pages.next() {
        if cursor == end_ms {
            return Err(ProbeError::Missing);
        }
        let request = request(page)?;
        let limit = page_limit(request, target, cursor, end_ms)?;
        let raw = response(page)?;
        let rows = raw
            .as_array()
            .filter(|r| r.len() <= limit)
            .ok_or(ProbeError::Unavailable)?;
        let page_start = cursor;
        let mut previous = None;
        for row in rows {
            let fields = row
                .as_array()
                .filter(|fields| fields.len() >= 11)
                .ok_or(ProbeError::Unavailable)?;
            let opened = fields[0].as_i64().ok_or(ProbeError::Unavailable)?;
            if !(page_start..end_ms).contains(&opened)
                || opened % MINUTE != 0
                || fields[6].as_i64() != Some(opened + MINUTE - 1)
            {
                return Err(ProbeError::InvalidRange);
            }
            if previous.is_some_and(|prev| prev >= opened) {
                return Err(ProbeError::Unavailable);
            }
            closed_bar(row, target, opened, precisions).ok_or(ProbeError::Unavailable)?;
            previous = Some(opened);
            cursor = opened + MINUTE;
            count += 1;
        }
        if rows.len() < limit {
            if pages.peek().is_some() {
                return Err(ProbeError::Missing);
            }
            if cursor != end_ms {
                return Err(ProbeError::Unavailable);
            }
            break;
        }
    }
    if let Some(next) = next {
        if cursor >= end_ms {
            return Err(ProbeError::Missing);
        }
        return page_limit(next, target, cursor, end_ms).map(|_| ());
    }
    if cursor != end_ms {
        return Err(ProbeError::Missing);
    }
    (count == 2).then_some(()).ok_or(ProbeError::Unavailable)
}

fn valid_depth(payload: &Value, target: &str) -> bool {
    payload["lastUpdateId"].as_u64().is_some()
        && ["s", "symbol"].iter().all(|key| {
            payload
                .get(*key)
                .is_none_or(|symbol| symbol.as_str() == Some(target))
        })
        && ["bids", "asks"].iter().all(|key| {
            payload[*key].as_array().is_some_and(|rows| {
                (1..=5).contains(&rows.len())
                    && rows.iter().all(|row| {
                        row.as_array().is_some_and(|pair| {
                            pair.len() == 2
                                && pair.iter().all(|field| {
                                    wire_decimal(field)
                                        .is_ok_and(|n| !n.is_negative() || n.is_zero())
                                })
                        })
                    })
            })
        })
}

fn depth_subscription(effect: &TransportRequest, target: &str) -> Checked<u64> {
    let TransportRequest::Open { route, subscribe } = effect else {
        return Err(ProbeError::Missing);
    };
    let topic = format!("{}@depth5@100ms", target.to_ascii_lowercase());
    let subscription = decode(subscribe).ok_or(ProbeError::Missing)?;
    if route.path != "/ws"
        || subscription
            .as_object()
            .is_none_or(|object| object.len() != 3)
        || subscription["method"] != "SUBSCRIBE"
        || !subscription["params"]
            .as_array()
            .is_some_and(|p| p.len() == 1 && p[0] == topic)
    {
        return Err(ProbeError::Missing);
    }
    subscription["id"].as_u64().ok_or(ProbeError::Missing)
}

fn realtime(current: &[&ProbeObservation], target: &str) -> Checked<()> {
    let mut transport = current.iter().copied();
    let open = transport.next().ok_or(ProbeError::Missing)?;
    let subscription_id = depth_subscription(&open.request, target)?;
    if !matches!(open.outcome, TransportResult::Opened(_)) {
        return Err(transport_error(&open.outcome));
    }
    let mut frames = 0;
    while let Some(row) = transport.next() {
        if row.opened_by != Some(open.id)
            || !matches!(row.request, TransportRequest::Receive { .. })
        {
            return Err(ProbeError::Missing);
        }
        let frame = match &row.outcome {
            TransportResult::StreamMessage(frame) => frame,
            TransportResult::StreamEnded => return Err(ProbeError::Unavailable),
            other => return Err(transport_error(other)),
        };
        frames += 1;
        if frame.kind == FrameKind::Text {
            let payload = decode(&frame.bytes).ok_or(ProbeError::Unavailable)?;
            let ack = payload.get("result").is_some_and(Value::is_null)
                && payload["id"].as_u64() == Some(subscription_id);
            if !ack {
                if !valid_depth(&payload, target) {
                    return Err(ProbeError::Unavailable);
                }
                // The provider closes the socket after its first snapshot.
                if let Some(last) = transport.next()
                    && (last.opened_by != Some(open.id)
                        || !matches!(last.request, TransportRequest::Close { .. })
                        || transport.next().is_some())
                {
                    return Err(ProbeError::Missing);
                }
                return Ok(());
            }
        }
        if frames == 8 {
            return Err(ProbeError::Unavailable);
        }
    }
    Err(ProbeError::Missing)
}

pub(super) fn ready(
    kind: wit::ProbeCheckKind,
    target: &str,
    all: &[ProbeObservation],
    current: &[&ProbeObservation],
) -> Option<CheckVerdict> {
    let result = match kind {
        wit::ProbeCheckKind::Connectivity => server_time(current).map(|_| ()),
        wit::ProbeCheckKind::ReferenceData => reference(current, target).map(|_| ()),
        wit::ProbeCheckKind::HistoricalData => history(all, current, target, None),
        wit::ProbeCheckKind::RealtimeData => realtime(current, target),
        _ => return None,
    };
    Some(match result {
        Ok(()) => CheckVerdict::Ready,
        Err(ProbeError::Missing) => return None,
        Err(ProbeError::InvalidRange) => CheckVerdict::Failed("MARKET_DATA_REQUEST_INVALID"),
        Err(ProbeError::Unavailable) => CheckVerdict::Failed("MARKET_DATA_SOURCE_UNAVAILABLE"),
        Err(ProbeError::TimedOut) => CheckVerdict::Failed("MARKET_DATA_SOURCE_TIMEOUT"),
    })
}
