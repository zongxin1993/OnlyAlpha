use super::*;
use crate::{CycleEventKey, PositionCycleOwner};
use onlyalpha_domain::{enums::OnlyCurrencyType, value::OnlyCurrency};

fn settings() -> TradeStatisticsSettings {
    TradeStatisticsSettings {
        scope: PositionCycleScope {
            source_ref: "frozen-run:example".into(),
            owner: PositionCycleOwner::StrategyAllocation("strategy-1".into()),
            currency: OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
        },
        start_ns: 10,
        end_ns: 100,
    }
}

fn sample(id: &str, opened: i128, closed: i128, gross: Option<&str>) -> ClosedPositionCycle {
    ClosedPositionCycle {
        cycle: PositionCycle {
            scope: settings().scope,
            instrument: "BTC.VENUE".parse().unwrap(),
            cycle_id: id.into(),
            opened: CycleEventKey {
                unix_nanos: opened,
                sequence: 0,
            },
            closed: CycleEventKey {
                unix_nanos: closed,
                sequence: 0,
            },
        },
        gross_realized_pnl: gross.map(|amount| amount.parse().unwrap()),
        charges: Some("0".parse().unwrap()),
        rebates: Some("0".parse().unwrap()),
    }
}

fn value(amount: &str) -> Metric<OnlyDecimal> {
    Metric::Value(amount.parse().unwrap())
}

fn assert_unavailable(report: &TradeStatisticsReport, reason: UnavailableReason) {
    assert_eq!(report.win_rate, Metric::Unavailable(reason));
    assert_eq!(report.profit_factor, Metric::Unavailable(reason));
    assert_eq!(report.payoff_ratio, Metric::Unavailable(reason));
    assert_eq!(report.expectancy, Metric::Unavailable(reason));
}

#[test]
fn payoff_compares_mean_winners_and_losers_after_fees_without_rounding_the_groups() {
    let mut first = sample("a", 0, 10, Some("0.00000000000000000005"));
    first.charges = Some("0.00000000000000000001".parse().unwrap());
    let samples = [
        first,
        sample("b", 11, 12, Some("0.00000000000000000002")),
        sample("c", 13, 14, Some("-0.00000000000000000004")),
        sample("d", 15, 16, Some("0")),
    ];
    let report = analyze_closed_trades(&samples, &settings()).unwrap();
    assert_eq!(report.win_rate, value("0.5"));
    assert_eq!(report.profit_factor, value("1.5"));
    assert_eq!(report.payoff_ratio, value("0.75"));
}

#[test]
fn counts_each_flat_to_flat_cycle_once_and_includes_all_actual_fees() {
    // The projected cycle buys 2 at 100, sells 1 at 110, then closes 1 at 95.
    let mut first = sample("first", 1, 11, Some("5"));
    first.charges = Some("4".parse().unwrap());
    first.rebates = Some("0.5".parse().unwrap());
    let cycle_only = analyze_closed_trades(std::slice::from_ref(&first), &settings()).unwrap();
    assert_eq!(cycle_only.sample_count, 1);
    assert_eq!(cycle_only.expectancy, value("1.5"));

    let mut losing = sample("reopened", 12, 14, Some("1"));
    losing.charges = Some("1.5".parse().unwrap());
    let samples = [first, losing, sample("flat-pnl", 21, 23, Some("0"))];
    let settings = settings();
    let report = analyze_closed_trades(&samples, &settings).unwrap();
    assert_eq!(report.calculation_version, TRADE_STATISTICS_VERSION);
    assert_eq!(report.settings, settings);
    assert_eq!(report.sample_count, 3);
    assert_eq!(report.complete_pnl_count, 3);
    assert_eq!(
        report.outcomes,
        Metric::Value(TradeOutcomeCounts {
            winning: 1,
            losing: 1,
            break_even: 1
        })
    );
    assert_eq!(report.win_rate, value("0.333333333333333333"));
    assert_eq!(report.profit_factor, value("3"));
    assert_eq!(report.expectancy, value("0.333333333333333333"));
    assert_eq!(
        report.holding_periods[0],
        HoldingPeriod {
            cycle: samples[0].cycle.clone(),
            elapsed_nanos: 10
        }
    );
}

