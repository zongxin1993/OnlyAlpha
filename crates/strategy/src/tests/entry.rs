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
