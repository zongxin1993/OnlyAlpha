use super::{ContributionTargets, check_positive_definite, solve};
use crate::{
    Allocation, Candidate, Constraints, PortfolioError, RiskWeighting, Selection,
    construct_risk_weighted,
};
use onlyalpha_domain::{
    errors::OnlyDomainError,
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_subtract},
};

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn instruments(names: &[&str]) -> Vec<OnlyInstrumentId> {
    names.iter().map(|name| name.parse().unwrap()).collect()
}

fn candidates(instruments: &[OnlyInstrumentId]) -> Vec<Candidate> {
    instruments
        .iter()
        .cloned()
        .map(|instrument| Candidate {
            instrument,
            score: None,
        })
        .collect()
}

fn covariance<const C: usize, const R: usize>(rows: [[&str; C]; R]) -> Vec<Vec<OnlyDecimal>> {
    rows.map(|row| row.map(decimal).to_vec()).to_vec()
}

fn constraints(invested: &str, max_weight: &str, min_cash: &str) -> Constraints {
    Constraints {
        invested_weight: decimal(invested),
        max_weight: decimal(max_weight),
        min_cash_weight: decimal(min_cash),
    }
}

fn risk_parity(
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    construct_risk_weighted(
        &candidates(instruments),
        Selection::All,
        RiskWeighting::RiskParity {
            instruments,
            covariance,
        },
        constraints,
    )
}

fn custom_risk_budget(
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
    budgets: &[(OnlyInstrumentId, OnlyDecimal)],
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    construct_risk_weighted(
        &candidates(instruments),
        Selection::All,
        RiskWeighting::CustomRiskBudget {
            instruments,
            covariance,
            budgets,
        },
        constraints,
    )
}

fn risk_budgets(budgets: &[(&str, &str)]) -> Vec<(OnlyInstrumentId, OnlyDecimal)> {
    budgets
        .iter()
        .map(|(id, value)| (id.parse().unwrap(), decimal(value)))
        .collect()
}

fn assert_budget(allocation: &Allocation, invested: &str, cash: &str) {
    let total = allocation
        .weights
        .iter()
        .fold(decimal("0"), |sum, (_, weight)| {
            assert!(weight > &decimal("0"));
            assert!(weight.fractional_precision() <= 12);
            only_add(&sum, weight).unwrap()
        });
    assert_eq!(total, decimal(invested));
    assert_eq!(allocation.cash_weight, decimal(cash));
}

fn as_f64(value: &OnlyDecimal) -> f64 {
    value.to_string().parse().unwrap()
}

fn assert_equal_risk_contributions(
    allocation: &Allocation,
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
) -> f64 {
    let shares = vec![1.0 / instruments.len() as f64; instruments.len()];
    assert_risk_contributions(allocation, instruments, covariance, &shares)
}

fn assert_risk_contributions(
    allocation: &Allocation,
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
    expected_shares: &[f64],
) -> f64 {
    // Use the fixture's input axis and ordinary dot products independently of
    // the solver's ordering, coordinates and exact cross-product check.
    let weights: Vec<_> = instruments
        .iter()
        .map(|instrument| {
            let (_, weight) = allocation
                .weights
                .iter()
                .find(|(id, _)| id == instrument)
                .unwrap();
            as_f64(weight)
        })
        .collect();
    let contributions: Vec<_> = weights
        .iter()
        .zip(covariance)
        .map(|(weight, row)| {
            weight
                * row
                    .iter()
                    .zip(&weights)
                    .map(|(sigma, other)| as_f64(sigma) * other)
                    .sum::<f64>()
        })
        .collect();
    let variance: f64 = contributions.iter().sum();
    assert!(variance > 0.0);
    assert_eq!(contributions.len(), expected_shares.len());
    for ((instrument, contribution), expected_share) in
        instruments.iter().zip(contributions).zip(expected_shares)
    {
        let actual_share = contribution / variance;
        assert!(
            (actual_share - expected_share).abs() <= 1e-8,
            "{instrument} has risk share {actual_share}, expected {expected_share}"
        );
    }
    variance
}

