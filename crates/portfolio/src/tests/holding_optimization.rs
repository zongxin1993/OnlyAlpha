use crate::{
    Allocation, Candidate, Constraints, HoldingConstraints, HoldingMode, OptimizationObjective,
    PortfolioError, RobustReturnEstimate, Selection, optimize, optimize_with_holding_constraints,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
};

fn d(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn candidates(ids: &[&str]) -> Vec<Candidate> {
    ids.iter()
        .enumerate()
        .map(|(index, id)| Candidate {
            instrument: id.parse().unwrap(),
            score: Some(d(&(ids.len() - index).to_string())),
        })
        .collect()
}

fn budget(invested: &str, cap: &str, minimum_cash: &str) -> Constraints {
    Constraints {
        invested_weight: d(invested),
        max_weight: d(cap),
        min_cash_weight: d(minimum_cash),
    }
}

fn allocation(weights: &[(&str, &str)], cash: &str) -> Allocation {
    Allocation {
        weights: weights
            .iter()
            .map(|(id, weight)| (id.parse().unwrap(), d(weight)))
            .collect(),
        cash_weight: d(cash),
    }
}

fn holding(
    mode: HoldingMode,
    minimum_weight: Option<&str>,
    min_holdings: Option<usize>,
    max_holdings: Option<usize>,
) -> HoldingConstraints {
    HoldingConstraints {
        mode,
        min_position_weight: minimum_weight.map(d),
        min_holdings,
        max_holdings,
    }
}

fn weight(allocation: &Allocation, id: &OnlyInstrumentId) -> OnlyDecimal {
    allocation
        .weights
        .iter()
        .find(|(instrument, _)| instrument == id)
        .map_or_else(|| d("0"), |(_, weight)| weight.clone())
}

fn weighted_sum<'a>(
    result: &Allocation,
    terms: impl Iterator<Item = (&'a OnlyInstrumentId, &'a OnlyDecimal)>,
) -> OnlyDecimal {
    terms.fold(d("0"), |sum, (id, term)| {
        only_add(&sum, &only_multiply(&weight(result, id), term).unwrap()).unwrap()
    })
}

fn assert_infeasible(result: Result<Allocation, PortfolioError>) {
    assert!(
        matches!(result, Err(PortfolioError::Infeasible(_))),
        "{result:?}"
    );
}

fn assert_invalid(result: Result<Allocation, PortfolioError>) {
    assert!(
        matches!(result, Err(PortfolioError::InvalidInput(_))),
        "{result:?}"
    );
}

struct Models {
    instruments: Vec<OnlyInstrumentId>,
    losses: Vec<Vec<OnlyDecimal>>,
    confidence: OnlyDecimal,
    estimates: Vec<RobustReturnEstimate>,
    uncertainty: OnlyDecimal,
}

impl Models {
    fn new(
        estimates: &[(&str, &str, &str)],
        losses: &[&[&str]],
        confidence: &str,
        uncertainty: &str,
    ) -> Self {
        Self {
            instruments: estimates
                .iter()
                .map(|(id, _, _)| id.parse().unwrap())
                .collect(),
            losses: losses
                .iter()
                .map(|row| row.iter().map(|loss| d(loss)).collect())
                .collect(),
            confidence: d(confidence),
            estimates: estimates
                .iter()
                .map(|(id, nominal, downside)| RobustReturnEstimate {
                    instrument: id.parse().unwrap(),
                    nominal_return: d(nominal),
                    downside_deviation: d(downside),
                })
                .collect(),
            uncertainty: d(uncertainty),
        }
    }

    fn objectives(&self) -> [OptimizationObjective<'_>; 2] {
        [
            OptimizationObjective::MinimumCvar {
                instruments: &self.instruments,
                scenario_losses: &self.losses,
                confidence: &self.confidence,
            },
            OptimizationObjective::RobustMaximumReturn {
                estimates: &self.estimates,
                uncertainty_budget: &self.uncertainty,
            },
        ]
    }
}

