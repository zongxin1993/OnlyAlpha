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
            .certificate(&full_first, &exposure, &gradient)
            .unwrap()
            .is_none()
    );
    assert!(matches!(problem.solve(0), Err(PortfolioError::Numeric(_))));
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
