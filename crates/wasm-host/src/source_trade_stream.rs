//! Scope live Spot trade reads to the selected instrument, recovery cursor and connection.
use super::{
    Configuration, SourceObservation, SourceRaw, TransportResult, source_failure, trade, wit,
};
use crate::io::{FrameKind, HttpRequest, Method, TransportRequest};
use crate::{Error, Result};

fn wire_error() -> Error {
    source_failure("WASM_SOURCE_TRADE_WIRE")
}

/// Bind the recent baseline to the installed size and the suffix to its explicit bounded page.
pub(super) fn continuous_page(
    request: &HttpRequest,
    symbol: &str,
    page_size: u16,
) -> Result<(Option<i64>, usize)> {
    let path = request.route().path.as_str();
    if !matches!(path, "/api/v3/trades" | "/api/v3/historicalTrades")
        || request.method() != Method::Get
        || !request.body().is_empty()
        || !(1..=1000).contains(&page_size)
    {
        return Err(wire_error());
    }
    let mut matched_symbol = false;
    let mut from = None;
    let mut limit = None;
    for (key, value) in request.parameters() {
        match key.as_str() {
            "symbol" if !matched_symbol && value == symbol => matched_symbol = true,
            "fromId" if path == "/api/v3/historicalTrades" && from.is_none() => {
                let id: i64 = value.parse().map_err(|_| wire_error())?;
                if id < 0 || id.to_string() != *value {
                    return Err(wire_error());
                }
                from = Some(id);
            }
            "limit" if limit.is_none() => {
                let count: u16 = value.parse().map_err(|_| wire_error())?;
                if !(1..=page_size).contains(&count) || count.to_string() != *value {
                    return Err(wire_error());
                }
                limit = Some(count);
            }
            _ => return Err(wire_error()),
        }
    }
    let limit = limit.ok_or_else(wire_error)?;
    if !matched_symbol
        || (path == "/api/v3/trades" && limit != page_size)
        || (path == "/api/v3/historicalTrades" && from.is_none())
    {
        return Err(wire_error());
    }
    Ok((from, usize::from(limit)))
}

enum Connection {
    Disconnected,
    Receiving {
        handle: u64,
        pending_ack: Option<u64>,
        confirmed: bool,
    },
    // A failed read can leave a handle in the I/O session. Only its close is safe.
    NeedsClose(u64),
    Finished,
}

pub(super) struct TradeStreamTransport {
    continuous: bool,
    symbol: String,
    topic: String,
    page_size: u16,
    connection: Connection,
}

impl TradeStreamTransport {
    pub(super) fn open(
        input: &wit::OperationRequest,
        config: &Configuration,
    ) -> Result<Option<Self>> {
        let (instrument, continuous) = match input {
            wit::OperationRequest::SpotTradeStream(input) => (&input.instrument, true),
            wit::OperationRequest::SpotFacts((instrument, wit::SpotFactFamily::Trades)) => {
                (instrument, false)
            }
            _ => return Ok(None),
        };
        let Configuration::Spot(config) = config else {
            return Err(source_failure("WASM_SOURCE_CONFIGURATION"));
        };
        if continuous && !(1..=1000).contains(&config.rest_page_size) {
            return Err(source_failure("WASM_SOURCE_CONFIGURATION"));
        }
        Ok(Some(Self {
            continuous,
            symbol: instrument.raw_symbol.clone(),
            topic: format!("{}@trade", instrument.raw_symbol.to_lowercase()),
            page_size: config.rest_page_size,
            connection: Connection::Disconnected,
        }))
    }

    fn subscription_id(&self, subscribe: &[u8]) -> Option<u64> {
        let wire = onlyalpha_json::parse_record(subscribe, subscribe.len()).ok()?;
        let [topic] = wire["params"].as_array()?.as_slice() else {
            return None;
        };
        if wire.as_object()?.len() != 3
            || wire["method"] != "SUBSCRIBE"
            || topic.as_str()? != self.topic
        {
            return None;
        }
        wire["id"].as_u64()
    }

