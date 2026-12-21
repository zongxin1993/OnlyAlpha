use crate::{Manager, Status, digest};
use serde_json::{Value, json};

pub(super) fn setup(version: u8) -> (Manager, onlyalpha_position::Manager) {
    let position = json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","gateway":"g","generation":"a".repeat(64),"currency":{"schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"},"clusters":["c"],"instruments":[{"schema_version":1,"id":"BTCUSDT.BINANCE","price_precision":2,"quantity_precision":0,"multiplier":"1"}]});
    let config = json!({"schema_version":2,"engine":"e","runtime":"r","account":"a","gateway":"g","generation":"a".repeat(64),"currency":position["currency"],"account_type":"CASH","initial_cash":"100.00","position_configuration":onlyalpha_position::digest(position.to_string().as_bytes())});
    let account = match version {
        4 => Manager::new(config),
        5 => Manager::new_checkpoint5(config),
        6 => Manager::new_checkpoint6(config),
        _ => unreachable!(),
    }
    .unwrap();
    let position = if version == 6 {
        onlyalpha_position::Manager::new_finite_cash(position)
    } else {
        onlyalpha_position::Manager::new(position)
    };
    (account, position.unwrap())
}
pub(super) fn command(n: u64, op: &str, payload: Value) -> Value {
    json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","gateway":"g","generation":"a".repeat(64),"command_id":format!("command-{n}"),"cause":"b".repeat(64),"time":n,"op":op,"payload":payload})
}
pub(super) fn append_valuation(
    account: &mut Manager,
    position: &mut onlyalpha_position::Manager,
    n: u64,
    cause: &str,
) {
    if n == 2 {
        position.apply(&command(n,"BROKER",json!({"schema_version":1,"instrument":"BTCUSDT.BINANCE","snapshot_id":format!("broker-{n}"),"sequence":n,"position_side":"FLAT","total":"0","settled":"0","unsettled":"0","available":"0","frozen":"0","average":null,"quality":"VERIFIED"}))).unwrap();
    }
    let intent = json!({"schema_version":1,"valuation":format!("估值-\\\"-{n}"),"version":n,"economic_version":0,"position_evidence":position.checkpoint().unwrap().1,"time":10+n,"marks":[]});
    let effect = position.value(&intent).unwrap();
    let mut input = command(10 + n, "VALUATION", Value::Null);
    input["cause"] = json!(cause);
    assert_eq!(
        account.apply_valuation(&input, &effect).unwrap().status,
        Status::Applied
    );
}
fn capture(owner: &Manager) -> Value {
    serde_json::from_slice(&owner.checkpoint().unwrap().0).unwrap()
}
fn replay_count() -> usize {
    crate::recovery::ACCOUNT_COMMAND_REPLAYS.with(|count| count.replace(0))
}
// Extension is explicitly selected; ordinary arbitrary cold restore stays tested.
fn extend(owner: &mut Manager, bytes: &[u8], expected: &str) -> Result<(), crate::Error> {
    owner.restore_exact_extension(bytes, expected)
}
fn encode(value: &Value) -> (Vec<u8>, String) {
    let bytes = serde_json::to_vec(value).unwrap();
    let hash = digest(&bytes);
    (bytes, hash)
}

pub(super) fn reserve() -> Value {
    command(
        20,
        "RESERVE",
        json!({"schema_version":1,"reservation":"预留-\\\"","order":"order","amount":"1"}),
    )
}

