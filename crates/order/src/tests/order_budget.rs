use crate::{ApplyResult, Manager};
use onlyalpha_domain::base::OnlyDomainModel;
use serde_json::{Value, json};

fn fixture() -> (Manager, Value) {
    let config = json!({"schema_version":1,"engine_id":"engine","runtime_id":"runtime",
        "gateway_id":"gateway","generation":"a".repeat(64)});
    let mut order = Manager::new(config.clone()).unwrap();
    let inputs: Value = serde_json::from_str(include_str!(
        "../../../../test-data/order/domain-inputs.json"
    ))
    .unwrap();
    let mut request = inputs["request"].clone();
    request["schema_version"] = json!(2);
    request["quantity"] = Value::Null;
    request["order_type"] = json!("MARKET");
    request["price"] = Value::Null;
    request["quote_budget"] = json!({
        "schema_version":1,"amount":"100.00",
        "currency":inputs["fee_contract"]["binding"]["charge_currency"]
    });
    request["base_quantity_precision"] = json!(3);
    assert_eq!(
        order
            .apply(
                &json!({"schema_version":1,"op":"CREATE","cluster_id":"cluster",
            "account_id":"account","request":request,"cause":"b".repeat(64),"at":1})
            )
            .unwrap()
            .result,
        ApplyResult::Applied,
    );
    let fee = json!({"schema_version":1,"op":"SPOT_FEE","cluster_id":"cluster",
        "order_id":"runtime-ORDER-000001","at":1,"budget_fingerprint":"c".repeat(64)});
    assert_eq!(order.apply(&fee).unwrap().result, ApplyResult::Applied);
    assert_eq!(order.apply(&fee).unwrap().result, ApplyResult::Duplicate);
    let mut different = fee;
    different["budget_fingerprint"] = json!("d".repeat(64));
    assert_eq!(
        order.apply(&different).unwrap().result,
        ApplyResult::Conflict
    );
    assert_eq!(
        order
            .apply(
                &json!({"schema_version":1,"op":"BEGIN_SUBMIT","cluster_id":"cluster",
        "order_id":"runtime-ORDER-000001","at":2})
            )
            .unwrap()
            .result,
        ApplyResult::Applied
    );
    (order, config)
}

fn fill(sequence: u64, quantity: &str, price: &str) -> Value {
    let order = "runtime-ORDER-000001";
    let id = |value: &str| json!({"schema_version":1,"value":value});
    let event = format!("fill-{sequence}");
    let time = json!({"schema_version":1,"unix_nanos":sequence});
    let fill = json!({
        "schema_version":1,"trade_id":id(&event), "order_id":id(order),
        "price":{"schema_version":1,"value":price,"precision":2},
        "quantity":{"schema_version":1,"value":quantity,"precision":3},
        "ts_event":time,"ts_init":time,"venue_trade_id":id(&event),"venue_order_id":id("venue-order"),
        "liquidity_side":"TAKER","external_sequence":sequence,"external_event_id":event,
        "metadata":{},"reference_price":null
    });
    json!({"schema_version":1,"op":"FILL","cluster_id":"cluster","order_id":order,
        "runtime_id":"runtime","gateway_id":"gateway","generation":"a".repeat(64),
        "account_id":"account","event_id":event,"sequence":sequence,
        "at":sequence,"event_at":sequence,"fill":fill})
}

#[test]
fn quote_budget_keeps_the_original_principal_and_exact_actual_base_fills() {
    let (mut order, config) = fixture();
    for (sequence, quantity, price) in [(3, "0.200", "100.00"), (4, "0.300", "120.00")] {
        assert_eq!(
            order
                .apply(&fill(sequence, quantity, price))
                .unwrap()
                .result,
            ApplyResult::Applied
        );
    }
    let snapshot = order.get("cluster", "runtime-ORDER-000001").unwrap();
    let record = snapshot.to_record();
    assert_eq!(record["schema_version"], 5);
    assert_eq!(record["quantity"], Value::Null);
    assert_eq!(record["remaining_quantity"], Value::Null);
    assert_eq!(record["quote_budget"]["amount"], "100.00");
    assert_eq!(record["filled_quantity"]["value"], "0.500");
    assert_eq!(snapshot.cumulative_price_quantity(), &"56".parse().unwrap());
    assert_eq!(record["status"], "PARTIALLY_FILLED");
    let original = order.checkpoint().unwrap();
    assert_eq!(
        order.apply(&fill(5, "0.441", "100.00")).unwrap().result,
        ApplyResult::Invalid
    );
    assert_eq!(order.checkpoint().unwrap(), original);
    let mut restored = Manager::new(config).unwrap();
    restored.restore(&original.0, &original.1).unwrap();
    assert_eq!(
        restored.get("cluster", "runtime-ORDER-000001").unwrap(),
        snapshot
    );
}

#[test]
fn quote_budget_distinguishes_one_cent_remaining_exact_and_one_cent_excess() {
    let (mut partial, _) = fixture();
    let (mut exact, _) = fixture();
    let order = "runtime-ORDER-000001";
    let over_budget = partial.checkpoint().unwrap();
    assert_eq!(
        partial.apply(&fill(3, "10.001", "10.00")).unwrap().result,
        ApplyResult::Invalid
    );
    assert_eq!(partial.checkpoint().unwrap(), over_budget);

    let at_budget = exact
        .apply(&fill(3, "10.000", "10.00"))
        .unwrap()
        .snapshot
        .unwrap();
    assert_eq!(at_budget.to_record()["status"], "FILLED");
    assert_eq!(
        at_budget.cumulative_price_quantity(),
        &"100".parse().unwrap()
    );

    let below_budget = partial
        .apply(&fill(3, "9.999", "10.00"))
        .unwrap()
        .snapshot
        .unwrap();
    assert_eq!(below_budget.to_record()["status"], "PARTIALLY_FILLED");
    assert_eq!(
        below_budget.cumulative_price_quantity(),
        &"99.99".parse().unwrap()
    );
    let proven_terminal = json!({"schema_version":1,"op":"FILLED","cluster_id":"cluster",
        "order_id":order,"runtime_id":"runtime","gateway_id":"gateway","generation":"a".repeat(64),
        "account_id":"account","event_id":"venue-filled","sequence":4,"at":4,"event_at":4});
    let closed = partial.apply(&proven_terminal).unwrap().snapshot.unwrap();
    assert_eq!(closed.to_record()["status"], "FILLED");
    assert_eq!(
        closed.cumulative_price_quantity(),
        below_budget.cumulative_price_quantity()
    );
    assert_eq!(closed.filled_quantity(), below_budget.filled_quantity());
    assert_eq!(
        partial.apply(&proven_terminal).unwrap().result,
        ApplyResult::Duplicate
    );
}
