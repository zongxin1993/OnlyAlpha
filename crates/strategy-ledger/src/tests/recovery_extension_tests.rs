//! Exact-prefix component replay, without a retained Store/source proof.
use super::*;
use crate::manager::RECOVERY_COMMAND_APPLICATIONS;

fn configuration() -> Value {
    json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","generation":"g","runtime_kind":"BACKTEST","currency":{"schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"},"account_initial_cash":"1000.00","capitals":{"c1":"1000.00"}})
}
fn command(sequence: u64, foreign: bool) -> Value {
    let identity = if foreign && sequence == 2 {
        "another-flow-2".into()
    } else {
        format!("flow-{sequence}")
    };
    json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","generation":"g","cluster":"c1","command_id":identity,"cause":"a".repeat(64),"time":0,"runtime_sequence":sequence,"trading_day":"2026-10-19","day_index":1,"op":if sequence==1{"ACTIVATE"}else{"CASH_FLOW"},"payload":if sequence==1{json!({"schema_version":1})}else{json!({"schema_version":1,"cashflow":identity,"source_fact":format!("source-{identity}"),"amount":"0.00"})}})
}
fn prefixes(count: u64, foreign: bool) -> Vec<(Vec<u8>, String)> {
    let mut manager = Manager::new(configuration()).unwrap();
    (1..=count)
        .map(|sequence| {
            assert_eq!(
                manager.apply(&command(sequence, foreign)).unwrap().status,
                Status::Applied
            );
            manager.checkpoint().unwrap()
        })
        .collect()
}
// Select only the explicit strict-prefix reader. Ordinary cold restore remains
// independently exercised below and does not acquire extension semantics.
fn extend(manager: &mut Manager, bytes: &[u8], fingerprint: &str) -> Result<(), Error> {
    manager.restore_exact_extension(bytes, fingerprint)
}
#[test]
fn minute_replay_reopens_only_the_selected_market_and_context() {
    assert!(Manager::new_minute_replay(configuration()).is_err());
    for version in [2, 3] {
        let mut cfg = configuration();
        cfg["schema_version"] = json!(version);
        cfg["position_configuration"] = json!("a".repeat(64));
        assert!(Manager::new_finite_cash(cfg.clone()).is_err());
        let mut owner = Manager::new_minute_replay(cfg.clone()).unwrap();
        for i in 1..=65 {
            owner.apply(&command(i, false)).unwrap();
        }
        let (bytes, hash) = owner.checkpoint().unwrap();
        let mut cold = Manager::new_minute_replay(cfg.clone()).unwrap();
        cold.restore(&bytes, &hash).unwrap();
        assert!(cold.journal.is_segmented());
        assert_eq!(cold.state(), owner.state());
        cfg["position_configuration"] = json!("b".repeat(64));
        assert!(
            Manager::new_minute_replay(cfg.clone())
                .unwrap()
                .restore(&bytes, &hash)
                .is_err()
        );
        cfg["runtime_kind"] = json!("LIVE");
        assert!(Manager::new_minute_replay(cfg).is_err());
    }
}

#[test]
fn finite_cash_extension_checks_sealed_prefix_and_tail() {
    let mut owner = Manager::new_finite_cash(configuration()).unwrap();
    let mut cold = Manager::new_finite_cash(configuration()).unwrap();
    for i in 1..=129 {
        assert_eq!(
            owner.apply(&command(i, false)).unwrap().status,
            Status::Applied
        );
        if matches!(i, 63..=65 | 128..=129) {
            let (bytes, hash) = owner.checkpoint().unwrap();
            let prefix = cold.clone();
            extend(&mut cold, &bytes, &hash).unwrap();
            if i > 63 {
                let alias = key("cashflow", "flow-2");
                assert!(std::ptr::eq(
                    prefix.receipts.get("flow-2").unwrap(),
                    cold.receipts.get("flow-2").unwrap()
                ));
                assert!(std::ptr::eq(
                    prefix.aliases.get(&alias).unwrap(),
                    cold.aliases.get(&alias).unwrap()
                ));
                assert!(prefix.receipts.get(&format!("flow-{i}")).is_none());
            }
            assert_eq!(owner.state(), cold.state());
            assert_eq!(
                cold.apply(&command(2, false)).unwrap().status,
                Status::Duplicate
            );
            assert_eq!(cold.checkpoint().unwrap(), (bytes, hash));
        }
    }
    let before = cold.checkpoint().unwrap();
    let mut other = Manager::new_finite_cash(configuration()).unwrap();
    for i in 1..=130 {
        other.apply(&command(i, true)).unwrap();
    }
    let (bytes, hash) = other.checkpoint().unwrap();
    assert!(extend(&mut cold, &bytes, &hash).is_err());
    assert_eq!(cold.checkpoint().unwrap(), before);
    other.restore(&before.0, &before.1).unwrap();
    assert_eq!(other.checkpoint().unwrap(), before);
    assert_eq!(other.snapshot("c1").unwrap()["cash"], "1000.00");
    assert!(!std::ptr::eq(
        other.receipts.get("flow-2").unwrap(),
        cold.receipts.get("flow-2").unwrap()
    ));
}

