use super::*;

fn pause_rules() -> Management {
    Management::parse(
        &[
            ("drawdown_trigger_bps", 300),
            ("drawdown_size_bps", 5000),
            ("drawdown_pause_bps", 600),
            ("drawdown_resume_bps", 200),
            ("drawdown_pause_bars", 1),
            ("drawdown_probe_size_bps", 2500),
        ]
        .map(|(key, n)| {
            (
                key.to_owned(),
                crate::callback::StrategyParameter::Integer(n),
            )
        })
        .into(),
    )
    .unwrap()
}

#[test]
fn paused_order_must_end_before_probe_and_late_fills_never_consume_a_probe() {
    let mut clock = EntryClock::default();
    let rules = pause_rules();
    // 模拟时钟。原买单先未知，随后迟到成交，完全清仓后才开始真正的试探。
    for (at, nav, held, pending, blocked, entries) in [
        (0, "100", false, false, false, 0),
        (1, "94", false, true, true, 0),
        (2, "94", false, true, true, 0),
        (3, "99", true, true, true, 0),
        (4, "93", true, false, true, 0),
        (5, "93", false, false, false, 0),
        (6, "93", false, true, false, 0),
        (7, "93", true, true, false, 1),
        (8, "93", true, false, false, 1),
    ] {
        let s = clock
            .advance(rules, at * MINUTE, &nav.parse().unwrap(), held, pending)
            .unwrap();
        let p = s.drawdown.as_ref().unwrap().pause.as_ref();
        assert_eq!(s.block().is_some(), blocked, "minute {at}");
        assert_eq!(p.map_or(0, |p| p.entries), entries);
        assert!(p.is_none_or(|v| v.probe_closed_ns.is_none()));
    }
}

#[test]
fn contract_entry_guard_uses_effect_not_side_for_new_and_pending_orders() {
    use crate::{
        callback::{
            AccountSummary, DecisionTime, InstrumentContext, InstrumentDecision, OpenOrder,
            OpenOrderStatus, StrategyFactors,
        },
        management::{ExitMode, OrderClock},
    };
    use onlyalpha_domain::{
        enums::{
            OnlyOrderSide::{Buy, Sell},
            OnlyOrderStatus, OnlyTimeInForce,
        },
        identifiers::OnlyInstrumentId,
        strategy::{OrderIntent, ReadonlyPosition},
        time::OnlyTimestamp,
        trading::{
            OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint,
            OnlyPositionEffect::{Close, Open},
            OnlyPositionMode, OnlyPositionSide,
        },
    };
    let instrument: OnlyInstrumentId = "BTCUSDT.X".parse().unwrap();
    let equity: OnlyDecimal = "100".parse().unwrap();
    let short = ReadonlyPosition::with_side(
        instrument.clone(),
        OnlyPositionSide::Short,
        "1".parse().unwrap(),
        Some(equity.clone()),
    )
    .unwrap();
    let factors = StrategyFactors::new(Default::default());
    let params = Default::default();
    let rules = Management {
        entry_window: Some((60, 120)),
        ..Default::default()
    };
    for (side, effect, constraint, reduces) in [
        (Buy, Close, OnlyExposureConstraint::ReduceOnly, true),
        (Sell, Open, OnlyExposureConstraint::None, false),
    ] {
        let intent = OnlyExecutionIntent::new(
            side,
            OnlyPositionSide::Short,
            effect,
            OnlyCloseScope::Any,
            constraint,
            OnlyPositionMode::Netting,
        )
        .unwrap();
        let decision = InstrumentDecision::contract_order(
            OrderIntent::contract_limit(
                instrument.clone(),
                intent,
                "1".parse().unwrap(),
                equity.clone(),
                OnlyTimeInForce::Gtc,
                "contract",
            )
            .unwrap(),
        )
        .unwrap();
        let order = OpenOrder {
            request_id: "contract".parse().unwrap(),
            instrument: instrument.clone(),
            side,
            reduces_exposure: reduces,
            status: OpenOrderStatus::Known(OnlyOrderStatus::Accepted),
            filled_quantity: "0".parse().unwrap(),
            remaining_quantity: Some("1".parse().unwrap()),
        };
        let at = OnlyTimestamp::from_unix_nanos(MINUTE.into());
        let mut cover;
        let mut ctx = InstrumentContext {
            time: DecisionTime {
                as_of: &at,
                visible_until: &at,
                calendar_version: "test",
            },
            account: AccountSummary {
                timestamp: &at,
                total_equity: &equity,
                cash_available: &equity,
            },
            instrument: &instrument,
            position: reduces.then_some(&short),
            open_orders: &[],
            params: &params,
            factors: &factors,
            previous_factors: None,
            condition_triggers: None,
            limit_basis: None,
        };
        let actual = OrderClock::new(ExitMode::ContractOrder)
            .apply(rules, &ctx, decision.clone())
            .unwrap();
        if reduces {
            assert_eq!(actual, decision);
        } else {
            assert_eq!(actual.reason(), "outside-entry-window");
        }
        // 显式启用净多试探时拒绝反向增险，已有空头的平仓仍可执行。
        let mut guarded = OrderClock::new(ExitMode::ContractOrder);
        let restricted = guarded
            .apply(pause_rules(), &ctx, decision.clone())
            .unwrap();
        if reduces {
            assert_eq!(restricted, decision);
        } else {
            assert_eq!(restricted.reason(), "risk-no-increase");
            let original = OrderClock::new(ExitMode::ContractOrder)
                .apply(Management::default(), &ctx, decision.clone())
                .unwrap();
            assert_eq!(original, decision);
            // 平空单还在途时提交新的开空意图，也不能从挂单分支直接放行。
            cover = order.clone();
            cover.side = Buy;
            cover.reduces_exposure = true;
            ctx.open_orders = std::slice::from_ref(&cover);
            ctx.position = Some(&short);
            let concurrent = OrderClock::new(ExitMode::ContractOrder)
                .apply(pause_rules(), &ctx, decision.clone())
                .unwrap();
            assert_eq!(concurrent.reason(), "risk-no-increase");
            ctx.position = None;
        }
        ctx.open_orders = std::slice::from_ref(&order);
        let hold = InstrumentDecision::hold("wait").unwrap();
        let pending = OrderClock::new(ExitMode::ContractOrder)
            .apply(rules, &ctx, hold)
            .unwrap();
        assert_eq!(
            pending.reason(),
            if reduces { "wait" } else { "risk-entry-cancel" }
        );
    }
}

