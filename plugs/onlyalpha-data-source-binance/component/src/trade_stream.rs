//! 原成交序列在确认回执前不对调用方可见。
use super::*;
use onlyalpha_data_source_binance::reference_capture::read_json;
use onlyalpha_domain::identifiers::OnlyInstrumentId;
enum Phase {
    ReplayFrame(u32),
    Recover,
    Open,
    Opening,
    Page,
    Frame,
    ConfirmPage,
    ConfirmFrame,
    Live,
    Disconnected,
    Close,
}
pub(super) struct Stream {
    asset: Instrument,
    id: OnlyInstrumentId,
    phase: Phase,
    request_id: u32,
    handle: u32,
    page_size: u16,
    has_baseline: bool,
    last: Option<i64>,
    delivered: Option<i64>,
    more: bool,
    ack: bool,
    close: bool,
    receipts: Vec<io::Receipt>,
    pending: Vec<Fact>,
    deferred: Option<(u32, serde_json::Value, i64)>,
}
impl Stream {
    pub fn new(s: &SpotTradeStream, c: &BinanceSpotConfig) -> Result<Self> {
        if c.environment != "GLOBAL" || c.endpoint_profile == "PUBLIC_MARKET_DATA" {
            return Err(unsupported());
        }
        let last = match &s.baseline {
            TradeBaseline::Recorded(r) => Some(r.tick.trade_id.parse().map_err(|_| invalid())?),
            _ => None,
        };
        let has_baseline = !matches!(s.baseline, TradeBaseline::Required);
        Ok(Self {
            asset: s.instrument.clone(),
            id: s.instrument.id.parse().map_err(|_| invalid())?,
            phase: Phase::Recover,
            request_id: 0,
            handle: 0,
            page_size: c.rest_page_size,
            has_baseline,
            last,
            delivered: last,
            more: false,
            ack: false,
            close: false,
            receipts: vec![],
            pending: vec![],
            deferred: None,
        })
    }
    fn event(&mut self, state: TradeContinuity, deliver: bool) -> Progress {
        let observed = if deliver {
            self.delivered = self.last;
            ObservedFacts {
                facts: std::mem::take(&mut self.pending),
                receipts: std::mem::take(&mut self.receipts),
            }
        } else {
            ObservedFacts {
                facts: vec![],
                receipts: vec![],
            }
        };
        Progress::TradeEvent(TradeStreamEvent {
            state,
            checkpoint_id: self.delivered,
            observed,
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
        let mut query = vec![("symbol".into(), self.asset.raw_symbol.clone())];
        let route = if self.has_baseline {
            let Some(first) = self.last.and_then(|n| n.checked_add(1)) else {
                return self.receive();
            };
            let limit = self
                .deferred
                .as_ref()
                .map_or(i64::from(self.page_size), |(_, _, at)| {
                    (*at - first).min(i64::from(self.page_size))
                });
            if limit <= 0 {
                return Err(invalid());
            }
            query.extend([
                ("fromId".into(), first.to_string()),
                ("limit".into(), limit.to_string()),
            ]);
            "trades"
        } else {
            query.push(("limit".into(), self.page_size.to_string()));
            "history"
        };
        self.effect(
            Phase::Page,
            io::TransportEffect::Http(io::HttpRequest {
                method: io::Method::Get,
                route: route.into(),
                query,
                body: vec![],
            }),
        )
    }
    fn receive(&mut self) -> Result<Progress> {
        self.effect(
            Phase::Frame,
            io::TransportEffect::ReceiveStream(self.handle),
        )
    }
    fn record(&self, request_id: u32, frame: bool, facts: Vec<Fact>) -> Progress {
        Progress::RecordObservation(Observation {
            request_id,
            stream_id: if frame {
                format!("{}@trade", self.asset.raw_symbol.to_lowercase())
            } else {
                "rest".into()
            },
            event_type: if frame { "trade" } else { "page" }.into(),
            provider_event_id: None,
            provider_sequence: None,
            event_ns: None,
            facts,
        })
    }
    fn trades(&mut self, rows: &[serde_json::Value], frame: bool) -> Result<Vec<Fact>> {
        let mut page = vec![];
        let mut last = self.last;
        for r in rows {
            let tick = facts::tick(&self.asset, &self.id, r, frame)?;
            let n: i64 = tick.trade_id.parse().map_err(|_| invalid())?;
            if last.is_some_and(|p| p.checked_add(1) != Some(n)) {
                return Err(SourceError {
                    kind: ErrorKind::Gap,
                    code: "MARKET_DATA_CONTINUITY_UNPROVEN".into(),
                });
            }
            last = Some(n);
            page.push(Fact::Trade(tick))
        }
        self.last = last;
        self.pending.extend(page.iter().cloned());
        Ok(page)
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
            (Phase::Recover, StepInput::Next) => {
                self.phase = Phase::Open;
                Ok(self.event(TradeContinuity::Recovering, false))
            }
            (Phase::Open, StepInput::Next) => {
                let topic = format!("{}@trade", self.asset.raw_symbol.to_lowercase());
                let sub = format!(
                    r#"{{"method":"SUBSCRIBE","params":[{}],"id":1}}"#,
                    serde_json::to_string(&topic).map_err(|_| invalid())?
                );
                self.ack = false;
                self.effect(
                    Phase::Opening,
                    io::TransportEffect::OpenStream(("ws".into(), sub.into_bytes())),
                )
            }
            (Phase::Opening, StepInput::Transport(c)) => {
                let io::TransportResult::Opened(h) = c.outcome else {
                    self.phase = Phase::Disconnected;
                    return Ok(self.event(TradeContinuity::Lost, false));
                };
                self.handle = h;
                self.page()
            }
            (Phase::Page, StepInput::Transport(c)) => {
                let io::TransportResult::Http(r) = c.outcome else {
                    return Err(invalid());
                };
                let doc = read_json(&r.bytes).map_err(|_| invalid())?;
                let limit = usize::from(self.page_size);
                let rows = doc
                    .as_array()
                    .filter(|v| r.status == 200 && v.len() <= limit)
                    .ok_or_else(invalid)?;
                self.more = self.has_baseline && rows.len() == limit;
                let facts = self.trades(rows, false)?;
                self.phase = Phase::ConfirmPage;
                Ok(self.record(c.id, false, facts))
            }
            (Phase::ConfirmPage, StepInput::Recorded(r)) if r.request_id == self.request_id => {
                self.receipts.push(r.receipt);
                self.has_baseline = true;
                if let Some((frame_id, _, frontier)) = &self.deferred {
                    let frame_id = *frame_id;
                    let next = self
                        .last
                        .and_then(|v| v.checked_add(1))
                        .ok_or_else(invalid)?;
                    if next < *frontier {
                        return self.page();
                    }
                    if next != *frontier {
                        return Err(invalid());
                    }
                    let (_, raw, _) = self.deferred.take().ok_or_else(invalid)?;
                    let facts = self.trades(std::slice::from_ref(&raw), true)?;
                    self.phase = Phase::ReplayFrame(frame_id);
                    return Ok(self.record(frame_id, true, facts));
                }
                if self.more {
                    self.page()
                } else {
                    self.receive()
                }
            }
            (Phase::Frame, StepInput::Transport(c)) => {
                let f = match c.outcome {
                    io::TransportResult::StreamMessage(f) => f,
                    io::TransportResult::StreamEnded | io::TransportResult::Failed(_) => {
                        self.close = matches!(c.outcome, io::TransportResult::Failed(_));
                        self.phase = Phase::Disconnected;
                        return Ok(self.event(TradeContinuity::Lost, false));
                    }
                    _ => return Err(invalid()),
                };
                if !matches!(f.kind, io::FrameKind::Text) {
                    return Err(invalid());
                }
                let mut raw = read_json(&f.bytes).map_err(|_| invalid())?;
                if raw.get("stream").is_some() {
                    let topic = format!("{}@trade", self.asset.raw_symbol.to_lowercase());
                    if raw["stream"] != topic {
                        return Err(invalid());
                    };
                    raw = raw.get_mut("data").ok_or_else(invalid)?.take()
                }
                let facts = if raw.as_object().is_some_and(|o| o.len() == 2)
                    && raw.get("result").is_some_and(|v| v.is_null())
                    && raw["id"] == 1
                {
                    if self.ack {
                        return Err(invalid());
                    };
                    self.ack = true;
                    vec![]
                } else {
                    let trade = facts::tick(&self.asset, &self.id, &raw, true)?;
                    let frontier = trade.trade_id.parse::<i64>().map_err(|_| invalid())?;
                    if self
                        .last
                        .and_then(|v| v.checked_add(1))
                        .is_some_and(|n| frontier > n)
                    {
                        self.deferred = Some((c.id, raw, frontier));
                        return self.page();
                    }
                    if self.last.is_some_and(|n| frontier <= n) {
                        vec![]
                    } else {
                        self.trades(std::slice::from_ref(&raw), true)?
                    }
                };
                self.phase = Phase::ConfirmFrame;
                Ok(self.record(c.id, true, facts))
            }
            (Phase::ReplayFrame(id), StepInput::Recorded(r)) if *id == r.request_id => {
                self.receipts.push(r.receipt);
                self.phase = Phase::Live;
                Ok(self.event(TradeContinuity::Ready, true))
            }
            (Phase::ConfirmFrame, StepInput::Recorded(r)) if r.request_id == self.request_id => {
                self.receipts.push(r.receipt);
                self.phase = Phase::Live;
                Ok(self.event(TradeContinuity::Ready, true))
            }
            (Phase::Live, StepInput::Next) => self.receive(),
            (Phase::Disconnected, StepInput::Next) if self.close => {
                self.close = false;
                self.effect(Phase::Close, io::TransportEffect::CloseStream(self.handle))
            }
            (Phase::Disconnected, StepInput::Next) => {
                self.phase = Phase::Recover;
                self.step(StepInput::Next, true)
            }
            (Phase::Close, StepInput::Transport(c))
                if matches!(c.outcome, io::TransportResult::Closed) =>
            {
                self.phase = Phase::Recover;
                self.step(StepInput::Next, true)
            }
            _ => Err(invalid()),
        }
    }
}