#[test]
fn exact_prefix_recovery_applies_each_original_command_once() {
    for count in [16_u64, 32] {
        let expected = prefixes(count, false);
        let mut actual = Manager::new(configuration()).unwrap();
        RECOVERY_COMMAND_APPLICATIONS.with(|calls| calls.set(0));
        for checkpoint in &expected {
            extend(&mut actual, &checkpoint.0, &checkpoint.1).unwrap();
            assert_eq!(
                actual.checkpoint().unwrap(),
                *checkpoint,
                "every full retained checkpoint must be identical"
            );
        }
        assert_eq!(
            RECOVERY_COMMAND_APPLICATIONS.with(std::cell::Cell::get),
            count,
            "a forward exact-prefix replay reapplied previously verified original commands"
        );
        assert_eq!(actual.snapshot("c1").unwrap()["cash"], "1000.00");
    }
}
#[test]
fn exact_extension_rejects_divergence_and_every_invalid_suffix_atomically() {
    let history = prefixes(4, false);
    let foreign = prefixes(4, true);
    for fault in [
        "shorter",
        "same",
        "foreign-prefix",
        "digest",
        "noncanonical",
        "schema",
        "fields",
        "config",
        "state",
        "receipt",
        "duplicate-receipt",
        "command-bound",
        "sequence",
        "time",
        "unknown-op",
    ] {
        let mut actual = Manager::new(configuration()).unwrap();
        actual.restore(&history[2].0, &history[2].1).unwrap();
        let before = actual.checkpoint().unwrap();
        let mut value: Value = serde_json::from_slice(&history[3].0).unwrap();
        match fault {
            "shorter" => value = serde_json::from_slice(&history[1].0).unwrap(),
            "same" => value = serde_json::from_slice(&history[2].0).unwrap(),
            "foreign-prefix" => value = serde_json::from_slice(&foreign[3].0).unwrap(),
            "schema" => value["schema_version"] = json!(1),
            "fields" => value["unknown"] = json!(true),
            "config" => value["config"]["generation"] = json!("foreign-generation"),
            "state" => value["state"]["timeline"][2]["sequence"] = json!(1),
            "receipt" => {
                value["state"]["receipts"]
                    .as_object_mut()
                    .unwrap()
                    .remove("flow-2");
            }
            "duplicate-receipt" => {
                let duplicate = value["journal"][2].clone();
                value["journal"].as_array_mut().unwrap().push(duplicate);
            }
            "command-bound" => {
                let mut oversized = command(5, false);
                oversized["command_id"] = json!("x".repeat(65536));
                value["journal"].as_array_mut().unwrap().push(oversized);
            }
            "sequence" => value["journal"][3]["runtime_sequence"] = json!(2),
            "time" => value["journal"][3]["time"] = json!(-1),
            "unknown-op" => value["journal"][3]["op"] = json!("UNKNOWN"),
            _ => {}
        }
        let mut bytes = serde_json::to_vec(&value).unwrap();
        if fault == "noncanonical" {
            bytes.push(b' ');
        }
        let fingerprint = if fault == "digest" {
            "0".repeat(64)
        } else {
            digest(&bytes)
        };
        assert!(
            extend(&mut actual, &bytes, &fingerprint).is_err(),
            "invalid extension accepted {fault}"
        );
        assert_eq!(
            actual.checkpoint().unwrap(),
            before,
            "failed suffix changed accepted owner {fault}"
        );
    }
}
#[test]
fn semantic_redelivery_retains_its_new_receipt_without_another_equity_occurrence() {
    let history = prefixes(3, false);
    let mut producer = Manager::new(configuration()).unwrap();
    producer.restore(&history[2].0, &history[2].1).unwrap();
    let before = producer.state();
    let mut redelivery = command(3, false);
    redelivery["command_id"] = json!("second-receipt");
    assert_eq!(
        producer.apply(&redelivery).unwrap().status,
        Status::Duplicate
    );
    let expected = producer.checkpoint().unwrap();
    assert_eq!(producer.state()["timeline"], before["timeline"]);
    assert_eq!(producer.snapshot("c1").unwrap()["cash"], "1000.00");
    assert!(producer.state()["receipts"].get("second-receipt").is_some());
    let mut actual = Manager::new(configuration()).unwrap();
    actual.restore(&history[2].0, &history[2].1).unwrap();
    RECOVERY_COMMAND_APPLICATIONS.with(|calls| calls.set(0));
    extend(&mut actual, &expected.0, &expected.1).unwrap();
    assert_eq!(RECOVERY_COMMAND_APPLICATIONS.with(std::cell::Cell::get), 1);
    assert_eq!(actual.checkpoint().unwrap(), expected);
}
#[test]
fn ordinary_cold_restore_still_accepts_an_arbitrary_original_checkpoint() {
    let history = prefixes(4, false);
    let mut actual = Manager::new(configuration()).unwrap();
    actual.restore(&history[3].0, &history[3].1).unwrap();
    assert_eq!(actual.checkpoint().unwrap(), history[3]);
    actual.restore(&history[1].0, &history[1].1).unwrap();
    assert_eq!(actual.checkpoint().unwrap(), history[1]);
}

