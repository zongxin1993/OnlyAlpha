use crate::{
    AnalyticsError, Metric, PeriodAxis, PeriodFrequency, PeriodReturn, ReturnBasis, ReturnSeries,
    ReturnSeriesMetadata, TAIL_RISK_CALCULATION_VERSION, TailRiskReport, TailRiskSettings,
    UnavailableReason, analyze_tail_risk, numeric::MAX_OBSERVATIONS,
};
use onlyalpha_domain::{enums::OnlyCurrencyType, numeric::OnlyDecimal, value::OnlyCurrency};

fn strategy_metadata() -> ReturnSeriesMetadata {
    ReturnSeriesMetadata {
        series_id: "strategy-v1".into(),
        source_ref: "snapshot:strategy-v1/returns".into(),
        currency: OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
        basis: ReturnBasis::Total,
        cost_basis: "net of trading fees".into(),
    }
}

fn report(
    axis: PeriodAxis<'_>,
    returns: &[&str],
    confidence: &str,
) -> Result<TailRiskReport, AnalyticsError> {
    let observations = axis
        .boundaries
        .windows(2)
        .zip(returns)
        .map(|(period, value)| PeriodReturn {
            start_nanos: period[0],
            end_nanos: period[1],
            simple_return: value.parse().unwrap(),
        })
        .collect::<Vec<_>>();
    analyze_tail_risk(
        axis,
        ReturnSeries {
            metadata: &strategy_metadata(),
            observations: &observations,
        },
        &TailRiskSettings {
            confidence: confidence.parse().unwrap(),
        },
    )
}

fn fixed(returns: &[&str], confidence: &str) -> Result<TailRiskReport, AnalyticsError> {
    let boundaries = (0..=returns.len() as i128).collect::<Vec<_>>();
    report(
        PeriodAxis {
            boundaries: &boundaries,
            frequency: PeriodFrequency::Fixed { nanos: 1 },
        },
        returns,
        confidence,
    )
}

fn value(decimal: &str) -> Metric<OnlyDecimal> {
    Metric::Value(decimal.parse().unwrap())
}

fn assert_unavailable(report: TailRiskReport, reason: UnavailableReason) {
    assert_eq!(report.value_at_risk, Metric::Unavailable(reason));
    assert_eq!(
        report.conditional_value_at_risk,
        Metric::Unavailable(reason)
    );
    assert_eq!(report.tail_ratio, Metric::Unavailable(reason));
}

#[test]
fn empirical_tail_accounts_for_ties_and_fractional_mass() {
    let report = fixed(&["-.20", "-.10", "-.10", "0", ".10", ".20"], ".75").unwrap();
    assert_eq!(report.value_at_risk, value(".10"));
    assert_eq!(
        report.conditional_value_at_risk,
        value(".166666666666666667")
    );
    assert_eq!(report.tail_ratio, value(".75"));

    let reordered = fixed(&[".10", "0", "-.10", ".20", "-.20", "-.10"], ".75").unwrap();
    assert_eq!(report.value_at_risk, reordered.value_at_risk);
    assert_eq!(
        report.conditional_value_at_risk,
        reordered.conditional_value_at_risk
    );
    assert_eq!(report.tail_ratio, reordered.tail_ratio);
}

#[test]
fn empirical_var_and_cvar_differ_at_an_integer_cutoff() {
    let report = fixed(&["-.30", "-.10", "0", ".20"], ".75").unwrap();
    assert_eq!(report.value_at_risk, value(".10"));
    assert_eq!(report.conditional_value_at_risk, value(".30"));
    assert_eq!(report.tail_ratio, value(".333333333333333333"));
}

