use super::*;
use crate::{
    callback::{
        AccountSummary, DecisionTime, OpenOrder, OpenOrderStatus, StrategyFactors,
        StrategyParameter,
    },
    limits::LimitBasis,
    management::{Management, OrderClock},
    timing::HoldingClock,
    weighted::long_when,
};
use onlyalpha_domain::{
    enums::OnlyOrderStatus, identifiers::OnlyInstrumentId, strategy::ReadonlyPosition,
    time::OnlyTimestamp,
};
use std::collections::BTreeMap;

#[test]
fn risk_triggers_require_one_initial_stop_and_ordered_prices() {
    let parse = |pairs: &[(&str, i64)]| {
        Management::parse(
            &pairs
                .iter()
                .map(|(k, v)| (k.to_string(), StrategyParameter::Integer(*v)))
                .collect(),
        )
    };
    let stop = ("stop_loss_bps", 200);
    let atr = ("stop_atr_milli", 1500);
    let take = ("take_profit_r_milli", 3000);
    let first = ("partial_take_profit_r_milli", 1000);
    let size = ("partial_close_bps", 3000);
    let second = ("second_partial_take_profit_r_milli", 2000);
    let more = ("second_partial_close_bps", 3000);
    let arm = ("breakeven_trigger_r_milli", 1000);
    let trail = ("trailing_trigger_r_milli", 2000);
    let gap = ("trailing_stop_bps", 100);
    for invalid in [
        vec![take],
        vec![arm],
        vec![first, size],
        vec![trail, gap],
        vec![stop, atr, take],
        vec![stop, ("take_profit_r_milli", 0)],
        vec![stop, take, ("take_profit_bps", 100)],
        vec![stop, first, size, ("partial_take_profit_bps", 100)],
        vec![stop, ("partial_take_profit_bps", 100), size, second, more],
        vec![stop, first, size, ("take_profit_bps", 300)],
        vec![
            stop,
            first,
            size,
            ("second_partial_take_profit_r_milli", 999),
            more,
        ],
        vec![
            stop,
            first,
            size,
            second,
            more,
            ("take_profit_r_milli", 2000),
        ],
        vec![stop, arm, ("breakeven_trigger_bps", 50)],
        vec![stop, arm, ("breakeven_offset_bps", 200)],
        vec![atr, arm, ("breakeven_offset_bps", 1)],
        vec![stop, first, size, arm, ("breakeven_after_partial", 1)],
        vec![stop, trail],
        vec![stop, gap, trail, ("trailing_trigger_bps", 20)],
        vec![stop, first, size, gap, trail, ("trailing_after_partial", 1)],
    ] {
        assert!(parse(&invalid).is_err(), "{invalid:?}");
    }
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let policy = parse(&[atr, take, arm, gap, trail]).unwrap();
    assert!(policy.protection(&q("100"), Some(&q("105")), None).is_err());
    // 入场 ATR 1.2 乘 1.5，1R 固定为 1.8。达到 2R 后跟踪不改变初始风险。
    let levels = |peak: &str| {
        policy
            .protection(&q("100"), Some(&q(peak)), Some(&q("1.2")))
            .unwrap()
    };
    assert_eq!(levels("101.79999").breakeven, None);
    assert_eq!(levels("101.8").breakeven, Some(q("100")));
    assert_eq!(levels("103.59999").trailing, None);
    let moved = levels("103.6");
    assert_eq!(moved.initial_risk_distance, Some(q("1.8")));
    assert_eq!(moved.stop, Some(q("98.2")));
    assert_eq!(moved.take, Some(q("105.4")));
    assert_eq!(moved.trailing, Some(q("102.564")));
    let single = parse(&[stop, ("take_profit_r_milli", 1250)]).unwrap();
    for (price, expected) in [
        ("102.499999", None),
        ("102.5", Some("take-profit")),
        ("98", Some("stop-loss")),
    ] {
        assert_eq!(
            single
                .exit_reason(
                    &HoldingClock::sample(0, None),
                    Some((&q("100"), &q(price))),
                    None
                )
                .unwrap(),
            expected
        );
    }
}

#[test]
fn profit_protection_requires_an_ordered_plan_and_one_trailing_distance() {
    let parse = |pairs: &[(&str, i64)]| {
        Management::parse(
            &pairs
                .iter()
                .map(|(k, n)| (k.to_string(), StrategyParameter::Integer(*n)))
                .collect(),
        )
    };
    let stop = ("stop_loss_bps", 200);
    let arm = ("profit_lock_trigger_r_milli", 2000);
    let lock = ("profit_lock_r_milli", 500);
    let next = ("second_profit_lock_trigger_r_milli", 3000);
    let more = ("second_profit_lock_r_milli", 1500);
    let after = ("profit_lock_after_partial", 1);
    let partial = ("partial_take_profit_r_milli", 1000);
    let size = ("partial_close_bps", 3000);
    let trigger = ("trailing_trigger_r_milli", 2000);
    let gap = ("trailing_stop_r_milli", 1000);
    let giveback = ("trailing_giveback_bps", 2500);
    // 200 bp 的初始风险下，0.5R 恰为 100 bp。减仓档位必须严格高于锁盈线。
    let by_bps =
        |loss, target| parse(&[loss, ("partial_take_profit_bps", target), size, after, lock]);
    assert!(by_bps(stop, 101).is_ok());
    assert!(by_bps(stop, 100).is_err());
    assert!(by_bps(stop, 99).is_err());
    assert!(by_bps(("stop_atr_milli", 1500), 101).is_err());
    for invalid in [
        vec![arm, lock],
        vec![stop, arm],
        vec![stop, lock],
        vec![stop, next, more],
        vec![stop, arm, ("profit_lock_r_milli", 2000)],
        vec![stop, arm, lock, next, ("second_profit_lock_r_milli", 500)],
        vec![
            stop,
            arm,
            lock,
            ("second_profit_lock_trigger_r_milli", 2000),
            more,
        ],
        vec![stop, after, lock],
        vec![stop, partial, size, after, arm, lock],
        vec![stop, partial, size, after, ("profit_lock_r_milli", 1000)],
        vec![
            stop,
            partial,
            size,
            after,
            lock,
            ("second_profit_lock_after_partial", 1),
            ("second_profit_lock_r_milli", 700),
        ],
        vec![gap],
        vec![stop, ("trailing_stop_r_milli", 0)],
        vec![stop, gap, ("trailing_stop_bps", 100)],
        vec![stop, gap, ("trailing_atr_milli", 750)],
        vec![stop, trigger, gap, giveback],
        vec![stop, giveback],
        vec![stop, trigger, ("trailing_giveback_bps", 10001)],
    ] {
        assert!(parse(&invalid).is_err(), "{invalid:?}");
    }
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let policy = parse(&[
        stop,
        arm,
        lock,
        next,
        more,
        ("breakeven_trigger_r_milli", 1000),
        ("trailing_trigger_r_milli", 4000),
        gap,
    ])
    .unwrap();
    for (peak, line) in [
        ("101.99", "98"),
        ("102", "100"),
        ("103.999", "100"),
        ("104", "101"),
        ("106", "103"),
        ("108", "106"),
        ("110", "108"),
    ] {
        let levels = policy.protection(&q("100"), Some(&q(peak)), None).unwrap();
        assert_eq!(levels.effective_stop(), Some(&q(line)));
    }
    let exit = |p: Management, peak: &str, close: &str| {
        p.exit_reason(
            &HoldingClock::sample(5, Some(&q(peak))),
            Some((&q("100"), &q(close))),
            None,
        )
        .unwrap()
    };
    assert_eq!(exit(policy, "106", "103.001"), None);
    assert_eq!(exit(policy, "106", "103"), Some("profit-lock"));
    assert_eq!(exit(policy, "110", "108"), Some("trailing-stop"));
    assert_eq!(exit(policy, "110", "98"), Some("stop-loss"));
    // 25% 只作用于 8 元峰值浮盈，保护价为 106。
    let ratio = parse(&[stop, trigger, giveback]).unwrap();
    assert_eq!(exit(ratio, "103.99", "101"), None);
    assert_eq!(exit(ratio, "108", "106.001"), None);
    assert_eq!(exit(ratio, "108", "106"), Some("profit-giveback"));
    let atr = parse(&[("stop_atr_milli", 1500), arm, lock, trigger, gap]).unwrap();
    let levels = atr
        .protection(&q("100"), Some(&q("104")), Some(&q("1.2")))
        .unwrap();
    assert_eq!(levels.profit_lock(), Some(&q("100.9")));
    assert_eq!(levels.trailing, Some(q("102.2")));
}

#[test]
fn profit_lock_waits_for_actual_reduction_and_never_lowers_the_active_line() {
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let mut params: BTreeMap<_, _> = [
        ("stop_loss_bps", 200),
        ("partial_take_profit_r_milli", 1000),
        ("partial_close_bps", 3000),
        ("second_partial_take_profit_r_milli", 2000),
        ("second_partial_close_bps", 3000),
        ("profit_lock_after_partial", 1),
        ("profit_lock_r_milli", 500),
        ("second_profit_lock_after_partial", 2),
        ("second_profit_lock_r_milli", 1500),
        ("trailing_after_partial", 2),
        ("trailing_stop_r_milli", 1000),
    ]
    .into_iter()
    .map(|(k, n)| (k.to_string(), StrategyParameter::Integer(n)))
    .collect();
    let levels = |p: Management, stage| {
        p.for_position(stage)
            .protection(&q("100"), Some(&q("106")), None)
            .unwrap()
    };
    let policy = Management::parse(&params).unwrap();
    let no_fill = levels(policy, None);
    assert_eq!(no_fill.profit_lock(), None);
    assert_eq!(no_fill.trailing, None);
    let first = levels(policy, Some(PartialStage::First));
    assert_eq!(first.profit_lock(), Some(&q("101")));
    assert_eq!(first.trailing, None);
    let jump = levels(policy, Some(PartialStage::Second));
    assert_eq!(jump.profit_locks, [Some(q("101")), Some(q("103"))]);
    assert_eq!(jump.trailing, Some(q("104")));
    params.remove("second_profit_lock_after_partial");
    params.insert(
        "second_profit_lock_trigger_r_milli".into(),
        StrategyParameter::Integer(3000),
    );
    let mixed = Management::parse(&params).unwrap();
    for filled in [None, Some(PartialStage::First)] {
        assert_eq!(levels(mixed, filled).profit_lock(), Some(&q("103")));
    }
}

