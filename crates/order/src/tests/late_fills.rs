//! 单独验证 Order 分段存储。Runtime 配置 5 仍只接收整笔成交。
use crate::{ApplyResult, Manager};
use onlyalpha_domain::{base::OnlyDomainModel, execution_history::CommandJournal};
use serde_json::{Value, json};

const ORDER: &str = "runtime-ORDER-000001";

fn fill(event_at: u64, received_at: u64, quantity: &str) -> Value {
    let id = |value: &str| json!({"schema_version":1,"value":value});
    let stamp = |n: u64| json!({"schema_version":1,"unix_nanos":n});
    let event = format!("fill-{event_at}");
    json!({
        "schema_version":1,"op":"FILL","cluster_id":"cluster","order_id":ORDER,
        "runtime_id":"runtime","gateway_id":"gateway","generation":"a".repeat(64),
        "account_id":"account","event_id":event,"sequence":event_at,
        "at":received_at,"event_at":event_at,
        "fill":{"schema_version":1,"order_id":id(ORDER),"venue_order_id":id("venue"),
            "trade_id":id(&format!("trade-{event_at}")),"venue_trade_id":id(&format!("venue-{event_at}")),
            "price":{"schema_version":1,"value":"4.00","precision":2},"reference_price":null,
            "quantity":{"schema_version":1,"value":quantity,"precision":0},
            "ts_event":stamp(event_at),"ts_init":stamp(received_at),"liquidity_side":"TAKER",
            "external_event_id":event,"external_sequence":event_at,"metadata":{}}
    })
}

fn segments(owner: &Manager) -> Value {
    let CommandJournal::Segmented(history) = &owner.journal else {
        panic!("预期使用分段历史");
    };
    history.segments()
}