#[test]
fn receipt_pages_preserve_original_checkpoints_across_forks_and_cold_replay() {
    let credit = |n| {
        command(
            n,
            "CASH_CHANGE",
            json!({"schema_version":1,"kind":"DEPOSIT","amount":"0.01",
                "change":format!("change-{n}"),"source_fact":format!("来源-\\\"-{n}")}),
        )
    };
    let journal: Vec<_> = (1..=65).map(credit).collect();
    for version in [4, 5, 6] {
        let (mut owner, _) = setup(version);
        let mut state = owner.state();
        for input in &journal {
            assert_eq!(owner.apply(input).unwrap().status, Status::Applied);
            // 由原输入独立计算完整命令和去掉命令编号后的两个业务别名。
            let mut semantic = input.clone();
            let id = semantic
                .as_object_mut()
                .unwrap()
                .remove("command_id")
                .unwrap();
            state["receipts"][id.as_str().unwrap()] = json!(encode(input).1);
            let signature = encode(&semantic).1;
            for field in ["change", "source_fact"] {
                let alias =
                    serde_json::to_string(&json!([field, input["payload"][field]])).unwrap();
                state["semantic"][alias] = json!(signature);
            }
        }
        for key in [
            "cash",
            "available_margin",
            "trade_available",
            "withdrawable",
            "equity",
        ] {
            state["snapshot"][key] = json!("100.65");
        }
        for key in ["time", "sequence", "economic_version"] {
            state["snapshot"][key] = json!(65);
        }
        assert_eq!(owner.state(), state);
        let original = owner.checkpoint().unwrap();
        if version < 6 {
            let mut envelope = json!({"schema_version":version,"config":owner.config,
                "journal":journal,"state":state});
            if version == 5 {
                envelope["positions"] = json!({});
            }
            assert_eq!(original, encode(&envelope));
        }
        let mut cold = setup(version).0;
        cold.restore(&original.0, &original.1).unwrap();
        for i in [0, 31, 32, 63, 64] {
            assert_eq!(cold.apply(&journal[i]).unwrap().status, Status::Duplicate);
            let mut changed = journal[i].clone();
            changed["payload"]["amount"] = json!("1.00");
            assert_eq!(cold.apply(&changed).unwrap().status, Status::Conflict);
            changed["command_id"] = json!("other");
            assert_eq!(cold.apply(&changed).unwrap().status, Status::Conflict);
        }
        assert_eq!(cold.state(), state);
        assert_eq!(cold.checkpoint().unwrap(), original);
        let mut fork = cold.clone();
        assert_eq!(fork.apply(&credit(66)).unwrap().status, Status::Applied);
        assert_eq!(fork.snapshot()["cash"], "100.66");
        assert_eq!(cold.state(), state);
        assert_eq!(cold.checkpoint().unwrap(), original);
        assert_eq!(owner.checkpoint().unwrap(), original);
    }
}

#[test]
fn snapshot_counts_pending_cash_once_until_the_terminal_receipt() {
    for version in [4, 5, 6] {
        let (mut owner, _) = setup(version);
        let held = reserve();
        let mut second = command(21, "RESERVE", held["payload"].clone());
        second["payload"]["reservation"] = json!("second");
        second["payload"]["order"] = json!("other");
        second["payload"]["amount"] = json!("2.40");
        let release = |n, outcome: &str| {
            command(
                n,
                "RELEASE",
                json!({"schema_version":1,"reservation":held["payload"]["reservation"],"outcome":outcome}),
            )
        };
        for (input, reserved, available, total, pending) in [
            (held.clone(), "1.00", "99.00", 1, 1),
            (second, "3.40", "96.60", 2, 2),
            (release(22, "UNKNOWN"), "3.40", "96.60", 2, 2),
            (release(23, "CANCELLED"), "2.40", "97.60", 2, 1),
        ] {
            let fact = owner.apply(&input).unwrap().fact.unwrap();
            crate::model::RESERVATION_VISITS.with(|visits| visits.set(0));
            let snapshot = owner.snapshot();
            assert_eq!(
                crate::model::RESERVATION_VISITS.with(|visits| visits.get()),
                if version == 6 { pending } else { total }
            );
            let all = owner.state()["reservations"].clone();
            assert_eq!(all.as_object().unwrap().len(), total);
            let id = held["payload"]["reservation"].as_str().unwrap();
            assert_eq!(owner.reservation(id).unwrap(), all[id]);
            assert_eq!(snapshot, fact["snapshot"]);
            assert_eq!(snapshot["reserved"], reserved);
            for key in ["available_margin", "trade_available", "withdrawable"] {
                assert_eq!(snapshot[key], available, "{key}");
            }
            let (bytes, digest) = owner.checkpoint().unwrap();
            let mut cold = setup(version).0;
            cold.restore(&bytes, &digest).unwrap();
            assert_eq!(cold.snapshot(), snapshot);
            assert_eq!(cold.state()["reservations"], all);
            assert_eq!(cold.apply(&input).unwrap().status, Status::Duplicate);
            assert_eq!(cold.checkpoint().unwrap(), (bytes, digest));
        }
    }
}

