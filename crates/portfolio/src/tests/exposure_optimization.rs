use crate::{
    ActiveWeightConstraint, ActiveWeightLimit, Allocation, Candidate, Constraints,
    ExposureConstraints, GroupWeightConstraint, GroupWeightLimit, OptimizationObjective,
    PortfolioError, RobustReturnEstimate, Selection, optimize, optimize_with_exposure_constraints,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
};

fn d(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn axis(ids: &[&str]) -> Vec<OnlyInstrumentId> {
    ids.iter().map(|id| id.parse().unwrap()).collect()
}

fn candidates(ids: &[&str]) -> Vec<Candidate> {
    axis(ids)
        .into_iter()
        .enumerate()
        .map(|(rank, instrument)| Candidate {
            instrument,
            score: Some(d(&(ids.len() - rank).to_string())),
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

fn membership<'a>(rows: &[(&str, &'a str)]) -> Vec<(OnlyInstrumentId, &'a str)> {
    rows.iter()
        .map(|(id, group)| (id.parse().unwrap(), *group))
        .collect()
}

fn group_limits<'a>(rows: &[(&'a str, &str, &str)]) -> Vec<(&'a str, GroupWeightLimit)> {
    rows.iter()
        .map(|(group, lower, upper)| {
            (
                *group,
                GroupWeightLimit {
                    min_weight: d(lower),
                    max_weight: d(upper),
                },
            )
        })
        .collect()
}

fn active_limit(weight: &str, under: &str, over: &str) -> ActiveWeightLimit {
    ActiveWeightLimit {
        benchmark_weight: d(weight),
        max_underweight: d(under),
        max_overweight: d(over),
    }
}

fn active_limits(rows: &[(&str, &str, &str, &str)]) -> Vec<(OnlyInstrumentId, ActiveWeightLimit)> {
    rows.iter()
        .map(|(id, weight, under, over)| (id.parse().unwrap(), active_limit(weight, under, over)))
        .collect()
}

fn estimates(rows: &[(&str, &str, &str)]) -> Vec<RobustReturnEstimate> {
    rows.iter()
        .map(|(id, nominal, downside)| RobustReturnEstimate {
            instrument: id.parse().unwrap(),
            nominal_return: d(nominal),
            downside_deviation: d(downside),
        })
        .collect()
}

struct Models {
    instruments: Vec<OnlyInstrumentId>,
    losses: [Vec<OnlyDecimal>; 1],
    confidence: OnlyDecimal,
    estimates: Vec<RobustReturnEstimate>,
    uncertainty: OnlyDecimal,
}

