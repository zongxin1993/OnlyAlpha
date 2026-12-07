use crate::{
    Allocation, Candidate, Constraints, OptimizationObjective, PortfolioError, Selection, optimize,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
};

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn candidates(names: &[&str]) -> Vec<Candidate> {
    names
        .iter()
        .map(|name| Candidate {
            instrument: name.parse().unwrap(),
            score: None,
        })
        .collect()
}

fn instruments(rows: &[Candidate]) -> Vec<OnlyInstrumentId> {
    rows.iter().map(|row| row.instrument.clone()).collect()
}

fn expected_returns(values: &[(&str, &str)]) -> Vec<(OnlyInstrumentId, OnlyDecimal)> {
    values
        .iter()
        .map(|(id, value)| (id.parse().unwrap(), decimal(value)))
        .collect()
}

fn covariance<const N: usize>(rows: [[&str; N]; N]) -> Vec<Vec<OnlyDecimal>> {
    rows.iter()
        .map(|row| row.iter().map(|value| decimal(value)).collect())
        .collect()
}

fn constraints(invested: &str, cap: &str, cash: &str) -> Constraints {
    Constraints {
        invested_weight: decimal(invested),
        max_weight: decimal(cap),
        min_cash_weight: decimal(cash),
    }
}

fn maximum_sharpe(
    candidates: &[Candidate],
    axis: &[OnlyInstrumentId],
    matrix: &[Vec<OnlyDecimal>],
    returns: &[(OnlyInstrumentId, OnlyDecimal)],
    rate: &str,
    limits: &Constraints,
) -> Result<Allocation, PortfolioError> {
    optimize(
        candidates,
        Selection::All,
        OptimizationObjective::MaximumSharpe {
            instruments: axis,
            covariance: matrix,
            expected_returns: returns,
            risk_free_rate: &decimal(rate),
        },
        limits,
    )
}

fn product(left: &OnlyDecimal, right: &OnlyDecimal) -> OnlyDecimal {
    only_multiply(left, right).unwrap()
}

fn assert_diagonal_sharpe_gap(
    weights: [&OnlyDecimal; 2],
    excess_returns: [OnlyDecimal; 2],
    variances: [OnlyDecimal; 2],
    feasible_first_weight: [&str; 2],
    variance_lower_bound: &str,
) -> OnlyDecimal {
    let m = only_add(
        &product(weights[0], &excess_returns[0]),
        &product(weights[1], &excess_returns[1]),
    )
    .unwrap();
    let exposure_a = product(weights[0], &variances[0]);
    let exposure_b = product(weights[1], &variances[1]);
    let variance = only_add(
        &product(weights[0], &exposure_a),
        &product(weights[1], &exposure_b),
    )
    .unwrap();
    assert!(m > decimal("0") && variance > decimal("0"));

    // 预算固定时，增配 A 必须等额减配 B。一阶线性目标最大值在两端之一。
    let spread = only_subtract(&excess_returns[0], &excess_returns[1]).unwrap();
    let exposure_spread = only_subtract(&exposure_a, &exposure_b).unwrap();
    let direction =
        only_subtract(&product(&variance, &spread), &product(&m, &exposure_spread)).unwrap();
    let [left, right] = feasible_first_weight.map(|endpoint| {
        product(
            &direction,
            &only_subtract(&decimal(endpoint), weights[0]).unwrap(),
        )
    });
    let gap = if left > right { left } else { right };
    let squared_bound = product(
        &product(&variance, &variance),
        &product(&decimal("1e-16"), &decimal(variance_lower_bound)),
    );
    assert!(gap >= decimal("0"));
    assert!(product(&gap, &gap) <= squared_bound);
    gap
}

#[test]
fn cash_rate_and_cap_match_the_two_asset_analytic_solution() {
    let mut rows = candidates(&["A.X", "B.X"]);
    let axis = instruments(&rows);
    let matrix = covariance([["1", "0"], ["0", "4"]]);
    let returns = expected_returns(&[("B.X", "0.05"), ("A.X", "0.03")]);
    for (cap, expected, endpoints, variance_floor) in [
        ("1", ["0.6", "0.3"], ["0", "0.9"], "0.648"),
        ("0.55", ["0.55", "0.35"], ["0.35", "0.55"], "0.7925"),
    ] {
        let limits = constraints("0.9", cap, "0.1");
        let result = maximum_sharpe(&rows, &axis, &matrix, &returns, "0.01", &limits).unwrap();
        assert_eq!(result.weights.len(), 2);
        let weights = [&result.weights[0].1, &result.weights[1].1];
        for ((id, weight), (instrument, expected_weight)) in result
            .weights
            .iter()
            .zip(["A.X", "B.X"].into_iter().zip(expected))
        {
            assert_eq!(id, &instrument.parse::<OnlyInstrumentId>().unwrap());
            assert!(weight > &decimal("0") && weight <= &limits.max_weight);
            assert!(weight.fractional_precision() <= 12);
            let error = only_subtract(weight, &decimal(expected_weight)).unwrap();
            assert!(
                decimal("-1e-8") <= error && error <= decimal("1e-8"),
                "{id}: {weight}, 预期 {expected_weight}"
            );
        }
        assert_eq!(only_add(weights[0], weights[1]).unwrap(), decimal("0.9"));
        assert_eq!(result.cash_weight, decimal("0.1"));
        assert_diagonal_sharpe_gap(
            weights,
            [decimal("0.02"), decimal("0.04")],
            [decimal("1"), decimal("4")],
            endpoints,
            variance_floor,
        );
        if cap == "0.55" {
            assert_eq!(weights[0], &limits.max_weight);
        }

        rows.reverse();
        let reordered_axis = [axis[1].clone(), axis[0].clone()];
        let reordered_matrix = covariance([["4", "0"], ["0", "1"]]);
        assert_eq!(
            maximum_sharpe(
                &rows,
                &reordered_axis,
                &reordered_matrix,
                &returns,
                "0.01",
                &limits
            ),
            Ok(result)
        );
    }
}

