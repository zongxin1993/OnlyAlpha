//! 受控空仓、递增模拟纳秒。每次估值都引用当时的连续 Position 原件。
use crate::{
    Manager, Status, digest,
    extension_tests::{append_valuation, command, reserve, setup},
    model::hash,
};
use onlyalpha_domain::time::OnlyTimestamp;
use serde_json::{Value, json};
use std::sync::Arc;

fn advance(account: &mut Manager, position: &mut onlyalpha_position::Manager, n: u64) {
    // 第 2 个 Position 原件由 append_valuation 写入已核验的平仓快照。
    if n != 2 {
        position
            .apply(&command(n, "TICK", json!({"schema_version":1})))
            .unwrap();
    }
    append_valuation(account, position, n, &"b".repeat(64));
}

#[test]
fn g13_segment_extension_cold_restore_and_performance_use_exact_prefixes() {
    let (mut owner, mut position) = setup(6);
    let mut extended = owner.clone();
    let mut snapshots = vec![owner.snapshot()];
    for n in 1..=65 {
        advance(&mut owner, &mut position, n);
        snapshots.push(owner.snapshot());
        if n >= 63 {
            let (record, digest) = owner.checkpoint_record().unwrap();
            if n == 64 {
                extended.restore_record_extension(&record, &digest).unwrap();
            } else {
                extended
                    .restore_exact_extension(&owner.checkpoint().unwrap().0, &digest)
                    .unwrap();
            }
            assert_eq!(extended.checkpoint().unwrap(), owner.checkpoint().unwrap());
            assert!(extended.restore_record_extension(&record, &digest).is_err());
            assert_eq!(extended.checkpoint().unwrap(), owner.checkpoint().unwrap());
        }
    }
    let (record, expected) = owner.checkpoint_record().unwrap();
    assert_eq!(record["schema_version"], 6);
    assert!(record.get("journal").is_none());
    let key = owner.config["position_configuration"].as_str().unwrap();
    assert_eq!(record["positions"].as_object().unwrap().len(), 1);
    for history in [&record["segments"], &record["positions"][key]["segments"]] {
        assert_eq!(history.as_array().unwrap().len(), 2);
        assert_eq!(history[0]["records"].as_array().unwrap().len(), 64);
        assert_eq!(history[1]["previous"], history[0]["digest"]);
        assert_eq!(history[1]["first"], 65);
        assert_eq!(history[1]["last"], 65);
    }
    let (bytes, _) = owner.checkpoint().unwrap();
    let mut cold = setup(6).0;
    cold.restore(&bytes, &expected).unwrap();
    assert_eq!(cold.state(), owner.state());
    assert_eq!(cold.valuation_intents().count(), 65);
    let originals = cold
        .checkpoint_commands(&record, &expected, &cold.snapshot())
        .unwrap();
    assert_eq!(originals.len(), 65);
    for (index, (command, receipt)) in originals.iter().enumerate() {
        assert_eq!(receipt, &hash(command));
        let payload = &command["payload"];
        assert!(payload.get("position").is_none());
        assert_eq!(payload["position_ref"]["last"], index + 1);
        assert_eq!(
            payload["position_ref"]["checkpoint"],
            payload["intent"]["position_evidence"]
        );
    }
    let time = OnlyTimestamp::from_unix_nanos(0.into());
    let report = cold.performance(&time).unwrap();
    let performance = report.record();
    assert_eq!(performance["timeline"].as_array().unwrap().len(), 66);
    assert_eq!(performance["summary"]["final_equity"], "100.00");
    assert_eq!(performance["account_checkpoint"], expected);
    let timeline = &performance["timeline"];
    for (i, snapshot) in snapshots.iter().enumerate() {
        assert_eq!(&timeline[i]["snapshot"], snapshot);
        if i > 0 {
            assert_eq!(timeline[i]["cause"], originals[i - 1].1);
            assert_eq!(
                timeline[i]["provenance"]["command"],
                originals[i - 1].0["command_id"]
            );
        }
    }
    assert_eq!(owner.performance(&time).unwrap(), report);
    advance(&mut cold, &mut position, 66);
    advance(&mut owner, &mut position.clone(), 67);
    assert_ne!(cold.checkpoint().unwrap(), owner.checkpoint().unwrap());
    assert_eq!(extended.checkpoint().unwrap(), (bytes, expected));
}

