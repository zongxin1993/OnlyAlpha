use super::*;
use crate::{
    callback::{
        AccountSummary, DecisionTime, OpenOrder, OpenOrderStatus, StrategyFactors,
        StrategyParameter,
    },
    limits::LimitBasis,
    management::{Management, OrderClock},
    weighted::long_when,
};
use onlyalpha_domain::{
    enums::OnlyOrderStatus, identifiers::OnlyInstrumentId, strategy::ReadonlyPosition,
    time::OnlyTimestamp,
};
use std::collections::BTreeMap;

#[test]
fn partial_parameters_require_ordered_targets_and_valid_activation() {
    use crate::callback::StrategyParameter::Integer;
    let parse = |pairs: &[(&str, i64)]| {
        Management::parse(
            &pairs
                .iter()
                .map(|(k, v)| (k.to_string(), Integer(*v)))
                .collect(),
        )
    };
    let first = ("partial_take_profit_bps", 100);
    let part = ("partial_close_bps", 5000);
    let arm = ("breakeven_after_partial", 1);
    let trail = ("trailing_after_partial", 1);
    for pairs in [
        vec![first],
        vec![part],
        vec![first, ("partial_close_bps", 10000)],
        vec![part, ("partial_take_profit_bps", 0)],
        vec![part, first, ("take_profit_bps", 100)],
        vec![part, first, ("take_profit_bps", 90)],
        vec![arm],
        vec![first, part, trail],
        vec![first, part, arm, ("breakeven_trigger_bps", 20)],
        vec![
            first,
            part,
            trail,
            ("trailing_stop_bps", 10),
            ("trailing_trigger_bps", 10),
        ],
    ] {
        assert!(parse(&pairs).is_err(), "{pairs:?}");
    }
    let rules = parse(&[
        first,
        part,
        arm,
        trail,
        ("trailing_stop_bps", 200),
        ("stop_loss_bps", 300),
        ("take_profit_bps", 500),
    ])
    .unwrap();
    let cost = "100".parse().unwrap();
    let peak = "103".parse().unwrap();
    assert_eq!(
        rules.partial.unwrap().line(&cost).unwrap(),
        "101".parse().unwrap()
    );
    let exit = |reduced, price: &str| {
        rules
            .for_position(reduced)
            .exit_reason(1, Some((&cost, &price.parse().unwrap())), Some(&peak), None)
            .unwrap()
    };
    assert_eq!(exit(false, "99"), None);
    assert_eq!(exit(true, "100"), Some("breakeven-stop"));
    assert_eq!(exit(true, "100.94"), Some("trailing-stop"));
    assert_eq!(exit(true, "97"), Some("stop-loss"));
    assert_eq!(
        rules
            .exit_reason(
                3,
                Some((&cost, &"105".parse().unwrap())),
                Some(&"105".parse().unwrap()),
                None
            )
            .unwrap(),
        Some("take-profit")
    );
}

#[test]
fn partial_exit_rounds_down_by_lot_and_keeps_remainder() {
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    for (qty, step, sell, remaining) in [
        ("0.003", "0.001", "0.001", "0.002"),
        ("0.00339", "0.00001", "0.00169", "0.00170"),
        ("0.15", "0.05", "0.05", "0.10"),
    ] {
        let split = split_lots(&q(qty), 5000, &q(step)).unwrap().unwrap();
        assert_eq!(
            split.sell.fractional_precision(),
            q(step).fractional_precision()
        );
        assert_eq!(
            split.remaining.fractional_precision(),
            q(step).fractional_precision()
        );
        assert_eq!(
            split,
            Reduction {
                sell: q(sell),
                remaining: q(remaining)
            }
        );
    }
    assert!(
        split_lots(&q("0.001"), 9999, &q("0.001"))
            .unwrap()
            .is_none()
    );
    assert!(split_lots(&q("0.0015"), 5000, &q("0.001")).is_err());
    assert!(split_lots(&q("1"), 10000, &q("0.01")).is_err());
}

