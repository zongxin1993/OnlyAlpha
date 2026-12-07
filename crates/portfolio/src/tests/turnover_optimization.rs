use crate::{
    Allocation, Candidate, Constraints, OptimizationObjective, PortfolioError,
    RobustReturnEstimate, Selection, TurnoverConstraint, optimize_with_turnover,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
};

fn d(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn candidates(rows: &[(&str, &str)]) -> Vec<Candidate> {
    rows.iter()
        .map(|(id, score)| Candidate {
            instrument: id.parse().unwrap(),
            score: Some(d(score)),
        })
        .collect()
}

fn weights(rows: &[(&str, &str)]) -> Vec<(OnlyInstrumentId, OnlyDecimal)> {
    rows.iter()
        .map(|(id, weight)| (id.parse().unwrap(), d(weight)))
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

fn limits(invested: &str, cap: &str, cash: &str) -> Constraints {
    Constraints {
        invested_weight: d(invested),
        max_weight: d(cap),
        min_cash_weight: d(cash),
    }
}

fn allocation(rows: &[(&str, &str)], cash: &str) -> Allocation {
    Allocation {
        weights: weights(rows),
        cash_weight: d(cash),
    }
}

struct Snapshot {
    weights: Vec<(OnlyInstrumentId, OnlyDecimal)>,
    cash: OnlyDecimal,
}

impl Snapshot {
    fn new(rows: &[(&str, &str)], cash: &str) -> Self {
        Self {
            weights: weights(rows),
            cash: d(cash),
        }
    }

    fn limit<'a>(&'a self, maximum: &'a OnlyDecimal) -> TurnoverConstraint<'a> {
        TurnoverConstraint {
            current_weights: &self.weights,
            current_cash_weight: &self.cash,
            max_gross_turnover: maximum,
        }
    }
}

fn gross_turnover(current: &Snapshot, target: &Allocation) -> OnlyDecimal {
    let mut total = d("0");
    for (id, old_weight) in &current.weights {
        let zero = d("0");
        let new_weight = target
            .weights
            .iter()
            .find(|(asset, _)| asset == id)
            .map_or(&zero, |(_, weight)| weight);
        let difference = if new_weight >= old_weight {
            only_subtract(new_weight, old_weight)
        } else {
            only_subtract(old_weight, new_weight)
        }
        .unwrap();
        total = only_add(&total, &difference).unwrap();
    }
    for (id, new_weight) in &target.weights {
        if !current.weights.iter().any(|(asset, _)| asset == id) {
            total = only_add(&total, new_weight).unwrap();
        }
    }
    total
}

fn assert_invalid(result: Result<Allocation, PortfolioError>, case: &str) {
    assert!(
        matches!(result, Err(PortfolioError::InvalidInput(_))),
        "{case} {result:?}"
    );
}

#[test]
fn both_objectives_count_liquidation_outside_the_selected_assets() {
    let ranked = candidates(&[("C.X", "1"), ("B.X", "3"), ("A.X", "2")]);
    let without_c = candidates(&[("B.X", "3"), ("A.X", "2")]);
    let positions = Snapshot::new(&[("A.X", "0.5"), ("B.X", "0.1"), ("C.X", "0.3")], "0.1");
    let limits = limits("0.8", "0.6", "0.2");
    let model = estimates(&[("B.X", "0.2", "0"), ("A.X", "0.1", "0")]);
    let axis = ["A.X".parse().unwrap(), "B.X".parse().unwrap()];
    let scenarios = [vec![d("1"), d("0")]];
    let objectives = [
        OptimizationObjective::MinimumCvar {
            instruments: &axis,
            scenario_losses: &scenarios,
            confidence: &d("0.75"),
        },
        OptimizationObjective::RobustMaximumReturn {
            estimates: &model,
            uncertainty_budget: &d("0"),
        },
    ];

    for objective in objectives {
        for (candidates, selection) in [(&ranked, Selection::TopK(2)), (&without_c, Selection::All)]
        {
            // T=.6 时卖出 .05 的 A 与 .30 的 C，并买入 .25 的 B。
            for (maximum, a, b) in [("0.6", "0.45", "0.35"), ("0.5", "0.5", "0.3")] {
                let result = optimize_with_turnover(
                    candidates,
                    selection,
                    objective,
                    &limits,
                    &positions.limit(&d(maximum)),
                )
                .unwrap();
                assert_eq!(result, allocation(&[("A.X", a), ("B.X", b)], "0.2"));
                assert_eq!(gross_turnover(&positions, &result), d(maximum));
            }
            assert!(matches!(
                optimize_with_turnover(
                    candidates,
                    selection,
                    objective,
                    &limits,
                    &positions.limit(&d("0.499999999999")),
                ),
                Err(PortfolioError::Infeasible(_))
            ));
        }
    }
}

#[test]
fn opening_from_cash_counts_only_asset_trade_and_proves_an_infeasible_cap() {
    let rows = candidates(&[("A.X", "1")]);
    let estimates = estimates(&[("A.X", "1", "0")]);
    let objective = OptimizationObjective::RobustMaximumReturn {
        estimates: &estimates,
        uncertainty_budget: &d("0"),
    };
    let positions = Snapshot::new(&[], "1");
    let valid_budget = limits("0.8", "1", "0.2");
    let result = optimize_with_turnover(
        &rows,
        Selection::All,
        objective,
        &valid_budget,
        &positions.limit(&d("0.8")),
    )
    .unwrap();
    assert_eq!(result, allocation(&[("A.X", "0.8")], "0.2"));
    assert_eq!(gross_turnover(&positions, &result), d("0.8"));
    assert!(matches!(
        optimize_with_turnover(
            &rows,
            Selection::All,
            objective,
            &valid_budget,
            &positions.limit(&d("0.799999999999")),
        ),
        Err(PortfolioError::Infeasible(_))
    ));
    assert!(matches!(
        optimize_with_turnover(
            &rows,
            Selection::All,
            objective,
            &limits("0.8", "0.7", "0.2"),
            &positions.limit(&d("2")),
        ),
        Err(PortfolioError::Infeasible(_))
    ));
}

#[test]
fn retained_and_new_weights_of_one_asset_face_one_robust_shock() {
    let positions = Snapshot::new(&[("A.X", "0.3"), ("B.X", "0.3")], "0.4");
    let reversed = Snapshot::new(&[("B.X", "3e-1"), ("A.X", "0.3000")], "0.400");
    let rows = candidates(&[("A.X", "1"), ("B.X", "2")]);
    let reversed_rows = candidates(&[("B.X", "2"), ("A.X", "1")]);
    let model = estimates(&[("A.X", "0", "1"), ("B.X", "0.25", "1")]);
    let reversed_model = estimates(&[("B.X", "0.2500", "1.00"), ("A.X", "0.00", "1.0")]);
    let limits = limits("1", "1", "0");

    for (rows, model, snapshot) in [
        (&rows, &model, &positions),
        (&reversed_rows, &reversed_model, &reversed),
    ] {
        let result = optimize_with_turnover(
            rows,
            Selection::All,
            OptimizationObjective::RobustMaximumReturn {
                estimates: model,
                uncertainty_budget: &d("1"),
            },
            &limits,
            &snapshot.limit(&d("4e-1")),
        )
        .unwrap();
        // 两个旧仓各保留 .3。唯一最优点平衡原标的的两项下行暴露，若对分拆量独立施压则 B 会得到 .6。
        assert_eq!(result, allocation(&[("A.X", "0.5"), ("B.X", "0.5")], "0"));
        assert_eq!(gross_turnover(snapshot, &result), d("0.4"));
        let a = &result.weights[0].1;
        let b = &result.weights[1].1;
        let nominal = only_multiply(b, &d("0.25")).unwrap();
        let shock = if a > b { a } else { b };
        assert_eq!(only_subtract(&nominal, shock).unwrap(), d("-0.375"));
    }
}

#[test]
fn cvar_projection_keeps_scenario_and_axis_order_invariant_under_turnover() {
    let positions = Snapshot::new(&[("A.X", "0.8"), ("B.X", "0.2")], "0");
    let reversed_positions = Snapshot::new(&[("B.X", "2e-1"), ("A.X", "0.80")], "0.0");
    let rows = candidates(&[("A.X", "1"), ("B.X", "2")]);
    let reversed_rows = candidates(&[("B.X", "2"), ("A.X", "1")]);
    let axes = [
        ["A.X".parse().unwrap(), "B.X".parse().unwrap()],
        ["B.X".parse().unwrap(), "A.X".parse().unwrap()],
    ];
    let scenarios = [
        [vec![d("1"), d("0")], vec![d("2"), d("0.2")]],
        [vec![d("0.200"), d("2.00")], vec![d("0.0"), d("1.0")]],
    ];
    let limits = limits("1", "0.6", "0");
    for (index, (candidates, snapshot)) in
        [(&rows, &positions), (&reversed_rows, &reversed_positions)]
            .into_iter()
            .enumerate()
    {
        let objective = OptimizationObjective::MinimumCvar {
            instruments: &axes[index],
            scenario_losses: &scenarios[index],
            confidence: &d("0.75"),
        };
        let output = optimize_with_turnover(
            candidates,
            Selection::All,
            objective,
            &limits,
            &snapshot.limit(&d("0.4")),
        )
        .unwrap();
        assert_eq!(output, allocation(&[("A.X", "0.6"), ("B.X", "0.4")], "0"));
        assert_eq!(gross_turnover(snapshot, &output), d("0.4"));
        assert!(matches!(
            optimize_with_turnover(
                candidates,
                Selection::All,
                objective,
                &limits,
                &snapshot.limit(&d("0.399999999999")),
            ),
            Err(PortfolioError::Infeasible(_))
        ));
    }
}

#[test]
fn half_unit_rounding_preserves_turnover_and_checks_the_actual_objective_gap() {
    let rows = candidates(&[("Z.X", "1"), ("A.X", "2")]);
    let model = estimates(&[("A.X", "1", "0"), ("Z.X", "0", "0")]);
    let objective = OptimizationObjective::RobustMaximumReturn {
        estimates: &model,
        uncertainty_budget: &d("0"),
    };
    let quantum = d("1e-12");
    let full = Snapshot::new(&[("Z.X", "1")], "0");
    let output = optimize_with_turnover(
        &rows,
        Selection::All,
        objective,
        &limits("1", "1", "0"),
        &full.limit(&quantum),
    )
    .unwrap();
    // 连续解中 A 和 Z 各有半单位尾差。把尾差给 A 会产生两个单位的双边换手。
    assert_eq!(output, allocation(&[("Z.X", "1")], "0"));
    assert_eq!(gross_turnover(&full, &output), d("0"));

    let tiny = Snapshot::new(&[("Z.X", "2e-12")], "0.999999999998");
    let error = optimize_with_turnover(
        &rows,
        Selection::All,
        objective,
        &limits("2e-12", "1", "0.999999999998"),
        &tiny.limit(&quantum),
    )
    .unwrap_err();
    // 同样的半单位损失在两单位投资额下超出 2e−20 的目标容差。
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(
        error
            .to_string()
            .contains("published robust objective exceeds")
    );
}

#[test]
fn one_unit_compares_only_turnover_feasible_assets_for_both_objectives() {
    let rows = candidates(&[("A.X", "1"), ("Z.X", "2")]);
    let model = estimates(&[("A.X", "1", "0"), ("Z.X", "0", "0")]);
    let axis = ["A.X".parse().unwrap(), "Z.X".parse().unwrap()];
    let scenarios = [vec![d("0"), d("1")]];
    let positions = Snapshot::new(&[("Z.X", "1e-12")], "0.999999999999");
    let limits = limits("1e-12", "1", "0.999999999999");
    for objective in [
        OptimizationObjective::MinimumCvar {
            instruments: &axis,
            scenario_losses: &scenarios,
            confidence: &d("0.75"),
        },
        OptimizationObjective::RobustMaximumReturn {
            estimates: &model,
            uncertainty_budget: &d("0"),
        },
    ] {
        assert_eq!(
            optimize_with_turnover(
                &rows,
                Selection::All,
                objective,
                &limits,
                &positions.limit(&d("1e-12")),
            ),
            Ok(allocation(&[("Z.X", "1e-12")], "0.999999999999"))
        );
        assert_eq!(
            optimize_with_turnover(
                &rows,
                Selection::All,
                objective,
                &limits,
                &positions.limit(&d("2e-12")),
            ),
            Ok(allocation(&[("A.X", "1e-12")], "0.999999999999"))
        );
    }
}

#[test]
fn zero_turnover_preserves_the_whole_frozen_portfolio() {
    let rows = candidates(&[("B.X", "1"), ("A.X", "2")]);
    let model = estimates(&[("A.X", "1", "0"), ("B.X", "0", "0")]);
    let positions = Snapshot::new(
        &[("B.X", "0.456789012346"), ("A.X", "0.123456789012")],
        "0.419754198642",
    );
    let result = optimize_with_turnover(
        &rows,
        Selection::All,
        OptimizationObjective::RobustMaximumReturn {
            estimates: &model,
            uncertainty_budget: &d("0"),
        },
        &limits("0.580245801358", "0.6", "0.4"),
        &positions.limit(&d("0")),
    )
    .unwrap();
    assert_eq!(
        result,
        allocation(
            &[("A.X", "0.123456789012"), ("B.X", "0.456789012346")],
            "0.419754198642"
        )
    );
    assert_eq!(gross_turnover(&positions, &result), d("0"));
}

#[test]
fn rejects_invalid_snapshots_caps_and_unimplemented_solver_combinations() {
    let rows = candidates(&[("A.X", "1")]);
    let model = estimates(&[("A.X", "0.1", "0")]);
    let objective = OptimizationObjective::RobustMaximumReturn {
        estimates: &model,
        uncertainty_budget: &d("0"),
    };
    let limits = limits("0.5", "1", "0");
    for (case, snapshot, cap) in [
        (
            "重复旧仓",
            Snapshot::new(&[("A.X", "0.2"), ("A.X", "0.2")], "0.6"),
            "2",
        ),
        ("零仓位", Snapshot::new(&[("A.X", "0")], "1"), "2"),
        ("负仓位", Snapshot::new(&[("A.X", "-0.5")], "1.5"), "2"),
        ("现金为负", Snapshot::new(&[("A.X", "1")], "-0.1"), "2"),
        ("现金大于 1", Snapshot::new(&[], "1.1"), "2"),
        ("权重和不守恒", Snapshot::new(&[("A.X", "0.2")], "0.7"), "2"),
        (
            "仓位超精度",
            Snapshot::new(&[("A.X", "0.0000000000001")], "0.9999999999999"),
            "2",
        ),
        ("现金超精度", Snapshot::new(&[], "0.9999999999999"), "2"),
        ("换手上限超精度", Snapshot::new(&[], "1"), "0.5000000000001"),
        ("换手上限为负", Snapshot::new(&[], "1"), "-0.1"),
        ("换手上限大于 2", Snapshot::new(&[], "1"), "2.000000000001"),
    ] {
        assert_invalid(
            optimize_with_turnover(
                &rows,
                Selection::All,
                objective,
                &limits,
                &snapshot.limit(&d(cap)),
            ),
            case,
        );
    }

    let snapshot = Snapshot::new(&[], "1");
    let maximum = d("2");
    let axis = ["A.X".parse().unwrap()];
    let covariance = [vec![d("1")]];
    assert_invalid(
        optimize_with_turnover(
            &rows,
            Selection::All,
            OptimizationObjective::MinimumVariance {
                instruments: &axis,
                covariance: &covariance,
            },
            &limits,
            &snapshot.limit(&maximum),
        ),
        "不支持的优化目标",
    );
    for selection in [
        Selection::TopKDropout {
            k: 1,
            max_replacements: 1,
            holdings: &[],
        },
        Selection::RankBuffer {
            k: 1,
            exit_rank: 1,
            holdings: &[],
        },
    ] {
        assert_invalid(
            optimize_with_turnover(
                &rows,
                selection,
                objective,
                &limits,
                &snapshot.limit(&maximum),
            ),
            "不支持的持仓感知选取",
        );
    }
}

#[test]
fn current_holdings_accept_256_and_reject_257_when_all_must_be_sold() {
    let rows = candidates(&[("A.X", "1")]);
    let model = estimates(&[("A.X", "0.1", "0")]);
    let objective = OptimizationObjective::RobustMaximumReturn {
        estimates: &model,
        uncertainty_budget: &d("0"),
    };
    let limits = limits("0.5", "1", "0.5");
    let mut old_weights: Vec<_> = (0..256)
        .map(|index| (format!("I{index}.X").parse().unwrap(), d("0.001")))
        .collect();
    let snapshot = Snapshot {
        weights: old_weights.clone(),
        cash: d("0.744"),
    };
    let output = optimize_with_turnover(
        &rows,
        Selection::All,
        objective,
        &limits,
        &snapshot.limit(&d("0.756")),
    )
    .unwrap();
    assert_eq!(output, allocation(&[("A.X", "0.5")], "0.5"));
    assert_eq!(gross_turnover(&snapshot, &output), d("0.756"));

    old_weights.push(("LAST.X".parse().unwrap(), d("0.001")));
    let oversized = Snapshot {
        weights: old_weights,
        cash: d("0.743"),
    };
    assert_invalid(
        optimize_with_turnover(
            &rows,
            Selection::All,
            objective,
            &limits,
            &oversized.limit(&d("2")),
        ),
        "超过 256 项旧仓",
    );
}
