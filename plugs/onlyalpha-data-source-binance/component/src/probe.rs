//! Spot Probe uses one host-clock interval for each check and retains no market facts.
use super::*;
use onlyalpha_data_source_binance::{
    reference_capture::read_json, spot_normalize::normalized_kline, wire::symbol,
};
use onlyalpha_domain::numeric::OnlyDecimal;
use serde_json::Value;

const UNAVAILABLE: &str = "MARKET_DATA_SOURCE_UNAVAILABLE";
const TIMEOUT: &str = "MARKET_DATA_SOURCE_TIMEOUT";
const RANGE: &str = "MARKET_DATA_REQUEST_INVALID";

pub(super) fn declaration() -> ProbeDeclaration {
    ProbeDeclaration {
        version: 1,
        defaults: ProbeDefault::Fixed(ProbeTarget::SpotSymbol("BTCUSDT".into())),
        user_selectable: true,
        required_checks: vec![
            ProbeCheckKind::Connectivity,
            ProbeCheckKind::HistoricalData,
            ProbeCheckKind::RealtimeData,
            ProbeCheckKind::ReferenceData,
        ],
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Start,
    Begin,
    Ping,
    Time,
    Reference,
    History,
    Open,
    Receive,
    Close,
    End,
    Done,
}

pub(super) struct Probe {
    symbol: String,
    phase: Phase,
    request_id: u32,
    count: u16,
    group_start: i64,
    start: i64,
    checks: Vec<ProbeCheck>,
    error: Option<&'static str>,
    server_ms: Option<i64>,
    asset: Option<Instrument>,
    cursor: i64,
    end: i64,
    bars: u8,
    frames: u8,
    handle: u32,
}

impl Probe {
    pub fn new(target: ProbeTarget, config: &BinanceSpotConfig) -> Result<Self> {
        let ProbeTarget::SpotSymbol(name) = target else {
            return Err(invalid());
        };
        if !symbol(&name) || !(1..=1000).contains(&config.rest_page_size) {
            return Err(invalid());
        }
        Ok(Self {
            symbol: name,
            phase: Phase::Start,
            request_id: 0,
            count: config.rest_page_size,
            group_start: 0,
            start: 0,
            checks: vec![],
            error: None,
            server_ms: None,
            asset: None,
            cursor: 0,
            end: 0,
            bars: 0,
            frames: 0,
            handle: 0,
        })
    }
    fn effect(&mut self, phase: Phase, effect: io::TransportEffect) -> Result<Progress> {
        self.request_id = self.request_id.checked_add(1).ok_or_else(invalid)?;
        self.phase = phase;
        Ok(Progress::Transport(io::Request {
            id: self.request_id,
            effect,
        }))
    }
    fn get(&mut self, phase: Phase, route: &str, query: Vec<(String, String)>) -> Result<Progress> {
        self.effect(
            phase,
            io::TransportEffect::Http(io::HttpRequest {
                route: route.into(),
                method: io::Method::Get,
                query,
                body: vec![],
            }),
        )
    }
    fn close(&mut self, reason: Option<&'static str>) -> Result<Progress> {
        self.error = reason;
        self.effect(Phase::Close, io::TransportEffect::CloseStream(self.handle))
    }
    fn complete(&mut self, reason: Option<&'static str>) -> Result<Progress> {
        self.error = reason;
        self.effect(Phase::End, io::TransportEffect::Clock)
    }
    fn next_page(&mut self) -> Result<Progress> {
        self.get(
            Phase::History,
            "klines",
            vec![
                ("symbol".into(), self.symbol.clone()),
                ("interval".into(), "1m".into()),
                ("startTime".into(), self.cursor.to_string()),
                ("endTime".into(), (self.end - 1).to_string()),
                ("limit".into(), self.count.to_string()),
            ],
        )
    }
    fn group(&self) -> Result<ProbeCheckKind> {
        [
            ProbeCheckKind::Connectivity,
            ProbeCheckKind::ReferenceData,
            ProbeCheckKind::HistoricalData,
            ProbeCheckKind::RealtimeData,
        ]
        .get(self.checks.len())
        .copied()
        .ok_or_else(invalid)
    }
    fn begin(&mut self, at: i64) -> Result<Progress> {
        if at <= 0 || self.checks.last().is_some_and(|c| c.completed_ns > at) {
            return Err(invalid());
        }
        self.group_start = at;
        match self.group()? {
            ProbeCheckKind::Connectivity => {
                self.start = at;
                self.get(Phase::Ping, "ping", vec![])
            }
            ProbeCheckKind::ReferenceData => self.get(
                Phase::Reference,
                "exchange-info",
                lookup_parameters(true, std::slice::from_ref(&self.symbol)).ok_or_else(invalid)?,
            ),
            ProbeCheckKind::HistoricalData => {
                let Some(time) = self.server_ms.filter(|_| self.asset.is_some()) else {
                    return self.complete(Some(UNAVAILABLE));
                };
                self.end = time / 60_000 * 60_000;
                self.cursor = self.end - 120_000;
                if self.cursor < 0 {
                    return self.complete(Some(RANGE));
                }
                self.next_page()
            }
            ProbeCheckKind::RealtimeData => {
                let topic = format!("{}@depth5@100ms", self.symbol.to_ascii_lowercase());
                let frame =
                    format!(r#"{{"method":"SUBSCRIBE","params":["{topic}"],"id":1}}"#).into_bytes();
                self.effect(
                    Phase::Open,
                    io::TransportEffect::OpenStream(("depth-stream".into(), frame)),
                )
            }
            _ => Err(invalid()),
        }
    }
    fn end_check(&mut self, at: i64) -> Result<Progress> {
        let elapsed = at
            .checked_sub(self.group_start)
            .filter(|n| *n >= 0)
            .ok_or_else(invalid)?;
        let group = self.group()?;
        let code = self
            .error
            .take()
            .or((elapsed >= 5_000_000_000).then_some(TIMEOUT));
        self.checks.push(ProbeCheck {
            check: group,
            started_ns: self.group_start,
            completed_ns: at,
            status: if code.is_some() {
                ProbeStatus::Unavailable
            } else {
                ProbeStatus::Ready
            },
            code: code.map(str::to_owned),
        });
        if self.checks.len() < 4 {
            return self.effect(Phase::Begin, io::TransportEffect::Clock);
        }
        self.phase = Phase::Done;
        let ready = self
            .checks
            .iter()
            .all(|row| row.status == ProbeStatus::Ready);
        Ok(Progress::Done(OperationResult::Probe(ProbeResult {
            target: ProbeTarget::SpotSymbol(self.symbol.clone()),
            started_ns: self.start,
            completed_ns: at,
            status: Some(if ready {
                ProbeStatus::Ready
            } else {
                ProbeStatus::Unavailable
            }),
            checks: std::mem::take(&mut self.checks),
        })))
    }
    fn history(&mut self, row: Value) -> Result<Progress> {
        let Some(rows) = row
            .as_array()
            .filter(|r| r.len() <= usize::from(self.count))
        else {
            return self.complete(Some(UNAVAILABLE));
        };
        let a = self.asset.as_ref().ok_or_else(invalid)?;
        let id = a.id.parse().map_err(|_| invalid())?;
        let page_start = self.cursor;
        let mut previous = None;
        for item in rows {
            let Some(t) = item[0].as_i64() else {
                return self.complete(Some(UNAVAILABLE));
            };
            if t < page_start
                || t >= self.end
                || t % 60_000 != 0
                || item[6].as_i64() != Some(t + 59_999)
            {
                return self.complete(Some(RANGE));
            }
            if previous.is_some_and(|p| t <= p) {
                return self.complete(Some(UNAVAILABLE));
            }
            previous = Some(t);
            if normalized_kline(item, &id, a.price_precision, a.quantity_precision, 1).is_err() {
                return self.complete(Some(UNAVAILABLE));
            }
            self.bars += 1;
            self.cursor = t + 60_000;
        }
        if self.cursor < self.end && rows.len() == usize::from(self.count) {
            return self.next_page();
        }
        self.complete((self.cursor != self.end || self.bars != 2).then_some(UNAVAILABLE))
    }
    pub fn step(&mut self, input: StepInput) -> Result<Progress> {
        use io::{TransportEffect as Effect, TransportResult as Output};
        if matches!(self.phase, Phase::Start) && matches!(input, StepInput::Next) {
            return self.effect(Phase::Begin, Effect::Clock);
        }
        let StepInput::Transport(completion) = input else {
            return Err(invalid());
        };
        if completion.id != self.request_id {
            return Err(invalid());
        }
        match (self.phase, completion.outcome) {
            (Phase::Begin, Output::Clock(at)) => self.begin(at),
            (Phase::End, Output::Clock(at)) => self.end_check(at),
            (Phase::Open, Output::Opened(handle)) => {
                self.handle = handle;
                self.effect(Phase::Receive, Effect::ReceiveStream(handle))
            }
            (Phase::Receive, Output::StreamMessage(frame)) => {
                self.frames += 1;
                if frame.kind == io::FrameKind::Text {
                    let Ok(data) = read_json(&frame.bytes) else {
                        return self.close(Some(UNAVAILABLE));
                    };
                    if !(data.get("result").is_some_and(Value::is_null)
                        && data["id"].as_u64() == Some(1))
                    {
                        if !depth(&data, &self.symbol) {
                            return self.close(Some(UNAVAILABLE));
                        }
                        return self.close(None);
                    }
                }
                if self.frames == 8 {
                    return self.close(Some(UNAVAILABLE));
                }
                self.effect(Phase::Receive, Effect::ReceiveStream(self.handle))
            }
            (Phase::Close, output) => {
                let close_error = match output {
                    Output::Closed => None,
                    Output::Failed(io::TransportError::TimedOut) => Some(TIMEOUT),
                    Output::Failed(_) => Some(UNAVAILABLE),
                    _ => return Err(invalid()),
                };
                self.complete(self.error.or(close_error))
            }
            (Phase::Ping | Phase::Time | Phase::Reference | Phase::History, Output::Http(raw)) => {
                if raw.status != 200 {
                    return self.complete(Some(UNAVAILABLE));
                }
                let Ok(data) = read_json(&raw.bytes) else {
                    return self.complete(Some(UNAVAILABLE));
                };
                match self.phase {
                    Phase::Ping if data.as_object().is_some_and(|v| v.is_empty()) => {
                        self.get(Phase::Time, "time", vec![])
                    }
                    Phase::Time => {
                        self.server_ms = data["serverTime"].as_i64().filter(|v| *v > 0);
                        self.complete(self.server_ms.is_none().then_some(UNAVAILABLE))
                    }
                    Phase::Reference => {
                        self.asset =
                            lookup::instruments(&raw.bytes, std::slice::from_ref(&self.symbol))
                                .and_then(|mut assets| {
                                    (assets.len() == 1).then(|| assets.remove(0))
                                });
                        self.complete(self.asset.is_none().then_some(UNAVAILABLE))
                    }
                    Phase::History => self.history(data),
                    _ => self.complete(Some(UNAVAILABLE)),
                }
            }
            (_, Output::Failed(io::TransportError::TimedOut)) => self.complete(Some(TIMEOUT)),
            (_, Output::Failed(io::TransportError::Unavailable))
            | (Phase::Receive, Output::StreamEnded) => self.complete(Some(UNAVAILABLE)),
            _ => Err(invalid()),
        }
    }
}
fn depth(value: &Value, target: &str) -> bool {
    value["lastUpdateId"].as_u64().is_some()
        && ["s", "symbol"]
            .iter()
            .all(|key| value.get(*key).is_none_or(|s| s == target))
        && ["asks", "bids"].iter().all(|key| {
            value[*key].as_array().is_some_and(|levels| {
                (1..=5).contains(&levels.len())
                    && levels.iter().all(|level| {
                        level.as_array().is_some_and(|pair| {
                            pair.len() == 2
                                && pair.iter().all(|field| {
                                    field
                                        .as_str()
                                        .filter(|s| s.len() <= 128)
                                        .and_then(|s| s.parse::<OnlyDecimal>().ok())
                                        .is_some_and(|d| !d.is_negative() || d.is_zero())
                                })
                        })
                    })
            })
        })
}
