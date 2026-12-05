use super::*;
use onlyalpha_domain::enums::OnlyCurrencyType;

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn value(expected: &str) -> Metric<OnlyDecimal> {
    Metric::Value(decimal(expected))
}

fn boundary(time_nanos: i128, sequence: u64, equity: Option<&str>) -> CashFlowBoundary {
    CashFlowBoundary {
        time_nanos,
        sequence,
        equity: equity.map(decimal),
    }
}

fn flow(day: i128, sequence: u64, amount: &str, equity: Option<(&str, &str)>) -> ExternalCashFlow {
    ExternalCashFlow {
        time_nanos: day * DAY_NANOS,
        sequence,
        amount: decimal(amount),
        valuation: equity.map(|(before, after)| CashFlowValuation {
            before: decimal(before),
            after: decimal(after),
        }),
    }
}

fn run(
    start: CashFlowBoundary,
    end: CashFlowBoundary,
    flows: &[ExternalCashFlow],
) -> Result<CashFlowReturnReport, AnalyticsError> {
    analyze_cash_flows(
        OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
        start,
        end,
        flows,
    )
}

fn window(days: i128, ending: Option<&str>, flows: &[ExternalCashFlow]) -> CashFlowReturnReport {
    run(
        boundary(0, 0, Some("100")),
        boundary(days * DAY_NANOS, 10_000, ending),
        flows,
    )
    .unwrap()
}

#[test]
fn links_periods_across_each_valued_flow_and_preserves_independent_mwr() {
    let mut deposit = flow(100, 1, "50", Some(("110", "160")));
    let result = window(365, Some("176"), &[deposit.clone()]);
    assert_eq!(result.time_weighted, value("0.21"));
    assert_eq!(result.flow_count, 1);
    deposit.valuation = None;
    let missing = window(365, Some("176"), &[deposit]);
    assert_eq!(
        missing.time_weighted,
        Metric::Unavailable(UnavailableReason::MissingValuation)
    );
    assert_eq!(missing.money_weighted, result.money_weighted);
    assert!(matches!(missing.money_weighted, Metric::Value(_)));
    let missing = window(365, None, &[flow(100, 1, "50", None)]);
    assert_eq!(
        missing.time_weighted,
        Metric::Unavailable(UnavailableReason::MissingValuation)
    );
    assert_eq!(
        missing.money_weighted,
        Metric::Unavailable(UnavailableReason::MissingValuation)
    );
}

#[test]
fn same_time_uses_sequence_and_zero_amount_does_not_split() {
    let flows = [
        flow(100, 1, "50", Some(("110", "160"))),
        flow(100, 2, "-50", Some(("160", "110"))),
        flow(200, 3, "0", None),
    ];
    let result = window(365, Some("121"), &flows);
    assert_eq!(result.time_weighted, value("0.21"));
    assert_eq!(result.money_weighted, value("0.21"));
    assert_eq!(result.flow_count, 2);
    for invalid in [
        [flows[0].clone(), flows[0].clone()],
        [flows[1].clone(), flows[0].clone()],
    ] {
        assert!(matches!(
            run(
                boundary(0, 0, Some("100")),
                boundary(365 * DAY_NANOS, 3, Some("121")),
                &invalid
            ),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
    assert!(matches!(
        run(
            boundary(0, 0, Some("100")),
            boundary(365 * DAY_NANOS, 2, Some("121")),
            &[flow(100, 1, "50", Some(("110", "150")))]
        ),
        Err(AnalyticsError::InvalidInput(
            "flow valuation does not reconcile"
        ))
    ));
}

#[test]
fn zero_basis_or_capital_restart_differs_from_final_loss() {
    for flow in [
        flow(100, 1, "50", Some(("0", "50"))),
        flow(100, 1, "-100", Some(("100", "0"))),
    ] {
        assert_eq!(
            window(365, Some("50"), &[flow]).time_weighted,
            Metric::Unavailable(UnavailableReason::NonPositiveBasis)
        );
    }
    let result = window(365, Some("0"), &[]);
    assert_eq!(result.time_weighted, value("-1"));
    assert_eq!(
        result.money_weighted,
        Metric::Unavailable(UnavailableReason::NoRoot)
    );
    assert!(matches!(
        run(
            boundary(0, 0, Some("100")),
            boundary(365 * DAY_NANOS, 2, Some("40")),
            &[flow(100, 1, "50", Some(("-10", "40")))]
        ),
        Err(AnalyticsError::InvalidInput("negative boundary equity"))
    ));
}

#[test]
fn mwr_is_annualized_by_investor_utc_day_and_proves_root_eligibility() {
    for (days, equity, expected) in [
        (365, "110", "0.1"),
        (365, "100", "0"),
        (365, "80", "-0.2"),
        (73, "110", "0.61051"),
    ] {
        assert_eq!(
            window(days, Some(equity), &[]).money_weighted,
            value(expected)
        );
    }
    let result = run(
        boundary(-1, 0, Some("100")),
        boundary(364 * DAY_NANOS, 3, Some("110")),
        &[],
    )
    .unwrap();
    assert_eq!(result.money_weighted, value("0.1"));
    let result = window(365, Some("220"), &[flow(0, 1, "100", Some(("100", "200")))]);
    assert_eq!(result.money_weighted, value("0.1"));
    let flows = [flow(365, 1, "-230", None), flow(730, 2, "200", None)];
    let result = window(730, Some("68"), &flows);
    assert_eq!(
        result.money_weighted,
        Metric::Unavailable(UnavailableReason::UniquenessUnproven)
    );
    let result = run(
        boundary(0, 0, Some("100")),
        boundary(1, 1, Some("110")),
        &[],
    )
    .unwrap();
    assert_eq!(result.time_weighted, value("0.1"));
    assert_eq!(
        result.money_weighted,
        Metric::Unavailable(UnavailableReason::SameUtcDay)
    );
}

#[test]
fn mwr_resource_and_search_range_do_not_hide_a_twr() {
    let result = window(36_601, Some("110"), &[]);
    assert_eq!(
        result.money_weighted,
        Metric::Unavailable(UnavailableReason::ResourceLimit)
    );
    assert_eq!(result.time_weighted, value("0.1"));
    let result = window(1, Some("1000"), &[]);
    assert_eq!(
        result.money_weighted,
        Metric::Unavailable(UnavailableReason::RootOutsideRange)
    );
    assert_eq!(result.time_weighted, value("9"));
}

#[test]
fn validates_amounts_and_distinguishes_empty_from_indeterminate() {
    let empty = run(
        boundary(0, 0, Some("100")),
        boundary(0, 0, Some("100")),
        &[],
    )
    .unwrap();
    assert_eq!(
        empty.time_weighted,
        Metric::Unavailable(UnavailableReason::EmptyWindow)
    );
    assert_eq!(
        empty.money_weighted,
        Metric::Unavailable(UnavailableReason::EmptyWindow)
    );
    let indeterminate = run(
        boundary(0, 0, Some("0")),
        boundary(365 * DAY_NANOS, 1, Some("0")),
        &[],
    )
    .unwrap();
    assert_eq!(
        indeterminate.time_weighted,
        Metric::Unavailable(UnavailableReason::NonPositiveBasis)
    );
    assert_eq!(
        indeterminate.money_weighted,
        Metric::Unavailable(UnavailableReason::Indeterminate)
    );
    assert!(matches!(
        run(
            boundary(0, 0, Some("100")),
            boundary(365 * DAY_NANOS, 2, Some("110")),
            &[flow(1, 1, "1e-1000000000", None)]
        ),
        Err(AnalyticsError::InvalidInput("decimal outside input range"))
    ));
}
