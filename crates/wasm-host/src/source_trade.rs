//! Check the Spot wire evidence at the plugin boundary before advancing its recovery cursor.

use super::{SourceObservation, SourceRaw, SourceRecorder, market_facts, source_failure, wit};
use crate::Result;
use crate::io::{FrameKind, Method, TransportRequest};
use onlyalpha_domain::{
    enums::OnlyOrderSide,
    market::{OnlyTradeTick, OnlyTradeTickInput},
    time::OnlyTimestamp,
    value::{ONLY_MAX_PRECISION, OnlyPrice, OnlyQuantity},
};
use serde_json::Value;

pub(super) fn validate_input(
    input: &wit::OperationRequest,
    config: &wit::Configuration,
) -> Result<()> {
    let (asset, stream_only) = match input {
        wit::OperationRequest::SpotTradeHistory(history) => (&history.instrument, false),
        wit::OperationRequest::SpotTradeSuffix(suffix) => (&suffix.instrument, false),
        wit::OperationRequest::SpotTradeStream(stream) => (&stream.instrument, false),
        wit::OperationRequest::SpotFacts((asset, wit::SpotFactFamily::Trades)) => (asset, true),
        _ => return Ok(()),
    };
    let wit::Configuration::Spot(config) = config else {
        return Err(source_failure("WASM_SOURCE_CONFIGURATION"));
    };
    if !market_facts::supports_spot_facts(config, stream_only) {
        return Err(source_failure("WASM_SOURCE_CONFIGURATION"));
    }
    if !market_facts::valid_spot_instrument(asset)
        || asset.price_precision > ONLY_MAX_PRECISION
        || asset.quantity_precision > ONLY_MAX_PRECISION
    {
        return Err(source_failure("WASM_SOURCE_TRADE_INSTRUMENT"));
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
pub(super) struct TradeCut {
    last: Option<i64>,
    baseline: bool,
}

pub(super) struct TradeCursor {
    instrument: wit::Instrument,
    max_observation_bytes: usize,
    page_size: u16,
    persisted: TradeCut,
    delivered: Option<i64>,
    known: std::collections::BTreeMap<i64, wit::Trade>,
    known_limit: usize,
}

impl TradeCursor {
    pub(super) fn open(
        input: &wit::SpotTradeStream,
        recorder: &mut dyn SourceRecorder,
        identity: &wit::Identity,
        artifact: &str,
        configuration: &wit::Configuration,
        max_observation_bytes: usize,
    ) -> Result<Self> {
        let wit::Configuration::Spot(config) = configuration else {
            return Err(source_failure("WASM_SOURCE_CONFIGURATION"));
        };
        let page_size = config.rest_page_size;
        let mut persisted = TradeCut::default();
        let (evidence, tick) = match &input.baseline {
            wit::TradeBaseline::Required => (None, None),
            wit::TradeBaseline::Recorded(record) => (Some(&record.evidence), Some(&record.tick)),
            wit::TradeBaseline::ProvenEmpty(receipt) => (Some(receipt), None),
        };
        if let Some(receipt) = evidence {
            if receipt.sequence == 0 || !crate::is_valid_sha256_hex(&receipt.sha256) {
                return Err(source_failure("WASM_SOURCE_TRADE_BASELINE"));
            }
            let mut row = recorder.read_confirmed(receipt)?;
            let recorded_instrument = match &row.operation {
                wit::OperationRequest::SpotTradeHistory(history) => &history.instrument,
                wit::OperationRequest::SpotTradeSuffix(suffix) => &suffix.instrument,
                wit::OperationRequest::SpotTradeStream(stream) => &stream.instrument,
                wit::OperationRequest::SpotFacts((instrument, wit::SpotFactFamily::Trades)) => {
                    instrument
                }
                _ => return Err(source_failure("WASM_SOURCE_TRADE_BASELINE")),
            };
            if &row.identity != identity
                || row.artifact != artifact
                || recorded_instrument != &input.instrument
            {
                return Err(source_failure("WASM_SOURCE_TRADE_BASELINE"));
            }
            let (last, proves_empty) =
                if let Some(pages) = TradePages::open(&row.operation, configuration)? {
                    let last = pages.recorded_tick(&mut row, max_observation_bytes)?;
                    (Some(last), false)
                } else {
                    if matches!(row.operation, wit::OperationRequest::SpotFacts(_))
                        && !matches!(row.raw, SourceRaw::Frame(_))
                    {
                        return Err(source_failure("WASM_SOURCE_TRADE_BASELINE"));
                    }
                    let wire = read_trades(
                        &row,
                        &input.instrument,
                        max_observation_bytes,
                        Some(page_size),
                    )?;
                    let raw = wire.decode()?;
                    let last = check_facts(&row, &input.instrument, &raw.trades)?;
                    (last, raw.establishes_baseline && raw.trades.is_empty())
                };
            persisted = match tick {
                Some(expected)
                    if row.value.facts.last() == Some(&wit::Fact::Trade(expected.clone())) =>
                {
                    TradeCut {
                        last,
                        baseline: true,
                    }
                }
                None if proves_empty => TradeCut {
                    last: None,
                    baseline: true,
                },
                _ => return Err(source_failure("WASM_SOURCE_TRADE_BASELINE")),
            };
        }
        Ok(Self {
            instrument: input.instrument.clone(),
            max_observation_bytes,
            page_size,
            persisted,
            delivered: persisted.last,
            known: persisted.last.zip(tick.cloned()).into_iter().collect(),
            known_limit: (config.recovery_buffer_events as usize).clamp(1, 100000),
        })
    }

    /// A future trade may authorize only the missing prefix on this subscription.
    pub(super) fn deferred_frame_end(
        &self,
        effect: &TransportRequest,
        raw: &SourceRaw,
    ) -> Result<i64> {
        let gap = || source_failure("WASM_SOURCE_TRADE_GAP");
        let (TransportRequest::Receive { .. }, SourceRaw::Frame(frame)) = (effect, raw) else {
            return Err(gap());
        };
        if frame.kind != FrameKind::Text || frame.bytes.len() > self.max_observation_bytes {
            return Err(gap());
        }
        let mut wire =
            onlyalpha_json::parse_record(&frame.bytes, frame.bytes.len()).map_err(|_| gap())?;
        if let Some(topic) = wire.get("stream") {
            if topic.as_str()
                != Some(format!("{}@trade", self.instrument.raw_symbol.to_lowercase()).as_str())
            {
                return Err(gap());
            }
            wire = wire.get_mut("data").ok_or_else(gap)?.take();
        }
        if wire["e"] != "trade" || wire["s"] != self.instrument.raw_symbol {
            return Err(gap());
        }
        let rows = OwnedTrades {
            rows: vec![wire],
            websocket: true,
            establishes_baseline: false,
        };
        let decoded = rows.decode()?;
        let [trade] = decoded.trades.as_slice() else {
            return Err(gap());
        };
        canonical_trade(trade, &self.instrument)?;
        let first = self.next_id().ok_or_else(gap)?;
        if trade.id <= first {
            return Err(gap());
        }
        trade.id.checked_sub(1).ok_or_else(gap)
    }
    pub(super) fn check_gap_request(&self, effect: &TransportRequest, last: i64) -> Result<()> {
        let gap = || source_failure("WASM_SOURCE_TRADE_GAP");
        let TransportRequest::Http(http) = effect else {
            return Err(gap());
        };
        let (from, limit) = super::trade_stream::continuous_page(
            http,
            &self.instrument.raw_symbol,
            self.page_size,
        )?;
        let first = self.next_id().filter(|n| *n <= last).ok_or_else(gap)?;
        let count = (i128::from(last) - i128::from(first) + 1).min(i128::from(self.page_size));
        if from != Some(first) || limit as i128 != count {
            return Err(gap());
        }
        Ok(())
    }
    pub(super) fn check_observation(&self, row: &mut SourceObservation) -> Result<TradeCut> {
        let wire = read_trades(
            row,
            &self.instrument,
            self.max_observation_bytes,
            Some(self.page_size),
        )?;
        let raw = wire.decode()?;
        if matches!(row.raw, SourceRaw::Frame(_))
            && let [trade] = raw.trades.as_slice()
            && self.persisted.last.is_some_and(|n| trade.id <= n)
        {
            let expected = canonical_trade(trade, &self.instrument)?;
            if !row.value.facts.is_empty() || self.known.get(&trade.id) != Some(&expected) {
                return Err(source_failure("WASM_SOURCE_TRADE_REPLAY_CONFLICT"));
            }
            bind_metadata(&mut row.value, &raw.trades)?;
            return Ok(self.persisted);
        }
        let last = check_facts(row, &self.instrument, &raw.trades)?;
        bind_metadata(&mut row.value, &raw.trades)?;
        let prior = self.persisted;
        if let Some(first) = raw.trades.first() {
            if let Some(previous) = prior.last {
                if previous.checked_add(1) != Some(first.id) {
                    return Err(source_failure("WASM_SOURCE_TRADE_GAP"));
                }
            } else if !prior.baseline && !raw.establishes_baseline {
                return Err(source_failure("WASM_SOURCE_TRADE_BASELINE"));
            }
        }
        Ok(TradeCut {
            last: last.or(prior.last),
            baseline: prior.baseline || raw.establishes_baseline,
        })
    }

    pub(super) fn confirm(&mut self, update: TradeCut, facts: &[wit::Fact]) {
        for fact in facts {
            if let wit::Fact::Trade(t) = fact
                && let Ok(id) = t.trade_id.parse()
            {
                self.known.insert(id, t.clone());
                while self.known.len() > self.known_limit {
                    self.known.pop_first();
                }
            }
        }
        self.persisted = update;
    }

    pub(super) fn next_id(&self) -> Option<i64> {
        self.persisted.last?.checked_add(1)
    }

    pub(super) fn has_baseline(&self) -> bool {
        self.persisted.baseline
    }

    pub(super) fn deliver(&mut self, event: &wit::TradeStreamEvent) -> Result<Option<i64>> {
        let mut cut = self.delivered;
        for fact in &event.observed.facts {
            let wit::Fact::Trade(tick) = fact else {
                return Err(source_failure("WASM_SOURCE_TRADE_FACT"));
            };
            let id = tick
                .trade_id
                .parse::<i64>()
                .map_err(|_| source_failure("WASM_SOURCE_TRADE_FACT"))?;
            if cut.is_some_and(|previous| previous.checked_add(1) != Some(id)) {
                return Err(source_failure("WASM_SOURCE_TRADE_GAP"));
            }
            cut = Some(id);
        }
        if event.checkpoint_id != cut
            || (event.state == wit::TradeContinuity::Ready
                && (!self.persisted.baseline || cut != self.persisted.last))
        {
            return Err(source_failure("WASM_SOURCE_TRADE_CHECKPOINT"));
        }
        self.delivered = cut;
        Ok(cut)
    }
}

struct RawTrades<'a> {
    trades: Vec<RawTrade<'a>>,
    establishes_baseline: bool,
}

struct RawTrade<'a> {
    id: i64,
    event_ns: i64,
    price: &'a str,
    quantity: &'a str,
    seller_initiated: bool,
}

