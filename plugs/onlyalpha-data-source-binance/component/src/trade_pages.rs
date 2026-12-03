//! Aggregate 记录只定位第一个原成交号；仅从逐笔响应建立 Trade。
use super::*;
use std::ops::{Range, RangeInclusive};
enum Selection {
    Window(Range<i64>),
    Suffix(RangeInclusive<i64>),
}
enum Phase {
    Start,
    Read,
    Record,
    Finish,
    Done,
}
pub(super) struct Pages {
    selection: Selection,
    asset: Instrument,
    id: onlyalpha_domain::identifiers::OnlyInstrumentId,
    cursor: Option<i64>,
    page_size: usize,
    limit: usize,
    bytes: usize,
    previous_ms: Option<i64>,
    request_id: u32,
    phase: Phase,
    complete: bool,
    receipts: Vec<io::Receipt>,
    trades: Vec<Trade>,
}
impl Pages {
    pub fn new(op: &OperationRequest, c: &BinanceSpotConfig) -> Result<Self> {
        if c.environment != "GLOBAL" || c.endpoint_profile == "PUBLIC_MARKET_DATA" {
            return Err(unsupported());
        }
        let (selection, a, cursor) = match op {
            OperationRequest::SpotTradeHistory(w) if w.start_ms >= 0 && w.start_ms < w.end_ms => {
                (Selection::Window(w.start_ms..w.end_ms), &w.instrument, None)
            }
            OperationRequest::SpotTradeSuffix(s) if s.first_id >= 0 && s.first_id <= s.last_id => (
                Selection::Suffix(s.first_id..=s.last_id),
                &s.instrument,
                Some(s.first_id),
            ),
            _ => return Err(invalid()),
        };
        if a.id.strip_suffix(".BINANCE") != Some(&a.raw_symbol)
            || a.instrument_type != "CRYPTO_SPOT"
            || a.market_type != "CASH"
            || a.asset_class != "CRYPTOCURRENCY"
        {
            return Err(invalid());
        }
        Ok(Self {
            selection,
            asset: a.clone(),
            id: a.id.parse().map_err(|_| invalid())?,
            cursor,
            page_size: c.rest_page_size.into(),
            limit: 0,
            bytes: 0,
            previous_ms: None,
            request_id: 0,
            phase: Phase::Start,
            complete: false,
            receipts: vec![],
            trades: vec![],
        })
    }
    fn request(&mut self) -> Result<Progress> {
        let mut query = vec![("symbol".into(), self.asset.raw_symbol.clone())];
        let route = if let Some(first) = self.cursor {
            self.limit = match &self.selection {
                Selection::Window(_) => self.page_size,
                Selection::Suffix(r) => usize::try_from(
                    (i128::from(*r.end()) - i128::from(first) + 1).min(self.page_size as i128),
                )
                .map_err(|_| invalid())?,
            };
            query.push(("fromId".into(), first.to_string()));
            "trades"
        } else {
            let Selection::Window(r) = &self.selection else {
                return Err(invalid());
            };
            self.limit = 1;
            query.push(("startTime".into(), r.start.to_string()));
            query.push(("endTime".into(), (r.end - 1).to_string()));
            "locate"
        };
        query.push(("limit".into(), self.limit.to_string()));
        self.request_id = self.request_id.checked_add(1).ok_or_else(invalid)?;
        self.phase = Phase::Read;
        Ok(Progress::Transport(io::Request {
            id: self.request_id,
            effect: io::TransportEffect::Http(io::HttpRequest {
                route: route.into(),
                method: io::Method::Get,
                query,
                body: vec![],
            }),
        }))
    }
    fn page(&mut self, bytes: &[u8]) -> Result<Vec<Trade>> {
        self.bytes = self
            .bytes
            .checked_add(bytes.len())
            .filter(|n| *n <= 8 * 1024 * 1024)
            .ok_or_else(invalid)?;
        let doc = onlyalpha_data_source_binance::reference_capture::read_json(bytes)
            .map_err(|_| invalid())?;
        let rows = doc
            .as_array()
            .filter(|r| r.len() <= self.limit)
            .ok_or_else(invalid)?;
        let Some(mut first) = self.cursor else {
            match rows.as_slice() {
                [] => self.complete = true,
                [locator] => {
                    self.cursor = Some(
                        locator["f"]
                            .as_i64()
                            .filter(|id| *id >= 0)
                            .ok_or_else(invalid)?,
                    )
                }
                _ => return Err(invalid()),
            }
            return Ok(vec![]);
        };
        let mut page = vec![];
        let mut crossed = false;
        for row in rows {
            if row["id"].as_i64() != Some(first) {
                return Err(invalid());
            }
            let trade = facts::tick(&self.asset, &self.id, row, false)?;
            let time = row["time"]
                .as_i64()
                .filter(|v| *v >= 0)
                .ok_or_else(invalid)?;
            match &self.selection {
                Selection::Window(w) => {
                    if self.previous_ms.is_some_and(|p| p > time) {
                        return Err(invalid());
                    }
                    if w.contains(&time) {
                        page.push(trade)
                    }
                    crossed |= time >= w.end;
                }
                Selection::Suffix(r) => {
                    if !r.contains(&first) {
                        return Err(invalid());
                    };
                    page.push(trade);
                    crossed = first == *r.end();
                }
            }
            self.previous_ms = Some(time);
            if !crossed {
                first = first.checked_add(1).ok_or_else(invalid)?
            } else if matches!(self.selection, Selection::Window(_)) {
                first = first.checked_add(1).ok_or_else(invalid)?
            }
        }
        self.complete = match &self.selection {
            Selection::Window(_) => crossed || rows.len() < self.limit,
            Selection::Suffix(_) => {
                if rows.is_empty() {
                    return Err(invalid());
                };
                crossed
            }
        };
        self.cursor = Some(first);
        Ok(page)
    }
    pub fn step(&mut self, input: StepInput, record: bool) -> Result<Progress> {
        if !record {
            return Err(invalid());
        }
        match (&self.phase, input) {
            (Phase::Start, StepInput::Next) => self.request(),
            (Phase::Read, StepInput::Transport(r)) if r.id == self.request_id => {
                let io::TransportResult::Http(reply) = r.outcome else {
                    return Err(invalid());
                };
                let locator = self.cursor.is_none();
                let page = if reply.status == 200 {
                    self.page(&reply.bytes)?
                } else {
                    vec![]
                };
                self.trades.extend(page.iter().cloned());
                self.phase = Phase::Record;
                Ok(Progress::RecordObservation(Observation {
                    request_id: r.id,
                    stream_id: "rest".into(),
                    event_type: if locator {
                        "/api/v3/aggTrades"
                    } else {
                        "/api/v3/historicalTrades"
                    }
                    .into(),
                    provider_event_id: None,
                    provider_sequence: None,
                    event_ns: None,
                    facts: page.into_iter().map(Fact::Trade).collect(),
                }))
            }
            (Phase::Record, StepInput::Recorded(o)) if o.request_id == self.request_id => {
                self.receipts.push(o.receipt);
                if !self.complete {
                    return self.request();
                }
                self.phase = Phase::Finish;
                Ok(Progress::FinishRecording)
            }
            (Phase::Finish, StepInput::RecordingFinished) => {
                self.phase = Phase::Done;
                Ok(Progress::Done(OperationResult::Trades(ObservedTrades {
                    coverage: match &self.selection {
                        Selection::Window(_) => TradeCoverage::ObservedWindow,
                        Selection::Suffix(r) => TradeCoverage::ExactSuffix((*r.start(), *r.end())),
                    },
                    receipts: std::mem::take(&mut self.receipts),
                    trades: std::mem::take(&mut self.trades),
                })))
            }
            _ => Err(invalid()),
        }
    }
}
