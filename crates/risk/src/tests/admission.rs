use super::*;

fn owner(rule: Option<(&str, &str)>) -> Manager {
    let mut settings = config();
    settings["admission_limits"] = json!({"schema_version":1,"kind":"NO_CUMULATIVE_LIMIT"});
    if let Some((kind, limit)) = rule {
        settings["clusters"]["c"]["rules"] = json!([{
            "schema_version":1,"id":"explicit","scope":"CLUSTER","order":1,
            "mode":"ENFORCING","kind":kind,"limit":limit
        }]);
    }
    Manager::new_finite_cash(settings).unwrap()
}

// 同一模拟时刻按 Runtime 序号逐次提交。账户和集群均提供扣除本组件预留前的容量。
fn command(n: u64, op: &str, payload: Value) -> Value {
    let mut command = kill(n, false);
    command["command_id"] = json!(format!("command-{n}"));
    command["time"] = json!(1);
    command["op"] = json!(op);
    command["payload"] = payload;
    command
}

fn evaluate(n: u64, cash: &str, sellable: Option<&str>, verdict: &str) -> Value {
    let mut payload = quote_evaluation()["payload"].take();
    let request = &mut payload["request"];
    request["request_id"] = json!(format!("request-{n}"));
    request["quantity"] = json!("10");
    request["price"] = json!("10");
    request["order_type"] = json!("LIMIT");
    if sellable.is_some() {
        request["side"] = json!("SELL");
        request["effect"] = json!("CLOSE");
        request["cash_requirement"] = json!("0");
    }
    let request_digest = digest(&serde_json::to_vec(request).unwrap());
    let views = &mut payload["views"];
    for key in ["account", "ledger"] {
        views[key]["data"]["cash"] = json!(cash);
    }
    for key in ["allocation_available", "account_available"] {
        views["position"]["data"][key] = json!(sellable.unwrap_or("0"));
    }
    let market = &mut views["market"]["data"];
    market["request_digest"] = json!(request_digest);
    market["verdict"] = json!(verdict);
    market["code"] = json!(if verdict == "ACCEPT" {
        "OK"
    } else {
        "MARKET_RULE"
    });
    for key in ["account", "ledger", "position", "market"] {
        let view = &mut views[key];
        view["source_ref"] = json!(format!("{key}-{n}"));
        view["version"] = json!(n);
        view["as_of_sequence"] = json!(n);
        view["source_digest"] = json!(digest(&serde_json::to_vec(&view["data"]).unwrap()));
    }
    command(n, "EVALUATE", payload)
}

fn check(manager: &mut Manager, input: Value, outcome: &str, code: &str) {
    let receipt = manager.apply(&input).unwrap();
    assert_eq!(receipt.status, Status::Applied);
    let decision = receipt.decision.unwrap();
    assert_eq!(decision["outcome"], outcome, "{decision}");
    assert_eq!(decision["code"], code);
}

fn reservation(n: u64) -> Value {
    command(
        n,
        "RESERVE",
        json!({
            "schema_version":1,"request_id":format!("request-{}", n - 1),"order":format!("order-{n}")
        }),
    )
}

fn reserve(manager: &mut Manager, n: u64) {
    assert_eq!(
        manager.apply(&reservation(n)).unwrap().status,
        Status::Applied
    );
}

