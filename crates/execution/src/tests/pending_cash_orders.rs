use super::*;

// 用支持分笔成交的原现金配置。配置 5 的下一开盘模型只允许整笔成交。
fn cancel(sequence: u64, ordinal: u64) -> Value {
    support::input(
        sequence,
        "CANCEL",
        json!({
            "schema_version":1, "order":support::order(ordinal),
            "request_id":format!("cancel-{ordinal}"), "reason":"controlled cancellation"
        }),
    )
}

#[test]
fn unknown_buy_and_pending_cancel_keep_unfilled_cash_and_only_charge_the_fill() {
    let (mut owner, _) = finite_owner();
    let id = support::order(1);
    owner.apply(&support::open(1, "BUY")).unwrap();
    for (input, pending) in [
        (support::stage(2, 1, "UNKNOWN"), false),
        (cancel(3, 1), true),
    ] {
        owner.apply(&input).unwrap();
        let state = owner.state().unwrap();
        assert_eq!(state["risk"]["active_count"], 1);
        let hold = &state["risk"]["reservations"][&id];
        assert_eq!(hold["unknown"], true);
        assert_eq!(hold["cancel_pending"], pending);
        for book in [&state["account"], &state["ledger"]["ledgers"]["cluster"]] {
            assert_eq!(book["snapshot"]["cash"], "1000.00");
            assert_eq!(book["snapshot"]["reserved"], "41.00");
            assert_eq!(book["reservations"][&id]["remaining"], "41.00");
        }
    }
    owner
        .apply(&support::fill(4, 1, "1", "10.00", "1.00"))
        .unwrap();
    let partial = owner.state().unwrap();
    let hold = &partial["risk"]["reservations"][&id];
    assert_eq!(partial["risk"]["active_count"], 1);
    assert_eq!(hold["remaining_quantity"], "3");
    assert_eq!(hold["remaining_notional"], "30.00");
    assert_eq!(hold["cash_hold"], "41.00");
    owner.apply(&support::terminal(5, 1, "CANCELLED")).unwrap();
    let closed = owner.state().unwrap();
    assert_eq!(closed["risk"]["active_count"], 0);
    assert_eq!(
        closed["risk"]["reservations"][&id]["released_quantity"],
        "3"
    );
    assert_eq!(
        closed["position"]["accounts"][0]["snapshot"]["quantity"],
        "1"
    );
    for (state, remaining, released) in [(&partial, "30.00", "0.00"), (&closed, "0.00", "30.00")] {
        for book in [&state["account"], &state["ledger"]["ledgers"]["cluster"]] {
            assert_eq!(book["snapshot"]["cash"], "989.00");
            assert_eq!(book["snapshot"]["reserved"], remaining);
            assert_eq!(book["snapshot"]["fees"], "1.00");
            let reservation = &book["reservations"][&id];
            assert_eq!(reservation["consumed"], "11.00");
            assert_eq!(reservation["remaining"], remaining);
            assert_eq!(reservation["released"], released);
        }
    }
}

fn submitted_sale(limit: &str) -> WorkingState {
    let mut configuration = support::config();
    configuration["schema_version"] = json!(2);
    configuration["account_checkpoint_version"] = json!(5);
    configuration["profiles"]["cluster"]["rules"] = json!([{
        "schema_version":1, "id":"active-limit", "scope":"CLUSTER", "order":1,
        "mode":"ENFORCING", "kind":"MAX_ACTIVE_ORDERS", "limit":limit
    }]);
    let mut owner = WorkingState::new(configuration).unwrap();
    for input in [
        support::open(1, "BUY"),
        support::stage(2, 1, "UNKNOWN"),
        support::fill(3, 1, "1", "10.00", "1.00"),
        support::fill(4, 1, "3", "10.00", "1.00"),
        support::open(5, "SELL"),
        support::stage(6, 2, "UNKNOWN"),
    ] {
        owner.apply(&input).unwrap();
    }
    owner
}