#[test]
fn snapshot_keeps_unsettled_proceeds_and_margin_separate() {
    let (mut owner, _) = setup(6);
    owner.apply(&reserve()).unwrap();
    // 仅对照快照算术。未交割额只影响可取，只有永续把市值加入抵押品。
    let state = &mut owner.state;
    state.market_value = "5.00".parse().unwrap();
    state
        .receivables
        .insert("sale".into(), "0.31".parse().unwrap());
    let cash = state.snapshot(2);
    assert_eq!(cash["equity"], "105.00");
    assert_eq!(cash["trade_available"], "99.00");
    assert_eq!(cash["withdrawable"], "98.69");
    state.perpetual = true;
    state.margin.insert(
        "margin".into(),
        json!({"reserved":"1.25","occupied":"2.50","released":"0.15","maintenance":"0.50"}),
    );
    let margin = state.snapshot(2);
    assert_eq!(margin["reserved"], "1.00");
    assert_eq!(margin["reserved_margin"], "1.25");
    assert_eq!(margin["occupied_margin"], "2.50");
    assert_eq!(margin["released_margin"], "0.15");
    assert_eq!(margin["maintenance_required"], "0.50");
    assert_eq!(margin["available_margin"], "100.25");
    assert_eq!(margin["trade_available"], "100.25");
    assert_eq!(margin["unsettled"], "0.31");
    assert_eq!(margin["withdrawable"], "99.94");
}

// Original admission rule, independent of the checkpoint's array separators.
fn net_length(owner: &Manager) -> usize {
    owner
        .state
        .journal
        .iter()
        .map(|item| serde_json::to_vec(item.as_ref()).unwrap().len())
        .sum()
}

#[test]
fn reservation_budget_counts_normalized_commands_without_array_separators() {
    let mut normalized = reserve();
    normalized["payload"]["amount"] = json!("1.00");
    let size = serde_json::to_vec(&normalized).unwrap().len();
    assert_eq!(size, serde_json::to_vec(&reserve()).unwrap().len() + 3);
    let limit = 4 * 1024 * 1024;
    for total in [limit - 1, limit, limit + 1] {
        let (mut owner, mut position) = setup(5);
        append_valuation(&mut owner, &mut position, 1, &"b".repeat(64));
        append_valuation(&mut owner, &mut position, 2, &"b".repeat(64));
        // Size-only fixture for the read path. No synthetic record is restored.
        let padding = total - size - net_length(&owner) - 2;
        let onlyalpha_domain::execution_history::CommandJournal::Continuous(rows) =
            &mut owner.state.journal
        else {
            panic!("expected original journal")
        };
        rows.push(json!("x".repeat(padding)).into());
        owner.journal_bytes = net_length(&owner) + owner.state.journal.len() - 1;
        assert_eq!(net_length(&owner) + size, total);
        let observed = owner.check_new_reservation_capacity(&reserve());
        if total <= limit {
            observed.unwrap();
        } else {
            assert_eq!(observed.unwrap_err().0, "ACCOUNT_JOURNAL_BOUND");
            assert_eq!(
                owner.apply(&reserve()).unwrap_err().0,
                "ACCOUNT_JOURNAL_BOUND"
            );
        }
    }
}

#[test]
fn reservation_budget_checks_count_before_accepting_another_command() {
    let (mut owner, _) = setup(4);
    let entry = std::sync::Arc::new(reserve());
    for count in [4095, 4096, 4097] {
        let onlyalpha_domain::execution_history::CommandJournal::Continuous(rows) =
            &mut owner.state.journal
        else {
            panic!("expected original journal")
        };
        rows.resize(count, entry.clone());
        owner.journal_bytes = net_length(&owner) + count - 1;
        assert_eq!(
            owner.check_new_reservation_capacity(&reserve()).is_ok(),
            count < 4096
        );
    }
}