#[test]
fn only_configured_limits_reject_excess_and_allow_the_exact_boundary() {
    for (kind, limit, expected) in [
        ("MAX_ORDER_QUANTITY", "10", "OK"),
        ("MAX_ORDER_QUANTITY", "9.99", "MAX_ORDER_QUANTITY"),
        ("MAX_ORDER_NOTIONAL", "100", "OK"),
        ("MAX_ORDER_NOTIONAL", "99.99", "MAX_ORDER_NOTIONAL"),
    ] {
        let mut manager = owner(Some((kind, limit)));
        check(
            &mut manager,
            evaluate(1, "100.1", None, "ACCEPT"),
            if expected == "OK" { "ACCEPT" } else { "REJECT" },
            expected,
        );
    }
    for (rule, code) in [
        (None, "OK"),
        (Some(("MAX_ACTIVE_ORDERS", "2")), "OK"),
        (Some(("MAX_ACTIVE_ORDERS", "1")), "MAX_ACTIVE_ORDERS"),
        (Some(("MAX_RESERVED_NOTIONAL", "200")), "OK"),
        (
            Some(("MAX_RESERVED_NOTIONAL", "199.99")),
            "MAX_RESERVED_NOTIONAL",
        ),
    ] {
        let mut manager = owner(rule);
        check(
            &mut manager,
            evaluate(1, "200.2", None, "ACCEPT"),
            "ACCEPT",
            "OK",
        );
        reserve(&mut manager, 2);
        let accepted = code == "OK";
        check(
            &mut manager,
            evaluate(3, "200.2", None, "ACCEPT"),
            if accepted { "ACCEPT" } else { "REJECT" },
            code,
        );
        if accepted {
            reserve(&mut manager, 4);
        }
        assert_eq!(
            manager.snapshot("c").unwrap()["active_count"],
            if accepted { 2 } else { 1 }
        );
    }
}

#[test]
fn pending_submission_and_cancel_hold_cash_and_one_slot_until_confirmed_once() {
    let mut manager = owner(Some(("MAX_ACTIVE_ORDERS", "1")));
    check(
        &mut manager,
        evaluate(1, "200.2", None, "ACCEPT"),
        "ACCEPT",
        "OK",
    );
    reserve(&mut manager, 2);
    for (n, stage) in [
        (3, "SENT"),
        (5, "UNKNOWN"),
        (7, "ACKNOWLEDGED"),
        (9, "CANCEL_PENDING"),
    ] {
        let record = command(
            n,
            "STAGE",
            json!({"schema_version":1,"order":"order-2","stage":stage}),
        );
        assert_eq!(manager.apply(&record).unwrap().status, Status::Applied);
        let snapshot = manager.snapshot("c").unwrap();
        assert_eq!(snapshot["active_count"], 1);
        assert_eq!(snapshot["cash_hold"], "100.10");
        check(
            &mut manager,
            evaluate(n + 1, "200.2", None, "ACCEPT"),
            "REJECT",
            "MAX_ACTIVE_ORDERS",
        );
    }
    // 只差一分时，必需资金检查先于策略限制。发过单后不能用 NOT_SENT 释放。
    check(
        &mut manager,
        evaluate(11, "200.19", None, "ACCEPT"),
        "REJECT",
        "INSUFFICIENT_CASH_WITH_FEES",
    );
    let before = manager.checkpoint().unwrap();
    let mut terminal = command(
        12,
        "TERMINAL",
        json!({
            "schema_version":1, "order":"order-2","outcome":"NOT_SENT","source_ref":"terminal"
        }),
    );
    assert_eq!(
        manager.apply(&terminal).unwrap_err().0,
        "RISK_SENT_NOT_ABSENCE"
    );
    assert_eq!(manager.checkpoint().unwrap(), before);
    terminal["payload"]["outcome"] = json!("CANCELLED");
    assert_eq!(manager.apply(&terminal).unwrap().status, Status::Applied);
    assert_eq!(manager.snapshot("c").unwrap()["active_count"], 0);
    assert_eq!(manager.snapshot("c").unwrap()["cash_hold"], "0.00");
    check(
        &mut manager,
        evaluate(13, "100.1", None, "ACCEPT"),
        "ACCEPT",
        "OK",
    );
    reserve(&mut manager, 14);
    let after = manager.checkpoint().unwrap();
    assert_eq!(manager.apply(&terminal).unwrap().status, Status::Duplicate);
    assert_eq!(manager.checkpoint().unwrap(), after);
    assert_eq!(manager.snapshot("c").unwrap()["active_count"], 1);
    assert_eq!(manager.snapshot("c").unwrap()["cash_hold"], "100.10");
}

