use super::*;
use crate::attribution::{
    AttributionAssetReturn, AttributionCashReturn, AttributionHoldings, AttributionPosition,
};
use onlyalpha_domain::enums::OnlyCurrencyType;

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn key(unix_nanos: i128, sequence: u64) -> CycleEventKey {
    CycleEventKey {
        unix_nanos,
        sequence,
    }
}

fn period() -> AttributionPeriod {
    AttributionPeriod {
        start: AttributionCut {
            key: key(10, 10),
            identity: "period-start".into(),
        },
        end: AttributionCut {
            key: key(20, 10),
            identity: "period-end".into(),
        },
        currency: OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
    }
}

fn scope(id: &str) -> AttributionPortfolioScope {
    AttributionPortfolioScope {
        portfolio_id: id.into(),
        source_ref: format!("{id}-frozen"),
    }
}

fn evidence(scope: &AttributionPortfolioScope, source: &str) -> AttributionPortfolioEvidence {
    AttributionPortfolioEvidence {
        scope: scope.clone(),
        period: period(),
        source_ref: source.into(),
    }
}

fn position(id: &str, value: &str) -> AttributionPosition {
    AttributionPosition {
        instrument: id.parse().unwrap(),
        value: decimal(value),
    }
}

fn cash_return(scope: &AttributionPortfolioScope, value: &str) -> AttributionCashReturn {
    AttributionCashReturn {
        evidence: evidence(scope, "cash-return"),
        value: decimal(value),
    }
}

fn asset_return(id: &str, value: &str) -> AttributionAssetReturn {
    AttributionAssetReturn {
        instrument: id.parse().unwrap(),
        period: period(),
        source_ref: format!("{id}-return"),
        value: decimal(value),
    }
}

fn classification(id: &str, industry: &str) -> IndustryClassification {
    IndustryClassification {
        instrument: id.parse().unwrap(),
        taxonomy: "taxonomy".into(),
        version: "v1".into(),
        industry: industry.into(),
        source_ref: format!("{id}-classification"),
        visibility: Some(IndustryClassificationVisibility {
            start: period().start,
            effective_at: key(10, 10),
            known_at: key(10, 9),
        }),
    }
}

fn fee(
    scope: &AttributionPortfolioScope,
    source_ref: &str,
    event: CycleEventKey,
    charges: &str,
    rebates: &str,
) -> AttributionFee {
    AttributionFee {
        scope: scope.clone(),
        currency: period().currency,
        source_ref: source_ref.into(),
        event,
        charges: decimal(charges),
        rebates: decimal(rebates),
    }
}

struct Sample {
    portfolio: AttributionPortfolioScope,
    benchmark: AttributionPortfolioScope,
    positions: [AttributionPosition; 2],
    members: [AttributionPosition; 2],
    returns: [AttributionAssetReturn; 4],
    classifications: [IndustryClassification; 4],
}

impl Sample {
    fn new() -> Self {
        Self {
            portfolio: scope("fund"),
            benchmark: scope("benchmark"),
            positions: [position("A.X", "600"), position("B.X", "300")],
            members: [position("C.X", "500"), position("D.X", "400")],
            returns: [
                asset_return("A.X", ".10"),
                asset_return("B.X", "-.05"),
                asset_return("C.X", ".08"),
                asset_return("D.X", "-.04"),
            ],
            classifications: [
                classification("A.X", "Tech"),
                classification("B.X", "Other"),
                classification("C.X", "Tech"),
                classification("D.X", "Other"),
            ],
        }
    }

    fn request(&self) -> HoldingsAttributionRequest<'_> {
        HoldingsAttributionRequest {
            holdings: AttributionHoldingsInput {
                period: period(),
                portfolio: AttributionHoldings {
                    scope: self.portfolio.clone(),
                    start: period().start,
                    total_value: decimal("1000"),
                    coverage: AttributionCoverage::Verified,
                    positions: &self.positions,
                    cash_value: Some(decimal("100")),
                    cash_return: Some(cash_return(&self.portfolio, ".02")),
                },
                benchmark: Some(AttributionHoldings {
                    scope: self.benchmark.clone(),
                    start: period().start,
                    total_value: decimal("1000"),
                    coverage: AttributionCoverage::Verified,
                    positions: &self.members,
                    cash_value: Some(decimal("100")),
                    cash_return: Some(cash_return(&self.benchmark, ".02")),
                }),
                asset_returns: &self.returns,
            },
            industry: Some(IndustryAttributionInput {
                taxonomy: "taxonomy".into(),
                version: "v1".into(),
                classifications: &self.classifications,
                off_benchmark_returns: &[],
            }),
            external_flows: None,
            actual_return: None,
            fees: None,
        }
    }
}

