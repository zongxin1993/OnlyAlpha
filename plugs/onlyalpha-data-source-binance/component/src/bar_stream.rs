//! 临时 K 线订阅，以首帧确定边界并从调用方检查点重叠补齐。
use super::*;
use onlyalpha_data_source_binance::{
    reference_capture::read_json, spot_normalize::normalized_kline, wire::native_interval,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    time::{OnlyTimestamp, OnlyUtcDateTime},
};
use std::collections::{BTreeMap, VecDeque};
fn gap() -> SourceError {
    SourceError {
        kind: ErrorKind::Gap,
        code: "MARKET_DATA_CONTINUITY_UNPROVEN".into(),
    }
}
pub(super) fn slot(bar: &Bar, stride: i64) -> Result<i64> {
    let t: OnlyUtcDateTime = bar.start.parse().map_err(|_| invalid())?;
    let timestamp = OnlyTimestamp::from_datetime(t);
    let ns = timestamp.unix_nanos();
    let n = i64::try_from(ns).map_err(|_| invalid())?;
    Ok(n / (stride * 1_000_000))
}
fn same(a: &Bar, b: &Bar) -> bool {
    a.instrument == b.instrument
        && matches!((&a.semantic.formation,&b.semantic.formation),(Formation::Minutes(x),Formation::Minutes(y)) if x==y)
        && a.semantic.price == b.semantic.price
        && a.semantic.adjustment == b.semantic.adjustment
        && a.open == b.open
        && a.high == b.high
        && a.low == b.low
        && a.close == b.close
        && a.volume == b.volume
        && a.quote_volume == b.quote_volume
        && a.turnover.is_none()
        && b.turnover.is_none()
        && a.trade_count == b.trade_count
        && a.open_interest == b.open_interest
        && a.start == b.start
        && a.end == b.end
        && a.event_at == b.event_at
        && a.initialized_at == b.initialized_at
        && a.closed == b.closed
        && a.revision == b.revision
        && a.adjustment == b.adjustment
        && a.day == b.day
        && a.session_kind == b.session_kind
}
enum Phase {
    Announce,
    Open,
    Opening,
    First,
    History,
    Drain,
    Live,
    Lost,
}
pub(super) struct Temporary {
    instrument: Instrument,
    id: OnlyInstrumentId,
    minutes: u16,
    interval: &'static str,
    stride: i64,
    limit: i64,
    phase: Phase,
    cursor: i64,
    handle: u32,
    request_id: u32,
    known: BTreeMap<i64, Bar>,
    pending: VecDeque<DeliveredBar>,
    first: Option<DeliveredBar>,
    frontier: i64,
    ready: bool,
    ack: bool,
}
pub(super) fn frame(
    raw: &serde_json::Value,
    i: &Instrument,
    id: &OnlyInstrumentId,
    minutes: u16,
    interval: &str,
    received: i64,
) -> Result<DeliveredBar> {
    let k = &raw["k"];
    if raw["e"] != "kline"
        || raw["s"] != i.raw_symbol
        || k["s"] != i.raw_symbol
        || k["i"] != interval
    {
        return Err(invalid());
    }
    let closed = k["x"].as_bool().ok_or_else(invalid)?;
    let event_ns = raw["E"]
        .as_i64()
        .filter(|n| *n >= 0)
        .and_then(|n| n.checked_mul(1_000_000))
        .ok_or_else(invalid)?;
    let row = serde_json::json!([
        k["t"], k["o"], k["h"], k["l"], k["c"], k["v"], k["T"], k["q"], k["n"], k["V"], k["Q"], "0"
    ]);
    let model = normalized_kline(&row, id, i.price_precision, i.quantity_precision, minutes)
        .map_err(|_| invalid())?;
    let mut bar = history::wire_bar(&model, minutes);
    bar.closed = closed;
    Ok(DeliveredBar {
        bar,
        received_ns: received,
        timing: Some(Timing {
            event_ns,
            ingest_ns: received,
        }),
    })
}
impl Temporary {
    pub fn new(h: &MarketHistory, b: &Bar, c: &BinanceSpotConfig) -> Result<Self> {
        let (interval, stride) = native_interval(h.minutes).map_err(|_| invalid())?;
        if !b.closed
            || b.instrument != h.instrument.id
            || !matches!(b.semantic.formation,Formation::Minutes(m) if m==h.minutes)
            || !matches!(b.semantic.price, PriceKind::Trade)
            || !matches!(b.semantic.adjustment, Adjustment::Raw)
        {
            return Err(invalid());
        }
        let cursor = slot(b, stride)?;
        Ok(Self {
            instrument: h.instrument.clone(),
            id: h.instrument.id.parse().map_err(|_| invalid())?,
            minutes: h.minutes,
            interval,
            stride,
            limit: c.resume_max_bars.min(120).into(),
            phase: Phase::Announce,
            cursor,
            handle: 0,
            request_id: 0,
            known: [(cursor, b.clone())].into(),
            pending: VecDeque::new(),
            first: None,
            frontier: 0,
            ready: false,
            ack: false,
        })
    }
    fn effect(&mut self, effect: io::TransportEffect) -> Result<Progress> {
        self.request_id = self.request_id.checked_add(1).ok_or_else(invalid)?;
        Ok(Progress::Transport(io::Request {
            id: self.request_id,
            effect,
        }))
    }
    fn receive(&mut self) -> Result<Progress> {
        self.effect(io::TransportEffect::ReceiveStream(self.handle))
    }
    fn event(e: StreamEvent) -> Progress {
        Progress::BarEvent(ObservedBarEvent {
            receipts: vec![],
            event: e,
        })
    }
    fn admit(&mut self, d: DeliveredBar) -> Result<()> {
        let s = slot(&d.bar, self.stride)?;
        if d.bar.closed {
            if let Some(old) = self.known.get(&s) {
                return if same(old, &d.bar) {
                    Ok(())
                } else {
                    Err(SourceError {
                        kind: ErrorKind::Conflict,
                        code: "MARKET_DATA_IDENTITY_CONFLICT".into(),
                    })
                };
            }
            if self.cursor.checked_add(1) != Some(s) {
                return Err(gap());
            }
            self.cursor = s;
            self.known.insert(s, d.bar.clone());
            while self.known.len() > self.limit as usize + 1 {
                self.known.pop_first();
            }
        } else {
            if s <= self.cursor {
                return Ok(());
            }
            if self.cursor.checked_add(1) != Some(s) {
                return Err(gap());
            }
            self.pending.retain(|v| v.bar.closed);
        }
        self.pending.push_back(d);
        Ok(())
    }
    fn drain(&mut self) -> Result<Progress> {
        if let Some(d) = self.pending.pop_front() {
            self.phase = Phase::Drain;
            return Ok(Self::event(if d.bar.closed {
                StreamEvent::Closed(d)
            } else {
                StreamEvent::Preview(d)
            }));
        }
        self.phase = Phase::Live;
        if !self.ready {
            self.ready = true;
            return Ok(Self::event(StreamEvent::Ready));
        }
        self.receive()
    }
    fn read(&mut self, f: io::StreamFrame, first: bool) -> Result<Progress> {
        if !matches!(f.kind, io::FrameKind::Text) {
            return Err(gap());
        }
        let raw = read_json(&f.bytes).map_err(|_| invalid())?;
        if !self.ack
            && raw.as_object().is_some_and(|o| o.len() == 2)
            && raw["id"].as_u64() == Some(1)
            && raw.get("result").is_some_and(|v| v.is_null())
        {
            self.ack = true;
            return self.receive();
        }
        let d = frame(
            &raw,
            &self.instrument,
            &self.id,
            self.minutes,
            self.interval,
            f.received_at_ns,
        )?;
        if !first {
            self.admit(d)?;
            return self.drain();
        }
        self.frontier = slot(&d.bar, self.stride)? - i64::from(!d.bar.closed);
        let distance = self
            .frontier
            .checked_sub(self.cursor)
            .filter(|n| *n >= 0 && *n <= self.limit)
            .ok_or_else(gap)?;
        self.first = Some(d);
        self.phase = Phase::History;
        self.effect(io::TransportEffect::Http(io::HttpRequest {
            route: "klines".into(),
            method: io::Method::Get,
            query: vec![
                ("symbol".into(), self.instrument.raw_symbol.clone()),
                ("interval".into(), self.interval.into()),
                ("startTime".into(), (self.cursor * self.stride).to_string()),
                (
                    "endTime".into(),
                    ((self.frontier + 1) * self.stride - 1).to_string(),
                ),
                ("limit".into(), (distance + 1).to_string()),
            ],
            body: vec![],
        }))
    }
    pub fn step(&mut self, input: StepInput) -> Result<Progress> {
        match (&self.phase, input) {
            (Phase::Announce, StepInput::Next) => {
                self.ready = false;
                self.ack = false;
                self.phase = Phase::Open;
                Ok(Self::event(StreamEvent::Recovering))
            }
            (Phase::Open, StepInput::Next) => {
                self.phase = Phase::Opening;
                let topic = format!(
                    "{}@kline_{}",
                    self.instrument.raw_symbol.to_lowercase(),
                    self.interval
                );
                let body = format!(
                    r#"{{"method":"SUBSCRIBE","params":[{}],"id":1}}"#,
                    serde_json::to_string(&topic).map_err(|_| invalid())?
                );
                self.effect(io::TransportEffect::OpenStream((
                    "kline-stream".into(),
                    body.into_bytes(),
                )))
            }
            (Phase::Opening, StepInput::Transport(r)) if r.id == self.request_id => {
                let io::TransportResult::Opened(h) = r.outcome else {
                    return Err(gap());
                };
                self.handle = h;
                self.phase = Phase::First;
                self.receive()
            }
            (Phase::First | Phase::Live, StepInput::Transport(r)) if r.id == self.request_id => {
                let first = matches!(self.phase, Phase::First);
                match r.outcome {
                    io::TransportResult::StreamMessage(f) => self.read(f, first),
                    io::TransportResult::StreamEnded | io::TransportResult::Failed(_)
                        if self.ready =>
                    {
                        self.phase = Phase::Announce;
                        self.step(StepInput::Next)
                    }
                    _ => {
                        self.phase = Phase::Lost;
                        Err(gap())
                    }
                }
            }
            (Phase::History, StepInput::Transport(r)) if r.id == self.request_id => {
                let io::TransportResult::Http(reply) = r.outcome else {
                    return Err(gap());
                };
                let body = read_json(&reply.bytes).map_err(|_| invalid())?;
                let start = self.cursor;
                let rows = body
                    .as_array()
                    .filter(|rows| {
                        reply.status == 200 && rows.len() as i64 == self.frontier - start + 1
                    })
                    .ok_or_else(gap)?;
                for (i, row) in rows.iter().enumerate() {
                    let expected = (start + i as i64) * self.stride;
                    if row[0].as_i64() != Some(expected)
                        || i128::from(expected + self.stride) * 1_000_000
                            > i128::from(reply.received_at_ns)
                    {
                        return Err(gap());
                    }
                    let b = normalized_kline(
                        row,
                        &self.id,
                        self.instrument.price_precision,
                        self.instrument.quantity_precision,
                        self.minutes,
                    )
                    .map_err(|_| invalid())?;
                    self.admit(DeliveredBar {
                        bar: history::wire_bar(&b, self.minutes),
                        received_ns: reply.received_at_ns,
                        timing: None,
                    })?;
                }
                let first = self.first.take().ok_or_else(gap)?;
                self.admit(first)?;
                self.drain()
            }
            (Phase::Drain | Phase::Live, StepInput::Next) => self.drain(),
            _ => Err(invalid()),
        }
    }
}