#[test]
fn windows_include_the_start_exclude_the_end_and_combine_with_daily_caps() {
    let mut clock = EntryClock::default();
    let rules = Management {
        entry_window: Some((1380, 60)),
        max_daily_entries: Some(1),
        ..Default::default()
    };
    let equity = "12".parse().unwrap();
    for (at, held, expected) in [
        (59, false, vec![]),
        (60, false, vec!["outside-entry-window"]),
        (61, true, vec!["daily-entry-limit", "outside-entry-window"]),
        (
            1379,
            false,
            vec!["daily-entry-limit", "outside-entry-window"],
        ),
        (1380, false, vec!["daily-entry-limit"]),
        (1440, false, vec![]),
    ] {
        let status = clock
            .advance(rules, at * MINUTE, &equity, held, false)
            .unwrap();
        assert_eq!(status.active, expected);
        assert_eq!(
            status.paused_since_ns,
            (!expected.is_empty()).then_some(60 * MINUTE)
        );
        assert_eq!(status.resumed, at == 1440);
        if at == 1380 {
            assert_eq!(status.ended, ["outside-entry-window"]);
        }
    }
}

#[test]
fn pause_requires_a_deeper_limit_and_a_bounded_probe() {
    let valid = [
        ("drawdown_trigger_bps", 300),
        ("drawdown_size_bps", 5000),
        ("drawdown_pause_bps", 600),
        ("drawdown_resume_bps", 200),
        ("drawdown_pause_bars", 2),
        ("drawdown_probe_size_bps", 2500),
    ];
    let parse = |params: &[(&str, i64)]| {
        Management::parse(
            &params
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_string(),
                        crate::callback::StrategyParameter::Integer(*v),
                    )
                })
                .collect(),
        )
    };
    let p = parse(&valid).unwrap().drawdown.unwrap().pause.unwrap();
    assert_eq!((p.repause_bars, p.max_entries), (2, 1));
    for i in 0..valid.len() {
        let mut v = valid.to_vec();
        v.remove(i);
        assert!(parse(&v).is_err());
    }
    for invalid in [
        ("drawdown_pause_bps", 300),
        ("drawdown_pause_bps", 10001),
        ("drawdown_resume_bps", 600),
        ("drawdown_resume_bps", -1),
        ("drawdown_pause_bars", 0),
        ("drawdown_probe_size_bps", 0),
        ("drawdown_probe_size_bps", 10000),
        ("drawdown_probe_max_entries", 0),
        ("drawdown_repause_bars", -1),
    ] {
        let mut v = valid.to_vec();
        v.push(invalid);
        assert!(parse(&v).is_err(), "{invalid:?}");
    }
    let mut v = valid.to_vec();
    v.extend([
        ("second_drawdown_trigger_bps", 600),
        ("second_drawdown_size_bps", 4000),
    ]);
    assert!(parse(&v).is_err());
}