#[test]
fn distinguishes_empty_unprofitable_and_zero_loss_samples() {
    let settings = settings();
    let empty = analyze_closed_trades(&[], &settings).unwrap();
    assert_eq!(empty.outcomes, Metric::Value(TradeOutcomeCounts::default()));
    assert_unavailable(&empty, UnavailableReason::EmptySample);
    assert!(empty.holding_periods.is_empty());

    for (gross, charges, expected_rate, expectancy, factor, outcomes) in [
        (
            "2",
            "0",
            "1",
            "2",
            Metric::Unavailable(UnavailableReason::ZeroDenominator),
            TradeOutcomeCounts {
                winning: 1,
                losing: 0,
                break_even: 0,
            },
        ),
        (
            "1",
            "2",
            "0",
            "-1",
            value("0"),
            TradeOutcomeCounts {
                winning: 0,
                losing: 1,
                break_even: 0,
            },
        ),
        (
            "0",
            "0",
            "0",
            "0",
            Metric::Unavailable(UnavailableReason::ZeroDenominator),
            TradeOutcomeCounts {
                winning: 0,
                losing: 0,
                break_even: 1,
            },
        ),
    ] {
        let mut sample = sample("cycle", 0, 10, Some(gross));
        sample.charges = Some(charges.parse().unwrap());
        let report = analyze_closed_trades(&[sample], &settings).unwrap();
        assert_eq!(report.outcomes, Metric::Value(outcomes));
        assert_eq!(report.win_rate, value(expected_rate));
        assert_eq!(report.expectancy, value(expectancy));
        assert_eq!(report.profit_factor, factor);
        assert_eq!(
            report.payoff_ratio,
            Metric::Unavailable(UnavailableReason::InsufficientSample)
        );
    }
}

#[test]
fn classifies_unrounded_pnl_and_supports_high_precision_inputs() {
    let settings = settings();
    let report = analyze_closed_trades(
        &[
            sample("win", 0, 10, Some("1e-19")),
            sample("loss", 11, 12, Some("-1e-19")),
            sample("flat", 13, 14, Some("0")),
        ],
        &settings,
    )
    .unwrap();
    assert_eq!(
        report.outcomes,
        Metric::Value(TradeOutcomeCounts {
            winning: 1,
            losing: 1,
            break_even: 1
        })
    );
    assert_eq!(report.win_rate, value("0.333333333333333333"));
    assert_eq!(report.profit_factor, value("1"));
    assert_eq!(report.expectancy, value("0"));

    let gain = format!("{}.{}", "9".repeat(28), "7".repeat(64));
    let loss = format!("-{gain}");
    let report = analyze_closed_trades(
        &[
            sample("large-win", 0, 10, Some(&gain)),
            sample("large-loss", 11, 12, Some(&loss)),
        ],
        &settings,
    )
    .unwrap();
    assert_eq!(report.win_rate, value("0.5"));
    assert_eq!(report.profit_factor, value("1"));
    assert_eq!(report.expectancy, value("0"));
}

#[test]
fn missing_any_pnl_component_withholds_the_aggregate_but_preserves_durations() {
    let settings = settings();
    let known = sample("known", 0, 10, Some("2"));
    for unknown in [
        sample("unknown", 11, 12, None),
        ClosedPositionCycle {
            charges: None,
            ..sample("unknown", 11, 12, Some("2"))
        },
        ClosedPositionCycle {
            rebates: None,
            ..sample("unknown", 11, 12, Some("2"))
        },
    ] {
        let report = analyze_closed_trades(&[known.clone(), unknown.clone()], &settings).unwrap();
        assert_eq!(report.sample_count, 2);
        assert_eq!(report.complete_pnl_count, 1);
        assert_eq!(
            report.outcomes,
            Metric::Unavailable(UnavailableReason::MissingTradePnl)
        );
        assert_eq!(
            report.holding_periods[1],
            HoldingPeriod {
                cycle: unknown.cycle,
                elapsed_nanos: 1
            }
        );
        assert_unavailable(&report, UnavailableReason::MissingTradePnl);
    }
}