fn check_valuation_command_limits() {
    let (mut owner, position) = setup(6);
    let intent = json!({"schema_version":1,"valuation":"估值-\\\"","version":1,
        "economic_version":0,"position_evidence":position.checkpoint().unwrap().1,
        "time":11,"marks":[]});
    let effect = position.value(&intent).unwrap();
    let mut original = command(11, "VALUATION", json!(""));
    let limit = crate::finite::MAX_COMMAND;
    let padding = limit - onlyalpha_json::compact_len(&original);
    let before = owner.checkpoint6().unwrap();
    let too_deep = (0..crate::finite::ITEM_LIMITS.max_depth)
        .fold(Value::Null, |inner, _| Value::Array(vec![inner]));
    for invalid in [
        json!("x".repeat(padding + 1)),
        json!({"$serde_json::private::Number":"12"}),
        too_deep,
    ] {
        original["payload"] = invalid;
        assert_eq!(
            owner.apply_valuation(&original, &effect).unwrap_err().0,
            "ACCOUNT_TECHNICAL_COMMAND_LIMIT"
        );
        assert_eq!(owner.checkpoint6().unwrap(), before);
    }

    // 额外字段仅用于区分替换后先触及的字节限制与随后的封闭字段校验。
    let mut exact = command(11, "VALUATION", effect.replay_input());
    let mut padded = exact.clone();
    padded["extra"] = json!("");
    let room = limit - onlyalpha_json::compact_len(&padded);
    padded["payload"] = Value::Null;
    for (size, code) in [
        (room, "ACCOUNT_FIELDS_INVALID"),
        (room + 1, "ACCOUNT_TECHNICAL_COMMAND_LIMIT"),
    ] {
        padded["extra"] = json!("x".repeat(size));
        assert!(onlyalpha_json::compact_len(&padded) < limit);
        assert_eq!(owner.apply_valuation(&padded, &effect).unwrap_err().0, code);
        assert_eq!(owner.checkpoint6().unwrap(), before);
    }

    // 原件恰好达到上限。实际回执和业务别名都应绑定替换后的 Position 原件。
    original["payload"] = json!("x".repeat(padding));
    assert_eq!(onlyalpha_json::compact_len(&original), limit);
    let outcome = owner.apply_valuation(&original, &effect).unwrap();
    assert_eq!(outcome.status, Status::Applied);
    assert_eq!(outcome.fact.unwrap()["cause"], original["cause"]);
    assert_eq!(*owner.state.journal[0], exact);
    assert_eq!(owner.journal_bytes, onlyalpha_json::compact_len(&exact));
    assert_eq!(owner.state()["receipts"]["command-11"], hash(&exact));
    let accepted = owner.checkpoint().unwrap();
    assert_eq!(
        owner.apply_valuation(&exact, &effect).unwrap().status,
        Status::Duplicate
    );
    assert_eq!(owner.checkpoint().unwrap(), accepted);
    exact.as_object_mut().unwrap().remove("command_id");
    let alias = onlyalpha_json::compact_text(&json!(["valuation", intent["valuation"]]));
    assert_eq!(owner.state()["semantic"][alias.as_str()], hash(&exact));
    let mut cold = setup(6).0;
    cold.restore(&accepted.0, &accepted.1).unwrap();
    assert_eq!(cold.checkpoint().unwrap(), accepted);
}