#[test]
fn cross_day_pause_counts_only_filled_probes_and_settles_on_flat_equity() {
    use PausePhase::*;
    let rules = Management::parse(
        &[
            ("drawdown_trigger_bps", 300),
            ("drawdown_size_bps", 5000),
            ("drawdown_pause_bps", 600),
            ("drawdown_resume_bps", 200),
            ("drawdown_pause_bars", 2),
            ("drawdown_probe_size_bps", 2500),
            ("drawdown_probe_max_entries", 2),
            ("drawdown_repause_bars", 3),
            ("max_daily_drawdown_bps", 500),
        ]
        .map(|(k, v)| (k.to_owned(), crate::callback::StrategyParameter::Integer(v)))
        .into(),
    )
    .unwrap();
    let mut clock = EntryClock::default();
    // 模拟分钟时钟。跨日不解除暂停，浮盈越过恢复线后仍须实际清仓。
    for (minute, nav, held, phase, remaining, entries, pnl) in [
        (1438, "100", false, None, 0, 0, None),
        (1439, "94", true, Some(Paused), 2, 0, None),
        (1440, "93", true, Some(Paused), 1, 0, None),
        (1441, "92", true, Some(Paused), 0, 0, None),
        (1442, "93", false, Some(Probe), 0, 0, None),
        (1443, "93", false, Some(Probe), 0, 0, None),
        (1444, "94", true, Some(Probe), 0, 1, None),
        (1445, "101", true, Some(Probe), 0, 1, None),
        (1446, "92.99", false, Some(Paused), 3, 1, Some("-0.01")),
        (1447, "92.99", false, Some(Paused), 2, 1, None),
        (1448, "92.99", false, Some(Paused), 1, 1, None),
        (1449, "92.99", false, Some(Probe), 0, 0, None),
        (1450, "93", true, Some(Probe), 0, 1, None),
        (1451, "92.99", false, Some(Probe), 0, 1, Some("0")),
        (1452, "93", true, Some(Probe), 0, 2, None),
        (1453, "92.99", false, Some(Paused), 3, 2, Some("0")),
        (1454, "92.99", false, Some(Paused), 2, 2, None),
        (1455, "92.99", false, Some(Paused), 1, 2, None),
        (1456, "92.99", false, Some(Probe), 0, 0, None),
        (1457, "93", true, Some(Probe), 0, 1, None),
        (1458, "96", false, Some(Recovering), 0, 1, Some("3.01")),
        (1459, "97", true, Some(Recovering), 0, 2, None),
        (1460, "98.98", false, Some(Resumed), 0, 2, Some("2.98")),
        (1461, "94", true, Some(Paused), 2, 0, None),
        (1462, "101", true, Some(Paused), 1, 0, None),
        (1463, "101", true, Some(Resumed), 0, 0, None),
    ] {
        let status = clock
            .advance(rules, minute * MINUTE, &nav.parse().unwrap(), held, false)
            .unwrap();
        let pause = status.drawdown.as_ref().unwrap().pause.as_ref();
        assert_eq!(pause.map(|s| s.phase), phase, "minute {minute}");
        assert_eq!(
            status.active.contains(&"drawdown-pause"),
            phase == Some(Paused)
        );
        assert_eq!(
            status.size_control(rules, &Default::default()).probe_bps,
            phase.filter(|s| s.probing()).map(|_| 2500)
        );
        if let Some(s) = pause {
            assert_eq!((s.remaining, s.entries), (remaining, entries));
            assert_eq!(s.probe_closed_ns == Some(minute * MINUTE), pnl.is_some());
            if let Some(net) = pnl {
                assert_eq!(
                    s.probe_pnl.as_ref().unwrap(),
                    &net.parse::<OnlyDecimal>().unwrap()
                );
            }
            if minute == 1439 {
                assert_eq!(status.active, ["daily-drawdown-limit", "drawdown-pause"]);
            } else if minute == 1440 {
                assert_eq!(status.block(), Some("drawdown-pause"));
            }
        }
    }
}

#[test]
fn daily_size_requires_paired_increasing_lines_and_smaller_sizes() {
    use crate::callback::StrategyParameter::Integer;
    for prefix in ["daily_loss", "daily_drawdown"] {
        let parse = |values: [Option<i64>; 4]| {
            let keys = [
                format!("{prefix}_trigger_bps"),
                format!("{prefix}_size_bps"),
                format!("second_{prefix}_trigger_bps"),
                format!("second_{prefix}_size_bps"),
            ];
            Management::parse(
                &keys
                    .into_iter()
                    .zip(values)
                    .filter_map(|(k, v)| Some((k, Integer(v?))))
                    .collect(),
            )
        };
        let [a, b, c, d] = [1, 9999, 10000, 1].map(Some);
        assert!(!parse([None; 4]).unwrap().controls_size());
        for valid in [[a, b, None, None], [a, b, c, d]] {
            let rules = parse(valid).unwrap();
            assert!(rules.controls_size() && rules.manages_entries() && !rules.protects_position());
        }
        for bad in [
            [a, None, None, None],
            [None, b, None, None],
            [None, None, c, d],
            [a, b, c, None],
            [a, b, None, d],
            [Some(0), b, c, d],
            [a, b, Some(10001), d],
            [a, b, a, d],
            [a, b, c, b],
            [a, c, None, None],
            [a, b, c, Some(0)],
            [a, d, c, b],
        ] {
            assert!(parse(bad).is_err(), "{prefix} {bad:?}");
        }
    }
}

