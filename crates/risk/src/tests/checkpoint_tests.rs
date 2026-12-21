use super::{CHECKPOINT_ENCODINGS, Manager};
use crate::{Status, digest};
use serde_json::{Value, json};
use std::sync::Arc;

#[path = "admission.rs"]
mod admission;

fn config() -> Value {
    json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","generation":"g","runtime_kind":"BACKTEST","admission_limits":{"schema_version":1,"commands":4096,"journal_bytes":8388608,"checkpoint_bytes":33554432,"reservations":1024},"currency":{"schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"},"clusters":{"c":{"schema_version":1,"revision":"revision","instruments":["BTCUSDT.BINANCE"],"rules":[]}}})
}

fn kill(n: u64, active: bool) -> Value {
    json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","generation":"g","cluster":"c","command_id":format!("kill-{n}"),"causal":"a".repeat(64),"time":n,"runtime_sequence":n,"op":"KILL","payload":{"schema_version":1,"scope":"RUNTIME","active":active}})
}

fn assert_original_encoding(manager: &Manager) {
    // This is the unchanged encoder expression from before representation reuse.
    assert_eq!(manager.journal_bytes, Some(journal_size(manager)));
    let expected = original_checkpoint(manager, &manager.config);
    assert_eq!(
        manager.checkpoint_size(manager.journal_bytes.unwrap()),
        Some(expected.len())
    );
    let (record, fingerprint) = manager.checkpoint_record().unwrap();
    assert_eq!(serde_json::to_vec(record.as_ref()).unwrap(), expected);
    assert_eq!(fingerprint, digest(&expected));
    assert_eq!(manager.checkpoint().unwrap(), (expected, fingerprint));
}

fn journal_size(manager: &Manager) -> usize {
    serde_json::to_vec(&manager.journal.iter().map(Arc::as_ref).collect::<Vec<_>>())
        .unwrap()
        .len()
}