// 重新封段、重算外层摘要后，语义篡改依然必须失败。
pub(super) fn seal(segments: &mut Value) -> Value {
    let mut previous = Value::Null;
    for segment in segments.as_array_mut().unwrap() {
        segment["previous"] = previous;
        let size: usize = segment["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| onlyalpha_json::compact_len(&entry[2]))
            .sum();
        segment["record_bytes"] = json!(size);
        let unsigned = onlyalpha_json::compact_without_root_member(segment, "digest").unwrap();
        previous = json!(digest(&unsigned));
        segment["digest"] = previous.clone();
    }
    previous
}

#[test]
fn g14_resealed_history_reference_and_receipt_corruption_is_atomic() {
    let (mut owner, mut position) = setup(6);
    advance(&mut owner, &mut position, 1);
    let before = owner.checkpoint().unwrap();
    let prior = owner.checkpoint6().unwrap();
    let unchanged = |owner: &Manager, fault: &str| {
        // 同查实际持有的原件与已缓存的规范字节，避免缓存掩盖部分写入。
        assert_eq!(owner.checkpoint6().unwrap(), prior, "{fault}");
        assert_eq!(owner.checkpoint().unwrap(), before, "{fault}");
    };
    let mut target = owner.clone();
    advance(&mut target, &mut position, 2);
    let (two, two_expected) = target.checkpoint_record().unwrap();
    for n in 3..=65 {
        advance(&mut target, &mut position, n);
    }
    let (good, expected) = target.checkpoint_record().unwrap();
    let key = target.config["position_configuration"].as_str().unwrap();
    for (fault, code) in [
        ("missing", "ACCOUNT_HISTORY_SEGMENT_CHAIN"),
        ("missing_tail", "ACCOUNT_CHECKPOINT_RECEIPTS"),
        ("missing_position_tail", "ACCOUNT_POSITION_COVERAGE"),
        ("order", "ACCOUNT_HISTORY_SEGMENT_CHAIN"),
        ("repeated", "ACCOUNT_HISTORY_SEGMENT_CHAIN"),
        ("gap", "ACCOUNT_HISTORY_SEGMENT_CHAIN"),
        ("version", "ACCOUNT_CHECKPOINT_STATE"),
        ("runtime", "ACCOUNT_HISTORY_RECORD"),
        ("position", "POSITION_VALUATION_SOURCE"),
        ("coverage", "ACCOUNT_POSITION_COVERAGE"),
        ("state_version", "ACCOUNT_POSITION_REFERENCE"),
        ("rewound_dictionary", "POSITION_VALUATION_SOURCE"),
        ("prefix", "ACCOUNT_POSITION_REFERENCE_CONFLICT"),
        ("lineage", "ACCOUNT_POSITION_REFERENCE_CONFLICT"),
        ("checkpoint", "POSITION_VALUATION_SOURCE"),
        ("ownership", "ACCOUNT_POSITION_CONFIGURATION"),
        ("dictionary", "ACCOUNT_POSITION_DICTIONARY"),
        ("head", "ACCOUNT_HISTORY_HEAD"),
        ("receipt", "ACCOUNT_CHECKPOINT_STATE"),
        ("state", "ACCOUNT_CHECKPOINT_STATE"),
        ("unknown", "COMPONENT_CHECKPOINT_SCHEMA"),
    ] {
        let original = if fault == "rewound_dictionary" {
            &two
        } else {
            &good
        };
        let mut bad = original.as_ref().clone();
        match fault {
            "missing" => {
                bad["segments"].as_array_mut().unwrap().remove(0);
            }
            "missing_tail" => {
                bad["segments"].as_array_mut().unwrap().remove(1);
            }
            "missing_position_tail" => {
                bad["positions"][key]["segments"]
                    .as_array_mut()
                    .unwrap()
                    .remove(1);
            }
            "order" => bad["segments"].as_array_mut().unwrap().swap(0, 1),
            "repeated" => bad["segments"][1] = bad["segments"][0].clone(),
            "gap" => bad["segments"][1]["first"] = json!(66),
            "version" => bad["segments"][0]["records"][1][1] = json!(9),
            "runtime" => bad["segments"][0]["records"][0][0] = json!(1),
            "position" => {
                bad["positions"][key]["segments"][0]["records"][0][2]["cause"] =
                    json!("e".repeat(64))
            }
            "coverage" => bad["positions"][key]["last"] = json!(64),
            "state_version" | "rewound_dictionary" | "prefix" | "checkpoint" | "lineage" => {
                if fault == "rewound_dictionary" {
                    // 字典原件、last 和前缀一起退回真实的第一版，绕过单纯的覆盖数检查。
                    assert_eq!(bad["positions"][key]["last"], 2);
                    bad["positions"][key] = prior["positions"][key].clone();
                    assert_eq!(bad["positions"][key]["last"], 1);
                }
                let command = &mut bad["segments"][0]["records"][1][2];
                assert_eq!(command["command_id"], "command-12");
                let reference = &mut command["payload"]["position_ref"];
                assert_eq!(reference["last"], 2);
                assert_eq!(reference["state_version"], 2);
                match fault {
                    "state_version" => reference["state_version"] = json!(1),
                    "rewound_dictionary" => {
                        // 仍保留第二次估值的 checkpoint 和 position_evidence。
                        reference["last"] = json!(1);
                        reference["state_version"] = json!(1);
                        reference["prefix"] = prior["positions"][key]["prefix"].clone();
                    }
                    "checkpoint" => {
                        reference["checkpoint"] = json!("0".repeat(64));
                        command["payload"]["intent"]["position_evidence"] = json!("0".repeat(64));
                    }
                    "lineage" => reference["trade_lineage"] = json!("0".repeat(64)),
                    _ => reference["prefix"] = json!("0".repeat(64)),
                }
                let updated = hash(command);
                let semantic = crate::manager::command_semantic(command).unwrap();
                let alias = onlyalpha_json::compact_text(&json!([
                    "valuation",
                    command["payload"]["intent"]["valuation"]
                ]));
                bad["state"]["receipts"]["command-12"] = json!(updated);
                *bad["state"]["semantic"].get_mut(alias.as_str()).unwrap() = json!(semantic);
            }
            "ownership" => bad["positions"][key]["config"]["account"] = json!("other"),
            "dictionary" => bad["positions"][&"c".repeat(64)] = bad["positions"][key].clone(),
            "head" => {}
            "receipt" => bad["state"]["receipts"]["command-12"] = json!("a".repeat(64)),
            "state" => bad["state"]["snapshot"]["cash"] = json!("101.00"),
            "unknown" => bad["extra"] = json!(true),
            _ => unreachable!(),
        }
        seal(&mut bad["positions"][key]["segments"]);
        bad["head"] = seal(&mut bad["segments"]);
        if fault == "head" {
            bad["head"] = Value::Null;
        }
        let outer = hash(&bad);
        assert_eq!(
            owner.restore_record(&bad, &outer).unwrap_err().0,
            code,
            "cold {fault}"
        );
        unchanged(&owner, fault);
        assert_eq!(
            owner.restore_record_extension(&bad, &outer).unwrap_err().0,
            code,
            "extension {fault}"
        );
        unchanged(&owner, fault);
    }
    assert_eq!(
        owner.restore_record(&good, &"a".repeat(64)).unwrap_err().0,
        "ACCOUNT_CHECKPOINT_DIGEST"
    );
    unchanged(&owner, "digest");
    let (bytes, _) = target.checkpoint().unwrap();
    let trailing = format!("{good} ");
    let duplicate = format!("{{\"schema_version\":6,{}", &good.to_string()[1..]);
    for (fault, input) in [
        ("truncated", &bytes[..bytes.len() - 1]),
        ("trailing", trailing.as_bytes()),
        ("duplicate", duplicate.as_bytes()),
    ] {
        let outer = digest(input);
        assert_eq!(
            owner.restore(input, &outer).unwrap_err().0,
            "ACCOUNT_CHECKPOINT_CONTEXT_OR_CANONICAL",
            "cold {fault}"
        );
        unchanged(&owner, fault);
        assert_eq!(
            owner.restore_exact_extension(input, &outer).unwrap_err().0,
            "ACCOUNT_CHECKPOINT_CONTEXT_OR_CANONICAL",
            "extension {fault}"
        );
        unchanged(&owner, fault);
    }
    let mut cold = setup(6).0;
    cold.restore_record(&two, &two_expected).unwrap();
    assert_eq!(cold.checkpoint6().unwrap(), *two);
    cold.restore(&bytes, &expected).unwrap();
    assert_eq!(cold.checkpoint().unwrap(), target.checkpoint().unwrap());
    let mut extended = owner.clone();
    extended.restore_exact_extension(&bytes, &expected).unwrap();
    assert_eq!(extended.checkpoint().unwrap(), target.checkpoint().unwrap());
    owner.restore_record_extension(&good, &expected).unwrap();
    assert_eq!(owner.state(), target.state());
}

#[test]
fn g13_exact_extension_rejects_an_independently_valid_fork_and_mixed_formats() {
    let (mut owner, mut position) = setup(6);
    append_valuation(&mut owner, &mut position, 1, &"b".repeat(64));
    let before = owner.checkpoint().unwrap();
    let (mut fork, mut other) = setup(6);
    append_valuation(&mut fork, &mut other, 1, &"c".repeat(64));
    append_valuation(&mut fork, &mut other, 2, &"b".repeat(64));
    let (record, expected) = fork.checkpoint_record().unwrap();
    setup(6).0.restore_record(&record, &expected).unwrap();
    assert!(owner.restore_record_extension(&record, &expected).is_err());
    for version in [4, 5] {
        let (mut old, mut conventional) = setup(version);
        append_valuation(&mut old, &mut conventional, 1, &"b".repeat(64));
        let (old_record, old_digest) = old.checkpoint_record().unwrap();
        assert!(old.restore_record(&record, &expected).is_err());
        assert!(owner.restore_record(&old_record, &old_digest).is_err());
        let intent = old.valuation_intents().next().unwrap().clone();
        let effect = conventional.value(&intent).unwrap();
        assert!(
            owner
                .apply_valuation(&command(11, "VALUATION", Value::Null), &effect)
                .is_err()
        );
    }
    assert_eq!(owner.checkpoint().unwrap(), before);
}

#[test]
fn g16_technical_capacity_and_version_overflow_never_install_a_candidate() {
    use crate::finite::check_reservation_index;
    check_valuation_command_limits();
    // 只对计数边界作算术检查，真实预留的跨页与重开另行核对。
    let max = 65_536;
    check_reservation_index(1, max - 2, max - 1).unwrap();
    check_reservation_index(1, max - 1, max).unwrap();
    check_reservation_index(1, max, max + 1).unwrap();
    assert_eq!(
        check_reservation_index(1, usize::MAX, 0).unwrap_err().0,
        "ACCOUNT_TECHNICAL_OVERFLOW"
    );
    assert_eq!(
        check_reservation_index(1, 1, 1).unwrap_err().0,
        "ACCOUNT_RESERVATION_ORDER_CONFLICT"
    );
    let (mut owner, _) = setup(6);
    let before = owner.checkpoint().unwrap();
    let mut normalized = reserve();
    normalized["payload"]["amount"] = json!("1.00");
    let size = onlyalpha_json::compact_len(&normalized);
    let mut applied = owner.clone();
    assert_eq!(applied.apply(&reserve()).unwrap().status, Status::Applied);
    assert_eq!(*applied.state.journal[0], normalized);
    assert_eq!(applied.journal_bytes, size);
    assert_eq!(applied.state()["receipts"]["command-20"], hash(&normalized));
    let limit = 128 << 20;
    // 只在准入读路径注入受控计数，绝不把伪造的字节数用作可恢复的原件。
    for next in [4 * 1024 * 1024 + 1, limit - 1, limit, limit + 1, usize::MAX] {
        owner.journal_bytes = next - size;
        owner.check_new_reservation_capacity(&reserve()).unwrap();
        assert_eq!(owner.checkpoint().unwrap(), before);
    }
    owner.journal_bytes = 0;
    let credit = command(
        1,
        "CASH_CHANGE",
        json!({"schema_version":1,"change":"deposit","source_fact":"source","kind":"DEPOSIT","amount":"1.00"}),
    );
    // 已有一笔真实命令时，先加分隔符就会溢出。可表示的累计量已在上方单独核对。
    let mut overflow = owner.clone();
    assert_eq!(overflow.apply(&credit).unwrap().status, Status::Applied);
    let original = overflow.checkpoint6().unwrap();
    overflow.journal_bytes = usize::MAX;
    for error in [
        overflow
            .check_new_reservation_capacity(&reserve())
            .unwrap_err(),
        overflow.apply(&reserve()).unwrap_err(),
    ] {
        assert_eq!(error.0, "ACCOUNT_TECHNICAL_OVERFLOW");
    }
    assert_eq!(overflow.journal_bytes, usize::MAX);
    assert_eq!(overflow.checkpoint6().unwrap(), original);

    owner.state.economic_version = u64::MAX;
    let untouched = owner.state();
    assert_eq!(
        owner.apply(&credit).unwrap_err().0,
        "ACCOUNT_ECONOMIC_VERSION_OVERFLOW"
    );
    assert_eq!(owner.state(), untouched);
    assert!(owner.state.journal.is_empty());
}

fn hold(n: u64) -> Value {
    command(
        n,
        "RESERVE",
        json!({"schema_version":1,"reservation":format!("hold-{n}"),
            "order":format!("order-{n}"),"amount":"1.00"}),
    )
}

#[test]
fn terminal_reservations_keep_order_ownership_across_pages_and_replay() {
    let mut owner = setup(6).0;
    let release = |n, id: &str, outcome: &str| {
        command(
            n,
            "RELEASE",
            json!({"schema_version":1,"reservation":id,"outcome":outcome}),
        )
    };
    let stage = |n, id: &str, name: &str| {
        command(
            n,
            "STAGE",
            json!({"schema_version":1,"reservation":id,"stage":name}),
        )
    };
    let mut expected = json!({});
    for n in (1..=129).step_by(2) {
        let id = format!("hold-{n}");
        assert_eq!(owner.apply(&hold(n)).unwrap().status, Status::Applied);
        let end = release(n + 1, &id, "NOT_SENT");
        assert_eq!(owner.apply(&end).unwrap().status, Status::Applied);
        expected[&id] = json!({
            "order":format!("order-{n}"),"original":"1.00","consumed":"0.00",
            "remaining":"0.00","released":"1.00","sent":false,"acknowledged":false,
            "unknown":false,"cancel_pending":false,"terminal_outcome":"NOT_SENT"
        });
    }
    let id = "hold-131";
    for input in [
        hold(131),
        stage(132, id, "SUBMIT_UNKNOWN"),
        stage(133, id, "CANCEL_REQUESTED"),
        stage(134, id, "BROKER_ACKNOWLEDGED"),
        release(135, id, "UNKNOWN"),
    ] {
        assert_eq!(owner.apply(&input).unwrap().status, Status::Applied);
        assert_eq!(owner.snapshot()["reserved"], "1.00");
        assert!(owner.reservation(id).unwrap()["terminal_outcome"].is_null());
    }
    expected[id] = json!({
        "order":"order-131","original":"1.00","consumed":"0.00","remaining":"1.00",
        "released":"0.00","sent":true,"acknowledged":true,"unknown":true,
        "cancel_pending":true,"terminal_outcome":null
    });
    let original = owner.checkpoint().unwrap();
    let mut cold = setup(6).0;
    cold.restore(&original.0, &original.1).unwrap();
    for account in [&mut owner, &mut cold] {
        crate::model::RESERVATION_VISITS.with(|visits| visits.set(0));
        assert_eq!(account.snapshot()["withdrawable"], "99.00");
        assert_eq!(
            crate::model::RESERVATION_VISITS.with(|visits| visits.get()),
            1
        );
        assert_eq!(account.state()["reservations"], expected);
        for (rid, row) in expected.as_object().unwrap() {
            assert_eq!(&account.reservation(rid).unwrap(), row);
            let mut collision = hold(136);
            collision["payload"]["order"] = row["order"].clone();
            assert_eq!(
                account.apply(&collision).unwrap_err().0,
                "ACCOUNT_RESERVATION_ORDER_CONFLICT"
            );
        }
        assert!(account.reservation("hold-13x").is_none());
        for (input, code) in [
            (
                stage(136, "hold-1", "SUBMIT_UNKNOWN"),
                "ACCOUNT_RESERVATION_TERMINAL",
            ),
            (
                stage(136, "absent", "SUBMIT_UNKNOWN"),
                "ACCOUNT_RESERVATION_UNKNOWN",
            ),
            (
                release(136, "hold-1", "FAILED"),
                "ACCOUNT_TERMINAL_OUTCOME_CONFLICT",
            ),
            (
                release(136, id, "NOT_SENT"),
                "ACCOUNT_RELEASE_OUTCOME_UNPROVEN",
            ),
        ] {
            assert_eq!(account.apply(&input).unwrap_err().0, code);
        }
        let mut conflict = hold(136);
        conflict["payload"]["reservation"] = json!("hold-1");
        assert_eq!(account.apply(&conflict).unwrap().status, Status::Conflict);
        assert_eq!(account.apply(&hold(1)).unwrap().status, Status::Duplicate);
        assert_eq!(account.checkpoint().unwrap(), original);
    }
    let mut fork = owner.clone();
    let repeated = release(136, "hold-1", "NOT_SENT");
    assert_eq!(fork.apply(&repeated).unwrap().status, Status::Duplicate);
    assert_eq!(fork.snapshot(), owner.snapshot());
    assert_eq!(fork.state()["receipts"]["command-136"], hash(&repeated));
    assert!(Arc::ptr_eq(
        &owner.state.terminal_reservations,
        &fork.state.terminal_reservations
    ));
    assert_eq!(
        fork.apply(&release(137, id, "CANCELLED")).unwrap().status,
        Status::Applied
    );
    assert!(!Arc::ptr_eq(
        &owner.state.terminal_reservations,
        &fork.state.terminal_reservations
    ));
    assert!(Arc::ptr_eq(
        &owner.state.reservation_orders,
        &fork.state.reservation_orders
    ));
    assert_eq!(fork.snapshot()["reserved"], "0.00");
    assert_eq!(
        fork.reservation(id).unwrap()["terminal_outcome"],
        "CANCELLED"
    );
    // 新候选已封存原待撤预留，末态错绑仍不能污染原活动责任或共享的旧页。
    let (target, digest) = fork.checkpoint_record().unwrap();
    let mut altered = target.as_ref().clone();
    altered["state"]["reservations"]["hold-1"]["order"] = json!("order-131");
    assert_eq!(
        cold.restore_record_extension(&altered, &hash(&altered))
            .unwrap_err()
            .0,
        "ACCOUNT_CHECKPOINT_STATE"
    );
    assert_eq!(cold.checkpoint().unwrap(), original);
    assert_eq!(cold.state()["reservations"], expected);
    cold.restore_record_extension(&target, &digest).unwrap();
    assert_eq!(cold.checkpoint().unwrap(), fork.checkpoint().unwrap());
    assert_eq!(cold.apply(&repeated).unwrap().status, Status::Duplicate);
    assert_eq!(owner.checkpoint().unwrap(), original);
}

fn check_checkpoint4_backpressure() {
    // 同一已核对的经纪商快照使用不同命令号重报，只新增原回执。这样能单独触及
    // 旧配置的条数上限，不会先触及别名上限，也不用逐笔编码完整检查点。
    let mut owner = setup(4).0;
    let mut observation = command(
        1,
        "BROKER",
        json!({"schema_version":1,"snapshot":"opening","sequence":1,"basis_sequence":0,
            "quality":"VERIFIED","cash":"100.00","reserved":"0.00","trade_available":"100.00",
            "withdrawable":"100.00","equity":"100.00"}),
    );
    assert_eq!(owner.apply(&observation).unwrap().status, Status::Applied);
    for n in 2..=4095 {
        observation["command_id"] = json!(format!("command-{n}"));
        assert_eq!(owner.apply(&observation).unwrap().status, Status::Duplicate);
    }
    assert_eq!(owner.state.journal.len(), 4095);
    assert_eq!(owner.snapshot()["sequence"], 1);
    owner.check_new_reservation_capacity(&hold(4096)).unwrap();
    assert_eq!(owner.apply(&hold(4096)).unwrap().status, Status::Applied);
    assert_eq!(owner.snapshot()["reserved"], "1.00");
    assert!(owner.journal_bytes + onlyalpha_json::compact_len(&hold(4097)) < (4 << 20));
    for error in [
        owner
            .check_new_reservation_capacity(&hold(4097))
            .unwrap_err(),
        owner.apply(&hold(4097)).unwrap_err(),
    ] {
        assert_eq!(error.0, "ACCOUNT_JOURNAL_BOUND");
    }
    assert_eq!(owner.state.journal.len(), 4096);
    assert_eq!(owner.state.receipts.len(), 4096);
    let release = command(
        4098,
        "RELEASE",
        json!({"schema_version":1,"reservation":"hold-4096","outcome":"NOT_SENT"}),
    );
    assert_eq!(owner.apply(&release).unwrap().status, Status::Applied);
    assert_eq!(owner.state.journal.len(), 4097);
    assert_eq!(owner.snapshot()["reserved"], "0.00");
    assert_eq!(
        owner
            .check_new_reservation_capacity(&hold(4099))
            .unwrap_err()
            .0,
        "ACCOUNT_JOURNAL_BOUND"
    );
}

#[test]
fn g16_finite_reservation_preflight_has_no_4096_command_cutoff() {
    check_checkpoint4_backpressure();
    let mut owner = setup(6).0;
    let credit = |n| {
        command(
            n,
            "CASH_CHANGE",
            json!({"schema_version":1,"change":format!("cash-{n}"),
                "source_fact":format!("source-{n}"),"kind":"DEPOSIT","amount":"0.01"}),
        )
    };
    // 从原输入独立累计每笔回执与含逗号的规范长度，不借用待验日志生成答案。
    let mut receipts = serde_json::Map::new();
    let mut bytes = 0usize;
    let mut record = |input: &Value| {
        let encoded = serde_json::to_vec(input).unwrap();
        bytes += encoded.len() + usize::from(!receipts.is_empty());
        let id = input["command_id"].as_str().unwrap().to_owned();
        assert!(receipts.insert(id, json!(digest(&encoded))).is_none());
    };
    for n in 1..=4095 {
        let input = credit(n);
        assert_eq!(owner.apply(&input).unwrap().status, Status::Applied);
        record(&input);
    }
    for (n, reserved, available) in [
        (4096, "1.00", "139.95"),
        (4097, "2.00", "138.95"),
        (4098, "3.00", "137.95"),
    ] {
        let input = hold(n);
        assert_eq!(owner.state.journal.len(), n as usize - 1);
        owner.check_new_reservation_capacity(&input).unwrap();
        let outcome = owner.apply(&input).unwrap();
        assert_eq!(outcome.status, Status::Applied);
        let fact = outcome.fact.unwrap();
        assert_eq!(fact["sequence"], n);
        assert_eq!(fact["snapshot"]["economic_version"], 4095);
        assert_eq!(fact["snapshot"]["cash"], "140.95");
        assert_eq!(fact["snapshot"]["reserved"], reserved);
        assert_eq!(fact["snapshot"]["trade_available"], available);
        assert_eq!(fact["snapshot"]["withdrawable"], available);
        record(&input);
    }
    // 第 64 段末尾的预留跨段重报。新命令号保留新回执，不重复冻结或推进时间。
    let mut repeated = hold(4096);
    repeated["command_id"] = json!("repeated-4096");
    let snapshot = owner.snapshot();
    let outcome = owner.apply(&repeated).unwrap();
    assert_eq!(outcome.status, Status::Duplicate);
    assert!(outcome.fact.is_none());
    assert_eq!(owner.snapshot(), snapshot);
    record(&repeated);
    let (checkpoint, expected) = owner.checkpoint().unwrap();
    let mut cold = setup(6).0;
    cold.restore(&checkpoint, &expected).unwrap();
    let receipts = Value::Object(receipts);
    for account in [&mut owner, &mut cold] {
        let (reopened, _) = account.checkpoint_record().unwrap();
        assert_eq!(reopened["state"]["receipts"], receipts);
        assert_eq!(
            reopened["state"]["semantic"].as_object().unwrap().len(),
            8193
        );
        assert_eq!(reopened["segments"][63]["last"], 4096);
        assert_eq!(reopened["segments"][64]["first"], 4097);
        assert_eq!(reopened["segments"][64]["last"], 4099);
        assert_eq!(
            account
                .check_new_reservation_capacity(&hold(4096))
                .unwrap_err()
                .0,
            "ACCOUNT_NEW_RESERVATION_REQUIRED"
        );
        for input in [
            credit(1),
            credit(20),
            credit(4095),
            hold(4096),
            hold(4097),
            repeated.clone(),
        ] {
            let outcome = account.apply(&input).unwrap();
            assert_eq!(outcome.status, Status::Duplicate);
            assert!(outcome.fact.is_none());
        }
        let mut changed = hold(4096);
        changed["payload"]["amount"] = json!("2.00");
        assert_eq!(account.apply(&changed).unwrap().status, Status::Conflict);
        changed["command_id"] = json!("other");
        assert_eq!(account.apply(&changed).unwrap().status, Status::Conflict);
        assert_eq!(account.snapshot(), snapshot);
        assert_eq!(account.state.journal.len(), 4099);
        assert_eq!(account.journal_bytes, bytes);
        assert_eq!(account.state.receipts.record(), receipts);
        assert_eq!(account.checkpoint_record().unwrap().0, reopened);
    }
    assert_eq!(cold.checkpoint().unwrap(), (checkpoint, expected));
}