#[test]
fn daily_recovery_requires_its_own_tiers_and_strictly_lower_lines() {
    use crate::callback::StrategyParameter::Integer;
    for source in ["daily_loss", "daily_drawdown"] {
        let parse = |pairs: &[(&str, i64)]| {
            Management::parse(
                &pairs
                    .iter()
                    .map(|(name, n)| (name.replace("source", source), Integer(*n)))
                    .collect(),
            )
        };
        let a = ("source_trigger_bps", 100);
        let b = ("source_size_bps", 7500);
        let c = ("second_source_trigger_bps", 200);
        let d = ("second_source_size_bps", 4000);
        let r = ("source_restore_bps", 50);
        let z = ("second_source_restore_bps", 120);
        let count = ("source_restore_confirm_bars", 2);
        for bad in [
            vec![r],
            vec![a, b, count],
            vec![a, b, z],
            vec![a, b, ("source_restore_bps", 100)],
            vec![a, b, ("source_restore_bps", -1)],
            vec![a, b, c, d, r, ("second_source_restore_bps", 50)],
            vec![a, b, c, d, r, ("second_source_restore_bps", 200)],
            vec![a, b, r, ("source_restore_confirm_bars", 0)],
        ] {
            assert!(parse(&bad).is_err(), "{source} {bad:?}");
        }
        for valid in [
            vec![a, b, ("source_restore_bps", 0)],
            vec![a, b, c, d, z, count],
            vec![a, b, c, d, r, z, count],
        ] {
            assert!(parse(&valid).is_ok());
        }
    }
}

#[test]
fn daily_recovery_steps_only_after_consecutive_closes_and_can_retrigger() {
    use crate::callback::StrategyParameter::Integer;
    // 模拟收盘。两种来源基准相同，含等号、跳档、断档、区间内恶化及恢复中重新加深。
    for source in ["daily_loss", "daily_drawdown"] {
        let rules = Management::parse(
            &[
                ("source_trigger_bps", 100),
                ("source_size_bps", 7500),
                ("source_restore_bps", 50),
                ("second_source_trigger_bps", 200),
                ("second_source_size_bps", 4000),
                ("second_source_restore_bps", 120),
                ("source_restore_confirm_bars", 2),
            ]
            .map(|(k, v)| (k.replace("source", source), Integer(v)))
            .into(),
        )
        .unwrap();
        let mut clock = EntryClock::default();
        for (at, nav, stage, bars, from, trigger) in [
            (0, "100", 0, 0, 0, 0),
            (1, "98", 2, 0, 0, 1),
            (2, "98.79999999", 2, 0, 0, 1),
            (3, "98.8", 2, 1, 0, 1),
            (5, "99", 2, 1, 0, 1),
            (6, "98.9", 2, 0, 0, 1),
            (7, "99.5", 2, 1, 0, 1),
            (8, "99.5", 1, 0, 2, 1),
            (9, "99.5", 1, 1, 0, 1),
            (10, "98", 2, 0, 0, 10),
            (11, "98.8", 2, 1, 0, 10),
            (12, "98.8", 1, 0, 2, 1),
            (13, "99.5", 1, 1, 0, 1),
            (14, "99.5", 0, 0, 1, 0),
            (15, "99", 1, 0, 0, 15),
            (16, "100", 1, 1, 0, 15),
            (17, "100", 0, 0, 1, 0),
            (18, "98", 2, 0, 0, 18),
            (19, "100", 2, 1, 0, 18),
            (20, "100", 1, 0, 2, 18),
            (1440, "100", 0, 0, 0, 0),
            (1441, "99", 1, 0, 0, 1441),
        ] {
            let status = clock
                .advance(rules, at * MINUTE, &nav.parse().unwrap(), true, false)
                .unwrap();
            let progress = if source == "daily_loss" {
                &status.daily_size.loss
            } else {
                &status.daily_size.drawdown
            };
            let hit = progress.current();
            assert_eq!(hit.map_or(0, |s| s.stage), stage, "{source} {at}");
            assert_eq!(hit.map_or(0, |s| s.trigger_ns), trigger * MINUTE);
            assert_eq!(progress.confirmed_bars, bars);
            assert_eq!(progress.recovered.as_ref().map_or(0, |s| s.stage), from);
            assert_eq!(status.daily_size.restored, at == 1440);
            assert_eq!(
                status
                    .size_control(rules, &Default::default())
                    .effective_bps(),
                [10000, 7500, 4000][stage]
            );
            if let Some(hit) = hit {
                assert_eq!(hit.retriggered, matches!(trigger, 10 | 15 | 18));
                assert_eq!(hit.jumped, stage == 2 && matches!(trigger, 1 | 18));
            }
        }
    }
}