#[test]
fn zero_support_gap_accepts_the_exact_boundary_with_tiny_variance() {
    let rows = candidates(&["B.X", "A.X"]);
    let axis = instruments(&rows);
    let matrix = covariance([["1", "0"], ["0", "1e-13"]]);
    let returns = expected_returns(&[("A.X", "0.02"), ("B.X", "0")]);
    let limits = constraints("1", "1", "0");
    let result = maximum_sharpe(&rows, &axis, &matrix, &returns, "0.01", &limits).unwrap();
    assert_eq!(result.weights, vec![("A.X".parse().unwrap(), decimal("1"))]);
    assert_eq!(result.cash_weight, decimal("0"));
    let gap = assert_diagonal_sharpe_gap(
        [&result.weights[0].1, &decimal("0")],
        [decimal("0.01"), decimal("-0.01")],
        [decimal("1e-13"), decimal("1")],
        ["0", "1"],
        "0",
    );
    assert_eq!(gap, decimal("0"));
}

#[test]
fn positive_asset_return_is_insufficient_when_the_cap_forces_nonpositive_excess() {
    let rows = candidates(&["A.X", "B.X"]);
    let axis = instruments(&rows);
    let matrix = covariance([["1", "0"], ["0", "1"]]);
    let limits = constraints("1", "0.6", "0");
    for returns in [
        expected_returns(&[("A.X", "0.02"), ("B.X", "-0.99")]),
        expected_returns(&[("A.X", "0.05"), ("B.X", "-0.05")]),
    ] {
        // 两组输入的最大超额收益分别为 -0.394 和 0。
        assert!(matches!(
            maximum_sharpe(&rows, &axis, &matrix, &returns, "0.01", &limits),
            Err(PortfolioError::Infeasible(_))
        ));
    }
}

#[test]
fn return_keys_and_decimal_precision_are_validated() {
    let rows = candidates(&["A.X", "B.X"]);
    let axis = instruments(&rows);
    let matrix = covariance([["1", "0"], ["0", "4"]]);
    let limits = constraints("1", "1", "0");
    let returns = expected_returns(&[("A.X", "0.03"), ("B.X", "0.05")]);
    for (returns, rate) in [
        (returns[..1].to_vec(), "0.01"),
        (
            expected_returns(&[("A.X", "0.03"), ("A.X", "0.05")]),
            "0.01",
        ),
        (
            expected_returns(&[("A.X", "0.03"), ("B.X", "0.05"), ("C.X", "0.01")]),
            "0.01",
        ),
        (
            expected_returns(&[("A.X", "1e-25"), ("B.X", "0.05")]),
            "0.01",
        ),
        (returns.clone(), "1e-25"),
        (returns.clone(), "1e28"),
    ] {
        assert!(matches!(
            maximum_sharpe(&rows, &axis, &matrix, &returns, rate, &limits),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
}

#[test]
fn one_weight_quantum_uses_positive_sharpe_and_breaks_exact_ties_by_id() {
    let rows = candidates(&["C.X", "B.X", "A.X"]);
    let axis = instruments(&rows);
    let matrix = covariance([["1", "0", "0"], ["0", "1", "0"], ["0", "0", "9"]]);
    let limits = constraints("1e-12", "1", "0.999999999999");
    for (mean_a, expected) in [("0.02", "B.X"), ("0.05", "A.X")] {
        // 无风险收益为 -0.01。B 的 Sharpe 是 0.02，A 依次为 0.01 和 0.02。
        // C 的超额收益为负，不能由平方后较大的绝对值胜出。
        let returns = expected_returns(&[("A.X", mean_a), ("B.X", "0.01"), ("C.X", "-1")]);
        let result = maximum_sharpe(&rows, &axis, &matrix, &returns, "-0.01", &limits).unwrap();
        assert_eq!(
            result.weights,
            vec![(expected.parse().unwrap(), decimal("1e-12"))]
        );
        assert_eq!(result.cash_weight, decimal("0.999999999999"));
    }
}
