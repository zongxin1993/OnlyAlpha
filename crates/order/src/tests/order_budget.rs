use crate::{ApplyResult, Manager};
use onlyalpha_domain::base::OnlyDomainModel;
use serde_json::{Value, json};

fn assert_applied(order: &mut Manager, command: &Value) {
    let applied = order.apply(command).unwrap();
    assert_eq!(applied.result, ApplyResult::Applied);
    let current = order.get("cluster", "runtime-ORDER-000001").unwrap();
    assert_eq!(applied.fact.unwrap()["snapshot"], current.to_record());
    assert_eq!(applied.snapshot.unwrap(), current);
}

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
    assert_applied(
        &mut order,
        &json!({"schema_version":1,"op":"CREATE","cluster_id":"cluster",
            "account_id":"account","request":request,"cause":"b".repeat(64),"at":1}),
    );
    let fee = json!({"schema_version":1,"op":"SPOT_FEE","cluster_id":"cluster",
        "order_id":"runtime-ORDER-000001","at":1,"budget_fingerprint":"c".repeat(64)});
    assert_applied(&mut order, &fee);
    assert_eq!(order.apply(&fee).unwrap().result, ApplyResult::Duplicate);
    let mut different = fee;
    different["budget_fingerprint"] = json!("d".repeat(64));
    assert_eq!(
        order.apply(&different).unwrap().result,
        ApplyResult::Conflict
    );
    assert_applied(
        &mut order,
        &json!({"schema_version":1,"op":"BEGIN_SUBMIT","cluster_id":"cluster",
            "order_id":"runtime-ORDER-000001","at":2}),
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
fn receipt_pages_preserve_order_and_isolate_previews_after_recovery() {
    let (mut owner, config) = fixture();
    let mut expected = Vec::new();
    for sequence in 3..=67 {
        let command = fill(sequence, "0.010", "100.00");
        assert_applied(&mut owner, &command);
        let digest = crate::digest(&serde_json::to_vec(&command).unwrap());
        for prefix in ["EVENT", "TRADE", "VENUE_TRADE"] {
            expected.push((format!("{prefix}:fill-{sequence}"), digest.clone()));
        }
    }
    expected.sort();
    let rows: Vec<_> = expected
        .iter()
        .map(|(key, digest)| json!(["account", key, digest]))
        .collect();
    let (bytes, digest) = owner.checkpoint().unwrap();
    let checkpoint: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(checkpoint["state"]["receipts"], Value::Array(rows));
    assert_eq!(
        checkpoint["state"]["venues"],
        json!([["account", "venue-order", "runtime-ORDER-000001"]])
    );
    let mut restored = Manager::new(config).unwrap();
    restored.restore(&bytes, &digest).unwrap();
    let mut candidate = restored.clone();
    assert_applied(&mut candidate, &fill(68, "0.350", "100.00"));
    restored.assert_shared_receipt_prefix(&candidate);
    for sequence in [3, 21, 42, 67] {
        let replay = fill(sequence, "0.010", "100.00");
        assert_eq!(
            restored.apply(&replay).unwrap().result,
            ApplyResult::Duplicate
        );
        let conflict = fill(sequence, "0.020", "100.00");
        assert_eq!(
            restored.apply(&conflict).unwrap().result,
            ApplyResult::Conflict
        );
    }
    assert_eq!(restored.checkpoint().unwrap(), (bytes, digest));
    // 同一外部编号的另一个合法后缀只提交给原实例，预览不能泄露到持有者。
    assert_applied(&mut restored, &fill(68, "0.100", "100.00"));
    assert_eq!(restored.open("cluster").len(), 1);
    assert!(candidate.open("cluster").is_empty());
    assert_ne!(
        restored.checkpoint().unwrap(),
        candidate.checkpoint().unwrap()
    );
}

#[test]
fn quote_budget_keeps_the_original_principal_and_exact_actual_base_fills() {
    let (mut order, config) = fixture();
    for (sequence, quantity, price) in [(3, "0.200", "100.00"), (4, "0.300", "120.00")] {
        assert_applied(&mut order, &fill(sequence, quantity, price));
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
    // 已提交的五条命令各保留一次，重复和冲突的费率绑定不能进入原件。
    assert!(
        order
            .recorded_commands()
            .map(|c| c["op"].as_str().unwrap())
            .eq(["CREATE", "SPOT_FEE", "BEGIN_SUBMIT", "FILL", "FILL"])
    );
    assert_eq!(
        order.recorded_commands().nth(1).unwrap()["budget_fingerprint"],
        "c".repeat(64)
    );
    let original = order.checkpoint().unwrap();
    assert_eq!(
        order.apply(&fill(5, "0.441", "100.00")).unwrap().result,
        ApplyResult::Invalid
    );
    assert_eq!(order.checkpoint().unwrap(), original);
    let mut restored = Manager::new(config).unwrap();
    restored.restore(&original.0, &original.1).unwrap();
    assert!(restored.recorded_commands().eq(order.recorded_commands()));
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

#[test]
fn create_preview_shares_history_and_keeps_order_identifiers_after_rejection() {
    let (sample, config) = fixture();
    let mut command = sample.recorded_commands().next().unwrap().clone();
    let mut owner = Manager::new_finite_cash(config.clone()).unwrap();
    for n in 1..=65 {
        command["request"]["request_id"]["value"] = json!(format!("request-{n}"));
        let id = format!("runtime-ORDER-{n:06}");
        if n >= 63 {
            let original = owner.checkpoint().unwrap();
            let mut preview = owner.clone();
            let mut expired = command.clone();
            expired["request"]["expire_time"] = json!({"schema_version":1,"unix_nanos":1});
            assert_eq!(
                preview.apply(&expired).unwrap_err().0,
                "ORDER_EXPIRY_INVALID"
            );
            assert_eq!(preview.checkpoint().unwrap(), original);
            // 注入落后于现有日志的版本，让候选在完成编号及索引准备后才被日志拒绝。
            let prior = preview.sequence;
            preview.sequence = 0;
            assert_eq!(
                preview.apply(&command).unwrap_err().0,
                "ORDER_HISTORY_Sequence"
            );
            preview.sequence = prior;
            assert_eq!(preview.recorded_commands().count(), n - 1);
            assert_eq!(preview.snapshots().count(), n - 1);
            assert!(preview.get("cluster", &id).is_err());
            assert!(
                preview
                    .find_by_client("cluster", &format!("runtime-CLIENT-{n:06}"))
                    .unwrap()
                    .is_none()
            );
            let predicted = preview.apply(&command).unwrap();
            assert_eq!(predicted.result, ApplyResult::Applied);
            assert_eq!(predicted.snapshot.as_ref().unwrap().order_id().value(), id);
            assert_eq!(owner.checkpoint().unwrap(), original);
            assert_eq!(owner.recorded_commands().count(), n - 1);
            assert!(owner.get("cluster", &id).is_err());
            for ((key, _), (other, _)) in owner.orders.iter().zip(preview.orders.iter()) {
                assert!(std::ptr::eq(key, other), "不应复制历史订单键 {key}");
            }
            assert_eq!(owner.apply(&command).unwrap(), predicted);
            assert_eq!(owner.checkpoint().unwrap(), preview.checkpoint().unwrap());
        } else {
            assert_eq!(owner.apply(&command).unwrap().result, ApplyResult::Applied);
        }
    }
    let original = owner.checkpoint().unwrap();
    let mut restored = Manager::new_finite_cash(config).unwrap();
    restored.restore(&original.0, &original.1).unwrap();
    for current in [&mut owner, &mut restored] {
        assert_eq!(
            current.apply(&command).unwrap().result,
            ApplyResult::Duplicate
        );
        let mut conflict = command.clone();
        conflict["cause"] = json!("a".repeat(64));
        assert_eq!(
            current.apply(&conflict).unwrap().result,
            ApplyResult::Conflict
        );
        assert_eq!(current.checkpoint().unwrap(), original);
        let mut failed = current.clone();
        let fail = json!({"schema_version":1,"op":"FAIL","cluster_id":"cluster",
            "order_id":"runtime-ORDER-000001","at":2,
            "failure":{"schema_version":1,"code":"LOCAL","message":"not dispatched"}});
        // 更新已在旧页上的订单也必须等到日志提交后才可见。
        let prior = failed.sequence;
        failed.sequence = 0;
        assert_eq!(failed.apply(&fail).unwrap_err().0, "ORDER_HISTORY_Sequence");
        failed.sequence = prior;
        assert_eq!(
            failed.get("cluster", "runtime-ORDER-000001").unwrap(),
            current.get("cluster", "runtime-ORDER-000001").unwrap()
        );
        assert_eq!(failed.open("cluster"), current.open("cluster"));
        assert!(failed.recorded_commands().eq(current.recorded_commands()));
        assert_eq!(failed.checkpoint().unwrap(), original);
        assert_eq!(failed.apply(&fail).unwrap().result, ApplyResult::Applied);
        assert_eq!(failed.recorded_commands().count(), 66);
        assert_eq!(failed.open("cluster").len(), 64);
        assert_eq!(current.open("cluster").len(), 65);
        assert_eq!(current.checkpoint().unwrap(), original);
        assert_eq!(
            failed.recent("cluster", 1).unwrap()[0].order_id().value(),
            "runtime-ORDER-000065"
        );
    }
}

#[test]
fn recent_filters_by_cluster_before_taking_orders_across_pages() {
    let (sample, config) = fixture();
    let mut command = sample.recorded_commands().next().unwrap().clone();
    let mut owner = Manager::new_finite_cash(config.clone()).unwrap();
    for n in 1..=65 {
        command["cluster_id"] = json!(if n == 64 { "other" } else { "cluster" });
        command["request"]["request_id"]["value"] = json!(format!("request-{n}"));
        assert_eq!(owner.apply(&command).unwrap().result, ApplyResult::Applied);
    }
    let original = owner.checkpoint().unwrap();
    let mut restored = Manager::new_finite_cash(config).unwrap();
    restored.restore(&original.0, &original.1).unwrap();
    for current in [&owner, &restored] {
        let ids = |cluster| {
            current
                .recent(cluster, 3)
                .unwrap()
                .into_iter()
                .map(|snapshot| snapshot.order_id().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids("cluster"),
            [
                "runtime-ORDER-000065",
                "runtime-ORDER-000063",
                "runtime-ORDER-000062"
            ]
        );
        assert_eq!(ids("other"), ["runtime-ORDER-000064"]);
    }
}