#[test]
fn losses_keep_their_sign_and_zero_lower_quantile_only_blocks_tail_ratio() {
    let report = fixed(&[".01", ".02", ".03", ".04"], ".75").unwrap();
    assert_eq!(report.value_at_risk, value("-.02"));
    assert_eq!(report.conditional_value_at_risk, value("-.01"));
    assert_eq!(report.tail_ratio, value("1.857142857142857143"));

    let zero_lower = fixed(&["0", "0", ".10", ".20"], ".75").unwrap();
    assert_eq!(zero_lower.value_at_risk, value("0"));
    assert_eq!(zero_lower.conditional_value_at_risk, value("0"));
    assert_eq!(
        zero_lower.tail_ratio,
        Metric::Unavailable(UnavailableReason::ZeroDenominator),
    );

    let sub_output_quantile = fixed(&["-1e-18", "0", "1e-18", "1e-18"], ".75").unwrap();
    assert_eq!(sub_output_quantile.value_at_risk, value("0"));
    assert_eq!(
        sub_output_quantile.conditional_value_at_risk,
        value("1e-18")
    );
    assert_eq!(sub_output_quantile.tail_ratio, value("4"));
}

#[test]
fn missing_periods_take_precedence_over_insufficient_tail_mass() {
    assert_unavailable(fixed(&[], ".75").unwrap(), UnavailableReason::EmptySample);
    assert_unavailable(
        fixed(&[".01"], ".75").unwrap(),
        UnavailableReason::InsufficientSample,
    );
    let missing = report(
        PeriodAxis {
            boundaries: &[0, 1, 2],
            frequency: PeriodFrequency::Fixed { nanos: 1 },
        },
        &[".01"],
        ".75",
    )
    .unwrap();
    assert_eq!(missing.expected_periods, 2);
    assert_eq!(missing.sample_count, 1);
    assert_unavailable(missing, UnavailableReason::MissingPeriods);
    assert_unavailable(
        fixed(&["-.30", "-.10", "0", ".20"], ".750000000000000001").unwrap(),
        UnavailableReason::InsufficientSample,
    );
}

#[test]
fn tail_reports_preserve_exact_period_boundaries_and_declared_evidence() {
    let boundaries = [0, 1, 4, 7, 8];
    let shifted = [0, 1, 3, 7, 8];
    let run = |boundaries: &[i128]| {
        report(
            PeriodAxis {
                boundaries,
                frequency: PeriodFrequency::TradingSession,
            },
            &["-.30", "-.10", "0", ".20"],
            ".75",
        )
        .unwrap()
    };
    let original = run(&boundaries);
    let shifted = run(&shifted);
    assert_eq!(original.calculation_version, TAIL_RISK_CALCULATION_VERSION);
    assert_eq!(original.frequency, PeriodFrequency::TradingSession);
    assert_eq!(original.window, Some((0, 8)));
    assert_eq!(original.period_boundaries, boundaries);
    assert_eq!(original.expected_periods, 4);
    assert_eq!(original.sample_count, 4);
    assert_eq!(original.settings.confidence, ".75".parse().unwrap());
    assert_eq!(original.strategy, strategy_metadata());
    assert_eq!(original.window, shifted.window);
    assert_eq!(original.tail_ratio, shifted.tail_ratio);
    assert_ne!(original.period_boundaries, shifted.period_boundaries);
}

#[test]
fn rejects_out_of_range_confidence_and_unpublishable_results() {
    for confidence in [".5", "1", ".7500000000000000001"] {
        assert!(matches!(
            fixed(&["0", "0", "0", "0"], confidence),
            Err(AnalyticsError::InvalidInput(_)),
        ));
    }
    assert!(matches!(
        fixed(&["1e-18", "1e-18", "1e16", "1e16"], ".75"),
        Err(AnalyticsError::Numeric(_)),
    ));
    let long_axis = (0..=(MAX_OBSERVATIONS + 1) as i128).collect::<Vec<_>>();
    assert!(matches!(
        report(
            PeriodAxis {
                boundaries: &long_axis,
                frequency: PeriodFrequency::Fixed { nanos: 1 },
            },
            &[],
            ".75",
        ),
        Err(AnalyticsError::InvalidInput(_)),
    ));
}
