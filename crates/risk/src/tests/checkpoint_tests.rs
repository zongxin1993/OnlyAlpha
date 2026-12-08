use super::{CHECKPOINT_ENCODINGS, Manager};
use crate::{Status, digest};
use serde_json::{Value, json};
use std::sync::Arc;

fn config() -> Value {
    json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","generation":"g","runtime_kind":"BACKTEST","admission_limits":{"schema_version":1,"commands":4096,"journal_bytes":8388608,"checkpoint_bytes":33554432,"reservations":1024},"currency":{"schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"},"clusters":{"c":{"schema_version":1,"revision":"revision","instruments":["BTCUSDT.BINANCE"],"rules":[]}}})
}

fn kill(n: u64, active: bool) -> Value {
    json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","generation":"g","cluster":"c","command_id":format!("kill-{n}"),"causal":"a".repeat(64),"time":n,"runtime_sequence":n,"op":"KILL","payload":{"schema_version":1,"scope":"RUNTIME","active":active}})
}

fn assert_original_encoding(manager: &Manager) {
    // This is the unchanged encoder expression from before representation reuse.
    let expected = serde_json::to_vec(&json!({
        "schema_version": 1,
        "config": manager.config,
        "journal": manager.journal,
        "state": manager.state()
    }))
    .unwrap();
    let (record, fingerprint) = manager.checkpoint_record().unwrap();
    assert_eq!(serde_json::to_vec(record.as_ref()).unwrap(), expected);
    assert_eq!(fingerprint, digest(&expected));
    assert_eq!(manager.checkpoint().unwrap(), (expected, fingerprint));
}

fn quote_evaluation() -> Value {
    let request = json!({"schema_version":1,"request_id":"req","instrument":"BTCUSDT.BINANCE","side":"BUY","effect":"OPEN","position_side":"LONG","position_mode":"NETTING","order_type":"MARKET","quantity":null,"price":null,"notional":"100","fee":"0.1","cash_requirement":"100"});
    let view = |family: &str, data: Value| json!({"schema_version":1,"family":family,"engine":"e","runtime":"r","account":"a","generation":"g","cluster":"c","instrument":"BTCUSDT.BINANCE","revision":"revision","source_ref":format!("{family}-view"),"version":1,"as_of_sequence":1,"source_digest":"b".repeat(64),"data":data});
    let market_digest = digest(request.to_string().as_bytes());
    let mut evaluate = kill(1, false);
    evaluate["op"] = json!("EVALUATE");
    evaluate["payload"] = json!({
        "schema_version":1,"request":request,
        "views":{"schema_version":1,
            "account":view("ACCOUNT",json!({"schema_version":1,"status":"ACTIVE","cash":"1000"})),
            "ledger":view("LEDGER",json!({"schema_version":1,"status":"ACTIVE","cash":"1000"})),
            "position":view("POSITION",json!({"schema_version":1,"account_available":"0","allocation_available":"0","position_side":"LONG","position_mode":"NETTING"})),
            "market":view("MARKET",json!({"schema_version":1,"request_digest":market_digest,"verdict":"ACCEPT","code":"OK"}))
        }
    });
    evaluate
}

#[test]
fn quote_holds_count_real_base_fills_against_the_quote_limit() {
    let mut manager = Manager::new(config()).unwrap();
    assert_eq!(
        manager
            .apply(&quote_evaluation())
            .unwrap()
            .decision
            .unwrap()["outcome"],
        "ACCEPT"
    );
    let mut reserve = kill(2, false);
    reserve["op"] = json!("RESERVE");
    reserve["payload"] = json!({"schema_version":1,"request_id":"req","order":"order"});
    manager.apply(&reserve).unwrap();
    let fill = |sequence, quantity, notional, final_fill| {
        let mut fill = kill(sequence, false);
        fill["op"] = json!("FILL");
        fill["payload"] = json!({"schema_version":1,"order":"order","trade":format!("trade-{sequence}"),"source_ref":format!("source-{sequence}"),"quantity":quantity,"notional":notional,"final_fill":final_fill});
        fill
    };
    manager.apply(&fill(3, "0.2", "20", false)).unwrap();
    manager.apply(&fill(4, "0.3", "36", false)).unwrap();
    let hold = || manager.state()["reservations"]["order"].clone();
    let before = hold();
    assert!(before["remaining_quantity"].is_null());
    assert_eq!(before["consumed_quantity"], "0.5");
    assert_eq!(before["remaining_notional"], "44.00");
    assert!(manager.apply(&fill(5, "0.5", "44.01", true)).is_err());
    assert_eq!(manager.state()["reservations"]["order"], before);
    let mut expire = kill(5, false);
    expire["op"] = json!("TERMINAL");
    expire["payload"] =
        json!({"schema_version":1,"order":"order","outcome":"EXPIRED","source_ref":"expiry"});
    manager.apply(&expire).unwrap();
    assert_eq!(
        manager.state()["reservations"]["order"]["released_notional"],
        "44.00"
    );
    assert_eq!(manager.state()["active_count"], 0);
    let (bytes, fingerprint) = manager.checkpoint().unwrap();
    let mut restored = Manager::new(config()).unwrap();
    restored.restore(&bytes, &fingerprint).unwrap();
    assert_eq!(restored.state(), manager.state());
}

