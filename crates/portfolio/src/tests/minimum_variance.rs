use crate::{
    Allocation, Candidate, Constraints, OptimizationObjective, PortfolioError, Selection, optimize,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply},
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

fn constraints(invested: &str, max_weight: &str, min_cash: &str) -> Constraints {
    Constraints {
        invested_weight: decimal(invested),
        max_weight: decimal(max_weight),
        min_cash_weight: decimal(min_cash),
    }
}

fn minimum_variance(
    candidates: &[Candidate],
    selection: Selection<'_>,
    axis: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
    limits: &Constraints,
) -> Result<Allocation, PortfolioError> {
    optimize(
        candidates,
        selection,
        OptimizationObjective::MinimumVariance {
            instruments: axis,
            covariance,
        },
        limits,
    )
}

fn assert_allocation(result: &Allocation, weights: &[(&str, &str)], cash: &str) {
    let expected: Vec<_> = weights
        .iter()
        .map(|(instrument, weight)| (instrument.parse().unwrap(), decimal(weight)))
        .collect();
    assert_eq!(result.weights, expected);
    assert_eq!(result.cash_weight, decimal(cash));
}

#[test]
fn diagonal_variances_give_the_analytic_budget_and_cap_solutions() {
    let axis = instruments(&["A.X", "B.X"]);
    let rows = candidates(&["B.X", "A.X"]);
    // 对角协方差的自由解按方差倒数配权。A 受上限约束时，B 承担剩余金额。
    for matrix in [
        covariance([["1", "0"], ["0", "4"]]),
        covariance([["0.01", "0"], ["0", "0.04"]]),
    ] {
        for (invested, cap, left, right, cash) in [
            ("1", "1", "0.8", "0.2", "0"),
            ("1", "0.7", "0.7", "0.3", "0"),
            ("0.8", "1", "0.64", "0.16", "0.2"),
        ] {
            let result = minimum_variance(
                &rows,
                Selection::All,
                &axis,
                &matrix,
                &constraints(invested, cap, cash),
            )
            .unwrap();
            assert_allocation(&result, &[("A.X", left), ("B.X", right)], cash);
        }
    }
}

#[test]
fn an_optimum_can_touch_both_bounds() {
    let axis = instruments(&["A.X", "B.X", "C.X"]);
    let rows = candidates(&["A.X", "B.X", "C.X"]);
    let matrix = covariance([["1", "1.5", "0"], ["1.5", "4", "0"], ["0", "0", "2"]]);
    let result = minimum_variance(
        &rows,
        Selection::All,
        &axis,
        &matrix,
        &constraints("1", "0.6", "0"),
    )
    .unwrap();
    // 在 (0.6,0,0.4)，Σw 为 (0.6,0.9,0.8)。
    // 在预算内增配只能从 C 向 B，或从 A 向 B/C，均不能降低方差。
    assert_allocation(&result, &[("A.X", "0.6"), ("C.X", "0.4")], "0");
}

#[test]
fn minimum_variance_can_release_a_previously_active_upper_bound() {
    let axis = instruments(&["A.X", "B.X", "C.X"]);
    let rows = candidates(&["A.X", "B.X", "C.X"]);
    // 顺序主子式为 13、94、244。无箱约束的预算解为 (7/8,11/16,−9/16)。
    let matrix = covariance([["13", "6", "14"], ["6", "10", "8"], ["14", "8", "18"]]);
    let result = minimum_variance(
        &rows,
        Selection::All,
        &axis,
        &matrix,
        &constraints("1", "0.6", "0"),
    )
    .unwrap();
    // A 先触上限，C 触零后初始点 (0.6,0.4,0) 仍可通过从 A 转配 B 降低方差。
    // 在 C=0 的面内，解析解 (4/11,7/11,0) 超出 B 上限，故 B 固定在 0.6。
    // 最终 Σw=(8.8,8.4,10.4)，所有预算内的可行转配均无法降低方差。
    assert_allocation(&result, &[("A.X", "0.4"), ("B.X", "0.6")], "0");
}

