use crate::{Effect, Manager, digest};
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../../test-data/margin/common-v1.json")).unwrap()
}

fn checked_checkpoint(owner: &Manager) -> Value {
    let original = owner.checkpoint();
    assert_eq!(owner.checkpoint_digest(), digest(&original));
    original
}

fn checked_apply(owner: &mut Manager, command: &Value) -> Effect {
    let before = checked_checkpoint(owner);
    let effect = owner.apply(command).unwrap();
    let after = checked_checkpoint(owner);
    assert_eq!(
        effect.replay_input(),
        json!({
            "schema_version": 1, "config": before["config"], "capacity": before["capacity"],
            "before_hash": digest(&before), "command": command, "after_hash": digest(&after),
        })
    );
    assert_eq!(
        after["records"].as_array().unwrap().len(),
        before["records"].as_array().unwrap().len() + 1
    );
    effect
}

#[test]
fn v1_digest_distinguishes_equal_states_and_preserves_history_on_budget_failure() {
    let fixture = fixture();
    let mut owner = Manager::new(fixture["config"].clone(), 16).unwrap();
    assert_eq!(checked_checkpoint(&owner)["schema_version"], 1);
    checked_apply(&mut owner, &fixture["reserve"]);
    let mut fork = owner.clone();
    let mut reserve = fixture["reserve"].clone();
    reserve["id"] = json!("command-2");
    reserve["source_order"] = json!("order-2");
    reserve["scope"]["request"] = json!("request-2");
    reserve["source_ref"] = json!("source-2");
    reserve["time"] = json!(2);
    checked_apply(&mut owner, &reserve);
    let history = checked_checkpoint(&owner);
    reserve["source_ref"] = json!("source-x");
    checked_apply(&mut fork, &reserve);
    assert_eq!(history["states"], checked_checkpoint(&fork)["states"]);
    assert_ne!(owner.checkpoint_digest(), fork.checkpoint_digest());

    // 每个三单位预留占用八条历史预算，第三笔在候选状态形成后拒绝。
    reserve["id"] = json!("command-3");
    reserve["source_order"] = json!("order-3");
    reserve["scope"]["request"] = json!("request-3");
    reserve["source_ref"] = json!("source-3");
    reserve["time"] = json!(3);
    assert_eq!(
        owner.apply(&reserve).unwrap_err().0,
        "MARGIN_ADMISSION_CAPACITY"
    );
    assert_eq!(checked_checkpoint(&owner), history);
}

fn mark(owner: &Manager, fill: &Value, time: u64, maintenance: &str) -> Value {
    let previous = owner
        .snapshot(fill["reservation"].as_str().unwrap())
        .unwrap();
    let mut command = fill.clone();
    command["schema_version"] = json!(2);
    command["action"] = json!("MARK_MAINTENANCE");
    command["source_trade"] = Value::Null;
    command["amount"] = json!("0.00");
    command["id"] = json!(format!("mark-{time}"));
    command["source_ref"] = json!(format!("source-{time}"));
    command["time"] = json!(time);
    command["maintenance"] = json!(maintenance);
    command["expected_version"] = previous["version"].clone();
    command["before_hash"] = json!(digest(&previous));
    command
}

