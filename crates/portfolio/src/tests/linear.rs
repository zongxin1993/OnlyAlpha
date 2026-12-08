use super::*;

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn decimals<const N: usize>(values: [&str; N]) -> Vec<OnlyDecimal> {
    values.map(decimal).to_vec()
}

#[test]
fn scales_a_decimal_program_without_approximating_its_nonterminating_solution() {
    let solution = maximize(
        vec![decimals(["0.3"])],
        decimals(["0.1"]),
        decimals(["0.2"]),
    )
    .unwrap();

    assert_eq!(solution.variables, decimals(["1"]));
    assert_eq!(solution.denominator, decimal("3"));
    assert_eq!(solution.gain_numerator, decimal("2"));
    assert_eq!(solution.gain_denominator, decimal("30"));
}

#[test]
fn repeated_pivots_keep_a_common_denominator_for_primal_and_dual() {
    // 双方的两条约束都紧，原解和对偶解均为 (1/3, 1/3)。
    let program = IntegerProgram::new(
        vec![decimals(["2", "1"]), decimals(["1", "2"])],
        decimals(["1", "1"]),
        decimals(["1", "1"]),
    )
    .unwrap();
    let mut dictionary = Dictionary::new(&program).unwrap();
    let certificate = dictionary.solve(DEFAULT_LIMITS, None).unwrap();
    assert_eq!(certificate.primal, decimals(["1", "1"]));
    assert_eq!(certificate.dual, decimals(["1", "1"]));
    assert_eq!(certificate.denominator, decimal("3"));
    assert_eq!(program.certify(&certificate).unwrap(), decimal("2"));
}

#[test]
fn degenerate_origin_and_leaving_tie_keep_the_original_slack_ids() {
    // x≤0 首次以零步长换基。y 的两行上限并列时，较早的松弛变量先出基。
    let program = IntegerProgram::new(
        vec![
            decimals(["1", "0"]),
            decimals(["1", "1"]),
            decimals(["0", "1"]),
        ],
        decimals(["0", "1", "1"]),
        decimals(["2", "1"]),
    )
    .unwrap();
    let certificate = Dictionary::new(&program)
        .unwrap()
        .solve(DEFAULT_LIMITS, None)
        .unwrap();

    assert_eq!(certificate.primal, decimals(["0", "1"]));
    assert_eq!(certificate.dual, decimals(["1", "1", "0"]));
    assert_eq!(certificate.denominator, decimal("1"));
    assert_eq!(program.certify(&certificate).unwrap(), decimal("1"));
}

#[test]
fn rejects_forged_primal_dual_and_mismatched_objective_certificates() {
    let program =
        IntegerProgram::new(vec![decimals(["1"])], decimals(["1"]), decimals(["1"])).unwrap();
    for (primal, dual, reason) in [
        ("1", "-1", "negative value"),
        ("-1", "1", "negative value"),
        ("2", "1", "primal inequality"),
        ("0", "0", "dual inequality"),
        ("0", "1", "objective values differ"),
    ] {
        let certificate = Certificate {
            primal: decimals([primal]),
            dual: decimals([dual]),
            denominator: decimal("1"),
        };
        let error = program.certify(&certificate).unwrap_err();
        assert!(matches!(error, PortfolioError::Numeric(_)));
        assert!(error.to_string().contains(reason), "{error}");
    }
}

#[test]
fn improvement_requires_both_pivot_and_cell_update_capacity() {
    let program =
        IntegerProgram::new(vec![decimals(["1"])], decimals(["1"]), decimals(["1"])).unwrap();
    for (limits, reason) in [
        (
            Limits {
                pivots: 0,
                cells: 3,
            },
            "pivot budget",
        ),
        (
            Limits {
                pivots: 1,
                cells: 2,
            },
            "cell update budget",
        ),
    ] {
        let error = Dictionary::new(&program)
            .unwrap()
            .solve(limits, None)
            .unwrap_err();
        assert!(matches!(error, PortfolioError::Numeric(_)));
        assert!(error.to_string().contains(reason), "{error}");
    }
    let solution = Dictionary::new(&program)
        .unwrap()
        .solve(
            Limits {
                pivots: 1,
                cells: 3,
            },
            None,
        )
        .unwrap();
    assert_eq!(program.certify(&solution).unwrap(), decimal("1"));
}

#[test]
fn origin_is_certified_without_any_pivots_when_no_variable_can_improve() {
    let program =
        IntegerProgram::new(vec![decimals(["1"])], decimals(["1"]), decimals(["-1"])).unwrap();
    let certificate = Dictionary::new(&program)
        .unwrap()
        .solve(
            Limits {
                pivots: 0,
                cells: 0,
            },
            None,
        )
        .unwrap();
    assert_eq!(certificate.primal, decimals(["0"]));
    assert_eq!(certificate.dual, decimals(["0"]));
    assert_eq!(program.certify(&certificate).unwrap(), decimal("0"));
}

#[test]
fn shared_work_includes_objective_row_and_rhs_without_a_pivot() {
    let mut work = WorkBudget::new(5);
    let error = maximize_with_work(
        vec![decimals(["1", "1"])],
        decimals(["1"]),
        decimals(["-1", "-2"]),
        &mut work,
    )
    .unwrap_err();
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(
        error.to_string().contains("shared linear work budget"),
        "{error}"
    );
    assert_eq!(work.remaining, 5);
}

#[test]
fn shared_work_carries_across_solves_and_charges_each_pivot() {
    for capacity in [13, 14] {
        let mut work = WorkBudget::new(capacity);
        // 第一个字典为 2×3，原点已经最优，只扣一次建表额度。
        let origin = maximize_with_work(
            vec![decimals(["1", "1"])],
            decimals(["1"]),
            decimals(["-1", "-2"]),
            &mut work,
        )
        .unwrap();
        assert_eq!(origin.variables, decimals(["0", "0"]));
        assert_eq!(work.remaining, capacity - 6);

        // 第二个字典为 2×2，建表和改进原点所需的一次枢轴各扣四格。
        let result = maximize_with_work(
            vec![decimals(["1"])],
            decimals(["1"]),
            decimals(["1"]),
            &mut work,
        );
        if capacity == 13 {
            let error = result.unwrap_err();
            assert!(matches!(error, PortfolioError::Numeric(_)));
            assert!(
                error.to_string().contains("shared linear work budget"),
                "{error}"
            );
            assert_eq!(work.remaining, 3);
        } else {
            let solution = result.unwrap();
            assert_eq!(solution.variables, decimals(["1"]));
            assert_eq!(solution.denominator, decimal("1"));
            assert_eq!(work.remaining, 0);
        }
    }
}
