//! Bind formal Spot Bar observations to the actual K-line route, page or stream frame.
use super::{
    Bar, Configuration, Error, Fact, OperationRequest, Result, SourceObservation, SourceRaw,
    TransportResult, market_facts, source_failure, wit,
};
use crate::io::{FrameKind, HttpRequest, Method, TransportRequest};
use onlyalpha_domain::time::OnlyTimestamp;
use onlyalpha_json::{JsonLimits, Value, json};

const REST: &str = "/api/v3/klines";
const MINUTE: i64 = 60_000;

fn bad_request() -> Error {
    source_failure("WASM_SOURCE_BAR_REQUEST")
}
fn bad_fact() -> Error {
    source_failure("WASM_SOURCE_FACT_RELATION")
}

pub(super) fn invalid() -> wit::SourceError {
    wit::SourceError {
        kind: wit::ErrorKind::Invalid,
        code: "MARKET_DATA_REQUEST_INVALID".into(),
    }
}
pub(super) fn unavailable() -> wit::SourceError {
    wit::SourceError {
        kind: wit::ErrorKind::Unavailable,
        code: "MARKET_DATA_SOURCE_UNAVAILABLE".into(),
    }
}
pub(super) fn evidence_error() -> wit::SourceError {
    wit::SourceError {
        kind: wit::ErrorKind::Evidence,
        code: "MARKET_DATA_DURABILITY_UNAVAILABLE".into(),
    }
}
type Decoded<T> = std::result::Result<T, wit::SourceError>;

fn interval(minutes: u16) -> Option<&'static str> {
    Some(match minutes {
        1 => "1m",
        3 => "3m",
        5 => "5m",
        15 => "15m",
        30 => "30m",
        60 => "1h",
        120 => "2h",
        240 => "4h",
        _ => return None,
    })
}

pub(super) fn decode(bytes: &[u8]) -> std::result::Result<Value, onlyalpha_json::JsonError> {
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
}

/// The same native interval row is used by REST and by the fields inside a WS K-line frame.
pub(super) fn kline(
    raw: &Value,
    instrument_id: &str,
    minutes: u16,
    price_precision: u8,
    quantity_precision: u8,
    closed: bool,
) -> Option<Bar> {
    decode_kline(
        raw,
        instrument_id,
        minutes,
        price_precision,
        quantity_precision,
        closed,
    )
    .ok()
}

fn decode_kline(
    raw: &Value,
    instrument_id: &str,
    minutes: u16,
    price_precision: u8,
    quantity_precision: u8,
    closed: bool,
) -> Decoded<Bar> {
    let row = raw
        .as_array()
        .filter(|r| r.len() >= 11)
        .ok_or_else(unavailable)?;
    interval(minutes).ok_or_else(invalid)?;
    let stride = i64::from(minutes) * MINUTE;
    let open_ms = row[0]
        .as_i64()
        .filter(|n| *n >= 0 && *n % stride == 0)
        .ok_or_else(invalid)?;
    let end_ms = open_ms.checked_add(stride).ok_or_else(invalid)?;
    if row[6].as_i64() != Some(end_ms - 1) {
        return Err(invalid());
    }
    let start = OnlyTimestamp::from_unix_millis(open_ms.into())
        .to_datetime_exact()
        .map_err(|_| invalid())?;
    let end = OnlyTimestamp::from_unix_millis(end_ms.into())
        .to_datetime_exact()
        .map_err(|_| invalid())?
        .to_string();
    let amount = |field: &Value, precision| -> Decoded<(String, u8)> {
        let value = market_facts::canonical_spot_decimal(
            field.as_str().ok_or_else(unavailable)?,
            precision,
        )
        .map_err(|_| unavailable())?;
        Ok((value.to_string(), precision))
    };
    // 聚合成交量是行情事实。下单精度只作为规范表示的下界，不能截断原件。
    let volume = |field: &Value, floor: u8| -> Decoded<(String, u8)> {
        use onlyalpha_domain::value::ONLY_MAX_PRECISION;
        if floor > ONLY_MAX_PRECISION {
            return Err(unavailable());
        }
        let value = market_facts::canonical_spot_decimal(
            field.as_str().ok_or_else(unavailable)?,
            ONLY_MAX_PRECISION,
        )
        .map_err(|_| unavailable())?;
        let digits = u8::try_from(value.fractional_precision()).map_err(|_| unavailable())?;
        Ok((value.to_string(), floor.max(digits)))
    };
    let bar = Bar {
        instrument: instrument_id.into(),
        semantic: wit::BarSemantic {
            formation: wit::Formation::Minutes(minutes),
            price: wit::PriceKind::Trade,
            adjustment: wit::Adjustment::Raw,
        },
        open: amount(&row[1], price_precision)?,
        high: amount(&row[2], price_precision)?,
        low: amount(&row[3], price_precision)?,
        close: amount(&row[4], price_precision)?,
        volume: volume(&row[5], quantity_precision)?,
        quote_volume: Some(volume(
            &row[7],
            price_precision
                .checked_add(quantity_precision)
                .ok_or_else(unavailable)?,
        )?),
        turnover: None,
        trade_count: Some(
            row[8]
                .as_i64()
                .filter(|n| *n >= 0)
                .ok_or_else(unavailable)?
                .to_string(),
        ),
        open_interest: None,
        start: start.to_string(),
        end: end.clone(),
        event_at: end.clone(),
        initialized_at: end,
        closed,
        revision: "0".into(),
        adjustment: wit::Adjustment::Raw,
        day: start.date().to_string(),
        session_kind: "CONTINUOUS".into(),
    };
    market_facts::validate_bar(&bar).map_err(|_| unavailable())?;
    Ok(bar)
}