fn check_mark_history(owner: &Manager, fill: &Value) {
    let prefix = checked_checkpoint(owner);
    assert_eq!(prefix["schema_version"], 2);
    let mut marked = owner.clone();
    let first = mark(&marked, fill, 3, "0.03");
    let original = checked_apply(&mut marked, &first);
    let second = mark(&marked, fill, 4, "0.04");
    checked_apply(&mut marked, &second);
    let history = checked_checkpoint(&marked);
    let mut restored = Manager::new(history["config"].clone(), 512).unwrap();
    let empty = checked_checkpoint(&restored);
    let mut altered = history.clone();
    altered["records"][2]["result"]["source_ref"] = json!("changed");
    assert!(restored.restore(&altered, &digest(&altered)).is_err());
    assert_eq!(checked_checkpoint(&restored), empty);
    restored.restore(&history, &digest(&history)).unwrap();
    assert_eq!(checked_checkpoint(&restored), history);

    let next = mark(&marked, fill, 5, "0.01");
    let expected = checked_apply(&mut marked, &next);
    let actual = checked_apply(&mut restored, &next);
    assert_eq!(actual.replay_input(), expected.replay_input());
    let final_history = checked_checkpoint(&marked);
    assert_eq!(checked_checkpoint(&restored), final_history);
    let repeated = restored.apply(&first).unwrap();
    assert_eq!(repeated.record(), original.record());
    assert_eq!(repeated.replay_input(), original.replay_input());
    assert_eq!(checked_checkpoint(&restored), final_history);
    assert_eq!(checked_checkpoint(owner), prefix);
}

fn minute_config(sample: &Value) -> Value {
    let mut config = sample["config"].clone();
    config["minute_input_pin"] = json!("c".repeat(64));
    config["observation_capacity"] = json!(512);
    config["entry_profile"] = json!("LINEAR_NETTING_CROSS");
    config["model_notional_limit"] = Value::Null;
    config
}

#[test]
fn paged_margin_requires_the_frozen_minute_context() {
    let config = minute_config(&fixture());
    for field in [
        "observation_capacity",
        "entry_profile",
        "model_notional_limit",
    ] {
        let mut invalid = config.clone();
        invalid.as_object_mut().unwrap().remove(field);
        assert!(Manager::new(invalid, 512).is_err(), "{field}");
    }
    for (field, value) in [
        ("minute_input_pin", json!("F".repeat(64))),
        ("minute_input_pin", json!("f".repeat(63))),
        ("minute_input_pin", json!("x".repeat(64))),
        ("observation_capacity", json!(511)),
        ("runtime_kind", json!("SIM")),
    ] {
        let mut invalid = config.clone();
        invalid[field] = value;
        assert!(Manager::new(invalid, 512).is_err(), "{field}");
    }
    assert!(Manager::new(config.clone(), 511).is_err());
}