#[test]
fn admission_measures_only_the_prospective_command_and_reuses_the_receipt_encoding() {
    use crate::manager::ADMISSION_MEASUREMENTS;
    for version in [4, 5] {
        let (mut owner, mut position) = setup(version);
        for n in 1..=3 {
            append_valuation(&mut owner, &mut position, n, &"b".repeat(64));
        }
        let before = owner.checkpoint().unwrap();
        let mut extended = owner.clone();
        let count = owner.state.journal.len();
        assert_eq!(owner.journal_bytes, net_length(&owner) + count - 1);
        ADMISSION_MEASUREMENTS.with(|n| n.set(0));
        owner.check_new_reservation_capacity(&reserve()).unwrap();
        ADMISSION_MEASUREMENTS.with(|n| assert_eq!(n.replace(0), 1));
        assert_eq!(owner.checkpoint().unwrap(), before);
        assert_eq!(owner.apply(&reserve()).unwrap().status, Status::Applied);
        ADMISSION_MEASUREMENTS.with(|n| assert_eq!(n.get(), 0));
        assert_eq!(owner.journal_bytes, net_length(&owner) + count);
        let mut normalized = reserve();
        normalized["payload"]["amount"] = json!("1.00");
        assert_eq!(*owner.state.journal[count], normalized);
        assert_eq!(
            owner.state()["receipts"]["command-20"],
            encode(&normalized).1
        );
        let accepted = owner.checkpoint().unwrap();
        assert_eq!(
            owner
                .check_new_reservation_capacity(&reserve())
                .unwrap_err()
                .0,
            "ACCOUNT_NEW_RESERVATION_REQUIRED"
        );
        assert_eq!(owner.apply(&normalized).unwrap().status, Status::Duplicate);
        normalized["payload"]["amount"] = json!("2.00");
        assert_eq!(owner.apply(&normalized).unwrap().status, Status::Conflict);
        assert_eq!(owner.checkpoint().unwrap(), accepted);
        extend(&mut extended, &accepted.0, &accepted.1).unwrap();
        let mut cold = setup(version).0;
        cold.restore(&accepted.0, &accepted.1).unwrap();
        for restored in [extended, cold] {
            assert_eq!(restored.journal_bytes, owner.journal_bytes);
            assert_eq!(restored.state(), owner.state());
            assert_eq!(restored.checkpoint().unwrap(), accepted);
        }
    }
}

#[test]
fn unrepresentable_admission_does_not_change_receipts_or_accepted_state() {
    let (mut owner, mut position) = setup(5);
    append_valuation(&mut owner, &mut position, 1, &"b".repeat(64));
    append_valuation(&mut owner, &mut position, 2, &"b".repeat(64));
    let before = owner.checkpoint().unwrap();
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../../test-data/margin/common-v1.json")).unwrap();
    for field in ["engine", "runtime", "account", "gateway"] {
        fixture["config"][field] = owner.config[field].clone();
        fixture["reserve"]["scope"][field] = owner.config[field].clone();
    }
    fixture["config"]["currency"] = owner.config["currency"].clone();
    let mut margin = onlyalpha_margin::Manager::new(fixture["config"].clone(), 512).unwrap();
    let effect = margin.apply(&fixture["reserve"]).unwrap();
    let input = command(20, "MARGIN", Value::Null);
    let deposit = command(
        20,
        "CASH_CHANGE",
        json!({"schema_version":1,"change":"deposit","source_fact":"source","kind":"DEPOSIT","amount":"1"}),
    );
    for bytes in [0, usize::MAX] {
        let mut fork = owner.clone();
        fork.journal_bytes = bytes;
        for err in [
            fork.check_new_reservation_capacity(&reserve()).unwrap_err(),
            fork.apply(&reserve()).unwrap_err(),
            fork.apply(&deposit).unwrap_err(),
            fork.apply_margin(&input, &effect).unwrap_err(),
        ] {
            assert_eq!(err.0, "ACCOUNT_JOURNAL_BOUND");
        }
        assert_eq!(fork.journal_bytes, bytes);
        assert_eq!(fork.state(), owner.state());
        assert_eq!(fork.checkpoint().unwrap(), before);
    }
    assert_eq!(
        owner.apply_margin(&input, &effect).unwrap().status,
        Status::Applied
    );
    assert_eq!(owner.journal_bytes, net_length(&owner) + 2);
}