fn value(value: &str) -> Metric<OnlyDecimal> {
    Metric::Value(decimal(value))
}

fn industry(report: &HoldingsAttributionReport) -> &IndustryAttributionReport {
    match &report.industry {
        Metric::Value(industry) => industry,
        Metric::Unavailable(reason) => panic!("industry attribution unavailable: {reason:?}"),
    }
}

fn industry_row<'a>(
    report: &'a IndustryAttributionReport,
    group: &IndustryGroup,
) -> &'a IndustryAttributionRow {
    report.rows.iter().find(|row| &row.group == group).unwrap()
}

fn assert_invalid(request: &HoldingsAttributionRequest<'_>) {
    assert!(matches!(
        analyze_holdings_attribution(request),
        Err(AnalyticsError::InvalidInput(_))
    ));
}

#[test]
fn opening_holdings_cash_and_net_equity_bridge_use_the_same_denominator() {
    let sample = Sample::new();
    let fees = [fee(&sample.portfolio, "application", key(20, 10), "8", "1")];
    let mut request = sample.request();
    request.actual_return = Some(ActualPortfolioReturn {
        evidence: evidence(&sample.portfolio, "net-equity"),
        basis: ActualReturnBasis::NoFlowNetEquity {
            closing_equity: decimal("1040"),
        },
    });
    request.external_flows = Some(AttributionFlowEvidence {
        evidence: evidence(&sample.portfolio, "flows"),
        kind: AttributionFlowKind::AccountExternal,
        events: &[],
    });
    request.fees = Some(AttributionFeeEvidence {
        evidence: evidence(&sample.portfolio, "fees"),
        coverage: AttributionCoverage::Verified,
        additivity_verified: true,
        entries: &fees,
    });
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(report.calculation_version, HOLDINGS_ATTRIBUTION_VERSION);
    assert_eq!(report.portfolio.assets[0].opening_weight, value(".6"));
    assert_eq!(report.portfolio.assets[0].contribution, value(".06"));
    assert_eq!(report.portfolio.assets[1].contribution, value("-.015"));
    assert_eq!(report.portfolio.cash_weight, value(".1"));
    assert_eq!(report.portfolio.cash_contribution, value(".002"));
    assert_eq!(report.portfolio.holdings_return, value(".047"));
    assert_eq!(report.actual.actual_return, value(".04"));
    assert_eq!(report.actual.holdings_difference, value("-.007"));
    assert_eq!(report.actual.fee_contribution, value("-.007"));
    assert_eq!(report.actual.remaining_difference, value("0"));
    assert_eq!(report.actual.flow_source.as_deref(), Some("flows"));
    assert_eq!(report.actual.flow_coverage, AttributionCoverage::Verified);
    assert_eq!(report.actual.fee_coverage, AttributionCoverage::Verified);
    assert!(report.actual.fee_additivity_verified);
    assert_eq!(report.actual.fee_fact_refs, ["application"]);
    assert_eq!(report.asset_return_refs["A.X"], "A.X-return");
    request.fees = None;
    let no_fees = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(no_fees.actual.holdings_difference, value("-.007"));
    assert_eq!(
        no_fees.actual.remaining_difference,
        Metric::Unavailable(UnavailableReason::MissingAttributionFee)
    );
    assert_eq!(no_fees.actual.fee_coverage, AttributionCoverage::Unverified);
}