impl Models {
    fn new(rows: &[(&str, &str, &str, &str)], uncertainty: &str) -> Self {
        let estimate_rows: Vec<_> = rows
            .iter()
            .map(|&(id, _, nominal, downside)| (id, nominal, downside))
            .collect();
        Self {
            instruments: rows.iter().map(|row| row.0.parse().unwrap()).collect(),
            losses: [rows.iter().map(|row| d(row.1)).collect()],
            confidence: d(".75"),
            estimates: estimates(&estimate_rows),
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

fn weight(output: &Allocation, instrument: &OnlyInstrumentId) -> OnlyDecimal {
    output
        .weights
        .iter()
        .find(|(id, _)| id == instrument)
        .map_or_else(|| d("0"), |(_, weight)| weight.clone())
}

fn weight_of(output: &Allocation, id: &str) -> OnlyDecimal {
    weight(output, &id.parse().unwrap())
}

fn assert_constraints(
    output: &Allocation,
    budget: &Constraints,
    exposure: &ExposureConstraints<'_>,
) {
    let mut total = d("0");
    for (_, weight) in &output.weights {
        assert!(weight > &d("0") && weight <= &budget.max_weight);
        total = only_add(&total, weight).unwrap();
    }
    assert_eq!(total, budget.invested_weight);
    assert!(output.cash_weight >= budget.min_cash_weight);
    assert_eq!(only_add(&total, &output.cash_weight).unwrap(), d("1"));

    if let Some(groups) = &exposure.group_weights {
        for (key, band) in groups.limits {
            let mut total = d("0");
            for (asset, _) in groups.membership.iter().filter(|(_, group)| group == key) {
                total = only_add(&total, &weight(output, asset)).unwrap();
            }
            assert!(
                total >= band.min_weight && total <= band.max_weight,
                "{key}: {total}"
            );
        }
    }
    if let Some(active) = &exposure.active_weights {
        for (target, band) in active
            .assets
            .iter()
            .map(|(asset, band)| (weight(output, asset), band))
            .chain(std::iter::once((output.cash_weight.clone(), active.cash)))
        {
            let deviation = only_subtract(&target, &band.benchmark_weight).unwrap();
            let lower = only_subtract(&d("0"), &band.max_underweight).unwrap();
            assert!(
                deviation >= lower && deviation <= band.max_overweight,
                "{deviation}"
            );
        }
    }
}

fn assert_invalid(result: Result<Allocation, PortfolioError>, case: &str) {
    assert!(
        matches!(result, Err(PortfolioError::InvalidInput(_))),
        "{case}: {result:?}"
    );
}

fn assert_infeasible(result: Result<Allocation, PortfolioError>, case: &str) {
    assert!(
        matches!(result, Err(PortfolioError::Infeasible(_))),
        "{case}: {result:?}"
    );
}

#[test]
fn exposure_constraints_can_be_enabled_separately_and_keep_deterministic_top_k_results() {
    let names = ["A.X", "B.X", "C.X", "D.X"];
    let candidates_all = candidates(&names);
    let mut candidates_ranked = candidates(&["A.X", "B.X", "C.X", "D.X", "E.X"]);
    candidates_ranked.reverse();
    let model_rows = [
        ("A.X", "1", "4", "0"),
        ("B.X", "2", "3", "0"),
        ("C.X", "3", "2", "0"),
        ("D.X", "4", "1", "0"),
    ];
    let mut model_rows_reversed = model_rows;
    model_rows_reversed.reverse();
    let canonical = Models::new(&model_rows, "0");
    let permuted = Models::new(&model_rows_reversed, "0");
    let mut members = membership(&[
        ("D.X", "Other"),
        ("A.X", "Tech"),
        ("B.X", "Tech"),
        ("C.X", "Other"),
    ]);
    let mut groups = group_limits(&[("Tech", ".3", ".45"), ("Other", ".25", ".5")]);
    let mut assets = active_limits(&[
        ("A.X", ".2", ".1", ".05"),
        ("B.X", ".15", ".15", ".45"),
        ("C.X", ".2", ".2", ".02"),
        ("D.X", ".15", ".15", ".65"),
        ("E.X", ".1", ".1", "0"),
    ]);
    let cash = active_limit(".20", "0", "0");
    let budget = budget(".8", ".8", ".2");
    for (candidates, selection, models) in [
        (candidates_all.as_slice(), Selection::All, &canonical),
        (candidates_ranked.as_slice(), Selection::TopK(4), &permuted),
    ] {
        let group_weights = Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        });
        let active_weights = Some(ActiveWeightConstraint {
            assets: &assets,
            cash: &cash,
        });
        for (exposure, expected) in [
            (
                ExposureConstraints {
                    group_weights,
                    active_weights: None,
                },
                allocation(&[("A.X", ".45"), ("C.X", ".35")], ".2"),
            ),
            (
                ExposureConstraints {
                    group_weights: None,
                    active_weights,
                },
                allocation(&[("A.X", ".25"), ("B.X", ".55")], ".2"),
            ),
            (
                ExposureConstraints {
                    group_weights,
                    active_weights,
                },
                allocation(
                    &[
                        ("A.X", ".25"),
                        ("B.X", ".2"),
                        ("C.X", ".22"),
                        ("D.X", ".13"),
                    ],
                    ".2",
                ),
            ),
        ] {
            for objective in models.objectives() {
                let output = optimize_with_exposure_constraints(
                    candidates, selection, objective, &budget, &exposure,
                )
                .unwrap();
                assert_eq!(output, expected);
                assert_constraints(&output, &budget, &exposure);
            }
        }
        members.reverse();
        groups.reverse();
        assets.reverse();
    }
}

#[test]
fn excluded_benchmark_assets_and_fixed_cash_obey_their_exact_active_limits() {
    let candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(&[("A.X", "0", "1", "0"), ("B.X", "1", "0", "0")], "0");
    let budget = budget(".8", "1", ".2");
    let allowed_exit = active_limits(&[
        ("A.X", ".4", ".4", ".6"),
        ("B.X", ".3", ".3", ".7"),
        ("E.X", ".1", ".1", "0"),
    ]);
    let mut blocked_exit = allowed_exit.clone();
    blocked_exit[2].1.max_underweight = d(".099999999999");
    let cash = active_limit(".2", "0", "0");
    let allowed_cash = active_limit(".3", ".1", "0");
    let blocked_cash = active_limit(".3", ".099999999999", "0");
    for (assets, cash, should_succeed) in [
        (allowed_exit.as_slice(), &cash, true),
        (blocked_exit.as_slice(), &cash, false),
        (&allowed_exit[..2], &allowed_cash, true),
        (&allowed_exit[..2], &blocked_cash, false),
    ] {
        let exposure = ExposureConstraints {
            group_weights: None,
            active_weights: Some(ActiveWeightConstraint { assets, cash }),
        };
        for objective in models.objectives() {
            let result = optimize_with_exposure_constraints(
                &candidates,
                Selection::All,
                objective,
                &budget,
                &exposure,
            );
            if should_succeed {
                let output = result.unwrap();
                assert_eq!(output, allocation(&[("A.X", ".8")], ".2"));
                assert_constraints(&output, &budget, &exposure);
            } else {
                assert_infeasible(result, "落选标的或现金超过低配上限");
            }
        }
    }
}

#[test]
fn individually_feasible_exposures_can_conflict_when_combined() {
    let candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(&[("A.X", "0", "1", "0"), ("B.X", "1", "0", "0")], "0");
    let budget = budget(".8", "1", ".2");
    let members = membership(&[("A.X", "X"), ("B.X", "Y")]);
    let groups = group_limits(&[("X", ".6", "1"), ("Y", "0", "1")]);
    let exact_groups = group_limits(&[("X", ".5", "1"), ("Y", "0", "1")]);
    let assets = active_limits(&[("A.X", ".5", ".4", "0"), ("B.X", ".3", ".3", ".7")]);
    let cash = active_limit(".2", "0", "0");
    let group_weights = Some(GroupWeightConstraint {
        membership: &members,
        limits: &groups,
    });
    let active_weights = Some(ActiveWeightConstraint {
        assets: &assets,
        cash: &cash,
    });
    for objective in models.objectives() {
        let solve = |exposure| {
            optimize_with_exposure_constraints(
                &candidates,
                Selection::All,
                objective,
                &budget,
                &exposure,
            )
        };
        assert_eq!(
            solve(ExposureConstraints {
                group_weights,
                active_weights: None
            }),
            Ok(allocation(&[("A.X", ".8")], ".2")),
        );
        let expected = allocation(&[("A.X", ".5"), ("B.X", ".3")], ".2");
        assert_eq!(
            solve(ExposureConstraints {
                group_weights: None,
                active_weights
            }),
            Ok(expected.clone()),
        );
        assert_infeasible(
            solve(ExposureConstraints {
                group_weights,
                active_weights,
            }),
            "X 的下限超过 A 的主动上限",
        );
        assert_eq!(
            solve(ExposureConstraints {
                group_weights: Some(GroupWeightConstraint {
                    membership: &members,
                    limits: &exact_groups
                }),
                active_weights,
            }),
            Ok(expected),
        );
    }
}

#[test]
fn group_capacity_and_empty_group_are_decided_before_solving_the_objective() {
    let candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(&[("A.X", "1", "0", "0"), ("B.X", "0", "1", "0")], "0");
    let budget = budget(".8", "1", ".2");
    let members = membership(&[("A.X", "X"), ("B.X", "Y")]);
    for (groups, expected) in [
        (
            group_limits(&[("X", ".45", "1"), ("Y", ".35", "1"), ("空组", "0", "0")]),
            Some(allocation(&[("A.X", ".45"), ("B.X", ".35")], ".2")),
        ),
        (
            group_limits(&[("X", "0", ".45"), ("Y", "0", ".35")]),
            Some(allocation(&[("A.X", ".45"), ("B.X", ".35")], ".2")),
        ),
        (
            group_limits(&[("X", ".3", ".8"), ("Y", "0", ".8")]),
            Some(allocation(&[("A.X", ".3"), ("B.X", ".5")], ".2")),
        ),
        (
            group_limits(&[("X", ".45", "1"), ("Y", ".350000000001", "1")]),
            None,
        ),
        (
            group_limits(&[("X", "0", ".45"), ("Y", "0", ".349999999999")]),
            None,
        ),
        (
            group_limits(&[("X", "0", "1"), ("Y", "0", "1"), ("空组", "1e-12", "1")]),
            None,
        ),
    ] {
        let exposure = ExposureConstraints {
            group_weights: Some(GroupWeightConstraint {
                membership: &members,
                limits: &groups,
            }),
            active_weights: None,
        };
        for objective in models.objectives() {
            let result = optimize_with_exposure_constraints(
                &candidates,
                Selection::All,
                objective,
                &budget,
                &exposure,
            );
            if let Some(expected) = &expected {
                let output = result.unwrap();
                assert_eq!(&output, expected);
                assert_constraints(&output, &budget, &exposure);
            } else {
                assert_infeasible(result, "组权重区间无法容纳投资额");
            }
        }
    }
}

#[test]
fn an_asset_active_floor_cannot_override_the_uniform_cap() {
    let candidates = candidates(&["A.X", "B.X"]);
    let models = Models::new(&[("A.X", "0", "1", "0"), ("B.X", "1", "0", "0")], "0");
    let assets = active_limits(&[("A.X", ".6", "0", "0"), ("B.X", ".2", ".2", ".8")]);
    let exposure = ExposureConstraints {
        group_weights: None,
        active_weights: Some(ActiveWeightConstraint {
            assets: &assets,
            cash: &active_limit(".2", "0", "0"),
        }),
    };
    for objective in models.objectives() {
        assert_infeasible(
            optimize_with_exposure_constraints(
                &candidates,
                Selection::All,
                objective,
                &budget(".8", ".599999999999", ".2"),
                &exposure,
            ),
            "A 的主动下限超过单标的上限",
        );
        assert_eq!(
            optimize_with_exposure_constraints(
                &candidates,
                Selection::All,
                objective,
                &budget(".8", ".6", ".2"),
                &exposure,
            ),
            Ok(allocation(&[("A.X", ".6"), ("B.X", ".2")], ".2")),
        );
    }
}

#[test]
fn optimization_moves_in_both_directions_from_nonzero_group_feasible_starts() {
    let rows = candidates(&["A.X", "B.X", "C.X", "D.X"]);
    let members = membership(&[("A.X", "X"), ("B.X", "X"), ("C.X", "Y"), ("D.X", "Y")]);
    let cash = active_limit(".2", "0", "0");
    let fixed_totals = group_limits(&[("X", ".4", ".4"), ("Y", ".4", ".4")]);
    let flexible_totals = group_limits(&[("X", ".3", ".5"), ("Y", ".3", ".5")]);
    let equal_benchmark = active_limits(&[
        ("A.X", ".2", ".1", ".15"),
        ("B.X", ".2", ".1", ".15"),
        ("C.X", ".2", ".1", ".15"),
        ("D.X", ".2", ".1", ".15"),
    ]);
    let unequal_benchmark = active_limits(&[
        ("A.X", ".225", ".175", ".175"),
        ("B.X", ".2", ".2", ".2"),
        ("C.X", ".2", ".2", ".2"),
        ("D.X", ".175", ".225", ".225"),
    ]);
    let reduce_interior = Models::new(
        &[
            ("A.X", "1", "0", "1"),
            ("B.X", "0", "1", "0"),
            ("C.X", "1", "0", "1"),
            ("D.X", "0", "1", "0"),
        ],
        "1",
    );
    let increase_interior = Models::new(
        &[
            ("A.X", "2", "1", "0"),
            ("B.X", "0", "3", "0"),
            ("C.X", "1", "2", "0"),
            ("D.X", "3", "0", "0"),
        ],
        "0",
    );
    for (groups, assets, max_weight, models, expected) in [
        // 起点 A=.30、C=.30，这两个组内点向下移动。
        (
            &fixed_totals,
            &equal_benchmark,
            ".8",
            &reduce_interior,
            allocation(
                &[("A.X", ".1"), ("B.X", ".3"), ("C.X", ".1"), ("D.X", ".3")],
                ".2",
            ),
        ),
        // 起点 B=.10、C=.30，这两个组内点向上移动。
        (
            &flexible_totals,
            &unequal_benchmark,
            ".4",
            &increase_interior,
            allocation(&[("A.X", ".05"), ("B.X", ".4"), ("C.X", ".35")], ".2"),
        ),
    ] {
        let exposure = ExposureConstraints {
            group_weights: Some(GroupWeightConstraint {
                membership: &members,
                limits: groups,
            }),
            active_weights: Some(ActiveWeightConstraint {
                assets,
                cash: &cash,
            }),
        };
        for objective in models.objectives() {
            let budget = budget(".8", max_weight, ".2");
            let output = optimize_with_exposure_constraints(
                &rows,
                Selection::All,
                objective,
                &budget,
                &exposure,
            )
            .unwrap();
            assert_eq!(output, expected);
            assert_constraints(&output, &budget, &exposure);
            let a = weight_of(&output, "A.X");
            let b = weight_of(&output, "B.X");
            let c = weight_of(&output, "C.X");
            let d_position = weight_of(&output, "D.X");
            if max_weight == ".8" {
                let loss = only_add(&a, &c).unwrap();
                let nominal = only_add(&b, &d_position).unwrap();
                assert_eq!(loss, d(".2"));
                let downside = if a >= c { &a } else { &c };
                assert_eq!(only_subtract(&nominal, downside).unwrap(), d(".5"));
            } else {
                let loss = only_add(&only_multiply(&a, &d("2")).unwrap(), &c).unwrap();
                let nominal = only_add(
                    &only_add(&a, &only_multiply(&b, &d("3")).unwrap()).unwrap(),
                    &only_multiply(&c, &d("2")).unwrap(),
                )
                .unwrap();
                assert_eq!(loss, d(".45"));
                assert_eq!(nominal, d("1.95"));
            }
        }
    }
}

#[test]
fn cvar_quantizes_weights_within_each_fixed_group_and_checks_the_published_gap() {
    let names = ["A.X", "B.X", "C.X", "D.X"];
    let rows = candidates(&names);
    let instruments = axis(&names);
    let losses = [
        ["1", "0", "1", "0"],
        ["1", "0", "0", "1"],
        ["0", "1", "1", "0"],
        ["0", "1", "0", "1"],
    ]
    .map(|scenario| scenario.map(d).to_vec());
    let objective = OptimizationObjective::MinimumCvar {
        instruments: &instruments,
        scenario_losses: &losses,
        confidence: &d(".9"),
    };
    let members = membership(&[("A.X", "X"), ("B.X", "X"), ("C.X", "Y"), ("D.X", "Y")]);
    let groups = group_limits(&[
        ("X", ".500000000001", ".500000000001"),
        ("Y", ".499999999999", ".499999999999"),
    ]);
    let exposure = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        }),
        active_weights: None,
    };
    let normal_budget = budget("1", "1", "0");
    let output = optimize_with_exposure_constraints(
        &rows,
        Selection::All,
        objective,
        &normal_budget,
        &exposure,
    )
    .unwrap();
    // 连续最优的四个余数相等。两个尾差单位分别由 X、Y 的最小 ID 得到。
    assert_eq!(
        output,
        allocation(
            &[
                ("A.X", ".250000000001"),
                ("B.X", ".25"),
                ("C.X", ".25"),
                ("D.X", ".249999999999"),
            ],
            "0"
        )
    );
    assert_constraints(&output, &normal_budget, &exposure);
    let max_loss = only_add(&weight_of(&output, "A.X"), &weight_of(&output, "C.X")).unwrap();
    assert_eq!(max_loss, d(".500000000001"));

    let micro_groups = group_limits(&[("X", "3e-12", "3e-12"), ("Y", "3e-12", "3e-12")]);
    let error = optimize_with_exposure_constraints(
        &rows,
        Selection::All,
        objective,
        &budget("6e-12", "1", "0"),
        &ExposureConstraints {
            group_weights: Some(GroupWeightConstraint {
                membership: &members,
                limits: &micro_groups,
            }),
            active_weights: None,
        },
    )
    .unwrap_err();
    // 连续损失为 3q，网格最优损失为 4q，目标差 q 大于 6q × 1e−8。
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(
        error.to_string().contains("published CVaR") && error.to_string().contains("objective gap"),
        "{error}"
    );
}

