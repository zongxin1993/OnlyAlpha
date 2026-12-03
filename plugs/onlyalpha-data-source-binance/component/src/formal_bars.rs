//! 正式 Bar 的每个原件均先确认写入，再交付对应 Bar 或连续性状态。
use super::*;
use onlyalpha_data_source_binance::{
    reference_capture::read_json, spot_normalize::normalized_kline, wire::native_interval,
};
use onlyalpha_domain::identifiers::OnlyInstrumentId;
use std::collections::VecDeque;
enum Phase {
    Announce,
    Open,
    Opening,
    Clock,
    Page,
    Frame,
    Record,
    Drain,
    Live,
    Close,
}
pub(super) struct Bars {
    asset: Instrument,
    id: OnlyInstrumentId,
    minutes: u16,
    interval: &'static str,
    stride: i64,
    limit: usize,
    resume: i64,
    phase: Phase,
    handle: u32,
    request_id: u32,
    last: Option<i64>,
    end: i64,
    cursor: i64,
    next_page: bool,
    ready: bool,
    ack: bool,
    pending: VecDeque<DeliveredBar>,
    current: Option<io::Receipt>,
    prefix: Vec<io::Receipt>,
}
fn lost(kind: ErrorKind, code: &str) -> Progress {
    Progress::BarEvent(ObservedBarEvent {
        receipts: vec![],
        event: StreamEvent::Lost(SourceError {
            kind,
            code: code.into(),
        }),
    })
}
impl Bars {
    pub fn new(h: &MarketHistory, last: Option<i64>, c: &BinanceSpotConfig) -> Result<Self> {
        let (interval, stride) = native_interval(h.minutes).map_err(|_| invalid())?;
        if h.instrument.id.strip_suffix(".BINANCE") != Some(&h.instrument.raw_symbol)
            || last.is_some_and(|n| n < 0)
        {
            return Err(invalid());
        }
        Ok(Self {
            asset: h.instrument.clone(),
            id: h.instrument.id.parse().map_err(|_| invalid())?,
            minutes: h.minutes,
            interval,
            stride,
            limit: c.rest_page_size.into(),
            resume: c.resume_max_bars.into(),
            phase: Phase::Announce,
            handle: 0,
            request_id: 0,
            last,
            end: 0,
            cursor: 0,
            next_page: false,
            ready: false,
            ack: false,
            pending: VecDeque::new(),
            current: None,
            prefix: vec![],
        })
    }
    fn effect(&mut self, phase: Phase, effect: io::TransportEffect) -> Result<Progress> {
        self.phase = phase;
        self.request_id = self.request_id.checked_add(1).ok_or_else(invalid)?;
        Ok(Progress::Transport(io::Request {
            id: self.request_id,
            effect,
        }))
    }
    fn page(&mut self) -> Result<Progress> {
        self.effect(
            Phase::Page,
            io::TransportEffect::Http(io::HttpRequest {
                route: "klines".into(),
                method: io::Method::Get,
                query: vec![
                    ("symbol".into(), self.asset.raw_symbol.clone()),
                    ("interval".into(), self.interval.into()),
                    ("startTime".into(), self.cursor.to_string()),
                    ("endTime".into(), (self.end - 1).to_string()),
                    ("limit".into(), self.limit.to_string()),
                ],
                body: vec![],
            }),
        )
    }
    fn observe(
        &mut self,
        stream: &str,
        event: &str,
        event_ns: Option<i64>,
        facts: Vec<Fact>,
    ) -> Progress {
        self.phase = Phase::Record;
        Progress::RecordObservation(Observation {
            request_id: self.request_id,
            stream_id: stream.into(),
            event_type: event.into(),
            event_ns,
            provider_sequence: None,
            provider_event_id: None,
            facts,
        })
    }
    fn drain(&mut self) -> Result<Progress> {
        if let Some(d) = self.pending.pop_front() {
            let r = self.current.clone().ok_or_else(invalid)?;
            let s = bar_stream::slot(&d.bar, self.stride)?;
            if self.last.is_some_and(|n| n.checked_add(1) != Some(s)) {
                return Ok(lost(ErrorKind::Gap, "MARKET_DATA_CONTINUITY_UNPROVEN"));
            }
            if d.bar.closed {
                self.last = Some(s)
            }
            self.phase = Phase::Drain;
            return Ok(Progress::BarEvent(ObservedBarEvent {
                receipts: vec![r],
                event: if d.bar.closed {
                    StreamEvent::Closed(d)
                } else {
                    StreamEvent::Preview(d)
                },
            }));
        }
        if self.next_page {
            return self.page();
        }
        if !self.ready && self.ack {
            self.ready = true;
            self.phase = Phase::Live;
            return Ok(Progress::BarEvent(ObservedBarEvent {
                receipts: self.prefix.clone(),
                event: StreamEvent::Ready,
            }));
        }
        self.effect(
            Phase::Frame,
            io::TransportEffect::ReceiveStream(self.handle),
        )
    }
    pub fn step(&mut self, input: StepInput, record: bool) -> Result<Progress> {
        if !record {
            return Err(invalid());
        }
        if let StepInput::Transport(c) = &input
            && c.id != self.request_id
        {
            return Err(invalid());
        }
        match (&self.phase, input) {
            (Phase::Announce, StepInput::Next) => {
                self.prefix.clear();
                self.ready = false;
                self.ack = false;
                self.phase = Phase::Open;
                Ok(Progress::BarEvent(ObservedBarEvent {
                    receipts: vec![],
                    event: StreamEvent::Recovering,
                }))
            }
            (Phase::Open, StepInput::Next) => {
                let topic = format!(
                    "{}@kline_{}",
                    self.asset.raw_symbol.to_lowercase(),
                    self.interval
                );
                let bytes = format!(
                    r#"{{"method":"SUBSCRIBE","params":[{}],"id":1}}"#,
                    serde_json::to_string(&topic).map_err(|_| invalid())?
                )
                .into_bytes();
                self.effect(
                    Phase::Opening,
                    io::TransportEffect::OpenStream(("kline-stream".into(), bytes)),
                )
            }
            (Phase::Opening, StepInput::Transport(c)) => {
                let io::TransportResult::Opened(h) = c.outcome else {
                    return Ok(lost(
                        ErrorKind::Unavailable,
                        "MARKET_DATA_SOURCE_UNAVAILABLE",
                    ));
                };
                self.handle = h;
                self.effect(Phase::Clock, io::TransportEffect::Clock)
            }
            (Phase::Clock, StepInput::Transport(c)) => {
                let io::TransportResult::Clock(ns) = c.outcome else {
                    return Err(invalid());
                };
                let frontier = ns.div_euclid(self.stride * 1_000_000) - 1;
                let first = self.last.unwrap_or(frontier);
                if first < 0 || frontier < first || frontier - first > self.resume {
                    return Ok(lost(ErrorKind::Gap, "MARKET_DATA_CONTINUITY_UNPROVEN"));
                }
                self.cursor = first * self.stride;
                self.end = (frontier + 1) * self.stride;
                self.page()
            }
            (Phase::Page, StepInput::Transport(c)) => {
                let io::TransportResult::Http(r) = c.outcome else {
                    return Ok(lost(
                        ErrorKind::Unavailable,
                        "MARKET_DATA_SOURCE_UNAVAILABLE",
                    ));
                };
                let mut facts = vec![];
                let parse = (|| -> Result<()> {
                    if r.status != 200 {
                        return Err(invalid());
                    }
                    let doc = read_json(&r.bytes).map_err(|_| invalid())?;
                    let rows = doc
                        .as_array()
                        .filter(|r| r.len() <= self.limit)
                        .ok_or_else(invalid)?;
                    for row in rows {
                        let open = row[0]
                            .as_i64()
                            .filter(|o| *o == self.cursor && *o < self.end)
                            .ok_or_else(invalid)?;
                        self.cursor = open.checked_add(self.stride).ok_or_else(invalid)?;
                        if i128::from(self.cursor) * 1_000_000 > i128::from(r.received_at_ns) {
                            return Err(invalid());
                        }
                        let native = normalized_kline(
                            row,
                            &self.id,
                            self.asset.price_precision,
                            self.asset.quantity_precision,
                            self.minutes,
                        )
                        .map_err(|_| invalid())?;
                        let bar = history::wire_bar(&native, self.minutes);
                        facts.push(Fact::Bar(bar.clone()));
                        if Some(open / self.stride) != self.last {
                            self.pending.push_back(DeliveredBar {
                                bar,
                                received_ns: r.received_at_ns,
                                timing: None,
                            })
                        }
                    }
                    self.next_page = rows.len() == self.limit && self.cursor < self.end;
                    Ok(())
                })();
                if parse.is_err() {
                    facts.clear();
                    self.pending.clear();
                }
                Ok(self.observe("rest", "/api/v3/klines", None, facts))
            }
            (Phase::Frame, StepInput::Transport(c)) => {
                let f = match c.outcome {
                    io::TransportResult::StreamMessage(f) => f,
                    io::TransportResult::StreamEnded => {
                        self.phase = Phase::Announce;
                        return self.step(StepInput::Next, true);
                    }
                    io::TransportResult::Failed(_) => {
                        return self
                            .effect(Phase::Close, io::TransportEffect::CloseStream(self.handle));
                    }
                    _ => return Err(invalid()),
                };
                let raw = read_json(&f.bytes).ok();
                let event = raw
                    .as_ref()
                    .and_then(|v| v["e"].as_str())
                    .filter(|v| !v.is_empty())
                    .unwrap_or("UNKNOWN");
                let mut claims = vec![];
                let mut event_ns = None;
                if matches!(f.kind, io::FrameKind::Text)
                    && let Some(raw) = raw.as_ref()
                {
                    if !self.ack && raw.get("result").is_some_and(|v| v.is_null()) && raw["id"] == 1
                    {
                        self.ack = true
                    } else if let Ok(d) = bar_stream::frame(
                        raw,
                        &self.asset,
                        &self.id,
                        self.minutes,
                        self.interval,
                        f.received_at_ns,
                    ) {
                        if d.bar.closed {
                            claims.push(Fact::Bar(d.bar.clone()))
                        }
                        event_ns = d.timing.as_ref().map(|t| t.event_ns);
                        self.ack = true;
                        let slot = bar_stream::slot(&d.bar, self.stride)?;
                        if self.last.is_none_or(|last| slot > last) {
                            self.pending.push_back(d);
                        }
                    }
                }
                Ok(self.observe("websocket", event, event_ns, claims))
            }
            (Phase::Record, StepInput::Recorded(o)) if o.request_id == self.request_id => {
                self.current = Some(o.receipt.clone());
                if !self.ready {
                    self.prefix.push(o.receipt)
                }
                self.drain()
            }
            (Phase::Drain | Phase::Live, StepInput::Next) => self.drain(),
            (Phase::Close, StepInput::Transport(c)) => {
                if !matches!(c.outcome, io::TransportResult::Closed) {
                    return Ok(lost(
                        ErrorKind::Unavailable,
                        "MARKET_DATA_SOURCE_UNAVAILABLE",
                    ));
                }
                self.phase = Phase::Announce;
                self.step(StepInput::Next, true)
            }
            _ => Err(invalid()),
        }
    }
}