#[test]
fn both_objectives_enforce_minimum_position_weight_and_exact_holding_count() {
    let candidates = candidates(&["A.X", "B.X", "C.X"]);
    let models = Models::new(
        &[("A.X", "2", "0"), ("B.X", "1", "0"), ("C.X", "0", "0")],
        &[&["0", "1", "2"]],
        ".75",
        "0",
    );
    let constraints = budget(".8", ".6", ".2");
    let holding = HoldingConstraints {
        mode: HoldingMode::Optimize,
        min_position_weight: Some(d(".3")),
        min_holdings: Some(2),
        max_holdings: Some(2),
    };
    for objective in models.objectives() {
        assert_eq!(
            optimize_with_holding_constraints(
                &candidates,
                Selection::All,
                objective,
                &constraints,
                &holding,
            ),
            Ok(allocation(&[("A.X", ".5"), ("B.X", ".3")], ".2"))
        );
    }
}

#[test]
fn position_floor_and_minimum_count_can_be_individually_feasible() {
    let candidates = candidates(&["A.X", "B.X", "C.X"]);
    let models = Models::new(
        &[("A.X", "2", "0"), ("B.X", "1", "0"), ("C.X", "0", "0")],
        &[&["0", "1", "2"]],
        ".75",
        "0",
    );
    let top_k_models = Models::new(
        &[("A.X", "2", "0"), ("B.X", "1", "0")],
        &[&["0", "1"]],
        ".75",
        "0",
    );
    let constraints = budget(".8", ".6", ".2");
    for (objective, top_k_objective) in models
        .objectives()
        .into_iter()
        .zip(top_k_models.objectives())
    {
        let solve = |selection, holding: HoldingConstraints| {
            optimize_with_holding_constraints(
                &candidates,
                selection,
                objective,
                &constraints,
                &holding,
            )
        };
        assert_eq!(
            solve(
                Selection::All,
                holding(HoldingMode::Optimize, Some(".3"), None, None)
            ),
            Ok(allocation(&[("A.X", ".5"), ("B.X", ".3")], ".2"))
        );
        assert_eq!(
            solve(
                Selection::All,
                holding(HoldingMode::Optimize, None, Some(3), None)
            ),
            Ok(allocation(
                &[("A.X", ".6"), ("B.X", ".199999999999"), ("C.X", "1e-12")],
                ".2",
            ))
        );
        assert_infeasible(solve(
            Selection::All,
            holding(HoldingMode::Optimize, Some(".3"), Some(3), None),
        ));
        let fixed = holding(HoldingMode::Fixed, Some(".3"), Some(2), Some(2));
        assert_infeasible(solve(Selection::All, fixed.clone()));
        assert_eq!(
            optimize_with_holding_constraints(
                &candidates,
                Selection::TopK(2),
                top_k_objective,
                &constraints,
                &fixed,
            ),
            Ok(allocation(&[("A.X", ".5"), ("B.X", ".3")], ".2"))
        );
        assert_eq!(
            solve(
                Selection::All,
                holding(HoldingMode::Fixed, Some(".2"), None, None)
            ),
            Ok(allocation(
                &[("A.X", ".4"), ("B.X", ".2"), ("C.X", ".2")],
                ".2",
            ))
        );
    }
}

#[test]
fn maximum_count_changes_the_optimum_and_breaks_ties_by_instrument() {
    let candidates = candidates(&["B.X", "A.X"]);
    let models = Models::new(
        &[("A.X", "0", "1"), ("B.X", "0", "1")],
        &[&["1", "0"], &["0", "1"]],
        ".75",
        "1",
    );
    let constraints = budget(".8", ".8", ".2");
    for objective in models.objectives() {
        assert_eq!(
            optimize(&candidates, Selection::All, objective, &constraints),
            Ok(allocation(&[("A.X", ".4"), ("B.X", ".4")], ".2"))
        );
        assert_eq!(
            optimize_with_holding_constraints(
                &candidates,
                Selection::All,
                objective,
                &constraints,
                &holding(HoldingMode::Optimize, None, None, Some(1)),
            ),
            Ok(allocation(&[("A.X", ".8")], ".2"))
        );
        assert_infeasible(optimize_with_holding_constraints(
            &candidates,
            Selection::All,
            objective,
            &constraints,
            &holding(HoldingMode::Fixed, None, None, Some(1)),
        ));
    }
}