const CORRELATED: [[&str; 3]; 3] = [
    [".0044", ".0012", "-.0012"],
    [".0012", ".0063", ".0054"],
    ["-.0012", ".0054", ".0360"],
];

#[test]
fn diagonal_covariance_allocates_in_inverse_standard_deviation_proportions() {
    let instruments = instruments(&["A.X", "B.X", "C.X"]);
    let limits = constraints(".875", ".5", ".125");
    // Commonly scaling all covariance entries preserves the 4:2:1 solution.
    for variances in [[".01", ".04", ".16"], ["1e-16", "4e-16", "16e-16"]] {
        let covariance = covariance([
            [variances[0], "0", "0"],
            ["0", variances[1], "0"],
            ["0", "0", variances[2]],
        ]);
        let allocation = risk_parity(&instruments, &covariance, &limits).unwrap();
        assert_eq!(
            allocation.weights,
            instruments
                .iter()
                .cloned()
                .zip([".5", ".25", ".125"].map(decimal))
                .collect::<Vec<_>>()
        );
        assert_budget(&allocation, ".875", ".125");
        assert_equal_risk_contributions(&allocation, &instruments, &covariance);
    }

    let covariance = covariance([[".01", "0", "0"], ["0", ".04", "0"], ["0", "0", ".16"]]);
    for limits in [
        constraints(".875", ".499999999999", ".125"),
        constraints(".875", ".5", ".125000000001"),
    ] {
        assert!(matches!(
            risk_parity(&instruments, &covariance, &limits),
            Err(PortfolioError::Infeasible(_))
        ));
    }
}

#[test]
fn risk_parity_applies_the_cap_to_published_weights() {
    let instruments = instruments(&["A.X", "B.X"]);
    let covariance = covariance([["1", "0"], ["0", "1.00000000000001"]]);
    // A's continuous weight is above .5 but rounds to .5 at the target quantum.
    let allocation = risk_parity(&instruments, &covariance, &constraints("1", ".5", "0")).unwrap();
    assert_eq!(allocation.weights[0].1, decimal(".5"));
    assert_eq!(allocation.weights[1].1, decimal(".5"));
    assert_budget(&allocation, "1", "0");
}