#[derive(Clone, Copy)]
pub(super) struct Window {
    cursor: i64,
    end: i64,
}

pub(super) enum Observation {
    Page { next: Option<Window>, gap: bool },
    Frame { preview: Option<Box<Bar>> },
    Failed(wit::SourceError),
}

/// A page has a single outcome. Defer its cursor change until the recorder confirms the whole page.
struct Page {
    facts: Vec<Fact>,
    next: Option<Window>,
    gap: bool,
}

pub(super) struct SpotKlines {
    symbol: String,
    instrument: String,
    price: u8,
    quantity: u8,
    minutes: u16,
}

pub(super) struct SpotBars {
    klines: SpotKlines,
    limit: usize,
    resume_limit: u16,
    stream: bool,
    last: Option<i64>,
    known: std::collections::BTreeMap<i64, Bar>,
    window: Option<Window>,
    subscription_id: Option<u64>,
    handle: Option<u64>,
    recovery_gap: bool,
}

impl SpotKlines {
    pub(super) fn new(input: &wit::MarketHistory) -> Result<Self> {
        let asset = &input.instrument;
        if interval(input.minutes).is_none() || !market_facts::valid_spot_instrument(asset) {
            return Err(bad_request());
        }
        Ok(Self {
            symbol: asset.raw_symbol.clone(),
            instrument: asset.id.clone(),
            price: asset.price_precision,
            quantity: asset.quantity_precision,
            minutes: input.minutes,
        })
    }

    pub(super) fn stride(&self) -> i64 {
        i64::from(self.minutes) * MINUTE
    }

    pub(super) fn verify_http(
        &self,
        req: &HttpRequest,
        window: std::ops::Range<i64>,
        limit: usize,
    ) -> Result<()> {
        let parameters = req.parameters();
        if req.route().path != REST
            || req.method() != Method::Get
            || !req.body().is_empty()
            || parameters.len() != 5
            || [
                ("symbol", self.symbol.as_str()),
                ("interval", interval(self.minutes).ok_or_else(bad_request)?),
                ("startTime", &window.start.to_string()),
                ("endTime", &(window.end - 1).to_string()),
                ("limit", &limit.to_string()),
            ]
            .into_iter()
            .any(|(key, value)| !parameters.iter().any(|(k, v)| k == key && v == value))
        {
            return Err(bad_request());
        }
        Ok(())
    }