#[test]
fn partial_fill_and_terminal_aliases_never_consume_or_release_twice() {
    let mut manager = Manager::new(config()).unwrap();
    check(
        &mut manager,
        evaluate(1, "100.1", None, "ACCEPT"),
        "ACCEPT",
        "OK",
    );
    reserve(&mut manager, 2);
    for (n, stage) in [(3, "UNKNOWN"), (4, "CANCEL_PENDING")] {
        let record = command(
            n,
            "STAGE",
            json!({"schema_version":1,"order":"order-2","stage":stage}),
        );
        assert_eq!(manager.apply(&record).unwrap().status, Status::Applied);
    }
    let fill = json!({
        "schema_version":1,"order":"order-2","trade":"original","source_ref":"venue-fill",
        "quantity":"3","notional":"30","final_fill":false
    });
    let terminal = json!({
        "schema_version":1,"order":"order-2","outcome":"CANCELLED","source_ref":"terminal"
    });
    // 同一场所事实经新命令重报，保留新回执，但不能再次消耗或释放。
    for (n, op, payload) in [(5, "FILL", &fill), (7, "TERMINAL", &terminal)] {
        let first = command(n, op, payload.clone());
        assert_eq!(manager.apply(&first).unwrap().status, Status::Applied);
        let before = manager.state();
        let hold = &before["reservations"]["order-2"];
        assert_eq!(hold["consumed_quantity"], "3");
        assert_eq!(hold["consumed_notional"], "30.00");
        if op == "FILL" {
            assert_eq!(hold["remaining_quantity"], "7");
            assert_eq!(hold["remaining_notional"], "70.00");
            assert_eq!(hold["released_quantity"], "0");
            assert_eq!(hold["released_notional"], "0.00");
            assert_eq!(hold["cash_hold"], "100.10");
            assert_eq!(before["active_count"], 1);
        } else {
            assert_eq!(hold["remaining_quantity"], "0");
            assert_eq!(hold["remaining_notional"], "0.00");
            assert_eq!(hold["released_quantity"], "7");
            assert_eq!(hold["released_notional"], "70.00");
            assert_eq!(hold["cash_hold"], "0.00");
            assert_eq!(before["active_count"], 0);
        }
        let prefix = manager.clone();
        let duplicate = command(n + 1, op, payload.clone());
        if op == "FILL" {
            let mut conflict = duplicate.clone();
            conflict["payload"]["source_ref"] = json!("other-source");
            assert_eq!(
                manager.apply(&conflict).unwrap_err().0,
                "RISK_FACT_ID_CONFLICT"
            );
            assert_eq!(manager.state(), before);
        }
        assert_eq!(manager.apply(&duplicate).unwrap().status, Status::Duplicate);
        let trade = crate::model::key("trade", "original");
        assert!(std::ptr::eq(
            manager.aliases.get(&trade).unwrap(),
            prefix.aliases.get(&trade).unwrap()
        ));
        let after = manager.state();
        assert_eq!(after["sequence"], n + 1);
        assert!(
            after["receipts"]
                .get(format!("command-{}", n + 1))
                .is_some()
        );
        for field in [
            "reservations",
            "active_count",
            "admission_epoch",
            "economic_watermark",
        ] {
            assert_eq!(after[field], before[field], "{op} {field}");
        }
    }
}

#[test]
fn market_failures_and_kill_switch_preserve_only_proved_reductions() {
    let mut manager = owner(Some(("MAX_ORDER_QUANTITY", "1")));
    check(
        &mut manager,
        evaluate(1, "1000", None, "REJECT"),
        "REJECT",
        "MARKET_RULE",
    );
    check(
        &mut manager,
        evaluate(2, "1000", None, "ERROR"),
        "ERROR",
        "MARKET_RULE",
    );
    let stop = command(
        3,
        "KILL",
        json!({"schema_version":1,"scope":"RUNTIME","active":true}),
    );
    manager.apply(&stop).unwrap();
    check(
        &mut manager,
        evaluate(4, "1000", None, "ACCEPT"),
        "REJECT",
        "KILL_SWITCH_ACTIVE",
    );
    check(
        &mut manager,
        evaluate(5, "0", Some("9.99"), "ACCEPT"),
        "REJECT",
        "INSUFFICIENT_POSITION",
    );
    check(
        &mut manager,
        evaluate(6, "0", Some("10"), "ACCEPT"),
        "ACCEPT",
        "OK",
    );
    reserve(&mut manager, 7);
    check(
        &mut manager,
        evaluate(8, "0", Some("10"), "ACCEPT"),
        "REJECT",
        "INSUFFICIENT_POSITION",
    );
    assert_eq!(manager.snapshot("c").unwrap()["active_count"], 1);
}