#[test]
fn recovering_only_the_second_daily_tier_keeps_the_first_and_probe_limit() {
    use crate::callback::StrategyParameter::Integer;
    let mut rules = Management::parse(
        &[
            ("daily_loss_trigger_bps", 300),
            ("daily_loss_size_bps", 6000),
            ("second_daily_loss_trigger_bps", 600),
            ("second_daily_loss_size_bps", 2000),
            ("second_daily_loss_restore_bps", 400),
        ]
        .map(|(k, v)| (k.into(), Integer(v)))
        .into(),
    )
    .unwrap();
    rules.drawdown = pause_rules().drawdown;
    let mut clock = EntryClock::default();
    // 模拟收盘。日内二档退回时账户仍处于试探期。试探盈利平仓后首档继续生效。
    for (at, nav, held, stage, probe, bps) in [
        (0, "100", false, 0, None, 10000),
        (1, "94", false, 2, None, 2000),
        (2, "96", false, 1, Some(2500), 2500),
        (3, "100", true, 1, Some(2500), 2500),
        (4, "101", false, 1, None, 6000),
        (1440, "101", false, 0, None, 10000),
    ] {
        let s = clock
            .advance(rules, at * MINUTE, &nav.parse().unwrap(), held, false)
            .unwrap();
        let size = s.size_control(rules, &Default::default());
        assert_eq!(s.block(), (at == 1).then_some("drawdown-pause"));
        assert_eq!(s.daily_size.loss.recovered.is_some(), at == 2);
        assert_eq!(s.daily_size.loss.current().map_or(0, |h| h.stage), stage);
        assert_eq!(size.probe_bps, probe);
        assert_eq!(size.effective_bps(), bps);
    }
}

#[test]
fn daily_recovery_is_independent_and_never_releases_a_block() {
    use crate::callback::StrategyParameter::Integer;
    let rules = Management::parse(
        &[
            ("daily_loss_trigger_bps", 100),
            ("daily_loss_size_bps", 4000),
            ("daily_loss_restore_bps", 0),
            ("daily_drawdown_trigger_bps", 100),
            ("daily_drawdown_size_bps", 6000),
            ("daily_drawdown_restore_bps", 0),
            ("daily_drawdown_restore_confirm_bars", 2),
            ("max_daily_loss_bps", 100),
            ("drawdown_trigger_bps", 100),
            ("drawdown_size_bps", 5000),
        ]
        .map(|(k, v)| (k.into(), Integer(v)))
        .into(),
    )
    .unwrap();
    let mut clock = EntryClock::default();
    for (at, nav, bps) in [
        (0, "100", 10000),
        (1, "103", 10000),
        (2, "99", 4000),
        (3, "100", 5000),
        (4, "103", 6000),
        (5, "104", 10000),
        (6, "102", 5000),
        (7, "104", 6000),
        (1440, "104", 10000),
    ] {
        let s = clock
            .advance(rules, at * MINUTE, &nav.parse().unwrap(), false, true)
            .unwrap();
        assert_eq!(
            s.block(),
            (2..1440).contains(&at).then_some("daily-loss-limit")
        );
        assert_eq!(s.daily_size.loss.recovered.is_some(), at == 3);
        assert_eq!(s.daily_size.drawdown.recovered.is_some(), at == 5);
        assert_eq!(
            s.size_control(rules, &Default::default()).effective_bps(),
            bps
        );
        assert_eq!(s.daily_size.restored, at == 1440);
    }
}

#[test]
fn daily_size_latches_each_source_until_utc_rollover_even_while_blocked() {
    use crate::callback::StrategyParameter::Integer;
    let rules = Management::parse(
        &[
            ("daily_loss_trigger_bps", 100),
            ("daily_loss_size_bps", 7000),
            ("second_daily_loss_trigger_bps", 200),
            ("second_daily_loss_size_bps", 3000),
            ("daily_drawdown_trigger_bps", 100),
            ("daily_drawdown_size_bps", 8000),
            ("second_daily_drawdown_trigger_bps", 200),
            ("second_daily_drawdown_size_bps", 4000),
            ("max_daily_loss_bps", 100),
            ("drawdown_trigger_bps", 200),
            ("drawdown_size_bps", 6000),
        ]
        .map(|(k, v)| (k.into(), Integer(v)))
        .into(),
    )
    .unwrap();
    // 模拟收盘，1437 分钟回撤恰为 2%，日初仅亏 0.04%。收盘创新高不解除日内档位。
    let mut clock = EntryClock::default();
    for (at, nav, loss, drawdown, bps, blocked) in [
        (1434, "100", 0, 0, 10000, false),
        (1435, "102", 0, 0, 10000, false),
        (1436, "100.98000001", 0, 0, 10000, false),
        (1437, "99.96", 0, 2, 4000, false),
        (1438, "99", 1, 2, 4000, true),
        (1439, "98", 2, 2, 3000, true),
        (1440, "98", 0, 0, 6000, false),
        (1441, "96.04", 2, 2, 3000, true),
        (1442, "110", 2, 2, 3000, true),
    ] {
        let s = clock
            .advance(rules, at * MINUTE, &nav.parse().unwrap(), true, false)
            .unwrap();
        assert_eq!(s.block().is_some(), blocked);
        assert_eq!(s.daily_size.restored, at == 1440);
        assert_eq!(s.daily_size.loss.current().map_or(0, |v| v.stage), loss);
        assert_eq!(
            s.daily_size.drawdown.current().map_or(0, |v| v.stage),
            drawdown
        );
        assert_eq!(
            s.size_control(rules, &Default::default()).effective_bps(),
            bps
        );
        if at == 1439 || at == 1442 {
            let hit = s.daily_size.drawdown.current().unwrap();
            assert!(hit.jumped);
            assert_eq!(
                hit.trigger_ns,
                if at == 1439 { 1437 } else { 1441 } * MINUTE
            );
            assert_eq!(
                hit.basis,
                if at == 1439 { "102" } else { "98" }.parse().unwrap()
            );
            assert_eq!(
                hit.equity,
                if at == 1439 { "99.96" } else { "96.04" }.parse().unwrap()
            );
            assert_eq!(s.daily_size.loss.current().unwrap().jumped, at == 1442);
        }
    }
}