fn original_checkpoint(manager: &Manager, config: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema_version": 1,
        "config": config,
        "journal": manager.journal.iter().map(Arc::as_ref).collect::<Vec<_>>(),
        "state": manager.state()
    }))
    .unwrap()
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
    let mut limited = config();
    limited["admission_limits"]["journal_bytes"] = json!(1);
    limited["admission_limits"]["checkpoint_bytes"] = json!(1);
    let mut manager = Manager::new(limited.clone()).unwrap();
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
    assert_original_encoding(&manager);
    let (bytes, hash) = manager.checkpoint().unwrap();
    let mut restored = Manager::new(limited).unwrap();
    restored.restore(&bytes, &hash).unwrap();
    assert_eq!(restored.state(), manager.state());
    assert_original_encoding(&restored);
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
fn new_risk_capacity_measurement_does_not_materialize_checkpoint() {
    let mut manager = Manager::new(config()).unwrap();
    CHECKPOINT_ENCODINGS.with(|n| n.set(0));
    for command in open_orders() {
        manager.apply(&command).unwrap();
        CHECKPOINT_ENCODINGS.with(|n| assert_eq!(n.get(), 0));
        assert!(manager.checkpoint_cache.get().is_none());
    }
    assert_original_encoding(&manager);
    assert_original_encoding(&manager);
    CHECKPOINT_ENCODINGS.with(|n| assert_eq!(n.get(), 1));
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
    let short = &checkpoint.0[..checkpoint.0.len() - 1];
    assert!(manager.restore(short, &digest(short)).is_err());
    let mut foreign = original.as_ref().clone();
    foreign["config"]["admission_limits"]["commands"] = json!(3);
    let bytes = serde_json::to_vec(&foreign).unwrap();
    assert!(manager.restore(&bytes, &digest(&bytes)).is_err());
    assert_original_encoding(&manager);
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

fn open_orders() -> [Value; 4] {
    let mut first = quote_evaluation();
    first["payload"]["request"]["fee"] = json!("0.10");
    let mut second = quote_evaluation();
    second["command_id"] = json!("评估-\\\"-3");
    second["runtime_sequence"] = json!(3);
    second["time"] = json!(3);
    let payload = &mut second["payload"];
    payload["request"]["request_id"] = json!("second");
    payload["views"]["market"]["source_ref"] = json!("second-market");
    payload["views"]["market"]["data"]["request_digest"] =
        json!(digest(&serde_json::to_vec(&payload["request"]).unwrap()));
    let reserve = |n, request, order| {
        let mut command = kill(n, false);
        command["op"] = json!("RESERVE");
        command["payload"] = json!({"schema_version":1,"request_id":request,"order":order});
        command
    };
    [
        first,
        reserve(2, "req", "one"),
        second,
        reserve(4, "second", "two"),
    ]
}

#[test]
fn open_limits_match_full_array_and_checkpoint_for_evaluation_and_reservation() {
    let commands = open_orders();
    let mut reference = Manager::new(config()).unwrap();
    for (index, command) in commands.iter().enumerate() {
        let expected = reference.apply(command).unwrap();
        if let Some(decision) = &expected.decision {
            assert_eq!(decision["outcome"], "ACCEPT");
        }
        if index < 2 {
            continue;
        }
        for (field, size) in [
            ("commands", reference.journal.len()),
            ("journal_bytes", journal_size(&reference)),
            (
                "checkpoint_bytes",
                original_checkpoint(&reference, &config()).len(),
            ),
            ("reservations", reference.reservations.len()),
        ] {
            for delta in [-1, 0, 1] {
                let mut limited = config();
                let mut bound = size.checked_add_signed(delta).unwrap();
                if bound == 0 {
                    continue; // The smallest legal reservation limit is one.
                }
                limited["admission_limits"][field] = json!(bound);
                if field == "checkpoint_bytes" {
                    // The limit's own digit count contributes to the wire size.
                    bound = original_checkpoint(&reference, &limited)
                        .len()
                        .checked_add_signed(delta)
                        .unwrap();
                    limited["admission_limits"][field] = json!(bound);
                    assert_eq!(
                        original_checkpoint(&reference, &limited)
                            .len()
                            .checked_add_signed(delta),
                        Some(bound)
                    );
                }
                let mut owner = Manager::new(limited.clone()).unwrap();
                for earlier in &commands[..index] {
                    owner.apply(earlier).unwrap();
                }
                let before = owner.checkpoint().unwrap();
                let state = owner.state();
                let result = owner.apply(command);
                if delta < 0 {
                    assert_eq!(
                        result.unwrap_err().0,
                        "RISK_CAPACITY_NEW_RISK_BLOCKED",
                        "{field}"
                    );
                    assert_eq!(owner.checkpoint().unwrap(), before);
                    assert_eq!(owner.state(), state);
                    assert_original_encoding(&owner);
                    owner.apply(&kill(index as u64 + 1, true)).unwrap();
                } else {
                    let actual = result.unwrap();
                    assert_eq!(actual.status, expected.status);
                    assert_eq!(actual.decision, expected.decision);
                    assert_eq!(owner.state(), reference.state());
                    assert_eq!(
                        owner.checkpoint().unwrap().0,
                        original_checkpoint(&reference, &limited)
                    );
                }
                assert_original_encoding(&owner);
                let (bytes, hash) = owner.checkpoint().unwrap();
                let mut cold = Manager::new(limited).unwrap();
                cold.restore(&bytes, &hash).unwrap();
                assert_eq!(cold.state(), owner.state());
                assert_original_encoding(&cold);
            }
        }
    }
}

#[test]
fn finite_cash_admission_preserves_decisions_across_segments() {
    let mut settings = config();
    assert!(Manager::new_finite_cash(settings.clone()).is_err());
    settings["admission_limits"] = json!({"schema_version":1,"kind":"NO_CUMULATIVE_LIMIT"});
    assert!(Manager::new(settings.clone()).is_err());
    let mut wrong = settings.clone();
    wrong["runtime_kind"] = json!("LIVE");
    assert!(Manager::new_finite_cash(wrong).is_err());
    let mut manager = Manager::new_finite_cash(settings.clone()).unwrap();
    let [evaluate, reserve, mut second, ..] = open_orders();
    let first = manager.apply(&evaluate).unwrap().decision.unwrap();
    manager.apply(&reserve).unwrap();
    for i in 3..=64 {
        manager.apply(&kill(i, true)).unwrap();
    }
    let prefix = manager.clone();
    manager.apply(&kill(65, true)).unwrap();
    second["runtime_sequence"] = json!(66);
    second["time"] = json!(66);
    // 候选已写入新的账户来源，但随后的账本来源冲突。相同命令号仍可用于合法输入。
    let mut conflict = second.clone();
    conflict["payload"]["views"]["account"]["source_ref"] = json!("new-account");
    conflict["payload"]["views"]["ledger"]["version"] = json!(2);
    let accepted = manager.checkpoint().unwrap();
    assert_eq!(
        manager.apply(&conflict).unwrap_err().0,
        "RISK_SOURCE_ID_CONFLICT"
    );
    assert_eq!(manager.checkpoint().unwrap(), accepted);
    assert!(
        manager
            .sources
            .get(&crate::model::key("ACCOUNT", "new-account"))
            .is_none()
    );
    let denied = manager.apply(&second).unwrap().decision.unwrap();
    assert_ne!(denied["outcome"], "ACCEPT");
    assert_eq!(manager.snapshot("c").unwrap()["active_count"], 1);
    let request = crate::model::key("c", "req");
    let source = crate::model::key("ACCOUNT", "ACCOUNT-view");
    assert!(std::ptr::eq(
        prefix.receipts.get("kill-1").unwrap(),
        manager.receipts.get("kill-1").unwrap()
    ));
    for (old, new) in [
        (&prefix.decisions, &manager.decisions),
        (&prefix.request_inputs, &manager.request_inputs),
    ] {
        assert!(std::ptr::eq(
            old.get(&request).unwrap(),
            new.get(&request).unwrap()
        ));
    }
    assert!(std::ptr::eq(
        prefix.request_orders.get(&request).unwrap(),
        manager.request_orders.get(&request).unwrap()
    ));
    assert!(std::ptr::eq(
        prefix.sources.get(&source).unwrap(),
        manager.sources.get(&source).unwrap()
    ));
    assert!(prefix.receipts.get("kill-65").is_none());
    assert!(
        prefix
            .decisions
            .get(&crate::model::key("c", "second"))
            .is_none()
    );
    let before = manager.checkpoint().unwrap();
    assert_original_encoding(&manager);
    let mut cold = Manager::new_finite_cash(settings).unwrap();
    cold.restore(&before.0, &before.1).unwrap();
    assert!(!std::ptr::eq(
        manager.receipts.get("kill-1").unwrap(),
        cold.receipts.get("kill-1").unwrap()
    ));
    for owner in [&mut manager, &mut cold] {
        assert_eq!(
            owner.apply(&evaluate).unwrap().decision.as_ref(),
            Some(&first)
        );
        assert_eq!(owner.apply(&reserve).unwrap().status, Status::Duplicate);
        assert_eq!(
            owner.apply(&second).unwrap().decision.as_ref(),
            Some(&denied)
        );
        assert_eq!(owner.checkpoint().unwrap(), before);
        let mut terminal = kill(67, false);
        terminal["op"] = json!("TERMINAL");
        terminal["payload"] =
            json!({"schema_version":1,"order":"one","outcome":"EXPIRED","source_ref":"expiry"});
        assert_eq!(owner.apply(&terminal).unwrap().status, Status::Applied);
        assert_eq!(owner.snapshot("c").unwrap()["active_count"], 0);
        assert_eq!(owner.apply(&terminal).unwrap().status, Status::Duplicate);
        assert_eq!(owner.journal.len(), 67);
    }
    assert_eq!(manager.checkpoint().unwrap(), cold.checkpoint().unwrap());
    assert_eq!(prefix.snapshot("c").unwrap()["active_count"], 1);
}

#[test]
fn duplicate_open_preserves_the_decision_and_only_new_receipts_extend_history() {
    let mut limited = config();
    limited["admission_limits"]["commands"] = json!(2);
    let mut owner = Manager::new(limited.clone()).unwrap();
    let [evaluate, reserve, ..] = open_orders();
    let decision = owner.apply(&evaluate).unwrap().decision;
    assert_eq!(owner.journal[0]["payload"]["request"]["fee"], "0.1");
    owner.apply(&reserve).unwrap();
    for (seq, mut command, expected) in [(3, evaluate, decision), (4, reserve, None)] {
        let before = owner.checkpoint().unwrap();
        let same = owner.apply(&command).unwrap();
        assert_eq!(same.status, Status::Duplicate);
        assert_eq!(same.decision, expected);
        assert_eq!(owner.checkpoint().unwrap(), before);
        command["command_id"] = json!(format!("确认-\\\"-{seq}"));
        command["runtime_sequence"] = json!(seq);
        command["time"] = json!(seq);
        let other = owner.apply(&command).unwrap();
        assert_eq!(other.status, Status::Duplicate);
        assert_eq!(other.decision, expected);
        assert_eq!(owner.journal.len(), seq);
        assert_eq!(owner.receipts.len(), seq);
        assert_original_encoding(&owner);
    }
    let (bytes, hash) = owner.checkpoint().unwrap();
    let mut cold = Manager::new(limited).unwrap();
    cold.restore(&bytes, &hash).unwrap();
    for manager in [&mut owner, &mut cold] {
        manager.apply(&kill(5, true)).unwrap();
        assert_original_encoding(manager);
    }
    assert_eq!(cold.checkpoint().unwrap(), owner.checkpoint().unwrap());
}

#[test]
fn counter_overflow_blocks_new_exposure_without_blocking_control_or_recovery() {
    let [evaluate, reserve, ..] = open_orders();
    for command in [&evaluate, &reserve] {
        let mut owner = Manager::new(config()).unwrap();
        if command["op"] == "RESERVE" {
            owner.apply(&evaluate).unwrap();
        }
        let mut accepted = owner.clone();
        accepted.apply(command).unwrap();
        let growth = journal_size(&accepted) - journal_size(&owner);
        // Overflow while appending, only when adding the envelope, or earlier.
        for bytes in [Some(usize::MAX), Some(usize::MAX - growth), None] {
            let mut fork = owner.clone();
            fork.journal_bytes = bytes;
            let before = fork.checkpoint().unwrap();
            assert_eq!(
                fork.apply(command).unwrap_err().0,
                "RISK_CAPACITY_NEW_RISK_BLOCKED"
            );
            assert_eq!(fork.state(), owner.state());
            assert_eq!(fork.journal_bytes, bytes);
            assert_eq!(fork.checkpoint().unwrap(), before);
            fork.apply(&kill(3, true)).unwrap();
            if bytes != Some(usize::MAX - growth) {
                assert_eq!(fork.journal_bytes, None);
            }
            let (wire, hash) = fork.checkpoint().unwrap();
            let mut cold = Manager::new(config()).unwrap();
            cold.restore(&wire, &hash).unwrap();
            assert_eq!(cold.state(), fork.state());
            assert_original_encoding(&cold);
            assert_eq!(cold.checkpoint().unwrap(), (wire, hash));
        }
        assert_original_encoding(&owner);
    }
}
