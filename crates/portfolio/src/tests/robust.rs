use super::*;
use crate::Constraints;

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn budget(invested: &str, cap: &str, minimum_cash: &str) -> Budget {
    Budget::new(&Constraints {
        invested_weight: decimal(invested),
        max_weight: decimal(cap),
        min_cash_weight: decimal(minimum_cash),
    })
    .unwrap()
}

fn model<const N: usize>(
    nominal: [&str; N],
    downside: [&str; N],
    uncertainty_budget: &str,
) -> ReturnModel {
    ReturnModel {
        nominal: nominal.map(decimal).to_vec(),
        downside: downside.map(decimal).to_vec(),
        uncertainty_budget: decimal(uncertainty_budget),
    }
}

fn verify_return<const N: usize>(
    model: &ReturnModel,
    weights: [&str; N],
    penalty: &str,
    worst: &str,
) {
    let weights = weights.map(decimal);
    assert_eq!(model.downside_penalty(&weights).unwrap(), decimal(penalty));
    assert_eq!(model.worst_return(&weights).unwrap(), decimal(worst));
}

#[test]
fn analytic_portfolios_match_their_exact_worst_returns() {
    let nominal = ["0.12", "0.10"];
    let downside = ["0.3", "0.1"];
    for (gamma, weights, penalty, worst) in [
        ("0", ["1", "0"], "0", "0.12"),
        ("0.5", ["0.25", "0.75"], "0.0375", "0.0675"),
        ("1", ["0.25", "0.75"], "0.075", "0.03"),
        ("1.5", ["0", "1"], "0.1", "0"),
        ("2", ["0", "1"], "0.1", "0"),
    ] {
        verify_return(&model(nominal, downside, gamma), weights, penalty, worst);
    }
    verify_return(
        &model(nominal, downside, "0.5"),
        ["0.3", "0.6"],
        "0.045",
        "0.051",
    );
    verify_return(
        &model(["-0.3", "-0.1", "-0.2"], ["0", "0", "0"], "0"),
        ["0", "0.6", "0.4"],
        "0",
        "-0.14",
    );
}

#[test]
fn fractional_budget_stresses_largest_weighted_deviations_first() {
    let model = model(["0.12", "0.1", "-0.04"], ["0.3", "0.1", "0.2"], "1.5");
    verify_return(&model, ["0.5", "0.2", "0.3"], "0.18", "-0.112");
}

#[test]
fn equal_exposures_consume_separate_budget_units_and_zero_weights_have_no_exposure() {
    verify_return(
        &model(["0", "0"], ["1", "1"], "1.5"),
        ["0.5", "0.5"],
        "0.75",
        "-0.75",
    );
    verify_return(
        &model(["0.1", "-0.3"], ["0", "2"], "1.5"),
        ["1", "0"],
        "0",
        "0.1",
    );
}

#[test]
fn continuous_proof_rejects_a_forged_upper_bound_and_an_infeasible_weight_sum() {
    let model = model(["0.12", "0.10"], ["0.3", "0.1"], "0.5");
    let budget = budget("1", "1", "0");
    let denominator = decimal("1");
    let feasible_weights = ["0.25", "0.75"].map(decimal);
    let mut upper = ObjectiveBound {
        numerator: decimal("0.0675"),
        denominator: denominator.clone(),
    };
    model
        .verify_continuous(&feasible_weights, &denominator, &budget, &upper)
        .unwrap();
    upper.numerator = decimal("0.0676");
    let error = model
        .verify_continuous(&feasible_weights, &denominator, &budget, &upper)
        .unwrap_err();
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(
        error.to_string().contains("continuous objective"),
        "{error}"
    );

    let infeasible_weights = ["0.25", "0.65"].map(decimal);
    upper.numerator = decimal("0.0575");
    assert_eq!(
        model.worst_return(&infeasible_weights).unwrap(),
        upper.numerator
    );
    let error = model
        .verify_continuous(&infeasible_weights, &denominator, &budget, &upper)
        .unwrap_err();
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(error.to_string().contains("investment budget"), "{error}");
}

#[test]
fn zero_downside_and_constant_negative_returns_certify_zero_publication_gap() {
    let model = model(["-0.1", "-0.1"], ["0", "0"], "0.5");
    let budget = budget("0.9", "0.6", "0.1");
    let initial = OptimizationWeights::Unconstrained(
        super::super::capped_allocation::StartingWeights::new(2, &budget).unwrap(),
    );
    let (_, _, upper_bound) = model.solve(&initial, &budget, None).unwrap();
    assert_eq!(
        upper_bound.numerator,
        only_multiply(&decimal("-0.09"), &upper_bound.denominator).unwrap(),
    );
    model
        .verify_published(&["0.6", "0.3"].map(decimal), &budget, &upper_bound)
        .unwrap();
}
