//! 配置 4 的受控多币种现货会话。场所只提供原件，费用、入账与终结均经真实组件。
use super::*;
use crate::support;
use onlyalpha_broker::{
    BrokerCommand, Capabilities, Connection, DispatchResult, Fact, FiniteRuntimeReader,
    MemoryBroker, TradingPort,
};
use onlyalpha_domain::execution::OnlyOrderRequest;

struct Venue;

impl TradingPort for Venue {
    fn capabilities(&self) -> Capabilities {
        Capabilities::new(&["SUBMIT_ORDER", "MARKET_ORDER"]).unwrap()
    }

    fn dispatch(&mut self, _: &BrokerCommand) -> Result<DispatchResult, onlyalpha_broker::Error> {
        Ok(DispatchResult::Received)
    }
}

fn money(code: &str, precision: u8, amount: &str) -> Value {
    json!({"schema_version":1,"amount":amount,"currency":{
        "schema_version":1,"code":code,"precision":precision,"currency_type":"CRYPTO"}})
}

fn input(at: u64, fact: &Fact) -> TradingInput {
    let raw = fact.record();
    let mut payload = json!({"schema_version":1,"order":raw["payload"]["order"]});
    let op = match raw["kind"].as_str().unwrap() {
        "ACCEPTED" => {
            payload["venue_order"] = raw["payload"]["venue"].clone();
            "ACCEPT"
        }
        "TRADE" => "FILL",
        kind @ ("FILLED" | "EXPIRED") => {
            payload["outcome"] = json!(kind);
            "TERMINAL"
        }
        kind => panic!("非本场景原件 {kind}"),
    };
    let mut record = support::input(at, op, Value::Null);
    record["payload"] = payload;
    record["broker_record"] = raw;
    TradingInput::from_record(record).unwrap()
}

fn repeated_report(original: &Fact, seen: u64) -> Value {
    let mut raw = original.record();
    raw["source_sequence"] = json!(seen);
    raw["update_id"] = json!(format!("other-{seen}"));
    raw["ts_init"] = json!(seen);
    if raw["kind"] == "TRADE" {
        raw["payload"]["fill"]["ts_init"]["unix_nanos"] = json!(seen);
        raw["payload"]["fill"]["external_sequence"] = json!(seen);
    }
    raw
}

struct Case {
    session: Session,
    broker: MemoryBroker,
    link: Value,
    first: Fact,
    late: Fact,
    total: Fact,
}

