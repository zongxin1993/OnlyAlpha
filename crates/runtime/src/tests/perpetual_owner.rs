use super::*;
use onlyalpha_broker::{Capabilities, CommandState, Connection, DispatchResult, TradingPort};
use onlyalpha_domain::{
    enums::OnlyOrderSide,
    trading::{OnlyExecutionIntent, OnlyPositionEffect},
};
use onlyalpha_strategy::callback::OpenOrderStatus;

const BEFORE_FUNDING: u64 = 1_788_249_540_000_000_000;

fn fixture() -> (PerpetualSessionOwner, MemoryBroker, Value) {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let mut config = fixture["config"].clone();
    let scope =
        Scope::decode(&fixture["inputs"][3]["payload"]["broker"]["record"]["scope"]).unwrap();
    let broker_binding = json!({"scope":scope.record(),"driver":"perpetual-owner-test"});
    let broker_digest = onlyalpha_broker::digest(&broker_binding);
    config["perpetual"]["execution_source_binding"] = json!(broker_digest);
    let mut mark = fixture["inputs"][0]["payload"]["fact"].clone();
    mark["value"]["value"] = json!("10.00");
    let rows = json!([{"raw":onlyalpha_json::compact_text(&mark),
        "raw_sha256":fingerprint(&mark),"facts":[mark]}]);
    config["perpetual"]["source_cut_sha256"] = json!(fingerprint(&rows));
    config["perpetual"]["source_rows"] = rows;
    let configuration = RunConfiguration::from_record(config).unwrap();
    let binding = crate::RunBinding::for_callback(
        &configuration,
        &"a".repeat(64),
        &"b".repeat(64),
        &"b".repeat(64),
        &"c".repeat(64),
        &"d".repeat(64),
    )
    .unwrap();
    let owner = PerpetualSessionOwner::new(
        Session::new(&configuration, &binding).unwrap(),
        scope.clone(),
    )
    .unwrap();
    let mut broker = MemoryBroker::new(scope, &broker_binding, &broker_digest, 16).unwrap();
    broker.set_connection(Connection::Ready);
    broker.set_health(true, true, true);
    (owner, broker, fixture)
}

#[test]
fn wrong_quantity_unit_and_unavailable_funding_refuse_open_without_advancing() {
    let (mut owner, _, _) = fixture();
    let at = OnlyTimestamp::from_unix_nanos(BEFORE_FUNDING.into());
    let bar = MarketBar::new(
        at.clone(),
        vec![(owner.instrument.clone(), BTreeMap::new())],
    )
    .unwrap();
    owner.prepare_market(&bar).unwrap();
    let legacy = OrderIntent::new(
        owner.instrument.clone(),
        onlyalpha_domain::enums::OnlyOrderSide::Buy,
        OnlyOrderType::Limit,
        "1".parse().unwrap(),
        Some("100.00".parse().unwrap()),
        OnlyTimeInForce::Gtc,
        "base",
    )
    .unwrap();
    let denied = owner.admit(&legacy, &at).unwrap();
    assert!(denied.command.is_none());
    assert_eq!(denied.facts[0]["reason"], "MEMORY_PERPETUAL_INTENT");

    let execution_intent = onlyalpha_domain::trading::OnlyExecutionIntent::new(
        onlyalpha_domain::enums::OnlyOrderSide::Buy,
        OnlyPositionSide::Long,
        onlyalpha_domain::trading::OnlyPositionEffect::Open,
        OnlyCloseScope::Any,
        OnlyExposureConstraint::None,
        OnlyPositionMode::Netting,
    )
    .unwrap();
    let fractional = OrderIntent::contract_limit(
        owner.instrument.clone(),
        execution_intent.clone(),
        "0.5".parse().unwrap(),
        "100.00".parse().unwrap(),
        OnlyTimeInForce::Gtc,
        "fractional",
    )
    .unwrap();
    let denied = owner.admit(&fractional, &at).unwrap();
    assert!(denied.command.is_none());
    assert_eq!(denied.facts[0]["reason"], "EXECUTION_MARKET_LIMIT_RULES");

    let contract = OrderIntent::contract_limit(
        owner.instrument.clone(),
        execution_intent,
        "1".parse().unwrap(),
        "100.00".parse().unwrap(),
        OnlyTimeInForce::Gtc,
        "open",
    )
    .unwrap();
    owner.set_funding_pending(true);
    let denied = owner.admit(&contract, &at).unwrap();
    assert!(denied.command.is_none());
    assert_eq!(
        denied.facts[0]["reason"],
        "MEMORY_PERPETUAL_FUNDING_UNRESOLVED"
    );
    assert_eq!(owner.session().sequence(), 0);
    assert_eq!(
        owner.session().account_snapshot().unwrap()["cash"],
        "20.00000000"
    );
}