#[test]
fn robust_rounding_does_not_move_a_group_past_its_cap() {
    let names = ["A.X", "B.X", "C.X", "D.X", "E.X", "F.X"];
    let rows = candidates(&names);
    let model_rows = names.map(|id| (id, "0", "1"));
    let estimates = estimates(&model_rows);
    let members = membership(&[
        ("A.X", "G"),
        ("B.X", "G"),
        ("C.X", "G"),
        ("D.X", "H"),
        ("E.X", "H"),
        ("F.X", "H"),
    ]);
    let groups = group_limits(&[("G", "0", ".300000000002"), ("H", "0", "1")]);
    let exposure = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        }),
        active_weights: None,
    };
    let budget = budget(".600000000004", "1", "0");
    let output = optimize_with_exposure_constraints(
        &rows,
        Selection::All,
        OptimizationObjective::RobustMaximumReturn {
            estimates: &estimates,
            uncertainty_budget: &d("1"),
        },
        &budget,
        &exposure,
    )
    .unwrap();
    assert_eq!(
        output,
        allocation(
            &[
                ("A.X", ".100000000001"),
                ("B.X", ".100000000001"),
                ("C.X", ".1"),
                ("D.X", ".100000000001"),
                ("E.X", ".100000000001"),
                ("F.X", ".1"),
            ],
            ".399999999996"
        )
    );
    assert_constraints(&output, &budget, &exposure);
}