#[test]
fn equal_published_objectives_prefer_the_smaller_holding_count() {
    let mut candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(
        &[("B.X", "0", "0"), ("A.X", "0", "0")],
        &[&["0", "0"]],
        ".75",
        "0",
    );
    let constraints = budget(".8", ".8", ".2");
    let limits = holding(HoldingMode::Optimize, Some(".2"), Some(1), Some(2));
    for objective in models.objectives() {
        for _ in 0..2 {
            assert_eq!(
                optimize_with_holding_constraints(
                    &candidates,
                    Selection::All,
                    objective,
                    &constraints,
                    &limits,
                ),
                Ok(allocation(&[("A.X", ".8")], ".2")),
            );
            candidates.reverse();
        }
    }
}

#[test]
fn a_single_weight_unit_can_only_be_assigned_to_one_holding() {
    let candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(
        &[("A.X", "0", "0"), ("B.X", "1", "0")],
        &[&["1", "0"]],
        ".75",
        "0",
    );
    let constraints = budget("1e-12", "1", "0");
    for objective in models.objectives() {
        assert_eq!(
            optimize_with_holding_constraints(
                &candidates,
                Selection::All,
                objective,
                &constraints,
                &holding(HoldingMode::Optimize, None, Some(0), Some(usize::MAX)),
            ),
            Ok(allocation(&[("B.X", "1e-12")], ".999999999999"))
        );
        for constraint in [
            holding(HoldingMode::Fixed, None, Some(1), Some(2)),
            holding(HoldingMode::Optimize, None, Some(2), None),
            holding(HoldingMode::Optimize, None, None, Some(0)),
        ] {
            assert_infeasible(optimize_with_holding_constraints(
                &candidates,
                Selection::All,
                objective,
                &constraints,
                &constraint,
            ));
        }
    }
}

#[test]
fn top_k_freezes_the_pool_and_fixed_mode_requires_every_selected_asset() {
    let mut candidates = candidates(&["A.X", "B.X", "C.X"]);
    let models = Models::new(
        &[("A.X", "0", "0"), ("B.X", "1", "0")],
        &[&["2", "1"]],
        ".75",
        "0",
    );
    // C 的风险目标最好，但分数最低。CVaR 可以给出含池外 C 的全表。
    let permuted_cvar = Models::new(
        &[("C.X", "2", "0"), ("B.X", "1", "0"), ("A.X", "0", "0")],
        &[&["0", "1.0", "2.0"]],
        ".750",
        "0",
    );
    let permuted_robust = Models::new(
        &[("B.X", "1.0", "0"), ("A.X", "0.00", "0")],
        &[&["1", "2"]],
        ".75",
        "0.0",
    );
    let initial_models = models.objectives();
    let permuted_models = [
        permuted_cvar.objectives()[0],
        permuted_robust.objectives()[1],
    ];
    for (objectives, reversed) in [(initial_models, false), (permuted_models, true)] {
        if reversed {
            candidates.reverse();
        }
        for objective in objectives {
            for (mode, expected) in [
                (
                    HoldingMode::Fixed,
                    allocation(&[("A.X", ".2"), ("B.X", ".6")], ".2"),
                ),
                (HoldingMode::Optimize, allocation(&[("B.X", ".8")], ".2")),
            ] {
                assert_eq!(
                    optimize_with_holding_constraints(
                        &candidates,
                        Selection::TopK(2),
                        objective,
                        &budget(".80", ".800", ".20"),
                        &holding(mode, Some(".200"), Some(1), Some(2)),
                    ),
                    Ok(expected)
                );
            }
        }
    }
}

