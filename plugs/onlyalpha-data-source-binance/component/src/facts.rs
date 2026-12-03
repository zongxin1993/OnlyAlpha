use super::*;
use onlyalpha_data_source_binance::{reference_capture::read_json, spot_facts, wire::symbol};
use onlyalpha_domain::identifiers::OnlyInstrumentId;
enum Phase {
    Start,
    Open,
    Read,
    Record,
    Deliver,
    Finish,
    Done,
}
pub(super) struct Facts {
    asset: Instrument,
    id: OnlyInstrumentId,
    stream: bool,
    trades: bool,
    phase: Phase,
    handle: u32,
    request_id: u32,
    pending: Vec<Fact>,
    receipts: Vec<io::Receipt>,
    acked: bool,
}
pub(super) fn tick(
    asset: &Instrument,
    id: &OnlyInstrumentId,
    row: &serde_json::Value,
    stream: bool,
) -> Result<Trade> {
    let t = spot_facts::normalized_trade(
        row,
        id,
        &asset.raw_symbol,
        asset.price_precision,
        asset.quantity_precision,
        stream,
    )
    .map_err(|_| invalid())?;
    Ok(Trade {
        instrument: id.to_string(),
        trade_id: t.trade_id().to_string(),
        source: t.source().clone(),
        sequence: t.sequence().to_string(),
        event_at: t.ts_event().to_string(),
        initialized_at: t.ts_init().to_string(),
        price: (t.price().value().to_string(), t.price().precision()),
        quantity: (t.quantity().value().to_string(), t.quantity().precision()),
        aggressor: t.aggressor_side().map(|v| v.as_str().into()),
    })
}
impl Facts {
    pub fn new(asset: &Instrument, stream: bool, trades: bool) -> Result<Self> {
        if asset.id.strip_suffix(".BINANCE") != Some(&asset.raw_symbol)
            || !symbol(&asset.raw_symbol)
            || asset.asset_class != "CRYPTOCURRENCY"
            || asset.instrument_type != "CRYPTO_SPOT"
            || asset.market_type != "CASH"
        {
            return Err(invalid());
        }
        Ok(Self {
            asset: asset.clone(),
            id: asset.id.parse().map_err(|_| invalid())?,
            stream,
            trades,
            phase: Phase::Start,
            handle: 0,
            request_id: 0,
            pending: vec![],
            receipts: vec![],
            acked: false,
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
        self.phase = Phase::Read;
        self.effect(io::TransportEffect::ReceiveStream(self.handle))
    }
    fn topic(&self) -> String {
        format!(
            "{}@{}",
            self.asset.raw_symbol.to_lowercase(),
            if self.trades {
                "trade"
            } else {
                "referencePrice"
            }
        )
    }
    fn observed(&mut self, raw: &[u8], eligible: bool) -> Result<Progress> {
        let topic = self.topic();
        let mut event = if self.trades {
            "trade"
        } else {
            "referencePrice"
        };
        let mut facts = vec![];
        if eligible && let Ok(mut row) = read_json(raw) {
            if self.stream && self.trades && row.get("stream").is_some() {
                if row["stream"].as_str() != Some(&topic) {
                    return Err(invalid());
                }
                row = row.get_mut("data").ok_or_else(invalid)?.take();
            }
            if self.stream
                && row.as_object().is_some_and(|m| m.len() == 2)
                && row.get("result").is_some_and(|v| v.is_null())
                && row["id"].as_u64() == Some(1)
            {
                if self.acked {
                    return Err(invalid());
                }
                self.acked = true;
                event = "subscription";
            } else if self.trades {
                if let Ok(t) = tick(&self.asset, &self.id, &row, true) {
                    facts.push(Fact::Trade(t))
                }
            } else if (self.stream == row.get("e").is_some())
                && let Ok(t) = spot_facts::normalized_reference_price(
                    &row,
                    &self.id,
                    &self.asset.raw_symbol,
                    self.asset.price_precision,
                )
            {
                facts.push(Fact::ReferenceTick(ReferenceTick {
                    instrument: self.id.to_string(),
                    event_at: t.ts_event().to_string(),
                    initialized_at: t.ts_init().to_string(),
                    sequence: t.sequence().to_string(),
                    source: t.source().clone(),
                    kind: t.reference_kind().as_str().into(),
                    price: t
                        .price()
                        .as_ref()
                        .map(|p| (p.value().to_string(), p.precision())),
                }))
            }
        }
        self.pending = facts.clone();
        self.phase = Phase::Record;
        Ok(Progress::RecordObservation(Observation {
            request_id: self.request_id,
            stream_id: if self.stream { topic } else { "rest".into() },
            event_type: if self.stream {
                event.into()
            } else {
                "/api/v3/referencePrice".into()
            },
            provider_event_id: None,
            provider_sequence: None,
            event_ns: None,
            facts,
        }))
    }
    pub fn step(&mut self, input: StepInput, record: bool) -> Result<Progress> {
        if !record {
            return Err(invalid());
        }
        match (&self.phase, input) {
            (Phase::Start, StepInput::Next) if self.stream => {
                self.phase = Phase::Open;
                let subscription = format!(
                    r#"{{"method":"SUBSCRIBE","params":[{}],"id":1}}"#,
                    serde_json::to_string(&self.topic()).map_err(|_| invalid())?
                );
                self.effect(io::TransportEffect::OpenStream((
                    if self.trades {
                        "ws"
                    } else {
                        "reference-stream"
                    }
                    .into(),
                    subscription.into_bytes(),
                )))
            }
            (Phase::Start, StepInput::Next) => {
                self.phase = Phase::Read;
                self.effect(io::TransportEffect::Http(io::HttpRequest {
                    route: "reference-price".into(),
                    method: io::Method::Get,
                    query: vec![("symbol".into(), self.asset.raw_symbol.clone())],
                    body: vec![],
                }))
            }
            (Phase::Open, StepInput::Transport(c)) if c.id == self.request_id => {
                let io::TransportResult::Opened(h) = c.outcome else {
                    return Err(invalid());
                };
                self.handle = h;
                self.receive()
            }
            (Phase::Read, StepInput::Transport(c)) if c.id == self.request_id => match c.outcome {
                io::TransportResult::Http(r) if !self.stream => {
                    self.observed(&r.bytes, r.status == 200)
                }
                io::TransportResult::StreamMessage(f) if self.stream => {
                    self.observed(&f.bytes, matches!(f.kind, io::FrameKind::Text))
                }
                io::TransportResult::StreamEnded | io::TransportResult::Failed(_)
                    if self.stream =>
                {
                    Err(SourceError {
                        kind: ErrorKind::Gap,
                        code: "MARKET_DATA_CONTINUITY_UNPROVEN".into(),
                    })
                }
                _ => Err(invalid()),
            },
            (Phase::Record, StepInput::Recorded(c)) if c.request_id == self.request_id => {
                self.receipts.push(c.receipt);
                if !self.stream {
                    self.phase = Phase::Finish;
                    return Ok(Progress::FinishRecording);
                }
                if self.pending.is_empty() {
                    return self.receive();
                }
                self.phase = Phase::Deliver;
                Ok(Progress::Facts(ObservedFacts {
                    facts: std::mem::take(&mut self.pending),
                    receipts: std::mem::take(&mut self.receipts),
                }))
            }
            (Phase::Deliver, StepInput::Next) => self.receive(),
            (Phase::Finish, StepInput::RecordingFinished) => {
                self.phase = Phase::Done;
                Ok(Progress::Done(OperationResult::Facts(ObservedFacts {
                    facts: std::mem::take(&mut self.pending),
                    receipts: std::mem::take(&mut self.receipts),
                })))
            }
            _ => Err(invalid()),
        }
    }
}
