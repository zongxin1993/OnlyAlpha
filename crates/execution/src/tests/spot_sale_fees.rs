use super::*;
use crate::support;

fn asset(currency: &Value, amount: &str) -> Value {
    json!({"schema_version":1,"currency":currency,"amount":amount})
}

fn configuration() -> (Value, Value) {
    let base = json!({"schema_version":1,"code":"BTC","precision":3,"currency_type":"CRYPTO"});
    let mut config = support::config();
    config["schema_version"] = json!(4);
    config["account_checkpoint_version"] = json!(5);
    config["instruments"][0]["quantity_precision"] = json!(3);
    config["spot_base_currencies"] = json!({"600000.XSHG":base});
    config["spot_balances"] = json!([asset(&config["currency"], "1000.00"), asset(&base, "0.000")]);
    (config, base)
}

fn admission(
    sequence: u64,
    side: &str,
    quantity: &str,
    principal: Value,
    fee_budget: Value,
) -> Value {
    let mut input = support::open(sequence, side);
    let mut request = input["payload"]["request"].clone();
    request["account_id"] = json!({"schema_version":1,"value":input["account"]});
    request["quantity"]["value"] = json!(quantity);
    request["quantity"]["precision"] = json!(3);
    let request = OnlyOrderRequest::from_record(&request).unwrap().to_record();
    input["payload"] = json!({"schema_version":1,"order":input["payload"]["order"],"request":request,
        "principal":principal,"fee_budget":fee_budget,
        "market":{"schema_version":1,"verdict":"ACCEPT","source_ref":format!("market-{sequence}"),
            "request_digest":hash(&request)}});
    input
}

fn observed(input: &mut Value, order_ordinal: u64, kind: &str, payload: Value) {
    let time = input["time"].clone();
    let order = support::order(order_ordinal);
    input["broker_record"] = json!({
        "scope":{"engine":input["engine"],"runtime":input["runtime"],"account":input["account"],
            "gateway":input["gateway"],"generation":input["generation"],"runtime_kind":input["runtime_kind"]},
        "session":"market","source_sequence":time,"update_id":format!("update-{time}"),
        "correlation":order,"causation":order,"ts_event":time,"ts_init":time,
        "kind":kind,"payload":payload,"quality":[]
    });
}

fn accepted_fill(
    owner: &mut Components,
    sequence: u64,
    ordinal: u64,
    qty: &str,
    price: &str,
    fees: &Value,
) -> Value {
    let order = support::order(ordinal);
    let venue = format!("venue-{ordinal}");
    let mut accepted = support::input(
        sequence,
        "ACCEPT",
        json!({"schema_version":1,"order":order,"venue_order":venue}),
    );
    observed(
        &mut accepted,
        ordinal,
        "ACCEPTED",
        json!({"order":order,"venue":venue}),
    );
    owner
        .spot_operation(&accepted, &json!({"kind":"SPOT_ACCEPT"}))
        .unwrap();

    let at = sequence + 1;
    let id_record = |id: String| json!({"schema_version":1,"value":id});
    let ts = json!({"schema_version":1,"unix_nanos":at});
    let fill = json!({"schema_version":1,"order_id":id_record(order.clone()),
        "venue_order_id":id_record(venue),"trade_id":id_record(format!("trade-{at}")),
        "venue_trade_id":id_record(format!("venue-trade-{at}")),
        "quantity":{"schema_version":1,"value":qty,"precision":3},
        "price":{"schema_version":1,"value":price,"precision":2},"reference_price":null,
        "ts_event":ts,"ts_init":ts,"liquidity_side":"TAKER","external_event_id":format!("fill-{at}"),
        "external_sequence":at,"metadata":{}});
    let mut input = support::input(at, "FILL", Value::Null);
    input["payload"] = json!({"schema_version":1,"order":order});
    observed(
        &mut input,
        ordinal,
        "TRADE",
        json!({"order":order,"fill":fill,"spot_fees":fees}),
    );
    input
}

fn execute(
    owner: &mut Components,
    sequence: u64,
    ordinal: u64,
    qty: &str,
    price: &str,
    fees: Value,
) {
    let input = accepted_fill(owner, sequence, ordinal, qty, price, &fees);
    owner
        .spot_operation(&input, &json!({"kind":"SPOT_FILL","fees":fees}))
        .unwrap();
}