#[test]
fn immutable_checkpoint_encoding_is_shared_until_actual_ledger_changes() {
    let mut owner = Manager::new(configuration()).unwrap();
    owner.apply(&command(1, false)).unwrap();
    let original = owner.checkpoint().unwrap();
    let mut fork = owner.clone();
    CHECKPOINT_ENCODINGS.with(|n| n.set(0));
    for _ in 0..4 {
        assert_eq!(owner.checkpoint().unwrap(), original);
        assert_eq!(fork.checkpoint().unwrap(), original);
    }
    assert_eq!(
        CHECKPOINT_ENCODINGS.with(std::cell::Cell::get),
        0,
        "unchanged Ledger was re-encoded"
    );
    fork.apply(&command(2, false)).unwrap();
    let changed = fork.checkpoint().unwrap();
    assert_ne!(changed, original);
    assert_eq!(owner.checkpoint().unwrap(), original);
    let mut restored = Manager::new(configuration()).unwrap();
    restored.restore(&changed.0, &changed.1).unwrap();
    assert_eq!(restored.checkpoint().unwrap(), changed);
    let mut invalid = command(3, false);
    invalid["op"] = json!("INVALID");
    assert!(fork.apply(&invalid).is_err());
    assert_eq!(fork.checkpoint().unwrap(), changed);
    let mut corrupt = changed.0.clone();
    corrupt.push(b' ');
    assert!(fork.restore(&corrupt, &changed.1).is_err());
    assert_eq!(fork.checkpoint().unwrap(), changed);
    let mut detached = owner.checkpoint().unwrap();
    detached.0.clear();
    assert_eq!(owner.checkpoint().unwrap(), original);
}

fn reserved_order() -> Manager {
    let mut owner = Manager::new(configuration()).unwrap();
    owner.apply(&command(1, false)).unwrap();
    let mut reserve = command(2, false);
    reserve["op"] = json!("RESERVE");
    reserve["payload"] = json!({"schema_version":1,"reservation":"r","order":"o","amount":"10.00"});
    owner.apply(&reserve).unwrap();
    owner
}

fn released_reservation() -> (Manager, Value) {
    let mut owner = reserved_order();
    let mut release = command(3, false);
    release["op"] = json!("RELEASE");
    release["payload"] = json!({"schema_version":1,"reservation":"r","outcome":"NOT_SENT"});
    owner.apply(&release).unwrap();
    (owner, release)
}

#[test]
fn terminal_redelivery_retains_new_receipt_and_replaces_warmed_encoding() {
    let (mut owner, mut release) = released_reservation();
    let original = owner.checkpoint().unwrap();
    release["command_id"] = json!("new-receipt");
    release["runtime_sequence"] = json!(4);
    assert_eq!(owner.apply(&release).unwrap().status, Status::Duplicate);
    let changed = owner.checkpoint().unwrap();
    assert_ne!(changed, original);
    assert!(owner.receipts.get("new-receipt").is_some());
    assert_eq!(owner.journal.len(), 4);
    let mut restored = Manager::new(configuration()).unwrap();
    restored.restore(&changed.0, &changed.1).unwrap();
    assert_eq!(restored.checkpoint().unwrap(), changed);
}