#[test]
fn both_sides_of_a_split_must_be_tradable() {
    // 受控规则，最小 2 手，名义额至少为 5。
    use onlyalpha_domain::market_rules::OnlyStaticLimitRulesInput;
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let rules = OnlyStaticLimitRules::new(OnlyStaticLimitRulesInput {
        instrument_id: "A.X".parse().unwrap(),
        binding: "1".repeat(64),
        policy: "2".repeat(64),
        tradable: true,
        effective_from: "2025-01-01T00:00:00Z".parse().unwrap(),
        effective_to: None,
        price_tick: q("0.05"),
        quantity_step: q("0.01"),
        minimum_price: None,
        maximum_price: None,
        minimum_quantity: Some(q("0.02")),
        maximum_quantity: None,
        minimum_notional: Some(q("5")),
        maximum_notional: None,
        multiplier: q("1"),
    })
    .unwrap();
    let split = |bps, price| {
        PartialExit {
            trigger_bps: 100,
            close_bps: bps,
        }
        .split(&q("0.10"), &q(price), &rules)
        .unwrap()
    };
    for bps in [1000, 9000] {
        assert!(split(bps, "500").is_none());
    }
    for bps in [4000, 6000] {
        assert!(split(bps, "100").is_none());
    }
    assert!(split(5000, "100").is_some());
    with_pending_partial(|ctx, _| {
        let close = q("101");
        let active = InstrumentContext {
            open_orders: &[],
            limit_basis: Some(LimitBasis {
                close: &close,
                tick: rules.price_tick(),
                rules: Some(&rules),
            }),
            ..ctx
        };
        let plan = Management::parse(active.params).unwrap();
        let apply = |mode| {
            OrderClock::new(mode)
                .apply(plan, &active, InstrumentDecision::hold("idle").unwrap())
                .unwrap()
        };
        let spot = apply(ExitMode::SpotTarget);
        assert_eq!(spot.quantity(), Some(&q("1.5")));
        assert!(spot.order_intent().is_none());
        let contract = apply(ExitMode::ContractOrder);
        assert_eq!(
            contract.order_intent().unwrap().contract_quantity(),
            Some(&q("1.5"))
        );
    });
}

// 受控时钟，持有 3，首档挂单 1。原生回调不使用数量参数，退出方式由执行端口指定。
fn with_pending_partial(check: impl for<'a> FnOnce(InstrumentContext<'a>, &'a ReadonlyPosition)) {
    let instrument: OnlyInstrumentId = "A.X".parse().unwrap();
    let now = OnlyTimestamp::from_unix_nanos(60_000_000_000_i64.into());
    let q = |v: &str| v.parse::<OnlyDecimal>().unwrap();
    let cost = q("100");
    let tick = q("1");
    let params = BTreeMap::from([
        ("buy_limit".into(), StrategyParameter::Decimal(q("100"))),
        ("sell_limit".into(), StrategyParameter::Decimal(q("100"))),
        ("partial_close_bps".into(), StrategyParameter::Integer(5000)),
        (
            "partial_take_profit_bps".into(),
            StrategyParameter::Integer(100),
        ),
    ]);
    let initial = ReadonlyPosition::new(instrument.clone(), q("3"), Some(cost.clone())).unwrap();
    let rest = ReadonlyPosition::new(instrument.clone(), q("2"), Some(cost.clone())).unwrap();
    let order = OpenOrder {
        request_id: "sale".parse().unwrap(),
        instrument: instrument.clone(),
        side: OnlyOrderSide::Sell,
        reduces_exposure: true,
        status: OpenOrderStatus::Known(OnlyOrderStatus::Accepted),
        filled_quantity: q("0"),
        remaining_quantity: Some(q("1")),
    };
    let factors = StrategyFactors::new(BTreeMap::new());
    let ctx = InstrumentContext {
        previous_factors: None,
        condition_triggers: None,
        time: DecisionTime {
            as_of: &now,
            visible_until: &now,
            calendar_version: "test",
        },
        account: AccountSummary {
            timestamp: &now,
            cash_available: &cost,
            total_equity: &cost,
        },
        instrument: &instrument,
        open_orders: std::slice::from_ref(&order),
        factors: &factors,
        position: Some(&initial),
        params: &params,
        limit_basis: Some(LimitBasis {
            close: &cost,
            tick: &tick,
            rules: None,
        }),
    };
    check(ctx, &rest);
}

#[test]
fn exit_signal_survives_partial_cancellation_and_rechecks_actual_quantity() {
    with_pending_partial(|mut ctx, rest| {
        let policy = Management::parse(ctx.params).unwrap();
        let mut clock = OrderClock::new(ExitMode::SpotTarget);
        let decision = long_when(&ctx, false, true)
            .unwrap()
            .spot_decision(&ctx, ["open", "close", "hold"])
            .unwrap();
        assert_eq!(
            clock.apply(policy, &ctx, decision).unwrap().cancel_reason(),
            Some("partial-exit-cancel")
        );
        let hold = || InstrumentDecision::hold("hold").unwrap();
        assert_eq!(
            clock.apply(policy, &ctx, hold()).unwrap().reason(),
            "cancel-pending"
        );
        ctx.open_orders = &[];
        ctx.position = Some(rest);
        let exit = clock.apply(policy, &ctx, hold()).unwrap();
        assert_eq!(exit.reason(), "signal-exit");
        assert!(exit.quantity().unwrap().is_zero());
        assert_eq!(clock.apply(policy, &ctx, hold()).unwrap().reason(), "hold");
    });
}