#[test]
fn brinson_fachler_uses_two_effects_distinct_from_direct_group_excess() {
    let sample = Sample::new();
    let report = analyze_holdings_attribution(&sample.request()).unwrap();
    assert_eq!(
        analyze_holdings_attribution_partial(&sample.request()).unwrap(),
        report
    );
    assert_eq!(
        report.benchmark.as_ref().unwrap().holdings_return,
        value(".026")
    );
    let report = industry(&report);
    assert_eq!(report.active_return, value(".021"));
    assert_eq!(report.brinson_fachler_total, value(".021"));
    let tech = industry_row(report, &IndustryGroup::Industry("Tech".into()));
    assert_eq!(tech.active_contribution, value(".02"));
    assert_eq!(tech.allocation, value(".0054"));
    assert_eq!(tech.selection, value(".012"));
    let other = industry_row(report, &IndustryGroup::Industry("Other".into()));
    assert_eq!(other.active_contribution, value(".001"));
    assert_eq!(other.allocation, value(".0066"));
    assert_eq!(other.selection, value("-.003"));
    let cash = industry_row(report, &IndustryGroup::Cash);
    assert_eq!(cash.allocation, value("0"));
    assert_eq!(cash.selection, value("0"));
}

#[test]
fn partial_industry_output_preserves_independent_groups_and_direct_contributions() {
    let mut sample = Sample::new();
    sample.classifications[0].industry = "Fund only".into();
    let fund_only = IndustryGroup::Industry("Fund only".into());
    let reference = [IndustryBenchmarkReturn {
        evidence: evidence(&sample.benchmark, "independent-fund-only-mean"),
        taxonomy: "taxonomy".into(),
        version: "v1".into(),
        group: fund_only.clone(),
        value: decimal("1e17"),
    }];
    let mut request = sample.request();
    request.industry.as_mut().unwrap().off_benchmark_returns = &reference;
    assert_eq!(
        analyze_holdings_attribution(&request).unwrap_err(),
        AnalyticsError::Numeric("decimal outside output range")
    );
    let report = analyze_holdings_attribution_partial(&request).unwrap();
    let report = industry(&report);
    let out_of_range = Metric::Unavailable(UnavailableReason::AttributionOutputOutOfRange);
    let group = industry_row(report, &fund_only);
    assert_eq!(group.active_contribution, value(".06"));
    assert_eq!(group.allocation, out_of_range);
    assert_eq!(group.selection, out_of_range);
    let other = industry_row(report, &IndustryGroup::Industry("Other".into()));
    assert_eq!(other.allocation, value(".0066"));
    assert_eq!(other.selection, value("-.003"));
    assert_eq!(report.active_return, value(".021"));
    assert_eq!(report.brinson_fachler_total, out_of_range);
}

#[test]
fn off_benchmark_group_keeps_direct_contribution_and_needs_a_reference_for_effects() {
    let mut sample = Sample::new();
    sample.classifications[0].industry = "Fund only".into();
    let mut request = sample.request();
    let report = analyze_holdings_attribution(&request).unwrap();
    let fund_only = IndustryGroup::Industry("Fund only".into());
    let group = industry_row(industry(&report), &fund_only);
    assert_eq!(group.active_contribution, value(".06"));
    assert_eq!(
        group.allocation,
        Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
    );
    assert_eq!(
        group.selection,
        Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
    );
    assert_eq!(
        industry(&report).brinson_fachler_total,
        Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
    );
    let benchmark_only = industry_row(industry(&report), &IndustryGroup::Industry("Tech".into()));
    assert_eq!(benchmark_only.active_contribution, value("-.04"));
    assert_eq!(benchmark_only.selection, value("0"));

    let extra = [IndustryBenchmarkReturn {
        evidence: evidence(&sample.benchmark, "independent-fund-only-mean"),
        taxonomy: "taxonomy".into(),
        version: "v1".into(),
        group: fund_only.clone(),
        value: decimal(".02"),
    }];
    request.industry.as_mut().unwrap().off_benchmark_returns = &extra;
    let report = analyze_holdings_attribution(&request).unwrap();
    let group = industry_row(industry(&report), &fund_only);
    assert_eq!(group.active_contribution, value(".06"));
    assert_eq!(group.allocation, value("-.0036"));
    assert_eq!(group.selection, value(".048"));
    assert_eq!(industry(&report).brinson_fachler_total, value(".021"));
}