#[test]
fn explicit_limits_and_finite_cash_diverge_at_1025_reservations_and_4097_commands() {
    fn counts(manager: &Manager, commands: usize, reservations: usize) {
        assert_eq!(manager.journal.len(), commands);
        assert_eq!(manager.receipts.len(), commands);
        assert_eq!(manager.sequence, commands as u64);
        assert_eq!(manager.reservations.len(), reservations);
        assert_eq!(manager.request_orders.len(), reservations);
    }

    fn blocked(manager: &mut Manager, input: Value) {
        let before = manager.snapshot("c").unwrap();
        let bytes = manager.journal_bytes;
        let decisions = manager.decisions.len();
        assert_eq!(
            manager.apply(&input).unwrap_err().0,
            "RISK_CAPACITY_NEW_RISK_BLOCKED"
        );
        assert_eq!(manager.snapshot("c").unwrap(), before);
        assert_eq!(manager.journal_bytes, bytes);
        assert_eq!(manager.decisions.len(), decisions);
        assert!(
            manager
                .receipts
                .get(input["command_id"].as_str().unwrap())
                .is_none()
        );
    }

    let control = |n| {
        command(
            n,
            "KILL",
            json!({"schema_version":1,"scope":"RUNTIME","active":n % 2 == 1}),
        )
    };
    let open = |n| evaluate(n, "200.2", None, "ACCEPT");
    for finite_cash in [false, true] {
        let mut manager = if finite_cash {
            owner(None)
        } else {
            Manager::new(config()).unwrap()
        };
        // 1,022 次控制切换后恢复交易。用有持仓证明的平仓建立历史，避免逐笔计量完整检查点。
        for n in 1..=1_022 {
            assert_eq!(manager.apply(&control(n)).unwrap().status, Status::Applied);
        }
        for ordinal in 1..=1_024 {
            let n = manager.sequence + 1;
            let input = if ordinal <= 1_022 {
                evaluate(n, "200.2", Some("10"), "ACCEPT")
            } else {
                open(n)
            };
            check(&mut manager, input, "ACCEPT", "OK");
            reserve(&mut manager, n + 1);
            assert_eq!(manager.reservations.len(), ordinal);
            if ordinal >= 1_023 {
                let snapshot = manager.snapshot("c").unwrap();
                assert_eq!(snapshot["active_count"], 1);
                assert_eq!(snapshot["cash_hold"], "100.10");
            }
            let release = command(
                n + 2,
                "TERMINAL",
                json!({
                    "schema_version":1,"order":format!("order-{}", n + 1),
                    "outcome":"NOT_SENT","source_ref":format!("terminal-{}", n + 2)
                }),
            );
            assert_eq!(manager.apply(&release).unwrap().status, Status::Applied);
        }
        // 第 4,096 条恰好尝试第 1,025 个预留，此时只有累计预留数超限。
        check(&mut manager, open(4_095), "ACCEPT", "OK");
        counts(&manager, 4_095, 1_024);
        assert_eq!(manager.epoch, 1_022 + 2 * 1_024);
        assert_eq!(manager.snapshot("c").unwrap()["active_count"], 0);
        if finite_cash {
            reserve(&mut manager, 4_096);
            counts(&manager, 4_096, 1_025);
            check(&mut manager, open(4_097), "ACCEPT", "OK");
            counts(&manager, 4_097, 1_025);
            assert_eq!(manager.snapshot("c").unwrap()["cash_hold"], "100.10");
        } else {
            blocked(&mut manager, reservation(4_096));
            counts(&manager, 4_095, 1_024);
            // 同一序号改为不增加预留的 OPEN 评估，单独检验命令上限。超限后仍可停单。
            check(&mut manager, open(4_096), "ACCEPT", "OK");
            counts(&manager, 4_096, 1_024);
            blocked(&mut manager, open(4_097));
            counts(&manager, 4_096, 1_024);
            assert_eq!(
                manager.apply(&control(4_097)).unwrap().status,
                Status::Applied
            );
            counts(&manager, 4_097, 1_024);
            assert_eq!(manager.snapshot("c").unwrap()["kill_switch"], true);
            // 已证明的平仓仍可产生第 1,025 个预留，即使控制已生效且命令数已超限。
            check(
                &mut manager,
                evaluate(4_098, "200.2", Some("10"), "ACCEPT"),
                "ACCEPT",
                "OK",
            );
            reserve(&mut manager, 4_099);
            counts(&manager, 4_099, 1_025);
            assert_eq!(manager.snapshot("c").unwrap()["cash_hold"], "0.00");
        }
        assert_eq!(manager.snapshot("c").unwrap()["active_count"], 1);
    }
}

