use super::*;
use crate::callback::StrategyParameter;

fn parse(pairs: &[(&str, i64)]) -> StrategyResult<Management> {
    Management::parse(
        &pairs
            .iter()
            .map(|(k, n)| (k.to_string(), StrategyParameter::Integer(*n)))
            .collect(),
    )
}

#[test]
fn frozen_time_exits_require_complete_ordered_targets_and_real_stages() {
    let stop = ("stop_loss_bps", 200);
    let a = ("progress_check_bars", 3);
    let b = ("progress_min_r_milli", 500);
    let c = ("second_progress_check_bars", 6);
    let d = ("second_progress_min_r_milli", 1000);
    let high = ("stagnation_trigger_r_milli", 1000);
    let age = ("stagnation_bars", 3);
    let stage = ("stagnation_after_partial", 1);
    let partial = ("partial_take_profit_bps", 100);
    let size = ("partial_close_bps", 2500);
    for invalid in [
        vec![a, b],
        vec![stop, a],
        vec![stop, b],
        vec![stop, c, d],
        vec![stop, a, b, c],
        vec![stop, ("progress_check_bars", 0), b],
        vec![stop, a, b, ("second_progress_check_bars", 3), d],
        vec![stop, a, b, c, ("second_progress_min_r_milli", 499)],
        vec![age, high],
        vec![stop, high],
        vec![stop, age],
        vec![stage, age],
        vec![stop, partial, size, stage, age, high],
        vec![("partial_timeout_bars", 3)],
        vec![partial, size, ("second_partial_timeout_bars", 3)],
        vec![partial, size, ("partial_timeout_bars", 0)],
    ] {
        assert!(parse(&invalid).is_err(), "{invalid:?}");
    }
    assert!(parse(&[partial, size, stage, age]).is_ok());
}

fn bar(
    clock: &mut HoldingClock,
    rules: Management,
    price: &str,
    filled: Option<PartialStage>,
) -> Option<&'static str> {
    // 受控一分钟收盘，第二根跨 UTC 日界。成本 100，固定止损或入场 ATR 都给出 1R = 2。
    let q = |s: &str| s.parse::<OnlyDecimal>().unwrap();
    let (cost, close, atr) = (q("100"), q(price), q("1"));
    let ns = (1440 + clock.held.unwrap_or(-1)) * 60_000_000_000;
    clock
        .advance(rules, ns, Some(&close), Some(&cost), Some(&atr), filled)
        .unwrap();
    rules
        .for_position(filled)
        .exit_reason(clock, Some((&cost, &close)), Some(&atr))
        .unwrap()
}

#[test]
fn deadline_includes_its_close_but_cannot_be_repaired_by_a_late_peak() {
    let rules = parse(&[
        ("stop_atr_milli", 2000),
        ("progress_check_bars", 1),
        ("progress_min_r_milli", 500),
        ("second_progress_check_bars", 3),
        ("second_progress_min_r_milli", 1500),
        ("max_holding_bars", 3),
    ])
    .unwrap();
    let mut c = HoldingClock::default();
    for close in ["100", "101", "100"] {
        assert_eq!(bar(&mut c, rules, close, None), None);
    }
    assert_eq!(c.reached[0].unwrap().at_ns, 86_400_000_000_000);
    assert_eq!(
        bar(&mut c, rules, "102.999", None),
        Some("progress-timeout")
    );
    assert_eq!(bar(&mut c, rules, "104", None), Some("progress-timeout"));
    assert_eq!(c.reached[1], None);
    assert_eq!(bar(&mut c, rules, "98", None), Some("stop-loss"));
    let mut early = HoldingClock::default();
    assert_eq!(bar(&mut early, rules, "103", None), None);
    assert!(early.reached.iter().all(Option::is_some));
    for _ in 0..2 {
        assert_eq!(bar(&mut early, rules, "100", None), None);
    }
    assert_eq!(bar(&mut early, rules, "100", None), Some("max-holding"));
}

#[test]
fn opening_highs_recover_the_first_crossing_at_final_cost() {
    let rules = parse(&[
        ("stop_loss_bps", 200),
        ("progress_check_bars", 1),
        ("progress_min_r_milli", 1000),
        ("second_progress_check_bars", 3),
        ("second_progress_min_r_milli", 2000),
        ("stagnation_trigger_r_milli", 1000),
        ("stagnation_bars", 2),
    ])
    .unwrap();
    let mut c = HoldingClock::default();
    for (at, close) in [(10, "102"), (20, "104"), (30, "104"), (40, "105")] {
        c.observe_opening(rules.time_exits, at, &close.parse().unwrap())
            .unwrap();
    }
    assert_eq!(c.opening_highs.len(), 3);
    assert_eq!(bar(&mut c, rules, "103", None), None);
    assert!(c.opening_highs.is_empty());
    assert_eq!(c.reached[0].unwrap().at_ns, 10);
    assert_eq!(c.reached[1].unwrap().at_ns, 20);
    assert_eq!(c.stagnation_start.unwrap().at_ns, 10);
    assert_eq!(c.last_high.unwrap().at_ns, 40);
    assert_eq!(c.stagnant_bars(), Some(1));
    assert_eq!(bar(&mut c, rules, "105", None), Some("profit-stagnation"));
}

#[test]
fn stagnation_counts_only_since_activation_and_strict_highs_restart_it() {
    let rules = parse(&[
        ("stop_loss_bps", 200),
        ("stagnation_trigger_r_milli", 1000),
        ("stagnation_bars", 2),
    ])
    .unwrap();
    let mut c = HoldingClock::default();
    for (price, expected) in [
        ("101", None),
        ("101", None),
        ("102", Some(0)),
        ("102", Some(1)),
        ("103", Some(0)),
        ("102", Some(1)),
    ] {
        assert_eq!(bar(&mut c, rules, price, None), None);
        assert_eq!(c.stagnant_bars(), expected);
    }
    assert_eq!(bar(&mut c, rules, "103", None), Some("profit-stagnation"));
    assert_eq!(c.last_high.unwrap().index, 4);
}

#[test]
fn partial_deadlines_start_at_actual_stage_and_do_not_postpone_each_other() {
    let rules = parse(&[
        ("partial_take_profit_bps", 100),
        ("partial_close_bps", 3000),
        ("second_partial_take_profit_bps", 200),
        ("second_partial_close_bps", 3000),
        ("partial_timeout_bars", 3),
        ("second_partial_timeout_bars", 2),
        ("stagnation_after_partial", 2),
        ("stagnation_bars", 2),
    ])
    .unwrap();
    let mut c = HoldingClock::default();
    for _ in 0..4 {
        assert_eq!(bar(&mut c, rules, "104", None), None);
    }
    let first = Some(PartialStage::First);
    let second = Some(PartialStage::Second);
    for filled in [first, first, second] {
        assert_eq!(bar(&mut c, rules, "103", filled), None);
    }
    assert_eq!(c.stagnant_bars(), Some(0));
    assert_eq!(bar(&mut c, rules, "103", second), Some("partial-timeout"));
    let mut jump = HoldingClock::default();
    for _ in 0..2 {
        assert_eq!(bar(&mut jump, rules, "103", second), None);
    }
    assert_eq!(jump.partial_at[0], jump.partial_at[1]);
    assert_eq!(
        bar(&mut jump, rules, "103", second),
        Some("profit-stagnation")
    );
    assert_eq!(
        bar(&mut jump, rules, "104", second),
        Some("partial-timeout")
    );
}