#[test]
fn a_known_portfolio_group_mismatch_is_rejected_even_if_benchmark_classification_is_missing() {
    let mut sample = Sample::new();
    sample.classifications[2].visibility = None;
    let extra = [IndustryBenchmarkReturn {
        evidence: evidence(&sample.benchmark, "reference"),
        taxonomy: "taxonomy".into(),
        version: "v1".into(),
        group: IndustryGroup::Industry("Foreign".into()),
        value: decimal(".02"),
    }];
    let mut request = sample.request();
    request.industry.as_mut().unwrap().off_benchmark_returns = &extra;
    assert_eq!(
        analyze_holdings_attribution(&request),
        Err(AnalyticsError::InvalidInput(
            "industry reference group is outside portfolio"
        ))
    );
    request.holdings.portfolio.coverage = AttributionCoverage::Unverified;
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(
        report.industry,
        Metric::Unavailable(UnavailableReason::MissingAttributionClassification)
    );
}

#[test]
fn explicit_zero_portfolio_cash_disproves_cash_reference_even_without_industry_classification() {
    let mut sample = Sample::new();
    sample.classifications[0].visibility = None;
    let extra = [IndustryBenchmarkReturn {
        evidence: evidence(&sample.benchmark, "cash-reference"),
        taxonomy: "taxonomy".into(),
        version: "v1".into(),
        group: IndustryGroup::Cash,
        value: decimal(".02"),
    }];
    let mut request = sample.request();
    request.industry.as_mut().unwrap().off_benchmark_returns = &extra;
    request.holdings.portfolio.total_value = decimal("900");
    request.holdings.portfolio.cash_value = Some(decimal("0"));
    request.holdings.portfolio.cash_return = None;
    let benchmark = request.holdings.benchmark.as_mut().unwrap();
    benchmark.total_value = decimal("900");
    benchmark.cash_value = Some(decimal("0"));
    benchmark.cash_return = None;
    assert_eq!(
        analyze_holdings_attribution(&request),
        Err(AnalyticsError::InvalidInput(
            "industry reference group is outside portfolio"
        ))
    );
}

#[test]
fn confirmed_securities_exclude_unheld_industry_reference_even_when_cash_is_unknown() {
    let sample = Sample::new();
    let extra = [IndustryBenchmarkReturn {
        evidence: evidence(&sample.benchmark, "sector-reference"),
        taxonomy: "taxonomy".into(),
        version: "v1".into(),
        group: IndustryGroup::Industry("Foreign".into()),
        value: decimal(".02"),
    }];
    let mut request = sample.request();
    request.holdings.portfolio.cash_value = None;
    request.holdings.portfolio.cash_return = None;
    request.industry.as_mut().unwrap().off_benchmark_returns = &extra;
    assert_eq!(
        analyze_holdings_attribution(&request),
        Err(AnalyticsError::InvalidInput(
            "industry reference group is outside portfolio"
        ))
    );
}

#[test]
fn a_benchmark_classification_without_a_verified_cut_does_not_disprove_an_external_group_return() {
    let mut sample = Sample::new();
    sample.classifications[2].visibility = None;
    let extra = [IndustryBenchmarkReturn {
        evidence: evidence(&sample.benchmark, "reference"),
        taxonomy: "taxonomy".into(),
        version: "v1".into(),
        group: IndustryGroup::Industry("Tech".into()),
        value: decimal(".02"),
    }];
    let mut request = sample.request();
    request.industry.as_mut().unwrap().off_benchmark_returns = &extra;
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(
        report.industry,
        Metric::Unavailable(UnavailableReason::MissingAttributionClassification)
    );
    sample.classifications[2] = classification("C.X", "Tech");
    let mut request = sample.request();
    request.industry.as_mut().unwrap().off_benchmark_returns = &extra;
    assert_eq!(
        analyze_holdings_attribution(&request),
        Err(AnalyticsError::InvalidInput(
            "reference return replaces held benchmark industry"
        ))
    );
}

#[test]
fn classification_requires_its_own_visible_opening_cut_and_common_taxonomy() {
    for mutation in 0..5 {
        let mut sample = Sample::new();
        let row = &mut sample.classifications[0];
        match mutation {
            0 => row.visibility.as_mut().unwrap().known_at = key(10, 11),
            1 => row.visibility.as_mut().unwrap().effective_at = key(10, 11),
            2 => row.visibility.as_mut().unwrap().start.identity = "another-cut".into(),
            3 => row.version = "new-version".into(),
            _ => row.taxonomy = "another-taxonomy".into(),
        }
        assert_invalid(&sample.request());
    }
    let mut sample = Sample::new();
    sample.classifications[0].visibility = None;
    let report = analyze_holdings_attribution(&sample.request()).unwrap();
    assert_eq!(
        report.industry,
        Metric::Unavailable(UnavailableReason::MissingAttributionClassification)
    );
    assert_eq!(report.portfolio.holdings_return, value(".047"));
    sample.classifications[0] = sample.classifications[1].clone();
    assert_invalid(&sample.request());
}