#[test]
fn top_k_projects_the_covariance_by_instrument_and_omits_a_zero_weight() {
    let mut rows = candidates(&["B.X", "D.X", "C.X", "A.X"]);
    rows[0].score = Some(decimal("0.9"));
    rows[2].score = Some(decimal("-0.1"));
    rows[3].score = Some(decimal("0.9"));
    let limits = constraints("0.8", "1", "0.2");
    let axis = instruments(&["C.X", "B.X", "A.X", "X.X"]);
    let matrix = covariance([
        ["0.1", "0", "0", "0"],
        ["0", "4", "1.5", "0"],
        ["0", "1.5", "1", "0"],
        ["0", "0", "0", "0.01"],
    ]);
    let result = minimum_variance(&rows, Selection::TopK(2), &axis, &matrix, &limits).unwrap();
    // A/B 入选后，以 w_B 替换 w_A=B−w_B，方差在 w_B=0 处即严格递增。
    assert_allocation(&result, &[("A.X", "0.8")], "0.2");

    rows.reverse();
    let axis = instruments(&["A.X", "B.X"]);
    let matrix = covariance([["1", "1.5"], ["1.5", "4"]]);
    assert_eq!(
        minimum_variance(&rows, Selection::TopK(2), &axis, &matrix, &limits),
        Ok(result)
    );
}

#[test]
fn fixed_budget_checks_capacity_and_cash_at_the_last_quantum() {
    let axis = instruments(&["A.X", "B.X", "C.X"]);
    let rows = candidates(&["A.X", "B.X", "C.X"]);
    let matrix = covariance([["1", "0", "0"], ["0", "4", "0"], ["0", "0", "9"]]);
    let result = minimum_variance(
        &rows,
        Selection::All,
        &axis,
        &matrix,
        &constraints("0.9", "0.3", "0.1"),
    )
    .unwrap();
    assert_allocation(
        &result,
        &[("A.X", "0.3"), ("B.X", "0.3"), ("C.X", "0.3")],
        "0.1",
    );
    for limits in [
        constraints("0.9", "0.299999999999", "0.1"),
        constraints("0.9", "0.3", "0.100000000001"),
    ] {
        assert!(matches!(
            minimum_variance(&rows, Selection::All, &axis, &matrix, &limits),
            Err(PortfolioError::Infeasible(_))
        ));
    }
}

#[test]
fn one_quantum_uses_the_best_grid_asset_with_a_canonical_tie_break() {
    let axis = instruments(&["B.X", "A.X"]);
    let rows = candidates(&["B.X", "A.X"]);
    let limits = constraints("1e-12", "1", "0.999999999999");
    for (matrix, expected) in [
        (covariance([["4", "0"], ["0", "1"]]), "A.X"),
        (covariance([["1", "0"], ["0", "4"]]), "B.X"),
        (covariance([["1", "0"], ["0", "1"]]), "A.X"),
    ] {
        let result = minimum_variance(&rows, Selection::All, &axis, &matrix, &limits).unwrap();
        assert_allocation(&result, &[(expected, "1e-12")], "0.999999999999");
    }
}

#[test]
fn a_two_quantum_published_result_must_pass_the_continuous_objective_bound() {
    let axis = instruments(&["A.X", "B.X"]);
    let rows = candidates(&["B.X", "A.X"]);
    let matrix = covariance([["1", "0"], ["0", "4"]]);
    // 以最小单位为坐标，三个网格解的方差分别是 4、5、16。
    // 连续解 (1.6,0.4) 的方差是 3.2，所有网格解均超出发布误差。
    assert!(matches!(
        minimum_variance(
            &rows,
            Selection::All,
            &axis,
            &matrix,
            &constraints("2e-12", "1", "0")
        ),
        Err(PortfolioError::Numeric(_))
    ));
}