#[test]
fn late_fill_across_segments_preserves_all_three_receipt_keys_after_restore() {
    let config = json!({"schema_version":1,"engine_id":"engine","runtime_id":"runtime",
        "gateway_id":"gateway","generation":"a".repeat(64)});
    let mut owner = Manager::new_finite_cash(config.clone()).unwrap();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/order/domain-inputs.json"
    ))
    .unwrap();
    // 沿用原 40.00 本金和零费率。受控时钟下先成交 3，另 7 在第 4 纳秒成交、第 65 纳秒到达。
    let mut create = json!({"schema_version":1,"op":"CREATE","cluster_id":"cluster",
        "account_id":"account","request":fixture["request"],"cause":"b".repeat(64),"at":1});
    create["request"]["quantity"]["value"] = json!("10");
    create["request"]["price"]["value"] = json!("4.00");
    let mut fee = json!({"schema_version":1,"op":"FEE","cluster_id":"cluster",
        "order_id":ORDER,"at":1,"contract":fixture["fee_contract"]});
    fee["contract"]["schema_version"] = json!(1);
    let submit = json!({"schema_version":1,"op":"BEGIN_SUBMIT","cluster_id":"cluster",
        "order_id":ORDER,"at":2});
    let first = fill(3, 3, "3");
    let late = fill(4, 65, "7");
    for command in [&create, &fee, &submit, &first] {
        assert_eq!(owner.apply(command).unwrap().result, ApplyResult::Applied);
    }
    // 让原单保持活动，另 30 单在本地关闭，恰好写满首段。
    for i in 2..=31 {
        let at = 2 * i + 1;
        create["at"] = json!(at);
        create["request"]["request_id"]["value"] = json!(format!("request-{i}"));
        let fail = json!({"schema_version":1,"op":"FAIL","cluster_id":"cluster",
            "order_id":format!("runtime-ORDER-{i:06}"),"at":at+1,
            "failure":{"schema_version":1,"code":"LOCAL","message":"not dispatched"}});
        for command in [&create, &fail] {
            assert_eq!(owner.apply(command).unwrap().result, ApplyResult::Applied);
        }
    }
    let prefix = segments(&owner);
    assert_eq!(prefix.as_array().unwrap().len(), 1);
    assert_eq!(prefix[0]["last"], 64);
    assert_eq!(prefix[0]["records"][3], json!([null, 4, first]));
    let (bytes, digest) = owner.checkpoint().unwrap();
    // 预览可追加迟到的三种回执，但既有绑定只读共享，原主仍能独立提交同一笔成交。
    let mut candidate = owner.clone();
    assert_eq!(candidate.apply(&late).unwrap().result, ApplyResult::Applied);
    owner.assert_shared_receipt_prefix(&candidate);
    assert_eq!(owner.checkpoint().unwrap().0, bytes);
    assert_eq!(owner.sequence, 64);
    assert_eq!(candidate.sequence, 65);
    let mut resumed = Manager::new_finite_cash(config.clone()).unwrap();
    resumed.restore(&bytes, &digest).unwrap();
    for manager in [&mut owner, &mut resumed] {
        let original = manager.get("cluster", ORDER).unwrap();
        assert_eq!(manager.open("cluster"), std::slice::from_ref(&original));
        assert_eq!(original.to_record()["filled_quantity"]["value"], "3");
        assert_eq!(original.to_record()["remaining_quantity"]["value"], "7");
        assert_eq!(original.cumulative_price_quantity(), &"12".parse().unwrap());
        let mut unrelated = late.clone();
        unrelated["fill"]["order_id"]["value"] = json!("runtime-ORDER-000002");
        assert_eq!(
            manager.apply(&unrelated).unwrap_err().0,
            "ORDER_FILL_ENVELOPE_MISMATCH"
        );
        assert_eq!(
            manager.apply(&first).unwrap().result,
            ApplyResult::Duplicate
        );
        assert_eq!(manager.checkpoint().unwrap().1, digest);
        let applied = manager.apply(&late).unwrap();
        assert_eq!(applied.result, ApplyResult::Applied);
        let current = manager.get("cluster", ORDER).unwrap();
        assert_eq!(applied.fact.unwrap()["snapshot"], current.to_record());
        assert_eq!(applied.snapshot.unwrap(), current);
    }
    let complete = owner.checkpoint().unwrap();
    assert_eq!(candidate.checkpoint().unwrap(), complete);
    assert_eq!(resumed.checkpoint().unwrap(), complete);
    let mut recovered = Manager::new_finite_cash(config).unwrap();
    recovered.restore(&complete.0, &complete.1).unwrap();
    for manager in [&mut owner, &mut recovered] {
        let history = segments(manager);
        assert_eq!(history.as_array().unwrap().len(), 2);
        assert_eq!(history[0], prefix[0]);
        assert_eq!(history[1]["previous"], prefix[0]["digest"]);
        assert_eq!(history[1]["first"], 65);
        assert_eq!(history[1]["records"], json!([[null, 65, late]]));
        let order = manager.get("cluster", ORDER).unwrap();
        let snapshot = order.to_record();
        assert_eq!(snapshot["status"], "FILLED");
        assert_eq!(snapshot["filled_quantity"]["value"], "10");
        assert_eq!(snapshot["remaining_quantity"]["value"], "0");
        assert_eq!(snapshot["fill_count"], 2);
        assert_eq!(snapshot["average_fill_price"]["value"], "4.00");
        assert_eq!(snapshot["filled_at"]["unix_nanos"], 4);
        assert_eq!(snapshot["updated_at"]["unix_nanos"], 65);
        assert_eq!(order.cumulative_price_quantity(), &"40".parse().unwrap());
        assert!(manager.open("cluster").is_empty());

        for original in [&first, &late] {
            let same = manager.apply(original).unwrap();
            assert_eq!(same.result, ApplyResult::Duplicate);
            assert!(same.fact.is_none());
            assert_eq!(same.snapshot.as_ref(), Some(&order));
        }
        // 每个反例只与首段的一种身份重叠，排除其他身份提前拦截。
        for key in ["event_id", "trade_id", "venue_trade_id"] {
            let mut conflict = fill(5, 66, "1");
            if key == "event_id" {
                conflict[key] = first[key].clone();
                conflict["fill"]["external_event_id"] = first[key].clone();
            } else {
                conflict["fill"][key] = first["fill"][key].clone();
            }
            let outcome = manager.apply(&conflict).unwrap();
            assert_eq!(outcome.result, ApplyResult::Conflict, "{key}");
            assert!(outcome.fact.is_none());
        }
        assert_eq!(manager.sequence, 65);
        assert_eq!(manager.get("cluster", ORDER).unwrap(), order);
        assert_eq!(manager.checkpoint().unwrap(), complete);
    }
}
