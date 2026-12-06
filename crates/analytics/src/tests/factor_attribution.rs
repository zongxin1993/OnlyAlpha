use super::*;
use crate::{AttributionPortfolioEvidence, AttributionPosition};
use onlyalpha_domain::enums::OnlyCurrencyType;

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn available(value: &str) -> Metric<OnlyDecimal> {
    Metric::Value(decimal(value))
}

fn key(unix_nanos: i128, sequence: u64) -> CycleEventKey {
    CycleEventKey {
        unix_nanos,
        sequence,
    }
}

fn usd() -> OnlyCurrency {
    OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap()
}

fn position(instrument: &str, value: &str) -> AttributionPosition {
    AttributionPosition {
        instrument: instrument.parse().unwrap(),
        value: decimal(value),
    }
}

struct Fixture {
    period: AttributionPeriod,
    model: AttributionFactorModel,
    portfolio: Vec<AttributionPosition>,
    benchmark: Vec<AttributionPosition>,
    asset_returns: Vec<AttributionAssetReturn>,
    factors: Vec<AttributionFactorDefinition>,
    exposures: Vec<AttributionFactorExposure>,
    factor_returns: Vec<AttributionFactorReturn>,
}

fn fixture() -> Fixture {
    let period = AttributionPeriod {
        start: AttributionCut {
            key: key(100, 10),
            identity: "opening-cut".into(),
        },
        end: AttributionCut {
            key: key(200, 10),
            identity: "closing-cut".into(),
        },
        currency: usd(),
    };
    let model = AttributionFactorModel {
        model_id: "two-factor".into(),
        version: "2025-01".into(),
        source_ref: "model-frozen-2025-01".into(),
        currency: period.currency.clone(),
    };
    let definitions = [("f1", "beta", "0.02"), ("f2", "score", "-0.01")];
    let factors = definitions
        .iter()
        .map(|(id, unit, _)| AttributionFactorDefinition {
            factor_id: (*id).into(),
            exposure_unit: (*unit).into(),
        })
        .collect();
    let factor_returns = definitions
        .iter()
        .map(|(id, unit, value)| AttributionFactorReturn {
            model: model.clone(),
            factor_id: (*id).into(),
            exposure_unit: (*unit).into(),
            source_ref: format!("realized-{id}"),
            period: period.clone(),
            known_at: key(200, 11),
            unit: AttributionFactorReturnUnit::DecimalSimpleReturn,
            value: decimal(value),
        })
        .collect();
    let exposures = [
        ("A.X", "f1", "beta", "1.5"),
        ("A.X", "f2", "score", "-0.5"),
        ("B.X", "f1", "beta", "0.5"),
        ("B.X", "f2", "score", "1"),
    ]
    .into_iter()
    .map(|(instrument, id, unit, value)| AttributionFactorExposure {
        model: model.clone(),
        instrument: instrument.parse().unwrap(),
        factor_id: id.into(),
        exposure_unit: unit.into(),
        source_ref: format!("loading-{instrument}-{id}"),
        timing: Some(AttributionExposureTiming {
            start: period.start.clone(),
            effective_at: key(100, 9),
            known_at: key(100, 10),
        }),
        value: decimal(value),
    })
    .collect();
    let asset_returns = [("A.X", "0.04"), ("B.X", "-0.02")]
        .into_iter()
        .map(|(instrument, value)| AttributionAssetReturn {
            instrument: instrument.parse().unwrap(),
            period: period.clone(),
            source_ref: format!("market-{instrument}"),
            value: decimal(value),
        })
        .collect();
    Fixture {
        period,
        model,
        portfolio: vec![position("A.X", "6"), position("B.X", "3")],
        benchmark: vec![position("A.X", "3"), position("B.X", "5")],
        asset_returns,
        factors,
        exposures,
        factor_returns,
    }
}

