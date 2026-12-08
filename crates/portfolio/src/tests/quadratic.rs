use super::*;
use crate::Constraints;

fn d(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn problem<const N: usize>(matrix: [[&str; N]; N], cap: &str) -> QuadraticProblem {
    let covariance: Vec<Vec<_>> = matrix
        .iter()
        .map(|row| row.iter().map(|value| d(value)).collect())
        .collect();
    let budget = Budget::new(&Constraints {
        invested_weight: d("1"),
        max_weight: d(cap),
        min_cash_weight: d("0"),
    })
    .unwrap();
    QuadraticProblem::new(&covariance, &vec![d("0"); N], &budget).unwrap()
}

#[test]
fn full_allocation_with_large_off_portfolio_variance_cannot_supply_a_certificate() {
    let problem = problem([["1", "0", "0"], ["0", "4", "0"], ["0", "0", "1e20"]], "1");
    let full_first = Point::integer(vec![d("1e12"), d("0"), d("0")], &problem.one);
    problem.ensure_feasible(&full_first).unwrap();
    let exposure = matrix_product(&problem.covariance, &full_first.numerators).unwrap();
    let gradient = problem
        .gradient(&exposure, &full_first.denominator)
        .unwrap();
    assert!(
        problem
            .certificate(
                &full_first,
                &exposure,
                &gradient,
                CertificateRequirement::RelativeGap
            )
            .unwrap()
            .is_none()
    );
    assert!(matches!(problem.solve(0), Err(PortfolioError::Numeric(_))));
}

#[test]
fn exact_working_set_rejects_a_legacy_approximation_when_budget_is_exhausted() {
    let budget = Budget::new(&Constraints {
        invested_weight: d("1"),
        max_weight: d("1"),
        min_cash_weight: d("0"),
    })
    .unwrap();
    let covariance = vec![vec![d("1"), d("0")], vec![d("0"), d("1")]];
    // 起点为 (1, 0)，最优点为 (1 − 1e-15, 1e-15)，起点梯度可沿减持第一项下降。
    let linear = [d(".999999999999998"), d("0")];
    let problem = QuadraticProblem::new(&covariance, &linear, &budget).unwrap();
    let point = Point::integer(vec![d("1e12"), d("0")], &problem.one);
    let exposure = matrix_product(&problem.covariance, &point.numerators).unwrap();
    let gradient = problem.gradient(&exposure, &point.denominator).unwrap();
    assert!(gradient[0] > gradient[1]);
    assert!(
        problem
            .certificate(
                &point,
                &exposure,
                &gradient,
                CertificateRequirement::RelativeGap
            )
            .unwrap()
            .is_some()
    );
    assert!(
        problem
            .certificate(&point, &exposure, &gradient, CertificateRequirement::Exact)
            .unwrap()
            .is_none()
    );
    assert_eq!(problem.solve(0).unwrap().point, point);
    let Err(error) = problem.solve_with_certificate(0, CertificateRequirement::Exact) else {
        panic!("strict working set returned an approximate point");
    };
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(error.to_string().contains("exhausted its step budget"));

    let (numerators, denominator) =
        solve_exact(&covariance, &linear, &budget, MAX_WORKING_SET_STEPS).unwrap();
    assert_eq!(
        numerators[1],
        only_multiply(&d("1e-15"), &denominator).unwrap()
    );
}

#[test]
fn exact_solution_returns_weight_numerators_without_grid_rounding() {
    let budget = Budget::new(&Constraints {
        invested_weight: d("1"),
        max_weight: d("1"),
        min_cash_weight: d("0"),
    })
    .unwrap();
    let covariance = vec![vec![d("1"), d("0")], vec![d("0"), d("2")]];
    let (numerators, denominator) = solve_exact(
        &covariance,
        &[d(".5"), d("0")],
        &budget,
        MAX_WORKING_SET_STEPS,
    )
    .unwrap();
    assert!(denominator > d("0"));
    assert_eq!(
        only_multiply(&numerators[0], &d("6")).unwrap(),
        only_multiply(&denominator, &d("5")).unwrap()
    );
    assert_eq!(only_multiply(&numerators[1], &d("6")).unwrap(), denominator);
}

#[test]
fn reduced_system_with_nonterminating_solution_keeps_exact_numerators() {
    let problem = problem([["2", "1"], ["1", "2"]], "1");
    let augmented = vec![vec![d("2"), d("1"), d("1")], vec![d("1"), d("2"), d("0")]];
    let (numerators, denominator) = problem.bareiss_solve(augmented).unwrap();
    assert_eq!(numerators, vec![d("2"), d("-1")]);
    assert_eq!(denominator, d("3"));
}

#[test]
fn joint_system_reduces_the_common_denominator_and_preserves_exact_residuals() {
    let matrix = vec![vec![d("3"), d("0")], vec![d("0"), d("3")]];
    let rhs = vec![vec![d("1"), d("0")], vec![d("0"), d("1")]];
    let (numerators, denominator) = solve_spd_system(&matrix, &rhs).unwrap();
    assert_eq!(denominator, d("3"));
    assert_eq!(numerators, rhs);
    for column in 0..2 {
        let vector = [numerators[0][column].clone(), numerators[1][column].clone()];
        let product = matrix_product(&matrix, &vector).unwrap();
        for (value, row) in product.iter().zip(&rhs) {
            assert_eq!(*value, only_multiply(&row[column], &denominator).unwrap());
        }
    }
}

#[test]
fn joint_system_fails_when_elimination_exceeds_the_digit_budget() {
    let matrix = vec![vec![d("1e8192"), d("0")], vec![d("0"), d("1e8192")]];
    let rhs = vec![vec![d("1")], vec![d("1")]];
    let error = solve_spd_system(&matrix, &rhs).unwrap_err();
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(error.to_string().contains("exceeds the digit budget"));
}

#[test]
fn line_search_applies_only_the_first_active_boundary() {
    let problem = problem([["1", "0", "0"], ["0", "1", "0"], ["0", "0", "1"]], "0.6");
    let point = Point::integer(vec![d("4e11"), d("2e11"), d("4e11")], &problem.one);
    let trial = Point::integer(vec![d("8e11"), d("-2e11"), d("4e11")], &problem.one);
    let (hit, clipped) = problem
        .move_to_first_boundary(&point, &trial)
        .unwrap()
        .unwrap();
    assert_eq!(hit.index, 0);
    assert_eq!(hit.bound, Bound::Upper);
    assert_eq!(
        clipped,
        Point::integer(vec![d("6e11"), d("0"), d("4e11")], &problem.one)
    );
}
