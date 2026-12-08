use super::*;
use onlyalpha_data_source_binance::{
    reference_capture::read_json,
    spot_normalize::normalized_kline,
    usdm_reference_history::{self as reference_history, Family},
    wire::{native_interval, symbol},
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    market::OnlyBar,
    value::{OnlyPrice, OnlyQuantity},
};
enum Phase {
    Start,
    Transport,
    Record,
    Finish,
    Done,
}
struct ReferenceHistory {
    family: Family,
    data_version: String,
    facts: Vec<Fact>,
}

pub(super) struct History {
    input: MarketHistory,
    id: OnlyInstrumentId,
    interval: &'static str,
    stride: i64,
    limit: usize,
    cursor: i64,
    next: Option<i64>,
    request_id: u32,
    phase: Phase,
    bars: Vec<Bar>,
    temporary: bool,
    usdm: Option<UsdmHistoryKind>,
    reference: Option<ReferenceHistory>,
    receipts: Vec<io::Receipt>,
    total_bytes: usize,
    byte_limit: usize,
}
impl History {
    pub fn new(input: MarketHistory, c: &BinanceSpotConfig, temporary: bool) -> Result<Self> {
        let (interval, stride) = native_interval(input.minutes).map_err(|_| invalid())?;
        let duration = input
            .end_ms
            .checked_sub(input.start_ms)
            .filter(|n| *n > 0)
            .ok_or_else(invalid)?;
        let a = &input.instrument;
        if a.id.strip_suffix(".BINANCE") != Some(&a.raw_symbol)
            || !symbol(&a.raw_symbol)
            || a.instrument_type != "CRYPTO_SPOT"
            || a.asset_class != "CRYPTOCURRENCY"
            || a.market_type != "CASH"
            || input.start_ms < 0
            || input.start_ms % stride != 0
            || input.end_ms % stride != 0
            || (!temporary && duration > 7 * 24 * 60 * 60_000)
        {
            return Err(invalid());
        }
        let limit = if temporary {
            usize::try_from(duration / stride)
                .ok()
                .filter(|n| (1..=1000).contains(n))
                .ok_or_else(invalid)?
        } else {
            c.rest_page_size.into()
        };
        Ok(Self {
            id: a.id.parse().map_err(|_| invalid())?,
            cursor: input.start_ms,
            input,
            interval,
            stride,
            limit,
            next: None,
            request_id: 0,
            phase: Phase::Start,
            bars: vec![],
            temporary,
            usdm: None,
            reference: None,
            receipts: vec![],
            total_bytes: 0,
            byte_limit: c.max_response_bytes as usize,
        })
    }
    pub fn usdm(input: UsdmHistoryRequest, c: &BinanceUsdmConfig) -> Result<Self> {
        let funding = matches!(input.kind, UsdmHistoryKind::Funding);
        let a = &input.instrument;
        if a.id.strip_suffix("-PERP.BINANCE") != Some(&a.raw_symbol)
            || !symbol(&a.raw_symbol)
            || a.asset_class != "CRYPTOCURRENCY"
            || a.instrument_type != "CRYPTO_PERPETUAL"
            || a.market_type != "DERIVATIVE"
            || input.start_ms < 0
            || input.end_ms <= input.start_ms
            || input.data_version.trim().is_empty()
            || (!funding && (input.start_ms % 60_000 != 0 || input.end_ms % 60_000 != 0))
        {
            return Err(invalid());
        }
        let family = match input.kind {
            UsdmHistoryKind::Mark => Some(Family::Mark),
            UsdmHistoryKind::Index => Some(Family::Index),
            _ => None,
        };
        Ok(Self {
            id: a.id.parse().map_err(|_| invalid())?,
            cursor: input.start_ms,
            input: MarketHistory {
                instrument: input.instrument,
                minutes: 1,
                start_ms: input.start_ms,
                end_ms: input.end_ms,
            },
            interval: "1m",
            stride: if funding { 1 } else { 60_000 },
            limit: c
                .rest_page_size
                .min(if funding { 1000 } else { 1500 })
                .into(),
            next: None,
            request_id: 0,
            phase: Phase::Start,
            bars: vec![],
            temporary: false,
            byte_limit: c.max_response_bytes as usize,
            usdm: Some(input.kind),
            reference: family.map(|family| ReferenceHistory {
                family,
                data_version: input.data_version,
                facts: vec![],
            }),
            receipts: vec![],
            total_bytes: 0,
        })
    }
    fn endpoint(&self) -> (&'static str, &'static str, &'static str) {
        match self.usdm {
            None => ("klines", "/api/v3/klines", "symbol"),
            Some(UsdmHistoryKind::Contract) => ("usdm-contract", "/fapi/v1/klines", "symbol"),
            Some(UsdmHistoryKind::Mark) => Family::Mark.endpoint(),
            Some(UsdmHistoryKind::Index) => Family::Index.endpoint(),
            Some(UsdmHistoryKind::Funding) => ("usdm-funding", "/fapi/v1/fundingRate", "symbol"),
        }
    }
    fn request(&mut self) -> Result<Progress> {
        self.phase = Phase::Transport;
        self.request_id = self.request_id.checked_add(1).ok_or_else(invalid)?;
        let (route, _, key) = self.endpoint();
        let symbol = &self.input.instrument.raw_symbol;
        let query = if let Some(reference) = &self.reference {
            reference_history::request_parameters(
                reference.family,
                symbol,
                self.cursor,
                self.input.end_ms,
                self.limit,
            )
            .map_err(|_| invalid())?
        } else {
            let mut query = vec![
                (key.into(), symbol.clone()),
                ("startTime".into(), self.cursor.to_string()),
                ("endTime".into(), (self.input.end_ms - 1).to_string()),
                ("limit".into(), self.limit.to_string()),
            ];
            if !matches!(self.usdm, Some(UsdmHistoryKind::Funding)) {
                query.push(("interval".into(), self.interval.into()));
            }
            query
        };
        Ok(Progress::Transport(io::Request {
            id: self.request_id,
            effect: io::TransportEffect::Http(io::HttpRequest {
                method: io::Method::Get,
                route: route.into(),
                query,
                body: vec![],
            }),
        }))
    }
    fn finish(&mut self) -> Progress {
        self.phase = Phase::Done;
        let bars = std::mem::take(&mut self.bars);
        if self.usdm.is_some() {
            Progress::Done(OperationResult::Facts(ObservedFacts {
                receipts: std::mem::take(&mut self.receipts),
                facts: match &mut self.reference {
                    Some(reference) => std::mem::take(&mut reference.facts),
                    None => bars.into_iter().map(Fact::Bar).collect(),
                },
            }))
        } else {
            Progress::Done(OperationResult::Bars(bars))
        }
    }
    pub fn step(&mut self, input: StepInput, record: bool) -> Result<Progress> {
        let failed_formal_http = match (&self.phase, &input) {
            (Phase::Transport, StepInput::Transport(reply))
                if !self.temporary
                    && record
                    && reply.id == self.request_id
                    && matches!(reply.outcome, io::TransportResult::Http(_)) =>
            {
                Some(reply.id)
            }
            _ => None,
        };
        match self.advance(input, record) {
            Err(_) if failed_formal_http.is_some() => {
                // 原响应先交宿主核验并留存。失败页不能签发游标或提交事实。
                self.phase = Phase::Done;
                Ok(Progress::RecordObservation(Observation {
                    request_id: failed_formal_http.unwrap(),
                    stream_id: "rest".into(),
                    event_type: self.endpoint().1.into(),
                    provider_event_id: None,
                    provider_sequence: None,
                    event_ns: None,
                    facts: vec![],
                }))
            }
            result => result,
        }
    }
    fn advance(&mut self, input: StepInput, record: bool) -> Result<Progress> {
        if record == self.temporary {
            return Err(invalid());
        }
        match (&self.phase, input) {
            (Phase::Start, StepInput::Next) => self.request(),
            (Phase::Transport, StepInput::Transport(reply)) if reply.id == self.request_id => {
                let io::TransportResult::Http(r) = reply.outcome else {
                    return Err(invalid());
                };
                if r.status != 200 || r.bytes.len() > self.byte_limit || r.received_at_ns <= 0 {
                    return Err(invalid());
                }
                if self.usdm.is_some() {
                    self.total_bytes = self
                        .total_bytes
                        .checked_add(r.bytes.len())
                        .filter(|n| *n <= 8 * 1024 * 1024)
                        .ok_or_else(invalid)?;
                }
                if let Some(reference) = &mut self.reference {
                    let right =
                        reference_history::window_end(self.cursor, self.input.end_ms, self.limit)
                            .map_err(|_| invalid())?;
                    let page = reference_history::normalize_page(
                        &r.bytes,
                        reference.family,
                        &self.id,
                        &reference.data_version,
                        self.cursor,
                        right,
                        self.limit,
                        r.received_at_ns,
                    )
                    .map_err(|_| invalid())?;
                    self.next = page.next_cursor(self.input.end_ms);
                    let facts = page
                        .facts
                        .iter()
                        .map(super::usdm_row::price)
                        .collect::<Vec<_>>();
                    reference.facts.extend(facts.iter().cloned());
                    return Ok(self.record_page(reply.id, facts));
                }
                let doc = read_json(&r.bytes).map_err(|_| invalid())?;
                let rows = doc
                    .as_array()
                    .filter(|r| r.len() <= self.limit)
                    .ok_or_else(invalid)?;
                let mut next = self.cursor;
                let mut page = Vec::new();
                for row in rows {
                    let open = if matches!(self.usdm, Some(UsdmHistoryKind::Funding)) {
                        if row["symbol"] != self.input.instrument.raw_symbol {
                            return Err(invalid());
                        }
                        row["fundingTime"].as_i64()
                    } else {
                        let fields = row
                            .as_array()
                            .filter(|v| v.len() >= 11)
                            .ok_or_else(invalid)?;
                        let open = fields[0]
                            .as_i64()
                            .filter(|n| {
                                n % self.stride == 0
                                    && n.checked_add(self.stride - 1) == fields[6].as_i64()
                            })
                            .ok_or_else(invalid)?;
                        Some(open)
                    }
                    .filter(|n| (next..self.input.end_ms).contains(n))
                    .ok_or_else(invalid)?;
                    next = open.checked_add(self.stride).ok_or_else(invalid)?;
                    if matches!(self.usdm, Some(UsdmHistoryKind::Funding)) {
                        continue;
                    }
                    let bar = normalized_kline(
                        row,
                        &self.id,
                        self.input.instrument.price_precision,
                        self.input.instrument.quantity_precision,
                        self.input.minutes,
                    )
                    .map_err(|_| invalid())?;
                    if i128::from(next) * 1_000_000 <= i128::from(r.received_at_ns) {
                        page.push(wire_bar(&bar, self.input.minutes))
                    }
                }
                self.next = (rows.len() == self.limit && next < self.input.end_ms).then_some(next);
                self.bars.extend(page.iter().cloned());
                if self.temporary {
                    return Ok(self.finish());
                }
                Ok(self.record_page(reply.id, page.into_iter().map(Fact::Bar).collect()))
            }
            (Phase::Record, StepInput::Recorded(o)) if o.request_id == self.request_id => {
                if self.usdm.is_some() {
                    self.receipts.push(o.receipt);
                }
                if let Some(cursor) = self.next.take() {
                    self.cursor = cursor;
                    self.request()
                } else {
                    self.phase = Phase::Finish;
                    Ok(Progress::FinishRecording)
                }
            }
            (Phase::Finish, StepInput::RecordingFinished) => Ok(self.finish()),
            _ => Err(invalid()),
        }
    }