#[test]
fn drawdown_tiers_follow_visible_equity_across_midnight_and_confirm_recovery() {
    use crate::callback::StrategyParameter::Integer;
    let params = [
        ("drawdown_trigger_bps", 300),
        ("drawdown_size_bps", 7500),
        ("drawdown_restore_bps", 100),
        ("second_drawdown_trigger_bps", 600),
        ("second_drawdown_size_bps", 4000),
        ("second_drawdown_restore_bps", 400),
        ("drawdown_restore_confirm_bars", 2),
        ("max_daily_drawdown_bps", 500),
    ]
    .map(|(k, v)| (k.to_owned(), Integer(v)))
    .into();
    let rules = Management::parse(&params).unwrap();
    let mut clock = EntryClock::default();
    // 模拟分钟时钟，持仓时计入浮盈。只在 1440 分钟重置日内限制。
    for (at, nav, stage, confirmed, bars, new_high, paused) in [
        (1436, "99", 0, 0, 0, false, false),
        (1437, "100", 0, 0, 0, true, false),
        (1438, "97.00000001", 0, 0, 1, false, false),
        (1439, "94", 2, 0, 2, false, true),
        (1440, "96", 2, 1, 3, false, false),
        (1441, "95.99", 2, 0, 4, false, false),
        (1442, "97", 2, 1, 5, false, false),
        (1443, "96.5", 2, 0, 6, false, false),
        (1444, "97", 2, 1, 7, false, false),
        (1446, "99", 2, 1, 8, false, false),
        (1447, "99", 1, 0, 9, false, false),
        (1448, "99", 1, 1, 10, false, false),
        (1449, "99", 0, 0, 11, false, false),
        (1450, "97", 1, 0, 12, false, false),
        (1451, "100", 0, 0, 0, false, false),
        (1452, "101", 0, 0, 0, true, false),
    ] {
        let status = clock
            .advance(rules, at * MINUTE, &nav.parse().unwrap(), at > 1436, false)
            .unwrap();
        let d = status.drawdown.as_ref().unwrap();
        assert_eq!(
            (d.stage, d.confirmed_bars, d.underwater_bars, d.new_high),
            (stage, confirmed, bars, new_high),
            "at {at}"
        );
        assert_eq!(
            d.high_ns,
            if at == 1436 || at == 1452 { at } else { 1437 } * MINUTE
        );
        assert_eq!(status.block().is_some(), paused);
        assert_eq!(
            status
                .size_control(rules, &Default::default())
                .effective_bps(),
            [10000, 7500, 4000][stage]
        );
        assert_eq!(d.reduced_ns == Some(at * MINUTE), matches!(at, 1439 | 1450));
        assert_eq!(
            d.restored_ns == Some(at * MINUTE),
            matches!(at, 1447 | 1449 | 1451)
        );
    }
}

#[test]
fn drawdown_parameters_and_default_recovery_are_bound_to_their_tier() {
    use crate::callback::StrategyParameter::Integer;
    let parse = |pairs: &[(&str, i64)]| {
        Management::parse(
            &pairs
                .iter()
                .map(|(k, v)| (k.to_string(), Integer(*v)))
                .collect(),
        )
    };
    let a = ("drawdown_trigger_bps", 300);
    let b = ("drawdown_size_bps", 7500);
    let c = ("second_drawdown_trigger_bps", 600);
    let d = ("second_drawdown_size_bps", 5000);
    for invalid in [
        vec![a],
        vec![b],
        vec![c, d],
        vec![a, b, c],
        vec![("drawdown_restore_confirm_bars", 1)],
        vec![a, b, ("drawdown_restore_confirm_bars", 0)],
        vec![a, b, ("drawdown_restore_bps", 300)],
        vec![a, b, ("second_drawdown_restore_bps", 100)],
        vec![a, b, ("second_drawdown_trigger_bps", 300), d],
        vec![a, b, c, ("second_drawdown_size_bps", 7500)],
        vec![
            a,
            b,
            c,
            d,
            ("drawdown_restore_bps", 100),
            ("second_drawdown_restore_bps", 99),
        ],
        vec![("drawdown_trigger_bps", 10001), b],
        vec![a, ("drawdown_size_bps", 10000)],
        vec![a, ("drawdown_size_bps", 0)],
        vec![a, b, ("drawdown_restore_bps", -1)],
    ] {
        assert!(parse(&invalid).is_err(), "{invalid:?}");
    }
    let rules = parse(&[a, b, c, d]).unwrap();
    let plan = rules.drawdown.unwrap();
    assert_eq!(plan.first.restore_bps, 0);
    assert_eq!(plan.second.unwrap().restore_bps, 300);
    let mut clock = EntryClock::default();
    assert!(
        clock
            .advance(rules, 0, &"0".parse().unwrap(), false, false)
            .is_err()
    );
    for (at, nav, stage) in [
        (0, "100", 0),
        (1, "94", 2),
        (2, "97", 1),
        (3, "99", 1),
        (4, "100", 0),
    ] {
        let s = clock
            .advance(rules, at * MINUTE, &nav.parse().unwrap(), false, false)
            .unwrap();
        assert_eq!(s.drawdown.as_ref().unwrap().stage, stage);
    }
    assert!(
        clock
            .advance(
                Management::default(),
                5 * MINUTE,
                &"50".parse().unwrap(),
                false,
                false
            )
            .unwrap()
            .drawdown
            .is_none()
    );
}