#[test]
fn fees_and_capital_flows_follow_the_open_start_closed_end_event_range() {
    let sample = Sample::new();
    let fees = [
        fee(&sample.portfolio, "cut-open", key(10, 10), "88", "0"),
        fee(&sample.portfolio, "after-cut-open", key(10, 11), "1", "0"),
        fee(&sample.portfolio, "cut-close", key(20, 10), "2", "1"),
        fee(&sample.portfolio, "after-cut-close", key(20, 11), "99", "0"),
    ];
    let outside = [key(10, 10), key(20, 11)];
    let mut request = sample.request();
    request.fees = Some(AttributionFeeEvidence {
        evidence: evidence(&sample.portfolio, "fees"),
        coverage: AttributionCoverage::Verified,
        additivity_verified: true,
        entries: &fees,
    });
    request.actual_return = Some(ActualPortfolioReturn {
        evidence: evidence(&sample.portfolio, "net-equity"),
        basis: ActualReturnBasis::NoFlowNetEquity {
            closing_equity: decimal("1045"),
        },
    });
    request.external_flows = Some(AttributionFlowEvidence {
        evidence: evidence(&sample.portfolio, "flows"),
        kind: AttributionFlowKind::AccountExternal,
        events: &outside,
    });
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(report.actual.fee_contribution, value("-.002"));
    assert_eq!(report.actual.remaining_difference, value("0"));
    assert_eq!(report.actual.fee_fact_refs, ["after-cut-open", "cut-close"]);
    let in_window_events = [[key(10, 11)], [key(20, 10)]];
    for inside in &in_window_events {
        request.external_flows = Some(AttributionFlowEvidence {
            evidence: evidence(&sample.portfolio, "flows"),
            kind: AttributionFlowKind::AccountExternal,
            events: inside,
        });
        let report = analyze_holdings_attribution(&request).unwrap();
        assert_eq!(
            report.actual.fee_contribution,
            Metric::Unavailable(UnavailableReason::AttributionCapitalFlow)
        );
        assert_eq!(
            report.actual.actual_return,
            Metric::Unavailable(UnavailableReason::AttributionCapitalFlow)
        );
    }
}

#[test]
fn holdings_return_bridge_requires_account_external_flow_evidence() {
    let sample = Sample::new();
    let mut request = sample.request();
    request.external_flows = Some(AttributionFlowEvidence {
        evidence: evidence(&sample.portfolio, "flows"),
        kind: AttributionFlowKind::AccountAndStrategyCapital,
        events: &[],
    });
    assert_eq!(
        analyze_holdings_attribution(&request),
        Err(AnalyticsError::InvalidInput(
            "holdings attribution requires account external flow evidence"
        ))
    );
}

#[test]
fn flow_container_length_is_checked_before_parsing_invalid_holdings() {
    let sample = Sample::new();
    let events = vec![key(10, 11); MAX_OBSERVATIONS + 1];
    let mut request = sample.request();
    request.holdings.portfolio.total_value = decimal("0");
    request.external_flows = Some(AttributionFlowEvidence {
        evidence: evidence(&sample.portfolio, "flows"),
        kind: AttributionFlowKind::AccountExternal,
        events: &events,
    });
    assert_eq!(
        analyze_holdings_attribution(&request),
        Err(AnalyticsError::InvalidInput(
            "too many attribution flow events"
        ))
    );
}