    pub(super) fn verify_subscription(
        &self,
        route: &crate::io::Route,
        subscribe: &[u8],
    ) -> Result<u64> {
        let subscription = decode(subscribe).map_err(|_| bad_request())?;
        let topic = format!(
            "{}@kline_{}",
            self.symbol.to_ascii_lowercase(),
            interval(self.minutes).ok_or_else(bad_request)?
        );
        if route.path != "/ws"
            || !subscription.as_object().is_some_and(|o| o.len() == 3)
            || subscription["method"] != "SUBSCRIBE"
            || subscription["params"] != json!([topic])
        {
            return Err(bad_request());
        }
        subscription["id"].as_u64().ok_or_else(bad_request)
    }

    pub(super) fn is_ack(raw: &Value, subscription: Option<u64>) -> bool {
        raw.as_object().is_some_and(|o| o.len() == 2)
            && raw.get("result") == Some(&Value::Null)
            && raw["id"]
                .as_u64()
                .is_some_and(|id| subscription == Some(id))
    }

    pub(super) fn decode_page_rows<'a>(
        &'a self,
        response: &super::Response,
        limit: usize,
    ) -> Decoded<impl ExactSizeIterator<Item = Decoded<(i64, Bar)>> + use<'a>> {
        if response.status != 200 {
            return Err(unavailable());
        }
        let raw = decode(&response.bytes).map_err(|_| unavailable())?;
        let Value::Array(rows) = raw else {
            return Err(unavailable());
        };
        if rows.len() > limit {
            return Err(unavailable());
        }
        Ok(rows.into_iter().map(|row| {
            let bar = decode_kline(
                &row,
                &self.instrument,
                self.minutes,
                self.price,
                self.quantity,
                true,
            )?;
            let open = row[0].as_i64().ok_or_else(invalid)?;
            Ok((open, bar))
        }))
    }

    pub(super) fn decode_frame(&self, raw: &Value) -> Decoded<(Bar, i64)> {
        let k = &raw["k"];
        if raw["e"] != "kline"
            || raw["s"] != self.symbol
            || k["s"] != self.symbol
            || k["i"].as_str() != interval(self.minutes)
        {
            return Err(invalid());
        }
        let event_ns = raw["E"]
            .as_i64()
            .filter(|n| *n >= 0)
            .and_then(|n| n.checked_mul(1_000_000))
            .ok_or_else(invalid)?;
        let closed = k["x"].as_bool().ok_or_else(invalid)?;
        let row = json!([
            k["t"], k["o"], k["h"], k["l"], k["c"], k["v"], k["T"], k["q"], k["n"], k["V"], k["Q"],
            "0"
        ]);
        let bar = decode_kline(
            &row,
            &self.instrument,
            self.minutes,
            self.price,
            self.quantity,
            closed,
        )?;
        Ok((bar, event_ns))
    }
}

impl SpotBars {
    pub(super) fn open(request: &OperationRequest, config: &Configuration) -> Result<Option<Self>> {
        let (input, stream, last) = match request {
            OperationRequest::History(input) => (input, false, None),
            OperationRequest::StreamBars((input, last)) => (input, true, *last),
            _ => return Ok(None),
        };
        let Configuration::Spot(config) = config else {
            return Err(bad_request());
        };
        let klines = SpotKlines::new(input)?;
        let stride = klines.stride();
        if !(1..=1000).contains(&config.rest_page_size)
            || last.is_some_and(|n| n < 0)
            || (!stream
                && (input.start_ms % stride != 0
                    || input.end_ms % stride != 0
                    || input.end_ms - input.start_ms > 7 * 24 * 60 * MINUTE))
        {
            return Err(bad_request());
        }
        Ok(Some(Self {
            klines,
            limit: usize::from(config.rest_page_size),
            resume_limit: config.resume_max_bars,
            stream,
            last,
            known: Default::default(),
            window: (!stream).then_some(Window {
                cursor: input.start_ms,
                end: input.end_ms,
            }),
            subscription_id: None,
            handle: None,
            recovery_gap: true,
        }))
    }

    fn stride(&self) -> i64 {
        self.klines.stride()
    }

    fn verify_http(&self, req: &HttpRequest) -> Result<()> {
        let window = self.window.ok_or_else(bad_request)?;
        self.klines
            .verify_http(req, window.cursor..window.end, self.limit)
    }