#[test]
fn minute_margin_keeps_one_history_across_pages_and_replays_the_513th_mark() {
    let sample = fixture();
    let config = minute_config(&sample);
    let mut owner = Manager::new(config.clone(), 512).unwrap();
    let empty = checked_checkpoint(&owner);
    assert_eq!(empty["schema_version"], 3);
    assert_eq!(empty["records"], json!([]));

    // 同一条历史交给仍有显式额度的 V2，确认只有冻结分钟进入分页。
    let mut explicit = config.clone();
    explicit.as_object_mut().unwrap().remove("minute_input_pin");
    let mut limited = Manager::new(explicit, 512).unwrap();
    assert_eq!(checked_checkpoint(&limited)["schema_version"], 2);
    // 受控时钟下三单位全部成交。预留、成交与逐次变动的维护额共用同一页序。
    limited.apply(&sample["reserve"]).unwrap();
    let initial = owner.apply(&sample["reserve"]).unwrap().record()["after"].clone();
    let mut fill = sample["reserve"].clone();
    fill["reservation"] = initial["id"].clone();
    fill["action"] = json!("OCCUPY");
    fill["id"] = json!("fill-2");
    fill["source_trade"] = json!("trade-2");
    fill["source_ref"] = json!("source-2");
    fill["time"] = json!(2);
    fill["maintenance"] = json!("0.02");
    fill["expected_version"] = initial["version"].clone();
    fill["before_hash"] = json!(digest(&initial));
    owner.apply(&fill).unwrap();
    limited.apply(&fill).unwrap();
    let next = |owner: &Manager, time: u64| {
        let mut command = mark(
            owner,
            &fill,
            time,
            if time.is_multiple_of(2) {
                "0.04"
            } else {
                "0.03"
            },
        );
        command["marked_unit_notional"] = json!(if time.is_multiple_of(2) { "4" } else { "3" });
        command
    };
    let first = next(&owner, 3);
    let repeated = owner.apply(&first).unwrap();
    limited.apply(&first).unwrap();
    for time in 4..=512 {
        let command = next(&owner, time);
        owner.apply(&command).unwrap();
        limited.apply(&command).unwrap();
    }
    let full = checked_checkpoint(&owner);
    assert_eq!(full["records"].as_array().unwrap().len(), 1);
    assert_eq!(full["records"][0].as_array().unwrap().len(), 512);
    let command = next(&owner, 513);
    let edge = owner.apply(&command).unwrap();
    limited.apply(&command).unwrap();
    assert_eq!(edge.replay_input()["before_hash"], digest(&full));
    assert_eq!(
        edge.replay_input()["after_hash"],
        digest(&checked_checkpoint(&owner))
    );
    let command = next(&owner, 514);
    owner.apply(&command).unwrap();
    limited.apply(&command).unwrap();
    assert!(!owner.observation_capacity_reached());
    assert!(limited.observation_capacity_reached());
    let command = next(&owner, 515);
    assert_eq!(
        limited.apply(&command).unwrap_err().0,
        "MARGIN_OBSERVATION_HISTORY_LIMIT"
    );
    let last = owner.apply(&command).unwrap();
    let history = checked_checkpoint(&owner);
    let pages = history["records"].as_array().unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].as_array().unwrap().len(), 512);
    assert_eq!(pages[1].as_array().unwrap().len(), 3);
    assert_eq!(pages[1][2]["result"], last.record());
    assert!(
        owner
            .records()
            .eq(pages.iter().flat_map(|p| p.as_array().unwrap()))
    );
    assert_eq!(
        owner.records().nth(1).unwrap()["command"]["action"],
        "OCCUPY"
    );
    assert_eq!(last.replay_input()["after_hash"], digest(&history));
    assert_eq!(last.record()["after"]["maintenance"], "0.03");
    assert!(last.record()["after"].get("observation_gap").is_none());

    let mut restored = Manager::new(config.clone(), 512).unwrap();
    restored.restore(&history, &digest(&history)).unwrap();
    assert_eq!(checked_checkpoint(&restored), history);
    let duplicate = restored.apply(&first).unwrap();
    assert_eq!(duplicate.record(), repeated.record());
    assert_eq!(duplicate.replay_input(), repeated.replay_input());
    let mut alias = next(&restored, 516);
    alias["source_ref"] = first["source_ref"].clone();
    assert_eq!(restored.apply(&alias).unwrap_err().0, "MARGIN_SOURCE_ALIAS");
    let mut conflict = first.clone();
    conflict["source_ref"] = json!("changed");
    assert_eq!(
        restored.apply(&conflict).unwrap_err().0,
        "MARGIN_INSTRUCTION_CONFLICT"
    );
    assert_eq!(checked_checkpoint(&restored), history);

    // 保留原履约预算。已有两条履约记录、三单位待平及一条预留释放，
    // 新增 252 单位恰好占满 512 条，增加一个单位须拒绝。
    let mut reserve = sample["reserve"].clone();
    reserve["id"] = json!("second");
    reserve["source_order"] = json!("order-2");
    reserve["scope"]["request"] = json!("request-2");
    reserve["source_ref"] = json!("new-source");
    reserve["time"] = json!(516);
    reserve["quantity"] = json!("253");
    assert_eq!(
        restored.apply(&reserve).unwrap_err().0,
        "MARGIN_ADMISSION_CAPACITY"
    );
    assert_eq!(restored.checkpoint_digest(), digest(&history));
    reserve["quantity"] = json!("252");
    restored.apply(&reserve).unwrap();
    assert_eq!(restored.checkpoint_digest(), digest(&restored.checkpoint()));
    assert_eq!(checked_checkpoint(&owner), history);

    let reject = |change: fn(&mut Value)| {
        let mut altered = history.clone();
        change(&mut altered);
        let mut receiver = Manager::new(config.clone(), 512).unwrap();
        assert!(receiver.restore(&altered, &digest(&altered)).is_err());
        assert_eq!(checked_checkpoint(&receiver), empty);
    };
    reject(|v| v["config"]["minute_input_pin"] = json!("d".repeat(64)));
    reject(|v| v["records"][1][0]["result"]["source_ref"] = json!("changed"));
    reject(|v| v["records"].as_array_mut().unwrap().swap(0, 1));
    reject(|v| {
        // 行序不变，仅移动分页点。
        let row = v["records"][0].as_array_mut().unwrap().pop().unwrap();
        v["records"][1].as_array_mut().unwrap().insert(0, row);
    });
    reject(|v| v["records"].as_array_mut().unwrap().push(json!([])));
    reject(|v| {
        let row = v["records"][0][511].take();
        v["records"][0][511] = v["records"][1][0].take();
        v["records"][1][0] = row;
    });
}