#[test]
fn net_twr_retains_the_original_gap_with_flows_and_incompatible_bases_are_rejected() {
    let sample = Sample::new();
    let fees = [fee(&sample.portfolio, "application", key(20, 10), "7", "0")];
    let flows = [key(20, 10)];
    let mut request = sample.request();
    request.actual_return = Some(ActualPortfolioReturn {
        evidence: evidence(&sample.portfolio, "net-twr"),
        basis: ActualReturnBasis::CumulativeNetTwr {
            return_rate: decimal(".040"),
        },
    });
    request.external_flows = Some(AttributionFlowEvidence {
        evidence: evidence(&sample.portfolio, "flows"),
        kind: AttributionFlowKind::AccountExternal,
        events: &flows,
    });
    request.fees = Some(AttributionFeeEvidence {
        evidence: evidence(&sample.portfolio, "fees"),
        coverage: AttributionCoverage::Verified,
        additivity_verified: true,
        entries: &fees,
    });
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(report.actual.actual_return, value(".04"));
    assert_eq!(report.actual.holdings_difference, value("-.007"));
    assert_eq!(
        report.actual.fee_contribution,
        Metric::Unavailable(UnavailableReason::AttributionCapitalFlow)
    );
    assert_eq!(
        report.actual.remaining_difference,
        Metric::Unavailable(UnavailableReason::AttributionCapitalFlow)
    );
    for basis in [
        ActualReturnBasis::AnnualizedMwr,
        ActualReturnBasis::GrossReturn,
        ActualReturnBasis::RawEquityChange,
    ] {
        request.actual_return.as_mut().unwrap().basis = basis;
        assert_invalid(&request);
    }
}

#[test]
fn bridge_requires_the_exact_account_currency_and_two_cuts() {
    let sample = Sample::new();
    let mut request = sample.request();
    let mut bad_evidence = evidence(&sample.portfolio, "net-twr");
    bad_evidence.period.end.identity = "different-end".into();
    request.actual_return = Some(ActualPortfolioReturn {
        evidence: bad_evidence,
        basis: ActualReturnBasis::CumulativeNetTwr {
            return_rate: decimal(".04"),
        },
    });
    assert_invalid(&request);
    request.actual_return = None;
    let mut wrong_fee = fee(&sample.portfolio, "fee", key(20, 11), "1", "0");
    wrong_fee.scope.source_ref = "wrong-run".into();
    let fees = [wrong_fee];
    request.fees = Some(AttributionFeeEvidence {
        evidence: evidence(&sample.portfolio, "fees"),
        coverage: AttributionCoverage::Unverified,
        additivity_verified: false,
        entries: &fees,
    });
    assert_invalid(&request);
}

#[test]
fn positive_cash_requires_a_return_and_missing_cash_is_distinct_from_explicit_zero() {
    let sample = Sample::new();
    let mut request = sample.request();
    request.holdings.portfolio.cash_return = None;
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(report.portfolio.cash_weight, value(".1"));
    assert_eq!(
        report.portfolio.cash_contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
    );
    assert_eq!(
        report.portfolio.holdings_return,
        Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
    );
    assert_eq!(report.portfolio.assets[0].contribution, value(".06"));
    request.holdings.portfolio.cash_value = None;
    let report = analyze_holdings_attribution(&request).unwrap();
    assert!(!report.portfolio.weights_complete);
    request.holdings.portfolio.total_value = decimal("900");
    request.holdings.portfolio.cash_value = Some(decimal("0"));
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(report.portfolio.cash_contribution, value("0"));
    assert_eq!(report.portfolio.holdings_return, value(".05"));
    request.holdings.portfolio.total_value = decimal("1000");
    assert_invalid(&request);
    request.holdings.portfolio.coverage = AttributionCoverage::Unverified;
    request.holdings.benchmark.as_mut().unwrap().coverage = AttributionCoverage::Unverified;
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(
        industry(&report).active_return,
        Metric::Unavailable(UnavailableReason::MissingAttributionCoverage)
    );
}