fn check_receipt_only_redelivery(mut reference: Manager, redelivery: Value) {
    let (bytes, fingerprint) = reference.checkpoint().unwrap();
    let mut direct = Manager::new_finite_cash(configuration()).unwrap();
    direct.restore(&bytes, &fingerprint).unwrap();
    let mut extended = direct.clone();
    let mut expected = reference.state();
    expected["receipts"]["second-receipt"] = json!(hash(&redelivery));
    for owner in [&mut reference, &mut direct] {
        let outcome = owner.apply(&redelivery).unwrap();
        assert_eq!(outcome.status, Status::Duplicate);
        assert!(outcome.fact.is_none());
        assert_eq!(owner.state(), expected);
        assert_eq!(owner.journal[owner.journal.len() - 1].as_ref(), &redelivery);
    }
    assert!(extended.receipts.get("second-receipt").is_none());
    if redelivery["op"] == "RELEASE" || redelivery["op"] == "TRADE" {
        assert!(std::ptr::eq(
            direct.orders.get("o").unwrap(),
            extended.orders.get("o").unwrap()
        ));
    }
    if redelivery["op"] == "TRADE" {
        assert!(std::ptr::eq(
            direct.trades.get("trade").unwrap(),
            extended.trades.get("trade").unwrap()
        ));
        assert!(std::ptr::eq(
            direct.allocation_owners.get("allocation").unwrap(),
            extended.allocation_owners.get("allocation").unwrap()
        ));
    }
    let checkpoint = reference.checkpoint().unwrap();
    extend(&mut extended, &checkpoint.0, &checkpoint.1).unwrap();
    let mut cold = Manager::new_finite_cash(configuration()).unwrap();
    cold.restore(&checkpoint.0, &checkpoint.1).unwrap();

    let next = command(reference.sequence + 1, false);
    let mut regressed = next.clone();
    regressed["runtime_sequence"] = json!(reference.sequence);
    let mut conflict = redelivery.clone();
    conflict["cause"] = json!("b".repeat(64));
    assert_eq!(reference.apply(&next).unwrap().status, Status::Applied);
    for mut owner in [direct, extended, cold] {
        assert_eq!(owner.checkpoint().unwrap(), checkpoint);
        assert_eq!(owner.apply(&redelivery).unwrap().status, Status::Duplicate);
        assert_eq!(owner.apply(&conflict).unwrap().status, Status::Conflict);
        if redelivery["op"] == "CASH_FLOW" {
            let mut changed = redelivery.clone();
            changed["command_id"] = json!("changed-flow");
            changed["payload"]["amount"] = json!("3.00");
            assert_eq!(owner.apply(&changed).unwrap().status, Status::Conflict);
        } else if redelivery["op"] == "TRADE" {
            let mut fee = next.clone();
            fee["op"] = json!("FEE");
            fee["payload"] = json!({
                "schema_version":1,"fee_instruction":"adjustment","source_fact":"fee-source",
                "order":"other","trade":"trade","charges":"1.00","rebates":"0.00"
            });
            assert_eq!(
                owner.apply(&fee).unwrap_err().0,
                "LEDGER_FEE_SOURCE_RELATION"
            );
        }
        assert_eq!(
            owner.apply(&regressed).unwrap_err().0,
            "LEDGER_RUNTIME_SEQUENCE"
        );
        assert_eq!(owner.checkpoint().unwrap(), checkpoint);
        assert_eq!(owner.apply(&next).unwrap().status, Status::Applied);
        assert_eq!(owner.checkpoint().unwrap(), reference.checkpoint().unwrap());
    }
}