#[test]
fn a_small_eigenvalue_does_not_prevent_the_equal_weight_solution() {
    let axis = instruments(&["A.X", "B.X", "C.X"]);
    let rows = candidates(&["C.X", "B.X", "A.X"]);
    let matrix = covariance([
        ["1.00001", "1", "1"],
        ["1", "2.00001", "0"],
        ["1", "0", "2.00001"],
    ]);
    let result = minimum_variance(
        &rows,
        Selection::All,
        &axis,
        &matrix,
        &constraints("1", "1", "0"),
    )
    .unwrap();
    // 组合方差为 1+(w_B−w_C)²+1e−5·Σw_i²，在三等权处最小。
    assert_allocation(
        &result,
        &[
            ("A.X", "0.333333333334"),
            ("B.X", "0.333333333333"),
            ("C.X", "0.333333333333"),
        ],
        "0",
    );
}

#[test]
fn an_extreme_unused_variance_does_not_mask_the_objective_gap() {
    let axis = instruments(&["A.X", "B.X", "C.X"]);
    let rows = candidates(&["A.X", "B.X", "C.X"]);
    let matrix = covariance([["1", "0", "0"], ["0", "4", "0"], ["0", "0", "1e20"]]);
    let result = minimum_variance(
        &rows,
        Selection::All,
        &axis,
        &matrix,
        &constraints("1", "1", "0"),
    )
    .unwrap();
    assert_allocation(&result, &[("A.X", "0.8"), ("B.X", "0.2")], "0");
    let variance = result
        .weights
        .iter()
        .zip([decimal("1"), decimal("4")])
        .fold(decimal("0"), |sum, ((_, weight), asset_variance)| {
            let square = only_multiply(weight, weight).unwrap();
            only_add(&sum, &only_multiply(&square, &asset_variance).unwrap()).unwrap()
        });
    assert_eq!(variance, decimal("0.8"));
}

#[test]
fn invalid_covariance_is_rejected_before_allocation() {
    let axis = instruments(&["A.X", "B.X"]);
    let duplicates = instruments(&["A.X", "A.X"]);
    let rows = candidates(&["A.X", "B.X"]);
    let matrix = covariance([["1", "0"], ["0", "1"]]);
    let limits = constraints("1", "1", "0");
    for (axis, matrix) in [
        (&duplicates[..], matrix.clone()),
        (&axis[..1], covariance([["1"]])),
        (&axis[..], covariance([["1", "0"]])),
        (&axis[..], covariance([["1", "0.1"], ["0.2", "1"]])),
        (&axis[..], covariance([["1", "0"], ["0", "1e-25"]])),
        (&axis[..], covariance([["1", "0"], ["0", "1e28"]])),
        (&axis[..], covariance([["1", "1"], ["1", "1"]])),
        (&axis[..], covariance([["1", "2"], ["2", "1"]])),
    ] {
        assert!(matches!(
            minimum_variance(&rows, Selection::All, axis, &matrix, &limits),
            Err(PortfolioError::InvalidInput(_))
        ));
    }

    // 该矩阵仍为正定，第二个归一化枢轴 1−(1−1e−13)² 小于 1e−12。
    let near_singular = covariance([["1", "0.9999999999999"], ["0.9999999999999", "1"]]);
    assert!(matches!(
        minimum_variance(&rows, Selection::All, &axis, &near_singular, &limits),
        Err(PortfolioError::Numeric(_))
    ));
}

#[test]
fn invalid_or_unsupported_selection_is_rejected() {
    let axis = instruments(&["A.X", "B.X"]);
    let mut rows = candidates(&["A.X", "B.X"]);
    rows[0].score = Some(decimal("1"));
    let matrix = covariance([["1", "0"], ["0", "1"]]);
    let limits = constraints("1", "1", "0");
    for selection in [
        Selection::TopK(0),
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
            minimum_variance(&rows, selection, &axis, &matrix, &limits),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
    assert_eq!(
        minimum_variance(&rows, Selection::TopK(2), &axis, &matrix, &limits),
        Err(PortfolioError::InsufficientCandidates {
            required: 2,
            available: 1,
        })
    );
}
