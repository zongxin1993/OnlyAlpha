use crate::{
    Allocation, Candidate, Constraints, OptimizationObjective, PortfolioError,
    RobustReturnEstimate, Selection, optimize,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
};

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn candidates(rows: &[(&str, Option<&str>)]) -> Vec<Candidate> {
    rows.iter()
        .map(|(id, score)| Candidate {
            instrument: id.parse().unwrap(),
            score: score.map(decimal),
        })
        .collect()
}

fn estimates(rows: &[(&str, &str, &str)]) -> Vec<RobustReturnEstimate> {
    rows.iter()
        .map(
            |(id, nominal_return, downside_deviation)| RobustReturnEstimate {
                instrument: id.parse().unwrap(),
                nominal_return: decimal(nominal_return),
                downside_deviation: decimal(downside_deviation),
            },
        )
        .collect()
}

fn constraints(invested: &str, cap: &str, cash: &str) -> Constraints {
    Constraints {
        invested_weight: decimal(invested),
        max_weight: decimal(cap),
        min_cash_weight: decimal(cash),
    }
}

fn allocation(weights: &[(&str, &str)], cash: &str) -> Allocation {
    Allocation {
        weights: weights
            .iter()
            .map(|(id, weight)| (id.parse().unwrap(), decimal(weight)))
            .collect(),
        cash_weight: decimal(cash),
    }
}

fn robust(
    candidates: &[Candidate],
    selection: Selection<'_>,
    estimates: &[RobustReturnEstimate],
    budget: &str,
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    optimize(
        candidates,
        selection,
        OptimizationObjective::RobustMaximumReturn {
            estimates,
            uncertainty_budget: &decimal(budget),
        },
        constraints,
    )
}

fn assert_invalid(result: Result<Allocation, PortfolioError>, case: &str) {
    assert!(
        matches!(result, Err(PortfolioError::InvalidInput(_))),
        "{case}: {result:?}"
    );
}

#[test]
fn fractional_and_integer_uncertainty_budgets_change_the_optimal_allocation() {
    let candidates = candidates(&[("A.X", None), ("B.X", None)]);
    let estimates = estimates(&[("A.X", "0.12", "0.3"), ("B.X", "0.1", "0.1")]);
    let limits = constraints("1", "1", "0");
    let all_a = allocation(&[("A.X", "1")], "0");
    let balanced_exposure = allocation(&[("A.X", "0.25"), ("B.X", "0.75")], "0");
    let all_b = allocation(&[("B.X", "1")], "0");
    // Γ=.5 和 Γ=1 都以两项下行暴露相等为最优点。Γ=1.5 左侧斜率已降为负值。
    for (budget, expected) in [
        ("0", all_a),
        ("0.5", balanced_exposure.clone()),
        ("1", balanced_exposure),
        ("1.5", all_b.clone()),
        ("2", all_b),
    ] {
        assert_eq!(
            robust(&candidates, Selection::All, &estimates, budget, &limits),
            Ok(expected),
            "冲击预算 Γ={budget}"
        );
    }
}

#[test]
fn equal_downside_exposures_and_zero_weight_positions_keep_their_semantics() {
    let candidates = candidates(&[("B.X", None), ("A.X", None)]);
    let limits = constraints("1", "1", "0");
    let equal = estimates(&[("A.X", "0", "1"), ("B.X", "0", "1")]);
    // Γ=1.5 时等权两项暴露各 .5，最坏收益为 −.75，集中在一项则为 −1。
    assert_eq!(
        robust(&candidates, Selection::All, &equal, "1.5", &limits),
        Ok(allocation(&[("A.X", "0.5"), ("B.X", "0.5")], "0"))
    );
    let unheld_downside = estimates(&[("A.X", "0.3", "0"), ("B.X", "0.2", "1")]);
    // 只有最终零权重的 B 有下行偏差，所以最优组合保留 A 的全部名义收益。
    assert_eq!(
        robust(
            &candidates,
            Selection::All,
            &unheld_downside,
            "1.5",
            &limits
        ),
        Ok(allocation(&[("A.X", "1")], "0"))
    );
}