#[test]
fn malformed_limits_and_partial_pairs_are_rejected() {
    use crate::callback::StrategyParameter::Integer;
    let parse = |pairs: &[(&str, i64)]| {
        Management::parse(
            &pairs
                .iter()
                .map(|(k, v)| (k.to_string(), Integer(*v)))
                .collect(),
        )
    };
    for key in [
        "max_daily_entries",
        "max_daily_loss_bps",
        "max_daily_drawdown_bps",
        "max_consecutive_losses",
        "loss_cooldown_bars",
    ] {
        assert!(parse(&[(key, 0)]).is_err());
    }
    for key in [
        "max_consecutive_losses",
        "loss_cooldown_bars",
        "entry_start_minute",
        "entry_end_minute",
    ] {
        assert!(parse(&[(key, 1)]).is_err());
    }
    for key in ["max_daily_loss_bps", "max_daily_drawdown_bps"] {
        assert!(parse(&[(key, 10001)]).is_err());
    }
    for (start, end) in [(-1, 2), (1440, 1), (0, 1441), (10, 10)] {
        assert!(parse(&[("entry_start_minute", start), ("entry_end_minute", end)]).is_err());
    }
    assert!(parse(&[("entry_start_minute", 0), ("entry_end_minute", 1440)]).is_ok());
}

#[test]
fn realised_losses_survive_midnight_and_pause_once_per_losing_exit() {
    let rules = Management {
        max_consecutive_losses: Some(2),
        loss_cooldown_bars: Some(2),
        ..Default::default()
    };
    let mut clock = EntryClock::default();
    for (at, long, value, losses, remaining) in [
        (1435, false, "100", 0, 0),
        (1436, true, "80", 0, 0),
        (1437, false, "99", 1, 0),
        (1438, true, "105", 1, 0),
        (1439, false, "98.99", 2, 2),
        (1440, false, "98.99", 2, 1),
        (1441, false, "98.99", 2, 0),
        (1442, true, "97", 2, 0),
        (1443, false, "98.99", 0, 0),
        (1444, true, "98", 0, 0),
        (1445, false, "100", 0, 0),
    ] {
        let state = clock
            .advance(rules, at * MINUTE, &value.parse().unwrap(), long, false)
            .unwrap();
        assert_eq!(
            (state.consecutive_losses, state.loss_cooldown_remaining),
            (losses, remaining)
        );
        assert_eq!(state.block(), (remaining > 0).then_some("loss-cooldown"));
    }
}

#[test]
fn daily_ladders_require_increasing_pairs_before_enabled_exit() {
    use crate::callback::StrategyParameter::Integer;
    for kind in ["daily_loss", "daily_drawdown"] {
        let parse = |values: [Option<i64>; 6]| {
            let names = [
                format!("{kind}_reduce_bps"),
                format!("{kind}_reduce_close_bps"),
                format!("second_{kind}_reduce_bps"),
                format!("second_{kind}_reduce_close_bps"),
                format!("max_{kind}_bps"),
                format!("exit_on_{kind}"),
            ];
            Management::parse(
                &names
                    .into_iter()
                    .zip(values)
                    .filter_map(|(k, v)| Some((k, Integer(v?))))
                    .collect(),
            )
        };
        let valid = [
            Some(100),
            Some(2500),
            Some(200),
            Some(5000),
            Some(201),
            Some(1),
        ];
        assert!(parse(valid).unwrap().has_daily_reduction());
        for (i, v) in [
            (0, None),
            (1, None),
            (2, None),
            (3, None),
            (0, Some(0)),
            (1, Some(0)),
            (2, Some(100)),
            (3, Some(2500)),
            (3, Some(10000)),
            (4, Some(200)),
        ] {
            let mut bad = valid;
            bad[i] = v;
            assert!(parse(bad).is_err());
        }
        assert!(parse([None, None, Some(100), Some(5000), None, None]).is_err());
        assert!(parse([Some(10000), Some(9999), None, None, None, None]).is_ok());
        assert!(parse([Some(10001), Some(9999), None, None, None, None]).is_err());
        assert!(parse([Some(200), Some(1), None, None, Some(100), Some(0)]).is_ok());
    }
}