#[test]
fn full_spot_sale_consumes_only_gross_risk_quantity_and_releases_unused_base_fee() {
    let (config, base) = configuration();
    let mut owner = Components::new(config.clone()).unwrap();
    let buy = admission(
        1,
        "BUY",
        "1.000",
        asset(&config["currency"], "10.00"),
        json!([]),
    );
    owner.spot_operation(&buy, &Value::Null).unwrap();
    execute(&mut owner, 2, 1, "1.000", "10.00", json!([]));
    let sell = admission(
        4,
        "SELL",
        "0.800",
        asset(&base, "0.800"),
        json!([{"maximum":asset(&base,"0.100"),"from_credit":false}]),
    );
    owner.spot_operation(&sell, &Value::Null).unwrap();
    assert_eq!(
        owner.account.snapshot()["asset_balances"]["BTC"]["frozen"],
        "0.900"
    );
    execute(
        &mut owner,
        5,
        2,
        "0.800",
        "12.00",
        json!([{"amount":asset(&base,"0.050"),"from_credit":false}]),
    );
    let state = owner.account.snapshot();
    assert_eq!(state["asset_balances"]["BTC"]["available"], "0.150");
    assert_eq!(state["asset_balances"]["BTC"]["frozen"], "0.000");
    assert_eq!(state["asset_balances"]["CNY"]["available"], "999.60");
    assert_eq!(state["fees_by_asset"]["BTC"], "0.050");
    assert_eq!(owner.risk.snapshot("cluster").unwrap()["active_count"], 0);
    let position = owner.position.cluster("cluster", "600000.XSHG").unwrap();
    assert_eq!(position["available"], "0.15");
}

#[test]
fn base_fee_reduces_spot_inventory_and_the_strategy_can_sell_only_the_net_credit() {
    let (config, base) = configuration();
    let quote = &config["currency"];
    let mut owner = Components::new(config.clone()).unwrap();
    let buy = admission(
        1,
        "BUY",
        "1.000",
        asset(quote, "10.00"),
        json!([
            {"maximum":asset(&base,"0.020"),"from_credit":true},
            {"maximum":asset(quote,"0.10"),"from_credit":false}
        ]),
    );
    owner.spot_operation(&buy, &Value::Null).unwrap();
    let held = owner.account.snapshot();
    assert_eq!(held["asset_balances"]["BTC"]["frozen"], "0.000");
    assert_eq!(held["asset_balances"]["CNY"]["frozen"], "10.10");

    execute(
        &mut owner,
        2,
        1,
        "1.000",
        "10.00",
        json!([
            {"amount":asset(&base,"0.010"),"from_credit":true},
            {"amount":asset(quote,"0.05"),"from_credit":false}
        ]),
    );
    let bought = owner.account.snapshot();
    assert_eq!(bought["asset_balances"]["BTC"]["available"], "0.990");
    assert_eq!(bought["asset_balances"]["CNY"]["available"], "989.95");
    assert_eq!(bought["asset_balances"]["CNY"]["frozen"], "0.00");
    assert_eq!(bought["fees_by_asset"], json!({"BTC":"0.010","CNY":"0.05"}));
    let position = owner.position.cluster("cluster", "600000.XSHG").unwrap();
    assert_eq!(position["available"], "0.99");
    let opened = owner.order.get("cluster", &support::order(1)).unwrap();
    assert_eq!(opened.to_record()["filled_quantity"]["value"], "1.000");

    let before = owner.state_data();
    let excess = admission(4, "SELL", "0.991", asset(&base, "0.991"), json!([]));
    assert_eq!(
        owner.spot_operation(&excess, &Value::Null).unwrap_err().0,
        "EXECUTION_RISK_DENIED"
    );
    assert_eq!(owner.state_data(), before);
    let sale = admission(
        4,
        "SELL",
        "0.990",
        asset(&base, "0.990"),
        json!([{"maximum":asset(quote,"0.04"),"from_credit":true}]),
    );
    owner.spot_operation(&sale, &Value::Null).unwrap();
    execute(
        &mut owner,
        5,
        2,
        "0.990",
        "12.00",
        json!([{"amount":asset(quote,"0.03"),"from_credit":true}]),
    );
    let sold = owner.account.snapshot();
    assert_eq!(sold["asset_balances"]["BTC"]["available"], "0.000");
    assert_eq!(sold["asset_balances"]["BTC"]["frozen"], "0.000");
    assert_eq!(sold["asset_balances"]["CNY"]["available"], "1001.80");
    assert_eq!(sold["fees_by_asset"], json!({"BTC":"0.010","CNY":"0.08"}));
    let ledger = &owner.ledger.state()["ledgers"]["cluster"];
    assert_eq!(ledger["snapshot"]["cash"], "1001.80");
    let fee_entries = ledger["fee_entries"].as_array().unwrap();
    assert_eq!(fee_entries.len(), 2);
    let buy_fees = fee_entries[0]["asset_fees"].as_array().unwrap();
    assert_eq!(buy_fees.len(), 2);
    assert!(
        buy_fees
            .iter()
            .any(|fee| fee["amount"] == asset(&base, "0.010"))
    );
    assert!(
        buy_fees
            .iter()
            .any(|fee| fee["amount"] == asset(quote, "0.05"))
    );
    assert_eq!(
        fee_entries[1]["asset_fees"][0]["amount"],
        asset(quote, "0.03")
    );
}