    pub(super) fn verify_request(&self, effect: &TransportRequest) -> Result<()> {
        match effect {
            TransportRequest::Http(req) => self.verify_http(req),
            TransportRequest::Open { route, subscribe } if self.stream && self.handle.is_none() => {
                self.klines.verify_subscription(route, subscribe)?;
                Ok(())
            }
            TransportRequest::Receive { stream } | TransportRequest::Close { stream }
                if self.handle == Some(*stream) =>
            {
                Ok(())
            }
            _ => Err(bad_request()),
        }
    }

    pub(super) fn completed(
        &mut self,
        effect: &TransportRequest,
        outcome: &TransportResult,
        now_ns: i64,
        actual_handle: Option<u64>,
    ) -> Result<()> {
        match (effect, outcome) {
            (TransportRequest::Open { route, subscribe }, TransportResult::Opened(_)) => {
                self.handle = Some(actual_handle.ok_or_else(bad_request)?);
                self.subscription_id = Some(self.klines.verify_subscription(route, subscribe)?);
                let stride = self.stride();
                let last = (now_ns / 1_000_000).div_euclid(stride) - 1;
                let first = self.last.unwrap_or(last);
                self.window =
                    (first >= 0 && first <= last && last - first <= i64::from(self.resume_limit))
                        .then(|| Window {
                            cursor: first * stride,
                            end: (last + 1) * stride,
                        });
                self.recovery_gap = self.window.is_none();
            }
            (TransportRequest::Close { .. }, TransportResult::Closed)
            | (TransportRequest::Receive { .. }, TransportResult::StreamEnded) => {
                self.subscription_id = None;
                self.handle = None;
                self.window = None;
                self.recovery_gap = true;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn require_complete(&self) -> Result<()> {
        if !self.stream && self.window.is_some() {
            return Err(source_failure("WASM_SOURCE_FINISH_RELATION"));
        }
        Ok(())
    }

    pub(super) fn delivered(&mut self, bar: &Bar) -> Result<()> {
        let seq = super::event_nanos(&bar.start)? / (self.stride() * 1_000_000);
        if self
            .last
            .is_some_and(|last| last.checked_add(1) != Some(seq))
        {
            return Err(source_failure("WASM_SOURCE_BAR_GAP"));
        }
        if bar.closed {
            self.last = Some(seq);
            self.known.insert(seq, bar.clone());
            while self.known.len() > usize::from(self.resume_limit) + 1 {
                self.known.pop_first();
            }
        }
        Ok(())
    }

    pub(super) fn require_ready(&self) -> Result<()> {
        if self.handle.is_none() || self.window.is_some() || self.recovery_gap {
            return Err(source_failure("WASM_SOURCE_BAR_GAP"));
        }
        Ok(())
    }

    pub(super) fn confirmed_overlap(&self, row: &SourceObservation) -> Result<usize> {
        if !self.stream {
            return Ok(0);
        }
        if let (Some(last), Some(Fact::Bar(first))) = (self.last, row.value.facts.first()) {
            let slot = super::event_nanos(&first.start)? / (self.stride() * 1_000_000);
            if slot <= last {
                match (self.known.get(&slot), &row.raw) {
                    (Some(known), _) if known == first => return Ok(1),
                    // A caller-supplied sequence has no local confirmed Bar until the REST anchor.
                    (None, SourceRaw::Http(_)) if slot == last => return Ok(1),
                    _ => return Err(source_failure("WASM_SOURCE_BAR_CONFLICT")),
                }
            }
        }
        Ok(0)
    }

    pub(super) fn confirm_overlap(&mut self, row: &SourceObservation, count: usize) {
        if count == 1
            && let (Some(last), SourceRaw::Http(_), Some(Fact::Bar(bar))) =
                (self.last, &row.raw, row.value.facts.first())
        {
            self.known.entry(last).or_insert_with(|| bar.clone());
        }
    }

    fn decode_page(&self, response: &super::Response, window: Window) -> Decoded<Page> {
        let rows = self.klines.decode_page_rows(response, self.limit)?;
        let full = rows.len() == self.limit;
        let mut next = window.cursor;
        let mut gap = false;
        let mut facts = Vec::with_capacity(rows.len());
        for row in rows {
            let (open, bar) = row?;
            if !(next..window.end).contains(&open) {
                return Err(unavailable());
            }
            gap |= self.stream && open != next;
            next = open.checked_add(self.stride()).ok_or_else(invalid)?;
            if i128::from(next) * 1_000_000 <= i128::from(response.received_at_ns) {
                facts.push(Fact::Bar(bar));
            } else if self.stream {
                gap = true;
            }
        }
        let remaining = (full && next < window.end).then_some(Window {
            cursor: next,
            end: window.end,
        });
        gap |= self.stream && remaining.is_none() && next != window.end;
        Ok(Page {
            facts,
            next: remaining,
            gap,
        })
    }

    pub(super) fn verify_observation(
        &self,
        observation: &mut SourceObservation,
    ) -> Result<Observation> {
        let value = &mut observation.value;
        if value.provider_event_id.is_some() || value.provider_sequence.is_some() {
            return Err(bad_fact());
        }
        match (&observation.request, &observation.raw) {
            (TransportRequest::Http(req), SourceRaw::Http(reply)) => {
                self.verify_http(req)?;
                if value.stream_id != "rest" || value.event_type != REST || value.event_ns.is_some()
                {
                    return Err(bad_fact());
                }
                let window = self.window.ok_or_else(bad_request)?;
                match self.decode_page(reply, window) {
                    Ok(page) if page.facts == value.facts => Ok(Observation::Page {
                        next: page.next,
                        gap: page.gap,
                    }),
                    Err(error) if value.facts.is_empty() => Ok(Observation::Failed(error)),
                    _ => Err(bad_fact()),
                }
            }
            (TransportRequest::Receive { stream }, SourceRaw::Frame(frame))
                if self.handle == Some(*stream) && value.stream_id == "websocket" =>
            {
                let raw = if frame.kind == FrameKind::Text {
                    decode(&frame.bytes).map_err(|_| unavailable())
                } else {
                    Err(invalid())
                };
                let event_type = raw
                    .as_ref()
                    .ok()
                    .and_then(|raw| raw["e"].as_str())
                    .filter(|name| !name.is_empty())
                    .unwrap_or("UNKNOWN");
                if value.event_type != event_type {
                    return Err(bad_fact());
                }
                if raw
                    .as_ref()
                    .is_ok_and(|raw| SpotKlines::is_ack(raw, self.subscription_id))
                {
                    if value.event_ns.is_some() || !value.facts.is_empty() {
                        return Err(bad_fact());
                    }
                    return Ok(Observation::Frame { preview: None });
                }
                match raw.and_then(|raw| self.klines.decode_frame(&raw)) {
                    Ok((bar, event_ns)) => {
                        if value.event_ns.is_some_and(|claimed| claimed != event_ns) {
                            return Err(source_failure("WASM_SOURCE_BAR_TIMING"));
                        }
                        value.event_ns = Some(event_ns);
                        match (bar.closed, value.facts.as_slice()) {
                            (true, [Fact::Bar(claim)]) if *claim == bar => {
                                Ok(Observation::Frame { preview: None })
                            }
                            (false, []) => Ok(Observation::Frame {
                                preview: Some(Box::new(bar)),
                            }),
                            _ => Err(bad_fact()),
                        }
                    }
                    Err(error) if value.facts.is_empty() && value.event_ns.is_none() => {
                        Ok(Observation::Failed(error))
                    }
                    Err(_) => Err(bad_fact()),
                }
            }
            _ => Err(bad_fact()),
        }
    }

    pub(super) fn confirm(&mut self, observation: Observation) -> Decoded<Option<Box<Bar>>> {
        match observation {
            Observation::Page { next, gap } => {
                self.window = next;
                self.recovery_gap |= gap;
                Ok(None)
            }
            Observation::Frame { preview } => {
                self.subscription_id = None;
                Ok(preview)
            }
            Observation::Failed(error) => Err(error),
        }
    }
}