#[test]
fn robust_budget_uses_the_full_model_axis_even_with_fewer_holdings() {
    let candidates = candidates(&["A.X", "B.X", "C.X"]);
    let models = Models::new(
        &[
            ("A.X", ".5", ".1"),
            ("B.X", ".4", ".05"),
            ("C.X", ".3", ".3"),
        ],
        &[&["0", "1", "2"]],
        ".75",
        "2.5",
    );
    let result = optimize_with_holding_constraints(
        &candidates,
        Selection::All,
        models.objectives()[1],
        &budget(".8", ".6", ".2"),
        &holding(HoldingMode::Optimize, Some(".2"), Some(2), Some(2)),
    )
    .unwrap();
    assert_eq!(result, allocation(&[("A.X", ".6"), ("B.X", ".2")], ".2"));
    // 两个正仓的下行暴露都被完整覆盖，余下预算只作用于零暴露。
    let nominal = weighted_sum(
        &result,
        models
            .estimates
            .iter()
            .map(|row| (&row.instrument, &row.nominal_return)),
    );
    let downside = weighted_sum(
        &result,
        models
            .estimates
            .iter()
            .map(|row| (&row.instrument, &row.downside_deviation)),
    );
    assert_eq!(only_subtract(&nominal, &downside).unwrap(), d(".31"));
}

#[test]
fn invalid_model_data_is_rejected_before_capacity_or_cash_infeasibility() {
    let candidates = candidates(&["A.X", "B.X", "C.X"]);
    let valid = Models::new(
        &[("A.X", "2", "0"), ("B.X", "1", "0"), ("C.X", "0", "0")],
        &[&["0", "1", "2"]],
        ".75",
        "0",
    );
    let bad = Models::new(
        &[("A.X", "2", "0"), ("B.X", "1", "0"), ("C.X", "0", "-1e-24")],
        &[&["0", "1", "1e-25"]],
        ".75",
        "0",
    );
    let [bad_cvar, bad_robust] = bad.objectives();
    let missing_robust = OptimizationObjective::RobustMaximumReturn {
        estimates: &valid.estimates[..2],
        uncertainty_budget: &valid.uncertainty,
    };
    let minimum = holding(HoldingMode::Optimize, Some(".3"), Some(2), Some(2));

    for objective in [bad_cvar, bad_robust, missing_robust] {
        for constraints in [budget(".8", ".6", ".2"), budget(".8", ".6", ".3")] {
            assert_invalid(optimize_with_holding_constraints(
                &candidates,
                Selection::All,
                objective,
                &constraints,
                &minimum,
            ));
        }
        assert_invalid(optimize_with_holding_constraints(
            &candidates,
            Selection::All,
            objective,
            &budget(".1", "1", "0"),
            &minimum,
        ));
    }
    for objective in valid.objectives() {
        assert_infeasible(optimize_with_holding_constraints(
            &candidates,
            Selection::All,
            objective,
            &budget(".8", ".6", ".3"),
            &minimum,
        ));
    }
    // CVaR 还要校验输入表中未入选的 C 列。
    assert_invalid(optimize_with_holding_constraints(
        &candidates,
        Selection::TopK(2),
        bad.objectives()[0],
        &budget(".8", ".6", ".2"),
        &minimum,
    ));
}

#[test]
fn selected_model_inputs_keep_the_existing_twenty_four_decimal_precision() {
    let candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(
        &[("A.X", "0", "0"), ("B.X", "1e-24", "0")],
        &[&["1e-24", "0"]],
        ".75",
        "1e-24",
    );
    for objective in models.objectives() {
        assert_eq!(
            optimize_with_holding_constraints(
                &candidates,
                Selection::All,
                objective,
                &budget("1", "1", "0"),
                &holding(HoldingMode::Optimize, None, Some(1), Some(1)),
            ),
            Ok(allocation(&[("B.X", "1")], "0"))
        );
    }
}

