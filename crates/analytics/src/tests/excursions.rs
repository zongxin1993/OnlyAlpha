use super::*;
use crate::{PositionCycleOwner, PositionCycleScope};
use onlyalpha_domain::{enums::OnlyCurrencyType, value::OnlyCurrency};

fn key(unix_nanos: i128, sequence: u64) -> CycleEventKey {
    CycleEventKey {
        unix_nanos,
        sequence,
    }
}

fn cycle() -> PositionCycle {
    PositionCycle {
        scope: PositionCycleScope {
            source_ref: "execution-cut-1".into(),
            owner: PositionCycleOwner::StrategyAllocation("allocation-1".into()),
            currency: OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
        },
        instrument: "ABC.XNAS".parse().unwrap(),
        cycle_id: "cycle-1".into(),
        opened: key(10, 2),
        closed: key(20, 4),
    }
}

fn segment(
    start: CycleEventKey,
    end: CycleEventKey,
    low: &str,
    high: &str,
) -> ExcursionObservation {
    ExcursionObservation {
        start,
        end,
        low: low.parse().unwrap(),
        high: high.parse().unwrap(),
    }
}

fn path<'a>(
    cycle: &'a PositionCycle,
    observations: &'a [ExcursionObservation],
) -> ExcursionPath<'a> {
    ExcursionPath {
        cycle,
        source_ref: "market-cut-1",
        sampling_basis: "raw trade prices during cycle",
        coverage: ExcursionCoverage::Verified,
        observations,
    }
}

fn assert_extrema(report: &ExcursionReport, mae: &str, mfe: &str) {
    assert_eq!(report.mae, Metric::Value(mae.parse().unwrap()));
    assert_eq!(report.mfe, Metric::Value(mfe.parse().unwrap()));
}

fn assert_unavailable(report: &ExcursionReport, reason: UnavailableReason) {
    assert_eq!(report.mae, Metric::Unavailable(reason));
    assert_eq!(report.mfe, Metric::Unavailable(reason));
}

#[test]
fn measures_long_and_short_paths_in_currency_units() {
    let cycle = cycle();
    // One unit entered at 100, observed at 95 and 110, then exited at 98.
    for (gross, low, high) in [("-2", "-5", "10"), ("2", "-10", "5")] {
        let observations = [segment(key(12, 1), key(13, 1), low, high)];
        let path = path(&cycle, &observations);
        let report =
            analyze_excursions(&cycle, Some(&gross.parse().unwrap()), Some(&path)).unwrap();
        assert_extrema(&report, low, high);
        assert_eq!(report.calculation_version, EXCURSION_CALCULATION_VERSION);
        assert_eq!(report.cycle, cycle);
        assert_eq!(report.observation_count, 1);
        assert_eq!(
            report.path,
            Some(ExcursionPathMetadata {
                source_ref: path.source_ref.into(),
                sampling_basis: path.sampling_basis.into(),
                coverage: ExcursionCoverage::Verified,
            })
        );
    }
}

#[test]
fn measures_cumulative_pnl_across_partial_closure() {
    let cycle = cycle();
    let observations = [
        // Two units with entry price 100, while prices range from 95 to 110.
        segment(key(11, 1), key(12, 1), "-10", "20"),
        // After selling one unit at 110, price 112 gives 10 realized + 12 open.
        segment(key(14, 1), key(14, 1), "22", "22"),
    ];
    let report = analyze_excursions(
        &cycle,
        Some(&"5".parse().unwrap()),
        Some(&path(&cycle, &observations)),
    )
    .unwrap();
    assert_extrema(&report, "-10", "22");
}

#[test]
fn fill_anchors_account_for_exits_beyond_the_interior_extrema() {
    let cycle = cycle();
    for (gross, point, mae, mfe) in [("8", "1", "0", "8"), ("-8", "-1", "-8", "0")] {
        let observations = [segment(key(15, 1), key(15, 1), point, point)];
        let report = analyze_excursions(
            &cycle,
            Some(&gross.parse().unwrap()),
            Some(&path(&cycle, &observations)),
        )
        .unwrap();
        assert_extrema(&report, mae, mfe);
    }
}

#[test]
fn missing_path_and_missing_closing_pnl_are_unavailable() {
    let cycle = cycle();
    let gross = "3".parse().unwrap();
    let observations = [segment(key(12, 1), key(13, 1), "-1", "2")];
    let verified = path(&cycle, &observations);
    let unverified = ExcursionPath {
        coverage: ExcursionCoverage::Unverified,
        ..verified
    };
    let empty = path(&cycle, &[]);
    for input in [None, Some(&unverified), Some(&empty)] {
        let report = analyze_excursions(&cycle, Some(&gross), input).unwrap();
        assert_unavailable(&report, UnavailableReason::MissingExcursionPath);
        assert_eq!(
            report.observation_count,
            input.map_or(0, |path| path.observations.len())
        );
        assert_eq!(
            report.path.as_ref().map(|path| path.coverage),
            input.map(|path| path.coverage)
        );
    }
    let report = analyze_excursions(&cycle, None, Some(&verified)).unwrap();
    assert_unavailable(&report, UnavailableReason::MissingTradePnl);
}