    fn record_page(&mut self, request_id: u32, facts: Vec<Fact>) -> Progress {
        self.phase = Phase::Record;
        Progress::RecordObservation(Observation {
            request_id,
            stream_id: "rest".into(),
            event_type: self.endpoint().1.into(),
            provider_event_id: None,
            provider_sequence: None,
            event_ns: None,
            facts,
        })
    }
}
pub(super) fn wire_bar(b: &OnlyBar, minutes: u16) -> Bar {
    let price = |v: &OnlyPrice| (v.value().to_string(), v.precision());
    let qty = |v: &OnlyQuantity| (v.value().to_string(), v.precision());
    Bar {
        instrument: b.instrument_id().to_string(),
        semantic: BarSemantic {
            formation: Formation::Minutes(minutes),
            price: PriceKind::Trade,
            adjustment: Adjustment::Raw,
        },
        open: price(b.open()),
        high: price(b.high()),
        low: price(b.low()),
        close: price(b.close()),
        volume: qty(b.volume()),
        quote_volume: b.quote_volume().as_ref().map(qty),
        turnover: None,
        trade_count: b.trade_count().as_ref().map(ToString::to_string),
        open_interest: None,
        start: b.bar_start().to_string(),
        end: b.bar_end().to_string(),
        event_at: b.ts_event().to_string(),
        initialized_at: b.ts_init().to_string(),
        closed: *b.is_closed(),
        revision: b.revision().to_string(),
        adjustment: Adjustment::Raw,
        day: b.trading_day().to_string(),
        session_kind: b.session_type().as_str().into(),
    }
}
