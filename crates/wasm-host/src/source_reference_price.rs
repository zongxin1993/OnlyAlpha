//! Bind a Spot venue reference tick to its REST response or subscribed connection.
use super::{
    Configuration, Fact, OperationRequest, Result, SourceObservation, SourceRaw, TransportResult,
    market_facts, source_failure, wit,
};
use crate::io::{FrameKind, Method, TransportRequest};
use onlyalpha_domain::{
    market::{OnlyMarketReferenceKind, OnlyMarketReferenceTick, OnlyMarketReferenceTickInput},
    time::OnlyTimestamp,
    value::{ONLY_MAX_PRECISION, OnlyPrice},
};
use onlyalpha_json::Value;

const REST: &str = "/api/v3/referencePrice";
const EVENT: &str = "referencePrice";

fn bad_request() -> crate::Error {
    source_failure("WASM_SOURCE_REFERENCE_PRICE_REQUEST")
}
fn bad_fact() -> crate::Error {
    source_failure("WASM_SOURCE_FACT_RELATION")
}

enum Input {
    Rest,
    Subscribe,
    Receiving {
        handle: u64,
        acknowledgement: Option<u64>,
    },
    Closed,
}

pub(super) struct ReferencePrice {
    input: Input,
    symbol: String,
    instrument: onlyalpha_domain::identifiers::OnlyInstrumentId,
    precision: u8,
    topic: String,
}

impl ReferencePrice {
    pub(super) fn open(
        request: &OperationRequest,
        configuration: &Configuration,
    ) -> Result<Option<Self>> {
        let (asset, stream) = match request {
            OperationRequest::SpotReferencePrice(asset) => (asset, false),
            OperationRequest::SpotFacts((asset, wit::SpotFactFamily::ReferencePrices)) => {
                (asset, true)
            }
            _ => return Ok(None),
        };
        let Configuration::Spot(config) = configuration else {
            return Err(bad_request());
        };
        if !market_facts::supports_spot_facts(config, stream)
            || !market_facts::valid_spot_instrument(asset)
            || asset.price_precision > ONLY_MAX_PRECISION
        {
            return Err(bad_request());
        }
        Ok(Some(Self {
            input: if stream {
                Input::Subscribe
            } else {
                Input::Rest
            },
            instrument: asset.id.parse().map_err(|_| bad_request())?,
            symbol: asset.raw_symbol.clone(),
            precision: asset.price_precision,
            topic: format!("{}@{EVENT}", asset.raw_symbol.to_lowercase()),
        }))
    }

    fn subscription_id(&self, bytes: &[u8]) -> Option<u64> {
        let body = onlyalpha_json::parse_record(bytes, bytes.len()).ok()?;
        let [topic] = body["params"].as_array()?.as_slice() else {
            return None;
        };
        if body.as_object()?.len() != 3
            || body["method"] != "SUBSCRIBE"
            || topic.as_str()? != self.topic
        {
            return None;
        }
        body["id"].as_u64()
    }

    pub(super) fn verify_request(&self, request: &TransportRequest) -> Result<()> {
        let valid = match (&self.input, request) {
            (Input::Rest, TransportRequest::Http(http)) => {
                http.route().path == REST
                    && http.method() == Method::Get
                    && http.body().is_empty()
                    && matches!(http.parameters(), [(key, value)] if key == "symbol" && value == &self.symbol)
            }
            (Input::Subscribe, TransportRequest::Open { route, subscribe }) => {
                route.path == "/ws" && self.subscription_id(subscribe).is_some()
            }
            (
                Input::Receiving { handle, .. },
                TransportRequest::Receive { stream } | TransportRequest::Close { stream },
            ) => handle == stream,
            _ => false,
        };
        valid.then_some(()).ok_or_else(bad_request)
    }

    pub(super) fn completed(
        &mut self,
        request: &TransportRequest,
        outcome: &TransportResult,
        handle: Option<u64>,
    ) -> Result<()> {
        match (request, outcome) {
            (TransportRequest::Open { subscribe, .. }, TransportResult::Opened(_)) => {
                self.input = Input::Receiving {
                    handle: handle.ok_or_else(bad_request)?,
                    acknowledgement: self.subscription_id(subscribe),
                };
            }
            (TransportRequest::Receive { .. }, TransportResult::StreamMessage(_)) => {}
            _ => self.input = Input::Closed,
        }
        Ok(())
    }