#[test]
fn quote_order_cannot_pass_an_enforcing_limit_on_unknown_base_quantity() {
    let mut configured = config();
    configured["clusters"]["c"]["rules"] = json!([{
        "schema_version":1,"id":"quantity-limit","scope":"CLUSTER","order":1,
        "mode":"ENFORCING","kind":"MAX_ORDER_QUANTITY","limit":"100"
    }]);
    let mut manager = Manager::new(configured).unwrap();
    let result = manager
        .apply(&quote_evaluation())
        .unwrap()
        .decision
        .unwrap();
    assert_eq!(result["outcome"], "REJECT");
    assert_eq!(result["code"], "QUANTITY_UNAVAILABLE");
}

#[test]
fn a_close_at_a_better_price_consumes_only_its_admitted_hold() {
    let mut manager = Manager::new(config()).unwrap();
    let mut evaluate = quote_evaluation();
    let payload = &mut evaluate["payload"];
    payload["request"] = json!({"schema_version":1,"request_id":"req","instrument":"BTCUSDT.BINANCE","side":"SELL","effect":"CLOSE","position_side":"LONG","position_mode":"NETTING","order_type":"LIMIT","quantity":"1","price":"100","notional":"100","fee":"0","cash_requirement":"0"});
    payload["views"]["market"]["data"]["request_digest"] =
        json!(digest(payload["request"].to_string().as_bytes()));
    for key in ["account_available", "allocation_available"] {
        payload["views"]["position"]["data"][key] = json!("1");
    }
    assert_eq!(
        manager.apply(&evaluate).unwrap().decision.unwrap()["outcome"],
        "ACCEPT"
    );
    let mut reserve = kill(2, false);
    reserve["op"] = json!("RESERVE");
    reserve["payload"] = json!({"schema_version":1,"request_id":"req","order":"order"});
    manager.apply(&reserve).unwrap();
    let mut trade = kill(3, false);
    trade["op"] = json!("FILL");
    trade["payload"] = json!({"schema_version":1,"order":"order","trade":"trade","source_ref":"source","quantity":"1","notional":"120","final_fill":true});
    manager.apply(&trade).unwrap();
    let hold = &manager.state()["reservations"]["order"];
    assert_eq!(hold["state"], "CONSUMED");
    assert_eq!(hold["consumed_notional"], "100.00");
    assert_eq!(hold["remaining_notional"], "0.00");
}

#[test]
fn cold_and_warm_records_reuse_one_exact_encoding() {
    CHECKPOINT_ENCODINGS.with(|n| n.set(0));
    let mut manager = Manager::new(config()).unwrap();
    assert!(manager.checkpoint_cache.get().is_none());
    assert_original_encoding(&manager);
    let (first, _) = manager.checkpoint_record().unwrap();
    for _ in 0..3 {
        assert_original_encoding(&manager);
        assert!(Arc::ptr_eq(&first, &manager.checkpoint_record().unwrap().0));
    }
    CHECKPOINT_ENCODINGS.with(|n| assert_eq!(n.get(), 1));

    manager.apply(&kill(1, true)).unwrap();
    assert!(manager.checkpoint_cache.get().is_none());
    assert_original_encoding(&manager);
    assert!(!Arc::ptr_eq(
        &first,
        &manager.checkpoint_record().unwrap().0
    ));
    CHECKPOINT_ENCODINGS.with(|n| assert_eq!(n.get(), 2));
}

#[test]
fn cloned_owners_and_detached_records_do_not_share_mutations() {
    let mut manager = Manager::new(config()).unwrap();
    manager.apply(&kill(1, true)).unwrap();
    let (original, fingerprint) = manager.checkpoint_record().unwrap();
    let mut other = manager.clone();
    assert!(Arc::ptr_eq(
        &original,
        &other.checkpoint_record().unwrap().0
    ));

    let mut detached = Arc::clone(&original);
    Arc::make_mut(&mut detached)["state"]["sequence"] = json!(999);
    assert_eq!(manager.checkpoint_record().unwrap().1, fingerprint);
    assert_eq!(original["state"]["sequence"], 1);

    other.apply(&kill(2, false)).unwrap();
    assert_eq!(manager.checkpoint_record().unwrap().0, original);
    assert_eq!(manager.state()["sequence"], 1);
    assert_eq!(other.state()["sequence"], 2);
    assert_original_encoding(&other);
    manager.apply(&kill(3, false)).unwrap();
    assert_eq!(other.state()["sequence"], 2);
    assert_original_encoding(&manager);
}