#[test]
fn exact_extension_replays_each_actual_command_only_once() {
    for version in [4, 5] {
        let (mut actual, mut position) = setup(version);
        let (mut restored, _) = setup(version);
        for n in 1..=3 {
            append_valuation(&mut actual, &mut position, n, &"b".repeat(64));
            let expected = actual.checkpoint().unwrap();
            replay_count();
            extend(&mut restored, &expected.0, &expected.1).unwrap();
            assert_eq!(
                replay_count(),
                1,
                "checkpoint{version} snapshot{n} must replay only its new command"
            );
            assert_eq!(restored.checkpoint().unwrap(), expected);
            assert_eq!(restored.state(), actual.state());
        }
        let expected = actual.checkpoint().unwrap();
        let (mut cold, _) = setup(version);
        replay_count();
        cold.restore(&expected.0, &expected.1).unwrap();
        assert_eq!(
            replay_count(),
            3,
            "ordinary arbitrary cold restore keeps complete replay"
        );
        assert_eq!(cold.checkpoint().unwrap(), expected);
        append_valuation(&mut actual, &mut position, 4, &"b".repeat(64));
        append_valuation(&mut restored, &mut position, 4, &"b".repeat(64));
        assert_eq!(restored.checkpoint().unwrap(), actual.checkpoint().unwrap());
    }
}

#[test]
fn exact_extension_retains_semantic_redelivery_receipts_and_refuses_no_extension() {
    for version in [4, 5] {
        let (mut current, _) = setup(version);
        let first = command(
            1,
            "CASH_CHANGE",
            json!({"schema_version":1,"change":"deposit","source_fact":"source","kind":"DEPOSIT","amount":"0.00"}),
        );
        current.apply(&first).unwrap();
        let saved = current.checkpoint().unwrap();
        let mut target = current.clone();
        let mut redelivery = first.clone();
        redelivery["command_id"] = json!("redelivery");
        assert_eq!(target.apply(&redelivery).unwrap().status, Status::Duplicate);
        let expected = target.checkpoint().unwrap();
        replay_count();
        extend(&mut current, &expected.0, &expected.1).unwrap();
        assert_eq!(replay_count(), 1);
        assert_eq!(current.checkpoint().unwrap(), expected);
        assert_eq!(current.state()["receipts"].as_object().unwrap().len(), 2);
        assert!(
            extend(&mut current, &expected.0, &expected.1).is_err(),
            "proper extension requires a newly retained command"
        );
        assert_eq!(current.checkpoint().unwrap(), expected);
        assert!(
            extend(&mut current, &saved.0, &saved.1).is_err(),
            "cannot truncate a retained prefix"
        );
        assert_eq!(current.checkpoint().unwrap(), expected);
        let mut invalid = command(
            2,
            "CASH_CHANGE",
            json!({"schema_version":1,"change":"bad","source_fact":"bad-source","kind":"DEPOSIT","amount":"-1.00"}),
        );
        assert!(target.apply(&invalid).is_err());
        invalid = first.clone();
        invalid["payload"]["amount"] = json!("1.00");
        assert_eq!(target.apply(&invalid).unwrap().status, Status::Conflict);
        assert_eq!(
            target.checkpoint().unwrap(),
            expected,
            "failed/conflicting commands never manufacture an extension"
        );
    }
}