fn bind_metadata(value: &mut wit::Observation, trades: &[RawTrade<'_>]) -> Result<()> {
    let (event_id, sequence, event_ns) = match trades {
        [trade] => (
            Some(trade.id.to_string()),
            Some(trade.id),
            Some(trade.event_ns),
        ),
        _ => (None, None, None),
    };
    if value
        .provider_event_id
        .as_ref()
        .is_some_and(|id| Some(id) != event_id.as_ref())
        || value
            .provider_sequence
            .is_some_and(|id| Some(id) != sequence)
        || value.event_ns.is_some_and(|ns| Some(ns) != event_ns)
    {
        return Err(source_failure("WASM_SOURCE_TRADE_METADATA"));
    }
    value.provider_event_id = event_id;
    value.provider_sequence = sequence;
    value.event_ns = event_ns;
    Ok(())
}

/// A single subscribed connection makes no claim about continuity across frames.
pub(super) fn check_trade_frame(
    row: &mut SourceObservation,
    instrument: &wit::Instrument,
) -> Result<()> {
    let SourceRaw::Frame(frame) = &row.raw else {
        return Err(source_failure("WASM_SOURCE_TRADE_WIRE"));
    };
    let wire = read_trades(row, instrument, frame.bytes.len(), None)?;
    let raw = wire.decode()?;
    check_facts(row, instrument, &raw.trades)?;
    bind_metadata(&mut row.value, &raw.trades)
}

#[derive(Clone, Copy)]
enum PagePosition {
    Locator,
    Raw {
        first: i64,
        previous_ns: Option<i64>,
    },
    Complete,
}

/// The next REST page justified by the already confirmed responses of this operation.
#[derive(Clone, Copy)]
pub(super) struct TradePages {
    page_size: u16,
    position: PagePosition,
}

impl TradePages {
    pub(super) fn open(
        input: &wit::OperationRequest,
        config: &wit::Configuration,
    ) -> Result<Option<Self>> {
        let position = match input {
            wit::OperationRequest::SpotTradeHistory(_) => PagePosition::Locator,
            wit::OperationRequest::SpotTradeSuffix(input) => PagePosition::Raw {
                first: input.first_id,
                previous_ns: None,
            },
            _ => return Ok(None),
        };
        let wit::Configuration::Spot(spot) = config else {
            return Err(source_failure("WASM_SOURCE_CONFIGURATION"));
        };
        Ok(Some(Self {
            page_size: spot.rest_page_size,
            position,
        }))
    }

    pub(super) fn require_complete(&self) -> Result<()> {
        if matches!(self.position, PagePosition::Complete) {
            Ok(())
        } else {
            Err(source_failure("WASM_SOURCE_TRADE_GAP"))
        }
    }

    /// The recorder has already confirmed the page prefix. Recheck this page's own selector
    /// and window projection before accepting its final recorded fact as a streaming baseline.
    fn recorded_tick(mut self, row: &mut SourceObservation, byte_limit: usize) -> Result<i64> {
        let invalid = || source_failure("WASM_SOURCE_TRADE_BASELINE");
        let (TransportRequest::Http(request), SourceRaw::Http(response)) = (&row.request, &row.raw)
        else {
            return Err(invalid());
        };
        if response.bytes.len() > byte_limit {
            return Err(invalid());
        }
        let first: i64 = request
            .parameters()
            .iter()
            .find(|(key, _)| key == "fromId")
            .and_then(|(_, value)| value.parse().ok())
            .filter(|&id| id >= 0)
            .ok_or_else(invalid)?;
        if let wit::OperationRequest::SpotTradeSuffix(suffix) = &row.operation
            && !(suffix.first_id..=suffix.last_id).contains(&first)
        {
            return Err(invalid());
        }
        self.position = PagePosition::Raw {
            first,
            previous_ns: None,
        };
        self.check(row)?;
        match row.value.facts.last() {
            Some(wit::Fact::Trade(tick)) => tick.trade_id.parse().map_err(|_| invalid()),
            _ => Err(invalid()),
        }
    }

    pub(super) fn check_request(
        &self,
        request: &TransportRequest,
        input: &wit::OperationRequest,
    ) -> Result<usize> {
        let invalid = || source_failure("WASM_SOURCE_TRADE_WIRE");
        let TransportRequest::Http(request) = request else {
            return Err(invalid());
        };
        if request.method() != Method::Get || !request.body().is_empty() {
            return Err(invalid());
        }
        let parameter = |name: &str| {
            request
                .parameters()
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        let (instrument, window, last_id) = page_input(input)?;
        if parameter("symbol") != Some(instrument.raw_symbol.as_str()) {
            return Err(invalid());
        }
        match self.position {
            PagePosition::Complete => Err(source_failure("WASM_SOURCE_TRADE_GAP")),
            PagePosition::Locator => {
                let range = window.ok_or_else(invalid)?;
                if request.route().path != "/api/v3/aggTrades"
                    || request.parameters().len() != 4
                    || parameter("startTime") != Some(range.start.to_string().as_str())
                    || parameter("endTime") != Some((range.end - 1).to_string().as_str())
                    || parameter("limit") != Some("1")
                {
                    return Err(invalid());
                }
                Ok(1)
            }
            PagePosition::Raw { first, .. } => {
                let limit = last_id.map_or(i64::from(self.page_size), |last| {
                    (last - first).min(i64::from(self.page_size) - 1) + 1
                });
                if request.route().path != "/api/v3/historicalTrades"
                    || request.parameters().len() != 3
                    || parameter("fromId") != Some(first.to_string().as_str())
                    || parameter("limit") != Some(limit.to_string().as_str())
                {
                    return Err(invalid());
                }
                Ok(limit as usize)
            }
        }
    }

    pub(super) fn check(&self, row: &mut SourceObservation) -> Result<Self> {
        let invalid = || source_failure("WASM_SOURCE_TRADE_WIRE");
        let gap = || source_failure("WASM_SOURCE_TRADE_GAP");
        let limit = self.check_request(&row.request, &row.operation)?;
        let SourceRaw::Http(response) = &row.raw else {
            return Err(invalid());
        };
        if response.status != 200 {
            return Err(invalid());
        }
        let Value::Array(rows) =
            onlyalpha_json::parse_record(&response.bytes, response.bytes.len())
                .map_err(|_| invalid())?
        else {
            return Err(invalid());
        };
        if rows.len() > limit {
            return Err(invalid());
        }
        let (instrument, window, last_id) = page_input(&row.operation)?;
        let position = match self.position {
            PagePosition::Complete => return Err(gap()),
            PagePosition::Locator => {
                check_facts(row, instrument, &[])?;
                bind_metadata(&mut row.value, &[])?;
                match rows.as_slice() {
                    [] => PagePosition::Complete,
                    [locator] => PagePosition::Raw {
                        first: locator["f"]
                            .as_i64()
                            .filter(|id| *id >= 0)
                            .ok_or_else(invalid)?,
                        previous_ns: None,
                    },
                    _ => return Err(invalid()),
                }
            }
            PagePosition::Raw {
                first,
                mut previous_ns,
            } => {
                let count = rows.len();
                let wire = OwnedTrades {
                    rows,
                    websocket: false,
                    establishes_baseline: false,
                };
                let mut raw = wire.decode()?.trades;
                for (offset, trade) in raw.iter().enumerate() {
                    if first.checked_add(offset as i64) != Some(trade.id)
                        || (window.is_some() && previous_ns.is_some_and(|ns| trade.event_ns < ns))
                    {
                        return Err(gap());
                    }
                    previous_ns = Some(trade.event_ns);
                }
                let end_id = raw.last().map(|trade| trade.id);
                let complete = match window {
                    Some(range) => {
                        let crossed_end = previous_ns.is_some_and(|ns| ns / 1_000_000 >= range.end);
                        raw.retain(|trade| range.contains(&(trade.event_ns / 1_000_000)));
                        crossed_end || count < limit
                    }
                    None if count == 0 => return Err(gap()),
                    None => end_id == last_id,
                };
                check_facts(row, instrument, &raw)?;
                bind_metadata(&mut row.value, &raw)?;
                if complete {
                    PagePosition::Complete
                } else {
                    PagePosition::Raw {
                        first: end_id.and_then(|id| id.checked_add(1)).ok_or_else(gap)?,
                        previous_ns,
                    }
                }
            }
        };
        Ok(Self { position, ..*self })
    }
}

type PageInput<'a> = (
    &'a wit::Instrument,
    Option<std::ops::Range<i64>>,
    Option<i64>,
);

fn page_input(input: &wit::OperationRequest) -> Result<PageInput<'_>> {
    match input {
        wit::OperationRequest::SpotTradeHistory(history) => Ok((
            &history.instrument,
            Some(history.start_ms..history.end_ms),
            None,
        )),
        wit::OperationRequest::SpotTradeSuffix(suffix) => {
            Ok((&suffix.instrument, None, Some(suffix.last_id)))
        }
        _ => Err(source_failure("WASM_SOURCE_TRADE_WIRE")),
    }
}