#[test]
fn signed_net_legs_release_minor_units_and_restore_the_final_remainder() {
    let fixture = fixture();
    let mut config = fixture["config"].clone();
    config["observation_capacity"] = json!(8);
    config["entry_profile"] = json!("LINEAR_NETTING_CROSS");

    for side in ["LONG", "SHORT"] {
        let mut owner = Manager::new(config.clone(), 512).unwrap();
        let mut reserve = fixture["reserve"].clone();
        reserve["position_side"] = json!(side);
        reserve["quantity"] = json!("3");
        reserve["amount"] = json!("0.05");
        let entered = checked_apply(&mut owner, &reserve);
        let reservation = entered.record()["after"]["id"].as_str().unwrap().to_owned();
        let use_margin = |owner: &Manager,
                          time: u64,
                          kind: &str,
                          order: &Value,
                          quantity: &str,
                          amount: &str,
                          maintenance: &str| {
            let previous = owner.snapshot(&reservation).unwrap();
            let mut input = reserve.clone();
            input["id"] = json!(format!("margin-{time}"));
            input["reservation"] = json!(reservation);
            input["source_order"] = order.clone();
            input["source_trade"] = json!(format!("trade-{time}"));
            input["source_ref"] = json!(format!("source-{time}"));
            input["time"] = json!(time);
            input["action"] = json!(kind);
            input["quantity"] = json!(quantity);
            input["amount"] = json!(amount);
            input["maintenance"] = json!(maintenance);
            input["expected_version"] = previous["version"].clone();
            input["before_hash"] = json!(digest(&previous));
            input
        };
        let fill = use_margin(
            &owner,
            2u64,
            "OCCUPY",
            &reserve["source_order"],
            "3",
            "0.05",
            "0.02",
        );
        checked_apply(&mut owner, &fill);
        check_mark_history(&owner, &fill);
        for (time, released, occupied) in [
            (3, "0.02", "0.03"),
            (4, "0.02", "0.01"),
            (5, "0.01", "0.00"),
        ] {
            let quote = owner.release_quote(&reservation, "1").unwrap();
            assert_eq!(quote["amount"], released);
            let close = use_margin(
                &owner,
                time,
                "RELEASE_OCCUPIED",
                &json!("close-order"),
                "1",
                released,
                quote["maintenance"].as_str().unwrap(),
            );
            checked_apply(&mut owner, &close);
            assert_eq!(owner.snapshot(&reservation).unwrap()["occupied"], occupied);
        }
        let flat = owner.snapshot(&reservation).unwrap();
        assert_eq!(flat["entry_maintenance"], "0.00");
        assert_eq!(flat["maintenance"], "0.00");
        assert_eq!(flat["released"], "0.05");
        let checkpoint = checked_checkpoint(&owner);
        let mut restored = Manager::new(config.clone(), 512).unwrap();
        restored.restore(&checkpoint, &digest(&checkpoint)).unwrap();
        assert_eq!(checked_checkpoint(&restored), checkpoint);
    }
}