#[test]
fn finite_cash_older_alias_redelivery_preserves_runtime_sequence() {
    let mut owner = Manager::new(configuration()).unwrap();
    let mut flow = command(2, false);
    flow["payload"]["amount"] = json!("2.00");
    owner.apply(&command(1, false)).unwrap();
    owner.apply(&flow).unwrap();
    for i in 3..=65 {
        owner.apply(&command(i, false)).unwrap();
    }
    flow["command_id"] = json!("second-receipt");
    check_receipt_only_redelivery(owner, flow);

    // 成交重送还必须保留订单、成交与分配的归属，不能重新记账或放行错单费用。
    let mut owner = reserved_order();
    let mut trade = opening_trade();
    let mut wrong = trade.clone();
    wrong["payload"]["after"]["cost"] = json!("8.00");
    let before = owner.state();
    assert_eq!(
        owner.apply(&wrong).unwrap_err().0,
        "LEDGER_BUY_ALLOCATION_RELATION"
    );
    assert_eq!(owner.state(), before);
    assert_eq!(owner.apply(&trade).unwrap().status, Status::Applied);
    owner.apply(&command(4, false)).unwrap();
    let booked = owner.state();
    assert_eq!(booked["trades"]["trade"], json!(["c1", "o"]));
    assert_eq!(
        booked["allocation_owners"]["allocation"],
        json!(["c1", "BTCUSDT.BINANCE", 1])
    );
    assert_eq!(owner.snapshot("c1").unwrap()["cash"], "990.00");
    trade["command_id"] = json!("second-receipt");
    check_receipt_only_redelivery(owner, trade);
}

#[test]
fn finite_cash_future_terminal_redelivery_preserves_runtime_sequence() {
    let (owner, mut release) = released_reservation();
    release["command_id"] = json!("second-receipt");
    release["runtime_sequence"] = json!(9);
    check_receipt_only_redelivery(owner, release);
}

#[test]
fn cloned_owner_shares_immutable_journal_commands_without_changing_history() {
    let mut owner = Manager::new(configuration()).unwrap();
    owner.apply(&command(1, false)).unwrap();
    let original = owner.checkpoint().unwrap();
    let mut fork = owner.clone();
    let a: &Value = &owner.journal[0];
    let b: &Value = &fork.journal[0];
    assert!(
        std::ptr::eq(a, b),
        "a clone deep-copied an immutable accepted journal command"
    );
    let a: &Value = owner.equity_occurrences().next().unwrap();
    let b: &Value = fork.equity_occurrences().next().unwrap();
    assert!(
        std::ptr::eq(a, b),
        "a clone deep-copied an immutable historical snapshot"
    );
    fork.apply(&command(2, false)).unwrap();
    assert_eq!(owner.journal.len(), 1);
    assert_eq!(fork.journal.len(), 2);
    assert_eq!(owner.checkpoint().unwrap(), original);
    let changed = fork.checkpoint().unwrap();
    let mut cold = Manager::new(configuration()).unwrap();
    cold.restore(&changed.0, &changed.1).unwrap();
    assert_eq!(cold.checkpoint().unwrap(), changed);
}

#[test]
fn checkpoint_record_preserves_exact_bytes_fingerprint_and_detaches_caller_mutation() {
    let mut owner = Manager::new(configuration()).unwrap();
    owner.apply(&command(1, false)).unwrap();
    let (bytes, fingerprint) = owner.checkpoint().unwrap();
    let (record, observed) = owner.checkpoint_record().unwrap();
    assert_eq!(observed, fingerprint);
    assert_eq!(serde_json::to_vec(record.as_ref()).unwrap(), bytes);
    assert_eq!(digest(&bytes), observed);
    assert_eq!(*record, serde_json::from_slice::<Value>(&bytes).unwrap());

    CHECKPOINT_ENCODINGS.with(|count| count.set(0));
    for _ in 0..4 {
        let (same, hash) = owner.checkpoint_record().unwrap();
        assert!(std::sync::Arc::ptr_eq(&record, &same));
        assert_eq!(hash, fingerprint);
        assert_eq!(
            owner.checkpoint().unwrap(),
            (bytes.clone(), fingerprint.clone())
        );
    }
    assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 0);

    let mut detached = std::sync::Arc::clone(&record);
    std::sync::Arc::make_mut(&mut detached)["state"] = Value::Null;
    assert_ne!(detached, record);
    let (retained, hash) = owner.checkpoint_record().unwrap();
    assert!(std::sync::Arc::ptr_eq(&record, &retained));
    assert_eq!(hash, fingerprint);
    assert_eq!(owner.checkpoint().unwrap(), (bytes, fingerprint));
}