#[test]
fn daily_exit_needs_its_own_limit_and_keeps_the_first_basis_until_flat() {
    use crate::callback::StrategyParameter::Integer;
    for (key, other) in [
        ("exit_on_daily_loss", "max_daily_drawdown_bps"),
        ("exit_on_daily_drawdown", "max_daily_loss_bps"),
    ] {
        for flag in [-1, 0, 1, 2] {
            let params = [(key.into(), Integer(flag)), (other.into(), Integer(300))].into();
            assert_eq!(Management::parse(&params).is_ok(), flag == 0);
        }
    }
    let mut clock = EntryClock::default();
    let rules = Management {
        max_daily_loss_bps: Some(300),
        max_daily_drawdown_bps: Some(500),
        exit_on_daily_loss: true,
        exit_on_daily_drawdown: true,
        ..Default::default()
    };
    // 模拟日界，日内高点先触线，之后日亏损也触线并反弹。新日只等实仓归零。
    for (t, nav, holding, pending, reason) in [
        (1435, "100", false, false, None),
        (1436, "110", true, false, None),
        (1437, "104.50000001", true, false, None),
        (1438, "104.5", true, false, Some("daily-drawdown-exit")),
        (1439, "97", true, false, Some("daily-drawdown-exit")),
        (1440, "111", true, false, Some("daily-drawdown-exit")),
        (1441, "111", false, false, None),
        (2879, "103", false, true, Some("daily-loss-exit")),
        (2880, "104", false, true, Some("daily-loss-exit")),
        (2881, "106", true, false, Some("daily-loss-exit")),
        (2882, "106", false, false, None),
    ] {
        let s = clock
            .advance(rules, t * MINUTE, &nav.parse().unwrap(), holding, pending)
            .unwrap();
        assert_eq!(s.daily_exit.as_ref().map(|d| d.reason), reason);
        if let Some(d) = &s.daily_exit {
            let (time, basis, equity, bps) = if t < 2879 {
                (1438, "110", "104.5", 500)
            } else {
                (2879, "111", "103", 300)
            };
            assert_eq!((d.trigger_ns, d.threshold_bps), (time * MINUTE, bps));
            assert_eq!(d.basis, basis.parse().unwrap());
            assert_eq!(d.equity, equity.parse().unwrap());
            if t / 1440 != time / 1440 {
                assert_eq!(s.block(), Some("daily-exit-pending"));
            }
        }
        if matches!(t, 1441 | 2882) {
            assert!(s.resumed && s.active.is_empty());
        }
    }
}

#[test]
fn losses_use_open_and_high_separately_latch_until_midnight_and_reset() {
    let rules = Management {
        max_daily_loss_bps: Some(300),
        max_daily_drawdown_bps: Some(500),
        ..Default::default()
    };
    let mut clock = EntryClock::default();
    for (at, value, expected) in [
        (1434, "100", vec![]),
        (1435, "110", vec![]),
        (1436, "104.50000001", vec![]),
        (1437, "104.5", vec!["daily-drawdown-limit"]),
        (1438, "97", vec!["daily-loss-limit", "daily-drawdown-limit"]),
        (
            1439,
            "111",
            vec!["daily-loss-limit", "daily-drawdown-limit"],
        ),
        (1440, "98", vec![]),
        (1441, "95.06", vec!["daily-loss-limit"]),
    ] {
        let status = clock
            .advance(
                rules,
                at * MINUTE,
                &value.parse().unwrap(),
                at != 1434,
                false,
            )
            .unwrap();
        assert_eq!(status.active, expected);
        if at >= 1440 {
            assert_eq!(status.day_open, "98".parse().unwrap());
            assert_eq!(status.day_high, status.day_open);
        }
    }
}

#[test]
fn counts_only_new_positions_and_does_not_recount_across_midnight() {
    let mut clock = EntryClock::default();
    let rules = Management {
        max_daily_entries: Some(1),
        ..Default::default()
    };
    let equity = "100".parse().unwrap();
    for (minute, long, expected) in [
        (1436, false, 0),
        (1437, false, 0),
        (1438, true, 1),
        (1439, true, 1),
        (1440, true, 0),
        (1441, false, 0),
        (1442, true, 1),
        (1443, false, 1),
    ] {
        let state = clock
            .advance(rules, minute * MINUTE, &equity, long, false)
            .unwrap();
        assert_eq!(state.daily_entries, expected);
        assert_eq!(
            state.block(),
            (expected == 1).then_some("daily-entry-limit")
        );
    }
    assert!(
        clock
            .advance(rules, 1443 * MINUTE, &equity, false, false)
            .is_err()
    );
}
