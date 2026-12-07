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

fn instruments(names: &[&str]) -> Vec<OnlyInstrumentId> {
    names.iter().map(|name| name.parse().unwrap()).collect()
}

fn candidates(names: &[&str]) -> Vec<Candidate> {
    instruments(names)
        .into_iter()
        .map(|instrument| Candidate {
            instrument,
            score: None,
        })
        .collect()
}

fn covariance<const N: usize, const M: usize>(rows: [[&str; N]; M]) -> Vec<Vec<OnlyDecimal>> {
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

fn maximum_diversification(
    candidates: &[Candidate],
    selection: Selection<'_>,
    axis: &[OnlyInstrumentId],
    matrix: &[Vec<OnlyDecimal>],
    limits: &Constraints,
) -> Result<Allocation, PortfolioError> {
    optimize(
        candidates,
        selection,
        OptimizationObjective::MaximumDiversification {
            instruments: axis,
            covariance: matrix,
        },
        limits,
    )
}

fn assert_allocation(
    result: &Allocation,
    expected: &[(&str, &str)],
    limits: &Constraints,
    tolerance: &str,
    cash: &str,
) {
    assert_eq!(result.weights.len(), expected.len());
    let tolerance = decimal(tolerance);
    let negative_tolerance = only_subtract(&decimal("0"), &tolerance).unwrap();
    let mut budget = decimal("0");
    for ((id, weight), (expected_id, expected_weight)) in result.weights.iter().zip(expected) {
        assert_eq!(*id, expected_id.parse::<OnlyInstrumentId>().unwrap());
        assert!(*weight > decimal("0") && *weight <= limits.max_weight);
        assert!(weight.fractional_precision() <= 12);
        let error = only_subtract(weight, &decimal(expected_weight)).unwrap();
        assert!(
            negative_tolerance <= error && error <= tolerance,
            "{id} 权重为 {weight}，预期 {expected_weight}，容差 {tolerance}"
        );
        budget = only_add(&budget, weight).unwrap();
    }
    assert_eq!(budget, limits.invested_weight);
    assert_eq!(result.cash_weight, decimal(cash));
    assert!(result.cash_weight >= limits.min_cash_weight);
}

fn decimal_dot(left: &[OnlyDecimal], right: &[OnlyDecimal]) -> OnlyDecimal {
    left.iter().zip(right).fold(decimal("0"), |sum, (a, b)| {
        only_add(&sum, &only_multiply(a, b).unwrap()).unwrap()
    })
}

fn assert_exact_support<const N: usize>(
    weights: [OnlyDecimal; N],
    volatilities: [&str; N],
    matrix: &[Vec<OnlyDecimal>],
    expected_variance: &str,
    expected_numerator: &str,
    expected_direction: [&str; N],
) {
    let volatilities = volatilities.map(decimal);
    let exposures: Vec<_> = matrix
        .iter()
        .map(|row| decimal_dot(row, &weights))
        .collect();
    let variance = decimal_dot(&weights, &exposures);
    let numerator = decimal_dot(&weights, &volatilities);
    assert_eq!(variance, decimal(expected_variance));
    assert_eq!(numerator, decimal(expected_numerator));
    for ((volatility, exposure), expected) in
        volatilities.iter().zip(&exposures).zip(expected_direction)
    {
        let risk_term = only_multiply(&variance, volatility).unwrap();
        let numerator_term = only_multiply(&numerator, exposure).unwrap();
        assert_eq!(
            only_subtract(&risk_term, &numerator_term).unwrap(),
            decimal(expected)
        );
    }
}

fn assert_true_ratio(
    result: &Allocation,
    axis: &[OnlyInstrumentId],
    matrix: &[Vec<OnlyDecimal>],
    expected: f64,
) {
    let as_float = |value: &OnlyDecimal| value.to_string().parse::<f64>().unwrap();
    let weights: Vec<_> = axis
        .iter()
        .map(|id| {
            result
                .weights
                .iter()
                .find(|(instrument, _)| instrument == id)
                .map_or(0.0, |(_, weight)| as_float(weight))
        })
        .collect();
    // 直接从原矩阵取平方根并计算已发布权重的比率。
    let mut numerator = 0.0;
    let mut variance = 0.0;
    for (i, row) in matrix.iter().enumerate() {
        numerator += weights[i] * as_float(&row[i]).sqrt();
        for (j, covariance) in row.iter().enumerate() {
            variance += weights[i] * weights[j] * as_float(covariance);
        }
    }
    let actual = numerator / variance.sqrt();
    assert!(
        (actual - expected).abs() <= 1e-8,
        "分散化比率为 {actual}，预期 {expected}"
    );
}

#[test]
fn diagonal_covariance_matches_the_analytic_interior_and_capped_weights() {
    let rows = candidates(&["B.X", "A.X"]);
    let axis = instruments(&["A.X", "B.X"]);
    let matrix = covariance([["1", "0"], ["0", "4"]]);
    let limits = constraints("0.9", "1", "0.1");
    let result = maximum_diversification(&rows, Selection::All, &axis, &matrix, &limits).unwrap();
    // Cauchy–Schwarz 等号要求 w_A = 2w_B，最优比率为 √2。
    assert_allocation(
        &result,
        &[("A.X", "0.6"), ("B.X", "0.3")],
        &limits,
        "1e-8",
        "0.1",
    );
    assert_true_ratio(&result, &axis, &matrix, std::f64::consts::SQRT_2);

    let limits = constraints("0.9", "0.55", "0.1");
    let result = maximum_diversification(&rows, Selection::All, &axis, &matrix, &limits).unwrap();
    assert_allocation(
        &result,
        &[("A.X", "0.55"), ("B.X", "0.35")],
        &limits,
        "0",
        "0.1",
    );
    assert_true_ratio(&result, &axis, &matrix, 1.25 / 0.7925_f64.sqrt());
    // d_A > d_B，固定预算下支撑线在 A 达到上限处取最大值，间隙为零。
    assert_exact_support(
        [result.weights[0].1.clone(), result.weights[1].1.clone()],
        ["1", "2"],
        &matrix,
        "0.7925",
        "1.25",
        ["0.105", "-0.165"],
    );
}

#[test]
fn correlated_asset_is_omitted_independently_of_axis_order_and_covariance_scale() {
    let rows = candidates(&["A.X", "B.X", "C.X"]);
    let axis = instruments(&["A.X", "B.X", "C.X"]);
    let matrix = covariance([["1", "0", "1.8"], ["0", "4", "3.6"], ["1.8", "3.6", "9"]]);
    let scaled = covariance([
        ["4", "0", "7.2"],
        ["0", "16", "14.4"],
        ["7.2", "14.4", "36"],
    ]);
    let limits = constraints("0.9", "0.9", "0.1");
    for (matrix, volatilities, variance, numerator, direction) in [
        (
            &matrix,
            ["1", "2", "3"],
            "0.72",
            "1.2",
            ["0", "0", "-0.432"],
        ),
        (
            &scaled,
            ["2", "4", "6"],
            "2.88",
            "2.4",
            ["0", "0", "-3.456"],
        ),
    ] {
        let result =
            maximum_diversification(&rows, Selection::All, &axis, matrix, &limits).unwrap();
        assert_allocation(
            &result,
            &[("A.X", "0.6"), ("B.X", "0.3")],
            &limits,
            "1e-8",
            "0.1",
        );
        assert_true_ratio(&result, &axis, matrix, std::f64::consts::SQRT_2);
        // 解析点的 d_A = d_B = 0 > d_C，任何可行方向都不能增配 C 改善目标。
        assert_exact_support(
            ["0.6", "0.3", "0"].map(decimal),
            volatilities,
            matrix,
            variance,
            numerator,
            direction,
        );

        let mut reversed_rows = rows.clone();
        reversed_rows.reverse();
        let mut reversed_axis = axis.clone();
        reversed_axis.reverse();
        let reversed_matrix: Vec<Vec<_>> = matrix
            .iter()
            .rev()
            .map(|row| row.iter().rev().cloned().collect())
            .collect();
        assert_eq!(
            maximum_diversification(
                &reversed_rows,
                Selection::All,
                &reversed_axis,
                &reversed_matrix,
                &limits,
            ),
            Ok(result)
        );
    }
}

#[test]
fn top_k_projects_covariance_for_the_highest_scoring_assets() {
    let mut rows = candidates(&["A.X", "C.X", "B.X"]);
    for (row, score) in rows.iter_mut().zip(["0.1", "0.9", "0.8"]) {
        row.score = Some(decimal(score));
    }
    let axis = instruments(&["C.X", "A.X", "B.X"]);
    let matrix = covariance([["9", "1.8", "3.6"], ["1.8", "1", "0"], ["3.6", "0", "4"]]);
    let limits = constraints("0.9", "0.9", "0.1");
    let result =
        maximum_diversification(&rows, Selection::TopK(2), &axis, &matrix, &limits).unwrap();
    // B/C 的相关系数为 0.6，最优组合等分波动率敞口，故 2w_B = 3w_C。
    assert_allocation(
        &result,
        &[("B.X", "0.54"), ("C.X", "0.36")],
        &limits,
        "1e-8",
        "0.1",
    );
    assert_true_ratio(&result, &axis, &matrix, 1.25_f64.sqrt());
}

#[test]
fn non_square_variances_match_the_true_diversification_ratio() {
    let rows = candidates(&["A.X", "B.X"]);
    let axis = instruments(&["A.X", "B.X"]);
    let matrix = covariance([["2", "0"], ["0", "3"]]);
    let limits = constraints("0.9", "1", "0.1");
    let result = maximum_diversification(&rows, Selection::All, &axis, &matrix, &limits).unwrap();
    assert_allocation(
        &result,
        &[("A.X", "0.495459231495"), ("B.X", "0.404540768505")],
        &limits,
        "1e-8",
        "0.1",
    );
    assert_true_ratio(&result, &axis, &matrix, std::f64::consts::SQRT_2);
}

#[test]
fn two_weight_quanta_cannot_certify_the_published_ratio() {
    let rows = candidates(&["A.X", "B.X"]);
    let axis = instruments(&["A.X", "B.X"]);
    let matrix = covariance([["1", "0"], ["0", "4"]]);
    // 两个最小单位的网格比率为 1、3/√5、1，与连续最优 √2 至少相差 0.06。
    assert!(matches!(
        maximum_diversification(
            &rows,
            Selection::All,
            &axis,
            &matrix,
            &constraints("2e-12", "1", "0"),
        ),
        Err(PortfolioError::Numeric(_))
    ));
}

#[test]
fn a_single_asset_gets_the_budget_and_one_quantum_uses_the_canonical_id() {
    let rows = candidates(&["A.X"]);
    let axis = instruments(&["A.X"]);
    let matrix = covariance([["2"]]);
    let limits = constraints("0.9", "0.9", "0.1");
    let result = maximum_diversification(&rows, Selection::All, &axis, &matrix, &limits).unwrap();
    assert_allocation(&result, &[("A.X", "0.9")], &limits, "0", "0.1");
    assert_true_ratio(&result, &axis, &matrix, 1.0);

    let rows = candidates(&["B.X", "A.X"]);
    let axis = instruments(&["B.X", "A.X"]);
    let limits = constraints("1e-12", "1", "0.999999999999");
    // 单资产真实比率均为 1，交换完全平方与非完全平方的方差，裁决应相同。
    for matrix in [
        covariance([["4", "0"], ["0", "2"]]),
        covariance([["2", "0"], ["0", "4"]]),
    ] {
        let result =
            maximum_diversification(&rows, Selection::All, &axis, &matrix, &limits).unwrap();
        assert_allocation(&result, &[("A.X", "1e-12")], &limits, "0", "0.999999999999");
    }
}

#[test]
fn invalid_covariance_and_duplicate_candidates_are_rejected() {
    let rows = candidates(&["A.X", "B.X"]);
    let duplicates = candidates(&["A.X", "A.X"]);
    let axis = instruments(&["A.X", "B.X"]);
    let duplicate_axis = instruments(&["A.X", "A.X"]);
    let matrix = covariance([["1", "0"], ["0", "4"]]);
    let limits = constraints("0.9", "1", "0.1");
    for (rows, axis, matrix) in [
        (&duplicates[..], &axis[..], matrix.clone()),
        (&rows[..], &duplicate_axis[..], matrix),
        (&rows[..], &axis[..1], covariance([["1"]])),
        (&rows[..], &axis[..], covariance([["1", "0"]])),
        (
            &rows[..],
            &axis[..],
            covariance([["1", "0.1"], ["0.2", "4"]]),
        ),
        (&rows[..], &axis[..], covariance([["1", "2"], ["2", "4"]])),
        (&rows[..], &axis[..], covariance([["1", "3"], ["3", "4"]])),
        (
            &rows[..],
            &axis[..],
            covariance([["1", "0"], ["0", "1e-25"]]),
        ),
        (
            &rows[..],
            &axis[..],
            covariance([["1", "0"], ["0", "1e28"]]),
        ),
    ] {
        let result = maximum_diversification(rows, Selection::All, axis, &matrix, &limits);
        assert!(
            matches!(result, Err(PortfolioError::InvalidInput(_))),
            "{result:?}"
        );
    }

    // 正定矩阵的第二个归一化枢轴为 1−(1−1e−13)²，低于 1e−12。
    let near_singular = covariance([["1", "0.9999999999999"], ["0.9999999999999", "1"]]);
    assert!(matches!(
        maximum_diversification(&rows, Selection::All, &axis, &near_singular, &limits),
        Err(PortfolioError::Numeric(_))
    ));
}

#[test]
fn capacity_cash_and_holding_aware_selection_use_existing_error_classes() {
    let rows = candidates(&["A.X", "B.X"]);
    let axis = instruments(&["A.X", "B.X"]);
    let matrix = covariance([["1", "0"], ["0", "4"]]);
    for limits in [
        constraints("0.900000000001", "0.45", "0"),
        constraints("0.9", "1", "0.100000000001"),
    ] {
        assert!(matches!(
            maximum_diversification(&rows, Selection::All, &axis, &matrix, &limits),
            Err(PortfolioError::Infeasible(_))
        ));
    }

    let limits = constraints("0.9", "1", "0.1");
    for selection in [
        Selection::TopKDropout {
            k: 1,
            max_replacements: 1,
            holdings: &axis[..1],
        },
        Selection::RankBuffer {
            k: 1,
            exit_rank: 2,
            holdings: &axis[..1],
        },
    ] {
        assert!(matches!(
            maximum_diversification(&rows, selection, &axis, &matrix, &limits),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
}