#[test]
fn aggregates_exact_numerators_and_compares_the_right_cut() {
    let sample = Sample::new();
    let positions = [
        position("A.X", "1"),
        position("B.X", "1"),
        position("C.X", "1"),
    ];
    let returns = [
        asset_return("A.X", ".1"),
        asset_return("B.X", ".1"),
        asset_return("C.X", ".1"),
    ];
    let mut request = sample.request();
    request.industry = None;
    request.holdings.benchmark = None;
    request.holdings.portfolio.positions = &positions;
    request.holdings.asset_returns = &returns;
    request.holdings.portfolio.total_value = decimal("3");
    request.holdings.portfolio.cash_value = Some(decimal("0"));
    request.holdings.portfolio.cash_return = None;
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(
        report.portfolio.assets[0].opening_weight,
        value(".333333333333333333")
    );
    assert_eq!(
        report.portfolio.assets[0].contribution,
        value(".033333333333333333")
    );
    assert_eq!(report.portfolio.holdings_return, value(".1"));
    let micro_positions = [position("A.X", "1"), position("B.X", "1")];
    let micro_returns = [asset_return("A.X", "3e-19"), asset_return("B.X", "9e-19")];
    request.holdings.portfolio.total_value = decimal("2");
    request.holdings.portfolio.positions = &micro_positions;
    request.holdings.asset_returns = &micro_returns;
    let report = analyze_holdings_attribution(&request).unwrap();
    assert_eq!(report.portfolio.assets[0].contribution, value("0"));
    assert_eq!(report.portfolio.assets[1].contribution, value("0"));
    assert_eq!(report.portfolio.holdings_return, value("1e-18"));
    request.holdings.portfolio.start.identity = "wrong-opening-cut".into();
    assert_invalid(&request);
}

#[test]
fn uses_unrounded_benchmark_industry_returns_for_brinson_fachler() {
    // Benchmark sector X earns 1/3, with weight 3/4. Its total return is 1/4.
    // Portfolio sector X earns zero and has weight 1. Allocation is 1/48.
    let sample = Sample::new();
    let positions = [position("A.X", "1")];
    let members = [
        position("B.X", "1"),
        position("C.X", "2"),
        position("D.X", "1"),
    ];
    let returns = [
        asset_return("A.X", "0"),
        asset_return("B.X", "1"),
        asset_return("C.X", "0"),
        asset_return("D.X", "0"),
    ];
    let classes = [
        classification("A.X", "X"),
        classification("B.X", "X"),
        classification("C.X", "X"),
        classification("D.X", "Y"),
    ];
    let mut request = sample.request();
    request.holdings.portfolio.positions = &positions;
    request.holdings.portfolio.total_value = decimal("1");
    request.holdings.portfolio.cash_value = Some(decimal("0"));
    let benchmark = request.holdings.benchmark.as_mut().unwrap();
    benchmark.positions = &members;
    benchmark.total_value = decimal("4");
    benchmark.cash_value = Some(decimal("0"));
    request.holdings.asset_returns = &returns;
    request.industry.as_mut().unwrap().classifications = &classes;
    let report = analyze_holdings_attribution(&request).unwrap();
    let row = industry_row(industry(&report), &IndustryGroup::Industry("X".into()));
    assert_eq!(row.allocation, value(".020833333333333333"));
    assert_eq!(row.selection, value("-.333333333333333333"));
    assert_eq!(industry(&report).brinson_fachler_total, value("-.25"));
}

#[test]
fn asset_return_rejects_oversize_foreign_instrument_and_wrong_period() {
    let sample = Sample::new();
    let mut rows = vec![sample.returns[0].clone(); 5];
    rows[0].value = decimal("-2");
    let mut request = sample.request();
    request.holdings.asset_returns = &rows;
    assert_eq!(
        analyze_holdings_attribution(&request),
        Err(AnalyticsError::InvalidInput(
            "too many attribution positions or asset returns"
        ))
    );
    let foreign = [asset_return("FOREIGN.X", ".1")];
    request.holdings.asset_returns = &foreign;
    assert_invalid(&request);
    let mut wrong_period = [sample.returns[0].clone()];
    wrong_period[0].period.end.key = key(21, 10);
    request.holdings.asset_returns = &wrong_period;
    assert_invalid(&request);
}

#[test]
fn a_valid_input_return_beyond_the_publication_limit_is_a_numeric_error() {
    let sample = Sample::new();
    let positions = [position("A.X", "1")];
    let returns = [asset_return("A.X", "1e16")];
    let mut request = sample.request();
    request.industry = None;
    request.holdings.benchmark = None;
    request.holdings.portfolio.positions = &positions;
    request.holdings.portfolio.total_value = decimal("1");
    request.holdings.portfolio.cash_value = Some(decimal("0"));
    request.holdings.portfolio.cash_return = None;
    request.holdings.asset_returns = &returns;
    assert_eq!(
        analyze_holdings_attribution(&request),
        Err(AnalyticsError::Numeric("decimal outside output range"))
    );
}