struct ControlledVenue(DispatchResult);

impl TradingPort for ControlledVenue {
    fn capabilities(&self) -> Capabilities {
        Capabilities::new(&["SUBMIT_ORDER", "LIMIT_ORDER", "CANCEL_ORDER"]).unwrap()
    }

    fn dispatch(&mut self, _: &BrokerCommand) -> std::result::Result<DispatchResult, BrokerError> {
        Ok(self.0)
    }
}

fn original_fact(command: &BrokerCommand, sequence: u64, kind: &str, mut payload: Value) -> Fact {
    payload["order"] = json!(command.order());
    let now = BEFORE_FUNDING + sequence;
    Fact::decode(&json!({
        "scope":command.scope().record(),"session":"perpetual-recovery-test",
        "source_sequence":sequence,"update_id":format!("original-{sequence}"),
        "correlation":command.order(),
        "causation":if kind=="TRADE" { command.order() } else { command.id() },
        "ts_event":now,"ts_init":now,"kind":kind,"payload":payload,"quality":[]
    }))
    .unwrap()
}

fn observe(
    owner: &mut PerpetualSessionOwner,
    broker: &mut MemoryBroker,
    command: &BrokerCommand,
    sequence: u64,
    kind: &str,
    payload: Value,
) {
    let fact = original_fact(command, sequence, kind, payload);
    broker.ingest(std::slice::from_ref(&fact)).unwrap();
    owner
        .apply_finite_venue(&fact, broker, (BEFORE_FUNDING + sequence) as i64)
        .unwrap();
    broker.acknowledge(owner, fact.identity()).unwrap();
}

fn long_intent(owner: &PerpetualSessionOwner, side: OnlyOrderSide, quantity: &str) -> OrderIntent {
    let (effect, constraint) = match side {
        OnlyOrderSide::Buy => (OnlyPositionEffect::Open, OnlyExposureConstraint::None),
        OnlyOrderSide::Sell => (
            OnlyPositionEffect::Close,
            OnlyExposureConstraint::ReduceOnly,
        ),
    };
    OrderIntent::contract_limit(
        owner.instrument.clone(),
        OnlyExecutionIntent::new(
            side,
            OnlyPositionSide::Long,
            effect,
            OnlyCloseScope::Any,
            constraint,
            OnlyPositionMode::Netting,
        )
        .unwrap(),
        quantity.parse().unwrap(),
        "10.00".parse().unwrap(),
        OnlyTimeInForce::Gtc,
        "controlled-originals-test",
    )
    .unwrap()
}

fn prepare_market(owner: &mut PerpetualSessionOwner, offset: u64) -> OnlyTimestamp {
    let at = OnlyTimestamp::from_unix_nanos((BEFORE_FUNDING + offset).into());
    let bar = MarketBar::new(
        at.clone(),
        vec![(owner.instrument.clone(), BTreeMap::new())],
    )
    .unwrap();
    owner.prepare_market(&bar).unwrap();
    at
}

