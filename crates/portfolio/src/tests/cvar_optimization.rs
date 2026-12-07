use crate::{
    Allocation, Candidate, Constraints, OptimizationObjective, PortfolioError, Selection, optimize,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_multiply},
};

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn axis(names: &[&str]) -> Vec<OnlyInstrumentId> {
    names.iter().map(|name| name.parse().unwrap()).collect()
}

fn candidates(names: &[&str]) -> Vec<Candidate> {
    axis(names)
        .into_iter()
        .map(|instrument| Candidate {
            instrument,
            score: None,
        })
        .collect()
}

fn scenarios<const N: usize, const M: usize>(rows: [[&str; N]; M]) -> Vec<Vec<OnlyDecimal>> {
    rows.into_iter()
        .map(|row| row.map(decimal).to_vec())
        .collect()
}

fn limits(invested: &str, cap: &str, cash: &str) -> Constraints {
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

fn minimum_cvar(
    candidates: &[Candidate],
    selection: Selection<'_>,
    instruments: &[OnlyInstrumentId],
    scenario_losses: &[Vec<OnlyDecimal>],
    confidence: &str,
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    optimize(
        candidates,
        selection,
        OptimizationObjective::MinimumCvar {
            instruments,
            scenario_losses,
            confidence: &decimal(confidence),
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
fn fractional_tail_uses_the_analytic_interior_and_respects_cap_and_cash() {
    let rows = candidates(&["B.X", "A.X"]);
    let axis = axis(&["A.X", "B.X"]);
    let losses = scenarios([["0", "4"], ["1.5", "0"], ["1", "1"], ["-1", "-1"]]);
    // 尾部质量为 1.5，连续最优点的尾部加权和为 1.625。
    // 只比较最大损失会错误地把 A 的权重降到 8/11。
    assert_eq!(
        minimum_cvar(
            &rows,
            Selection::All,
            &axis,
            &losses,
            "0.625",
            &limits("1", "1", "0")
        ),
        Ok(allocation(&[("A.X", "0.75"), ("B.X", "0.25")], "0")),
    );
    assert_eq!(
        minimum_cvar(
            &rows,
            Selection::All,
            &axis,
            &losses,
            "0.625",
            &limits("0.9", "0.6", "0.1")
        ),
        Ok(allocation(&[("A.X", "0.6"), ("B.X", "0.3")], "0.1")),
    );
    assert!(matches!(
        minimum_cvar(
            &rows,
            Selection::All,
            &axis,
            &losses,
            "0.625",
            &limits("0.9", "0.4", "0.1")
        ),
        Err(PortfolioError::Infeasible(_))
    ));
}

#[test]
fn repeated_scenarios_keep_their_mass_under_reordering_and_top_k() {
    let canonical_axis = axis(&["A.X", "B.X"]);
    let reversed_axis = axis(&["B.X", "A.X"]);
    let extended_axis = axis(&["B.X", "C.X", "A.X"]);
    let rows = candidates(&["A.X", "B.X"]);
    let reversed_rows = candidates(&["B.X", "A.X"]);
    let mut ranked = candidates(&["C.X", "A.X", "B.X"]);
    for (row, score) in ranked.iter_mut().zip(["0", "2", "3"]) {
        row.score = Some(decimal(score));
    }
    let canonical = scenarios([
        ["0", "4"],
        ["1.5", "0"],
        ["1", "1"],
        ["-1", "-1"],
        ["1", "1"],
    ]);
    let reversed = scenarios([
        ["1.00", "1"],
        ["-1", "-1.0"],
        ["1", "1.0"],
        ["0", "15e-1"],
        ["4.0", "-0"],
    ]);
    let mut extended = scenarios([
        ["1.00", "13", "1"],
        ["-1", "9", "-1.0"],
        ["1", "-7", "1.0"],
        ["0", "-2", "15e-1"],
        ["4.0", "4", "0"],
    ]);
    let constraints = limits("1", "1", "0");
    let expected = allocation(&[("A.X", "0.75"), ("B.X", "0.25")], "0");
    // 五个等概率场景在 c=0.7 时仍有 1.5 个尾部样本，投影后的重复行各占一份概率。
    for (rows, selection, axis, losses) in [
        (&rows, Selection::All, &canonical_axis, &canonical),
        (&reversed_rows, Selection::All, &reversed_axis, &reversed),
        (&ranked, Selection::TopK(2), &extended_axis, &extended),
    ] {
        assert_eq!(
            minimum_cvar(rows, selection, axis, losses, "0.7000", &constraints),
            Ok(expected.clone()),
        );
    }

    extended[0][1] = decimal("1e-25");
    assert_invalid(
        minimum_cvar(
            &ranked,
            Selection::TopK(2),
            &extended_axis,
            &extended,
            "0.7",
            &constraints,
        ),
        "未入选列的损失超精度",
    );
}

#[test]
fn duplicate_loss_changes_the_minimizer_at_fixed_tail_mass() {
    let rows = candidates(&["A.X", "B.X"]);
    let axis = axis(&["A.X", "B.X"]);
    let mut losses = scenarios([
        ["0", "3.75"],
        ["1.25", "0"],
        ["1.25", "0"],
        ["0.75", "0.75"],
        ["-1", "-1"],
    ]);
    let invested = limits("1", "1", "0");
    // 重复两次的 A 损失可占满 1.5 个尾部样本。最优点的两类变动损失均为 0.9375，尾部加权和为 1.40625。
    assert_eq!(
        minimum_cvar(&rows, Selection::All, &axis, &losses, "0.7", &invested),
        Ok(allocation(&[("A.X", "0.75"), ("B.X", "0.25")], "0")),
    );

    // 去掉一个重复场景并维持相同尾部质量。最优点改为 B 的场景损失与常数场景相交。
    losses.remove(2);
    assert_eq!(
        minimum_cvar(&rows, Selection::All, &axis, &losses, "0.625", &invested),
        Ok(allocation(&[("A.X", "0.8"), ("B.X", "0.2")], "0")),
    );
}

#[test]
fn allocation_independent_scenarios_publish_deterministically() {
    let rows = candidates(&["A.X", "B.X"]);
    let reversed_rows = candidates(&["B.X", "A.X"]);
    let first_axis = axis(&["A.X", "B.X"]);
    let second_axis = axis(&["B.X", "A.X"]);
    let limits = limits("1", "0.6", "0");
    let first = scenarios([["4", "4"], ["0", "0"], ["-2", "-2"]]);
    let second = scenarios([["-2", "-2"], ["0", "0"], ["4.0", "4"]]);
    let result = minimum_cvar(&rows, Selection::All, &first_axis, &first, "0.6", &limits).unwrap();
    assert_eq!(
        minimum_cvar(
            &reversed_rows,
            Selection::All,
            &second_axis,
            &second,
            "0.6",
            &limits
        ),
        Ok(result),
    );
}

#[test]
fn negative_losses_release_an_initially_capped_asset() {
    let rows = candidates(&["C.X", "B.X", "A.X"]);
    let axis = axis(&["A.X", "B.X", "C.X"]);
    let losses = scenarios([
        ["-1", "-3", "-2"],
        ["-2", "-4", "-3"],
        ["-3", "-5", "-4"],
        ["-4", "-6", "-5"],
    ]);
    // 第一行始终是最坏场景。B 和 C 的损失系数更低，依次用满其容量。
    for (cap, c_weight) in [("0.6", "0.4"), ("0.5", "0.5")] {
        assert_eq!(
            minimum_cvar(
                &rows,
                Selection::All,
                &axis,
                &losses,
                "0.75",
                &limits("1", cap, "0")
            ),
            Ok(allocation(&[("B.X", cap), ("C.X", c_weight)], "0")),
        );
    }
}

#[test]
fn one_scenario_minimizes_its_loss_with_a_fractional_tail() {
    let rows = candidates(&["C.X", "B.X", "A.X"]);
    let axis = axis(&["A.X", "B.X", "C.X"]);
    let losses = scenarios([["1", "-2", "0"]]);
    assert_eq!(
        minimum_cvar(
            &rows,
            Selection::All,
            &axis,
            &losses,
            "0.95",
            &limits("0.9", "0.5", "0.1")
        ),
        Ok(allocation(&[("B.X", "0.5"), ("C.X", "0.4")], "0.1")),
    );
}

#[test]
fn nonterminating_continuous_weights_publish_on_the_weight_grid() {
    let rows = candidates(&["A.X", "B.X"]);
    let axis = axis(&["A.X", "B.X"]);
    let losses = scenarios([["0.2", "0"], ["0", "0.1"]]);
    let result = minimum_cvar(
        &rows,
        Selection::All,
        &axis,
        &losses,
        "0.75",
        &limits("1", "1", "0"),
    )
    .unwrap();
    // 令两个场景的损失相等，得 w_A=1/3。发布后 B 的场景损失略大。
    assert_eq!(
        result,
        allocation(&[("A.X", "0.333333333333"), ("B.X", "0.666666666667")], "0")
    );
    let first = only_multiply(&losses[0][0], &result.weights[0].1).unwrap();
    let second = only_multiply(&losses[1][1], &result.weights[1].1).unwrap();
    assert_eq!(first, decimal("0.0666666666666"));
    assert_eq!(second, decimal("0.0666666666667"));
    assert_eq!(
        only_multiply(&second, &decimal("0.5")).unwrap(),
        decimal("0.03333333333335")
    );
}

#[test]
fn two_units_reject_an_uncertifiable_grid_and_one_unit_uses_discrete_optimum() {
    let rows = candidates(&["B.X", "A.X"]);
    let axis = axis(&["A.X", "B.X"]);
    for constant in ["-1", "-1e26"] {
        let losses = scenarios([["3", "0"], ["0", "1"], ["0", "0"], [constant, constant]]);
        // 连续最优损失为 1.5e-12，三个可发布组合的最小损失为 2e-12。
        // 任一资产都无法改变最好的常数场景，它不应扩大目标误差上限。
        let error = minimum_cvar(
            &rows,
            Selection::All,
            &axis,
            &losses,
            "0.75",
            &limits("2e-12", "1", "0"),
        )
        .unwrap_err();
        assert!(matches!(error, PortfolioError::Numeric(_)));
        assert!(
            error.to_string().contains("published CVaR exceeds"),
            "{error}"
        );
        assert_eq!(
            minimum_cvar(
                &rows,
                Selection::All,
                &axis,
                &losses,
                "0.75",
                &limits("1e-12", "1", "0")
            ),
            Ok(allocation(&[("B.X", "1e-12")], "0.999999999999")),
        );
    }
}

#[test]
fn single_unit_uses_fractional_cvar_and_breaks_exact_ties_by_id() {
    let rows = candidates(&["B.X", "A.X"]);
    let axis = axis(&["B.X", "A.X"]);
    let limits = limits("1e-12", "1e-12", "0.999999999999");
    // A 的尾部加权损失系数为 4，B 为 4.5。最大损失单独比较会选 B。
    let distinct = scenarios([["3", "4"], ["3", "0"], ["0", "0"], ["0", "0"]]);
    let tied = scenarios([["3", "0"], ["3", "4.5"], ["0", "0"], ["0", "0"]]);
    for losses in [distinct, tied] {
        assert_eq!(
            minimum_cvar(&rows, Selection::All, &axis, &losses, "0.625", &limits),
            Ok(allocation(&[("A.X", "1e-12")], "0.999999999999")),
        );
    }
}

#[test]
fn single_asset_gets_the_budget_and_still_validates_inputs() {
    let rows = candidates(&["A.X"]);
    let axis = axis(&["A.X"]);
    let losses = scenarios([["-2"], ["4"]]);
    let limits = limits("0.8", "0.8", "0.2");
    assert_eq!(
        minimum_cvar(&rows, Selection::All, &axis, &losses, "0.8", &limits),
        Ok(allocation(&[("A.X", "0.8")], "0.2")),
    );
    assert_invalid(
        minimum_cvar(
            &rows,
            Selection::All,
            &axis,
            &scenarios([["1e-25"]]),
            "0.8",
            &limits,
        ),
        "唯一可行权重下的超精度损失",
    );
}

#[test]
fn rejects_invalid_scenario_shape_axis_size_and_precision() {
    let rows = candidates(&["A.X", "B.X"]);
    let full_axis = axis(&["A.X", "B.X"]);
    let duplicate_axis = axis(&["A.X", "A.X"]);
    let wide_axis: Vec<OnlyInstrumentId> = (0..65)
        .map(|i| format!("I{i}.X").parse().unwrap())
        .collect();
    let wide_candidates = vec![Candidate {
        instrument: wide_axis[0].clone(),
        score: None,
    }];
    let limits = limits("1e-12", "1", "0");
    for (case, rows, axis, losses) in [
        ("空场景", &rows[..], &full_axis[..], vec![]),
        (
            "场景数超限",
            &rows,
            &full_axis,
            vec![vec![decimal("0"); 2]; 257],
        ),
        (
            "场景行宽不一致",
            &rows,
            &full_axis,
            vec![vec![decimal("0"); 2], vec![decimal("0")]],
        ),
        (
            "重复轴标的",
            &rows,
            &duplicate_axis,
            scenarios([["0", "0"]]),
        ),
        ("缺少入选标的", &rows, &full_axis[..1], scenarios([["0"]])),
        (
            "标的轴超限",
            &wide_candidates,
            &wide_axis,
            vec![vec![decimal("0"); 65]],
        ),
        (
            "损失超小数位",
            &rows,
            &full_axis,
            scenarios([["0", "1e-25"]]),
        ),
        (
            "损失超总精度",
            &rows,
            &full_axis,
            scenarios([["0", "1e28"]]),
        ),
    ] {
        assert_invalid(
            minimum_cvar(rows, Selection::All, axis, &losses, "0.8", &limits),
            case,
        );
    }
}

#[test]
fn rejects_invalid_confidence_budget_and_selection() {
    let mut rows = candidates(&["A.X", "B.X"]);
    let axis = axis(&["A.X", "B.X"]);
    let losses = scenarios([["0", "0"]]);
    let invested = limits("1", "1", "0");
    for confidence in ["-0.1", "0.5", "1", "1.1", "0.8000000000000000000000001"] {
        assert_invalid(
            minimum_cvar(&rows, Selection::All, &axis, &losses, confidence, &invested),
            confidence,
        );
    }
    assert_invalid(
        minimum_cvar(
            &rows,
            Selection::All,
            &axis,
            &losses,
            "0.8",
            &limits("0", "1", "0"),
        ),
        "零投资",
    );
    assert!(matches!(
        minimum_cvar(
            &rows,
            Selection::All,
            &axis,
            &losses,
            "0.8",
            &limits("0.9", "1", "0.100000000001")
        ),
        Err(PortfolioError::Infeasible(_))
    ));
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
        assert_invalid(
            minimum_cvar(&rows, selection, &axis, &losses, "0.8", &invested),
            "此优化目标不支持的选择",
        );
    }
    rows[0].score = Some(decimal("2"));
    assert_eq!(
        minimum_cvar(&rows, Selection::TopK(2), &axis, &losses, "0.8", &invested),
        Err(PortfolioError::InsufficientCandidates {
            required: 2,
            available: 1
        }),
    );
    rows[1].score = Some(decimal("1e-13"));
    assert_invalid(
        minimum_cvar(&rows, Selection::TopK(2), &axis, &losses, "0.8", &invested),
        "排名分数超精度",
    );
    rows[1].instrument = rows[0].instrument.clone();
    assert_invalid(
        minimum_cvar(&rows, Selection::All, &axis, &losses, "0.8", &invested),
        "重复候选标的",
    );
}
