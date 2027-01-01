use super::*;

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
        let status = clock.advance(rules, at * MINUTE, &equity, held).unwrap();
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
            .advance(rules, at * MINUTE, &nav.parse().unwrap(), at > 1436)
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
            .advance(rules, 0, &"0".parse().unwrap(), false)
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
            .advance(rules, at * MINUTE, &nav.parse().unwrap(), false)
            .unwrap();
        assert_eq!(s.drawdown.as_ref().unwrap().stage, stage);
    }
    assert!(
        clock
            .advance(
                Management::default(),
                5 * MINUTE,
                &"50".parse().unwrap(),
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
            .advance(rules, at * MINUTE, &value.parse().unwrap(), long)
            .unwrap();
        assert_eq!(
            (state.consecutive_losses, state.loss_cooldown_remaining),
            (losses, remaining)
        );
        assert_eq!(state.block(), (remaining > 0).then_some("loss-cooldown"));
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
            .advance(rules, at * MINUTE, &value.parse().unwrap(), at != 1434)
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
            .advance(rules, minute * MINUTE, &equity, long)
            .unwrap();
        assert_eq!(state.daily_entries, expected);
        assert_eq!(
            state.block(),
            (expected == 1).then_some("daily-entry-limit")
        );
    }
    assert!(clock.advance(rules, 1443 * MINUTE, &equity, false).is_err());
}