    pub(super) fn check_request(
        &self,
        effect: &TransportRequest,
        cursor: Option<&trade::TradeCursor>,
    ) -> Result<()> {
        match (effect, &self.connection) {
            (TransportRequest::Http(request), _) if self.continuous => {
                let (from, _) = continuous_page(request, &self.symbol, self.page_size)?;
                let cursor = cursor.ok_or_else(wire_error)?;
                let allowed = match from {
                    Some(id) => cursor.next_id() == Some(id),
                    None => !cursor.has_baseline(),
                };
                allowed
                    .then_some(())
                    .ok_or_else(|| source_failure("WASM_SOURCE_TRADE_GAP"))
            }
            (TransportRequest::Open { route, subscribe }, Connection::Disconnected)
                if route.path == "/ws" && self.subscription_id(subscribe).is_some() =>
            {
                Ok(())
            }
            (
                TransportRequest::Receive { stream } | TransportRequest::Close { stream },
                Connection::Receiving { handle, .. },
            )
            | (TransportRequest::Close { stream }, Connection::NeedsClose(handle))
                if stream == handle =>
            {
                Ok(())
            }
            _ => Err(wire_error()),
        }
    }

    pub(super) fn completed(
        &mut self,
        effect: &TransportRequest,
        outcome: &TransportResult,
        actual_handle: Option<u64>,
    ) -> Result<()> {
        match (effect, outcome) {
            (TransportRequest::Open { subscribe, .. }, TransportResult::Opened(_)) => {
                self.connection = Connection::Receiving {
                    handle: actual_handle.ok_or_else(wire_error)?,
                    pending_ack: Some(self.subscription_id(subscribe).ok_or_else(wire_error)?),
                    confirmed: false,
                };
            }
            (
                TransportRequest::Receive { stream } | TransportRequest::Close { stream },
                TransportResult::Failed(_),
            ) => {
                self.connection = Connection::NeedsClose(*stream);
            }
            (TransportRequest::Open { .. }, TransportResult::Failed(_))
            | (TransportRequest::Receive { .. }, TransportResult::StreamEnded)
            | (TransportRequest::Close { .. }, TransportResult::Closed) => {
                self.connection = if self.continuous {
                    Connection::Disconnected
                } else {
                    Connection::Finished
                };
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn verify_frame(&self, observation: &SourceObservation) -> Result<()> {
        let (
            TransportRequest::Receive { stream },
            SourceRaw::Frame(frame),
            Connection::Receiving {
                handle,
                pending_ack,
                ..
            },
        ) = (&observation.request, &observation.raw, &self.connection)
        else {
            return Err(wire_error());
        };
        if stream != handle || frame.kind != FrameKind::Text {
            return Err(wire_error());
        }
        // The shared trade decoder verifies the event, symbol (including combined streams)
        // and every economic field of the claimed trade against these same frame bytes.
        match observation.value.facts.as_slice() {
            [wit::Fact::Trade(_)] => Ok(()),
            // The cursor independently matched this frame to its confirmed canonical trade.
            [] if observation.value.provider_sequence.is_some() => Ok(()),
            [] => {
                let id = (*pending_ack).ok_or_else(wire_error)?;
                let wire = onlyalpha_json::parse_record(&frame.bytes, frame.bytes.len())
                    .map_err(|_| wire_error())?;
                let valid = wire.as_object().is_some_and(|body| body.len() == 2)
                    && wire.get("result").is_some_and(|value| value.is_null())
                    && wire["id"].as_u64() == Some(id);
                valid.then_some(()).ok_or_else(wire_error)
            }
            _ => Err(wire_error()),
        }
    }

    /// Called only after the frame's receipt has been read back and matched.
    pub(super) fn confirm_frame(&mut self, observation: &SourceObservation) {
        if matches!(&observation.raw, SourceRaw::Frame(_))
            && let Connection::Receiving {
                pending_ack,
                confirmed,
                ..
            } = &mut self.connection
        {
            if observation.value.facts.is_empty() && observation.value.provider_sequence.is_none() {
                *pending_ack = None;
            }
            *confirmed = true;
        }
    }

    pub(super) fn require_ready(&self) -> Result<()> {
        if matches!(
            self.connection,
            Connection::Receiving {
                confirmed: true,
                ..
            }
        ) {
            Ok(())
        } else {
            Err(source_failure("WASM_SOURCE_TRADE_CHECKPOINT"))
        }
    }

    pub(super) fn reported_lost(&mut self) {
        if let Connection::Receiving { handle, .. } = &self.connection {
            self.connection = Connection::NeedsClose(*handle);
        }
    }
}