// 同一模拟时刻内仅改变撤单请求后的最后一份场所事实。拒单不会推进已接纳的经济前缀。
fn pending_sale(final_fill: bool) -> Value {
    let mut owner = submitted_sale("1");
    let [admission, ..] = reopen_at_close_time(8);
    let same_time = |mut input: Value| {
        input["time"] = json!(8);
        input
    };
    let reopen = |n| same_time(support::input(n, "ADMIT", admission["payload"].clone()));
    let pending = [
        same_time(cancel(7, 2)),
        same_time(support::fill(9, 2, "1", "12.00", "1.00")),
    ];
    for (inputs, n, remaining, cash) in [
        (&pending[..1], 8, "4", "959.00"),
        (&pending[..], 10, "3", "970.00"),
    ] {
        owner.apply(inputs.last().unwrap()).unwrap();
        let before = owner.state().unwrap();
        let order = owner.order("cluster", &support::order(2)).unwrap();
        assert_eq!(order["status"], "PENDING_CANCEL");
        assert_eq!(order["remaining_quantity"]["value"], remaining);
        assert_eq!(before["risk"]["active_count"], 1);
        assert_eq!(before["account"]["snapshot"]["cash"], cash);
        let hold = &before["position"]["reservations"][0];
        assert_eq!(hold["stage"], "RELEASE_PENDING");
        assert_eq!(hold["remaining"], remaining);
        assert_eq!(hold["released"], "0");
        for key in ["accounts", "allocations"] {
            let position = &before["position"][key][0]["snapshot"];
            assert_eq!(position["quantity"], remaining);
            assert_eq!(position["available"], "0");
        }
        let intent = reopen(n);
        assert_eq!(owner.apply(&intent).unwrap_err().0, "EXECUTION_RISK_DENIED");
        assert_eq!(owner.state().unwrap(), before);
        assert_eq!(owner.order("cluster", &support::order(2)).unwrap(), order);
        assert_eq!(
            owner.order("cluster", &support::order(3)).unwrap_err().0,
            "ORDER_NOT_FOUND"
        );

        // 对照组只放宽活动名额。原待撤卖单仍占一席，新买单可使用第二席。
        let mut control = submitted_sale("2");
        for input in inputs {
            control.apply(input).unwrap();
        }
        control.apply(&intent).unwrap();
        let admitted = control.state().unwrap();
        assert_eq!(admitted["risk"]["active_count"], 2);
        assert_eq!(admitted["account"]["snapshot"]["cash"], cash);
        assert_eq!(admitted["position"]["reservations"][0], *hold);
        assert_eq!(control.order("cluster", &support::order(2)).unwrap(), order);
        assert_eq!(
            admitted["risk"]["reservations"][support::order(3)]["state"],
            "ACTIVE"
        );
    }
    let prefix = owner.state().unwrap();
    let (last, consumed, released, cash) = if final_fill {
        (
            support::fill(11, 2, "3", "12.00", "1.00"),
            "4",
            "0",
            "1006.00",
        )
    } else {
        (support::terminal(11, 2, "CANCELLED"), "1", "3", "970.00")
    };
    owner.apply(&same_time(last)).unwrap();
    let state = owner.state().unwrap();
    let order = owner.order("cluster", &support::order(2)).unwrap();
    assert_eq!(
        order["status"],
        if final_fill { "FILLED" } else { "CANCELLED" }
    );
    assert_eq!(order["filled_quantity"]["value"], consumed);
    assert_eq!(state["risk"]["active_count"], 0);
    assert_eq!(state["account"]["snapshot"]["cash"], cash);
    let hold = &state["position"]["reservations"][0];
    assert_eq!(hold["consumed"], consumed);
    assert_eq!(hold["released"], released);
    assert_eq!(hold["remaining"], "0");
    for key in ["accounts", "allocations"] {
        assert_eq!(state["position"][key][0]["snapshot"]["available"], released);
    }
    owner.apply(&reopen(12)).unwrap();
    assert_eq!(owner.state().unwrap()["risk"]["active_count"], 1);
    assert_eq!(
        owner.position_order_view().unwrap()["active_order_ids"],
        json!([support::order(3)])
    );
    prefix
}

#[test]
fn same_tick_new_intent_waits_for_confirmed_cancel_or_final_fill() {
    assert_eq!(pending_sale(false), pending_sale(true));
}