#[test]
fn caps_and_cash_apply_after_id_alignment_and_top_k_selection() {
    let original_candidates = candidates(&[("A.X", None), ("B.X", None)]);
    let original_estimates = estimates(&[("A.X", "0.12", "0.3"), ("B.X", "0.1", "0.1")]);
    let mut reversed_candidates = original_candidates.clone();
    reversed_candidates.reverse();
    let reversed_estimates = estimates(&[("B.X", "0.1000", "1e-1"), ("A.X", "12e-2", "0.300")]);
    let ranked_candidates =
        candidates(&[("C.X", Some("1")), ("A.X", Some("2")), ("B.X", Some("3"))]);
    let limits = constraints("0.9", "0.6", "0.1");
    let expected = allocation(&[("A.X", "0.3"), ("B.X", "0.6")], "0.1");
    // 折点 .225 在封顶后的可行区间之外。A 的最低可行权重 .3 即为最优。
    for (candidates, selection, estimates) in [
        (&original_candidates, Selection::All, &original_estimates),
        (&reversed_candidates, Selection::All, &reversed_estimates),
        (&ranked_candidates, Selection::TopK(2), &original_estimates),
    ] {
        assert_eq!(
            robust(candidates, selection, estimates, "0.5", &limits),
            Ok(expected.clone())
        );
    }

    let mut out_of_selection = original_estimates.clone();
    out_of_selection.extend(estimates(&[("C.X", "9", "0")]));
    assert_invalid(
        robust(
            &ranked_candidates,
            Selection::TopK(2),
            &out_of_selection,
            "0.5",
            &limits,
        ),
        "估计多含未入选标的",
    );
    assert_invalid(
        robust(
            &ranked_candidates,
            Selection::TopK(2),
            &original_estimates,
            "2.1",
            &limits,
        ),
        "冲击预算超过 Top-K 入选数量",
    );
    assert!(matches!(
        robust(
            &original_candidates,
            Selection::All,
            &original_estimates,
            "0.5",
            &constraints("0.9", "0.4", "0.1")
        ),
        Err(PortfolioError::Infeasible(_))
    ));
}

#[test]
fn negative_nominal_returns_do_not_keep_an_initially_capped_asset() {
    let candidates = candidates(&[("C.X", None), ("B.X", None), ("A.X", None)]);
    let estimates = estimates(&[
        ("A.X", "-0.3", "0.5"),
        ("B.X", "-0.1", "0.2"),
        ("C.X", "-0.2", "0.1"),
    ]);
    // Γ=0 时依名义收益最大化。B 先用满容量，C 吸收剩余预算，最坏收益为 −.14。
    assert_eq!(
        robust(
            &candidates,
            Selection::All,
            &estimates,
            "0",
            &constraints("1", "0.6", "0")
        ),
        Ok(allocation(&[("B.X", "0.6"), ("C.X", "0.4")], "0"))
    );
}

#[test]
fn thirds_publish_to_the_weight_grid_and_recompute_the_worst_return() {
    let candidates = candidates(&[("A.X", None), ("B.X", None)]);
    let estimates = estimates(&[("A.X", "0", "2"), ("B.X", "0", "1")]);
    let result = robust(
        &candidates,
        Selection::All,
        &estimates,
        "1",
        &constraints("1", "1", "0"),
    )
    .unwrap();
    // 令两项暴露相等可得 w_A=1/3。发布后 B 的暴露略高。
    assert_eq!(
        result,
        allocation(&[("A.X", "0.333333333333"), ("B.X", "0.666666666667")], "0")
    );
    let a_exposure = only_multiply(&decimal("2"), &result.weights[0].1).unwrap();
    let b_exposure = &result.weights[1].1;
    assert!(b_exposure > &a_exposure);
    assert_eq!(
        only_subtract(&decimal("0"), b_exposure).unwrap(),
        decimal("-0.666666666667")
    );
}

