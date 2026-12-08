use super::{guest_command, wit::*};
use onlyalpha_broker::DispatchResult;
use onlyalpha_broker_binance::{codec, wire_response};
use std::collections::BTreeMap;

// Decode the host's actual request independently of the provider's proposed result.
pub(super) fn parameters(query: &str) -> Option<BTreeMap<String, String>> {
    fn field(s: &str) -> Option<String> {
        let mut out = Vec::with_capacity(s.len());
        let mut bytes = s.bytes();
        while let Some(b) = bytes.next() {
            match b {
                b'%' => {
                    let hi = char::from(bytes.next()?).to_digit(16)?;
                    let lo = char::from(bytes.next()?).to_digit(16)?;
                    out.push((hi * 16 + lo) as u8);
                }
                b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => out.push(b),
                _ => return None,
            }
        }
        String::from_utf8(out).ok()
    }
    let mut params = BTreeMap::new();
    for segment in query.split('&') {
        let (k, v) = segment.split_once('=')?;
        if params.insert(field(k)?, field(v)?).is_some() {
            return None;
        }
    }
    Some(params)
}
pub(super) fn matches(wire: &WireRequest, expected: &TradeSemantics) -> Option<()> {
    let command = guest_command::decode(&expected.original)?;
    if expected.venue_account == 0 || wire.path != "/api/v3/order" || !wire.body.is_empty() {
        return None;
    }
    let host = match expected.environment {
        Environment::SpotTestnet => "testnet.binance.vision",
        Environment::Live => "api.binance.com",
    };
    if wire.host != host || wire.port != 443 {
        return None;
    }
    let actual = parameters(&wire.query)?;
    let expected_fields = match (&expected.target, &expected.venue_order, command.operation()) {
        (None, None, onlyalpha_broker::Operation::Submit)
            if matches!(wire.method, Method::Post) && wire.route == "spot-submit" =>
        {
            let request = command.submit_request()?;
            let intent = request.execution_intent().as_ref()?;
            let side = request.side().as_str();
            if request.instrument_id().venue().value() != "BINANCE"
                || intent.position_mode().as_str() != "NETTING"
                || intent.position_side().as_str() != "LONG"
                || intent.close_scope().as_str() != "ANY"
                || !matches!(
                    (side, intent.position_effect().as_str()),
                    ("BUY", "OPEN") | ("SELL", "CLOSE")
                )
                || request.stop_price().is_some()
                || request.expire_time().is_some()
            {
                return None;
            }
            let amount = |s: &str, value: &onlyalpha_domain::numeric::OnlyDecimal| {
                !s.is_empty()
                    && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    && !value.is_negative()
                    && !value.is_zero()
                    && s.parse::<onlyalpha_domain::numeric::OnlyDecimal>()
                        .ok()
                        .as_ref()
                        == Some(value)
            };
            if actual.get("symbol")? != request.instrument_id().symbol().value()
                || actual.get("side")? != side
                || actual.get("newClientOrderId")? != &codec::wire_client(command.client())
                || actual.get("newOrderRespType")? != "ACK"
                || actual.get("type")? != request.order_type().as_str()
                || !amount(
                    actual.get("quantity")?,
                    request.quantity().as_ref()?.value(),
                )
            {
                return None;
            }
            let valid = match request.order_type().as_str() {
                "MARKET" => {
                    actual.len() == 6
                        && request.price().is_none()
                        && request.time_in_force().as_str() == "GTC"
                }
                "LIMIT" => {
                    actual.len() == 8
                        && matches!(request.time_in_force().as_str(), "GTC" | "IOC" | "FOK")
                        && actual.get("timeInForce")? == request.time_in_force().as_str()
                        && amount(actual.get("price")?, request.price().as_ref()?.value())
                }
                _ => false,
            };
            return valid.then_some(());
        }
        (Some(target), Some(id), onlyalpha_broker::Operation::Cancel)
            if matches!(wire.method, Method::Delete) && wire.route == "spot-cancel" =>
        {
            let original = guest_command::decode(target)?;
            if original.operation() != onlyalpha_broker::Operation::Submit
                || original.scope() != command.scope()
                || original.order() != command.order()
                || original.client() != command.client()
            {
                return None;
            }
            let symbol = codec::symbol(&original).ok()?;
            let venue = codec::venue_number(&symbol, id)?;
            BTreeMap::from([
                ("symbol".into(), symbol),
                ("orderId".into(), venue.to_string()),
                (
                    "origClientOrderId".into(),
                    codec::wire_client(command.client()),
                ),
                ("newClientOrderId".into(), codec::cancel_client(&command)),
            ])
        }
        _ => return None,
    };
    (actual == expected_fields).then_some(())
}
pub(super) fn response(
    wire: &WireRequest,
    expected: &TradeSemantics,
    raw: Response,
) -> Option<ResponseProof> {
    matches(wire, expected)?;
    let doc = wire_response::wire_json(&raw.bytes).ok()?;
    if !(200..300).contains(&raw.status) {
        return (wire_response::error_outcome(raw.status, doc["code"].as_i64())
            == DispatchResult::Rejected)
            .then_some(ResponseProof::Rejected);
    }
    let command = guest_command::decode(&expected.original)?;
    let target = match &expected.target {
        Some(t) => guest_command::decode(t)?,
        None => command.clone(),
    };
    let venue = match &expected.venue_order {
        Some(v) => Some(codec::venue_number(&codec::symbol(&target).ok()?, v)?),
        None => None,
    };
    codec::ack_venue(&command, &target, venue, &doc).ok()?;
    Some(ResponseProof::Received)
}