fn read_trades(
    row: &SourceObservation,
    instrument: &wit::Instrument,
    max_observation_bytes: usize,
    page_size: Option<u16>,
) -> Result<OwnedTrades> {
    let error = || source_failure("WASM_SOURCE_TRADE_WIRE");
    let parse = |bytes: &[u8]| {
        if bytes.len() > max_observation_bytes {
            return Err(error());
        }
        onlyalpha_json::parse_record(bytes, bytes.len()).map_err(|_| error())
    };
    match (&row.request, &row.raw) {
        (TransportRequest::Receive { .. }, SourceRaw::Frame(frame))
            if frame.kind == FrameKind::Text =>
        {
            let mut wire = parse(&frame.bytes)?;
            if let Some(stream) = wire.get("stream") {
                let expected = format!("{}@trade", instrument.raw_symbol.to_lowercase());
                if stream.as_str() != Some(expected.as_str()) {
                    return Err(error());
                }
                wire = wire
                    .as_object_mut()
                    .and_then(|envelope| envelope.remove("data"))
                    .ok_or_else(error)?;
            }
            if wire["e"] == "trade" && wire["s"] == instrument.raw_symbol {
                Ok(OwnedTrades {
                    rows: vec![wire],
                    websocket: true,
                    establishes_baseline: false,
                })
            } else if wire.as_object().is_some_and(|object| object.len() == 2)
                && wire.get("result").is_some_and(Value::is_null)
                && wire["id"].as_u64().is_some()
            {
                Ok(OwnedTrades {
                    rows: vec![],
                    websocket: true,
                    establishes_baseline: false,
                })
            } else {
                Err(error())
            }
        }
        (TransportRequest::Http(request), SourceRaw::Http(response)) if response.status == 200 => {
            let (from, limit) = super::trade_stream::continuous_page(
                request,
                &instrument.raw_symbol,
                page_size.ok_or_else(error)?,
            )?;
            let Value::Array(rows) = parse(&response.bytes)? else {
                return Err(error());
            };
            if rows.len() > limit {
                return Err(error());
            }
            if let Some(id) = from
                && rows.first().and_then(|row| row["id"].as_i64()) != Some(id)
            {
                return Err(source_failure("WASM_SOURCE_TRADE_GAP"));
            }
            Ok(OwnedTrades {
                rows,
                websocket: false,
                establishes_baseline: from.is_none(),
            })
        }
        _ => Err(error()),
    }
}