#[test]
fn risk_ladder_uses_initial_cost_and_quantity_in_both_markets() {
    with_pending_partial(|ctx, _| {
        let grid = limit_rules();
        let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let mut values = ctx.params.clone();
        values.remove("partial_take_profit_bps");
        for (name, n) in [
            ("stop_loss_bps", 200),
            ("partial_take_profit_r_milli", 1000),
            ("partial_close_bps", 3000),
            ("second_partial_take_profit_r_milli", 2000),
            ("second_partial_close_bps", 3000),
            ("take_profit_r_milli", 3000),
            ("breakeven_trigger_r_milli", 1000),
            ("trailing_trigger_r_milli", 2000),
            ("trailing_stop_bps", 100),
        ] {
            values.insert(name.into(), StrategyParameter::Integer(n));
        }
        let policy = Management::parse(&values).unwrap();
        for mode in [ExitMode::SpotTarget, ExitMode::ContractOrder] {
            let apply =
                |clock: &mut OrderClock, held: &str, price: &str, reason: &str, expected: &str| {
                    let position =
                        ReadonlyPosition::new(ctx.instrument.clone(), q(held), Some(q("100")))
                            .unwrap();
                    let close = q(price);
                    let view = InstrumentContext {
                        time: ctx.time.clone(),
                        params: &values,
                        position: Some(&position),
                        open_orders: &[],
                        limit_basis: Some(LimitBasis {
                            close: &close,
                            tick: grid.price_tick(),
                            rules: Some(&grid),
                        }),
                        ..ctx
                    };
                    let decision = clock
                        .apply(policy, &view, InstrumentDecision::hold("idle").unwrap())
                        .unwrap();
                    assert_eq!(decision.reason(), reason);
                    if mode == ExitMode::SpotTarget {
                        assert_eq!(decision.quantity(), Some(&q(expected)));
                    } else {
                        let sold = only_subtract(&q(held), &q(expected)).unwrap();
                        assert_eq!(
                            decision.order_intent().unwrap().contract_quantity(),
                            Some(&sold)
                        );
                    }
                };
            let mut clock = OrderClock::new(mode);
            apply(&mut clock, "3", "102", "partial-take-profit", "2.1");
            apply(&mut clock, "2.1", "104", "partial-take-profit-2", "1.2");
            apply(&mut clock, "1.2", "106", "take-profit", "0");
            let mut jump = OrderClock::new(mode);
            apply(&mut jump, "3", "104", "partial-take-profit-2", "1.2");
            apply(&mut jump, "1.2", "102.96", "trailing-stop", "0");
            let mut direct = OrderClock::new(mode);
            apply(&mut direct, "3", "106", "take-profit", "0");
        }
    });
}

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
    let second = ("second_partial_take_profit_bps", 200);
    let extra = ("second_partial_close_bps", 3000);
    let delayed = ("trailing_after_partial", 2);
    let gap = ("trailing_stop_bps", 50);
    for pairs in [
        vec![first],
        vec![second, extra],
        vec![first, part, second],
        vec![first, part, extra],
        vec![first, part, second, ("second_partial_close_bps", 5000)],
        vec![first, part, ("second_partial_take_profit_bps", 100), extra],
        vec![first, part, second, extra, ("take_profit_bps", 200)],
        vec![first, part, delayed, gap],
        vec![first, part, second, extra, delayed],
        vec![
            first,
            part,
            second,
            extra,
            gap,
            ("trailing_after_partial", 3),
        ],
        vec![
            first,
            part,
            second,
            extra,
            ("breakeven_after_partial", 2),
            ("breakeven_offset_bps", 200),
        ],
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
    assert!(parse(&[first, part, second, extra, delayed, gap, arm]).is_ok());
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
        rules.partial.unwrap().trigger.price(&cost, None).unwrap(),
        "101".parse().unwrap()
    );
    let exit = |reduced: bool, price: &str| {
        rules
            .for_position(reduced.then_some(PartialStage::First))
            .exit_reason(
                &HoldingClock::sample(1, Some(&peak)),
                Some((&cost, &price.parse().unwrap())),
                None,
            )
            .unwrap()
    };
    assert_eq!(exit(false, "99"), None);
    assert_eq!(exit(true, "100"), Some("breakeven-stop"));
    assert_eq!(exit(true, "100.94"), Some("trailing-stop"));
    assert_eq!(exit(true, "97"), Some("stop-loss"));
    assert_eq!(
        rules
            .exit_reason(
                &HoldingClock::sample(3, Some(&"105".parse().unwrap())),
                Some((&cost, &"105".parse().unwrap())),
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

fn limit_rules() -> OnlyStaticLimitRules {
    limit_rules_with_notional(Some("5"))
}
fn limit_rules_with_notional(minimum: Option<&str>) -> OnlyStaticLimitRules {
    // 受控规则，最小 2 手，名义额下限按用例指定。
    use onlyalpha_domain::market_rules::OnlyStaticLimitRulesInput;
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    OnlyStaticLimitRules::new(OnlyStaticLimitRulesInput {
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
        minimum_notional: minimum.map(q),
        maximum_notional: None,
        multiplier: q("1"),
    })
    .unwrap()
}
#[test]
fn opening_size_source_is_explicit_even_when_original_quantities_match() {
    with_pending_partial(|ctx, _| {
        let grid = limit_rules();
        let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let close = q("100");
        let mut params = ctx.params.clone();
        for key in ["target_quantity", "quantity"] {
            params.insert(key.into(), StrategyParameter::Notional(q("19.8")));
        }
        let active = InstrumentContext {
            params: &params,
            position: None,
            open_orders: &[],
            limit_basis: Some(LimitBasis {
                close: &close,
                tick: grid.price_tick(),
                rules: Some(&grid),
            }),
            ..ctx
        };
        let reduce = |d: InstrumentDecision| {
            active
                .reduce_opening(&d, 5100, Management::parse(&params).unwrap(), None)
                .unwrap()
        };
        let planned = LongAction::Open
            .spot_decision(&active, ["open"; 3])
            .unwrap();
        let explicit = InstrumentDecision::target_quantity(q("0.19"), "open").unwrap();
        assert_eq!(planned.quantity(), explicit.quantity());
        assert_eq!(reduce(explicit).quantity(), Some(&q("0.09")));
        assert_eq!(reduce(planned).quantity(), Some(&q("0.10")));
        let planned = LongAction::Open
            .contract_decision(&active, ["open"; 3])
            .unwrap();
        let explicit =
            InstrumentDecision::contract_order(planned.order_intent().unwrap().clone()).unwrap();
        assert_eq!(
            reduce(explicit).order_intent().unwrap().contract_quantity(),
            Some(&q("0.09"))
        );
        assert_eq!(
            reduce(planned).order_intent().unwrap().contract_quantity(),
            Some(&q("0.10"))
        );
    });
}

#[test]
fn drawdown_sizes_only_an_eligible_flat_entry_in_both_markets() {
    use StrategyParameter::*;
    // 模拟时钟与规则。净权益从 100 降至 90，回撤档位比连亏档位更严格。
    with_pending_partial(|ctx, _| {
        let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let grid = limit_rules();
        let close = q("100");
        let equity = q("90");
        let held = ctx.position;
        let mut pending = ctx.open_orders[0].clone();
        pending.side = OnlyOrderSide::Buy;
        pending.reduces_exposure = false;
        for (size, expected, probe) in [
            (Decimal(q("0.5")), "0.25", "0.2"),
            (Notional(q("50")), "0.25", "0.2"),
            (EquityBps(5000), "0.22", "0.18"),
            (RiskBps(500), "0.22", "0.18"),
        ] {
            let params = BTreeMap::from([
                ("buy_limit".into(), Decimal(close.clone())),
                ("sell_limit".into(), Decimal(close.clone())),
                ("drawdown_trigger_bps".into(), Integer(500)),
                ("drawdown_size_bps".into(), Integer(5000)),
                ("loss_size_after".into(), Integer(1)),
                ("loss_size_bps".into(), Integer(7500)),
                ("stop_loss_bps".into(), Integer(1000)),
                ("quantity".into(), size.clone()),
                ("target_quantity".into(), size),
            ]);
            for (pause, daily, recover) in [
                (false, None, false),
                (true, None, false),
                (false, Some("daily_loss"), false),
                (true, Some("daily_drawdown"), false),
                (false, Some("daily_loss"), true),
                (false, Some("daily_drawdown"), true),
            ] {
                let mut params = params.clone();
                if let Some(source) = daily {
                    params.insert(format!("{source}_trigger_bps"), Integer(1000));
                    params.insert(format!("{source}_size_bps"), Integer(4000));
                    if recover {
                        params.insert(format!("{source}_restore_bps"), Integer(0));
                        params.insert(format!("{source}_restore_confirm_bars"), Integer(2));
                    }
                }
                if pause {
                    params.extend([
                        ("drawdown_pause_bps".into(), Integer(1000)),
                        // 第四根暂停到期，原买单仍未知。第五根才恢复为已接受，须先撤单。
                        ("drawdown_pause_bars".into(), Integer(2)),
                        ("drawdown_resume_bps".into(), Integer(500)),
                        ("drawdown_probe_size_bps".into(), Integer(4000)),
                    ]);
                }
                let rules = Management::parse(&params).unwrap();
                for mode in [ExitMode::SpotTarget, ExitMode::ContractOrder] {
                    let mut clock = OrderClock::new(mode);
                    for n in 1_i64..=6 {
                        let at = OnlyTimestamp::from_unix_nanos((n * 60_000_000_000).into());
                        pending.status = if n == 4 {
                            OpenOrderStatus::Unknown
                        } else {
                            OpenOrderStatus::Known(OnlyOrderStatus::Accepted)
                        };
                        let active = InstrumentContext {
                            params: &params,
                            position: if n == 2 { held } else { None },
                            time: DecisionTime {
                                as_of: &at,
                                visible_until: &at,
                                calendar_version: "test",
                            },
                            account: AccountSummary {
                                timestamp: &at,
                                total_equity: if n == 1 || (recover && n >= 4) {
                                    &close
                                } else {
                                    &equity
                                },
                                ..ctx.account
                            },
                            open_orders: if n == 4 || n == 5 {
                                std::slice::from_ref(&pending)
                            } else {
                                &[]
                            },
                            limit_basis: Some(LimitBasis {
                                close: &close,
                                tick: grid.price_tick(),
                                rules: Some(&grid),
                            }),
                            ..ctx
                        };
                        let proposed = if n == 1 || n == 2 || n == 5 {
                            InstrumentDecision::hold("wait").unwrap()
                        } else if mode == ExitMode::SpotTarget {
                            LongAction::Open
                                .spot_decision(&active, ["open"; 3])
                                .unwrap()
                        } else {
                            LongAction::Open
                                .contract_decision(&active, ["open"; 3])
                                .unwrap()
                        };
                        let actual = clock.apply(rules, &active, proposed).unwrap();
                        match n {
                            3 if pause => assert_eq!(actual.reason(), "drawdown-pause"),
                            5 if pause => assert_eq!(actual.reason(), "risk-entry-cancel"),
                            4 => assert_eq!(actual.reason(), "order-unconfirmed"),
                            3 | 6 => assert_eq!(
                                actual
                                    .quantity()
                                    .or_else(|| actual.order_intent()?.contract_quantity()),
                                // 第四、五根确认恢复时原买单仍在途。第六根受连亏上限 75% 约束。
                                Some(&q(if recover && n == 6 {
                                    "0.37"
                                } else if pause || daily.is_some() {
                                    probe
                                } else {
                                    expected
                                }))
                            ),
                            _ => assert_eq!(actual.reason(), "wait"),
                        }
                    }
                }
            }
        }
    });
}

#[test]
fn reduced_size_scales_before_rounding_and_respects_both_minimums() {
    let rules = limit_rules();
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let policy = Management {
        stop_loss_bps: Some(1000),
        ..Default::default()
    };
    let adjust = |size: StrategyParameter, price: &str, bps, policy| {
        size.adjusted_size(bps, &q("100"), &q(price), &rules, policy, None)
            .unwrap()
    };
    use StrategyParameter::*;
    for grid in [&rules, &limit_rules_with_notional(None)] {
        for price in ["0", "-100"] {
            assert!(
                Decimal(q("1"))
                    .adjusted_size(5000, &q("100"), &q(price), grid, policy, None)
                    .is_err()
            );
        }
    }
    // 19.8 × 51% / 100 = 0.10098，向下取整到 0.10。先将原计划取整到 0.19 会少一手。
    for size in [Notional(q("19.8")), EquityBps(1980), RiskBps(198)] {
        let plan = adjust(size, "100", 5100, policy);
        assert_eq!(plan.quantity, q("0.10"));
        assert_eq!(plan.hold_reason(), None);
    }
    let capped = adjust(
        RiskBps(198),
        "100",
        5100,
        Management {
            max_position_bps: Some(600),
            ..policy
        },
    );
    assert_eq!(capped.quantity, q("0.06"));
    assert_eq!(capped.budget.unwrap(), q("1.0098"));
    // 缩量后新增的小数位超出目标精度也不得生成意图。
    let oversized = adjust(
        Decimal(q("999999999999999999999999999")),
        "100",
        5100,
        policy,
    );
    assert_eq!(oversized.hold_reason(), Some("size-out-of-range"));
    for (price, bps, reason) in [
        ("100", 5000, None),
        ("99", 5000, Some("MINIMUM_NOTIONAL")),
        ("600", 1000, Some("MINIMUM_QUANTITY")),
        ("600", 1, Some("BELOW_STEP")),
    ] {
        let plan = adjust(Decimal(q("0.1")), price, bps, policy);
        assert_eq!(plan.minimum_reason, reason);
        assert_eq!(
            plan.hold_reason(),
            reason.map(|_| "size-reduced-below-minimum")
        );
        assert!(plan.budget.is_none());
    }
}

#[test]
fn both_sides_of_a_split_must_be_tradable() {
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let rules = limit_rules();
    let split = |bps, price| {
        PartialExit {
            trigger: ProfitTrigger::Bps(100),
            close_bps: bps,
        }
        .split(&q("0.10"), &q("0.10"), &q(price), &rules)
        .unwrap()
    };
    for bps in [1000, 9000] {
        assert!(split(bps, "500").is_none());
    }
    for bps in [4000, 6000] {
        assert!(split(bps, "100").is_none());
    }
    assert!(split(5000, "100").is_some());
    // 初仓 11 手，每档 35%。首档 3 手，累计 7 手，第二档必须再卖 4 手。
    let cumulative = PartialExit {
        trigger: ProfitTrigger::Bps(200),
        close_bps: 7000,
    };
    let delta = |held, limit| {
        cumulative
            .split(&q("0.11"), &q(held), &q(limit), &rules)
            .unwrap()
    };
    assert_eq!(
        delta("0.08", "200"),
        Some(Reduction {
            sell: q("0.04"),
            remaining: q("0.04")
        })
    );
    assert_eq!(delta("0.11", "200").unwrap().sell, q("0.07"));
    assert!(delta("0.08", "100").is_none());
    assert!(delta("0.04", "200").is_none());
    assert!(delta("0.05", "500").is_none());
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

#[test]
fn drawdown_never_sells_on_an_unexplained_position_increase() {
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let params = [
        ("drawdown_trigger_bps", 100),
        ("drawdown_size_bps", 5000),
        ("drawdown_reduce_bps", 300),
        ("drawdown_reduce_close_bps", 5000),
    ]
    .map(|(key, n)| (key.to_owned(), StrategyParameter::Integer(n)))
    .into();
    let rules = Management::parse(&params).unwrap();
    let grid = limit_rules();
    let mut entries = crate::entry::EntryClock::default();
    let mut guard = DrawdownPosition::default();
    // 模拟原买单分次成交。触线后等原单终结，按实仓 10 固定目标 5。
    for (i, nav, held, opening) in [
        (1, "100", "3", true),
        (2, "97", "7", true),
        (3, "98", "10", false),
        (4, "96", "7", false),
    ] {
        let s = entries.advance(rules, i, &q(nav), true, opening).unwrap();
        guard
            .observe(rules, s, Some(&q(held)), opening, Some(&grid))
            .unwrap();
        if opening {
            assert!(
                guard
                    .step(DrawdownStage::First)
                    .is_none_or(|s| s.target.is_none())
            );
            if guard.needs_reduction() {
                assert!(guard.before.is_none());
                assert!(guard.split(&q(held), &q("100"), &grid).is_err());
            }
        }
    }
    assert_eq!(
        guard
            .split(&q("7"), &q("100"), &grid)
            .unwrap()
            .unwrap()
            .sell,
        q("2")
    );
    let s = entries.advance(rules, 5, &q("96"), true, false).unwrap();
    assert!(
        guard
            .observe(rules, s, Some(&q("9")), false, Some(&grid))
            .is_err()
    );
    assert!(guard.split(&q("9"), &q("100"), &grid).is_err());
}

#[test]
fn drawdown_retries_the_same_trigger_after_a_missing_grid() {
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let params = [
        ("drawdown_trigger_bps", 100),
        ("drawdown_size_bps", 5000),
        ("drawdown_reduce_bps", 300),
        ("drawdown_reduce_close_bps", 3000),
        ("second_drawdown_reduce_bps", 500),
        ("second_drawdown_reduce_close_bps", 6000),
    ]
    .map(|(key, n)| (key.to_owned(), StrategyParameter::Integer(n)))
    .into();
    let rules = Management::parse(&params).unwrap();
    let grid = limit_rules();
    // 用同一收盘补齐缺失的网格。逐档和跳档都不能把计算失败当成不足一步。
    for jump in [false, true] {
        let mut entries = crate::entry::EntryClock::default();
        let mut guard = DrawdownPosition::default();
        for (i, nav) in [(1, "100"), (2, if jump { "99" } else { "97" })] {
            let state = entries.advance(rules, i, &q(nav), true, false).unwrap();
            guard
                .observe(rules, state, Some(&q("10")), false, Some(&grid))
                .unwrap();
        }
        let state = entries.advance(rules, 3, &q("95"), true, false).unwrap();
        let held = q(if jump { "10" } else { "7" });
        assert!(
            guard
                .observe(rules, state, Some(&held), false, None)
                .is_err()
        );
        assert!(guard.step(DrawdownStage::Second).is_none());
        assert_eq!(guard.before.is_none(), jump);
        assert_eq!(guard.step(DrawdownStage::First).is_none(), jump);
        guard
            .observe(rules, state, Some(&held), false, Some(&grid))
            .unwrap();
        assert_eq!(guard.jumped(ReductionSource::Account), jump);
        assert_eq!(
            guard.step(DrawdownStage::Second).unwrap().target,
            Some(q("4"))
        );
        assert_eq!(
            guard.split(&held, &q("100"), &grid).unwrap().unwrap().sell,
            q(if jump { "6" } else { "3" })
        );
    }
}

#[test]
fn drawdown_waits_for_the_buy_and_never_resells_rounded_lots() {
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let params = [
        ("drawdown_trigger_bps", 100),
        ("drawdown_size_bps", 5000),
        ("drawdown_reduce_bps", 300),
        ("drawdown_reduce_close_bps", 5000),
        ("second_drawdown_reduce_bps", 500),
        ("second_drawdown_reduce_close_bps", 5500),
    ]
    .map(|(key, n)| (key.to_owned(), StrategyParameter::Integer(n)))
    .into();
    let rules = Management::parse(&params).unwrap();
    let grid = limit_rules();
    // 受控时钟，步长 0.01。买单在途先后跨档与首档成交后再跨档，累计卖量都向下取到 0.05。
    for early in [false, true] {
        let mut entries = crate::entry::EntryClock::default();
        let mut guard = DrawdownPosition::default();
        for (i, nav, held, opening) in [
            (1, "100", "0.03", true),
            (2, "97", "0.07", true),
            (3, if early { "95" } else { "97" }, "0.08", true),
            (4, "99", "0.10", false),
            (5, "95", "0.05", false),
            (6, "94", "0.05", false),
        ] {
            let state = entries.advance(rules, i, &q(nav), true, opening).unwrap();
            guard
                .observe(rules, state, Some(&q(held)), opening, Some(&grid))
                .unwrap();
            if opening {
                assert!(guard.before.is_none());
                assert!(
                    ReductionSource::Account
                        .stages()
                        .iter()
                        .all(|&stage| guard.step(stage).is_none_or(|s| s.target.is_none()))
                );
            } else if i == 4 {
                assert_eq!(guard.before, Some(q("0.10")));
                assert_eq!(
                    guard
                        .split(&q(held), &q("100"), &grid)
                        .unwrap()
                        .unwrap()
                        .sell,
                    q("0.05")
                );
            } else {
                assert!(!guard.needs_reduction());
                for stage in ReductionSource::Account.stages() {
                    let step = guard.step(stage).unwrap();
                    assert_eq!(step.target, Some(q("0.05")));
                    assert_eq!(step.reached_ns, Some(5));
                }
                assert!(!guard.jumped(ReductionSource::Account));
                assert_eq!(
                    guard.step(DrawdownStage::Second).unwrap().trigger_ns,
                    if early { 3 } else { 5 }
                );
            }
        }
    }
}

#[test]
fn untradable_drawdown_reduction_allows_independent_profit_taking() {
    with_pending_partial(|ctx, _| {
        let grid = limit_rules();
        let q = |v: &str| v.parse::<OnlyDecimal>().unwrap();
        // 模拟分钟时钟，持有 3，步长 0.01，最小名义额 5。分别覆盖零手与名义额不足。
        for (prefix, close_bps, minimum) in [
            ("drawdown", 10, "drawdown-below-minimum"),
            ("drawdown", 100, "drawdown-below-minimum"),
            ("daily_loss", 10, "daily-reduce-below-minimum"),
            ("daily_drawdown", 100, "daily-reduce-below-minimum"),
            ("daily_loss", 9999, "daily-reduce-below-minimum"),
        ] {
            let mut values = ctx.params.clone();
            for (key, n) in [
                ("drawdown_trigger_bps", 100),
                ("drawdown_size_bps", 7500),
                (&format!("{prefix}_reduce_bps"), 300),
                (&format!("{prefix}_reduce_close_bps"), close_bps),
            ] {
                values.insert(key.into(), StrategyParameter::Integer(n));
            }
            let policy = Management::parse(&values).unwrap();
            for mode in [ExitMode::SpotTarget, ExitMode::ContractOrder] {
                let mut clock = OrderClock::new(mode);
                let mut apply = |minute: i64, nav: &str, price: &str, native: bool| {
                    let now = OnlyTimestamp::from_unix_nanos((minute * 60_000_000_000).into());
                    let view = InstrumentContext {
                        open_orders: &[],
                        params: &values,
                        time: DecisionTime {
                            as_of: &now,
                            visible_until: &now,
                            calendar_version: "test",
                        },
                        account: AccountSummary {
                            timestamp: &now,
                            total_equity: &q(nav),
                            ..ctx.account
                        },
                        limit_basis: Some(LimitBasis {
                            close: &q(price),
                            tick: grid.price_tick(),
                            rules: Some(&grid),
                        }),
                        ..ctx
                    };
                    let decision = if native {
                        match mode {
                            ExitMode::SpotTarget => {
                                InstrumentDecision::target_quantity(q("2"), "native-sell")
                            }
                            ExitMode::ContractOrder => LongAction::Close(q("1"))
                                .contract_decision(&view, ["native-sell"; 3]),
                        }
                    } else {
                        InstrumentDecision::hold("idle")
                    };
                    clock.apply(policy, &view, decision.unwrap()).unwrap()
                };
                assert_eq!(apply(1, "100", "100", false).reason(), "idle");
                assert_eq!(apply(2, "97", "100", false).reason(), minimum);
                let native = apply(3, "97", "100", true);
                assert_eq!(native.reason(), "native-sell");
                match mode {
                    ExitMode::SpotTarget => assert_eq!(native.quantity(), Some(&q("2"))),
                    ExitMode::ContractOrder => assert_eq!(
                        native.order_intent().unwrap().contract_quantity(),
                        Some(&q("1"))
                    ),
                }
                let sale = apply(4, "98", "101", false);
                assert_eq!(sale.reason(), "partial-take-profit");
                let quantity = match mode {
                    ExitMode::SpotTarget => sale.quantity(),
                    ExitMode::ContractOrder => sale.order_intent().unwrap().contract_quantity(),
                };
                assert_eq!(quantity, Some(&q("1.5")));
            }
        }
    });
}

#[test]
fn daily_exit_still_confirms_the_original_buy_without_adding_a_new_reduction() {
    // 受控分钟时钟。第二档先于清仓线，但原买单终结和直接越过两条线在同一收盘可见。
    let rules = Management::parse(
        &[
            ("daily_loss_reduce_bps", 300),
            ("daily_loss_reduce_close_bps", 3000),
            ("second_daily_loss_reduce_bps", 400),
            ("second_daily_loss_reduce_close_bps", 6000),
            ("max_daily_loss_bps", 500),
            ("exit_on_daily_loss", 1),
        ]
        .map(|(k, v)| (k.to_owned(), StrategyParameter::Integer(v)))
        .into(),
    )
    .unwrap();
    let mut c = crate::entry::EntryClock::default();
    let mut g = DrawdownPosition::default();
    let q = |v: &str| v.parse::<OnlyDecimal>().unwrap();
    for (minute, nav, held, opening) in [
        (1, "100", None, false),
        (2, "97", Some("4"), true),
        (3, "95", Some("10"), false),
    ] {
        let s = c
            .advance(
                rules,
                minute * 60_000_000_000,
                &q(nav),
                held.is_some(),
                opening,
            )
            .unwrap();
        g.observe(
            rules,
            s,
            held.map(q).as_ref(),
            opening,
            Some(&limit_rules()),
        )
        .unwrap();
        assert_eq!(s.daily_exit.is_some(), minute == 3);
    }
    assert_eq!(g.daily_before, Some(q("10")));
    let step = g.step(DrawdownStage::Loss).unwrap();
    assert_eq!(step.trigger_ns, 120_000_000_000);
    assert_eq!(step.target, Some(q("7")));
    assert!(g.step(DrawdownStage::SecondLoss).is_none());
    assert!(g.selected().is_none());
}

#[test]
fn daily_reduction_compares_actual_targets_and_keeps_original_trigger() {
    // 模拟 UTC 分钟和 0.01 步长。原买单部分成交跨日，日内高点和日初权益分开使用。
    let rules = Management::parse(
        &[
            ("daily_loss_reduce_bps", 300),
            ("daily_loss_reduce_close_bps", 4000),
            ("daily_drawdown_reduce_bps", 500),
            ("daily_drawdown_reduce_close_bps", 3000),
            ("second_daily_drawdown_reduce_bps", 1000),
            ("second_daily_drawdown_reduce_close_bps", 6000),
            ("drawdown_trigger_bps", 100),
            ("drawdown_size_bps", 5000),
            ("drawdown_reduce_bps", 500),
            ("drawdown_reduce_close_bps", 3000),
        ]
        .map(|(k, v)| (k.to_owned(), StrategyParameter::Integer(v)))
        .into(),
    )
    .unwrap();
    let grid = limit_rules();
    let q = |v: &str| v.parse::<OnlyDecimal>().unwrap();
    let mut c = crate::entry::EntryClock::default();
    let mut g = DrawdownPosition::default();
    for (minute, nav, held, opening, expected) in [
        (1436_i64, "100", None, false, None),
        (1437, "110", None, true, None),
        (1438, "104.5", None, true, Some(DrawdownStage::Intraday)),
        (1439, "97", Some("4"), true, Some(DrawdownStage::First)),
        (
            1440,
            "115",
            Some("10"),
            false,
            Some(DrawdownStage::SecondIntraday),
        ),
        (
            1441,
            "100",
            Some("7"),
            false,
            Some(DrawdownStage::SecondIntraday),
        ),
        (1442, "97", Some("4"), false, None),
        (1443, "98", None, false, None),
    ] {
        let s = c
            .advance(
                rules,
                minute * 60_000_000_000,
                &q(nav),
                held.is_some(),
                opening,
            )
            .unwrap();
        let held = held.map(q);
        g.observe(rules, s, held.as_ref(), opening, Some(&grid))
            .unwrap();
        assert_eq!(g.selected(), expected);
        if minute == 1440 || minute == 1441 {
            let first = g.step(DrawdownStage::Intraday).unwrap();
            assert_eq!(first.trigger_ns, 1438 * 60_000_000_000);
            assert_eq!(first.daily.as_ref().unwrap().basis, q("110"));
            assert_eq!(
                g.step(DrawdownStage::Loss)
                    .unwrap()
                    .daily
                    .as_ref()
                    .unwrap()
                    .basis,
                q("100")
            );
            let split = g
                .split(held.as_ref().unwrap(), &q("100"), &grid)
                .unwrap()
                .unwrap();
            assert_eq!(split.remaining, q("4"));
            assert_eq!(split.sell, q(if minute == 1440 { "6" } else { "3" }));
        }
    }
    assert!(g.daily_before.is_none());
}

#[test]
fn drawdown_ladder_uses_the_same_basis_through_pending_sales_and_jumps() {
    with_pending_partial(|ctx, _| {
        let grid = limit_rules();
        let q = |v: &str| v.parse::<OnlyDecimal>().unwrap();
        for (prefix, first, second, exit) in [
            (
                "drawdown",
                "drawdown-reduce",
                "drawdown-reduce-2",
                "drawdown-exit",
            ),
            (
                "daily_loss",
                "daily-loss-reduce",
                "daily-loss-reduce-2",
                "daily-loss-exit",
            ),
            (
                "daily_drawdown",
                "daily-drawdown-reduce",
                "daily-drawdown-reduce-2",
                "daily-drawdown-exit",
            ),
        ] {
            let mut params = ctx.params.clone();
            for (key, n) in [
                ("drawdown_reduce_bps", 300),
                ("drawdown_reduce_close_bps", 3000),
                ("second_drawdown_reduce_bps", 500),
                ("second_drawdown_reduce_close_bps", 6000),
                ("stop_loss_bps", 500),
                ("breakeven_after_partial", 1),
                ("max_pending_bars", 2),
            ] {
                params.insert(
                    key.replace("drawdown", prefix),
                    StrategyParameter::Integer(n),
                );
            }
            if prefix == "drawdown" {
                params.insert(
                    "drawdown_trigger_bps".into(),
                    StrategyParameter::Integer(100),
                );
                params.insert("drawdown_size_bps".into(), StrategyParameter::Integer(7500));
                params.insert("drawdown_exit_bps".into(), StrategyParameter::Integer(800));
            } else {
                params.insert(format!("max_{prefix}_bps"), StrategyParameter::Integer(800));
                params.insert(format!("exit_on_{prefix}"), StrategyParameter::Integer(1));
            }
            let rules = Management::parse(&params).unwrap();
            for mode in [ExitMode::SpotTarget, ExitMode::ContractOrder] {
                // 模拟分钟收盘跨 UTC 日界。回报延迟期间只观察，不预扣挂单量。
                let mut minute = 1436_i64;
                let mut tick = |clock: &mut OrderClock,
                                held: &str,
                                price: &str,
                                nav: &str,
                                orders: &[OpenOrder]| {
                    minute += 1;
                    let now = OnlyTimestamp::from_unix_nanos((minute * 60_000_000_000).into());
                    let position =
                        ReadonlyPosition::new(ctx.instrument.clone(), q(held), Some(q("100")))
                            .unwrap();
                    let view = InstrumentContext {
                        params: &params,
                        open_orders: orders,
                        position: Some(&position),
                        time: DecisionTime {
                            as_of: &now,
                            visible_until: &now,
                            calendar_version: "test",
                        },
                        account: AccountSummary {
                            timestamp: &now,
                            total_equity: &q(nav),
                            ..ctx.account
                        },
                        limit_basis: Some(LimitBasis {
                            close: &q(price),
                            tick: grid.price_tick(),
                            rules: Some(&grid),
                        }),
                        ..ctx
                    };
                    clock
                        .apply(rules, &view, InstrumentDecision::hold("idle").unwrap())
                        .unwrap()
                };
                let check = |d: InstrumentDecision, reason: &str, rest: &str, sell: &str| {
                    assert_eq!(d.reason(), reason);
                    match mode {
                        ExitMode::SpotTarget => assert_eq!(d.quantity(), Some(&q(rest))),
                        ExitMode::ContractOrder => {
                            let intent = d.order_intent().unwrap();
                            assert_eq!(intent.contract_quantity(), Some(&q(sell)));
                            assert!(intent.execution_intent().unwrap().reduces_exposure());
                        }
                    }
                };
                let mut c = OrderClock::new(mode);
                tick(&mut c, "10", "100", "100", &[]);
                check(tick(&mut c, "10", "100", "97", &[]), first, "7", "3");
                let mut order = ctx.open_orders[0].clone();
                order.remaining_quantity = Some(q("3"));
                order.status = OpenOrderStatus::Unknown;
                assert_eq!(
                    tick(&mut c, "10", "100", "95", &[order.clone()]).reason(),
                    "order-unconfirmed"
                );
                order.status = OpenOrderStatus::Known(OnlyOrderStatus::PartiallyFilled);
                order.filled_quantity = q("1");
                order.remaining_quantity = Some(q("2"));
                assert_eq!(
                    tick(&mut c, "9", "100", "99", &[order.clone()]).reason(),
                    "partial-pending"
                );
                assert_eq!(
                    tick(&mut c, "9", "100", "99", &[order]).cancel_reason(),
                    Some("pending-timeout")
                );
                // 撤单后实仓为 9。权益反弹不撤销已触发的二档，也不覆盖累计目标。
                check(tick(&mut c, "9", "100", "99", &[]), second, "4", "5");
                assert_eq!(tick(&mut c, "4", "99", "95", &[]).reason(), "idle");
                check(
                    tick(
                        &mut c,
                        "4",
                        "99",
                        if prefix == "drawdown" { "92" } else { "91" },
                        &[],
                    ),
                    exit,
                    "0",
                    "4",
                );

                let mut c = OrderClock::new(mode);
                tick(&mut c, "10", "100", "100", &[]);
                check(tick(&mut c, "10", "101", "95", &[]), second, "4", "6");
                assert_eq!(tick(&mut c, "4", "100", "97", &[]).reason(), "idle");
                let mut c = OrderClock::new(mode);
                tick(&mut c, "10", "100", "100", &[]);
                check(tick(&mut c, "10", "100", "92", &[]), exit, "0", "10");
                let mut c = OrderClock::new(mode);
                tick(&mut c, "10", "100", "100", &[]);
                check(tick(&mut c, "10", "95", "95", &[]), "stop-loss", "0", "10");

                // 首档卖 3 后独立止盈补卖 2，二档只再卖 1。回撤卖出不代替止盈激活保本。
                let mut c = OrderClock::new(mode);
                tick(&mut c, "10", "100", "100", &[]);
                check(tick(&mut c, "10", "100", "97", &[]), first, "7", "3");
                check(
                    tick(&mut c, "7", "101", "99", &[]),
                    "partial-take-profit",
                    "5",
                    "2",
                );
                check(tick(&mut c, "5", "101", "95", &[]), second, "4", "1");
                check(
                    tick(&mut c, "4", "100", "95", &[]),
                    "breakeven-stop",
                    "0",
                    "4",
                );
            }
        }
    });
}

#[test]
fn equity_reduction_keeps_one_target_and_exit_waits_for_verified_remainder() {
    with_pending_partial(|ctx, _| {
        let grid = limit_rules();
        let q = |v: &str| v.parse::<OnlyDecimal>().unwrap();
        let mut values = ctx.params.clone();
        for (key, n) in [
            ("drawdown_trigger_bps", 100),
            ("drawdown_size_bps", 7500),
            ("drawdown_reduce_bps", 300),
            ("drawdown_reduce_close_bps", 4000),
            ("drawdown_exit_bps", 600),
            ("stop_loss_bps", 500),
            ("breakeven_after_partial", 1),
        ] {
            values.insert(key.into(), StrategyParameter::Integer(n));
        }
        let policy = Management::parse(&values).unwrap();
        for mode in [ExitMode::SpotTarget, ExitMode::ContractOrder] {
            // 受控时钟。触线时高点为 100，第二次观察已跨 UTC 日界。
            let mut minute = 1438_i64;
            let mut apply = |clock: &mut OrderClock,
                             held: &str,
                             close: &str,
                             nav: &str,
                             orders: &[OpenOrder]| {
                minute += 1;
                let now = OnlyTimestamp::from_unix_nanos((minute * 60_000_000_000).into());
                let position =
                    ReadonlyPosition::new(ctx.instrument.clone(), q(held), Some(q("100"))).unwrap();
                let equity = q(nav);
                let price = q(close);
                let view = InstrumentContext {
                    params: &values,
                    open_orders: orders,
                    position: Some(&position),
                    time: DecisionTime {
                        as_of: &now,
                        visible_until: &now,
                        calendar_version: "test",
                    },
                    account: AccountSummary {
                        timestamp: &now,
                        total_equity: &equity,
                        ..ctx.account
                    },
                    limit_basis: Some(LimitBasis {
                        close: &price,
                        tick: grid.price_tick(),
                        rules: Some(&grid),
                    }),
                    ..ctx
                };
                clock
                    .apply(policy, &view, InstrumentDecision::hold("idle").unwrap())
                    .unwrap()
            };
            let check = |d: InstrumentDecision, reason: &str, target: &str, sell: &str| {
                assert_eq!(d.reason(), reason);
                if mode == ExitMode::SpotTarget {
                    assert_eq!(d.quantity(), Some(&q(target)));
                } else {
                    assert_eq!(
                        d.order_intent().unwrap().contract_quantity(),
                        Some(&q(sell))
                    );
                    assert!(
                        d.order_intent()
                            .unwrap()
                            .execution_intent()
                            .unwrap()
                            .reduces_exposure()
                    );
                }
            };
            let mut c = OrderClock::new(mode);
            assert_eq!(apply(&mut c, "3", "100", "100", &[]).reason(), "idle");
            assert_eq!(apply(&mut c, "3", "100", "97.0001", &[]).reason(), "idle");
            check(
                apply(&mut c, "3", "100", "97", &[]),
                "drawdown-reduce",
                "1.8",
                "1.2",
            );
            check(
                apply(&mut c, "2.3", "100", "98", &[]),
                "drawdown-reduce",
                "1.8",
                "0.5",
            );
            // 回撤卖出不激活首档保本。止盈另按初仓的一半扣除已减量。
            assert_eq!(apply(&mut c, "1.8", "99", "96", &[]).reason(), "idle");
            check(
                apply(&mut c, "1.8", "101", "96", &[]),
                "partial-take-profit",
                "1.5",
                "0.3",
            );
            check(
                apply(&mut c, "1.5", "100", "96", &[]),
                "breakeven-stop",
                "0",
                "1.5",
            );
            let mut c = OrderClock::new(mode);
            apply(&mut c, "3", "100", "100", &[]);
            // 同一轮实仓先因回撤卖出 1.2，成交可见后触及清仓线，只平余下的 1.8。
            check(
                apply(&mut c, "3", "100", "97", &[]),
                "drawdown-reduce",
                "1.8",
                "1.2",
            );
            check(
                apply(&mut c, "1.8", "99", "94", &[]),
                "drawdown-exit",
                "0",
                "1.8",
            );
            assert_eq!(c.managed_exit(), Some("drawdown-exit"));
            let mut c = OrderClock::new(mode);
            apply(&mut c, "3", "100", "100", &[]);
            let mut order = ctx.open_orders[0].clone();
            order.status = OpenOrderStatus::Unknown;
            assert_eq!(
                apply(&mut c, "3", "99", "94", &[order.clone()]).reason(),
                "order-unconfirmed"
            );
            order.status = OpenOrderStatus::Known(OnlyOrderStatus::Accepted);
            assert_eq!(
                apply(&mut c, "3", "99", "99", std::slice::from_ref(&order)).cancel_reason(),
                Some("partial-exit-cancel")
            );
            assert_eq!(
                apply(&mut c, "3", "99", "99", &[order]).reason(),
                "cancel-pending"
            );
            check(
                apply(&mut c, "2", "99", "99", &[]),
                "drawdown-exit",
                "0",
                "2",
            );
            assert_eq!(c.managed_exit(), Some("drawdown-exit"));
            let mut c = OrderClock::new(mode);
            apply(&mut c, "3", "100", "100", &[]);
            check(apply(&mut c, "3", "95", "94", &[]), "stop-loss", "0", "3");
            let mut c = OrderClock::new(mode);
            apply(&mut c, "0.01", "100", "100", &[]);
            assert_eq!(
                apply(&mut c, "0.01", "100", "97", &[]).reason(),
                "drawdown-below-minimum"
            );
            check(
                apply(&mut c, "0.01", "100", "94", &[]),
                "drawdown-exit",
                "0",
                "0.01",
            );
        }
    });
}

#[test]
fn two_targets_use_visible_fills_and_exit_the_actual_tail() {
    with_pending_partial(|ctx, _| {
        let grid = limit_rules();
        let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let params = |n| StrategyParameter::Integer(n);
        let mut values = ctx.params.clone();
        for (name, n) in [
            ("second_partial_take_profit_bps", 200),
            ("second_partial_close_bps", 2000),
            ("take_profit_bps", 300),
            ("breakeven_after_partial", 1),
            ("trailing_after_partial", 2),
            ("trailing_stop_bps", 50),
        ] {
            values.insert(name.into(), params(n));
        }
        let policy = Management::parse(&values).unwrap();
        let apply = |clock: &mut OrderClock, held: &str, close: &str, orders: &[OpenOrder]| {
            let position =
                ReadonlyPosition::new(ctx.instrument.clone(), q(held), Some(q("100"))).unwrap();
            let price = q(close);
            let view = InstrumentContext {
                time: ctx.time.clone(),
                params: &values,
                position: Some(&position),
                open_orders: orders,
                limit_basis: Some(LimitBasis {
                    close: &price,
                    tick: grid.price_tick(),
                    rules: Some(&grid),
                }),
                ..ctx
            };
            clock
                .apply(policy, &view, InstrumentDecision::hold("idle").unwrap())
                .unwrap()
        };
        for mode in [ExitMode::SpotTarget, ExitMode::ContractOrder] {
            let check = |decision: InstrumentDecision, reason, target, qty| {
                assert_eq!(decision.reason(), reason);
                if mode == ExitMode::SpotTarget {
                    assert_eq!(decision.quantity(), Some(&q(target)));
                } else {
                    assert_eq!(
                        decision.order_intent().unwrap().contract_quantity(),
                        Some(&q(qty))
                    );
                }
            };
            let mut clock = OrderClock::new(mode);
            check(
                apply(&mut clock, "3", "101", &[]),
                "partial-take-profit",
                "1.5",
                "1.5",
            );
            assert_eq!(apply(&mut clock, "3", "100", &[]).reason(), "idle");
            check(
                apply(&mut clock, "3", "101", &[]),
                "partial-take-profit",
                "1.5",
                "1.5",
            );
            assert_eq!(apply(&mut clock, "1.5", "100.1", &[]).reason(), "idle");
            check(
                apply(&mut clock, "1.5", "102", &[]),
                "partial-take-profit-2",
                "0.9",
                "0.6",
            );
            // 委托消失但持仓未减，第二档和移动保护都不能提前生效。
            assert_eq!(apply(&mut clock, "1.5", "101", &[]).reason(), "idle");
            check(
                apply(&mut clock, "1.5", "102", &[]),
                "partial-take-profit-2",
                "0.9",
                "0.6",
            );
            assert_eq!(apply(&mut clock, "0.9", "102", &[]).reason(), "idle");
            check(
                apply(&mut clock, "0.9", "101", &[]),
                "trailing-stop",
                "0",
                "0.9",
            );

            let mut jump = OrderClock::new(mode);
            check(
                apply(&mut jump, "3", "102", &[]),
                "partial-take-profit-2",
                "0.9",
                "2.1",
            );
            assert_eq!(apply(&mut jump, "0.9", "102", &[]).reason(), "idle");
            check(
                apply(&mut jump, "0.9", "100", &[]),
                "breakeven-stop",
                "0",
                "0.9",
            );
            check(
                apply(&mut OrderClock::new(mode), "3", "103", &[]),
                "take-profit",
                "0",
                "3",
            );

            let mut cancel = OrderClock::new(mode);
            apply(&mut cancel, "3", "101", &[]);
            apply(&mut cancel, "1.5", "102", &[]);
            let mut order = ctx.open_orders[0].clone();
            order.remaining_quantity = Some(q("0.6"));
            let pending = std::slice::from_ref(&order);
            assert_eq!(
                apply(&mut cancel, "1.5", "103", pending).cancel_reason(),
                Some("partial-exit-cancel")
            );
            assert_eq!(
                apply(&mut cancel, "1.5", "100", pending).reason(),
                "cancel-pending"
            );
            check(
                apply(&mut cancel, "1.5", "101", &[]),
                "take-profit",
                "0",
                "1.5",
            );
        }
    });
}

#[test]
fn a_staged_entry_cannot_submit_a_second_buy_before_the_first_fill() {
    with_pending_partial(|ctx, _| {
        let buy = OpenOrder {
            side: OnlyOrderSide::Buy,
            reduces_exposure: false,
            ..ctx.open_orders[0].clone()
        };
        let mut params = ctx.params.clone();
        params.insert(
            "quantity".into(),
            StrategyParameter::Decimal("2".parse().unwrap()),
        );
        let policy = Management::parse(&params).unwrap();
        let view = InstrumentContext {
            params: &params,
            position: None,
            open_orders: std::slice::from_ref(&buy),
            ..ctx
        };
        for mode in [ExitMode::SpotTarget, ExitMode::ContractOrder] {
            let more = || match mode {
                ExitMode::SpotTarget => {
                    InstrumentDecision::target_quantity("2".parse().unwrap(), "more").unwrap()
                }
                ExitMode::ContractOrder => LongAction::Open
                    .contract_decision(&view, ["more"; 3])
                    .unwrap(),
            };
            let apply = |policy| OrderClock::new(mode).apply(policy, &view, more()).unwrap();
            let held = apply(policy);
            assert_eq!(held.reason(), "partial-no-increase");
            assert!(held.quantity().is_none() && held.order_intent().is_none());
            assert_eq!(
                apply(Management {
                    max_pending_bars: Some(1),
                    ..policy
                })
                .cancel_reason(),
                Some("pending-timeout")
            );
            assert_eq!(apply(Management::default()).reason(), "more");
            // 无分档的 R 止盈同样只有一张原开仓单。第二笔差额委托会改变初始成本。
            let risk = Management::parse(&BTreeMap::from([
                ("stop_loss_bps".into(), StrategyParameter::Integer(200)),
                (
                    "take_profit_r_milli".into(),
                    StrategyParameter::Integer(3000),
                ),
            ]))
            .unwrap();
            let held = apply(risk);
            assert_eq!(held.reason(), "risk-no-increase");
            assert!(held.quantity().is_none() && held.order_intent().is_none());
            // 初仓确认从首次见单开始。未见持仓时，换单和非零累计成交同样不可信。
            let other = OpenOrder {
                request_id: "other-buy".parse().unwrap(),
                ..buy.clone()
            };
            let inconsistent = OpenOrder {
                status: OpenOrderStatus::Known(OnlyOrderStatus::PartiallyFilled),
                filled_quantity: "1".parse().unwrap(),
                ..buy.clone()
            };
            for orders in [
                vec![other.clone()],
                vec![buy.clone(), other],
                vec![inconsistent],
            ] {
                let mut clock = OrderClock::new(mode);
                clock.apply(policy, &view, more()).unwrap();
                let next = InstrumentContext {
                    time: view.time.clone(),
                    open_orders: &orders,
                    ..view
                };
                assert!(clock.apply(policy, &next, more()).is_err());
                let mut risk_clock = OrderClock::new(mode);
                risk_clock.apply(risk, &view, more()).unwrap();
                assert!(risk_clock.apply(risk, &next, more()).is_err());
            }
        }
    });
}

#[test]
fn time_checks_wait_for_final_opening_cost_and_keep_each_deadline_peak() {
    with_pending_partial(|ctx, _| {
        let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let buy = OpenOrder {
            side: OnlyOrderSide::Buy,
            reduces_exposure: false,
            status: OpenOrderStatus::Known(OnlyOrderStatus::PartiallyFilled),
            filled_quantity: q("1"),
            remaining_quantity: Some(q("1")),
            ..ctx.open_orders[0].clone()
        };
        let initial =
            ReadonlyPosition::new(ctx.instrument.clone(), q("1"), Some(q("100"))).unwrap();
        // 同一买单先以 100 成交一份，余下一份以 102 成交。最终 1R 目标为 103.02。
        let complete =
            ReadonlyPosition::new(ctx.instrument.clone(), q("2"), Some(q("101"))).unwrap();
        let run = |prices: &[&str], stagnation: bool| {
            let params = if stagnation {
                [("stagnation_trigger_r_milli", 1000), ("stagnation_bars", 1)]
            } else {
                [("progress_min_r_milli", 1000), ("progress_check_bars", 1)]
            };
            let rules = Management::parse(
                &params
                    .into_iter()
                    .chain([("stop_loss_bps", 200)])
                    .map(|(k, n)| (k.to_string(), StrategyParameter::Integer(n)))
                    .collect(),
            )
            .unwrap();
            let mut clock = OrderClock::new(ExitMode::SpotTarget);
            let mut reason = String::new();
            for (i, price) in prices.iter().enumerate() {
                let done = i + 1 == prices.len();
                let close = q(price);
                let now = OnlyTimestamp::from_unix_nanos(((i as i64 + 1) * 60_000_000_000).into());
                let view = InstrumentContext {
                    time: DecisionTime {
                        as_of: &now,
                        visible_until: &now,
                        ..ctx.time.clone()
                    },
                    account: AccountSummary {
                        timestamp: &now,
                        ..ctx.account
                    },
                    open_orders: if done {
                        &[]
                    } else {
                        std::slice::from_ref(&buy)
                    },
                    position: Some(if done { &complete } else { &initial }),
                    limit_basis: Some(LimitBasis {
                        close: &close,
                        ..ctx.limit_basis.unwrap()
                    }),
                    ..ctx
                };
                let result = clock
                    .apply(rules, &view, InstrumentDecision::hold("idle").unwrap())
                    .unwrap();
                if !done {
                    assert_eq!(result.reason(), "idle");
                }
                reason = result.reason().to_owned();
            }
            reason
        };
        assert_eq!(run(&["102", "102"], false), "progress-timeout");
        assert_eq!(run(&["102", "102"], true), "idle");
        assert_eq!(run(&["103.02", "102", "102"], false), "idle");
        assert_eq!(
            run(&["101", "102", "104", "104"], false),
            "progress-timeout"
        );
        assert_eq!(run(&["104", "102", "102"], true), "profit-stagnation");
    });
}

#[test]
fn partial_entry_uses_the_position_when_the_original_buy_finishes() {
    with_pending_partial(|ctx, rest| {
        let grid = limit_rules();
        let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let first = ReadonlyPosition::new(ctx.instrument.clone(), q("1"), Some(q("100"))).unwrap();
        let buy = OpenOrder {
            side: OnlyOrderSide::Buy,
            reduces_exposure: false,
            status: OpenOrderStatus::Known(OnlyOrderStatus::PartiallyFilled),
            filled_quantity: q("1"),
            remaining_quantity: Some(q("2")),
            ..ctx.open_orders[0].clone()
        };
        let high = q("101");
        let policy = Management::parse(ctx.params).unwrap();
        let hold = || InstrumentDecision::hold("idle").unwrap();
        // 受控原生回调的同一张开仓买单，剩余量全部成交或部分撤回。
        for (position, half) in [(ctx.position.unwrap(), "1.5"), (rest, "1")] {
            for mode in [ExitMode::SpotTarget, ExitMode::ContractOrder] {
                let mut clock = OrderClock::new(mode);
                let mut view = InstrumentContext {
                    time: ctx.time.clone(),
                    open_orders: std::slice::from_ref(&buy),
                    position: Some(&first),
                    limit_basis: Some(LimitBasis {
                        rules: Some(&grid),
                        tick: grid.price_tick(),
                        close: &high,
                    }),
                    ..ctx
                };
                assert_eq!(clock.apply(policy, &view, hold()).unwrap().reason(), "idle");
                let other = OpenOrder {
                    request_id: "other-buy".parse().unwrap(),
                    ..buy.clone()
                };
                for orders in [vec![other.clone()], vec![buy.clone(), other]] {
                    let mut interrupted = OrderClock::new(mode);
                    interrupted.apply(policy, &view, hold()).unwrap();
                    let ambiguous = InstrumentContext {
                        time: view.time.clone(),
                        open_orders: &orders,
                        ..view
                    };
                    assert!(interrupted.apply(policy, &ambiguous, hold()).is_err());
                }
                view.open_orders = &[];
                view.position = Some(position);
                let sell = clock.apply(policy, &view, hold()).unwrap();
                assert_eq!(sell.reason(), "partial-take-profit");
                if mode == ExitMode::SpotTarget {
                    assert_eq!(sell.quantity(), Some(&q(half)));
                } else {
                    assert_eq!(
                        sell.order_intent().unwrap().contract_quantity(),
                        Some(&q(half))
                    );
                }
            }
        }
    });
}

#[test]
fn author_reduction_cannot_arm_the_first_stop_or_replace_the_actual_target() {
    with_pending_partial(|ctx, rest| {
        let grid = limit_rules();
        let mut params = ctx.params.clone();
        params.insert(
            "breakeven_after_partial".into(),
            StrategyParameter::Integer(1),
        );
        let policy = Management::parse(&params).unwrap();
        let hold = || InstrumentDecision::hold("idle").unwrap();
        let high = "101".parse().unwrap();
        let mut view = InstrumentContext {
            params: &params,
            open_orders: &[],
            limit_basis: Some(LimitBasis {
                rules: Some(&grid),
                tick: grid.price_tick(),
                ..ctx.limit_basis.unwrap()
            }),
            ..ctx
        };
        let mut clock = OrderClock::new(ExitMode::SpotTarget);
        let author = InstrumentDecision::target_quantity("2".parse().unwrap(), "manual").unwrap();
        assert_eq!(
            clock.apply(policy, &view, author).unwrap().reason(),
            "manual"
        );
        view.position = Some(rest);
        // 作者从 3 减到 2，未发过首档止盈单，不能在成本价出现保本清仓。
        assert_eq!(clock.apply(policy, &view, hold()).unwrap().reason(), "idle");
        view.limit_basis.as_mut().unwrap().close = &high;
        let first = clock.apply(policy, &view, hold()).unwrap();
        assert_eq!(first.reason(), "partial-take-profit");
        assert_eq!(first.quantity(), Some(&"1.5".parse().unwrap()));
    });
}

#[test]
fn only_a_continuous_order_can_confirm_a_staged_reduction() {
    with_pending_partial(|ctx, _| {
        let grid = limit_rules();
        let mut params = ctx.params.clone();
        for (k, v) in [
            ("second_partial_take_profit_bps", 200),
            ("second_partial_close_bps", 2000),
            ("trailing_after_partial", 2),
            ("trailing_stop_bps", 50),
        ] {
            params.insert(k.into(), StrategyParameter::Integer(v));
        }
        let policy = Management::parse(&params).unwrap();
        let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let high = q("102");
        let down = q("100.5");
        let rest = ReadonlyPosition::new(ctx.instrument.clone(), q("0.9"), Some(q("100"))).unwrap();
        let mut order = ctx.open_orders[0].clone();
        order.remaining_quantity = Some(q("2.1"));
        let replacement = OpenOrder {
            request_id: "other".parse().unwrap(),
            ..order.clone()
        };
        let mut unknown = order.clone();
        unknown.status = OpenOrderStatus::Unknown;
        unknown.remaining_quantity = None;
        let mut wrong_size = order.clone();
        wrong_size.remaining_quantity = Some(q("1.5"));
        // 首次看到挂单时持仓已从 3 降到 2.4。余量 1.5 与目标 0.9 相符，
        // 但只有本单已成交 0.6 才能把这次减少归给原来的 2.1 手委托。
        let reduced =
            ReadonlyPosition::new(ctx.instrument.clone(), q("2.4"), Some(q("100"))).unwrap();
        let partial = OpenOrder {
            status: OpenOrderStatus::Known(OnlyOrderStatus::PartiallyFilled),
            filled_quantity: q("0.6"),
            ..wrong_size.clone()
        };
        let hold = || InstrumentDecision::hold("idle").unwrap();
        for (orders, first_seen_reduced, expected) in [
            (vec![unknown.clone()], false, "trailing-stop"),
            (vec![unknown], true, "idle"),
            (
                vec![OpenOrder {
                    status: OpenOrderStatus::Unknown,
                    remaining_quantity: None,
                    ..partial.clone()
                }],
                true,
                "trailing-stop",
            ),
            (vec![order.clone(), replacement.clone()], false, "idle"),
            (vec![replacement], false, "idle"),
            (vec![wrong_size.clone()], false, "idle"),
            (vec![partial], true, "trailing-stop"),
            (vec![wrong_size], true, "idle"),
        ] {
            let mut clock = OrderClock::new(ExitMode::SpotTarget);
            let mut view = InstrumentContext {
                time: ctx.time.clone(),
                params: &params,
                open_orders: &[],
                limit_basis: Some(LimitBasis {
                    rules: Some(&grid),
                    tick: grid.price_tick(),
                    close: &high,
                }),
                ..ctx
            };
            assert_eq!(
                clock.apply(policy, &view, hold()).unwrap().reason(),
                "partial-take-profit-2"
            );
            if first_seen_reduced {
                view.position = Some(&reduced);
            } else {
                view.open_orders = std::slice::from_ref(&order);
                assert_eq!(
                    clock.apply(policy, &view, hold()).unwrap().reason(),
                    "partial-pending"
                );
            }
            view.open_orders = &orders;
            clock.apply(policy, &view, hold()).unwrap();
            view.open_orders = &[];
            view.position = Some(&rest);
            view.limit_basis.as_mut().unwrap().close = &down;
            let decision = clock.apply(policy, &view, hold()).unwrap();
            assert_eq!(decision.reason(), expected);
        }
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
fn daily_protection_does_not_duplicate_an_accepted_full_sale() {
    with_pending_partial(|ctx, rest| {
        let grid = limit_rules();
        for (a, b, n, expected, account) in [
            (
                "max_daily_loss_bps",
                "exit_on_daily_loss",
                1,
                "daily-exit-pending",
                false,
            ),
            (
                "daily_loss_reduce_bps",
                "daily_loss_reduce_close_bps",
                3000,
                "sell-pending",
                false,
            ),
            (
                "daily_loss_reduce_bps",
                "daily_loss_reduce_close_bps",
                3000,
                "sell-pending",
                true,
            ),
        ] {
            let mut params = ctx.params.clone();
            params.remove("partial_close_bps");
            params.remove("partial_take_profit_bps");
            params.insert(a.into(), StrategyParameter::Integer(300));
            params.insert(b.into(), StrategyParameter::Integer(n));
            if account {
                params.insert(
                    "drawdown_trigger_bps".into(),
                    StrategyParameter::Integer(100),
                );
                params.insert("drawdown_size_bps".into(), StrategyParameter::Integer(7500));
                params.insert("drawdown_exit_bps".into(), StrategyParameter::Integer(300));
            }
            let policy = Management::parse(&params).unwrap();
            let mut sale = ctx.open_orders[0].clone();
            sale.remaining_quantity = Some(rest.quantity().clone());
            let mut c = OrderClock::new(ExitMode::ContractOrder);
            let initial = InstrumentContext {
                time: DecisionTime { ..ctx.time },
                params: &params,
                position: Some(rest),
                limit_basis: Some(LimitBasis {
                    rules: Some(&grid),
                    ..ctx.limit_basis.unwrap()
                }),
                open_orders: &[],
                ..ctx
            };
            c.apply(policy, &initial, InstrumentDecision::hold("idle").unwrap())
                .unwrap();
            let now = OnlyTimestamp::from_unix_nanos(120_000_000_000_i64.into());
            let pending = InstrumentContext {
                account: AccountSummary {
                    timestamp: &now,
                    total_equity: &"97".parse().unwrap(),
                    ..initial.account
                },
                time: DecisionTime {
                    as_of: &now,
                    visible_until: &now,
                    calendar_version: "test",
                },
                open_orders: &[sale],
                ..initial
            };
            let sell = LongAction::Close(rest.quantity().clone())
                .contract_decision(&pending, ["open", "close", "hold"])
                .unwrap();
            let action = c.apply(policy, &pending, sell).unwrap();
            assert!(action.order_intent().is_none());
            assert_eq!(action.reason(), expected);
        }
    });
}

#[test]
fn daily_exit_waits_for_the_original_order_and_closes_only_visible_lots() {
    with_pending_partial(|ctx, rest| {
        let mut params = ctx.params.clone();
        params.remove("partial_close_bps");
        params.remove("partial_take_profit_bps");
        for (key, value) in [
            ("max_daily_loss_bps", 300),
            ("exit_on_daily_loss", 1),
            ("max_daily_drawdown_bps", 300),
            ("exit_on_daily_drawdown", 1),
            ("stop_loss_bps", 500),
        ] {
            params.insert(key.into(), StrategyParameter::Integer(value));
        }
        let policy = Management::parse(&params).unwrap();
        for mode in [ExitMode::SpotTarget, ExitMode::ContractOrder] {
            let step = |c: &mut OrderClock,
                        t: i64,
                        nav: &str,
                        price: &str,
                        position: Option<&ReadonlyPosition>,
                        orders: &[OpenOrder]| {
                let now = OnlyTimestamp::from_unix_nanos((t * 60_000_000_000).into());
                let view = InstrumentContext {
                    params: &params,
                    open_orders: orders,
                    position,
                    time: DecisionTime {
                        as_of: &now,
                        visible_until: &now,
                        calendar_version: "test",
                    },
                    account: AccountSummary {
                        timestamp: &now,
                        total_equity: &nav.parse().unwrap(),
                        ..ctx.account
                    },
                    limit_basis: Some(LimitBasis {
                        close: &price.parse().unwrap(),
                        ..ctx.limit_basis.unwrap()
                    }),
                    ..ctx
                };
                c.apply(policy, &view, InstrumentDecision::hold("idle").unwrap())
                    .unwrap()
            };
            for buy in [true, false] {
                let mut c = OrderClock::new(mode);
                step(&mut c, 1436, "100", "100", None, &[]);
                let start = if buy { None } else { ctx.position };
                let mut order = ctx.open_orders[0].clone();
                if buy {
                    order.side = OnlyOrderSide::Buy;
                    order.reduces_exposure = false;
                    order.remaining_quantity = Some("2".parse().unwrap());
                }
                assert_eq!(
                    step(&mut c, 1437, "100", "100", start, &[]).reason(),
                    "idle"
                );
                order.status = OpenOrderStatus::Unknown;
                assert_eq!(
                    step(&mut c, 1438, "97", "100", start, &[order.clone()]).reason(),
                    "order-unconfirmed"
                );
                order.status = OpenOrderStatus::Known(OnlyOrderStatus::Accepted);
                assert_eq!(
                    step(&mut c, 1439, "99", "100", start, &[order.clone()]).reason(),
                    if buy {
                        "risk-entry-cancel"
                    } else {
                        "partial-exit-cancel"
                    }
                );
                order.status = OpenOrderStatus::Known(OnlyOrderStatus::PendingCancel);
                assert_eq!(
                    step(&mut c, 1440, "102", "100", start, &[order]).reason(),
                    "cancel-pending"
                );
                let close = step(&mut c, 1441, "102", "100", Some(rest), &[]);
                assert_eq!(close.reason(), "daily-loss-exit");
                if mode == ExitMode::SpotTarget {
                    assert!(close.quantity().unwrap().is_zero());
                } else {
                    assert_eq!(
                        close.order_intent().unwrap().contract_quantity(),
                        Some(rest.quantity())
                    );
                }
                assert_eq!(step(&mut c, 1442, "102", "100", None, &[]).reason(), "idle");
            }
            let mut c = OrderClock::new(mode);
            step(&mut c, 1, "100", "100", ctx.position, &[]);
            assert_eq!(
                step(&mut c, 2, "97", "94", ctx.position, &[]).reason(),
                "stop-loss"
            );
        }
    });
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
fn progress_deadline_cancels_once_and_keeps_the_first_exit_through_a_rebound() {
    with_pending_partial(|mut ctx, _| {
        let mut params = ctx.params.clone();
        for (k, n) in [
            ("stop_loss_bps", 200),
            ("progress_check_bars", 1),
            ("progress_min_r_milli", 1000),
        ] {
            params.insert(k.into(), StrategyParameter::Integer(n));
        }
        let policy = Management::parse(&params).unwrap();
        let mut clock = OrderClock::new(ExitMode::SpotTarget);
        let hold = || InstrumentDecision::hold("hold").unwrap();
        assert_eq!(
            clock.apply(policy, &ctx, hold()).unwrap().reason(),
            "partial-pending"
        );
        assert_eq!(
            clock.apply(policy, &ctx, hold()).unwrap().cancel_reason(),
            Some("partial-exit-cancel")
        );
        let rebound = "105".parse().unwrap();
        let mut up = InstrumentContext {
            time: ctx.time.clone(),
            limit_basis: Some(LimitBasis {
                close: &rebound,
                ..ctx.limit_basis.unwrap()
            }),
            ..ctx
        };
        assert_eq!(
            clock.apply(policy, &up, hold()).unwrap().reason(),
            "cancel-pending"
        );
        up.open_orders = &[];
        let exit = clock.apply(policy, &up, hold()).unwrap();
        assert_eq!(exit.reason(), "progress-timeout");
        assert!(exit.quantity().unwrap().is_zero());
        ctx.open_orders = &[];
        let flat = InstrumentContext {
            position: None,
            time: ctx.time.clone(),
            ..ctx
        };
        clock.apply(policy, &flat, hold()).unwrap();
        assert_eq!(clock.apply(policy, &ctx, hold()).unwrap().reason(), "hold");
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