#[test]
fn checkpoint_record_clone_mutation_and_failed_transitions_preserve_original_representation() {
    let mut owner = Manager::new(configuration()).unwrap();
    owner.apply(&command(1, false)).unwrap();
    let original = owner.checkpoint_record().unwrap();
    let mut fork = owner.clone();
    assert!(std::sync::Arc::ptr_eq(
        &original.0,
        &fork.checkpoint_record().unwrap().0
    ));

    fork.apply(&command(2, false)).unwrap();
    let changed = fork.checkpoint_record().unwrap();
    assert_ne!(changed.1, original.1);
    assert!(!std::sync::Arc::ptr_eq(&original.0, &changed.0));
    let retained = owner.checkpoint_record().unwrap();
    assert!(std::sync::Arc::ptr_eq(&original.0, &retained.0));
    assert_eq!(retained.1, original.1);

    let mut invalid = command(3, false);
    invalid["op"] = json!("INVALID");
    assert!(fork.apply(&invalid).is_err());
    let mut conflict = command(2, false);
    conflict["payload"]["amount"] = json!("1.00");
    assert_eq!(fork.apply(&conflict).unwrap().status, Status::Conflict);
    let mut bytes = fork.checkpoint().unwrap().0;
    bytes.push(b' ');
    assert!(fork.restore(&bytes, &changed.1).is_err());
    assert!(fork.restore_exact_extension(&bytes, &changed.1).is_err());
    let unchanged = fork.checkpoint_record().unwrap();
    assert!(std::sync::Arc::ptr_eq(&changed.0, &unchanged.0));
    assert_eq!(unchanged.1, changed.1);

    let mut cold = Manager::new(configuration()).unwrap();
    let bytes = serde_json::to_vec(changed.0.as_ref()).unwrap();
    cold.restore(&bytes, &changed.1).unwrap();
    assert_eq!(cold.checkpoint_record().unwrap(), changed);
    owner.restore_exact_extension(&bytes, &changed.1).unwrap();
    assert_eq!(owner.checkpoint_record().unwrap(), changed);
}

fn occurrence(sequence: u64, op: &str, payload: Value) -> Value {
    let mut input = command(sequence, false);
    input["op"] = json!(op);
    input["payload"] = payload;
    input
}

fn reservation_cycle(n: u64) -> [Value; 2] {
    [
        occurrence(
            n,
            "RESERVE",
            json!({
                "schema_version":1, "reservation":format!("r-{n}"),
                "order":format!("o-{n}"), "amount":"10.00"
            }),
        ),
        occurrence(
            n + 1,
            "RELEASE",
            json!({
                "schema_version":1, "reservation":format!("r-{n}"), "outcome":"NOT_SENT"
            }),
        ),
    ]
}