struct OwnedTrades {
    rows: Vec<Value>,
    websocket: bool,
    establishes_baseline: bool,
}

impl OwnedTrades {
    fn decode(&self) -> Result<RawTrades<'_>> {
        let [id, price, quantity, time, maker] = if self.websocket {
            ["t", "p", "q", "T", "m"]
        } else {
            ["id", "price", "qty", "time", "isBuyerMaker"]
        };
        let error = || source_failure("WASM_SOURCE_TRADE_WIRE");
        let trades = self
            .rows
            .iter()
            .map(|row| {
                Ok(RawTrade {
                    id: row[id].as_i64().filter(|id| *id >= 0).ok_or_else(error)?,
                    event_ns: row[time]
                        .as_i64()
                        .filter(|ts| *ts >= 0)
                        .and_then(|ts| ts.checked_mul(1_000_000))
                        .ok_or_else(error)?,
                    price: row[price].as_str().ok_or_else(error)?,
                    quantity: row[quantity].as_str().ok_or_else(error)?,
                    seller_initiated: row[maker].as_bool().ok_or_else(error)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(RawTrades {
            trades,
            establishes_baseline: self.establishes_baseline,
        })
    }
}

fn canonical_trade(wire: &RawTrade<'_>, instrument: &wit::Instrument) -> Result<wit::Trade> {
    let error = || source_failure("WASM_SOURCE_TRADE_FACT");
    let time = OnlyTimestamp::from_unix_nanos(wire.event_ns.into())
        .to_datetime_exact()
        .map_err(|_| error())?;
    let side = if wire.seller_initiated {
        OnlyOrderSide::Sell
    } else {
        OnlyOrderSide::Buy
    };
    let fact = OnlyTradeTick::new(OnlyTradeTickInput {
        instrument_id: instrument.id.parse().map_err(|_| error())?,
        ts_event: time,
        ts_init: time,
        sequence: wire.id.into(),
        source: market_facts::SPOT_FACT_SOURCE.to_owned(),
        trade_id: wire.id.to_string().parse().map_err(|_| error())?,
        price: OnlyPrice::new(
            market_facts::canonical_spot_decimal(wire.price, instrument.price_precision)
                .map_err(|_| error())?,
            instrument.price_precision,
        )
        .map_err(|_| error())?,
        quantity: OnlyQuantity::new(
            market_facts::canonical_spot_decimal(wire.quantity, instrument.quantity_precision)
                .map_err(|_| error())?,
            instrument.quantity_precision,
        )
        .map_err(|_| error())?,
        aggressor_side: Some(side),
    })
    .map_err(|_| error())?;
    Ok(wit::Trade {
        instrument: fact.instrument_id().to_string(),
        trade_id: fact.trade_id().to_string(),
        source: fact.source().clone(),
        sequence: fact.sequence().to_string(),
        event_at: fact.ts_event().to_string(),
        initialized_at: fact.ts_init().to_string(),
        price: (fact.price().value().to_string(), fact.price().precision()),
        quantity: (
            fact.quantity().value().to_string(),
            fact.quantity().precision(),
        ),
        aggressor: Some(side.as_str().to_owned()),
    })
}
fn check_trade(tick: &wit::Trade, wire: &RawTrade<'_>, instrument: &wit::Instrument) -> Result<()> {
    if tick != &canonical_trade(wire, instrument)? {
        return Err(source_failure("WASM_SOURCE_TRADE_FACT"));
    }
    Ok(())
}

fn check_facts(
    row: &SourceObservation,
    instrument: &wit::Instrument,
    raw: &[RawTrade<'_>],
) -> Result<Option<i64>> {
    let error = || source_failure("WASM_SOURCE_TRADE_FACT");
    if row.value.facts.len() != raw.len() {
        return Err(error());
    }
    let mut last: Option<i64> = None;
    for (candidate, wire) in row.value.facts.iter().zip(raw) {
        let wit::Fact::Trade(tick) = candidate else {
            return Err(error());
        };
        check_trade(tick, wire, instrument)?;
        if last.is_some_and(|previous| previous.checked_add(1) != Some(wire.id)) {
            return Err(source_failure("WASM_SOURCE_TRADE_GAP"));
        }
        last = Some(wire.id);
    }
    Ok(last)
}