#[test]
fn two_weight_units_fail_the_publication_gap_with_or_without_a_common_return_shift() {
    let candidates = candidates(&[("B.X", None), ("A.X", None)]);
    let limits = constraints("2e-12", "1", "0");
    for nominal in ["0", "1e26"] {
        let estimates = estimates(&[("A.X", nominal, "3"), ("B.X", nominal, "1")]);
        // 最佳网格权重与连续最优值相差 5e-13，允许差值 6e-20。
        let error = robust(&candidates, Selection::All, &estimates, "1", &limits).unwrap_err();
        assert!(
            matches!(error, PortfolioError::Numeric(_))
                && error
                    .to_string()
                    .contains("published robust objective exceeds"),
            "{nominal}: {error}"
        );
    }
}

#[test]
fn single_weight_unit_uses_discrete_optimum_and_breaks_exact_ties_by_id() {
    let candidates = candidates(&[("B.X", None), ("A.X", None)]);
    let limits = constraints("1e-12", "1e-12", "0.999999999999");
    let distinct = estimates(&[("A.X", "0", "3"), ("B.X", "0", "1")]);
    // 单单位时 B 的最坏收益更高。同值样本则使用规范 ID 排序。
    assert_eq!(
        robust(&candidates, Selection::All, &distinct, "1", &limits),
        Ok(allocation(&[("B.X", "1e-12")], "0.999999999999"))
    );
    let tied = estimates(&[("B.X", "1", "1"), ("A.X", "3", "3")]);
    assert_eq!(
        robust(&candidates, Selection::All, &tied, "1", &limits),
        Ok(allocation(&[("A.X", "1e-12")], "0.999999999999"))
    );
}

#[test]
fn zero_downside_and_zero_objective_span_publish_deterministically() {
    let mut candidates = candidates(&[("A.X", None), ("B.X", None)]);
    let mut estimates = estimates(&[("A.X", "-0.1", "0"), ("B.X", "-0.1", "0")]);
    let limits = constraints("0.9", "0.6", "0.1");
    let result = robust(&candidates, Selection::All, &estimates, "0.5", &limits).unwrap();
    assert_eq!(result.cash_weight, decimal("0.1"));
    assert_eq!(result.weights.len(), 2);
    assert!(
        result
            .weights
            .iter()
            .all(|(_, weight)| weight <= &limits.max_weight)
    );
    let sum = only_add(&result.weights[0].1, &result.weights[1].1).unwrap();
    assert_eq!(sum, decimal("0.9"));
    assert_eq!(
        only_multiply(&sum, &decimal("-0.1")).unwrap(),
        decimal("-0.09")
    );

    candidates.reverse();
    estimates.reverse();
    assert_eq!(
        robust(&candidates, Selection::All, &estimates, "0.50", &limits),
        Ok(result)
    );
}

#[test]
fn singleton_allocation_checks_the_full_decimal_input_boundaries() {
    let candidates = candidates(&[("A.X", None)]);
    let limits = constraints("0.6", "0.6", "0.4");
    let expected = allocation(&[("A.X", "0.6")], "0.4");
    for (nominal, downside, budget) in [
        ("1e27", "0", "1"),
        ("1e-24", "0", "1"),
        ("0", "1e27", "1"),
        ("0", "1e-24", "1"),
        ("-0.1", "0.2", "1e-24"),
    ] {
        assert_eq!(
            robust(
                &candidates,
                Selection::All,
                &estimates(&[("A.X", nominal, downside)]),
                budget,
                &limits
            ),
            Ok(expected.clone()),
            "合法输入 μ={nominal}, d={downside}, Γ={budget}"
        );
    }

    for (case, nominal, downside, budget) in [
        ("名义收益超整数精度", "1e28", "0", "1"),
        ("名义收益超小数精度", "1e-25", "0", "1"),
        ("下行偏差超整数精度", "0", "1e28", "1"),
        ("下行偏差超小数精度", "0", "1e-25", "1"),
        ("冲击预算超小数精度", "0", "0", "1e-25"),
        ("下行偏差为负", "0", "-0.1", "0"),
        ("冲击预算为负", "0", "0.1", "-0.01"),
        ("冲击预算超过一个标的", "0", "0.1", "1.01"),
    ] {
        assert_invalid(
            robust(
                &candidates,
                Selection::All,
                &estimates(&[("A.X", nominal, downside)]),
                budget,
                &limits,
            ),
            case,
        );
    }
}

