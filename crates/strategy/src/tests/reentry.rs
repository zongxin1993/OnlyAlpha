use super::*;
use crate::callback::StrategyParameter;

fn policy(pairs: &[(&str, i64)]) -> StrategyResult<Management> {
    Management::parse(
        &pairs
            .iter()
            .map(|(k, v)| (k.to_string(), StrategyParameter::Integer(*v)))
            .collect(),
    )
}

fn q(v: &str) -> OnlyDecimal {
    v.parse().unwrap()
}

// 模拟一分钟时钟，以 UTC 23:58 为原点。固定成本 100，成交价可与当前收盘不同。
const BASE_MINUTE: i64 = 1438;

fn tick(
    c: &mut ReentryClock,
    rules: Management,
    n: i64,
    price: &str,
    held: bool,
    sale: Option<(&str, &str)>,
) -> StrategyResult<()> {
    c.advance(
        rules,
        (BASE_MINUTE + n) * 60_000_000_000,
        &q(price),
        held.then(|| q("100")).as_ref(),
        Some(&q("1")),
        sale.map(|(why, p)| ClosingFill {
            reason: why.to_owned(),
            price: q(p),
        }),
    )
}

#[test]
fn drawdown_exit_has_its_own_reentry_and_rejects_incomplete_protection() {
    let base = [("drawdown_trigger_bps", 100), ("drawdown_size_bps", 6000)];
    let reduce = ("drawdown_reduce_bps", 200);
    let fraction = ("drawdown_reduce_close_bps", 5000);
    let exit = ("drawdown_exit_bps", 300);
    let second = ("second_drawdown_reduce_bps", 250);
    let total = ("second_drawdown_reduce_close_bps", 7500);
    let two = policy(&[base[0], base[1], reduce, fraction, second, total, exit]).unwrap();
    assert_eq!(two.drawdown.unwrap().second_reduce.unwrap().close_bps, 7500);
    assert!(policy(&[exit]).is_err());
    for invalid in [
        vec![reduce],
        vec![fraction],
        vec![("drawdown_reduce_bps", 0), fraction],
        vec![reduce, ("drawdown_reduce_close_bps", 10000)],
        vec![reduce, fraction, ("drawdown_exit_bps", 200)],
        vec![second, total],
        vec![reduce, fraction, second],
        vec![reduce, fraction, total],
        vec![reduce, fraction, (second.0, 200), total],
        vec![reduce, fraction, (second.0, 10001), total],
        vec![reduce, fraction, second, (total.0, 5000)],
        vec![reduce, fraction, second, (total.0, 10000)],
        vec![reduce, fraction, second, total, (exit.0, 250)],
        vec![("drawdown_exit_bps", 10001)],
        vec![("drawdown_cooldown_bars", 1)],
        vec![("rearm_after_drawdown", 0)],
        vec![("drawdown_reentry_size_bps", 5000)],
    ] {
        assert!(
            policy(&[base.as_slice(), &invalid].concat()).is_err(),
            "{invalid:?}"
        );
    }
    let rules = policy(&[
        base[0],
        base[1],
        exit,
        ("signal_cooldown_bars", 7),
        ("drawdown_cooldown_bars", 2),
        ("rearm_after_drawdown", 1),
        ("drawdown_reentry_size_bps", 4000),
    ])
    .unwrap();
    let mut clock = ReentryClock::default();
    tick(&mut clock, rules, 0, "100", true, None).unwrap();
    tick(
        &mut clock,
        rules,
        1,
        "99",
        false,
        Some(("drawdown-exit", "98")),
    )
    .unwrap();
    assert_eq!(clock.size_bps, Some(4000));
    assert!(clock.state().unwrap().rearm);
    assert_eq!(clock.state().unwrap().cooldown_bars, 2);
    assert_eq!(clock.state().unwrap().remaining, 1);
    assert_eq!(clock.state().unwrap().block(), Some("cooldown"));
    tick(&mut clock, rules, 2, "100", false, None).unwrap();
    assert_eq!(clock.state().unwrap().remaining, 0);
    assert_eq!(clock.state().unwrap().block(), Some("cooldown"));
    tick(&mut clock, rules, 3, "100", false, None).unwrap();
    assert_eq!(clock.state().unwrap().block(), None);
}

