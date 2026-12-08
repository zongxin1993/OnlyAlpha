use super::*;
use onlyalpha_broker::{
    ApplicationReceipt, BrokerCommand, Capabilities, Connection, DispatchResult, Fact,
    FiniteRuntimeReader, MemoryBroker, OrderView, SimulationIntent, TradingPort,
};

struct ControlledVenue;

impl TradingPort for ControlledVenue {
    fn capabilities(&self) -> Capabilities {
        Capabilities::new(&["SUBMIT_ORDER", "MARKET_ORDER"]).unwrap()
    }

    fn dispatch(&mut self, _: &BrokerCommand) -> Result<DispatchResult, onlyalpha_broker::Error> {
        Ok(DispatchResult::Received)
    }
}

struct OtherAdmission;

impl FiniteRuntimeReader for OtherAdmission {
    fn simulation_intent(
        &self,
        command: &BrokerCommand,
    ) -> Result<SimulationIntent, onlyalpha_broker::Error> {
        SimulationIntent::new(
            command.clone(),
            "ETX-external".into(),
            "a".repeat(64),
            &json!(8),
        )
    }
    fn simulation_receipt(
        &self,
        _: &Fact,
    ) -> Result<Option<ApplicationReceipt>, onlyalpha_broker::Error> {
        Ok(None)
    }
    fn simulation_order(
        &self,
        _: &BrokerCommand,
    ) -> Result<Option<OrderView>, onlyalpha_broker::Error> {
        Ok(None)
    }
}

fn money(code: &str, precision: u8, amount: &str) -> Value {
    json!({"schema_version":1,"amount":amount,"currency":{
        "schema_version":1,"code":code,"precision":precision,"currency_type":"CRYPTO"
    }})
}

fn spot_input(sequence: u64, operation: &str, payload: Value) -> Value {
    let mut input = crate::support::input(sequence, operation, payload);
    input["payload"]
        .as_object_mut()
        .unwrap()
        .remove("collateral");
    input
}

fn order_fact(
    scope: &Scope,
    command: &BrokerCommand,
    sequence: u64,
    event: u64,
    kind: &str,
    mut payload: Value,
) -> Fact {
    payload["order"] = json!(command.order());
    Fact::decode(&json!({
        "scope":scope.record(),"session":"market","source_sequence":sequence,
        "update_id":format!("update-{sequence}"),"correlation":command.order(),
        "causation":if kind=="TRADE"{command.order()}else{command.id()},
        "ts_event":event,"ts_init":sequence,"kind":kind,"payload":payload,"quality":[]
    }))
    .unwrap()
}