#[test]
fn estimates_must_cover_the_selected_ids_even_for_a_single_weight_unit() {
    let candidates = candidates(&[("A.X", None), ("B.X", None)]);
    let limits = constraints("1e-12", "1", "0");
    for (case, input) in [
        ("估计缺少 B", estimates(&[("A.X", "0", "0")])),
        (
            "重复 A 的估计",
            estimates(&[("A.X", "0", "0"), ("A.X", "1", "0")]),
        ),
        (
            "以无关估计替换 B",
            estimates(&[("A.X", "0", "0"), ("C.X", "1", "0")]),
        ),
    ] {
        assert_invalid(
            robust(&candidates, Selection::All, &input, "1", &limits),
            case,
        );
    }
}

#[test]
fn robust_model_accepts_64_selected_assets_and_rejects_the_next() {
    let mut candidates = Vec::new();
    let mut estimates = Vec::new();
    for n in 0..65 {
        let instrument: OnlyInstrumentId = format!("I{n:02}.X").parse().unwrap();
        candidates.push(Candidate {
            instrument: instrument.clone(),
            score: None,
        });
        estimates.push(RobustReturnEstimate {
            instrument,
            nominal_return: decimal("0"),
            downside_deviation: decimal("0"),
        });
    }
    let limits = constraints("1e-12", "1", "0");
    assert_eq!(
        robust(
            &candidates[..64],
            Selection::All,
            &estimates[..64],
            "64",
            &limits
        ),
        Ok(allocation(&[("I00.X", "1e-12")], "0.999999999999"))
    );
    assert_invalid(
        robust(&candidates, Selection::All, &estimates, "64", &limits),
        "入选标的数量超过 64",
    );
}

#[test]
fn robust_model_preserves_existing_budget_and_candidate_errors() {
    let mut candidates = candidates(&[("A.X", Some("1")), ("B.X", None)]);
    let estimates = estimates(&[("A.X", "0", "0"), ("B.X", "0", "0")]);
    let holdings = [candidates[0].instrument.clone()];
    let limits = constraints("1", "1", "0");
    for selection in [
        Selection::TopK(0),
        Selection::RankBuffer {
            k: 1,
            exit_rank: 2,
            holdings: &holdings,
        },
        Selection::TopKDropout {
            k: 1,
            max_replacements: 1,
            holdings: &holdings,
        },
    ] {
        assert_invalid(
            robust(&candidates, selection, &estimates, "0", &limits),
            "无效的候选选取方式",
        );
    }
    assert_eq!(
        robust(&candidates, Selection::TopK(2), &estimates, "0", &limits),
        Err(PortfolioError::InsufficientCandidates {
            required: 2,
            available: 1,
        })
    );
    candidates[1].score = Some(decimal("1e-13"));
    assert_invalid(
        robust(&candidates, Selection::TopK(2), &estimates, "0", &limits),
        "排名分数超精度",
    );
    assert_invalid(
        robust(
            &candidates,
            Selection::All,
            &estimates,
            "0",
            &constraints("0", "1", "0"),
        ),
        "零投资",
    );
    assert!(matches!(
        robust(
            &candidates,
            Selection::All,
            &estimates,
            "0",
            &constraints("0.9", "1", "0.100000000001")
        ),
        Err(PortfolioError::Infeasible(_))
    ));
}