#[test]
fn exit_sizes_persist_until_an_actual_new_position_and_never_multiply() {
    let rules = policy(&[
        ("stop_size_bps", 3000),
        ("take_profit_size_bps", 8000),
        ("time_size_bps", 5000),
        ("protection_size_bps", 9000),
        ("signal_size_bps", 7000),
        ("loss_size_after", 1),
        ("loss_size_bps", 6000),
    ])
    .unwrap();
    for (reason, bps) in [
        ("stop-loss", 3000),
        ("take-profit", 8000),
        ("profit-lock", 9000),
        ("progress-timeout", 5000),
        ("condition-close", 7000),
    ] {
        let mut c = ReentryClock::default();
        let mut entries = crate::entry::EntryClock::default();
        entries.advance(rules, 0, &q("100"), false, false).unwrap();
        tick(&mut c, rules, 0, "100", true, None).unwrap();
        entries.advance(rules, 1, &q("100"), true, false).unwrap();
        for i in 1..=4 {
            tick(
                &mut c,
                rules,
                i,
                "101",
                false,
                (i == 1).then_some((reason, "99")),
            )
            .unwrap();
            let status = entries
                .advance(rules, i + 1, &q("99"), false, false)
                .unwrap();
            assert!(c.state().is_none(), "缩量本身没有冷却或解除事件");
            let control = status.size_control(rules, &c);
            assert_eq!(control.exit_bps, Some(bps));
            assert_eq!(control.effective_bps(), bps.min(6000));
        }
        tick(&mut c, rules, 5, "101", true, None).unwrap();
        assert!(c.state().is_none());
        assert_eq!(c.size_bps, None);
    }
}

#[test]
fn exit_loss_and_drawdown_sizes_use_the_strictest_active_limit() {
    for (exit, loss, drawdown, daily) in [
        (5000, 7500, 4000, 6000),
        (3000, 7500, 4000, 6000),
        (5000, 2000, 4000, 6000),
        (4000, 4000, 4000, 4000),
        (5000, 7500, 4000, 2500),
    ] {
        let rules = policy(&[
            ("stop_size_bps", exit),
            ("loss_size_after", 1),
            ("loss_size_bps", loss),
            ("drawdown_trigger_bps", 300),
            ("drawdown_size_bps", drawdown),
            ("daily_loss_trigger_bps", 300),
            ("daily_loss_size_bps", daily),
        ])
        .unwrap();
        // 分别验证 23:59 与 00:00 清仓，换日只重置日内比例。
        for start in [1437, 1438] {
            let mut c = ReentryClock::default();
            let mut entries = crate::entry::EntryClock::default();
            for (n, eq, held, sale) in [
                (0, "100", false, None),
                (1, "100", true, None),
                (2, "97", false, Some(("stop-loss", "97"))),
                (3, "97", false, None),
            ] {
                let minute = start + n;
                tick(&mut c, rules, minute - BASE_MINUTE, "97", held, sale).unwrap();
                let s = entries
                    .advance(rules, minute * 60_000_000_000, &q(eq), held, false)
                    .unwrap();
                let control = s.size_control(rules, &c);
                if n >= 2 {
                    let today = (minute < 1440).then_some(daily);
                    assert_eq!(control.daily_loss_bps, today);
                    assert_eq!(
                        control.effective_bps(),
                        exit.min(loss).min(drawdown).min(today.unwrap_or(10000))
                    );
                    assert_eq!(control.drawdown_bps, Some(drawdown));
                    assert_eq!(control.exit_bps, Some(exit));
                    assert_eq!(control.loss_bps, Some(loss));
                } else {
                    assert_eq!(control.effective_bps(), 10000);
                }
            }
        }
    }
}