fn accepted_open(quantity: &str) -> (PerpetualSessionOwner, MemoryBroker, Value, BrokerCommand) {
    let (mut owner, mut broker, fixture) = fixture();
    let mark =
        owner.session().configuration().record()["perpetual"]["source_rows"][0]["facts"][0].clone();
    owner
        .apply_finite_reference(Cow::Owned(mark), &broker, BEFORE_FUNDING, None)
        .unwrap();
    let at = prepare_market(&mut owner, 0);
    assert!(
        owner
            .instrument_open_orders(&at, &owner.instrument)
            .unwrap()
            .is_empty()
    );
    let order_intent = long_intent(&owner, OnlyOrderSide::Buy, quantity);
    let command = owner.admit(&order_intent, &at).unwrap().command.unwrap();
    broker
        .dispatch(
            &owner,
            &mut ControlledVenue(DispatchResult::Received),
            &command,
        )
        .unwrap();
    observe(
        &mut owner,
        &mut broker,
        &command,
        1,
        "ACCEPTED",
        json!({"venue":"venue-test"}),
    );
    (owner, broker, fixture, command)
}

fn fill_payload(fixture: &Value, command: &BrokerCommand, quantity: &str) -> Value {
    let mut fill = fixture["inputs"][4]["payload"]["broker"]["record"]["payload"]["fill"].clone();
    fill["order_id"]["value"] = json!(command.order());
    fill["venue_order_id"]["value"] = json!("venue-test");
    fill["quantity"]["value"] = json!(quantity);
    fill["price"]["value"] = json!("10.00");
    fill["reference_price"]["value"] = json!("10.00");
    fill["ts_event"]["unix_nanos"] = json!(BEFORE_FUNDING + 2);
    fill["ts_init"] = fill["ts_event"].clone();
    fill["external_sequence"] = json!(2);
    json!({"fill":fill})
}

