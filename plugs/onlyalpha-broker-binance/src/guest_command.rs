// Shared by the execution and verification crates. Each crate uses the nominal types of its own world.
use super::wit::{Command, CommandBody, OrderSide, RuntimeKind};
use onlyalpha_broker::BrokerCommand;
use onlyalpha_domain::{base::OnlyDomainModel, identifiers::OnlyInstrumentId};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) fn decode(command: &Command) -> Option<BrokerCommand> {
    let scope = scope_record(&command.scope);
    let id = |value: &str| json!({"schema_version":1,"value":value});
    let amount = |(v, p): &(String, u8)| json!({"schema_version":1,"value":v,"precision":p});
    let side = |s: &OrderSide| match s {
        OrderSide::Buy => "BUY",
        OrderSide::Sell => "SELL",
    };
    let metadata = |fields: &[(String, String)]| {
        let map = fields.iter().cloned().collect::<BTreeMap<_, _>>();
        (map.len() == fields.len()).then_some(map)
    };
    let (kind, request) = match &command.body {
        CommandBody::Submit(r) => {
            // Spot accepts neither stop orders nor an explicit expiry.
            if r.stop_price.is_some() || r.expire_ns.is_some() {
                return None;
            }
            let instrument = r.instrument.parse::<OnlyInstrumentId>().ok()?;
            let intent = &r.intent;
            (
                "SUBMIT",
                json!({"schema_version":1,"request_id":id(&r.id),"instrument_id":instrument.to_record(),"side":side(&r.side),
                "order_type":r.order_type,"quantity":amount(&r.quantity),"time_in_force":r.time_in_force,"account_id":id(&r.account),
                "offset":r.offset,"price":r.price.as_ref().map(amount),"stop_price":Value::Null,"expire_time":Value::Null,
                "tags":r.tags,"metadata":metadata(&r.metadata)?,"execution_intent":{"schema_version":2,"side":side(&intent.side),
                "position_effect":intent.effect,"position_side":intent.position_side,"position_mode":intent.position_mode,
                "close_scope":intent.close_scope,"exposure_constraint":intent.exposure_constraint}}),
            )
        }
        CommandBody::Cancel(r) => (
            "CANCEL",
            json!({"schema_version":1,"request_id":id(&r.id),"order_id":id(&r.order),"reason":r.reason,"metadata":metadata(&r.metadata)?}),
        ),
    };
    BrokerCommand::decode(&json!({"schema_version":1,"scope":scope,"operation":kind,"command_id":command.id,"order":command.order,"client":command.client,"request":request})).ok()
}

pub(super) fn scope_record(scope: &super::wit::Scope) -> Value {
    let runtime_kind = match scope.runtime_kind {
        RuntimeKind::Live => "LIVE",
        RuntimeKind::Sim => "SIM",
        RuntimeKind::Backtest => "BACKTEST",
    };
    json!({"account":scope.account,"engine":scope.engine,"runtime":scope.runtime,"gateway":scope.gateway,"generation":scope.generation,"runtime_kind":runtime_kind})
}