#[test]
fn exact_extension_checks_full_target_and_errors_leave_original_owner_unchanged() {
    for version in [4, 5] {
        let (mut original, mut position) = setup(version);
        append_valuation(&mut original, &mut position, 1, &"b".repeat(64));
        let saved = original.checkpoint().unwrap();
        let mut target = original.clone();
        append_valuation(&mut target, &mut position, 2, &"b".repeat(64));
        let target = capture(&target);
        for fault in [
            "digest",
            "noncanonical",
            "context",
            "version",
            "prefix",
            "state",
            "receipt",
            "suffix-id",
            "extra",
        ] {
            let mut bad = target.clone();
            match fault {
                "context" => bad["config"]["initial_cash"] = json!("200.00"),
                "version" => bad["schema_version"] = json!(if version == 4 { 5 } else { 4 }),
                "prefix" => bad["journal"][0]["cause"] = json!("c".repeat(64)),
                "state" => bad["state"]["snapshot"]["cash"] = json!("101.00"),
                "receipt" => {
                    bad["state"]["receipts"]
                        .as_object_mut()
                        .unwrap()
                        .remove("command-11");
                }
                "suffix-id" => {
                    bad["journal"][1]["command_id"] = bad["journal"][0]["command_id"].clone()
                }
                "extra" => bad["unknown"] = json!(true),
                _ => {}
            }
            let (mut bytes, mut hash) = encode(&bad);
            if fault == "digest" {
                hash = "0".repeat(64);
            }
            if fault == "noncanonical" {
                bytes.push(b' ');
                hash = digest(&bytes);
            }
            let mut current = original.clone();
            assert!(
                extend(&mut current, &bytes, &hash).is_err(),
                "version{version} fault {fault}"
            );
            assert_eq!(
                current.checkpoint().unwrap(),
                saved,
                "failure {fault} must not install even a valid suffix prefix"
            );
        }
    }
}

#[test]
fn exact_extension_never_falls_back_to_a_valid_alternative_history() {
    for version in [4, 5] {
        let (mut current, mut current_position) = setup(version);
        append_valuation(&mut current, &mut current_position, 1, &"b".repeat(64));
        let before = current.checkpoint().unwrap();
        let (mut alternate, mut alternate_position) = setup(version);
        append_valuation(&mut alternate, &mut alternate_position, 1, &"c".repeat(64));
        append_valuation(&mut alternate, &mut alternate_position, 2, &"b".repeat(64));
        let target = alternate.checkpoint().unwrap();
        let (mut cold, _) = setup(version);
        cold.restore(&target.0, &target.1).unwrap();
        assert_eq!(
            cold.checkpoint().unwrap(),
            target,
            "the alternative history is independently valid"
        );
        assert!(
            extend(&mut current, &target.0, &target.1).is_err(),
            "a valid foreign prefix cannot select a cold fallback"
        );
        assert_eq!(current.checkpoint().unwrap(), before);
    }
}

#[test]
fn exact_extension_rejects_all_checkpoint5_dictionary_substitutions() {
    let (mut original, mut position) = setup(5);
    append_valuation(&mut original, &mut position, 1, &"b".repeat(64));
    let saved = original.checkpoint().unwrap();
    let mut target = original.clone();
    append_valuation(&mut target, &mut position, 2, &"b".repeat(64));
    let target = capture(&target);
    for fault in [
        "missing",
        "unused",
        "digest",
        "mixed",
        "intent",
        "source-fields",
    ] {
        let mut bad = target.clone();
        let key = bad["journal"][1]["payload"]["position_ref"]
            .as_str()
            .unwrap()
            .to_owned();
        match fault {
            "missing" => {
                bad["positions"].as_object_mut().unwrap().remove(&key);
            }
            "unused" => {
                let mut source = bad["positions"][&key].clone();
                source["extra"] = json!(true);
                let (_, hash) = encode(&source);
                bad["positions"][&hash] = source;
            }
            "digest" => bad["positions"][&key]["state"] = json!({}),
            "mixed" => bad["journal"][1]["payload"]["position"] = bad["positions"][&key].clone(),
            "intent" => {
                bad["journal"][1]["payload"]["intent"]["position_evidence"] = json!("0".repeat(64))
            }
            "source-fields" => {
                let mut source = bad["positions"]
                    .as_object_mut()
                    .unwrap()
                    .remove(&key)
                    .unwrap();
                source["extra"] = json!(true);
                let (_, hash) = encode(&source);
                bad["positions"][&hash] = source;
                bad["journal"][1]["payload"]["position_ref"] = json!(hash);
                bad["journal"][1]["payload"]["intent"]["position_evidence"] = json!(hash);
            }
            _ => unreachable!(),
        }
        let (bytes, hash) = encode(&bad);
        let mut current = original.clone();
        assert!(
            extend(&mut current, &bytes, &hash).is_err(),
            "dictionary {fault}"
        );
        assert_eq!(current.checkpoint().unwrap(), saved);
    }
}

