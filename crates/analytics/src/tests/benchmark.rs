use super::*;
use crate::{PeriodReturn, ReturnBasis};
use onlyalpha_domain::{enums::OnlyCurrencyType, value::OnlyCurrency};

const DAY: i128 = 86_400_000_000_000;
const THREE_PERIODS: [i128; 4] = [0, DAY, 2 * DAY, 3 * DAY];

fn metadata(series_id: &str, cost_basis: &str) -> ReturnSeriesMetadata {
    ReturnSeriesMetadata {
        series_id: series_id.into(),
        source_ref: format!("frozen:{series_id}:2026-12"),
        currency: OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
        basis: ReturnBasis::Total,
        cost_basis: cost_basis.into(),
    }
}

fn settings(periods_per_year: u32, risk_free_per_period: &str) -> BenchmarkSettings {
    BenchmarkSettings {
        periods_per_year: NonZeroU32::new(periods_per_year).unwrap(),
        risk_free_per_period: risk_free_per_period.parse().unwrap(),
    }
}

fn observations(boundaries: &[i128], values: &[&str]) -> Vec<PeriodReturn> {
    assert_eq!(boundaries.len(), values.len() + 1);
    boundaries
        .windows(2)
        .zip(values)
        .map(|(interval, value)| PeriodReturn {
            start_nanos: interval[0],
            end_nanos: interval[1],
            simple_return: value.parse().unwrap(),
        })
        .collect()
}

fn series<'a>(
    metadata: &'a ReturnSeriesMetadata,
    observations: &'a [PeriodReturn],
) -> ReturnSeries<'a> {
    ReturnSeries {
        metadata,
        observations,
    }
}

fn fixed(boundaries: &[i128]) -> PeriodAxis<'_> {
    PeriodAxis {
        boundaries,
        frequency: PeriodFrequency::Fixed { nanos: DAY },
    }
}

fn compare(
    axis: PeriodAxis<'_>,
    strategy: &[PeriodReturn],
    benchmark: &[PeriodReturn],
    settings: &BenchmarkSettings,
) -> Result<BenchmarkReport, AnalyticsError> {
    analyze_benchmark(
        axis,
        series(&metadata("strategy", "after-fees"), strategy),
        series(&metadata("index", "index-without-trading-costs"), benchmark),
        settings,
    )
}

fn value(expected: &str) -> Metric<OnlyDecimal> {
    Metric::Value(expected.parse().unwrap())
}

fn unavailable(report: &BenchmarkReport, reason: UnavailableReason) {
    assert_eq!(report.beta, Metric::Unavailable(reason));
    assert_eq!(report.alpha_per_period, Metric::Unavailable(reason));
    assert_eq!(
        report.alpha_annualized_arithmetic,
        Metric::Unavailable(reason)
    );
    assert_eq!(
        report.information_ratio_annualized,
        Metric::Unavailable(reason)
    );
}

#[test]
fn benchmark_regression_and_active_return_use_separate_inputs() {
    let benchmark = observations(&THREE_PERIODS, &["-.02", "0", ".02"]);
    let strategy = observations(&THREE_PERIODS, &["-.03", ".01", ".05"]);
    let run = |risk_free| {
        compare(
            fixed(&THREE_PERIODS),
            &strategy,
            &benchmark,
            &settings(4, risk_free),
        )
        .unwrap()
    };
    let report = run("0");
    assert_eq!(report.beta, value("2"));
    assert_eq!(report.alpha_per_period, value(".01"));
    assert_eq!(report.alpha_annualized_arithmetic, value(".04"));
    assert_eq!(report.information_ratio_annualized, value("1"));

    let shifted = run(".005");
    assert_eq!(shifted.beta, value("2"));
    assert_eq!(shifted.alpha_per_period, value(".015"));
    assert_eq!(shifted.alpha_annualized_arithmetic, value(".06"));
    assert_eq!(shifted.information_ratio_annualized, value("1"));

    let opposing = observations(&THREE_PERIODS, &[".05", ".01", "-.03"]);
    let report = compare(
        fixed(&THREE_PERIODS),
        &opposing,
        &benchmark,
        &settings(4, "0"),
    )
    .unwrap();
    assert_eq!(report.beta, value("-2"));
    assert_eq!(report.alpha_per_period, value(".01"));
    assert_eq!(
        report.information_ratio_annualized,
        value(".333333333333333333")
    );
}