#[test]
fn finite_reservations_match_full_history_across_pages_and_extension() {
    let mut finite = Manager::new_finite_cash(configuration()).unwrap();
    let mut full = Manager::new(configuration()).unwrap();
    for owner in [&mut finite, &mut full] {
        owner.apply(&command(1, false)).unwrap();
    }
    let mut prefix = None;
    for i in 0..65 {
        for input in reservation_cycle(2 + 2 * i) {
            let actual = finite.apply(&input).unwrap();
            let expected = full.apply(&input).unwrap();
            assert_eq!(actual.status, Status::Applied);
            assert_eq!(actual.status, expected.status);
            assert_eq!(actual.fact, expected.fact);
        }
        if i == 62 {
            prefix = Some(finite.clone());
        }
        if i >= 62 {
            assert_eq!(finite.state(), full.state());
            assert_eq!(finite.checkpoint().unwrap(), full.checkpoint().unwrap());
            assert_eq!(finite.snapshot("c1").unwrap()["available"], "1000.00");
        }
    }
    let original = finite.state();
    let entries = original["ledgers"]["c1"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 131);
    assert_eq!(entries[0]["kind"], "INITIAL_ALLOCATION");
    for (i, row) in entries.iter().enumerate().skip(1) {
        assert_eq!(row["sequence"], i + 1);
        assert_eq!(row["kind"], if i % 2 == 1 { "RESERVE" } else { "RELEASE" });
    }
    for (i, row) in finite.equity_occurrences().enumerate() {
        assert_eq!(row["sequence"], i + 1);
    }
    let mut fork = prefix.unwrap();
    let cp = finite.checkpoint().unwrap();
    extend(&mut fork, &cp.0, &cp.1).unwrap();
    assert_eq!(fork.checkpoint().unwrap(), cp);
    let [mut reserve, mut release] = reservation_cycle(2);
    reserve["command_id"] = json!("reserve-again");
    assert_eq!(fork.apply(&reserve).unwrap().status, Status::Duplicate);
    reserve["command_id"] = json!("other-order");
    reserve["payload"]["order"] = json!("other");
    assert_eq!(fork.apply(&reserve).unwrap().status, Status::Conflict);
    release["command_id"] = json!("new-terminal");
    release["runtime_sequence"] = json!(132);
    assert_eq!(fork.apply(&release).unwrap().status, Status::Duplicate);
    let after = fork.checkpoint().unwrap();
    assert_eq!(fork.equity_occurrences().count(), 131);
    release["command_id"] = json!("conflict");
    release["payload"]["outcome"] = json!("FAILED");
    assert_eq!(
        fork.apply(&release).unwrap_err().0,
        "LEDGER_TERMINAL_CONFLICT"
    );
    release["cluster"] = json!("other");
    assert_eq!(fork.apply(&release).unwrap_err().0, "LEDGER_SCOPE");
    let stage = occurrence(
        132,
        "STAGE",
        json!({"schema_version":1,"reservation":"r-2","stage":"SUBMIT_UNKNOWN"}),
    );
    assert_eq!(
        fork.apply(&stage).unwrap_err().0,
        "LEDGER_RESERVATION_TERMINAL"
    );
    assert_eq!(fork.checkpoint().unwrap(), after);
    let mut cold = Manager::new_finite_cash(configuration()).unwrap();
    cold.restore(&after.0, &after.1).unwrap();
    assert_eq!(cold.checkpoint().unwrap(), after);
    let mut bad = cold.checkpoint_record().unwrap().0.as_ref().clone();
    bad["state"]["ledgers"]["c1"]["reservations"]["r-2"]["released"] = json!("9.99");
    let changed = compact_bytes(&bad);
    assert_eq!(
        cold.restore(&changed, &digest(&changed)).unwrap_err().0,
        "LEDGER_CHECKPOINT_STATE"
    );
    bad["journal"][1]["command_id"] = json!("wrong-prefix");
    let changed = compact_bytes(&bad);
    assert_eq!(
        extend(&mut finite, &changed, &digest(&changed))
            .unwrap_err()
            .0,
        "LEDGER_CHECKPOINT_EXTENSION_PREFIX"
    );
    assert_eq!(finite.checkpoint().unwrap(), cp);
    assert_eq!(cold.checkpoint().unwrap(), after);
    assert!(std::ptr::eq(
        finite.ledgers["c1"].reservation("r-2").unwrap(),
        fork.ledgers["c1"].reservation("r-2").unwrap()
    ));
}

fn opening_trade() -> Value {
    let mut trade = command(3, false);
    trade["op"] = json!("TRADE");
    trade["payload"] = json!({
        "schema_version":1,"trade":"trade","execution":"execution","venue_trade":"venue",
        "order":"o","fee_instruction":"fee","source_sequence":3,"side":"BUY",
        "instrument":"BTCUSDT.BINANCE","notional":"9.00","charges":"1.00","rebates":"0.00",
        "reservation":"r","terminal_fill":true,"before":Allocation::empty().record(2),
        "after":{"schema_version":1,"quantity":"1","cost":"9.00","realized":"0.00",
            "realized_exact":"0.00","version":1,"identity":"allocation","cycle":1},
        "allocation_evidence":"b".repeat(64),"mark":"9","multiplier":"1"
    });
    trade
}