#[test]
fn fixed_asset_bands_still_validate_the_model_and_publish_exact_weights() {
    let rows = candidates(&["A.X", "B.X"]);
    let full = Models::new(&[("A.X", "0", "1", "0"), ("B.X", "1", "0", "0")], "0");
    let missing_b = Models::new(&[("A.X", "0", "1", "0")], "0");
    let members = membership(&[("A.X", "X"), ("B.X", "Y")]);
    let groups = group_limits(&[("X", ".35", ".35"), ("Y", ".45", ".45")]);
    let assets = active_limits(&[("A.X", ".35", "0", "0"), ("B.X", ".45", "0", "0")]);
    let exposure = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        }),
        active_weights: Some(ActiveWeightConstraint {
            assets: &assets,
            cash: &active_limit(".2", "0", "0"),
        }),
    };
    let budget = budget(".8", "1", ".2");
    for objective in full.objectives() {
        let output = optimize_with_exposure_constraints(
            &rows,
            Selection::All,
            objective,
            &budget,
            &exposure,
        )
        .unwrap();
        assert_eq!(output, allocation(&[("A.X", ".35"), ("B.X", ".45")], ".2"));
        assert_constraints(&output, &budget, &exposure);
    }
    for objective in missing_b.objectives() {
        assert_invalid(
            optimize_with_exposure_constraints(
                &rows,
                Selection::All,
                objective,
                &budget,
                &exposure,
            ),
            "固定资产配权仍要求全部模型资产",
        );
    }
}

