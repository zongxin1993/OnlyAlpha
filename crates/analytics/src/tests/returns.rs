use super::*;
use onlyalpha_domain::enums::OnlyCurrencyType;

const DAY: i128 = 86_400_000_000_000;

fn settings(periods_per_year: u32) -> ReturnSettings {
    ReturnSettings {
        currency: OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
        periods_per_year: NonZeroU32::new(periods_per_year).unwrap(),
        risk_free_per_period: "0".parse().unwrap(),
        target_per_period: "0".parse().unwrap(),
    }
}

fn observations(boundaries: &[i128], values: &[&str]) -> Vec<PeriodReturn> {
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

fn fixed(values: &[&str], elapsed: i128, years: u32) -> Result<PerformanceReport, AnalyticsError> {
    let step = elapsed / values.len() as i128;
    let boundaries = (0..=values.len())
        .map(|i| i as i128 * step)
        .collect::<Vec<_>>();
    analyze_returns(
        PeriodAxis {
            boundaries: &boundaries,
            frequency: PeriodFrequency::Fixed { nanos: step },
        },
        &observations(&boundaries, values),
        &settings(years),
    )
}

fn value(expected: &str) -> Metric<OnlyDecimal> {
    Metric::Value(expected.parse().unwrap())
}

#[test]
fn independent_return_and_risk_adjustment_examples() {
    let report = fixed(&["0.01", "0.03"], 365 * DAY, 2).unwrap();
    assert_eq!(report.total_return, value("0.0403"));
    assert_eq!(report.sharpe, value("2"));
    assert_eq!(
        report.sortino,
        Metric::Unavailable(UnavailableReason::ZeroDenominator)
    );
    let report = fixed(&["-0.10", "0.10", "0.20"], 365 * DAY, 3).unwrap();
    assert_eq!(report.sortino, value("2"));
    assert_eq!(report.omega, value("3"));

    let report = fixed(&["-0.20", "0.375"], 365 * DAY, 2).unwrap();
    assert_eq!(report.total_return, value("0.10"));
    assert_eq!(report.cagr, value("0.10"));
    assert_eq!(report.investment_drawdown.maximum_drawdown, value("-0.20"));
    assert_eq!(
        report.investment_drawdown.basis,
        DrawdownBasis::InvestmentGrowth
    );
    assert_eq!(report.investment_drawdown.observation_count, 3);
    assert_eq!(report.calmar, value("0.5"));
}

#[test]
fn uses_domain_division_before_publishing_large_ratios() {
    let report = fixed(&["-3e-12", "10000"], 365 * DAY, 2).unwrap();
    assert_eq!(report.omega, value("3333333333333333.333333333333"));
}

#[test]
fn rejects_cross_products_outside_the_drawdown_work_range() {
    let step = 365 * DAY / 6;
    let boundaries = (0..=6).map(|period| period * step).collect::<Vec<_>>();
    let periods = observations(
        &boundaries,
        &[
            "99999999999999999",
            "99999999999999999",
            "99999999999999999",
            "-0.5",
            "1",
            "-1",
        ],
    );
    let mut options = settings(6);
    options.target_per_period = "1e17".parse().unwrap();
    let axis = PeriodAxis {
        boundaries: &boundaries,
        frequency: PeriodFrequency::Fixed { nanos: step },
    };
    assert_eq!(
        analyze_returns(axis, &periods, &options),
        Err(AnalyticsError::Numeric(
            "intermediate decimal outside work range"
        ))
    );
}

#[test]
fn cagr_uses_elapsed_time_and_never_rounds_before_calmar() {
    for (periods, days, expected) in [
        (&["0.21"][..], 730, "0.10"),
        (&["0.21"][..], 146, "0.61051"),
        (&["0.0000000000001"][..], 365, "0.0000000000001"),
        (&["1e-9", "5e-10"][..], 365, "0.0000000015"),
    ] {
        let report = fixed(periods, days * DAY, 2).unwrap();
        assert_eq!(report.cagr, value(expected));
    }
    let annual = fixed(&["-0.20", "0.250000000000000001"], 365 * DAY, 2).unwrap();
    assert_eq!(annual.cagr, value("1e-18"));
    assert_eq!(annual.calmar, value("4e-18"));
    let quadratic = fixed(&["-1e-18", "2e-18"], 730 * DAY, 2).unwrap();
    assert_eq!(quadratic.cagr, value("0"));
    assert_eq!(quadratic.calmar, value("0.5"));
}

#[test]
fn period_metadata_controls_annualization_and_missing_samples() {
    let boundaries = [0, DAY, 4 * DAY];
    let supplied = observations(&boundaries, &["0.01", "0.03"]);
    let trading_axis = || PeriodAxis {
        boundaries: &boundaries,
        frequency: PeriodFrequency::TradingSession,
    };
    let mut options = settings(252);
    let baseline = analyze_returns(trading_axis(), &supplied, &options).unwrap();
    let shifted = observations(&boundaries, &["0.015", "0.035"]);
    options.risk_free_per_period = "0.005".parse().unwrap();
    assert_eq!(
        analyze_returns(trading_axis(), &shifted, &options)
            .unwrap()
            .sharpe,
        baseline.sharpe
    );
    let partial = analyze_returns(trading_axis(), &supplied[1..], &options).unwrap();
    assert_eq!(partial.sample_count, 1);
    assert_eq!(partial.expected_periods, 2);
    assert_eq!(
        partial.total_return,
        Metric::Unavailable(UnavailableReason::MissingPeriods)
    );
    assert_eq!(
        partial.investment_drawdown.maximum_drawdown,
        Metric::Unavailable(UnavailableReason::MissingPeriods)
    );

    let wrong_frequency = PeriodAxis {
        boundaries: &[0, DAY, 366 * DAY],
        frequency: PeriodFrequency::Fixed { nanos: DAY },
    };
    assert!(matches!(
        analyze_returns(wrong_frequency, &[], &options),
        Err(AnalyticsError::InvalidInput(_))
    ));
    let duplicate = [supplied[0].clone(), supplied[0].clone()];
    assert!(matches!(
        analyze_returns(trading_axis(), &duplicate, &options),
        Err(AnalyticsError::InvalidInput(_))
    ));
    options.risk_free_per_period = "-1.01".parse().unwrap();
    assert!(matches!(
        analyze_returns(trading_axis(), &supplied, &options),
        Err(AnalyticsError::InvalidInput(
            "risk-free return below total loss"
        ))
    ));
}

#[test]
fn separates_zero_denominators_total_loss_and_empty_inputs() {
    let unavailable = Metric::Unavailable(UnavailableReason::ZeroDenominator);
    let flat = fixed(&["0", "0"], 365 * DAY, 2).unwrap();
    assert_eq!(flat.total_return, value("0"));
    assert_eq!(flat.sharpe, unavailable);
    assert_eq!(flat.sortino, unavailable);
    assert_eq!(flat.omega, unavailable);
    assert_eq!(flat.calmar, unavailable);

    let loss = fixed(&["-1"], 365 * DAY, 1).unwrap();
    assert_eq!(loss.total_return, value("-1"));
    assert_eq!(loss.cagr, value("-1"));
    assert_eq!(loss.calmar, value("-1"));
    assert_eq!(
        loss.sharpe,
        Metric::Unavailable(UnavailableReason::InsufficientSample)
    );
    assert!(matches!(
        fixed(&["-1", "0.01"], 365 * DAY, 2),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        fixed(&["-1.01"], 365 * DAY, 1),
        Err(AnalyticsError::InvalidInput(_))
    ));
    let empty = analyze_returns(
        PeriodAxis {
            boundaries: &[],
            frequency: PeriodFrequency::TradingSession,
        },
        &[],
        &settings(252),
    )
    .unwrap();
    assert_eq!(
        empty.total_return,
        Metric::Unavailable(UnavailableReason::EmptySample)
    );
}

#[test]
fn rejects_large_work_or_outputs_and_values_with_excessive_scale() {
    let good = fixed(&["1e-18"], 365 * DAY, 1).unwrap();
    assert_eq!(good.total_return, value("1e-18"));
    for bad in ["1e-19", "1e-1000000000", "1e28"] {
        assert!(matches!(
            fixed(&[bad], 365 * DAY, 1),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
    assert!(matches!(
        fixed(&["1e16"], 365 * DAY, 1),
        Err(AnalyticsError::Numeric(_))
    ));
    assert!(matches!(
        fixed(&["1e27"; 4], 365 * DAY, 1),
        Err(AnalyticsError::Numeric(
            "intermediate decimal outside work range"
        ))
    ));
    for bad_axis in [
        vec![i128::MIN, i128::MAX],
        // The two individual intervals fit, but the full window does not.
        vec![i128::MIN, -1, i128::MAX - 1],
        vec![0; MAX_OBSERVATIONS + 2],
    ] {
        let axis = PeriodAxis {
            boundaries: &bad_axis,
            frequency: PeriodFrequency::TradingSession,
        };
        assert!(matches!(
            analyze_returns(axis, &[], &settings(1)),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
}