#[test]
fn funding_pending_blocks_new_opens_while_a_proved_cancellation_releases_unused_margin() {
    let (mut owner, mut broker, fixture, command) = accepted_open("2");
    let at = OnlyTimestamp::from_unix_nanos(BEFORE_FUNDING.into());
    let order_intent = long_intent(&owner, OnlyOrderSide::Buy, "2");
    let instrument = owner.instrument.clone();
    assert_eq!(command.scope(), &owner.scope);
    assert_eq!(
        command.submit_request().unwrap().instrument_id(),
        &instrument
    );
    observe(
        &mut owner,
        &mut broker,
        &command,
        2,
        "TRADE",
        fill_payload(&fixture, &command, "1"),
    );
    let partial = owner.session().account_snapshot().unwrap();
    assert_eq!(partial["occupied_margin"], "2.00000000");
    assert_eq!(partial["reserved_margin"], "2.00000000");

    let now = OnlyTimestamp::from_unix_nanos((BEFORE_FUNDING + 3).into());
    let account = owner.account(&now).unwrap();
    let pending = owner.instrument_open_orders(&now, &instrument).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].filled_quantity, "1".parse().unwrap());
    assert_eq!(pending[0].remaining_quantity, Some("1".parse().unwrap()));
    assert_eq!(account.positions()[0].instrument(), &instrument);
    assert_eq!(account.positions()[0].side(), OnlyPositionSide::Long);
    assert_eq!(account.positions()[0].quantity(), &"1".parse().unwrap());
    assert_eq!(prepare_market(&mut owner, 3), now);
    owner.set_funding_pending(true);
    let before = owner.session().sequence();
    let denied = owner.admit(&order_intent, &now).unwrap();
    assert!(denied.command.is_none());
    assert_eq!(
        denied.facts[0]["reason"],
        "MEMORY_PERPETUAL_FUNDING_UNRESOLVED"
    );
    assert_eq!(owner.session().sequence(), before);
    let mut cancel = json!({"schema_version":1,
        "request_id":{"schema_version":1,"value":"cancel-partial"},
        "order_id":{"schema_version":1,"value":command.order()},
        "reason":"close unfilled remainder","metadata":{}});
    let request = OnlyCancelOrderRequest::from_record(&cancel).unwrap();
    let mut invalid = cancel.clone();
    invalid["order_id"]["value"] = json!("unrelated-order");
    let unknown = OnlyCancelOrderRequest::from_record(&invalid).unwrap();
    assert_eq!(
        owner.cancel_command(&unknown, &now).unwrap_err().0,
        "ORDER_NOT_FOUND"
    );

    invalid = cancel.clone();
    invalid["reason"] = json!("");
    let missing_reason = OnlyCancelOrderRequest::from_record(&invalid).unwrap();
    assert_eq!(
        owner.cancel_command(&missing_reason, &now).unwrap_err().0,
        "MEMORY_PERPETUAL_CANCEL_REASON"
    );
    assert_eq!(
        owner.cancel_command(&request, &at).unwrap_err().0,
        "MEMORY_PERPETUAL_CANCEL_TIME"
    );
    assert_eq!(owner.session().sequence(), before);

    let cancellation = owner.cancel_command(&request, &now).unwrap();
    assert_eq!(owner.cancel_command(&request, &now).unwrap(), cancellation);
    invalid = cancel.clone();
    invalid["request_id"]["value"] = json!("cancel-again");
    let another_request = OnlyCancelOrderRequest::from_record(&invalid).unwrap();
    assert_eq!(
        owner.cancel_command(&another_request, &now).unwrap_err().0,
        "MEMORY_PERPETUAL_CANCEL_STATE"
    );
    cancel["reason"] = json!("different request body");
    let conflicting = OnlyCancelOrderRequest::from_record(&cancel).unwrap();
    assert_eq!(
        owner.cancel_command(&conflicting, &now).unwrap_err().0,
        "MEMORY_PERPETUAL_CANCEL_CONFLICT"
    );
    assert_eq!(owner.session().sequence(), before + 1);
    assert_eq!(
        owner.session().account_snapshot().unwrap()["reserved_margin"],
        "2.00000000"
    );
    broker
        .dispatch(
            &owner,
            &mut ControlledVenue(DispatchResult::Received),
            &cancellation,
        )
        .unwrap();
    observe(
        &mut owner,
        &mut broker,
        &cancellation,
        4,
        "CANCELLED",
        json!({"venue":"venue-test","reason":"","filled":"1","filled_quote":"10"}),
    );
    let after = OnlyTimestamp::from_unix_nanos((BEFORE_FUNDING + 4).into());
    assert!(
        owner
            .instrument_open_orders(&after, &instrument)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        owner
            .instrument_open_orders(&now, &instrument)
            .unwrap_err()
            .0,
        "TRADING_PORTFOLIO_BOOK_FUTURE_FACT"
    );
    let account = owner.session().account_snapshot().unwrap();
    assert_eq!(account["reserved_margin"], "0.00000000");
    assert_eq!(account["occupied_margin"], "2.00000000");
    assert_eq!(account["cash"], partial["cash"]);
    assert_eq!(owner.session().sequence(), before + 2);
    assert!(broker.pending().is_empty());
    assert_eq!(
        owner.cancel_command(&another_request, &now).unwrap_err().0,
        "MEMORY_PERPETUAL_CANCEL_STATE"
    );
    assert_eq!(owner.cancel_command(&request, &now).unwrap(), cancellation);
    assert_eq!(owner.session().sequence(), before + 2);
    let terminal = owner.session().order("cluster", command.order()).unwrap();
    assert_eq!(terminal["status"], "CANCELLED");
    assert_eq!(terminal["quantity"]["value"], "2");
    assert_eq!(terminal["filled_quantity"]["value"], "1");
    assert_eq!(terminal["venue_order_id"]["value"], "venue-test");
}

#[test]
fn an_original_overfill_stays_in_reconciliation_without_economic_mutation() {
    let (mut owner, mut broker, fixture, command) = accepted_open("1");
    let fact = original_fact(&command, 2, "TRADE", fill_payload(&fixture, &command, "2"));
    let before = owner.session().state().unwrap();
    let sequence = owner.session().sequence();
    broker.ingest(std::slice::from_ref(&fact)).unwrap();
    assert_eq!(
        owner
            .apply_finite_venue(&fact, &broker, (BEFORE_FUNDING + 2) as i64)
            .unwrap_err()
            .0,
        "EXECUTION_PERPETUAL_RECONCILING"
    );
    assert_eq!(owner.session().state().unwrap(), before);
    assert_eq!(owner.session().sequence(), sequence);
    assert_eq!(broker.pending(), std::slice::from_ref(&fact));
    assert_eq!(
        broker.original().observed(fact.identity()).unwrap().fact(),
        &fact
    );
    assert!(owner.simulation_receipt(&fact).unwrap().is_none());

    let at = prepare_market(&mut owner, 3);
    let next = long_intent(&owner, OnlyOrderSide::Buy, "1");
    let denied = owner.admit(&next, &at).unwrap();
    assert!(denied.command.is_none());
    assert_eq!(
        denied.facts[0]["reason"],
        "MEMORY_VENUE_RECONCILIATION_REQUIRED"
    );
    assert_eq!(owner.session().sequence(), sequence);
}