#[test]
fn a_single_weight_unit_uses_the_best_asset_feasible_under_both_exposures() {
    let rows = candidates(&["A.X", "B.X", "C.X", "D.X"]);
    let models = Models::new(
        &[
            ("A.X", "3", "0", "0"),
            ("B.X", "2", "1", "0"),
            ("C.X", "1", "2", "0"),
            ("D.X", "0", "3", "0"),
        ],
        "0",
    );
    let members = membership(&[("A.X", "X"), ("B.X", "X"), ("C.X", "X"), ("D.X", "Y")]);
    let groups = group_limits(&[("X", "0", "1"), ("Y", "0", "0")]);
    let assets = active_limits(&[
        ("A.X", "0", "0", "1e-12"),
        ("B.X", "0", "0", "1e-12"),
        ("C.X", "0", "0", "0"),
        ("D.X", "0", "0", "1e-12"),
    ]);
    let exposure = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        }),
        active_weights: Some(ActiveWeightConstraint {
            assets: &assets,
            cash: &active_limit("1", "1e-12", "0"),
        }),
    };
    let budget = budget("1e-12", "1", "0");
    for objective in models.objectives() {
        let output = optimize_with_exposure_constraints(
            &rows,
            Selection::All,
            objective,
            &budget,
            &exposure,
        )
        .unwrap();
        // 初始配权为 A，C 和 D 分别被主动上限和组上限排除，B 在可行标的中较好。
        assert_eq!(output, allocation(&[("B.X", "1e-12")], ".999999999999"));
        assert_constraints(&output, &budget, &exposure);
    }
}