#[test]
fn restores_the_cancel_path_after_exceeding_new_risk_admission_capacity() {
    let mut limited = config();
    limited["admission_limits"]["commands"] = json!(2);
    let mut manager = Manager::new(limited.clone()).unwrap();
    let request = json!({"schema_version":1,"request_id":"req","instrument":"BTCUSDT.BINANCE","side":"BUY","effect":"OPEN","position_side":"LONG","position_mode":"NETTING","order_type":"LIMIT","quantity":"10","price":"10","notional":"100","fee":"1","cash_requirement":"100"});
    let view = |family: &str, data: Value| json!({"schema_version":1,"family":family,"engine":"e","runtime":"r","account":"a","generation":"g","cluster":"c","instrument":"BTCUSDT.BINANCE","revision":"revision","source_ref":format!("{family}-view"),"version":1,"as_of_sequence":1,"source_digest":"b".repeat(64),"data":data});
    let market_digest = digest(request.to_string().as_bytes());
    let mut evaluate = kill(1, false);
    evaluate["op"] = json!("EVALUATE");
    evaluate["payload"] = json!({
        "schema_version":1,"request":request,
        "views":{"schema_version":1,
            "account":view("ACCOUNT",json!({"schema_version":1,"status":"ACTIVE","cash":"1000"})),
            "ledger":view("LEDGER",json!({"schema_version":1,"status":"ACTIVE","cash":"1000"})),
            "position":view("POSITION",json!({"schema_version":1,"account_available":"100","allocation_available":"50","position_side":"LONG","position_mode":"NETTING"})),
            "market":view("MARKET",json!({"schema_version":1,"request_digest":market_digest,"verdict":"ACCEPT","code":"OK"}))
        }
    });
    assert_eq!(
        manager.apply(&evaluate).unwrap().decision.unwrap()["outcome"],
        "ACCEPT"
    );
    let mut reserve = kill(2, false);
    reserve["op"] = json!("RESERVE");
    reserve["payload"] = json!({"schema_version":1,"request_id":"req","order":"order"});
    manager.apply(&reserve).unwrap();
    for (seq, stage) in [(3, "UNKNOWN"), (4, "CANCEL_PENDING")] {
        let mut command = kill(seq, false);
        command["op"] = json!("STAGE");
        command["payload"] = json!({"schema_version":1,"order":"order","stage":stage});
        manager.apply(&command).unwrap();
    }
    let (record, fingerprint) = manager.checkpoint_record().unwrap();
    let (bytes, wire_fingerprint) = manager.checkpoint().unwrap();
    assert_eq!(record["journal"].as_array().unwrap().len(), 4);
    assert_eq!(fingerprint, wire_fingerprint);

    let mut wire = Manager::new(limited.clone()).unwrap();
    let mut decoded = Manager::new(limited).unwrap();
    wire.restore(&bytes, &fingerprint).unwrap();
    decoded.restore_record(&record, &fingerprint).unwrap();
    assert_eq!(wire.state(), manager.state());
    assert_eq!(decoded.state(), manager.state());

    let mut cancel = kill(5, false);
    cancel["op"] = json!("TERMINAL");
    cancel["payload"] =
        json!({"schema_version":1,"order":"order","outcome":"CANCELLED","source_ref":"terminal"});
    for owner in [&mut wire, &mut decoded] {
        owner.apply(&cancel).unwrap();
        assert_eq!(owner.state()["active_count"], 0);
    }
    assert_eq!(decoded.checkpoint().unwrap(), wire.checkpoint().unwrap());
}

#[test]
fn rejected_duplicate_and_restore_paths_preserve_exact_owner_state() {
    let mut manager = Manager::new(config()).unwrap();
    let command = kill(1, true);
    manager.apply(&command).unwrap();
    let (original, _) = manager.checkpoint_record().unwrap();
    let checkpoint = manager.checkpoint().unwrap();
    assert_eq!(manager.apply(&command).unwrap().status, Status::Duplicate);
    assert!(Arc::ptr_eq(
        &original,
        &manager.checkpoint_record().unwrap().0
    ));

    let mut conflicting = command;
    conflicting["payload"]["active"] = json!(false);
    assert!(manager.apply(&conflicting).is_err());
    let mut invalid_candidate = kill(2, false);
    invalid_candidate["payload"]["scope"] = json!("FOREIGN");
    assert!(manager.apply(&invalid_candidate).is_err());
    assert!(Arc::ptr_eq(
        &original,
        &manager.checkpoint_record().unwrap().0
    ));

    let mut corrupt = original.as_ref().clone();
    corrupt["state"]["sequence"] = json!(999);
    let bytes = serde_json::to_vec(&corrupt).unwrap();
    assert!(manager.restore(&bytes, &digest(&bytes)).is_err());
    assert!(manager.restore(&checkpoint.0, &"f".repeat(64)).is_err());
    assert!(Arc::ptr_eq(
        &original,
        &manager.checkpoint_record().unwrap().0
    ));

    let mut restored = Manager::new(config()).unwrap();
    restored.restore(&checkpoint.0, &checkpoint.1).unwrap();
    assert_eq!(restored.checkpoint().unwrap(), checkpoint);
    assert_original_encoding(&restored);
    restored.apply(&kill(2, false)).unwrap();
    let updated = restored.checkpoint().unwrap();
    manager.restore(&updated.0, &updated.1).unwrap();
    assert_eq!(manager.checkpoint().unwrap(), updated);
    assert_original_encoding(&manager);
}