#[test]
fn partial_trade_and_unconfirmed_cancel_keep_funds_until_release_commits() {
    let mut manager = Manager::new_finite_cash(configuration()).unwrap();
    manager.apply(&command(1, false)).unwrap();
    let mut reserve = reservation_cycle(2)[0].clone();
    reserve["payload"] = json!({"schema_version":1,"reservation":"r","order":"o","amount":"12.00"});
    manager.apply(&reserve).unwrap();
    let mut trade = opening_trade();
    let mut filled = manager.clone();
    assert_eq!(filled.apply(&trade).unwrap().status, Status::Applied);
    let record = filled.ledgers["c1"].reservation("r").unwrap();
    assert_eq!(record.terminal_outcome.as_deref(), Some("FILLED"));
    assert!(std::ptr::eq(
        record,
        filled.clone().ledgers["c1"].reservation("r").unwrap()
    ));
    assert_eq!(record.record(2)["released"], "2.00");
    assert_eq!(filled.snapshot("c1").unwrap()["reserved"], "0.00");
    trade["payload"]["terminal_fill"] = json!(false);
    assert_eq!(manager.apply(&trade).unwrap().status, Status::Applied);
    let stage = |n, s| {
        occurrence(
            n,
            "STAGE",
            json!({"schema_version":1,"reservation":"r","stage":s}),
        )
    };
    let release = |n, s| {
        occurrence(
            n,
            "RELEASE",
            json!({"schema_version":1,"reservation":"r","outcome":s}),
        )
    };
    for input in [
        stage(4, "SUBMIT_UNKNOWN"),
        stage(5, "CANCEL_REQUESTED"),
        release(6, "UNKNOWN"),
    ] {
        assert_eq!(manager.apply(&input).unwrap().status, Status::Applied);
        let snapshot = manager.snapshot("c1").unwrap();
        assert_eq!(snapshot["cash"], "990.00");
        assert_eq!(snapshot["reserved"], "2.00");
        assert_eq!(snapshot["available"], "988.00");
    }
    let prefix = manager.checkpoint().unwrap();
    let state = manager.state();
    assert_eq!(
        manager.apply(&release(7, "NOT_SENT")).unwrap_err().0,
        "LEDGER_RELEASE_UNPROVEN"
    );
    let terminal = release(7, "CANCELLED");
    let journal = manager.journal.clone();
    manager
        .journal
        .try_push(Arc::new(json!({})), Some(8), 8)
        .unwrap();
    assert_eq!(
        manager.apply(&terminal).unwrap_err().0,
        "LEDGER_HISTORY_Sequence"
    );
    assert_eq!(manager.journal.len(), journal.len() + 1);
    manager.journal = journal;
    assert_eq!(manager.state(), state);
    assert_eq!(manager.checkpoint().unwrap(), prefix);
    assert_eq!(manager.apply(&terminal).unwrap().status, Status::Applied);
    let row = &manager.state()["ledgers"]["c1"]["reservations"]["r"];
    assert_eq!(row["consumed"], "10.00");
    assert_eq!(row["released"], "2.00");
    assert_eq!(row["remaining"], "0.00");
    assert_eq!(manager.snapshot("c1").unwrap()["available"], "990.00");
    let mut next = trade.clone();
    next["command_id"] = json!("later");
    next["runtime_sequence"] = json!(8);
    let p = &mut next["payload"];
    for field in ["trade", "execution", "venue_trade", "fee_instruction"] {
        p[field] = json!(format!("next-{field}"));
    }
    p["source_sequence"] = json!(8);
    p["before"] = trade["payload"]["after"].clone();
    p["after"]["version"] = json!(2);
    p["after"]["quantity"] = json!("2");
    p["after"]["cost"] = json!("18.00");
    let before = manager.checkpoint().unwrap();
    assert_eq!(
        manager.apply(&next).unwrap_err().0,
        "LEDGER_RESERVATION_SCOPE_OR_AMOUNT"
    );
    assert_eq!(manager.checkpoint().unwrap(), before);
    next["payload"]["source_sequence"] = json!(2);
    assert_eq!(manager.apply(&next).unwrap().status, Status::Stale);
    assert_eq!(manager.snapshot("c1").unwrap()["cash"], "990.00");
    assert!(manager.trades.get("next-trade").is_none());
    let cp = manager.checkpoint().unwrap();
    let mut cold = Manager::new_finite_cash(configuration()).unwrap();
    cold.restore(&cp.0, &cp.1).unwrap();
    assert_eq!(cold.state(), manager.state());
}

#[test]
fn finite_release_history_passes_513_while_the_general_limit_stays_at_512() {
    let mut finite = Manager::new_finite_cash(configuration()).unwrap();
    finite.apply(&command(1, false)).unwrap();
    // 用同一组已确认释放的原件独立重建普通账本的完整预留表，直接核对它的容量检查。
    let mut ordinary = finite.ledgers["c1"].clone();
    for i in 1..=513 {
        for input in reservation_cycle(2 * i) {
            assert_eq!(finite.apply(&input).unwrap().status, Status::Applied);
        }
        let key = format!("r-{}", 2 * i);
        let row = finite.ledgers["c1"].reservation(&key).unwrap();
        assert_eq!(row.terminal_outcome.as_deref(), Some("NOT_SENT"));
        assert!(ordinary.reservations.insert(key, row.clone()).is_none());
        if i == 512 {
            ordinary.validate_admission().unwrap();
        }
    }
    assert_eq!(
        ordinary.validate_admission().unwrap_err().0,
        "LEDGER_RESOURCE_BOUND"
    );
    assert_eq!(finite.snapshot("c1").unwrap()["reserved"], "0.00");
    assert_eq!(
        finite.state()["ledgers"]["c1"]["reservations"]
            .as_object()
            .unwrap()
            .len(),
        513
    );
}