#[test]
fn spot_market_buy_risk_uses_the_full_reserved_quote_principal() {
    let (config, _) = configuration();
    let mut owner = Components::new(config.clone()).unwrap();
    let mut input = admission(
        1,
        "BUY",
        "1.000",
        asset(&config["currency"], "12.00"),
        json!([]),
    );
    input["payload"]["request"]["order_type"] = json!("MARKET");
    input["payload"]["request"]["price"] = Value::Null;
    input["payload"]["market"]["request_digest"] = json!(hash(&input["payload"]["request"]));
    input["payload"]["market"]["reference_price"] =
        json!({"schema_version":1,"value":"10.00","precision":2});
    owner.spot_operation(&input, &Value::Null).unwrap();
    assert_eq!(
        owner.risk.snapshot("cluster").unwrap()["reserved_notional"],
        "12.00"
    );
}

#[test]
fn spot_buy_fill_above_limit_is_refused_before_mutating_any_owner() {
    let (config, _) = configuration();
    let mut owner = Components::new(config.clone()).unwrap();
    let input = admission(
        1,
        "BUY",
        "1.000",
        asset(&config["currency"], "12.00"),
        json!([]),
    );
    owner.spot_operation(&input, &Value::Null).unwrap();
    let fill = accepted_fill(&mut owner, 2, 1, "1.000", "11.00", &json!([]));
    let before = owner.state_data();
    assert_eq!(
        owner
            .spot_operation(&fill, &json!({"kind":"SPOT_FILL","fees":[]}))
            .unwrap_err()
            .0,
        "EXECUTION_LIMIT_OR_POSITIVE"
    );
    assert_eq!(owner.state_data(), before);
}

#[test]
fn spot_binding_requires_the_exact_base_currency_even_when_balance_is_zero() {
    let (mut config, _) = configuration();
    assert!(Components::new(config.clone()).is_ok());
    let mut wrong_precision = config.clone();
    wrong_precision["spot_balances"][1]["currency"]["precision"] = json!(4);
    assert_eq!(
        Components::new(wrong_precision).err().unwrap().0,
        "EXECUTION_SPOT_BASE_BALANCE"
    );
    config["spot_balances"].as_array_mut().unwrap().pop();
    assert_eq!(
        Components::new(config).err().unwrap().0,
        "EXECUTION_SPOT_BASE_BALANCE"
    );
}