#[test]
fn partial_contract_order_never_expands_to_a_full_exit() {
    with_pending_partial(|mut context, rest| {
        let policy = Management::parse(context.params).unwrap();
        let q = |v: &str| v.parse::<OnlyDecimal>().unwrap();
        let mut orders = OrderClock::new(ExitMode::ContractOrder);
        let close = |amount| {
            LongAction::Close(q(amount))
                .contract_decision(&context, ["open", "close", "hold"])
                .unwrap()
        };
        let partial = orders.apply(policy, &context, close("1")).unwrap();
        assert_eq!(partial.reason(), "partial-pending");
        assert_eq!(
            orders
                .apply(policy, &context, close("3"))
                .unwrap()
                .cancel_reason(),
            Some("partial-exit-cancel")
        );
        context.open_orders = &[];
        context.position = Some(rest);
        let actual = orders
            .apply(policy, &context, InstrumentDecision::hold("hold").unwrap())
            .unwrap();
        assert_eq!(
            actual.order_intent().unwrap().contract_quantity(),
            Some(&q("2"))
        );
    });
}

#[test]
fn unknown_partial_keeps_one_exit_only_for_the_same_order() {
    with_pending_partial(|ctx, rest| {
        let policy = Management::parse(ctx.params).unwrap();
        let hold = || InstrumentDecision::hold("hold").unwrap();
        let unknown = OpenOrder {
            status: OpenOrderStatus::Unknown,
            remaining_quantity: None,
            ..ctx.open_orders[0].clone()
        };
        let missing = InstrumentContext {
            time: ctx.time.clone(),
            open_orders: std::slice::from_ref(&unknown),
            ..ctx
        };
        for same in [true, false] {
            let mut clock = OrderClock::new(ExitMode::SpotTarget);
            assert_eq!(
                clock.apply(policy, &ctx, hold()).unwrap().reason(),
                "partial-pending"
            );
            let signal = long_when(&missing, false, true)
                .unwrap()
                .spot_decision(&missing, ["open", "close", "hold"])
                .unwrap();
            assert_eq!(
                clock.apply(policy, &missing, signal).unwrap().reason(),
                "order-unconfirmed"
            );
            let mut confirmed = ctx.open_orders[0].clone();
            if !same {
                confirmed.request_id = "other".parse().unwrap();
            }
            let recovered = InstrumentContext {
                time: ctx.time.clone(),
                open_orders: std::slice::from_ref(&confirmed),
                ..ctx
            };
            let decision = clock.apply(policy, &recovered, hold()).unwrap();
            assert_eq!(
                decision.reason(),
                if same {
                    "partial-exit-cancel"
                } else {
                    "partial-pending"
                }
            );
            let after = InstrumentContext {
                time: ctx.time.clone(),
                open_orders: &[],
                position: Some(rest),
                ..ctx
            };
            let exit = clock.apply(policy, &after, hold()).unwrap();
            assert_eq!(exit.reason(), if same { "signal-exit" } else { "hold" });
        }
    });
}

#[test]
fn initially_unknown_exit_requires_an_observed_reduction_before_resuming() {
    with_pending_partial(|ctx, rest| {
        let policy = Management::parse(ctx.params).unwrap();
        let unknown = OpenOrder {
            status: OpenOrderStatus::Unknown,
            remaining_quantity: None,
            ..ctx.open_orders[0].clone()
        };
        let missing = InstrumentContext {
            time: ctx.time.clone(),
            open_orders: std::slice::from_ref(&unknown),
            ..ctx
        };
        for filled in [true, false] {
            let mut clock = OrderClock::new(ExitMode::SpotTarget);
            let signal =
                InstrumentDecision::target_quantity("0".parse().unwrap(), "close").unwrap();
            assert_eq!(
                clock.apply(policy, &missing, signal).unwrap().reason(),
                "order-unconfirmed"
            );
            let reconciled = InstrumentContext {
                time: ctx.time.clone(),
                open_orders: &[],
                position: if filled { Some(rest) } else { ctx.position },
                ..ctx
            };
            let action = clock
                .apply(
                    policy,
                    &reconciled,
                    InstrumentDecision::hold("hold").unwrap(),
                )
                .unwrap();
            assert_eq!(action.reason(), if filled { "signal-exit" } else { "hold" });
            assert_eq!(action.quantity().is_some_and(OnlyDecimal::is_zero), filled);
        }
    });
}