impl Fixture {
    fn holdings(&self) -> AttributionHoldingsInput<'_> {
        AttributionHoldingsInput {
            period: self.period.clone(),
            portfolio: self.side("portfolio", &self.portfolio, "1"),
            benchmark: Some(self.side("benchmark", &self.benchmark, "2")),
            asset_returns: &self.asset_returns,
        }
    }

    fn side<'a>(
        &self,
        owner: &str,
        positions: &'a [AttributionPosition],
        cash: &str,
    ) -> AttributionHoldings<'a> {
        let scope = AttributionPortfolioScope {
            portfolio_id: owner.into(),
            source_ref: format!("frozen-{owner}"),
        };
        AttributionHoldings {
            scope: scope.clone(),
            start: self.period.start.clone(),
            total_value: decimal("10"),
            coverage: AttributionCoverage::Verified,
            positions,
            cash_value: Some(decimal(cash)),
            cash_return: Some(AttributionCashReturn {
                evidence: AttributionPortfolioEvidence {
                    scope,
                    period: self.period.clone(),
                    source_ref: format!("cash-return-{owner}"),
                },
                value: decimal("0.01"),
            }),
        }
    }

    fn input<'a>(
        &'a self,
        holdings: &'a AttributionHoldingsInput<'a>,
    ) -> FactorAttributionInput<'a> {
        FactorAttributionInput {
            holdings,
            model: &self.model,
            factors: &self.factors,
            exposures: &self.exposures,
            factor_returns: &self.factor_returns,
        }
    }
}

fn assert_amounts(
    amounts: &FactorAttributionAmounts,
    portfolio: &str,
    benchmark: &str,
    active: &str,
) {
    assert_eq!(amounts.portfolio, available(portfolio));
    assert_eq!(amounts.benchmark, available(benchmark));
    assert_eq!(amounts.active, available(active));
}

#[test]
fn weights_one_shared_frozen_model_and_reconciles_all_three_returns() {
    let original = fixture();
    let holdings = original.holdings();
    let report = analyze_factor_attribution(&original.input(&holdings)).unwrap();
    assert_eq!(
        analyze_factor_attribution_partial(&original.input(&holdings)).unwrap(),
        report
    );
    assert_eq!(report.calculation_version, FACTOR_ATTRIBUTION_VERSION);
    assert_eq!(report.period, &original.period);
    assert_eq!(report.model, &original.model);
    assert_eq!(report.portfolio.scope, &holdings.portfolio.scope);
    assert_eq!(
        report.benchmark.as_ref().unwrap().coverage,
        AttributionCoverage::Verified
    );
    assert_amounts(&report.static_return, "0.019", "0.004", "0.015");
    assert_amounts(&report.rows[0].exposure, "1.05", "0.7", "0.35");
    assert_amounts(&report.rows[1].exposure, "0", "0.35", "-0.35");
    assert_amounts(&report.rows[0].contribution, "0.021", "0.014", "0.007");
    assert_amounts(&report.rows[1].contribution, "0", "-0.0035", "0.0035");
    assert_amounts(&report.model_residual, "-0.002", "-0.0065", "0.0045");

    let mut permuted = fixture();
    permuted.portfolio.reverse();
    permuted.benchmark.reverse();
    permuted.factors.reverse();
    permuted.exposures.reverse();
    permuted.factor_returns.reverse();
    permuted.asset_returns.reverse();
    let holdings = permuted.holdings();
    let same = analyze_factor_attribution(&permuted.input(&holdings)).unwrap();
    assert_eq!(report, same);
}

#[test]
fn partial_factor_output_preserves_exposures_when_benchmark_cash_return_is_out_of_range() {
    let original = fixture();
    let mut holdings = original.holdings();
    let benchmark = holdings.benchmark.as_mut().unwrap();
    benchmark.cash_return.as_mut().unwrap().value = decimal("1e17");
    let input = original.input(&holdings);
    assert_eq!(
        analyze_factor_attribution(&input).unwrap_err(),
        AnalyticsError::Numeric("decimal outside output range")
    );
    let report = analyze_factor_attribution_partial(&input).unwrap();
    let out_of_range = Metric::Unavailable(UnavailableReason::AttributionOutputOutOfRange);
    assert_amounts(&report.rows[0].exposure, "1.05", "0.7", "0.35");
    assert_amounts(&report.rows[0].contribution, "0.021", "0.014", "0.007");
    assert_eq!(report.static_return.portfolio, available("0.019"));
    assert_eq!(report.static_return.benchmark, out_of_range);
    assert_eq!(report.static_return.active, out_of_range);
    assert_eq!(report.model_residual.portfolio, available("-0.002"));
    assert_eq!(report.model_residual.benchmark, out_of_range);
    assert_eq!(report.model_residual.active, out_of_range);
}