#[test]
fn confirmed_filled_after_exact_quote_spend_records_original_without_releasing_again() {
    let (config, _) = configuration();
    let mut owner = Components::new(config.clone()).unwrap();
    let principal = asset(&config["currency"], "10.00");
    let mut admit = admission(1, "BUY", "1.000", principal.clone(), json!([]));
    let request = &mut admit["payload"]["request"];
    request["schema_version"] = json!(2);
    request["quantity"] = Value::Null;
    request["base_quantity_precision"] = json!(3);
    request["quote_budget"] = principal;
    request["order_type"] = json!("MARKET");
    request["price"] = Value::Null;
    *request = OnlyOrderRequest::from_record(request).unwrap().to_record();
    let digest = hash(request);
    admit["payload"]["market"]["request_digest"] = json!(digest);
    owner.spot_operation(&admit, &Value::Null).unwrap();
    let filled = accepted_fill(&mut owner, 2, 1, "1.000", "10.00", &json!([]));
    owner
        .spot_operation(&filled, &json!({"kind":"SPOT_FILL","fees":[]}))
        .unwrap();
    let order = support::order(1);
    let mut terminal = support::input(4, "TERMINAL", Value::Null);
    terminal["payload"] = json!({"schema_version":1,"order":order,"outcome":"FILLED"});
    observed(
        &mut terminal,
        1,
        "FILLED",
        json!({"order":order,"venue":"venue-1","reason":"",
        "filled":"1","filled_quote":"10"}),
    );
    let raw = &terminal["broker_record"];
    let report = onlyalpha_broker::Fact::decode(raw).unwrap();
    let previous = onlyalpha_broker::Fact::decode(&filled["broker_record"]).unwrap();
    let mut origin = json!({"kind":"SPOT_TERMINAL","closure":{"schema_version":1,
        "identity":report.identity(),"fingerprint":report.fingerprint(),"scope":raw["scope"],
        "order":order,"venue":"venue-1","kind":"FILLED","filled":"1","filled_quote":"10",
        "source":{"sequence":4,"hash":"a".repeat(64)}},
        "trades":{(previous.identity()):onlyalpha_broker::digest(&filled["broker_record"])}});
    let before = owner.state_data();
    origin["closure"]["filled_quote"] = json!("9");
    assert_eq!(
        owner.spot_operation(&terminal, &origin).unwrap_err().0,
        RECONCILING
    );
    assert_eq!(owner.state_data(), before);
    origin["closure"]["filled_quote"] = json!("10");
    owner.spot_operation(&terminal, &origin).unwrap();
    let after = owner.state_data();
    for owner in ["account", "position", "risk", "ledger"] {
        assert_eq!(before[owner], after[owner]);
    }
    let checkpoint = owner.checkpoint().unwrap();
    let mut recovered = Components::new(config).unwrap();
    let initial = recovered.state_data();
    assert_eq!(
        recovered
            .restore(&checkpoint, &hash(&checkpoint))
            .unwrap_err()
            .0,
        "EXECUTION_SPOT_ORIGINAL_REPLAY_REQUIRED"
    );
    let mut changed_source = checkpoint.clone();
    changed_source["components"][5]["spot"]["terminals"][&order]["report"]["proof"]["closure"]["source"]
        ["hash"] = json!("e".repeat(64));
    let mut missing_report = checkpoint;
    missing_report["components"][5]["spot"]["terminals"][&order]["report"] = Value::Null;
    for forged in [changed_source, missing_report] {
        assert_eq!(
            recovered.restore(&forged, &hash(&forged)).unwrap_err().0,
            "EXECUTION_SPOT_ORIGINAL_REPLAY_REQUIRED"
        );
    }
    assert_eq!(recovered.state_data(), initial);
}

#[test]
fn spot_finish_keeps_unvalued_portfolio_and_its_own_checkpoint() {
    let (config, _) = configuration();
    let binding = json!({
        "configuration": hash(&config), "kernel_artifact": "a".repeat(64), "input_pin": "b".repeat(64)
    });
    let work = crate::WorkingState::new(config).unwrap();
    let before = work.state().unwrap();
    let completed = work.finish(&[], &binding, 0, 0).unwrap();
    assert_eq!(completed.state(), &before);
    assert_eq!(completed.account_checkpoint()["schema_version"], 5);
    assert_eq!(completed.account_checkpoint()["state"], before["account"]);
    assert_eq!(
        completed.result()["final_positions"],
        before["position"]["accounts"]
    );
    assert_eq!(
        completed.result()["runtime_performance"]["reason"],
        "SPOT_PORTFOLIO_VALUATION_UNAVAILABLE"
    );
    assert!(completed.equity_points().is_empty());
}

#[test]
fn spot_configuration_rejects_store_and_checkpoint_only_admission_paths() {
    let (config, _) = configuration();
    let mut owner = Components::new(config.clone()).unwrap();
    let input = admission(
        1,
        "BUY",
        "1.000",
        asset(&config["currency"], "10.00"),
        json!([]),
    );
    let pristine = owner.checkpoint().unwrap();
    let mut store = support::MemoryStore::default();
    assert_eq!(
        owner.prepare(&store, &input).err().unwrap().0,
        "EXECUTION_SPOT_ORIGINAL_REPLAY_REQUIRED"
    );
    assert_eq!(
        crate::AdmissionPreview::default()
            .check(&config, &pristine, &input)
            .unwrap_err()
            .0,
        "EXECUTION_SPOT_ORIGINAL_REPLAY_REQUIRED"
    );
    assert_eq!(
        crate::recover(&mut store, &mut owner).unwrap_err().0,
        "EXECUTION_SPOT_ORIGINAL_REPLAY_REQUIRED"
    );
    assert_eq!(owner.checkpoint().unwrap(), pristine);
    assert!(store.rows.is_empty());
}