#[test]
fn unrelated_order_during_cancellation_cannot_confirm_the_original_exit() {
    with_pending_partial(|ctx, _| {
        let policy = Management::parse(ctx.params).unwrap();
        let other = OpenOrder {
            request_id: "replacement".parse().unwrap(),
            ..ctx.open_orders[0].clone()
        };
        let both = [ctx.open_orders[0].clone(), other.clone()];
        let hold = || InstrumentDecision::hold("hold").unwrap();
        for orders in [std::slice::from_ref(&other), &both[..]] {
            let mut clock = OrderClock::new(ExitMode::SpotTarget);
            let signal =
                InstrumentDecision::target_quantity("0".parse().unwrap(), "close").unwrap();
            assert_eq!(
                clock.apply(policy, &ctx, signal).unwrap().cancel_reason(),
                Some("partial-exit-cancel")
            );
            let changed = InstrumentContext {
                time: ctx.time.clone(),
                open_orders: orders,
                ..ctx
            };
            assert_eq!(
                clock.apply(policy, &changed, hold()).unwrap().reason(),
                "order-unconfirmed"
            );
            let clear = InstrumentContext {
                time: ctx.time.clone(),
                open_orders: &[],
                ..ctx
            };
            assert_eq!(
                clock.apply(policy, &clear, hold()).unwrap().reason(),
                "hold"
            );
        }
    });
}

#[test]
fn reduced_position_cannot_be_refilled_or_rearm_the_first_target() {
    with_pending_partial(|ctx, rest| {
        let policy = Management::parse(ctx.params).unwrap();
        let mut clock = OrderClock::new(ExitMode::SpotTarget);
        let hold = || InstrumentDecision::hold("hold").unwrap();
        clock.apply(policy, &ctx, hold()).unwrap();
        let reduced = InstrumentContext {
            time: ctx.time.clone(),
            open_orders: &[],
            position: Some(rest),
            ..ctx
        };
        let refill = InstrumentDecision::target_quantity("3".parse().unwrap(), "refill").unwrap();
        assert_eq!(
            clock.apply(policy, &reduced, refill).unwrap().reason(),
            "partial-no-increase"
        );
        // 即使后续快照恢复原数量，归零前也不能再次触发首档。
        let high = "102".parse().unwrap();
        let restored = InstrumentContext {
            open_orders: &[],
            limit_basis: Some(LimitBasis {
                close: &high,
                ..ctx.limit_basis.unwrap()
            }),
            ..ctx
        };
        assert_eq!(
            clock.apply(policy, &restored, hold()).unwrap().reason(),
            "hold"
        );
    });
}

#[test]
fn partial_timeout_remembers_the_first_exit_while_waiting() {
    with_pending_partial(|mut ctx, _| {
        let policy = Management {
            max_pending_bars: Some(1),
            ..Management::parse(ctx.params).unwrap()
        };
        let mut clock = OrderClock::new(ExitMode::SpotTarget);
        let hold = || InstrumentDecision::hold("hold").unwrap();
        assert_eq!(
            clock.apply(policy, &ctx, hold()).unwrap().cancel_reason(),
            Some("pending-timeout")
        );
        // 撤单尚未确认，当根才出现一次性清仓信号，不重复撤单。
        let signal = InstrumentDecision::target_quantity("0".parse().unwrap(), "close").unwrap();
        assert_eq!(
            clock.apply(policy, &ctx, signal).unwrap().reason(),
            "cancel-pending"
        );
        ctx.open_orders = &[];
        let exit = clock.apply(policy, &ctx, hold()).unwrap();
        assert_eq!(exit.reason(), "signal-exit");
        assert!(exit.quantity().unwrap().is_zero());
    });
}

#[test]
fn deferred_stop_keeps_priority_over_new_holding_limit() {
    with_pending_partial(|ctx, _| {
        let policy = Management {
            max_holding_bars: Some(1),
            stop_loss_bps: Some(100),
            ..Management::parse(ctx.params).unwrap()
        };
        let mut clock = OrderClock::new(ExitMode::SpotTarget);
        let hold = || InstrumentDecision::hold("hold").unwrap();
        let down = "99".parse().unwrap();
        let at_stop = InstrumentContext {
            time: ctx.time.clone(),
            limit_basis: Some(LimitBasis {
                close: &down,
                ..ctx.limit_basis.unwrap()
            }),
            ..ctx
        };
        assert_eq!(
            clock
                .apply(policy, &at_stop, hold())
                .unwrap()
                .cancel_reason(),
            Some("partial-exit-cancel")
        );
        let recovered = InstrumentContext {
            open_orders: &[],
            ..ctx
        };
        let exit = clock.apply(policy, &recovered, hold()).unwrap();
        assert_eq!(exit.reason(), "stop-loss");
        assert!(exit.quantity().unwrap().is_zero());
    });
}