#[test]
fn one_asset_requires_a_positive_in_range_variance() {
    let instruments = instruments(&["A.X"]);
    let constraints = constraints(".8", ".8", ".2");
    for variance in ["1e27", "1e-24"] {
        let covariance = covariance([[variance]]);
        let allocation = risk_parity(&instruments, &covariance, &constraints).unwrap();
        assert_eq!(
            allocation.weights,
            [(instruments[0].clone(), decimal(".8"))]
        );
        assert_budget(&allocation, ".8", ".2");
        assert_equal_risk_contributions(&allocation, &instruments, &covariance);
    }
    for variance in ["0", "-1", "1e28", "1e-25"] {
        assert!(matches!(
            risk_parity(&instruments, &covariance([[variance]]), &constraints),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
}

#[test]
fn correlated_risk_parity_matches_the_analytic_solution_and_is_order_independent() {
    let instruments = instruments(&["A.X", "B.X", "C.X"]);
    let covariance = covariance(CORRELATED);
    let limits = constraints(".6", "1", ".4");
    let allocation = risk_parity(&instruments, &covariance, &limits).unwrap();
    // Σ times (1/2, 1/3, 1/6) is (0.0024, 0.0036, 0.0072).
    assert_eq!(allocation.weights.len(), instruments.len());
    for ((id, weight), (instrument, expected)) in allocation
        .weights
        .iter()
        .zip(instruments.iter().zip([0.3, 0.2, 0.1]))
    {
        assert_eq!(id, instrument);
        assert!((as_f64(weight) - expected).abs() <= 1e-10);
    }
    assert_budget(&allocation, ".6", ".4");
    let variance = assert_equal_risk_contributions(&allocation, &instruments, &covariance);
    assert!((variance.sqrt() - 0.6 * 0.06).abs() <= 1e-10);

    let inverse_volatilities: Vec<_> = covariance
        .iter()
        .enumerate()
        .map(|(i, row)| as_f64(&row[i]).sqrt().recip())
        .collect();
    let inverse_volatility_weight =
        0.6 * inverse_volatilities[0] / inverse_volatilities.iter().sum::<f64>();
    assert!((as_f64(&allocation.weights[0].1) - inverse_volatility_weight).abs() > 0.02);

    let order = [2, 0, 1];
    let permuted_axis = order.map(|i| instruments[i].clone());
    let permuted_covariance = order.map(|i| order.map(|j| covariance[i][j].clone()).to_vec());
    let mut reversed_candidates = candidates(&instruments);
    reversed_candidates.reverse();
    assert_eq!(
        construct_risk_weighted(
            &reversed_candidates,
            Selection::All,
            RiskWeighting::RiskParity {
                instruments: &permuted_axis,
                covariance: &permuted_covariance,
            },
            &limits,
        ),
        Ok(allocation.clone())
    );
    assert_eq!(
        risk_parity(&instruments, &covariance, &limits),
        Ok(allocation)
    );
}

#[test]
fn top_k_uses_the_covariance_of_exactly_the_ranked_members() {
    let instruments = instruments(&["B.X", "C.X", "A.X", "D.X"]);
    let mut candidates = candidates(&instruments);
    for (candidate, score) in candidates.iter_mut().zip(["9", "10", "9"]) {
        candidate.score = Some(decimal(score));
    }
    let limits = constraints(".9", "1", "0");
    let calculate = |axis: &[OnlyInstrumentId], matrix: &[Vec<OnlyDecimal>]| {
        construct_risk_weighted(
            &candidates,
            Selection::TopK(2),
            RiskWeighting::RiskParity {
                instruments: axis,
                covariance: matrix,
            },
            &limits,
        )
    };
    let allocation = calculate(
        &instruments[..3],
        &covariance([["-1", "0", "0"], ["0", "4", "0"], ["0", "0", "1"]]),
    )
    .unwrap();
    assert_eq!(
        allocation.weights,
        [
            (instruments[2].clone(), decimal(".6")),
            (instruments[1].clone(), decimal(".3"))
        ]
    );
    assert_budget(&allocation, ".9", ".1");
    assert!(matches!(
        calculate(&instruments[..2], &covariance([["1", "0"], ["0", "4"]])),
        Err(PortfolioError::InvalidInput(_))
    ));
    // Symmetry also covers the covariance involving excluded B.
    assert!(matches!(
        calculate(
            &instruments[..3],
            &covariance([["1", "0.1", "0"], ["0", "4", "0"], ["0", "0", "1"]]),
        ),
        Err(PortfolioError::InvalidInput(_))
    ));
}

#[test]
fn risk_parity_matches_the_pyrb_eight_asset_reference() {
    // jcrichard/pyrb notebook ConstrainedRiskBudgeting, lines 27–52, MIT.
    // https://github.com/jcrichard/pyrb/blob/250054efe02ce48cd1ae1ef72f8d808951af5a53/notebooks/ConstrainedRiskBudgeting.ipynb#L27-L52
    let volatility_hundredths = [5, 5, 7, 10, 15, 15, 15, 18];
    let correlation_hundredths = [
        [100, 80, 60, -20, -10, -20, -20, -20],
        [80, 100, 40, -20, -20, -10, -20, -20],
        [60, 40, 100, 50, 30, 20, 20, 30],
        [-20, -20, 50, 100, 60, 60, 50, 60],
        [-10, -20, 30, 60, 100, 90, 70, 70],
        [-20, -10, 20, 60, 90, 100, 60, 70],
        [-20, -20, 20, 50, 70, 60, 100, 70],
        [-20, -20, 30, 60, 70, 70, 70, 100],
    ];
    let covariance: Vec<Vec<_>> = correlation_hundredths
        .iter()
        .enumerate()
        .map(|(i, row)| {
            row.iter()
                .enumerate()
                .map(|(j, correlation)| {
                    let coefficient =
                        volatility_hundredths[i] * correlation * volatility_hundredths[j];
                    decimal(&format!("{coefficient}e-6"))
                })
                .collect()
        })
        .collect();
    let expected = [
        0.268306, 0.286769, 0.114095, 0.097985, 0.056135, 0.059029, 0.06656, 0.051121,
    ];
    let instruments = instruments(&["A.X", "B.X", "C.X", "D.X", "E.X", "F.X", "G.X", "H.X"]);
    let allocation = risk_parity(&instruments, &covariance, &constraints("1", "1", "0")).unwrap();
    assert_eq!(allocation.weights.len(), expected.len());
    for ((id, weight), (instrument, expected)) in allocation
        .weights
        .iter()
        .zip(instruments.iter().zip(expected))
    {
        assert_eq!(id, instrument);
        assert!(
            (as_f64(weight) - expected).abs() < 1e-4,
            "{id} weight {weight}, expected {expected}"
        );
    }
    assert_budget(&allocation, "1", "0");
    assert_equal_risk_contributions(&allocation, &instruments, &covariance);
}

#[test]
fn invalid_covariance_shape_axis_and_definiteness_are_rejected() {
    let axis = instruments(&["A.X", "B.X"]);
    let duplicate = instruments(&["A.X", "A.X"]);
    let identity = covariance([["1", "0"], ["0", "1"]]);
    let limits = constraints("1", "1", "0");
    let selected = candidates(&axis[..1]);
    let calculate_for_a = |instruments: &[OnlyInstrumentId], covariance: &[Vec<OnlyDecimal>]| {
        construct_risk_weighted(
            &selected,
            Selection::All,
            RiskWeighting::RiskParity {
                instruments,
                covariance,
            },
            &limits,
        )
    };
    assert!(matches!(
        calculate_for_a(&duplicate, &identity),
        Err(PortfolioError::InvalidInput(_))
    ));
    let cases = [
        covariance([["1", "0"]]),
        vec![vec![decimal("1"), decimal("0")], vec![decimal("0")]],
        covariance([["1", ".3"], [".2", "1"]]),
        covariance([["1", "1"], ["1", "1"]]),
    ];
    for covariance in cases {
        assert!(matches!(
            risk_parity(&axis, &covariance, &limits),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
    let three = instruments(&["A.X", "B.X", "C.X"]);
    let indefinite = covariance([["1", ".9", ".9"], [".9", "1", "-.9"], [".9", "-.9", "1"]]);
    assert!(matches!(
        risk_parity(&three, &indefinite, &limits),
        Err(PortfolioError::InvalidInput(_))
    ));

    let oversized_axis: Vec<OnlyInstrumentId> = std::iter::once(axis[0].clone())
        .chain((1..129).map(|i| format!("X{i}.X").parse::<OnlyInstrumentId>().unwrap()))
        .collect();
    let mut oversized_covariance = vec![vec![decimal("0"); 129]; 129];
    for (i, row) in oversized_covariance.iter_mut().enumerate() {
        row[i] = decimal("1");
    }
    assert!(matches!(
        calculate_for_a(&oversized_axis, &oversized_covariance),
        Err(PortfolioError::InvalidInput(_))
    ));
}

#[test]
fn positive_definite_gate_distinguishes_exact_pivot_boundaries() {
    let t = ".999999999999";
    // With q=1e-12 and t=1−q, the second pivot is 1−t²/(t+δ).
    let above = covariance([["1", t], [t, ".999999999999000000000001"]]);
    assert_eq!(check_positive_definite(&above), Ok(()));
    for diagonal in [t, ".999999999998999999999999"] {
        assert!(matches!(
            check_positive_definite(&covariance([["1", t], [t, diagonal]])),
            Err(PortfolioError::Numeric(_))
        ));
    }
    let indefinite = covariance([["1", t, "0"], [t, t, "1e-5"], ["0", "1e-5", "1"]]);
    assert!(matches!(
        check_positive_definite(&indefinite),
        Err(PortfolioError::InvalidInput(_))
    ));
}

#[test]
fn iteration_and_quantization_failures_do_not_publish_partial_targets() {
    assert!(matches!(
        solve(
            &covariance(CORRELATED),
            &ContributionTargets::equal(3).unwrap(),
            1,
        ),
        Err(PortfolioError::Numeric(OnlyDomainError::Validation(reason)))
            if reason == "risk parity did not converge within the iteration budget"
    ));
    let instruments = instruments(&["A.X", "B.X"]);
    let uneven = covariance([[".0001", "0"], ["0", "1"]]);
    assert!(matches!(
        risk_parity(&instruments, &uneven, &constraints("2e-12", "1", "0")),
        Err(PortfolioError::Infeasible(_))
    ));
    let equal = covariance([["1", "0"], ["0", "1"]]);
    // Three units become (2,1); their risk shares are then (0.8,0.2).
    assert!(matches!(
        risk_parity(&instruments, &equal, &constraints("3e-12", "1", "0")),
        Err(PortfolioError::Numeric(_))
    ));
}

#[test]
fn published_risk_share_tolerance_checks_values_before_rounding() {
    let instruments = instruments(&["A.X", "B.X"]);
    let limits = constraints("2e-12", "1", "0");
    let at_tolerance = covariance([["50000001", "0"], ["0", "49999999"]]);
    let allocation = risk_parity(&instruments, &at_tolerance, &limits).unwrap();
    assert_eq!(
        allocation.weights,
        [
            (instruments[0].clone(), decimal("1e-12")),
            (instruments[1].clone(), decimal("1e-12"))
        ]
    );
    assert_budget(&allocation, "2e-12", ".999999999998");

    // Two identical weight units imply p_A−0.5=(a−b)/(2(a+b)).
    // Here this equals 1e-8 + 1/(1e8*s), even though a rounded share is .50000001.
    let d = 20_000_000_000_000_000_001_i128;
    let s = 50_000_000 * d - 1;
    let a = ((s + d) / 2).to_string();
    let b = ((s - d) / 2).to_string();
    let above_tolerance = covariance([[&a, "0"], ["0", &b]]);
    assert!(matches!(
        risk_parity(&instruments, &above_tolerance, &limits),
        Err(PortfolioError::Numeric(OnlyDomainError::Validation(reason)))
            if reason == "quantized weights do not meet the equal risk budget"
    ));
}

#[test]
fn custom_risk_budget_matches_diagonal_solution_at_different_investment_levels() {
    let axis = instruments(&["A.X", "B.X"]);
    let matrix = covariance([["1", "0"], ["0", "4"]]);
    let budgets = risk_budgets(&[("B.X", ".2"), ("A.X", ".8")]);
    for (invested, expected_cash, expected_a, expected_b) in
        [("1", "0", ".8", ".2"), (".5", ".5", ".4", ".1")]
    {
        let allocation = custom_risk_budget(
            &axis,
            &matrix,
            &budgets,
            &constraints(invested, expected_a, expected_cash),
        )
        .unwrap();
        // 对角协方差下，权重与 sqrt(b_i / Σ_ii) 成比例。
        assert_eq!(
            allocation.weights,
            [
                (axis[0].clone(), decimal(expected_a)),
                (axis[1].clone(), decimal(expected_b)),
            ]
        );
        assert_budget(&allocation, invested, expected_cash);
        assert_risk_contributions(&allocation, &axis, &matrix, &[0.8, 0.2]);
    }
}

#[test]
fn custom_risk_budget_binds_by_instrument_across_covariance_axis_permutations() {
    let axis = instruments(&["A.X", "B.X"]);
    let matrix = covariance([["1", ".5"], [".5", "4"]]);
    let budgets = risk_budgets(&[("A.X", ".65625"), ("B.X", ".34375")]);
    let limits = constraints("1", "1", "0");
    let allocation = custom_risk_budget(&axis, &matrix, &budgets, &limits).unwrap();
    // w=(0.75,0.25) 时，Σw=(0.875,1.375)，两个贡献合计为 1。
    assert_budget(&allocation, "1", "0");
    assert_eq!(allocation.weights.len(), 2);
    // 迭代偏差跨过半个权重单位时，相关样本的发布权重可偏一单位。
    for ((id, weight), (instrument, expected)) in allocation
        .weights
        .iter()
        .zip(axis.iter().zip([".75", ".25"]))
    {
        assert_eq!(id, instrument);
        let delta = only_subtract(weight, &decimal(expected)).unwrap();
        assert!(delta >= decimal("-1e-12") && delta <= decimal("1e-12"));
    }
    assert_risk_contributions(&allocation, &axis, &matrix, &[0.65625, 0.34375]);
    let reversed_axis = [axis[1].clone(), axis[0].clone()];
    let reversed_matrix = covariance([["4", ".5"], [".5", "1"]]);
    assert_eq!(
        custom_risk_budget(&reversed_axis, &reversed_matrix, &budgets, &limits),
        Ok(allocation)
    );

    let equal = risk_budgets(&[("A.X", ".5"), ("B.X", ".5")]);
    assert_eq!(
        custom_risk_budget(&axis, &matrix, &equal, &limits).unwrap(),
        risk_parity(&axis, &matrix, &limits).unwrap()
    );
}

#[test]
fn custom_risk_budget_requires_exact_positive_budgets_for_the_selected_axis() {
    let axis = instruments(&["A.X", "B.X", "C.X"]);
    let matrix = covariance([["1", "0", "0"], ["0", "4", "0"], ["0", "0", "9"]]);
    let mut ranked = candidates(&axis);
    for (candidate, score) in ranked.iter_mut().zip(["3", "2", "1"]) {
        candidate.score = Some(decimal(score));
    }
    let calculate = |values: &[(&str, &str)]| {
        construct_risk_weighted(
            &ranked,
            Selection::TopK(2),
            RiskWeighting::CustomRiskBudget {
                instruments: &axis,
                covariance: &matrix,
                budgets: &risk_budgets(values),
            },
            &constraints("1", "1", "0"),
        )
    };
    let allocation = calculate(&[("A.X", ".8"), ("B.X", ".2")]).unwrap();
    assert_eq!(
        allocation.weights,
        [
            (axis[0].clone(), decimal(".8")),
            (axis[1].clone(), decimal(".2")),
        ]
    );
    for values in [
        &[("A.X", ".8"), ("A.X", ".2")][..],
        &[("A.X", "1")],
        &[("A.X", ".6"), ("B.X", ".2"), ("C.X", ".2")],
        &[("A.X", ".8"), ("C.X", ".2")],
        &[("A.X", "1"), ("B.X", "0")],
        &[("A.X", "1.1"), ("B.X", "-.1")],
        &[("A.X", ".8"), ("B.X", ".199999999999999999999999")],
        &[("A.X", ".8"), ("B.X", ".200000000000000000000001")],
        &[("A.X", ".8"), ("B.X", ".2000000000000000000000001")],
    ] {
        assert!(matches!(
            calculate(values),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
}

#[test]
fn custom_risk_budget_rejects_constraint_and_quantization_failures() {
    let axis = instruments(&["A.X", "B.X"]);
    let matrix = covariance([["1", "0"], ["0", "4"]]);
    let budgets = risk_budgets(&[("A.X", ".8"), ("B.X", ".2")]);
    for limits in [
        constraints("1", ".799999999999", "0"),
        constraints(".5", "1", ".500000000001"),
        // 两个分配单位会全部给 A，B 的目标量化为零。
        constraints("2e-12", "1", "0"),
    ] {
        assert!(matches!(
            custom_risk_budget(&axis, &matrix, &budgets, &limits),
            Err(PortfolioError::Infeasible(_))
        ));
    }
    // 三个单位仍保留两个标的，但 (2,1) 对应的风险贡献比例是 (0.5,0.5)。
    assert!(matches!(
        custom_risk_budget(&axis, &matrix, &budgets, &constraints("3e-12", "1", "0")),
        Err(PortfolioError::Numeric(_))
    ));
}