    fn tick(&self, raw: &Value, stream: bool) -> Option<(wit::ReferenceTick, i64, i64)> {
        let (symbol, price, time) = if stream {
            if raw["e"] != EVENT {
                return None;
            }
            ("s", "r", "t")
        } else {
            if raw.get("e").is_some() {
                return None;
            }
            ("symbol", "referencePrice", "timestamp")
        };
        if raw[symbol].as_str()? != self.symbol {
            return None;
        }
        let millis = raw[time].as_i64().filter(|ms| *ms >= 0)?;
        let event_ns = millis.checked_mul(1_000_000)?;
        let time = OnlyTimestamp::from_unix_millis(millis.into())
            .to_datetime_exact()
            .ok()?;
        let price = match raw.get(price)? {
            Value::Null => None,
            Value::String(s) => Some(
                OnlyPrice::new(
                    market_facts::canonical_spot_decimal(s, self.precision).ok()?,
                    self.precision,
                )
                .ok()?,
            ),
            _ => return None,
        };
        let tick = OnlyMarketReferenceTick::new(OnlyMarketReferenceTickInput {
            instrument_id: self.instrument.clone(),
            ts_event: time,
            ts_init: time,
            sequence: millis.into(),
            source: market_facts::SPOT_FACT_SOURCE.to_owned(),
            reference_kind: OnlyMarketReferenceKind::VenueReferencePrice,
            price,
        })
        .ok()?;
        Some((
            wit::ReferenceTick {
                instrument: tick.instrument_id().to_string(),
                event_at: tick.ts_event().to_string(),
                initialized_at: tick.ts_init().to_string(),
                sequence: tick.sequence().to_string(),
                source: tick.source().clone(),
                kind: tick.reference_kind().as_str().into(),
                price: tick
                    .price()
                    .as_ref()
                    .map(|p| (p.value().to_string(), p.precision())),
            },
            millis,
            event_ns,
        ))
    }

    /// A malformed frame can retain its original bytes with zero facts before ending the operation.
    pub(super) fn verify_observation(
        &mut self,
        observation: &mut SourceObservation,
    ) -> Result<bool> {
        let (bytes, stream, eligible) = match (&observation.request, &observation.raw) {
            (TransportRequest::Http(_), SourceRaw::Http(reply)) => {
                (reply.bytes.as_slice(), false, reply.status == 200)
            }
            (TransportRequest::Receive { stream }, SourceRaw::Frame(frame)) if matches!(self.input, Input::Receiving { handle, .. } if handle == *stream) => {
                (frame.bytes.as_slice(), true, frame.kind == FrameKind::Text)
            }
            _ => return Err(bad_request()),
        };
        let wire = if eligible {
            onlyalpha_json::parse_record(bytes, bytes.len()).ok()
        } else {
            None
        };
        let value = &mut observation.value;
        value.stream_id = if stream {
            self.topic.clone()
        } else {
            "rest".into()
        };
        value.event_type = if stream { EVENT.into() } else { REST.into() };
        let mut acknowledged = false;
        if let (
            Input::Receiving {
                acknowledgement, ..
            },
            Some(wire),
        ) = (&mut self.input, &wire)
            && acknowledgement.is_some()
            && wire.as_object().is_some_and(|o| o.len() == 2)
            && wire.get("result") == Some(&Value::Null)
            && wire["id"].as_u64() == *acknowledgement
        {
            *acknowledgement = None;
            acknowledged = true;
            value.event_type = "subscription".into();
        }
        let expected = wire.as_ref().and_then(|raw| self.tick(raw, stream));
        let sequence = expected.as_ref().map(|(_, ms, _)| *ms);
        let event_ns = expected.as_ref().map(|(_, _, ns)| *ns);
        if value.provider_event_id.is_some()
            || value.provider_sequence.is_some_and(|n| Some(n) != sequence)
            || value.event_ns.is_some_and(|n| Some(n) != event_ns)
        {
            return Err(bad_fact());
        }
        value.provider_sequence = sequence;
        value.event_ns = event_ns;
        match (expected, value.facts.as_slice()) {
            (Some((expected, _, _)), [Fact::ReferenceTick(claim)]) if *claim == expected => {
                if let Input::Receiving {
                    acknowledgement, ..
                } = &mut self.input
                {
                    *acknowledgement = None;
                }
                Ok(true)
            }
            (None, []) => Ok(acknowledged),
            _ => Err(bad_fact()),
        }
    }
}