#[test]
fn exact_extension_bounds_full_checkpoint5_expansion_before_replaying_any_suffix() {
    let (mut current, mut position) = setup(5);
    append_valuation(&mut current, &mut position, 1, &"b".repeat(64));
    let before = current.checkpoint().unwrap();
    let mut target = capture(&current);
    let mut source = position.checkpoint().unwrap().0;
    let mut large: Value = serde_json::from_slice(&source).unwrap();
    large["controlled-expansion"] = json!("x".repeat(1024 * 1024));
    source = serde_json::to_vec(&large).unwrap();
    let reference = digest(&source);
    target["positions"][&reference] = large;
    let template = target["journal"][0].clone();
    for n in 2..=20 {
        let mut entry = template.clone();
        entry["command_id"] = json!(format!("large-{n}"));
        entry["payload"]["position_ref"] = json!(reference);
        entry["payload"]["intent"]["position_evidence"] = json!(reference);
        target["journal"].as_array_mut().unwrap().push(entry);
    }
    let (bytes, hash) = encode(&target);
    assert!(
        bytes.len() < 2 * 1024 * 1024,
        "controlled wire remains small"
    );
    // Independently serialize one full original command at a time, never an
    // expanded whole-history array, to prove the weighted guard really applies.
    let mut expanded = 0;
    for (index, entry) in target["journal"].as_array().unwrap().iter().enumerate() {
        let mut full = entry.clone();
        let r = full["payload"]
            .as_object_mut()
            .unwrap()
            .remove("position_ref")
            .unwrap();
        full["payload"]["position"] = target["positions"][r.as_str().unwrap()].clone();
        expanded += serde_json::to_vec(&full).unwrap().len() + usize::from(index != 0);
    }
    assert!(expanded > 16 * 1024 * 1024);
    replay_count();
    assert_eq!(
        extend(&mut current, &bytes, &hash).unwrap_err().0,
        "ACCOUNT_CHECKPOINT_BOUND"
    );
    assert_eq!(
        replay_count(),
        0,
        "complete dictionary/expansion validation precedes every command"
    );
    assert_eq!(current.checkpoint().unwrap(), before);
}

// The implementation patch switches this direct owning-history test to the
// explicit borrowed query; its expected values stay actual original commands.
fn borrowed_valuation_intents(owner: &Manager) -> impl Iterator<Item = &Value> {
    owner.valuation_intents()
}
#[test]
fn valuation_intents_borrow_original_commands_at_both_checkpoint_formats() {
    for version in [4, 5] {
        let (mut owner, mut position) = setup(version);
        assert_eq!(borrowed_valuation_intents(&owner).count(), 0);
        for n in 1..=2 {
            append_valuation(&mut owner, &mut position, n, &"b".repeat(64));
        }
        let original = owner.checkpoint().unwrap();
        let copied = owner.clone();
        for actual in [&owner, &copied] {
            let expected: Vec<_> = actual
                .state
                .journal
                .iter()
                .filter(|command| command["op"] == "VALUATION")
                .map(|command| &command["payload"]["intent"])
                .collect();
            let borrowed: Vec<_> = borrowed_valuation_intents(actual).collect();
            assert_eq!(borrowed, expected);
            assert_eq!(borrowed.len(), 2);
            for (got, original) in borrowed.into_iter().zip(expected) {
                assert!(std::ptr::eq(got, original));
            }
        }
        assert_eq!(owner.checkpoint().unwrap(), original);
        let mut restored = setup(version).0;
        restored.restore(&original.0, &original.1).unwrap();
        assert_eq!(
            borrowed_valuation_intents(&restored).collect::<Vec<_>>(),
            borrowed_valuation_intents(&owner).collect::<Vec<_>>()
        );
        assert_eq!(restored.checkpoint().unwrap(), original);
    }
}
