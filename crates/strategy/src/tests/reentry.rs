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

// 模拟一分钟时钟，归零后第一根跨 UTC 日界。固定成本 100，成交价可与当前收盘不同。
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
        (1438 + n) * 60_000_000_000,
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