#[test]
fn group_membership_and_group_limits_require_valid_unique_complete_keys() {
    let rows = candidates(&["A.X", "B.X"]);
    let models = Models::new(&[("A.X", "0", "1", "0"), ("B.X", "1", "0", "0")], "0");
    let objective = models.objectives()[1];
    let budget = budget(".8", "1", ".2");
    let members = membership(&[("A.X", "X"), ("B.X", "Y")]);
    let groups = group_limits(&[("X", "0", "1"), ("Y", "0", "1")]);
    let solve = |membership: &[(OnlyInstrumentId, &str)], limits: &[(&str, GroupWeightLimit)]| {
        optimize_with_exposure_constraints(
            &rows,
            Selection::All,
            objective,
            &budget,
            &ExposureConstraints {
                group_weights: Some(GroupWeightConstraint { membership, limits }),
                active_weights: None,
            },
        )
    };
    assert_eq!(
        solve(&members, &groups),
        Ok(allocation(&[("A.X", ".8")], ".2"))
    );
    for (case, invalid) in [
        ("缺少零目标标的的归组", membership(&[("A.X", "X")])),
        (
            "行数相等但标的重复",
            membership(&[("A.X", "X"), ("A.X", "X")]),
        ),
        (
            "同一标的同时归入两组",
            membership(&[("A.X", "X"), ("A.X", "Y")]),
        ),
        (
            "行数相等但混入落选标的",
            membership(&[("A.X", "X"), ("C.X", "Y")]),
        ),
        ("未知组键", membership(&[("A.X", "X"), ("B.X", "y")])),
    ] {
        assert_invalid(solve(&invalid, &groups), case);
    }
    for (case, invalid) in [
        ("缺少 Y 的组界", group_limits(&[("X", "0", "1")])),
        (
            "同一组多条组界",
            group_limits(&[("X", "0", "1"), ("Y", "0", "1"), ("Y", "0", "1")]),
        ),
        (
            "组区间倒置",
            group_limits(&[("X", ".4", ".3"), ("Y", "0", "1")]),
        ),
        (
            "组下限为负",
            group_limits(&[("X", "-1e-12", "1"), ("Y", "0", "1")]),
        ),
        (
            "组上限大于一",
            group_limits(&[("X", "0", "1.000000000001"), ("Y", "0", "1")]),
        ),
        (
            "组界超精度",
            group_limits(&[("X", "0", ".9999999999999"), ("Y", "0", "1")]),
        ),
    ] {
        assert_invalid(solve(&members, &invalid), case);
    }
    for invalid_key in ["", " ", " X", "X ", "X\tB"] {
        let members = membership(&[("A.X", invalid_key), ("B.X", "Y")]);
        let groups = group_limits(&[(invalid_key, "0", "1"), ("Y", "0", "1")]);
        assert_invalid(solve(&members, &groups), invalid_key);
    }
}

#[test]
fn active_weights_require_a_complete_benchmark_and_valid_directional_bounds() {
    let rows = candidates(&["A.X", "B.X"]);
    let models = Models::new(&[("A.X", "0", "1", "0"), ("B.X", "1", "0", "0")], "0");
    let objective = models.objectives()[1];
    let budget = budget(".8", "1", ".2");
    let valid_rows = [
        ("A.X", ".4", ".4", ".6"),
        ("B.X", ".3", ".3", ".7"),
        ("E.X", ".1", ".1", "0"),
    ];
    let valid = active_limits(&valid_rows);
    let mut cases = vec![
        (
            "入选标的缺行",
            active_limits(&[("A.X", ".4", ".4", ".6"), ("E.X", ".4", ".4", "0")]),
        ),
        (
            "行数正确但基准键被未入选零权重标的替换",
            active_limits(&[
                ("A.X", ".4", ".4", ".6"),
                ("D.X", "0", "0", "0"),
                ("E.X", ".4", ".4", "0"),
            ]),
        ),
        (
            "额外的未入选零基准行",
            active_limits(&[
                valid_rows[0],
                valid_rows[1],
                valid_rows[2],
                ("D.X", "0", "0", "0"),
            ]),
        ),
        (
            "所有入选标的都有对应行但基准独有标的重复",
            active_limits(&[
                valid_rows[0],
                valid_rows[1],
                ("E.X", ".05", ".05", "0"),
                ("E.X", ".05", ".05", "0"),
            ]),
        ),
    ];
    for (case, invalid_row) in [
        ("基准不守恒", ("E.X", ".099999999999", ".1", "0")),
        ("基准权重为负", ("E.X", "-1e-12", ".1", "0")),
        ("基准权重超精度", ("E.X", ".1000000000001", ".1", "0")),
        ("低配为负", ("E.X", ".1", "-1e-12", "0")),
        ("高配超限", ("E.X", ".1", ".1", "1.000000000001")),
        ("高配超精度", ("E.X", ".1", ".1", "1e-13")),
    ] {
        cases.push((
            case,
            active_limits(&[valid_rows[0], valid_rows[1], invalid_row]),
        ));
    }
    let valid_cash = active_limit(".2", "0", "0");
    let solve = |assets: &[(OnlyInstrumentId, ActiveWeightLimit)], cash: &ActiveWeightLimit| {
        optimize_with_exposure_constraints(
            &rows,
            Selection::All,
            objective,
            &budget,
            &ExposureConstraints {
                group_weights: None,
                active_weights: Some(ActiveWeightConstraint { assets, cash }),
            },
        )
    };
    assert_eq!(
        solve(&valid, &valid_cash),
        Ok(allocation(&[("A.X", ".8")], ".2"))
    );
    for (case, assets) in cases {
        assert_invalid(solve(&assets, &valid_cash), case);
    }
    for cash in [
        active_limit(".2", "-1e-12", "0"),
        active_limit(".2", "0", "1.000000000001"),
        active_limit(".2", "0", "1e-13"),
        active_limit(".200000000001", "1", "1"),
    ] {
        assert_invalid(solve(&valid, &cash), "现金侧的基准或偏离输入非法");
    }
}