impl Case {
    // 模拟时钟以纳秒计。第 3 纳秒入账 3 BTC，第 4 纳秒收到累计 10 BTC，
    // 其余 7 BTC 在第 4 纳秒成交，场所原件到第 5 纳秒才可见。
    fn partial() -> Self {
        let quote = money("USDT", 2, "100.00");
        let base = money("BTC", 3, "0.000");
        let mut config = support::config();
        config["schema_version"] = json!(4);
        config["account_checkpoint_version"] = json!(5);
        config["currency"] = quote["currency"].clone();
        config["initial_cash"] = json!("100.00");
        config["capitals"]["cluster"] = json!("100.00");
        config["instruments"][0]["quantity_precision"] = json!(3);
        config["spot_base_currencies"] = json!({"600000.XSHG":base["currency"]});
        config["spot_balances"] = json!([quote, base, money("BNB", 3, "1.000")]);
        let scope = Scope::decode(&json!({
            "engine":config["engine"],"runtime":config["runtime"],"gateway":config["gateway"],
            "account":config["account"],"generation":config["generation"],"runtime_kind":"BACKTEST"
        }))
        .unwrap();
        let configuration = RunConfiguration::from_record(config).unwrap();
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
        let link = json!({"scope":scope.record(),"model":"controlled-spot-cumulative"});
        let mut broker =
            MemoryBroker::new(scope.clone(), &link, &onlyalpha_broker::digest(&link), 16).unwrap();
        broker.set_connection(Connection::Ready);
        broker.set_health(true, true, true);

        let id = |s: &str| json!({"schema_version":1,"value":s});
        let order = support::order(1);
        let mut request = support::fixture()["request"].clone();
        request["account_id"] = id("account");
        request["schema_version"] = json!(2);
        request["quantity"] = Value::Null;
        request["quote_budget"] = quote.clone();
        request["base_quantity_precision"] = json!(3);
        request["order_type"] = json!("MARKET");
        request["price"] = Value::Null;
        let request = OnlyOrderRequest::from_record(&request).unwrap().to_record();
        let mut admit = support::input(1, "ADMIT", Value::Null);
        admit["payload"] = json!({"schema_version":1,"order":order,"request":request,"principal":quote,
            "fee_budget":[{"maximum":money("BNB",3,"0.003"),"from_credit":false}],
            "market":{"schema_version":1,"verdict":"ACCEPT","source_ref":"market",
            "request_digest":fingerprint(&request)}});
        session
            .apply(&TradingInput::from_record(admit).unwrap())
            .unwrap();
        let snapshot = session.order("cluster", &order).unwrap();
        let command = BrokerCommand::decode(&json!({"schema_version":1,"scope":scope.record(),
            "operation":"SUBMIT","command_id":"submit","order":order,
            "client":snapshot["client_order_id"]["value"],"request":request}))
        .unwrap();
        broker.dispatch(&session, &mut Venue, &command).unwrap();

        let fact = |event: u64, seen: u64, kind: &str, mut payload: Value| {
            payload["order"] = json!(order);
            Fact::decode(&json!({
                "scope":scope.record(),"session":"market","source_sequence":seen,
                "update_id":format!("update-{seen}"),"correlation":order,
                "causation":if kind=="TRADE"{command.order()}else{command.id()},
                "ts_event":event,"ts_init":seen,"kind":kind,"payload":payload,"quality":[]
            }))
            .unwrap()
        };
        let trade = |event: u64, seen: u64, quantity: &str, fee: &str| {
            let stamp = |n: u64| json!({"schema_version":1,"unix_nanos":n});
            fact(
                event,
                seen,
                "TRADE",
                json!({
                    "spot_fees":[{"amount":money("BNB",3,fee),"from_credit":false}],
                    "fill":{"schema_version":1,"order_id":id(&order),"venue_order_id":id("venue"),
                        "trade_id":id(&format!("trade-{event}")),"venue_trade_id":id(&format!("venue-{event}")),
                        "quantity":{"schema_version":1,"value":quantity,"precision":3},
                        "price":{"schema_version":1,"value":"10.00","precision":2},"reference_price":null,
                        "ts_event":stamp(event),"ts_init":stamp(seen),"liquidity_side":"TAKER",
                        "external_event_id":format!("fill-{event}"),"external_sequence":seen,"metadata":{}}
                }),
            )
        };
        let accepted = fact(2, 2, "ACCEPTED", json!({"venue":"venue"}));
        let first = trade(3, 3, "3.000", "0.001");
        let late = trade(4, 5, "7.000", "0.002");
        let total = fact(
            4,
            4,
            "FILLED",
            json!({
                "venue":"venue","reason":"","filled":"10","filled_quote":"100"
            }),
        );
        for (at, original) in [(2, &accepted), (3, &first)] {
            broker.ingest(std::slice::from_ref(original)).unwrap();
            session
                .apply_spot_venue(&input(at, original), &broker)
                .unwrap();
            broker.acknowledge(&session, original.identity()).unwrap();
        }
        broker.ingest(std::slice::from_ref(&total)).unwrap();
        Self {
            session,
            broker,
            link,
            first,
            late,
            total,
        }
    }

    fn restore(&mut self) {
        let (checkpoint, digest) = self.session.spot_replay_checkpoint(&self.broker).unwrap();
        (self.session, self.broker) = Session::restore_spot_prefix(
            self.session.configuration(),
            self.session.binding(),
            &self.link,
            &onlyalpha_broker::digest(&self.link),
            16,
            &checkpoint,
            &digest,
        )
        .unwrap();
    }