#[test]
fn fixed_holdings_keep_fractional_cvar_tail_mass() {
    let candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(
        &[("A.X", "0", "0"), ("B.X", "0", "0")],
        &[&["0", "4"], &["1.5", "0"], &["1", "1"], &["-1", "-1"]],
        ".625",
        "0",
    );
    let result = optimize_with_holding_constraints(
        &candidates,
        Selection::All,
        models.objectives()[0],
        &budget("1", "1", "0"),
        &holding(HoldingMode::Fixed, Some(".26"), Some(2), Some(2)),
    )
    .unwrap();
    assert_eq!(result, allocation(&[("A.X", ".74"), ("B.X", ".26")], "0"));
    // 最坏的 1.5 个场景包含完整的首项及一半的次项。
    let mut ordered_losses: Vec<_> = models
        .losses
        .iter()
        .map(|row| weighted_sum(&result, models.instruments.iter().zip(row)))
        .collect();
    ordered_losses.sort_unstable_by(|left, right| right.partial_cmp(left).unwrap());
    let tail = only_add(
        &ordered_losses[0],
        &only_multiply(&ordered_losses[1], &d(".5")).unwrap(),
    )
    .unwrap();
    assert_eq!(tail, d("1.63"));
}

#[test]
fn fixed_holdings_keep_fractional_robust_uncertainty() {
    let candidates = candidates(&["A.X", "B.X"]);
    let constraints = budget("1", "1", "0");
    let limits = holding(HoldingMode::Fixed, Some(".1"), Some(2), Some(2));
    // 两个样本分别排除向下和向上取整不确定性预算。
    for (nominal_a, a, b, expected_return) in [
        (".12", ".10", ".90", "-.003"),
        (".20", ".25", ".75", ".0125"),
    ] {
        let models = Models::new(
            &[("A.X", nominal_a, ".30"), ("B.X", ".10", ".10")],
            &[&["0", "0"]],
            ".75",
            "1.5",
        );
        let result = optimize_with_holding_constraints(
            &candidates,
            Selection::All,
            models.objectives()[1],
            &constraints,
            &limits,
        )
        .unwrap();
        assert_eq!(result, allocation(&[("A.X", a), ("B.X", b)], "0"));
        let nominal = weighted_sum(
            &result,
            models
                .estimates
                .iter()
                .map(|row| (&row.instrument, &row.nominal_return)),
        );
        let mut shocks: Vec<_> = models
            .estimates
            .iter()
            .map(|row| {
                only_multiply(&weight(&result, &row.instrument), &row.downside_deviation).unwrap()
            })
            .collect();
        shocks.sort_unstable_by(|left, right| right.partial_cmp(left).unwrap());
        let downside = only_add(&shocks[0], &only_multiply(&shocks[1], &d(".5")).unwrap()).unwrap();
        assert_eq!(
            only_subtract(&nominal, &downside).unwrap(),
            d(expected_return)
        );
    }
}

fn micro_models(penalty: &str, total_loss_on_c: &str, nominal: &str) -> Models {
    Models::new(
        &[("A.X", "0", "1"), ("B.X", "0", "1"), ("C.X", nominal, ".5")],
        &[
            &["1", "0", penalty],
            &["0", "1", penalty],
            &["0", "0", total_loss_on_c],
        ],
        ".9",
        "1",
    )
}