#[test]
fn missing_factor_return_preserves_the_exposures_and_other_factor() {
    let mut case = fixture();
    case.factor_returns.remove(0);
    let holdings = case.holdings();
    let report = analyze_factor_attribution(&case.input(&holdings)).unwrap();
    let missing = Metric::Unavailable(UnavailableReason::MissingAttributionFactorReturn);
    assert_amounts(&report.rows[0].exposure, "1.05", "0.7", "0.35");
    assert_eq!(report.rows[0].contribution.portfolio, missing);
    assert_eq!(report.rows[0].contribution.benchmark, missing);
    assert_eq!(report.rows[0].contribution.active, missing);
    assert!(report.rows[0].factor_return.is_none());
    assert_amounts(&report.rows[1].contribution, "0", "-0.0035", "0.0035");
    assert_eq!(report.model_residual.active, missing);
}

#[test]
fn missing_exposure_affects_only_the_side_holding_the_security() {
    let mut case = fixture();
    case.benchmark = vec![position("B.X", "8")];
    case.exposures[0].timing = None;
    let holdings = case.holdings();
    let report = analyze_factor_attribution(&case.input(&holdings)).unwrap();
    let missing = Metric::Unavailable(UnavailableReason::MissingAttributionExposure);
    assert_eq!(report.rows[0].exposure.portfolio, missing);
    assert_eq!(report.rows[0].exposure.benchmark, available("0.4"));
    assert_eq!(report.rows[0].exposure.active, missing);
    assert_eq!(report.rows[0].contribution.portfolio, missing);
    assert_eq!(report.rows[0].contribution.benchmark, available("0.008"));
    assert_eq!(report.model_residual.portfolio, missing);

    case.exposures[0].value = decimal("0");
    case.exposures[0].timing = case.exposures[1].timing.clone();
    let holdings = case.holdings();
    let report = analyze_factor_attribution(&case.input(&holdings)).unwrap();
    assert_eq!(report.rows[0].exposure.portfolio, available("0.15"));
}

#[test]
fn factor_contribution_is_separate_from_return_and_weight_coverage() {
    let mut case = fixture();
    case.asset_returns.pop();
    let mut holdings = case.holdings();
    holdings.benchmark = None;
    let report = analyze_factor_attribution(&case.input(&holdings)).unwrap();
    assert_eq!(report.rows[0].contribution.portfolio, available("0.021"));
    assert_eq!(
        report.rows[0].contribution.active,
        Metric::Unavailable(UnavailableReason::MissingAttributionBenchmark)
    );
    assert_eq!(
        report.model_residual.portfolio,
        Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
    );

    holdings.portfolio.coverage = AttributionCoverage::Unverified;
    let report = analyze_factor_attribution(&case.input(&holdings)).unwrap();
    assert_eq!(
        report.rows[0].exposure.portfolio,
        Metric::Unavailable(UnavailableReason::MissingAttributionCoverage)
    );
}

#[test]
fn rejects_same_instant_after_opening_and_before_closing_evidence() {
    let mut case = fixture();
    let allowed = case.exposures[0].timing.clone();
    case.exposures[0].timing.as_mut().unwrap().known_at = key(100, 11);
    let holdings = case.holdings();
    assert!(matches!(
        analyze_factor_attribution(&case.input(&holdings)),
        Err(AnalyticsError::InvalidInput(_))
    ));

    case.exposures[0].timing = allowed.clone();
    case.exposures[0].timing.as_mut().unwrap().effective_at = key(100, 11);
    let holdings = case.holdings();
    assert!(matches!(
        analyze_factor_attribution(&case.input(&holdings)),
        Err(AnalyticsError::InvalidInput(_))
    ));

    case.exposures[0].timing = allowed;
    case.factor_returns[0].known_at = key(200, 9);
    let holdings = case.holdings();
    assert!(matches!(
        analyze_factor_attribution(&case.input(&holdings)),
        Err(AnalyticsError::InvalidInput(_))
    ));
}