    fn assert_pending(&mut self) {
        let before = self.session.state().unwrap();
        // 待核与最终应用使用同一份终态输入，独立于迟到成交的输入编号。
        assert_eq!(
            self.session
                .apply_spot_venue(&input(6, &self.total), &self.broker)
                .unwrap_err()
                .0,
            "EXECUTION_SPOT_RECONCILING"
        );
        assert_eq!(self.session.state().unwrap(), before);
        assert_eq!(self.session.sequence(), 3);
        assert_eq!(
            self.session.reconciling_venue_facts().collect::<Vec<_>>(),
            [self.total.identity()]
        );
        assert_eq!(
            self.broker
                .acknowledge(&self.session, self.total.identity())
                .unwrap_err()
                .to_string(),
            "BROKER_APPLICATION_NOT_READY"
        );
        let account = self.session.account_snapshot().unwrap();
        assert_eq!(account["asset_balances"]["BTC"]["available"], "3.000");
        assert_eq!(account["asset_balances"]["USDT"]["frozen"], "70.00");
        assert_eq!(account["asset_balances"]["BNB"]["frozen"], "0.002");
        assert_eq!(account["fees_by_asset"]["BNB"], "0.001");
    }

    fn settle(&mut self) {
        self.session
            .apply_spot_venue(&input(5, &self.late), &self.broker)
            .unwrap();
        self.broker
            .acknowledge(&self.session, self.late.identity())
            .unwrap();
        let account = self.session.account_snapshot().unwrap();
        assert_eq!(account["asset_balances"]["BTC"]["available"], "10.000");
        assert_eq!(account["asset_balances"]["USDT"]["available"], "0.00");
        assert_eq!(account["asset_balances"]["USDT"]["frozen"], "0.00");
        assert_eq!(account["asset_balances"]["BNB"]["available"], "0.997");
        assert_eq!(account["asset_balances"]["BNB"]["frozen"], "0.000");
        assert_eq!(account["fees_by_asset"]["BNB"], "0.003");
        let order = self.session.order("cluster", &support::order(1)).unwrap();
        assert_eq!(order["status"], "FILLED");
        assert_eq!(order["filled_quantity"]["value"], "10.000");
        assert_eq!(order["fill_count"], 2);
        self.session
            .apply_spot_venue(&input(6, &self.total), &self.broker)
            .unwrap();
        self.broker
            .acknowledge(&self.session, self.total.identity())
            .unwrap();
        assert_eq!(self.session.account_snapshot().unwrap(), account);
        assert_eq!(
            self.session.order("cluster", &support::order(1)).unwrap(),
            order
        );
        assert_eq!(self.session.reconciling_venue_facts().count(), 0);
        assert!(self.broker.pending().is_empty());
        assert_eq!(self.session.sequence(), 5);
    }

    fn complete() -> Self {
        let mut case = Self::partial();
        case.broker
            .ingest(std::slice::from_ref(&case.late))
            .unwrap();
        case.settle();
        case
    }

    fn finish(mut self) {
        for sequence in 1..=self.session.sequence() {
            self.session.acknowledge(sequence).unwrap();
        }
        let completed = self.session.finish().unwrap();
        let result = completed.economic_result();
        assert_eq!(result["reconciliation"]["status"], "MATCHED");
        assert_eq!(result["trades"].as_array().unwrap().len(), 2);
        assert_eq!(
            result["reconciliation"]["totals"]["fees_by_asset"]["BNB"],
            "0.003"
        );
    }
}