fn reservation_cycle(n: u64) -> [Value; 3] {
    [
        evaluate(n, "100.1", None, "ACCEPT"),
        reservation(n + 1),
        command(
            n + 2,
            "TERMINAL",
            json!({
                "schema_version":1, "order":format!("order-{}", n + 1),
                "outcome":"NOT_SENT", "source_ref":format!("release-{n}")
            }),
        ),
    ]
}

#[test]
fn finite_reservations_match_full_history_across_pages_and_cold_replay() {
    let mut finite = owner(None);
    let mut full = Manager::new(config()).unwrap();
    for i in 0..65 {
        for input in reservation_cycle(1 + i * 3) {
            let actual = finite.apply(&input).unwrap();
            let expected = full.apply(&input).unwrap();
            assert_eq!(actual.status, Status::Applied);
            assert_eq!(actual.status, expected.status);
            assert_eq!(actual.decision, expected.decision);
        }
        if i >= 62 {
            assert_eq!(finite.state(), full.state());
            assert_eq!(finite.reservations.len(), i as usize + 1);
            assert_eq!(finite.snapshot("c").unwrap()["cash_hold"], "0.00");
        }
    }
    let checkpoint = finite.checkpoint().unwrap();
    let mut fork = finite.clone();
    let [_, reserved, terminal] = reservation_cycle(1);
    for (n, row) in [(196, reserved), (197, terminal.clone())] {
        let input = command(n, row["op"].as_str().unwrap(), row["payload"].clone());
        assert_eq!(fork.apply(&input).unwrap().status, Status::Duplicate);
    }
    let mut replay = terminal["payload"].clone();
    replay["outcome"] = json!("FAILED");
    let prefix = fork.checkpoint().unwrap();
    assert_eq!(
        fork.apply(&command(198, "TERMINAL", replay.clone()))
            .unwrap_err()
            .0,
        "RISK_FACT_ID_CONFLICT"
    );
    replay["source_ref"] = json!("new-source");
    assert_eq!(
        fork.apply(&command(198, "TERMINAL", replay)).unwrap_err().0,
        "RISK_HOLD_TERMINAL"
    );
    let mut wrong = terminal;
    wrong["cluster"] = json!("foreign");
    assert_eq!(fork.apply(&wrong).unwrap_err().0, "RISK_CLUSTER_UNKNOWN");
    assert_eq!(fork.checkpoint().unwrap(), prefix);
    check(
        &mut fork,
        evaluate(198, "100.1", None, "ACCEPT"),
        "ACCEPT",
        "OK",
    );
    let mut reused = reservation(199);
    reused["payload"]["order"] = json!("order-2");
    assert_eq!(
        fork.apply(&reused).unwrap_err().0,
        "RISK_ORDER_REQUEST_CONFLICT"
    );
    reserve(&mut fork, 199);
    assert_eq!(fork.snapshot("c").unwrap()["cash_hold"], "100.10");
    assert_eq!(finite.checkpoint().unwrap(), checkpoint);
    let (bytes, hash) = fork.checkpoint().unwrap();
    let mut cold = owner(None);
    cold.restore(&bytes, &hash).unwrap();
    assert_eq!(cold.state(), fork.state());
    assert_eq!(cold.checkpoint().unwrap().0, bytes);
    let mut bad = cold.checkpoint_record().unwrap().0.as_ref().clone();
    bad["state"]["reservations"]["order-2"]["released_notional"] = json!("99.99");
    let changed = onlyalpha_json::compact_bytes(&bad);
    assert_eq!(
        cold.restore(&changed, &digest(&changed)).unwrap_err().0,
        "RISK_CHECKPOINT_STATE"
    );
    assert_eq!(cold.checkpoint().unwrap().0, bytes);
    assert!(std::ptr::eq(
        finite.reservations.get("order-2").unwrap(),
        fork.reservations.get("order-2").unwrap()
    ));
}