#[test]
fn invalid_submitted_amounts_are_rejected_even_when_other_amounts_are_missing() {
    let missing = sample("missing", 0, 10, None);
    let invalid_charge = ClosedPositionCycle {
        charges: Some("-1".parse().unwrap()),
        ..sample("invalid", 11, 12, Some("0"))
    };
    let invalid_rebate = ClosedPositionCycle {
        rebates: Some("-1".parse().unwrap()),
        ..sample("invalid", 11, 12, None)
    };
    for invalid_sample in [invalid_charge, invalid_rebate] {
        assert_eq!(
            analyze_closed_trades(&[missing.clone(), invalid_sample], &settings()),
            Err(AnalyticsError::InvalidInput(
                "position cycle fee amounts must be nonnegative"
            )),
        );
    }
    for bad_amount in ["1e28", "-1e28", "1e-65"] {
        let row = sample("bad-bounds", 0, 10, Some(bad_amount));
        assert!(matches!(
            analyze_closed_trades(&[row], &settings()),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
    let outside_published_range = sample("bad-output", 0, 10, Some("1e16"));
    assert!(matches!(
        analyze_closed_trades(&[outside_published_range], &settings()),
        Err(AnalyticsError::Numeric(_))
    ));
}

#[test]
fn uses_close_window_and_exact_event_time_including_zero_duration() {
    let settings = settings();
    let mut same_tick = sample("same-tick", 99, 99, Some("-1"));
    same_tick.cycle.closed.sequence = 1;
    let pre_window = sample("pre-window-entry", -10, 10, Some("1"));
    let samples = [same_tick, pre_window];
    let report = analyze_closed_trades(&samples, &settings).unwrap();
    assert_eq!(report.holding_periods[0].elapsed_nanos, 0);
    assert_eq!(report.holding_periods[1].elapsed_nanos, 20);

    for sample in [
        sample("before-window", 1, 9, Some("0")),
        sample("window-end", 1, 100, Some("0")),
        sample("same-event", 10, 10, Some("0")),
        sample("reversed", 20, 10, Some("0")),
        sample("overflow", i128::MIN, 10, Some("0")),
    ] {
        assert!(matches!(
            analyze_closed_trades(&[sample], &settings),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
    let bad_window = TradeStatisticsSettings {
        end_ns: settings.start_ns,
        ..settings
    };
    assert!(matches!(
        analyze_closed_trades(&[], &bad_window),
        Err(AnalyticsError::InvalidInput(_))
    ));
}

#[test]
fn rejects_overlapping_cycles_of_the_same_instrument_regardless_of_input_order_and_id() {
    let first = sample("first", 10, 30, Some("0"));
    let overlapping = sample("overlap", 20, 40, Some("0"));
    let renamed = sample("renamed", 10, 30, Some("0"));
    let same_boundary = sample("same-boundary", 30, 40, Some("0"));
    for second in [overlapping, renamed, same_boundary] {
        assert_eq!(
            analyze_closed_trades(&[second, first.clone()], &settings()),
            Err(AnalyticsError::InvalidInput("overlapping position cycles")),
        );
    }
    let different_time_same_id = sample("first", 40, 50, Some("0"));
    assert_eq!(
        analyze_closed_trades(&[first, different_time_same_id], &settings()),
        Err(AnalyticsError::InvalidInput("duplicate position cycle")),
    );
}

#[test]
fn accepts_distinct_instruments_in_parallel_and_reopening_at_a_later_same_time_key() {
    let first = sample("first", 10, 20, Some("0"));
    let mut parallel = sample("first", 11, 31, Some("1"));
    parallel.cycle.instrument = "BTC.OTHER".parse().unwrap();
    let mut reopen = sample("reopen", 20, 30, Some("-1"));
    reopen.cycle.opened.sequence = 1;
    let report = analyze_closed_trades(&[parallel, reopen, first], &settings()).unwrap();
    assert_eq!(report.sample_count, 3);
    assert_eq!(report.profit_factor, value("1"));
}

#[test]
fn rejects_inconsistent_scope_malformed_metadata_and_an_oversize_sample() {
    let row = sample("one", 0, 10, Some("0"));
    let settings = settings();
    let mut other_source = row.clone();
    other_source.cycle.scope.source_ref = "frozen-run:other".into();
    let mut other_owner = row.clone();
    other_owner.cycle.scope.owner = PositionCycleOwner::Account("strategy-1".into());
    let mut other_currency = row.clone();
    other_currency.cycle.scope.currency =
        OnlyCurrency::new("CNY", 2, OnlyCurrencyType::Fiat).unwrap();
    for mismatch in [other_source, other_owner, other_currency] {
        assert_eq!(
            analyze_closed_trades(&[mismatch], &settings),
            Err(AnalyticsError::InvalidInput(
                "trade statistics scope mismatch"
            ))
        );
    }
    let mut malformed_id = row.clone();
    malformed_id.cycle.cycle_id = " cycle-with-leading-space".into();
    assert!(matches!(
        analyze_closed_trades(&[malformed_id], &settings),
        Err(AnalyticsError::InvalidInput(_))
    ));
    let oversize = vec![row; MAX_OBSERVATIONS + 1];
    assert_eq!(
        analyze_closed_trades(&oversize, &settings),
        Err(AnalyticsError::InvalidInput(
            "too many closed position cycles"
        )),
    );
}