#[test]
fn cumulative_ten_waits_for_the_original_seven_and_its_application() {
    let mut case = Case::partial();
    assert_eq!(
        case.broker
            .original()
            .terminal_closure(case.total.identity())
            .unwrap_err()
            .to_string(),
        "BROKER_TERMINAL_PREFIX_UNPROVEN"
    );
    case.assert_pending();
    case.restore();
    assert_eq!(
        case.session.reconciling_venue_facts().collect::<Vec<_>>(),
        [case.total.identity()]
    );
    case.broker
        .ingest(std::slice::from_ref(&case.late))
        .unwrap();
    let closure = case
        .broker
        .original()
        .terminal_closure(case.total.identity())
        .unwrap();
    assert_eq!(closure.trades().len(), 2);
    for trade in [&case.first, &case.late] {
        assert_eq!(
            closure.trades()[trade.identity()],
            onlyalpha_broker::digest(&trade.record())
        );
    }
    // 场所已收到原件，经济所有者此时仍只入账了 3。
    case.assert_pending();
    case.settle();
    case.restore();
    case.finish();
}

#[test]
fn a_trade_for_an_undispatched_order_cannot_explain_a_cumulative_gap() {
    let mut case = Case::partial();
    let mut raw = case.late.record();
    let other = support::order(2);
    raw["correlation"] = json!(other);
    raw["causation"] = json!(other);
    raw["payload"]["order"] = json!(other);
    raw["payload"]["fill"]["order_id"]["value"] = json!(other);
    raw["payload"]["fill"]["venue_order_id"]["value"] = json!("other-venue");
    let wrong = Fact::decode(&raw).unwrap();
    case.broker.ingest(std::slice::from_ref(&wrong)).unwrap();
    assert_eq!(
        case.session
            .apply_spot_venue(&input(5, &wrong), &case.broker)
            .unwrap_err()
            .0,
        "BROKER_ORIGINAL_DISPATCH_MISSING"
    );
    assert_eq!(
        case.broker
            .original()
            .terminal_closure(case.total.identity())
            .unwrap_err()
            .to_string(),
        "BROKER_TERMINAL_PREFIX_UNPROVEN"
    );
    case.assert_pending();
    assert_eq!(case.broker.pending(), &[case.total, wrong]);
    assert_eq!(
        case.session.finish().err().unwrap().0,
        "MEMORY_VENUE_RECONCILIATION_REQUIRED"
    );
}

#[test]
fn repeated_cumulative_reports_and_trade_aliases_leave_receipts_and_fees_unchanged() {
    let mut case = Case::complete();
    case.restore();
    let state = case.session.state().unwrap();
    for (at, original) in [(3, &case.first), (5, &case.late), (6, &case.total)] {
        let receipt = case.session.simulation_receipt(original).unwrap().unwrap();
        let original_input = input(at, original);
        let prior = case
            .session
            .apply_spot_venue(&original_input, &case.broker)
            .unwrap();
        let alias = Fact::decode(&repeated_report(original, at + 10)).unwrap();
        assert_ne!(original.record(), alias.record());
        assert_eq!(alias.identity(), original.identity());
        assert_eq!(alias.fingerprint(), original.fingerprint());
        for report in [original, &alias] {
            case.broker.ingest(std::slice::from_ref(report)).unwrap();
            assert!(case.broker.pending().is_empty());
            let observed = case.broker.original().observed(report.identity()).unwrap();
            assert_eq!(observed.fact(), original);
            assert_eq!(
                case.session
                    .simulation_receipt(observed.fact())
                    .unwrap()
                    .as_ref(),
                Some(&receipt)
            );
            let retry = case
                .session
                .apply_spot_venue(&original_input, &case.broker)
                .unwrap();
            assert!(Arc::ptr_eq(&prior, &retry));
        }
        assert_eq!(
            case.session
                .apply_spot_venue(&input(at + 10, &alias), &case.broker)
                .unwrap_err()
                .0,
            "MEMORY_ORIGINAL_VENUE_MISMATCH"
        );
        assert_eq!(case.session.state().unwrap(), state);
    }
    case.restore();
    assert_eq!(case.session.state().unwrap(), state);
    assert!(case.broker.pending().is_empty());
    case.finish();
}