#[test]
fn permits_a_same_nanosecond_interval_only_between_ordered_fills() {
    let mut cycle = cycle();
    cycle.closed = key(10, 7);
    let observations = [segment(key(10, 3), key(10, 6), "-1", "2")];
    let report = analyze_excursions(
        &cycle,
        Some(&"0".parse().unwrap()),
        Some(&path(&cycle, &observations)),
    )
    .unwrap();
    assert_extrema(&report, "-1", "2");

    let fake_interval = [segment(key(10, 3), key(10, 3), "-1", "2")];
    assert!(matches!(
        analyze_excursions(&cycle, None, Some(&path(&cycle, &fake_interval))),
        Err(AnalyticsError::InvalidInput(_))
    ));
}

#[test]
fn rejects_observations_outside_the_cycle_and_malformed_order_or_pnl() {
    let cycle = cycle();
    let point = segment(key(14, 1), key(14, 1), "2", "2");
    let invalid = [
        vec![segment(key(10, 1), key(10, 1), "-1", "-1")],
        vec![segment(key(20, 5), key(20, 5), "1", "1")],
        vec![segment(key(9, 1), key(12, 1), "-1", "1")],
        vec![segment(key(12, 1), key(21, 1), "-1", "1")],
        vec![segment(cycle.opened, key(12, 1), "-1", "1")],
        vec![segment(key(12, 1), cycle.closed, "-1", "1")],
        vec![segment(key(12, 2), key(12, 1), "-1", "1")],
        vec![segment(key(11, 1), key(12, 1), "1", "-1")],
        vec![point.clone(), point.clone()],
        vec![point.clone(), segment(key(11, 1), key(12, 1), "-1", "1")],
        vec![segment(key(12, 1), key(15, 1), "-1", "1"), point],
    ];
    for observations in &invalid {
        let path = ExcursionPath {
            coverage: ExcursionCoverage::Unverified,
            ..path(&cycle, observations)
        };
        assert!(matches!(
            analyze_excursions(&cycle, None, Some(&path)),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
}

#[test]
fn rejects_wrong_cycle_scope_and_provenance_even_when_path_coverage_is_unverified() {
    let cycle = cycle();
    let mut other_currency = cycle.clone();
    other_currency.scope.currency = OnlyCurrency::new("EUR", 2, OnlyCurrencyType::Fiat).unwrap();
    let other_instrument = PositionCycle {
        instrument: "DEF.XNAS".parse().unwrap(),
        ..cycle.clone()
    };
    let other_cycle = PositionCycle {
        cycle_id: "cycle-2".into(),
        ..cycle.clone()
    };
    let other_boundary = PositionCycle {
        closed: key(20, 5),
        ..cycle.clone()
    };
    let invalid = [
        path(&other_currency, &[]),
        path(&other_instrument, &[]),
        path(&other_cycle, &[]),
        path(&other_boundary, &[]),
        ExcursionPath {
            source_ref: "",
            ..path(&cycle, &[])
        },
        ExcursionPath {
            sampling_basis: " trailing ",
            ..path(&cycle, &[])
        },
    ];
    for input in invalid {
        let path = ExcursionPath {
            coverage: ExcursionCoverage::Unverified,
            ..input
        };
        assert!(matches!(
            analyze_excursions(&cycle, None, Some(&path)),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
}

#[test]
fn enforces_amount_and_sample_limits_without_rounding_inputs_to_output_precision() {
    let cycle = cycle();
    let gross = "0".parse().unwrap();
    let observations = [segment(key(12, 1), key(13, 1), "-1e-64", "1e-64")];
    let report =
        analyze_excursions(&cycle, Some(&gross), Some(&path(&cycle, &observations))).unwrap();
    assert_extrema(&report, "0", "0");

    let out_of_input_range = [segment(key(12, 1), key(13, 1), "0", "1e-65")];
    assert!(matches!(
        analyze_excursions(&cycle, None, Some(&path(&cycle, &out_of_input_range))),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        analyze_excursions(&cycle, Some(&"1e28".parse().unwrap()), None),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        analyze_excursions(
            &cycle,
            Some(&"1e16".parse().unwrap()),
            Some(&path(&cycle, &observations))
        ),
        Err(AnalyticsError::Numeric(_))
    ));
    let too_many = vec![observations[0].clone(); MAX_OBSERVATIONS + 1];
    assert_eq!(
        analyze_excursions(&cycle, Some(&gross), Some(&path(&cycle, &too_many))),
        Err(AnalyticsError::InvalidInput(
            "too many excursion observations"
        ))
    );
}