fn spot_snapshot(terminal_first: bool, conflicting_fill: bool) -> (Value, Value, Value) {
    let usdt = money("USDT", 2, "100.00");
    let btc = money("BTC", 3, "0.000");
    let bnb = money("BNB", 3, "1.000");
    let mut config = crate::support::config();
    config["schema_version"] = json!(4);
    config["account_checkpoint_version"] = json!(5);
    config["currency"] = usdt["currency"].clone();
    config["initial_cash"] = json!("100.00");
    config["capitals"]["cluster"] = json!("100.00");
    config["instruments"][0]["quantity_precision"] = json!(3);
    config["spot_base_currencies"] = json!({"600000.XSHG":btc["currency"]});
    config["spot_balances"] = json!([usdt, btc, bnb]);
    let configuration = RunConfiguration::from_record(config.clone()).unwrap();
    let binding = RunBinding::for_callback(
        &configuration,
        &"a".repeat(64),
        &"b".repeat(64),
        &"c".repeat(64),
        &"d".repeat(64),
        &"e".repeat(64),
    )
    .unwrap();
    let mut session = Session::new(&configuration, &binding).unwrap();
    let scope = Scope::decode(&json!({
        "engine":config["engine"],"runtime":config["runtime"],"gateway":config["gateway"],
        "account":config["account"],"generation":config["generation"],"runtime_kind":"BACKTEST"
    }))
    .unwrap();
    let link = json!({"scope":scope.record(),"model":"controlled-spot"});
    let mut broker =
        MemoryBroker::new(scope.clone(), &link, &onlyalpha_broker::digest(&link), 16).unwrap();
    broker.set_connection(Connection::Ready);
    broker.set_health(true, true, true);

    let mut request = crate::support::fixture()["request"].clone();
    request["account_id"] = json!({"schema_version":1,"value":config["account"]});
    request["schema_version"] = json!(2);
    request["quantity"] = Value::Null;
    request["quote_budget"] = usdt.clone();
    request["base_quantity_precision"] = json!(3);
    request["order_type"] = json!("MARKET");
    request["price"] = Value::Null;
    let request = onlyalpha_domain::execution::OnlyOrderRequest::from_record(&request)
        .unwrap()
        .to_record();
    let order = crate::support::order(1);
    let admit = spot_input(
        1,
        "ADMIT",
        json!({
            "schema_version":1,"order":order,"request":request,"principal":usdt,
            "fee_budget":[{"maximum":money("BNB",3,"0.003"),"from_credit":false}],
            "market":{"schema_version":1,"verdict":"ACCEPT","source_ref":"market",
                "request_digest":fingerprint(&request)}
        }),
    );
    session
        .apply(&TradingInput::from_record(admit).unwrap())
        .unwrap();
    let snapshot = session.order("cluster", &order).unwrap();
    let command = BrokerCommand::decode(&json!({"schema_version":1,"scope":scope.record(),
        "operation":"SUBMIT","command_id":"submit","order":order,"client":snapshot["client_order_id"]["value"],
        "request":request})).unwrap();
    broker
        .dispatch(&session, &mut ControlledVenue, &command)
        .unwrap();
    let accepted = order_fact(
        &scope,
        &command,
        2,
        2,
        "ACCEPTED",
        json!({"venue":"venue-order"}),
    );
    let trade = |sequence, event, quantity, price, fee| {
        let stamp = |n| json!({"schema_version":1,"unix_nanos":n});
        let id = |name| json!({"schema_version":1,"value":name});
        let fill = json!({
            "schema_version":1,"order_id":id(order.clone()),"venue_order_id":id("venue-order".into()),
            "trade_id":id(format!("trade-{event}")),"venue_trade_id":id(format!("venue-trade-{event}")),
            "quantity":{"schema_version":1,"value":quantity,"precision":3},
            "price":{"schema_version":1,"value":price,"precision":2},"reference_price":null,
            "ts_event":stamp(event),"ts_init":stamp(sequence),"liquidity_side":"TAKER",
            "external_event_id":format!("fill-{event}"),"external_sequence":sequence,"metadata":{}
        });
        let mut payload = json!({"fill":fill});
        if let Some(fee) = fee {
            payload["spot_fees"] = json!([{"amount":money("BNB",3,fee),"from_credit":false}]);
        }
        order_fact(&scope, &command, sequence, event, "TRADE", payload)
    };
    let first = trade(3, 3, "0.200", "100.00", Some("0.001"));
    let late = trade(5, 4, "0.300", "120.00", None);
    let fee = order_fact(
        &scope,
        &command,
        6,
        4,
        "SPOT_FEE",
        json!({
            "venue":"venue-order","fill_identity":late.identity(),
            "spot_fees":[{"amount":money("BNB",3,"0.002"),"from_credit":false}]
        }),
    );
    let expired = order_fact(
        &scope,
        &command,
        4,
        4,
        "EXPIRED",
        json!({"venue":"venue-order","reason":"","filled":"0.5","filled_quote":"56"}),
    );
    let input = |sequence, op, payload, fact: &Fact| {
        let mut input = spot_input(sequence, op, payload);
        input["broker_record"] = fact.record();
        TradingInput::from_record(input).unwrap()
    };
    let apply =
        |session: &mut Session, broker: &MemoryBroker, sequence, op, payload, fact: &Fact| {
            session.apply_spot_venue(&input(sequence, op, payload, fact), broker)
        };
    broker.ingest(&[accepted.clone(), first.clone()]).unwrap();
    apply(
        &mut session,
        &broker,
        2,
        "ACCEPT",
        json!({"schema_version":1,"order":order,"venue_order":"venue-order"}),
        &accepted,
    )
    .unwrap();
    let fill_input = json!({"schema_version":1,"order":order});
    apply(&mut session, &broker, 3, "FILL", fill_input.clone(), &first).unwrap();
    broker.acknowledge(&session, accepted.identity()).unwrap();
    broker.acknowledge(&session, first.identity()).unwrap();
    broker.ingest(std::slice::from_ref(&expired)).unwrap();
    let terminal = input(
        7,
        "TERMINAL",
        json!({"schema_version":1,"order":order,"outcome":"EXPIRED"}),
        &expired,
    );
    if terminal_first {
        let error = session.apply_spot_venue(&terminal, &broker).err().unwrap();
        assert_eq!(error.0, "EXECUTION_SPOT_RECONCILING");
        assert_eq!(
            session.reconciling_venue_facts().collect::<Vec<_>>(),
            [expired.identity()]
        );
        assert_eq!(
            session.account_snapshot().unwrap()["asset_balances"]["USDT"]["frozen"],
            "80.00"
        );
        let (checkpoint, digest) = session.spot_replay_checkpoint(&broker).unwrap();
        let mut altered = checkpoint.clone();
        altered["steps"][0]["journal_head"] = json!("0".repeat(64));
        assert!(
            Session::restore_spot_prefix(
                &configuration,
                &binding,
                &link,
                &onlyalpha_broker::digest(&link),
                16,
                &altered,
                &fingerprint(&altered),
            )
            .is_err()
        );
        (session, broker) = Session::restore_spot_prefix(
            &configuration,
            &binding,
            &link,
            &onlyalpha_broker::digest(&link),
            16,
            &checkpoint,
            &digest,
        )
        .unwrap();
        assert_eq!(
            session.reconciling_venue_facts().collect::<Vec<_>>(),
            [expired.identity()]
        );
        assert_eq!(
            session.account_snapshot().unwrap()["asset_balances"]["USDT"]["frozen"],
            "80.00"
        );
    }
    broker.ingest(&[late.clone(), first.clone()]).unwrap();
    if terminal_first {
        let error = apply(&mut session, &broker, 6, "FILL", fill_input.clone(), &late)
            .err()
            .unwrap();
        assert_eq!(error.0, "EXECUTION_SPOT_RECONCILING");
        assert_eq!(
            session.account_snapshot().unwrap()["asset_balances"]["USDT"]["frozen"],
            "80.00"
        );
    }
    broker.ingest(std::slice::from_ref(&fee)).unwrap();
    apply(&mut session, &broker, 6, "FILL", fill_input, &late).unwrap();
    let terminal_event = session.apply_spot_venue(&terminal, &broker).unwrap();
    assert!(Arc::ptr_eq(
        &terminal_event,
        &session.apply_spot_venue(&terminal, &broker).unwrap()
    ));
    assert_eq!(session.reconciling_venue_facts().count(), 0);
    let snapshot = session.account_snapshot().unwrap();
    assert_eq!(snapshot["asset_balances"]["USDT"]["available"], "44.00");
    assert_eq!(snapshot["asset_balances"]["USDT"]["frozen"], "0.00");
    assert_eq!(snapshot["asset_balances"]["BTC"]["available"], "0.500");
    assert_eq!(snapshot["asset_balances"]["BNB"]["available"], "0.997");
    assert_eq!(snapshot["fees_by_asset"]["BNB"], "0.003");
    let orders = session.order("cluster", &order).unwrap();
    assert_eq!(orders["status"], "EXPIRED");
    for fact in [&expired, &late, &fee] {
        broker.acknowledge(&session, fact.identity()).unwrap();
    }
    assert!(broker.pending().is_empty());
    if conflicting_fill {
        let conflict = trade(8, 8, "0.100", "100.00", Some("0.001"));
        broker.ingest(std::slice::from_ref(&conflict)).unwrap();
        let error = apply(
            &mut session,
            &broker,
            8,
            "FILL",
            json!({"schema_version":1,"order":order}),
            &conflict,
        )
        .err()
        .unwrap();
        assert_eq!(error.0, "EXECUTION_SPOT_RECONCILING");
        assert_eq!(session.account_snapshot().unwrap(), snapshot);
        assert_eq!(session.order("cluster", &order).unwrap(), orders);
        assert_eq!(
            session.reconciling_venue_facts().collect::<Vec<_>>(),
            [conflict.identity()]
        );
        assert_eq!(
            session.finish().err().unwrap().0,
            "MEMORY_VENUE_RECONCILIATION_REQUIRED"
        );
        return (snapshot, orders, Value::Null);
    }
    for sequence in 1..=session.sequence() {
        session.acknowledge(sequence).unwrap();
    }
    if terminal_first {
        let (checkpoint, digest) = session.spot_replay_checkpoint(&broker).unwrap();
        (session, broker) = Session::restore_spot_prefix(
            &configuration,
            &binding,
            &link,
            &onlyalpha_broker::digest(&link),
            16,
            &checkpoint,
            &digest,
        )
        .unwrap();
        assert!(broker.pending().is_empty());
        broker.set_connection(Connection::Ready);
        broker.set_health(true, true, true);
        let mut outside = command.record();
        outside["command_id"] = json!("external-command");
        outside["order"] = json!("external-order");
        outside["client"] = json!("external-client");
        outside["request"]["request_id"]["value"] = json!("external-request");
        let outside = BrokerCommand::decode(&outside).unwrap();
        broker
            .dispatch(&OtherAdmission, &mut ControlledVenue, &outside)
            .unwrap();
        assert!(broker.pending().is_empty());
        assert!(session.spot_replay_checkpoint(&broker).is_err());
    }
    let completed = session.finish().unwrap();
    let result = completed.economic_result();
    assert_eq!(result["run"]["status"], "COMPLETED");
    assert_eq!(result["reconciliation"]["status"], "MATCHED");
    assert_eq!(
        result["reconciliation"]["totals"]["assets"],
        snapshot["asset_balances"]
    );
    assert_eq!(
        result["reconciliation"]["totals"]["fees_by_asset"],
        snapshot["fees_by_asset"]
    );
    assert_eq!(result["trades"].as_array().unwrap().len(), 2);
    (snapshot, orders, result.clone())
}

#[test]
fn spot_terminal_before_the_last_trade_keeps_and_then_releases_only_the_remainder() {
    assert_eq!(spot_snapshot(true, false), spot_snapshot(false, false));
}

#[test]
fn a_spot_trade_after_proven_closure_preserves_the_applied_balances() {
    spot_snapshot(true, true);
}
