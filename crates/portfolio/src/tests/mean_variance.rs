use super::{
    Allocation, Candidate, Constraints, OnlyDecimal, OnlyInstrumentId, OptimizationObjective,
    PortfolioError, Selection, optimize,
};

fn diagonal() -> [Vec<OnlyDecimal>; 2] {
    [
        vec!["1".parse().unwrap(), "0".parse().unwrap()],
        vec!["0".parse().unwrap(), "4".parse().unwrap()],
    ]
}

fn universe() -> ([OnlyInstrumentId; 2], [Candidate; 2]) {
    let instruments: [OnlyInstrumentId; 2] = ["A.X".parse().unwrap(), "B.X".parse().unwrap()];
    let candidates = instruments.each_ref().map(|instrument| Candidate {
        instrument: instrument.clone(),
        score: None,
    });
    (instruments, candidates)
}

fn limits(invested: &str, cap: &str, min_cash: &str) -> Constraints {
    Constraints {
        invested_weight: invested.parse().unwrap(),
        max_weight: cap.parse().unwrap(),
        min_cash_weight: min_cash.parse().unwrap(),
    }
}

fn weights(allocation: &Allocation) -> Vec<OnlyDecimal> {
    allocation
        .weights
        .iter()
        .map(|(_, weight)| weight.clone())
        .collect()
}

#[test]
fn mean_variance_matches_the_exact_stationary_solution_and_cap() {
    let (instruments, candidates) = universe();
    let covariance = diagonal();
    let returns = [
        (instruments[1].clone(), "1".parse().unwrap()),
        (instruments[0].clone(), "0".parse().unwrap()),
    ];
    for (invested, cap, expected, cash) in [
        ("1", "1", ["0.6", "0.4"], "0"),
        ("0.8", "1", ["0.44", "0.36"], "0.2"),
        ("1", "0.55", ["0.55", "0.45"], "0"),
    ] {
        // 不受上限影响时由 5·w_B = B + 1 求得主极小点，再核对合法上界。
        let allocation = optimize(
            &candidates,
            Selection::All,
            OptimizationObjective::MeanVariance {
                instruments: &instruments,
                covariance: &covariance,
                expected_returns: &returns,
                return_preference: &"1".parse().unwrap(),
            },
            &limits(invested, cap, cash),
        )
        .unwrap();
        assert_eq!(
            weights(&allocation),
            expected.map(|weight| weight.parse::<OnlyDecimal>().unwrap())
        );
        assert_eq!(allocation.cash_weight, cash.parse().unwrap());
    }
}

#[test]
fn zero_return_preference_reproduces_minimum_variance() {
    let (instruments, candidates) = universe();
    let covariance = diagonal();
    let constraints = limits("1", "1", "0");
    let returns = [
        (instruments[0].clone(), "10".parse().unwrap()),
        (instruments[1].clone(), "-10".parse().unwrap()),
    ];
    let minimum = optimize(
        &candidates,
        Selection::All,
        OptimizationObjective::MinimumVariance {
            instruments: &instruments,
            covariance: &covariance,
        },
        &constraints,
    )
    .unwrap();
    let with_returns = optimize(
        &candidates,
        Selection::All,
        OptimizationObjective::MeanVariance {
            instruments: &instruments,
            covariance: &covariance,
            expected_returns: &returns,
            return_preference: &"0".parse().unwrap(),
        },
        &constraints,
    )
    .unwrap();
    assert_eq!(with_returns, minimum);
}

#[test]
fn mean_variance_uses_signed_returns_and_allows_a_zero_weight() {
    let (instruments, candidates) = universe();
    let covariance = diagonal();
    let constraints = limits("1", "1", "0");
    // 对 w_B 的目标导数为 5·w_B−4，在首组有内部极小点。
    // 第二组的导数对整个可行域为负，最优解位于 w_B=1 的边界。
    for (rate, expected) in [
        (
            "100",
            vec![
                (instruments[0].clone(), "0.2".parse().unwrap()),
                (instruments[1].clone(), "0.8".parse().unwrap()),
            ],
        ),
        ("1000", vec![(instruments[1].clone(), "1".parse().unwrap())]),
    ] {
        let allocation = optimize(
            &candidates,
            Selection::All,
            OptimizationObjective::MeanVariance {
                instruments: &instruments,
                covariance: &covariance,
                expected_returns: &[
                    (instruments[0].clone(), "-0.01".parse().unwrap()),
                    (instruments[1].clone(), "0.02".parse().unwrap()),
                ],
                return_preference: &rate.parse().unwrap(),
            },
            &constraints,
        )
        .unwrap();
        assert_eq!(allocation.weights, expected);
    }
}

#[test]
fn mean_variance_checks_preferences_and_keys_even_when_the_linear_term_is_zero() {
    let (instruments, candidates) = universe();
    let covariance = diagonal();
    let constraints = limits("1", "1", "0");
    let a = (instruments[0].clone(), "0".parse().unwrap());
    let b = (instruments[1].clone(), "1".parse().unwrap());
    let wrong = ("C.X".parse().unwrap(), "1".parse().unwrap());
    let imprecise = (instruments[1].clone(), "1e-25".parse().unwrap());
    for (rate, returns) in [
        ("-1", vec![a.clone(), b.clone()]),
        ("1e-25", vec![a.clone(), b.clone()]),
        ("0", vec![a.clone()]),
        ("0", vec![a.clone(), a.clone()]),
        ("0", vec![a.clone(), wrong.clone()]),
        ("0", vec![a.clone(), imprecise]),
        ("0", vec![a, b, wrong]),
    ] {
        let result = optimize(
            &candidates,
            Selection::All,
            OptimizationObjective::MeanVariance {
                instruments: &instruments,
                covariance: &covariance,
                expected_returns: &returns,
                return_preference: &rate.parse().unwrap(),
            },
            &constraints,
        );
        assert!(matches!(result, Err(PortfolioError::InvalidInput(_))));
    }
}