#[test]
fn compares_published_weights_from_all_supports_before_certifying() {
    let candidates = candidates(&["C.X", "B.X", "A.X"]);
    let models = micro_models(".250000001", ".750000001", "-.250000001");
    let constraints = budget("3e-12", "1", "0");
    let holding = holding(HoldingMode::Optimize, Some("1e-12"), Some(2), Some(2));
    for objective in models.objectives() {
        let result = optimize_with_holding_constraints(
            &candidates,
            Selection::All,
            objective,
            &constraints,
            &holding,
        )
        .unwrap();
        // AB 胜在连续界，量化后损失 2q。AC 和 BC 的发布目标并列，以 AC 为先。
        assert_eq!(
            result,
            allocation(&[("A.X", "1e-12"), ("C.X", "2e-12")], ".999999999997")
        );
        let worst_loss = models
            .losses
            .iter()
            .map(|row| weighted_sum(&result, models.instruments.iter().zip(row)))
            .max_by(|a, b| a.partial_cmp(b).unwrap())
            .unwrap();
        assert_eq!(worst_loss, d("1.500000002e-12"));
        let nominal = only_multiply(&result.weights[1].1, &d("-.250000001")).unwrap();
        let downside = only_multiply(&result.weights[1].1, &d(".5")).unwrap();
        assert_eq!(downside, result.weights[0].1);
        assert_eq!(
            only_subtract(&nominal, &downside).unwrap(),
            d("-1.500000002e-12")
        );
    }
}

#[test]
fn a_certified_support_cannot_replace_the_full_pool_objective_bound() {
    let candidates = candidates(&["A.X", "B.X", "C.X"]);
    let models = micro_models(".3", ".8", "-.3");
    let constraints = budget("3e-12", "1", "0");
    let holding = holding(HoldingMode::Optimize, Some("1e-12"), Some(2), Some(2));
    let local_candidates = [candidates[0].clone(), candidates[2].clone()];
    let local_models = Models::new(
        &[("A.X", "0", "1"), ("C.X", "-.3", ".5")],
        &[&["1", ".3"], &["0", ".3"], &["0", ".8"]],
        ".9",
        "1",
    );
    let [global_cvar, global_robust] = models.objectives();
    for (local, global, diagnostic) in [
        (
            local_models.objectives()[0],
            global_cvar,
            "published CVaR exceeds",
        ),
        (
            local_models.objectives()[1],
            global_robust,
            "published robust objective exceeds",
        ),
    ] {
        assert_eq!(
            optimize_with_holding_constraints(
                &local_candidates,
                Selection::All,
                local,
                &constraints,
                &holding,
            ),
            Ok(allocation(
                &[("A.X", "1e-12"), ("C.X", "2e-12")],
                ".999999999997"
            ))
        );
        let result = optimize_with_holding_constraints(
            &candidates,
            Selection::All,
            global,
            &constraints,
            &holding,
        );
        assert!(
            matches!(&result, Err(PortfolioError::Numeric(error)) if error.to_string().contains(diagnostic)),
            "{result:?}"
        );
    }
}

#[test]
fn support_limit_counts_only_feasible_combinations_and_never_publishes_a_prefix() {
    let names: Vec<_> = (0..24).map(|index| format!("I{index:02}.X")).collect();
    let ids: Vec<_> = names.iter().map(String::as_str).collect();
    let candidates = candidates(&ids);
    let valid = holding(HoldingMode::Optimize, Some("1e-12"), Some(2), Some(2));
    let constraints = budget("2e-12", "1", "0");
    for count in [23, 24] {
        let estimates: Vec<_> = ids[..count].iter().map(|&id| (id, "0", "0")).collect();
        let loss_row = vec!["0"; count];
        let models = Models::new(&estimates, &[&loss_row], ".75", "0");
        for objective in models.objectives() {
            let result = optimize_with_holding_constraints(
                &candidates[..count],
                Selection::All,
                objective,
                &constraints,
                &valid,
            );
            if count == 23 {
                assert_eq!(
                    result,
                    Ok(allocation(
                        &[("I00.X", "1e-12"), ("I01.X", "1e-12")],
                        ".999999999998",
                    ))
                );
            } else {
                assert!(
                    matches!(result, Err(PortfolioError::Numeric(_))),
                    "{result:?}"
                );
            }
            assert_infeasible(optimize_with_holding_constraints(
                &candidates[..count],
                Selection::All,
                objective,
                &budget("1e-12", "1", "0"),
                &valid,
            ));
            // 放宽数量边界后，只有一仓满足权重预算；组合上限只计算可行数量。
            assert_eq!(
                optimize_with_holding_constraints(
                    &candidates[..count],
                    Selection::All,
                    objective,
                    &budget("1e-12", "1", "0"),
                    &holding(HoldingMode::Optimize, Some("1e-12"), None, Some(count)),
                ),
                Ok(allocation(&[("I00.X", "1e-12")], ".999999999999"))
            );
        }
    }
}