#[test]
fn equal_cumulative_totals_with_conflicting_terminal_identities_require_reconciliation() {
    let mut case = Case::complete();
    let state = case.session.state().unwrap();
    let receipt = case
        .session
        .simulation_receipt(&case.total)
        .unwrap()
        .unwrap();
    let mut raw = repeated_report(&case.total, 7);
    raw["kind"] = json!("EXPIRED");
    let expired = Fact::decode(&raw).unwrap();
    assert_eq!(raw["payload"], case.total.record()["payload"]);
    assert_ne!(expired.identity(), case.total.identity());
    case.broker.ingest(std::slice::from_ref(&expired)).unwrap();
    // 两个终态各有原件，即使累计都是 10 BTC、100 USDT，也不能据此判为重报。
    for fact in [&case.total, &expired] {
        assert_eq!(
            case.broker
                .original()
                .terminal_closure(fact.identity())
                .unwrap_err()
                .to_string(),
            "BROKER_TERMINAL_PREFIX_MISMATCH"
        );
    }
    assert_eq!(
        case.session
            .apply_spot_venue(&input(7, &expired), &case.broker)
            .unwrap_err()
            .0,
        "EXECUTION_SPOT_RECONCILING"
    );
    assert_eq!(
        case.broker
            .acknowledge(&case.session, expired.identity())
            .unwrap_err()
            .to_string(),
        "BROKER_APPLICATION_NOT_READY"
    );
    assert_eq!(case.session.state().unwrap(), state);
    case.restore();
    assert_eq!(case.session.sequence(), 5);
    assert_eq!(case.session.state().unwrap(), state);
    assert_eq!(
        case.session.simulation_receipt(&case.total).unwrap(),
        Some(receipt)
    );
    assert_eq!(
        case.session.reconciling_venue_facts().collect::<Vec<_>>(),
        [expired.identity()]
    );
    assert_eq!(case.broker.pending(), &[expired]);
    assert_eq!(
        case.session.finish().err().unwrap().0,
        "MEMORY_VENUE_RECONCILIATION_REQUIRED"
    );
}

#[test]
fn regressing_totals_and_changed_trade_contents_retain_original_conflicts() {
    for change in ["total", "price", "fee"] {
        let mut case = Case::complete();
        let state = case.session.state().unwrap();
        let original = if change == "total" {
            &case.total
        } else {
            &case.late
        };
        let mut raw = repeated_report(original, 7);
        match change {
            "total" => {
                raw["payload"]["filled"] = json!("9");
                raw["payload"]["filled_quote"] = json!("90");
            }
            "price" => raw["payload"]["fill"]["price"]["value"] = json!("9.00"),
            "fee" => raw["payload"]["spot_fees"][0]["amount"]["amount"] = json!("0.001"),
            _ => unreachable!(),
        }
        let conflict = Fact::decode(&raw).unwrap();
        assert_eq!(conflict.identity(), original.identity());
        assert_ne!(conflict.fingerprint(), original.fingerprint());
        assert_eq!(
            case.broker
                .ingest(std::slice::from_ref(&conflict))
                .unwrap_err()
                .to_string(),
            "BROKER_FACT_CONFLICT"
        );
        let broker = case.broker.original();
        assert!(broker.has_order_conflict(&support::order(1)));
        assert_eq!(
            broker.conflict_records().next().unwrap().record()["event"]["attempt"]["facts"][0],
            raw
        );
        assert_eq!(
            case.session
                .apply_spot_venue(&input(7, &conflict), &case.broker)
                .unwrap_err()
                .0,
            "EXECUTION_SPOT_RECONCILING"
        );
        assert_eq!(
            case.session.reconciling_venue_facts().collect::<Vec<_>>(),
            [original.identity()]
        );
        assert_eq!(case.session.state().unwrap(), state);
        case.restore();
        assert_eq!(
            case.session.reconciling_venue_facts().collect::<Vec<_>>(),
            [conflict.identity()]
        );
        assert!(
            case.broker
                .original()
                .has_order_conflict(&support::order(1))
        );
        assert_eq!(case.session.state().unwrap(), state);
        assert_eq!(
            case.session.finish().err().unwrap().0,
            "MEMORY_VENUE_RECONCILIATION_REQUIRED"
        );
    }
}