#[test]
fn declared_group_and_positive_benchmark_limits_stop_at_two_hundred_fifty_six() {
    let rows = candidates(&["A.X"]);
    let models = Models::new(&[("A.X", "0", "1", "0")], "0");
    let budget = budget(".8", "1", ".2");
    let members = membership(&[("A.X", "G0")]);
    let group_names: Vec<_> = (0..257).map(|index| format!("G{index}")).collect();
    let group_rows: Vec<_> = group_names
        .iter()
        .map(|key| (key.as_str(), "0", "1"))
        .collect();
    let groups = group_limits(&group_rows);
    let mut assets = active_limits(&[("A.X", "0", "0", "1")]);
    assets.extend((0..256).map(|index| {
        (
            format!("B{index}.X").parse().unwrap(),
            active_limit("1e-12", "1e-12", "0"),
        )
    }));
    let valid_cash = active_limit(".999999999744", ".8", "0");
    let large_cash = active_limit(".999999999743", ".8", "0");
    let objective = models.objectives()[1];
    let solve = |limits: &[(&str, GroupWeightLimit)],
                 assets: &[(OnlyInstrumentId, ActiveWeightLimit)],
                 cash: &ActiveWeightLimit| {
        optimize_with_exposure_constraints(
            &rows,
            Selection::All,
            objective,
            &budget,
            &ExposureConstraints {
                group_weights: Some(GroupWeightConstraint {
                    membership: &members,
                    limits,
                }),
                active_weights: Some(ActiveWeightConstraint { assets, cash }),
            },
        )
    };
    // A 的零基准行不占正基准标的名额。
    assert_eq!(
        solve(&groups[..256], &assets, &valid_cash),
        Ok(allocation(&[("A.X", ".8")], ".2")),
    );
    assert_invalid(solve(&groups, &assets, &valid_cash), "组数超限");
    // 行数仍是 257。A 改为正基准权重，且现金重新配平，只有正标的数超限。
    assets[0].1 = active_limit("1e-12", "1e-12", "1");
    assert_invalid(
        solve(&groups[..256], &assets, &large_cash),
        "基准正标的数超限",
    );
}

#[test]
fn exposure_entry_requires_at_least_one_limit_and_rejects_unsupported_modes() {
    let rows = candidates(&["A.X", "B.X"]);
    let models = Models::new(&[("A.X", "0", "1", "0"), ("B.X", "1", "0", "0")], "0");
    let members = membership(&[("A.X", "X"), ("B.X", "X")]);
    let groups = group_limits(&[("X", "0", "1")]);
    let exposure = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        }),
        active_weights: None,
    };
    let budget = budget(".8", "1", ".2");
    let empty = ExposureConstraints {
        group_weights: None,
        active_weights: None,
    };
    for objective in models.objectives() {
        for (candidates, selection, case) in [
            (rows.as_slice(), Selection::All, "没有启用任一暴露约束"),
            (&rows[..1], Selection::TopK(2), "空暴露约束且 TopK 候选不足"),
            (&rows[..0], Selection::All, "空暴露约束且没有候选"),
        ] {
            assert_invalid(
                optimize_with_exposure_constraints(
                    candidates, selection, objective, &budget, &empty,
                ),
                case,
            );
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
            assert_invalid(
                optimize_with_exposure_constraints(&rows, selection, objective, &budget, &exposure),
                "持仓感知选股",
            );
        }
    }
    let covariance = [vec![d("1"), d("0")], vec![d("0"), d("1")]];
    assert_invalid(
        optimize_with_exposure_constraints(
            &rows,
            Selection::All,
            OptimizationObjective::MinimumVariance {
                instruments: &models.instruments,
                covariance: &covariance,
            },
            &budget,
            &exposure,
        ),
        "方差目标",
    );
}

#[test]
fn invalid_evidence_and_insufficient_candidates_precede_proven_cash_infeasibility() {
    let rows = candidates(&["A.X", "B.X"]);
    let models = Models::new(&[("A.X", "0", "1", "0"), ("B.X", "1", "0", "0")], "0");
    let missing_b = Models::new(&[("A.X", "0", "1", "0")], "0");
    let members = membership(&[("A.X", "X"), ("B.X", "X")]);
    let groups = group_limits(&[("X", "0", "1")]);
    let complete = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        }),
        active_weights: None,
    };
    let missing_member = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members[..1],
            limits: &groups,
        }),
        active_weights: None,
    };
    let bad_cash = budget(".8", "1", ".3");
    for (objective, missing_axis) in models.objectives().into_iter().zip(missing_b.objectives()) {
        assert_invalid(
            optimize_with_exposure_constraints(
                &rows,
                Selection::All,
                missing_axis,
                &bad_cash,
                &complete,
            ),
            "模型缺少 B",
        );
        assert_invalid(
            optimize_with_exposure_constraints(
                &rows,
                Selection::All,
                objective,
                &bad_cash,
                &missing_member,
            ),
            "成员表缺少 B",
        );
        assert_eq!(
            optimize_with_exposure_constraints(
                &rows[..1],
                Selection::TopK(2),
                objective,
                &bad_cash,
                &complete
            ),
            Err(PortfolioError::InsufficientCandidates {
                required: 2,
                available: 1
            }),
        );
        assert_infeasible(
            optimize_with_exposure_constraints(
                &rows,
                Selection::All,
                objective,
                &bad_cash,
                &complete,
            ),
            "补齐输入后最低现金仍不可行",
        );
        assert_eq!(
            optimize_with_exposure_constraints(
                &rows,
                Selection::All,
                objective,
                &budget(".8", "1", ".2"),
                &complete
            ),
            Ok(allocation(&[("A.X", ".8")], ".2")),
        );
        assert_infeasible(
            optimize(&rows[..1], Selection::TopK(2), objective, &bad_cash),
            "旧入口最低现金仍先校验",
        );
    }
}