#[test]
fn failed_final_fill_keeps_pending_risk_and_allows_the_original_retry() {
    let mut manager = owner(Some(("MAX_ACTIVE_ORDERS", "1")));
    check(
        &mut manager,
        evaluate(1, "100.1", None, "ACCEPT"),
        "ACCEPT",
        "OK",
    );
    reserve(&mut manager, 2);
    for (n, stage) in [(3, "UNKNOWN"), (4, "CANCEL_PENDING")] {
        manager
            .apply(&command(
                n,
                "STAGE",
                json!({"schema_version":1,"order":"order-2","stage":stage}),
            ))
            .unwrap();
    }
    let first = json!({"schema_version":1,"order":"order-2","trade":"t1","source_ref":"f1",
                        "quantity":"3","notional":"30","final_fill":false});
    manager.apply(&command(5, "FILL", first.clone())).unwrap();
    check(
        &mut manager,
        evaluate(6, "201", None, "ACCEPT"),
        "REJECT",
        "MAX_ACTIVE_ORDERS",
    );
    let fill = command(
        7,
        "FILL",
        json!({"schema_version":1,"order":"order-2","trade":"t2",
                    "source_ref":"f2","quantity":"7","notional":"69","final_fill":true}),
    );
    let state = manager.state();
    let cp = manager.checkpoint().unwrap();
    let journal = manager.journal.clone();
    // 在候选终态写入之后，分段日志拒绝倒退的序号。撤掉故障后同一原件仍应首交生效。
    manager
        .journal
        .try_push(Arc::new(json!({})), Some(8), 8)
        .unwrap();
    assert_eq!(manager.apply(&fill).unwrap_err().0, "RISK_HISTORY_Sequence");
    assert_eq!(manager.journal.len(), journal.len() + 1);
    manager.journal = journal;
    assert_eq!(manager.state(), state);
    assert_eq!(manager.checkpoint().unwrap(), cp);
    assert_eq!(manager.snapshot("c").unwrap()["cash_hold"], "100.10");
    assert_eq!(manager.apply(&fill).unwrap().status, Status::Applied);
    let hold = &manager.state()["reservations"]["order-2"];
    assert!(std::ptr::eq(
        manager.reservations.get("order-2").unwrap(),
        manager.clone().reservations.get("order-2").unwrap()
    ));
    assert_eq!(hold["consumed_notional"], "99.00");
    assert_eq!(hold["released_notional"], "1.00");
    assert_eq!(
        manager
            .apply(&command(8, "FILL", first.clone()))
            .unwrap()
            .status,
        Status::Duplicate
    );
    let mut conflict = first;
    conflict["notional"] = json!("29");
    assert_eq!(
        manager.apply(&command(9, "FILL", conflict)).unwrap_err().0,
        "RISK_FACT_ID_CONFLICT"
    );
    check(
        &mut manager,
        evaluate(9, "100.1", None, "ACCEPT"),
        "ACCEPT",
        "OK",
    );
    let (bytes, hash) = manager.checkpoint().unwrap();
    let mut cold = owner(Some(("MAX_ACTIVE_ORDERS", "1")));
    cold.restore(&bytes, &hash).unwrap();
    assert_eq!(cold.state(), manager.state());
}