#[test]
fn alpha_uses_an_exact_regression_fraction_before_annualizing() {
    let boundaries = [0, DAY, 2 * DAY];
    let strategy = observations(&boundaries, &["0", "1"]);
    let benchmark = observations(&boundaries, &["1", "4"]);
    let report = compare(fixed(&boundaries), &strategy, &benchmark, &settings(6, "0")).unwrap();
    assert_eq!(report.beta, value(".333333333333333333"));
    assert_eq!(report.alpha_per_period, value("-.333333333333333333"));
    assert_eq!(report.alpha_annualized_arithmetic, value("-2"));
    assert_eq!(
        report.information_ratio_annualized,
        value("-3.464101615137754587")
    );
}

#[test]
fn regression_and_active_return_detect_their_own_zero_variances() {
    let varied = observations(&THREE_PERIODS, &["-.01", ".01", ".03"]);
    let constant = observations(&THREE_PERIODS, &["0", "-0", "0.0"]);
    let settings = settings(4, "-0");
    let matching = compare(fixed(&THREE_PERIODS), &varied, &varied, &settings).unwrap();
    assert_eq!(matching.beta, value("1"));
    assert_eq!(matching.alpha_per_period, value("0"));
    assert_eq!(matching.alpha_annualized_arithmetic, value("0"));
    let unavailable = Metric::Unavailable(UnavailableReason::ZeroDenominator);
    assert_eq!(matching.information_ratio_annualized, unavailable);

    let flat_benchmark = compare(fixed(&THREE_PERIODS), &varied, &constant, &settings).unwrap();
    assert_eq!(flat_benchmark.beta, unavailable);
    assert_eq!(flat_benchmark.alpha_per_period, unavailable);
    assert_eq!(flat_benchmark.alpha_annualized_arithmetic, unavailable);
    assert_eq!(flat_benchmark.information_ratio_annualized, value("1"));
}

#[test]
fn small_active_and_benchmark_variances_survive_decimal_cancellation() {
    let strategy = observations(
        &THREE_PERIODS,
        &[".019999999999999998", ".02", ".020000000000000002"],
    );
    let benchmark = observations(
        &THREE_PERIODS,
        &[".019999999999999999", ".02", ".020000000000000001"],
    );
    let report = compare(
        fixed(&THREE_PERIODS),
        &strategy,
        &benchmark,
        &settings(4, "0"),
    )
    .unwrap();
    assert_eq!(report.beta, value("2"));
    assert_eq!(report.alpha_per_period, value("-.02"));
    assert_eq!(report.information_ratio_annualized, value("0"));
    let adjusted = compare(
        fixed(&THREE_PERIODS),
        &strategy,
        &benchmark,
        &settings(4, ".02"),
    )
    .unwrap();
    assert_eq!(adjusted.beta, value("2"));
    assert_eq!(adjusted.alpha_per_period, value("0"));
    assert_eq!(adjusted.alpha_annualized_arithmetic, value("0"));
    assert_eq!(adjusted.information_ratio_annualized, value("0"));
}

#[test]
fn benchmark_reports_matching_counts_but_requires_full_coverage() {
    let rows = observations(&THREE_PERIODS, &["0", ".1", ".2"]);
    let settings = settings(4, "0");
    let strategy = [rows[0].clone(), rows[2].clone()];
    let report = compare(fixed(&THREE_PERIODS), &strategy, &rows[1..], &settings).unwrap();
    assert_eq!(report.expected_periods, 3);
    assert_eq!(report.strategy_sample_count, 2);
    assert_eq!(report.benchmark_sample_count, 2);
    assert_eq!(report.matched_sample_count, 1);
    unavailable(&report, UnavailableReason::MissingPeriods);

    let missing = compare(fixed(&THREE_PERIODS[..2]), &rows[..1], &[], &settings).unwrap();
    unavailable(&missing, UnavailableReason::MissingPeriods);
    let single = compare(
        fixed(&THREE_PERIODS[..2]),
        &rows[..1],
        &rows[..1],
        &settings,
    )
    .unwrap();
    unavailable(&single, UnavailableReason::InsufficientSample);
    let empty = compare(fixed(&[]), &[], &[], &settings).unwrap();
    unavailable(&empty, UnavailableReason::EmptySample);
}