#[test]
fn unknown_and_pending_cancel_keep_the_original_close_reservation() {
    let (mut owner, mut broker, fixture, opening) = accepted_open("2");
    observe(
        &mut owner,
        &mut broker,
        &opening,
        2,
        "TRADE",
        fill_payload(&fixture, &opening, "2"),
    );
    let at = prepare_market(&mut owner, 3);
    let intent = long_intent(&owner, OnlyOrderSide::Sell, "2");
    let close = owner.admit(&intent, &at).unwrap().command.unwrap();
    assert_eq!(
        broker
            .dispatch(
                &owner,
                &mut ControlledVenue(DispatchResult::Unknown),
                &close
            )
            .unwrap(),
        CommandState::Unknown
    );
    let unknown = owner
        .input(
            BEFORE_FUNDING + 3,
            "SUBMISSION",
            "controlled-original-close-unknown",
            json!({"schema_version":1,"order":close.order(),"outcome":"UNKNOWN"}),
        )
        .unwrap();
    owner.session.apply(&unknown).unwrap();
    let open_orders = owner
        .instrument_open_orders(&at, &owner.instrument)
        .unwrap();
    assert_eq!(open_orders.len(), 1);
    assert_eq!(open_orders[0].status, OpenOrderStatus::Unknown);
    let sequence = owner.session().sequence();
    let denied = owner.admit(&intent, &at).unwrap();
    assert!(denied.command.is_none());
    assert_eq!(denied.facts[0]["reason"], "EXECUTION_RISK_DENIED");
    assert_eq!(owner.session().sequence(), sequence);

    let request = OnlyCancelOrderRequest::from_record(&json!({"schema_version":1,
        "request_id":{"schema_version":1,"value":"cancel-unknown-close"},
        "order_id":{"schema_version":1,"value":close.order()},
        "reason":"cancel unknown reduce-only close","metadata":{}}))
    .unwrap();
    let cancellation = owner.cancel_command(&request, &at).unwrap();
    let pending = owner.session().state().unwrap();
    let hold = &pending["position"]["reservations"][0];
    assert_eq!(hold["stage"], "RELEASE_PENDING");
    assert_eq!(hold["remaining"], "2");
    let denied = owner.admit(&intent, &at).unwrap();
    assert!(denied.command.is_none());
    assert_eq!(denied.facts[0]["reason"], "EXECUTION_RISK_DENIED");
    assert_eq!(owner.session().sequence(), sequence + 1);

    broker
        .dispatch(
            &owner,
            &mut ControlledVenue(DispatchResult::Received),
            &cancellation,
        )
        .unwrap();
    let account = owner.session().account_snapshot().unwrap();
    observe(
        &mut owner,
        &mut broker,
        &cancellation,
        4,
        "CANCELLED",
        json!({"venue":"venue-close","reason":"","filled":"0","filled_quote":"0"}),
    );
    let settled = owner.session().state().unwrap();
    assert_eq!(settled["position"]["reservations"][0]["stage"], "RELEASED");
    assert_eq!(settled["position"]["reservations"][0]["remaining"], "0");
    let released = owner.session().account_snapshot().unwrap();
    assert_eq!(released["occupied_margin"], account["occupied_margin"]);
    assert_eq!(released["cash"], account["cash"]);
    let at = prepare_market(&mut owner, 5);
    let positions = owner.account(&at).unwrap();
    assert_eq!(positions.positions()[0].quantity(), &"2".parse().unwrap());
    assert!(owner.admit(&intent, &at).unwrap().command.is_some());
}