#[test]
fn cash_is_excluded_from_count_and_limits_may_bind_at_exact_capacity() {
    let candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(
        &[("A.X", "1", "0"), ("B.X", "0", "0")],
        &[&["0", "1"]],
        ".75",
        "0",
    );
    for objective in models.objectives() {
        for (invested, cap, floor) in [(".8", ".6", ".4"), (".8", ".4", ".3")] {
            assert_eq!(
                optimize_with_holding_constraints(
                    &candidates,
                    Selection::All,
                    objective,
                    &budget(invested, cap, ".2"),
                    &holding(HoldingMode::Fixed, Some(floor), Some(2), Some(2)),
                ),
                Ok(allocation(&[("A.X", ".4"), ("B.X", ".4")], ".2"))
            );
        }
        for (cap, rule) in [
            (".6", holding(HoldingMode::Optimize, None, Some(3), None)),
            (".5", holding(HoldingMode::Fixed, Some(".6"), None, None)),
            (".3", holding(HoldingMode::Optimize, None, None, Some(2))),
        ] {
            assert_infeasible(optimize_with_holding_constraints(
                &candidates,
                Selection::All,
                objective,
                &budget(".8", cap, "0"),
                &rule,
            ));
        }
    }
}

#[test]
fn rejects_malformed_constraints_and_unsupported_selection_or_objective() {
    let candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(
        &[("A.X", "1", "0"), ("B.X", "0", "0")],
        &[&["0", "1"]],
        ".75",
        "0",
    );
    let constraints = budget(".8", ".6", "0");
    let valid = holding(HoldingMode::Fixed, None, Some(1), None);
    for objective in models.objectives() {
        for invalid in [
            holding(HoldingMode::Optimize, None, None, None),
            holding(HoldingMode::Optimize, Some("0"), None, None),
            holding(HoldingMode::Optimize, Some("-.1"), None, None),
            holding(HoldingMode::Optimize, Some("1.001"), None, None),
            holding(HoldingMode::Optimize, Some("1e-13"), None, None),
            holding(HoldingMode::Optimize, None, Some(2), Some(1)),
        ] {
            assert_invalid(optimize_with_holding_constraints(
                &candidates,
                Selection::All,
                objective,
                &constraints,
                &invalid,
            ));
        }
        for selection in [
            Selection::TopKDropout {
                k: 2,
                max_replacements: 1,
                holdings: &models.instruments[..1],
            },
            Selection::RankBuffer {
                k: 2,
                exit_rank: 2,
                holdings: &models.instruments[..1],
            },
        ] {
            assert_invalid(optimize_with_holding_constraints(
                &candidates,
                selection,
                objective,
                &constraints,
                &valid,
            ));
        }
        let result = optimize_with_holding_constraints(
            &candidates[..1],
            Selection::TopK(2),
            objective,
            &constraints,
            &valid,
        );
        assert_eq!(
            result,
            Err(PortfolioError::InsufficientCandidates {
                required: 2,
                available: 1
            })
        );
    }
    let covariance = [vec![d("1"), d("0")], vec![d("0"), d("1")]];
    assert_invalid(optimize_with_holding_constraints(
        &candidates,
        Selection::All,
        OptimizationObjective::MinimumVariance {
            instruments: &models.instruments,
            covariance: &covariance,
        },
        &constraints,
        &valid,
    ));
}