#[test]
fn loss_sizes_persist_across_midnight_and_only_profit_restores_them() {
    for staged in [0, 1] {
        let rules = policy(&[
            ("loss_size_after", 1),
            ("loss_size_bps", 7000),
            ("second_loss_size_after", 2),
            ("second_loss_size_bps", 3000),
            ("staged_size_restore", staged),
            ("max_consecutive_losses", 2),
            ("loss_cooldown_bars", 2),
        ])
        .unwrap();
        let mut clock = crate::entry::EntryClock::default();
        // 模拟分钟时钟。跨日、减仓浮盈及空仓等待均不得重置上一轮。
        let mut at = 1434;
        let mut observe = |cash: &str, held| {
            at += 1;
            let status = clock
                .advance(rules, at * 60_000_000_000, &q(cash), held, false)
                .unwrap();
            (
                status.consecutive_losses,
                status
                    .size_control(rules, &ReentryClock::default())
                    .effective_bps(),
                status.size_restored_ns == Some(status.at_ns),
                status.block(),
            )
        };
        observe("100", false);
        observe("101", true);
        assert_eq!(observe("99", false), (1, 7000, false, None));
        observe("98", true);
        assert_eq!(observe("102", true), (1, 7000, false, None));
        assert_eq!(
            observe("98", false),
            (2, 3000, false, Some("loss-cooldown"))
        );
        assert_eq!(
            observe("98", false),
            (2, 3000, false, Some("loss-cooldown"))
        );
        assert_eq!(observe("98", false), (2, 3000, false, None));
        observe("99", true);
        assert_eq!(observe("98", false), (0, 3000, false, None));
        observe("99", true);
        assert_eq!(observe("97", false), (1, 3000, false, None));
        observe("98", true);
        assert_eq!(
            observe("99", false),
            (0, if staged == 1 { 7000 } else { 10000 }, true, None)
        );
        observe("99", true);
        assert_eq!(observe("100", false), (0, 10000, staged == 1, None));
        assert_eq!(observe("100", false), (0, 10000, false, None));
    }
}

#[test]
fn invalid_or_increasing_size_ladders_are_rejected() {
    for bad in [
        vec![("time_size_bps", 0)],
        vec![("signal_size_bps", 10001)],
        vec![("staged_size_restore", 1)],
        vec![("loss_size_after", 1)],
        vec![("loss_size_bps", 9000)],
        vec![("loss_size_after", 1), ("loss_size_bps", 10000)],
        vec![
            ("second_loss_size_after", 2),
            ("second_loss_size_bps", 2000),
        ],
        vec![
            ("loss_size_after", 1),
            ("loss_size_bps", 5000),
            ("second_loss_size_after", 1),
            ("second_loss_size_bps", 4000),
        ],
        vec![
            ("loss_size_after", 1),
            ("loss_size_bps", 5000),
            ("second_loss_size_after", 2),
            ("second_loss_size_bps", 5000),
        ],
    ] {
        assert!(policy(&bad).is_err(), "{bad:?}");
    }
    assert!(policy(&[("signal_size_bps", 10000)]).is_ok());
}