#[test]
fn rejects_invalid_axes_and_periods_even_when_the_other_series_is_missing() {
    let rows = observations(&THREE_PERIODS, &["0", ".1", ".2"]);
    let settings = settings(4, "0");
    let invalid = [
        vec![PeriodReturn {
            start_nanos: DAY + 1,
            ..rows[1].clone()
        }],
        vec![PeriodReturn {
            end_nanos: DAY + 1,
            ..rows[0].clone()
        }],
        vec![PeriodReturn {
            end_nanos: 2 * DAY,
            ..rows[0].clone()
        }],
        vec![PeriodReturn {
            start_nanos: -DAY,
            end_nanos: 0,
            ..rows[0].clone()
        }],
        vec![rows[1].clone(), rows[0].clone()],
        vec![rows[0].clone(), rows[0].clone()],
        vec![PeriodReturn {
            simple_return: "-1".parse().unwrap(),
            ..rows[0].clone()
        }],
    ];
    for benchmark in invalid {
        assert!(matches!(
            compare(fixed(&THREE_PERIODS), &[], &benchmark, &settings),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
    let disjoint_axis = fixed(&[0, DAY, 3 * DAY]);
    assert!(matches!(
        compare(disjoint_axis, &[], &[], &settings),
        Err(AnalyticsError::InvalidInput(_))
    ));
}

#[test]
fn reports_the_exact_axis_and_both_sources() {
    let first_boundaries = [0, DAY, 3 * DAY];
    let second_boundaries = [0, 2 * DAY, 3 * DAY];
    let settings = settings(252, ".0001");
    let run = |boundaries: &[i128]| {
        let strategy = observations(boundaries, &[".01", ".03"]);
        let benchmark = observations(boundaries, &[".01", ".02"]);
        compare(
            PeriodAxis {
                boundaries,
                frequency: PeriodFrequency::TradingSession,
            },
            &strategy,
            &benchmark,
            &settings,
        )
        .unwrap()
    };
    let first = run(&first_boundaries);
    let second = run(&second_boundaries);
    assert_eq!(first.calculation_version, BENCHMARK_CALCULATION_VERSION);
    assert_eq!(first.window, Some((0, 3 * DAY)));
    assert_eq!(first.window, second.window);
    assert_eq!(first.frequency, PeriodFrequency::TradingSession);
    assert_eq!(first.frequency, second.frequency);
    assert_eq!(first.expected_periods, second.expected_periods);
    assert_eq!(first.matched_sample_count, 2);
    assert_eq!(first.period_boundaries, first_boundaries);
    assert_eq!(second.period_boundaries, second_boundaries);
    assert_eq!(first.strategy, metadata("strategy", "after-fees"));
    assert_eq!(
        first.benchmark,
        metadata("index", "index-without-trading-costs")
    );
    assert_eq!(first.settings, settings);
}

#[test]
fn rejects_incompatible_metadata_and_risk_free_settings() {
    let strategy = metadata("strategy", "after-fees");
    let benchmark = metadata("index", "without-trading-costs");
    let run = |benchmark: &ReturnSeriesMetadata, risk_free| {
        analyze_benchmark(
            fixed(&[]),
            series(&strategy, &[]),
            series(benchmark, &[]),
            &settings(4, risk_free),
        )
    };
    let invalid = [
        ReturnSeriesMetadata {
            currency: OnlyCurrency::new("EUR", 2, OnlyCurrencyType::Fiat).unwrap(),
            ..benchmark.clone()
        },
        ReturnSeriesMetadata {
            basis: ReturnBasis::Price,
            ..benchmark.clone()
        },
        ReturnSeriesMetadata {
            source_ref: String::new(),
            ..benchmark.clone()
        },
        ReturnSeriesMetadata {
            series_id: " index".into(),
            ..benchmark.clone()
        },
        ReturnSeriesMetadata {
            cost_basis: "费".repeat(86),
            ..benchmark.clone()
        },
    ];
    for incompatible in invalid {
        assert!(matches!(
            run(&incompatible, "0"),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
    for risk_free in ["-1.000000000000000001", "1e-19"] {
        assert!(matches!(
            run(&benchmark, risk_free),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
    unavailable(
        &run(&benchmark, "-1").unwrap(),
        UnavailableReason::EmptySample,
    );
}

#[test]
fn benchmark_metrics_check_the_publication_range() {
    let boundaries = [0, DAY, 2 * DAY];
    let strategy = observations(&boundaries, &["-.1", ".1"]);
    let benchmark = observations(&boundaries, &["-1e-18", "1e-18"]);
    assert!(matches!(
        compare(fixed(&boundaries), &strategy, &benchmark, &settings(4, "0")),
        Err(AnalyticsError::Numeric(_))
    ));
}