#[test]
fn group_constraints_keep_the_risk_models_twenty_four_decimal_input_precision() {
    let rows = candidates(&["A.X", "B.X"]);
    let members = membership(&[("A.X", "X"), ("B.X", "X")]);
    let groups = group_limits(&[("X", "0", "1")]);
    let exposure = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        }),
        active_weights: None,
    };
    let budget = budget("1", "1", "0");
    for (spread, accepted) in [("1e-24", true), ("1e-25", false)] {
        let models = Models::new(&[("A.X", spread, "0", "0"), ("B.X", "0", spread, "0")], "0");
        for objective in models.objectives() {
            let result = optimize_with_exposure_constraints(
                &rows,
                Selection::All,
                objective,
                &budget,
                &exposure,
            );
            if accepted {
                assert_eq!(result, Ok(allocation(&[("B.X", "1")], "0")));
            } else {
                assert_invalid(result, "风险输入超过 24 个小数位");
            }
        }
    }
}

#[test]
fn cvar_with_group_constraints_uses_fractional_tail_mass() {
    let names = ["A.X", "B.X"];
    let rows = candidates(&names);
    let instruments = axis(&names);
    let losses = [["0", "4"], ["1.5", "0"], ["1", "1"], ["-1", "-1"]]
        .map(|scenario| scenario.map(d).to_vec());
    let members = membership(&[("A.X", "X"), ("B.X", "Y")]);
    let groups = group_limits(&[("X", "0", ".74"), ("Y", "0", "1")]);
    let exposure = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        }),
        active_weights: None,
    };
    let output = optimize_with_exposure_constraints(
        &rows,
        Selection::All,
        OptimizationObjective::MinimumCvar {
            instruments: &instruments,
            scenario_losses: &losses,
            confidence: &d(".625"),
        },
        &budget("1", "1", "0"),
        &exposure,
    )
    .unwrap();
    // A 的组上限绑定；若只最小化最大场景损失，A 的最优权重为 8/11。
    assert_eq!(output, allocation(&[("A.X", ".74"), ("B.X", ".26")], "0"));
    let worst = only_multiply(&weight_of(&output, "A.X"), &d("1.5")).unwrap();
    let second = only_multiply(&weight_of(&output, "B.X"), &d("4")).unwrap();
    // 两倍的尾部加权和为 3.26，除以 3 为 163/150。
    assert_eq!(
        only_add(&only_multiply(&worst, &d("2")).unwrap(), &second).unwrap(),
        d("3.26")
    );
}

#[test]
fn robust_with_group_constraints_does_not_round_fractional_uncertainty() {
    let rows = candidates(&["A.X", "B.X"]);
    let members = membership(&[("A.X", "X"), ("B.X", "Y")]);
    let groups = group_limits(&[("X", ".1", "1"), ("Y", "0", "1")]);
    let exposure = ExposureConstraints {
        group_weights: Some(GroupWeightConstraint {
            membership: &members,
            limits: &groups,
        }),
        active_weights: None,
    };
    // 向下取整 Γ 会把第一组样本移到 A=.25，向上取整则会把第二组样本移到 A=.10。
    for (nominal_a, a, b, worst_return) in [
        (".12", ".10", ".90", "-.003"),
        (".20", ".25", ".75", ".0125"),
    ] {
        let estimates = estimates(&[("A.X", nominal_a, ".30"), ("B.X", ".10", ".10")]);
        let output = optimize_with_exposure_constraints(
            &rows,
            Selection::All,
            OptimizationObjective::RobustMaximumReturn {
                estimates: &estimates,
                uncertainty_budget: &d("1.5"),
            },
            &budget("1", "1", "0"),
            &exposure,
        )
        .unwrap();
        assert_eq!(output, allocation(&[("A.X", a), ("B.X", b)], "0"));
        let a = weight_of(&output, "A.X");
        let b = weight_of(&output, "B.X");
        let nominal = only_add(
            &only_multiply(&a, &d(nominal_a)).unwrap(),
            &only_multiply(&b, &d(".10")).unwrap(),
        )
        .unwrap();
        let a_downside = only_multiply(&a, &d(".30")).unwrap();
        let b_downside = only_multiply(&b, &d(".10")).unwrap();
        let (first, second) = if a_downside >= b_downside {
            (a_downside, b_downside)
        } else {
            (b_downside, a_downside)
        };
        let downside = only_add(&first, &only_multiply(&second, &d(".5")).unwrap()).unwrap();
        assert_eq!(only_subtract(&nominal, &downside).unwrap(), d(worst_return));
    }
}