#[test]
fn category_overrides_fallback_and_only_a_confirmed_flat_close_starts_it() {
    let rules = policy(&[
        ("cooldown_bars", 4),
        ("stop_cooldown_bars", 2),
        ("signal_cooldown_bars", 0),
        ("protection_cooldown_bars", 3),
        ("time_cooldown_bars", 1),
    ])
    .unwrap();
    for (reason, count) in [
        ("stop-loss", 2),
        ("condition-close", 0),
        ("take-profit", 4),
        ("profit-lock", 3),
        ("profit-giveback", 3),
        ("breakeven-stop", 3),
        ("trailing-stop", 3),
        ("max-holding", 1),
        ("partial-timeout", 1),
        ("progress-timeout", 1),
        ("profit-stagnation", 1),
    ] {
        let mut c = ReentryClock::default();
        assert!(tick(&mut c, rules, 0, "99", false, Some((reason, "98"))).is_err());
        tick(&mut c, rules, 0, "98", true, None).unwrap();
        assert!(tick(&mut c, rules, 1, "98", true, Some((reason, "98"))).is_err());
        assert!(tick(&mut c, rules, 1, "98", false, None).is_err());
        tick(&mut c, rules, 1, "99", false, Some((reason, "98"))).unwrap();
        for i in 0..=count {
            if i != 0 {
                tick(&mut c, rules, 1 + i, "99", false, None).unwrap();
            }
            let s = c.state().unwrap();
            assert_eq!(s.block(), (i < count).then_some("cooldown"));
            assert_eq!(s.remaining, (count - i - 1).max(0));
        }
        tick(&mut c, rules, 2 + count, "100", true, None).unwrap();
        assert!(c.state().is_none());
    }
}

#[test]
fn recovery_and_pullback_use_fills_and_prior_risk_and_latch_after_consecutive_closes() {
    for (cause, key, fill, line, miss, wait) in [
        (
            "stop-loss",
            "recovery_r_milli",
            "98",
            "99",
            "98.99",
            "reentry-recovery",
        ),
        (
            "take-profit",
            "pullback_r_milli",
            "104",
            "103",
            "103.01",
            "reentry-pullback",
        ),
        (
            "stop-loss",
            "recovery_bps",
            "98",
            "102.9",
            "102.899",
            "reentry-recovery",
        ),
        (
            "take-profit",
            "pullback_bps",
            "104",
            "98.8",
            "98.81",
            "reentry-pullback",
        ),
    ] {
        let bars = if cause == "stop-loss" {
            "recovery_confirm_bars"
        } else {
            "pullback_confirm_bars"
        };
        let rules = policy(&[
            ("stop_atr_milli", 2000),
            ("take_profit_bps", 400),
            (key, 500),
            (bars, 2),
            ("cooldown_bars", 1),
        ])
        .unwrap();
        let mut c = ReentryClock::default();
        tick(&mut c, rules, 0, "100", true, None).unwrap();
        tick(&mut c, rules, 1, line, false, Some((cause, fill))).unwrap();
        assert_eq!(c.state().unwrap().threshold, Some(q(line)));
        for (i, p, n) in [
            (2, miss, 0),
            (3, line, 1),
            (5, line, 1),
            (6, line, 2),
            (7, miss, 2),
        ] {
            tick(&mut c, rules, i, p, false, None).unwrap();
            let s = c.state().unwrap();
            assert_eq!(s.confirmed, n);
            assert_eq!(s.block(), (n < 2).then_some(wait));
            assert_eq!(s.confirmed_ns, (n == 2).then_some(1444 * 60_000_000_000));
        }
    }
}

#[test]
fn frozen_reentry_rejects_missing_inputs_and_conflicting_units() {
    let stop = ("stop_loss_bps", 200);
    let take = ("take_profit_bps", 300);
    for bad in [
        vec![("recovery_bps", 1)],
        vec![("pullback_bps", 1)],
        vec![stop, ("recovery_bps", 10), ("recovery_r_milli", 100)],
        vec![take, ("pullback_bps", 10000)],
        vec![take, ("pullback_r_milli", 500)],
        vec![stop, ("recovery_confirm_bars", 2)],
        vec![take, ("pullback_confirm_bars", 2)],
        vec![("time_cooldown_bars", -1)],
        vec![("fresh_reentry_confirm", 2)],
        vec![("rearm_after_time", 2)],
    ] {
        assert!(policy(&bad).is_err(), "{bad:?}");
    }
    for flag in [0, 1] {
        assert!(
            Management::validate_plan(
                &[(
                    "rearm_after_signal".to_owned(),
                    StrategyParameter::Integer(flag)
                )]
                .into()
            )
            .is_err()
        );
    }
}