#[test]
fn requires_decimal_unit_and_the_same_model_and_factor_on_every_row() {
    let edits: [fn(&mut Fixture); 9] = [
        |case| case.factor_returns[0].unit = AttributionFactorReturnUnit::PercentagePoints,
        |case| case.factor_returns[0].unit = AttributionFactorReturnUnit::BasisPoints,
        |case| case.factor_returns[0].exposure_unit = "unrelated-unit".into(),
        |case| case.factor_returns[0].period.end.identity = "unrelated-cut".into(),
        |case| case.factor_returns[0].factor_id = "unrelated-factor".into(),
        |case| {
            case.factor_returns[0].model.currency =
                OnlyCurrency::new("EUR", 2, OnlyCurrencyType::Fiat).unwrap()
        },
        |case| case.exposures[0].model.version = "2025-02".into(),
        |case| case.exposures[0].instrument = "C.X".parse().unwrap(),
        |case| case.exposures[0].timing.as_mut().unwrap().start.identity = "unrelated-cut".into(),
    ];
    for edit in edits {
        let mut case = fixture();
        case.factor_returns[0].value = decimal("2");
        edit(&mut case);
        case.factor_returns.pop();
        let holdings = case.holdings();
        assert!(matches!(
            analyze_factor_attribution(&case.input(&holdings)),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
}

#[test]
fn a_single_unit_of_exposure_earns_the_decimal_factor_return() {
    let mut case = fixture();
    case.portfolio = vec![position("A.X", "10")];
    case.asset_returns.pop();
    case.factors.truncate(1);
    case.exposures.truncate(1);
    case.exposures[0].value = decimal("1");
    case.factor_returns.truncate(1);
    let mut holdings = case.holdings();
    holdings.portfolio.cash_value = Some(decimal("0"));
    holdings.portfolio.cash_return = None;
    holdings.benchmark = None;
    let report = analyze_factor_attribution(&case.input(&holdings)).unwrap();
    assert_eq!(report.rows[0].exposure.portfolio, available("1"));
    assert_eq!(report.rows[0].contribution.portfolio, available("0.02"));
}

#[test]
fn rejects_duplicate_factor_evidence_and_checks_input_sizes_before_processing() {
    let mut case = fixture();
    case.factor_returns.push(case.factor_returns[0].clone());
    let holdings = case.holdings();
    assert_eq!(
        analyze_factor_attribution(&case.input(&holdings)),
        Err(AnalyticsError::InvalidInput(
            "too many attribution factor returns"
        ))
    );

    case.factor_returns.remove(0);
    case.factor_returns[0] = case.factor_returns[1].clone();
    let holdings = case.holdings();
    assert_eq!(
        analyze_factor_attribution(&case.input(&holdings)),
        Err(AnalyticsError::InvalidInput(
            "duplicate attribution factor return"
        ))
    );

    case.factor_returns.clear();
    case.exposures.push(case.exposures[0].clone());
    let holdings = case.holdings();
    assert_eq!(
        analyze_factor_attribution(&case.input(&holdings)),
        Err(AnalyticsError::InvalidInput(
            "duplicate attribution factor exposure"
        ))
    );

    case.exposures.clear();
    case.factors.resize(MAX_FACTORS, case.factors[0].clone());
    case.portfolio.resize(100, case.portfolio[0].clone());
    case.benchmark.resize(100, case.benchmark[0].clone());
    let holdings = case.holdings();
    assert_eq!(
        analyze_factor_attribution(&case.input(&holdings)),
        Err(AnalyticsError::InvalidInput(
            "attribution factor exposure matrix is too large"
        ))
    );
}

#[test]
fn active_and_residual_metrics_subtract_exact_values_before_rounding() {
    let mut case = fixture();
    case.exposures[0].value = decimal("0.000000000000000002");
    case.exposures[2].value = decimal("0");
    case.factor_returns[0].value = decimal("1");
    let holdings = case.holdings();
    let report = analyze_factor_attribution(&case.input(&holdings)).unwrap();
    assert_amounts(
        &report.rows[0].exposure,
        "0.000000000000000001",
        "0.000000000000000001",
        "0.000000000000000001",
    );
    assert_eq!(report.rows[0].contribution, report.rows[0].exposure);

    for exposure in &mut case.exposures {
        exposure.value = decimal("0.0000000000000000004");
    }
    for factor_return in &mut case.factor_returns {
        factor_return.value = decimal("1");
    }
    for asset_return in &mut case.asset_returns {
        asset_return.value = decimal("0");
    }
    let mut holdings = case.holdings();
    holdings.portfolio.cash_return.as_mut().unwrap().value = decimal("0");
    let report = analyze_factor_attribution(&case.input(&holdings)).unwrap();
    assert_eq!(report.rows[0].contribution.portfolio, available("0"));
    assert_eq!(report.rows[1].contribution.portfolio, available("0"));
    assert_eq!(
        report.model_residual.portfolio,
        available("-0.000000000000000001")
    );
}
