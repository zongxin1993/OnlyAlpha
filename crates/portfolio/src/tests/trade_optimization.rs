use crate::{
    Allocation, Candidate, Constraints, OptimizationObjective, PortfolioError,
    RobustReturnEstimate, Selection, TradeConstraints, TradeCostRate, TradeLiquidityLimit,
    TransactionCostConstraint, optimize_with_trade_constraints,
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
        .map(|(rank, id)| Candidate {
            instrument: id.parse().unwrap(),
            score: Some(d(&(ids.len() - rank).to_string())),
        })
        .collect()
}

fn weights(rows: &[(&str, &str)]) -> Vec<(OnlyInstrumentId, OnlyDecimal)> {
    rows.iter()
        .map(|(id, weight)| (id.parse().unwrap(), d(weight)))
        .collect()
}

fn rates(rows: &[(&str, &str, &str)]) -> Vec<(OnlyInstrumentId, TradeCostRate)> {
    rows.iter()
        .map(|(id, buy, sell)| {
            (
                id.parse().unwrap(),
                TradeCostRate {
                    buy_rate: d(buy),
                    sell_rate: d(sell),
                },
            )
        })
        .collect()
}

fn liquidity(rows: &[(&str, &str, &str)]) -> Vec<(OnlyInstrumentId, TradeLiquidityLimit)> {
    rows.iter()
        .map(|(id, buy, sell)| {
            (
                id.parse().unwrap(),
                TradeLiquidityLimit {
                    buy_limit: d(buy),
                    sell_limit: d(sell),
                },
            )
        })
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

fn budget(invested: &str, cap: &str, min_cash: &str) -> Constraints {
    Constraints {
        invested_weight: d(invested),
        max_weight: d(cap),
        min_cash_weight: d(min_cash),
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

    fn constraints(&self) -> TradeConstraints<'_> {
        TradeConstraints {
            current_weights: &self.weights,
            current_cash_weight: &self.cash,
            max_gross_turnover: None,
            transaction_cost: None,
            liquidity: None,
        }
    }
}

struct PreferB {
    axis: [OnlyInstrumentId; 2],
    losses: [Vec<OnlyDecimal>; 1],
    model: Vec<RobustReturnEstimate>,
    confidence: OnlyDecimal,
    uncertainty: OnlyDecimal,
}

impl PreferB {
    fn new() -> Self {
        Self {
            axis: ["A.X".parse().unwrap(), "B.X".parse().unwrap()],
            losses: [vec![d("1"), d("0")]],
            model: estimates(&[("A.X", "0", "0"), ("B.X", "1", "0")]),
            confidence: d("0.75"),
            uncertainty: d("0"),
        }
    }

    fn objectives(&self) -> [OptimizationObjective<'_>; 2] {
        [
            OptimizationObjective::MinimumCvar {
                instruments: &self.axis,
                scenario_losses: &self.losses,
                confidence: &self.confidence,
            },
            OptimizationObjective::RobustMaximumReturn {
                estimates: &self.model,
                uncertainty_budget: &self.uncertainty,
            },
        ]
    }
}

fn cost<'a>(
    rates: &'a [(OnlyInstrumentId, TradeCostRate)],
    max_cost: &'a OnlyDecimal,
) -> TransactionCostConstraint<'a> {
    TransactionCostConstraint { max_cost, rates }
}

// 按公开目标表与冻结旧仓的差额独立复算各原标的的双向交易。
fn trade(
    id: &OnlyInstrumentId,
    snapshot: &Snapshot,
    target: &Allocation,
) -> (OnlyDecimal, OnlyDecimal) {
    let zero = d("0");
    let old = snapshot
        .weights
        .iter()
        .find(|(asset, _)| asset == id)
        .map_or(&zero, |(_, weight)| weight);
    let new = target
        .weights
        .iter()
        .find(|(asset, _)| asset == id)
        .map_or(&zero, |(_, weight)| weight);
    if new >= old {
        (only_subtract(new, old).unwrap(), d("0"))
    } else {
        (d("0"), only_subtract(old, new).unwrap())
    }
}

fn transaction_cost(
    snapshot: &Snapshot,
    target: &Allocation,
    rates: &[(OnlyInstrumentId, TradeCostRate)],
) -> OnlyDecimal {
    rates.iter().fold(d("0"), |total, (id, rate)| {
        let (buy, sell) = trade(id, snapshot, target);
        let buy_cost = only_multiply(&buy, &rate.buy_rate).unwrap();
        let sell_cost = only_multiply(&sell, &rate.sell_rate).unwrap();
        only_add(&total, &only_add(&buy_cost, &sell_cost).unwrap()).unwrap()
    })
}

fn assert_liquidity(
    snapshot: &Snapshot,
    target: &Allocation,
    caps: &[(OnlyInstrumentId, TradeLiquidityLimit)],
) {
    for (id, limit) in caps {
        let (buy, sell) = trade(id, snapshot, target);
        assert!(
            buy <= limit.buy_limit,
            "{id} buy {buy} exceeds {}",
            limit.buy_limit
        );
        assert!(
            sell <= limit.sell_limit,
            "{id} sell {sell} exceeds {}",
            limit.sell_limit
        );
    }
}

fn gross_turnover(snapshot: &Snapshot, target: &Allocation) -> OnlyDecimal {
    let ids: std::collections::HashSet<_> = snapshot
        .weights
        .iter()
        .chain(&target.weights)
        .map(|(id, _)| id)
        .collect();
    ids.into_iter().fold(d("0"), |total, id| {
        let (buy, sell) = trade(id, snapshot, target);
        only_add(&total, &only_add(&buy, &sell).unwrap()).unwrap()
    })
}

#[test]
fn both_objectives_charge_for_a_holding_absent_from_candidates() {
    let candidates = candidates(&["B.X", "A.X"]);
    let snapshot = Snapshot::new(&[("A.X", "0.5"), ("B.X", "0.1"), ("C.X", "0.3")], "0.1");
    let rates = rates(&[
        ("A.X", "0", "0.01"),
        ("B.X", "0.02", "0"),
        ("C.X", "0", "0.03"),
    ]);
    let maximum = d("0.0145");
    for objective in PreferB::new().objectives() {
        let result = optimize_with_trade_constraints(
            &candidates,
            Selection::All,
            objective,
            &budget("0.8", "0.6", "0.2"),
            &TradeConstraints {
                transaction_cost: Some(cost(&rates, &maximum)),
                ..snapshot.constraints()
            },
        )
        .unwrap();
        // A 卖出 .05 费用 .0005，B 买入 .25 费用 .005，C 清仓费用 .009。
        assert_eq!(
            result,
            allocation(&[("A.X", "0.45"), ("B.X", "0.35")], "0.2")
        );
        assert_eq!(transaction_cost(&snapshot, &result, &rates), maximum);
    }
}

#[test]
fn both_objectives_apply_directional_caps_to_old_holdings_and_new_purchases() {
    let rows = candidates(&["B.X", "A.X", "C.X"]);
    let snapshot = Snapshot::new(&[("A.X", "0.5"), ("B.X", "0.1"), ("C.X", "0.3")], "0.1");
    let rates = rates(&[
        ("A.X", "0", "0.01"),
        ("B.X", "0.02", "0"),
        ("C.X", "0", "0.03"),
    ]);
    let maximum = d("0.0145");
    let caps = liquidity(&[
        ("A.X", "1", "0.6"),
        ("B.X", "0.35", "1"),
        ("C.X", "1", "0.3"),
    ]);
    let tight_buy = liquidity(&[
        ("A.X", "1", "0.6"),
        ("B.X", "0.20", "1"),
        ("C.X", "1", "0.3"),
    ]);
    let tight_exit = liquidity(&[
        ("A.X", "1", "0.6"),
        ("B.X", "0.35", "1"),
        ("C.X", "1", "0.299999999999"),
    ]);
    for objective in PreferB::new().objectives() {
        let optimize = |caps: &[(OnlyInstrumentId, TradeLiquidityLimit)]| {
            optimize_with_trade_constraints(
                &rows,
                Selection::TopK(2),
                objective,
                &budget("0.8", "0.6", "0.2"),
                &TradeConstraints {
                    max_gross_turnover: Some(&d("0.6")),
                    transaction_cost: Some(cost(&rates, &maximum)),
                    liquidity: Some(caps),
                    ..snapshot.constraints()
                },
            )
        };

        let output = optimize(&caps).unwrap();
        assert_eq!(
            output,
            allocation(&[("A.X", "0.45"), ("B.X", "0.35")], "0.2")
        );
        assert_liquidity(&snapshot, &output, &caps);
        assert_eq!(transaction_cost(&snapshot, &output, &rates), maximum);
        assert_eq!(gross_turnover(&snapshot, &output), d("0.6"));

        let output = optimize(&tight_buy).unwrap();
        assert_eq!(output, allocation(&[("A.X", "0.5"), ("B.X", "0.3")], "0.2"));
        assert_liquidity(&snapshot, &output, &tight_buy);
        assert_eq!(transaction_cost(&snapshot, &output, &rates), d("0.013"));
        assert_eq!(gross_turnover(&snapshot, &output), d("0.5"));

        assert!(matches!(
            optimize(&tight_exit),
            Err(PortfolioError::Infeasible(_))
        ));
    }
}

#[test]
fn both_objectives_apply_turnover_with_each_other_enabled_constraint() {
    let rows = candidates(&["B.X", "A.X", "C.X"]);
    let snapshot = Snapshot::new(&[("A.X", "0.5"), ("B.X", "0.1"), ("C.X", "0.3")], "0.1");
    let rates = rates(&[
        ("A.X", "0", "0.01"),
        ("B.X", "0.02", "0"),
        ("C.X", "0", "0.03"),
    ]);
    let fee_budget = d("0.0145");
    let caps = liquidity(&[
        ("A.X", "1", "0.6"),
        ("B.X", "0.35", "1"),
        ("C.X", "1", "0.3"),
    ]);
    let turnover_limit = d("0.54");
    for objective in PreferB::new().objectives() {
        for (with_cost, with_liquidity) in [(true, true), (true, false), (false, true)] {
            let output = optimize_with_trade_constraints(
                &rows,
                Selection::TopK(2),
                objective,
                &budget("0.8", "0.6", "0.2"),
                &TradeConstraints {
                    max_gross_turnover: Some(&turnover_limit),
                    transaction_cost: with_cost.then(|| cost(&rates, &fee_budget)),
                    liquidity: with_liquidity.then_some(caps.as_slice()),
                    ..snapshot.constraints()
                },
            )
            .unwrap();
            assert_eq!(
                output,
                allocation(&[("A.X", "0.48"), ("B.X", "0.32")], "0.2")
            );
            assert_eq!(gross_turnover(&snapshot, &output), turnover_limit);
            if with_cost {
                assert_eq!(transaction_cost(&snapshot, &output, &rates), d("0.0136"));
            }
            if with_liquidity {
                assert_liquidity(&snapshot, &output, &caps);
            }
        }
    }
}

#[test]
fn cost_and_liquidity_can_be_individually_feasible_but_jointly_infeasible() {
    let rows = candidates(&["A.X", "B.X"]);
    let snapshot = Snapshot::new(&[], "1");
    let rates = rates(&[("A.X", "0.01", "0"), ("B.X", "0.03", "0")]);
    let caps = liquidity(&[("A.X", "0.3", "1"), ("B.X", "0.8", "1")]);
    for objective in PreferB::new().objectives() {
        let optimize = |input: TradeConstraints<'_>| {
            optimize_with_trade_constraints(
                &rows,
                Selection::All,
                objective,
                &budget("0.8", "1", "0.2"),
                &input,
            )
        };
        let fees_only = optimize(TradeConstraints {
            transaction_cost: Some(cost(&rates, &d("0.008"))),
            ..snapshot.constraints()
        })
        .unwrap();
        assert_eq!(fees_only, allocation(&[("A.X", "0.8")], "0.2"));
        let liquidity_only = optimize(TradeConstraints {
            liquidity: Some(&caps),
            ..snapshot.constraints()
        })
        .unwrap();
        assert_eq!(liquidity_only, allocation(&[("B.X", "0.8")], "0.2"));
        assert_liquidity(&snapshot, &liquidity_only, &caps);

        // 至少买入 .5 的 B，即使其余全买 A 仍需要 .018。
        for below_minimum in ["0.008", "0.017999999999999999999999"] {
            assert!(matches!(
                optimize(TradeConstraints {
                    transaction_cost: Some(cost(&rates, &d(below_minimum))),
                    liquidity: Some(&caps),
                    ..snapshot.constraints()
                }),
                Err(PortfolioError::Infeasible(_))
            ));
        }
        let output = optimize(TradeConstraints {
            transaction_cost: Some(cost(&rates, &d("0.018"))),
            liquidity: Some(&caps),
            ..snapshot.constraints()
        })
        .unwrap();
        assert_eq!(output, allocation(&[("A.X", "0.3"), ("B.X", "0.5")], "0.2"));
        assert_eq!(transaction_cost(&snapshot, &output, &rates), d("0.018"));
        assert_liquidity(&snapshot, &output, &caps);
    }
}

#[test]
fn fee_limited_opening_and_trimming_start_from_the_cheapest_trades() {
    let rows = candidates(&["A.X", "B.X"]);
    let opening = Snapshot::new(&[], "1");
    let buy_rates = rates(&[("A.X", "0.03", "0"), ("B.X", "0.01", "0")]);
    let trimming = Snapshot::new(&[("A.X", "0.5"), ("B.X", "0.5")], "0");
    let sell_rates = rates(&[("A.X", "0", "0.01"), ("B.X", "0", "0.03")]);
    for objective in PreferB::new().objectives() {
        let output = optimize_with_trade_constraints(
            &rows,
            Selection::All,
            objective,
            &budget("1", "1", "0"),
            &TradeConstraints {
                transaction_cost: Some(cost(&buy_rates, &d("0.01"))),
                ..opening.constraints()
            },
        )
        .unwrap();
        assert_eq!(output, allocation(&[("B.X", "1")], "0"));
        assert_eq!(transaction_cost(&opening, &output, &buy_rates), d("0.01"));
        let output = optimize_with_trade_constraints(
            &rows,
            Selection::All,
            objective,
            &budget("0.6", "1", "0.4"),
            &TradeConstraints {
                transaction_cost: Some(cost(&sell_rates, &d("0.004"))),
                ..trimming.constraints()
            },
        )
        .unwrap();
        assert_eq!(output, allocation(&[("A.X", "0.1"), ("B.X", "0.5")], "0.4"));
        assert_eq!(
            transaction_cost(&trimming, &output, &sell_rates),
            d("0.004")
        );
        assert_eq!(gross_turnover(&trimming, &output), d("0.4"));
    }
}

#[test]
fn tight_buy_fee_budget_keeps_the_extra_unit_away_from_the_costly_asset() {
    let rows = candidates(&["A.X", "B.X"]);
    let snapshot = Snapshot::new(&[], "1");
    let rates = rates(&[("A.X", "0", "0"), ("B.X", "0.03", "0")]);
    let model = estimates(&[("A.X", "0", "2"), ("B.X", "0", "1")]);
    let output = optimize_with_trade_constraints(
        &rows,
        Selection::All,
        OptimizationObjective::RobustMaximumReturn {
            estimates: &model,
            uncertainty_budget: &d("1"),
        },
        &budget("1", "1", "0"),
        &TradeConstraints {
            transaction_cost: Some(cost(&rates, &d("0.02"))),
            ..snapshot.constraints()
        },
    )
    .unwrap();
    // 连续解平衡 2A=B。多给 B 一单位时费用为 .02000000000001。
    assert_eq!(
        output,
        allocation(&[("A.X", "0.333333333334"), ("B.X", "0.666666666666")], "0")
    );
    assert_eq!(
        transaction_cost(&snapshot, &output, &rates),
        d("0.01999999999998")
    );
}

#[test]
fn tight_sell_fee_budget_rounds_up_the_position_with_the_higher_sell_rate() {
    let rows = candidates(&["A.X", "B.X"]);
    let snapshot = Snapshot::new(&[("A.X", "0.5"), ("B.X", "0.5")], "0");
    let rates = rates(&[("A.X", "0", "0.1"), ("B.X", "0", "0.01")]);
    let caps = liquidity(&[("A.X", "0", "1"), ("B.X", "0", "1")]);
    for objective in PreferB::new().objectives() {
        let output = optimize_with_trade_constraints(
            &rows,
            Selection::All,
            objective,
            &budget("0.8", "0.5", "0.2"),
            &TradeConstraints {
                transaction_cost: Some(cost(&rates, &d("0.010999999999964"))),
                liquidity: Some(&caps),
                ..snapshot.constraints()
            },
        )
        .unwrap();
        // 连续 A=.4000000000004。若量化为 (.4,.4)，费用为 .011，高于上限。
        assert_eq!(
            output,
            allocation(
                &[("A.X", "0.400000000001"), ("B.X", "0.399999999999")],
                "0.2"
            )
        );
        assert_eq!(
            transaction_cost(&snapshot, &output, &rates),
            d("0.01099999999991")
        );
        assert_eq!(gross_turnover(&snapshot, &output), d("0.2"));
        assert_liquidity(&snapshot, &output, &caps);
    }
}

#[test]
fn fee_safe_rounding_still_rejects_an_excess_robust_objective_gap() {
    let rows = candidates(&["A.X", "B.X"]);
    let snapshot = Snapshot::new(&[], "1");
    let rates = rates(&[("A.X", "0", "0"), ("B.X", "0.03", "0")]);
    let model = estimates(&[("A.X", "0", "2"), ("B.X", "0", "1")]);
    let error = optimize_with_trade_constraints(
        &rows,
        Selection::All,
        OptimizationObjective::RobustMaximumReturn {
            estimates: &model,
            uncertainty_budget: &d("1"),
        },
        &budget("0.000000000125", "1", "0.999999999875"),
        &TradeConstraints {
            transaction_cost: Some(cost(&rates, &d("0.0000000000025"))),
            ..snapshot.constraints()
        },
    )
    .unwrap_err();
    // 费用上限使 B 最多为 83 个单位，2A 至少为 84 个单位。
    // 相比连续解的 83⅓ 个单位，目标差超过 2.5e−18。
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(
        error
            .to_string()
            .contains("published robust objective exceeds"),
        "{error}"
    );
}

#[test]
fn both_objectives_optimize_the_whole_portfolio_above_a_nonzero_floor() {
    let rows = candidates(&["A.X", "B.X"]);
    let snapshot = Snapshot::new(&[("A.X", "0.5"), ("B.X", "0.2")], "0.3");
    let rates = rates(&[("A.X", "0.10", "0.05"), ("B.X", "0.05", "0")]);
    let caps = liquidity(&[("A.X", "1", "0.1"), ("B.X", "1", "1")]);
    let model = PreferB {
        model: estimates(&[("A.X", "0", "1"), ("B.X", "1", "0")]),
        uncertainty: d("1"),
        ..PreferB::new()
    };
    for objective in model.objectives() {
        let output = optimize_with_trade_constraints(
            &rows,
            Selection::All,
            objective,
            &budget("0.8", "0.7", "0.2"),
            &TradeConstraints {
                transaction_cost: Some(cost(&rates, &d("0.015"))),
                liquidity: Some(&caps),
                ..snapshot.constraints()
            },
        )
        .unwrap();
        // 底仓 .4 加入 LP 后有 .4 的剩余投资额。最优解在 A 的卖出上限处。
        assert_eq!(output, allocation(&[("A.X", "0.4"), ("B.X", "0.4")], "0.2"));
        assert_eq!(transaction_cost(&snapshot, &output, &rates), d("0.015"));
        assert_eq!(gross_turnover(&snapshot, &output), d("0.3"));
        assert_liquidity(&snapshot, &output, &caps);
        let a = &output.weights[0].1;
        let b = &output.weights[1].1;
        match objective {
            OptimizationObjective::MinimumCvar { .. } => assert_eq!(a, &d("0.4")),
            OptimizationObjective::RobustMaximumReturn { .. } => {
                assert_eq!(only_subtract(b, a).unwrap(), d("0"));
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn reordering_candidates_constraints_and_model_rows_keeps_targets_unchanged() {
    let rows = candidates(&["B.X", "A.X", "C.X"]);
    let reversed = rows.iter().rev().cloned().collect::<Vec<_>>();
    let snapshots = [
        Snapshot::new(&[("A.X", "0.5"), ("B.X", "0.1"), ("C.X", "0.3")], "0.1"),
        Snapshot::new(&[("C.X", "0.30"), ("B.X", "1e-1"), ("A.X", "0.50")], "0.10"),
    ];
    let fees = [
        rates(&[
            ("A.X", "0", "0.01"),
            ("B.X", "0.02", "0"),
            ("C.X", "0", "0.03"),
        ]),
        rates(&[
            ("B.X", "2e-2", "0.0"),
            ("C.X", "0.00", "3e-2"),
            ("A.X", "0", "0.010"),
        ]),
    ];
    let caps = [
        liquidity(&[
            ("A.X", "1", "0.6"),
            ("B.X", "0.35", "1"),
            ("C.X", "1", "0.3"),
        ]),
        liquidity(&[
            ("C.X", "1.0", "3e-1"),
            ("A.X", "1.00", "0.60"),
            ("B.X", "0.350", "1"),
        ]),
    ];
    let model = PreferB::new();
    let permuted = PreferB {
        axis: ["B.X".parse().unwrap(), "A.X".parse().unwrap()],
        losses: [vec![d("0.00"), d("1.0")]],
        model: estimates(&[("B.X", "1.0", "0.00"), ("A.X", "0.0", "0")]),
        ..PreferB::new()
    };
    for (index, (rows, model)) in [(&rows, &model), (&reversed, &permuted)]
        .into_iter()
        .enumerate()
    {
        for objective in model.objectives() {
            let output = optimize_with_trade_constraints(
                rows,
                Selection::TopK(2),
                objective,
                &budget("0.8", "0.6", "0.2"),
                &TradeConstraints {
                    max_gross_turnover: Some(&d("0.60")),
                    transaction_cost: Some(cost(&fees[index], &d("0.01450"))),
                    liquidity: Some(&caps[index]),
                    ..snapshots[index].constraints()
                },
            )
            .unwrap();
            assert_eq!(
                output,
                allocation(&[("A.X", "0.45"), ("B.X", "0.35")], "0.2")
            );
        }
    }
}

#[test]
fn zero_trade_limits_keep_fixed_positions_but_still_require_valid_model_and_cost_inputs() {
    let rows = candidates(&["A.X", "B.X"]);
    let snapshot = Snapshot::new(&[("A.X", "0.35"), ("B.X", "0.25")], "0.4");
    let rates = rates(&[("A.X", "0.1", "0.2"), ("B.X", "0.3", "0.4")]);
    let caps = liquidity(&[("A.X", "0", "0"), ("B.X", "0", "0")]);
    let limits = budget("0.6", "0.5", "0.4");
    let zero = d("0");
    let trade = TradeConstraints {
        max_gross_turnover: Some(&zero),
        transaction_cost: Some(cost(&rates, &zero)),
        liquidity: Some(&caps),
        ..snapshot.constraints()
    };
    let model = PreferB::new();
    for objective in model.objectives() {
        let expected = allocation(&[("A.X", "0.35"), ("B.X", "0.25")], "0.4");
        assert_eq!(
            optimize_with_trade_constraints(&rows, Selection::All, objective, &limits, &trade),
            Ok(expected)
        );
        assert!(matches!(
            optimize_with_trade_constraints(
                &rows,
                Selection::All,
                objective,
                &limits,
                &TradeConstraints {
                    transaction_cost: Some(cost(&rates[..1], &zero)),
                    ..trade
                },
            ),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
    let invalid_model = PreferB {
        confidence: d("1"),
        uncertainty: d("3"),
        ..PreferB::new()
    };
    for objective in invalid_model.objectives() {
        assert!(matches!(
            optimize_with_trade_constraints(&rows, Selection::All, objective, &limits, &trade),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
}

#[test]
fn only_feasible_grid_assets_can_receive_one_investment_unit() {
    let rows = candidates(&["A.X", "B.X"]);
    let snapshot = Snapshot::new(&[], "1");
    let caps = liquidity(&[("A.X", "1e-12", "0"), ("B.X", "0", "0")]);
    let nonzero_rates = rates(&[("A.X", "1e-24", "0"), ("B.X", "0", "0")]);
    let zero_rates = rates(&[("A.X", "0", "0"), ("B.X", "0", "0")]);
    let investment = budget("1e-12", "1", "0.999999999999");
    let target = allocation(&[("A.X", "1e-12")], "0.999999999999");
    for objective in PreferB::new().objectives() {
        for (rates, maximum) in [(&zero_rates, "0"), (&nonzero_rates, "1e-24")] {
            let output = optimize_with_trade_constraints(
                &rows,
                Selection::All,
                objective,
                &investment,
                &TradeConstraints {
                    transaction_cost: Some(cost(rates, &d(maximum))),
                    liquidity: Some(&caps),
                    ..snapshot.constraints()
                },
            )
            .unwrap();
            assert_eq!(output, target);
            assert!(transaction_cost(&snapshot, &output, rates) <= d(maximum));
            assert_liquidity(&snapshot, &output, &caps);
        }
        assert_eq!(
            transaction_cost(&snapshot, &target, &nonzero_rates),
            d("1e-36")
        );
        assert!(matches!(
            optimize_with_trade_constraints(
                &rows,
                Selection::All,
                objective,
                &investment,
                &TradeConstraints {
                    transaction_cost: Some(cost(&nonzero_rates, &d("0"))),
                    liquidity: Some(&caps),
                    ..snapshot.constraints()
                },
            ),
            Err(PortfolioError::Infeasible(_))
        ));
    }
}

#[test]
fn both_objectives_compare_all_feasible_assets_for_one_investment_unit() {
    let rows = candidates(&["A.X", "B.X", "C.X", "D.X"]);
    let snapshot = Snapshot::new(&[], "1");
    let caps = liquidity(&[
        ("A.X", "1e-12", "0"),
        ("B.X", "1e-12", "0"),
        ("C.X", "0", "0"),
        ("D.X", "1e-12", "0"),
    ]);
    let rates = rates(&[
        ("A.X", "0", "0"),
        ("B.X", "0", "0"),
        ("C.X", "0", "0"),
        ("D.X", "1e-24", "0"),
    ]);
    let axis = ["A.X", "B.X", "C.X", "D.X"].map(|id| id.parse().unwrap());
    let losses = [vec![d("3"), d("2"), d("0"), d("1")]];
    let model = estimates(&[
        ("A.X", "0", "0"),
        ("B.X", "1", "0"),
        ("C.X", "3", "0"),
        ("D.X", "2", "0"),
    ]);
    let objectives = [
        OptimizationObjective::MinimumCvar {
            instruments: &axis,
            scenario_losses: &losses,
            confidence: &d("0.75"),
        },
        OptimizationObjective::RobustMaximumReturn {
            estimates: &model,
            uncertainty_budget: &d("0"),
        },
    ];
    let investment = budget("1e-12", "1", "0.999999999999");
    for objective in objectives {
        // C 最优但不能买入。费用预算为零时 B 胜过同样可行的 A。
        // 放宽费用预算后，D 以可支付的 1e−36 费用胜过 B。
        for (maximum, winner, expected_cost) in [("0", "B.X", "0"), ("1e-24", "D.X", "1e-36")] {
            let output = optimize_with_trade_constraints(
                &rows,
                Selection::All,
                objective,
                &investment,
                &TradeConstraints {
                    transaction_cost: Some(cost(&rates, &d(maximum))),
                    liquidity: Some(&caps),
                    ..snapshot.constraints()
                },
            )
            .unwrap();
            assert_eq!(output, allocation(&[(winner, "1e-12")], "0.999999999999"));
            assert_eq!(
                transaction_cost(&snapshot, &output, &rates),
                d(expected_cost)
            );
            assert_liquidity(&snapshot, &output, &caps);
        }
    }
}

#[test]
fn fully_used_directional_capacities_fix_the_target() {
    let rows = candidates(&["A.X", "B.X"]);
    let snapshot = Snapshot::new(&[("A.X", "0.4")], "0.6");
    let caps = liquidity(&[("A.X", "0.1", "0.2"), ("B.X", "0.3", "0")]);
    for objective in PreferB::new().objectives() {
        let output = optimize_with_trade_constraints(
            &rows,
            Selection::All,
            objective,
            &budget("0.8", "1", "0.2"),
            &TradeConstraints {
                liquidity: Some(&caps),
                ..snapshot.constraints()
            },
        )
        .unwrap();
        assert_eq!(output, allocation(&[("A.X", "0.5"), ("B.X", "0.3")], "0.2"));
        assert_liquidity(&snapshot, &output, &caps);
    }
}

fn assert_invalid(result: Result<Allocation, PortfolioError>, case: &str) {
    assert!(
        matches!(result, Err(PortfolioError::InvalidInput(_))),
        "{case}: {result:?}"
    );
}

#[test]
fn fee_and_liquidity_rows_must_independently_cover_the_exact_asset_union() {
    let rows = candidates(&["A.X"]);
    let snapshot = Snapshot::new(&[("C.X", "0.5")], "0.5");
    let model = estimates(&[("A.X", "1", "0")]);
    let objective = OptimizationObjective::RobustMaximumReturn {
        estimates: &model,
        uncertainty_budget: &d("0"),
    };
    let valid_cap = liquidity(&[("A.X", "1", "1"), ("C.X", "1", "1")]);
    let valid_rates = rates(&[("A.X", "0", "0"), ("C.X", "0", "0")]);
    let maximum = d("0.5");
    let optimize = |input: TradeConstraints<'_>| {
        optimize_with_trade_constraints(
            &rows,
            Selection::All,
            objective,
            &budget("0.5", "1", "0.5"),
            &input,
        )
    };
    let valid = TradeConstraints {
        transaction_cost: Some(cost(&valid_rates, &maximum)),
        liquidity: Some(&valid_cap),
        ..snapshot.constraints()
    };
    assert_eq!(optimize(valid), Ok(allocation(&[("A.X", "0.5")], "0.5")));

    for (case, fee_rows) in [
        ("缺退出费率", rates(&[("A.X", "0", "0")])),
        ("缺入选费率", rates(&[("C.X", "0", "0")])),
        (
            "重复费率标的",
            rates(&[("A.X", "0", "0"), ("C.X", "0", "0"), ("C.X", "0", "0")]),
        ),
        (
            "费率行数正确但标的重复",
            rates(&[("A.X", "0", "0"), ("A.X", "0", "0")]),
        ),
        (
            "无关费率标的",
            rates(&[("A.X", "0", "0"), ("C.X", "0", "0"), ("D.X", "0", "0")]),
        ),
        (
            "无关标的替代退出费率",
            rates(&[("A.X", "0", "0"), ("D.X", "0", "0")]),
        ),
        ("负费率", rates(&[("A.X", "0", "0"), ("C.X", "0", "-0.1")])),
        (
            "超精度费率",
            rates(&[("A.X", "1e-25", "0"), ("C.X", "0", "0")]),
        ),
    ] {
        assert_invalid(
            optimize(TradeConstraints {
                transaction_cost: Some(cost(&fee_rows, &maximum)),
                ..valid
            }),
            case,
        );
    }
    for (case, caps) in [
        ("缺退出流动性", liquidity(&[("A.X", "1", "1")])),
        ("缺入选流动性", liquidity(&[("C.X", "1", "1")])),
        (
            "重复流动性标的",
            liquidity(&[("A.X", "1", "1"), ("C.X", "1", "1"), ("C.X", "1", "1")]),
        ),
        (
            "流动性行数正确但标的重复",
            liquidity(&[("A.X", "1", "1"), ("A.X", "1", "1")]),
        ),
        (
            "无关流动性标的",
            liquidity(&[("A.X", "1", "1"), ("C.X", "1", "1"), ("D.X", "1", "1")]),
        ),
        (
            "无关标的替代退出流动性",
            liquidity(&[("A.X", "1", "1"), ("D.X", "1", "1")]),
        ),
        (
            "负卖出上限",
            liquidity(&[("A.X", "1", "1"), ("C.X", "1", "-0.1")]),
        ),
        (
            "买入上限大于 1",
            liquidity(&[("A.X", "1.000000000001", "1"), ("C.X", "1", "1")]),
        ),
        (
            "超精度流动性",
            liquidity(&[("A.X", "1e-13", "1"), ("C.X", "1", "1")]),
        ),
    ] {
        assert_invalid(
            optimize(TradeConstraints {
                liquidity: Some(&caps),
                ..valid
            }),
            case,
        );
    }

    for (case, budget) in [("负费用预算", "-0.1"), ("费用预算超精度", "1e-25")] {
        assert_invalid(
            optimize(TradeConstraints {
                transaction_cost: Some(cost(&valid_rates, &d(budget))),
                ..valid
            }),
            case,
        );
    }
}

#[test]
fn rejects_invalid_snapshots_and_combinations() {
    let rows = candidates(&["A.X"]);
    let model = estimates(&[("A.X", "1", "0")]);
    let objective = OptimizationObjective::RobustMaximumReturn {
        estimates: &model,
        uncertainty_budget: &d("0"),
    };
    let caps = liquidity(&[("A.X", "1", "1")]);
    let limits = budget("0.5", "1", "0.5");
    let optimize = |input: TradeConstraints<'_>| {
        optimize_with_trade_constraints(&rows, Selection::All, objective, &limits, &input)
    };
    for (case, snapshot) in [
        (
            "重复旧仓",
            Snapshot::new(&[("A.X", "0.3"), ("A.X", "0.3")], "0.4"),
        ),
        ("零旧仓", Snapshot::new(&[("A.X", "0")], "1")),
        ("负旧仓", Snapshot::new(&[("A.X", "-0.2")], "1")),
        (
            "超精度旧仓",
            Snapshot::new(&[("A.X", "0.0000000000001")], "1"),
        ),
        ("现金与持仓不守恒", Snapshot::new(&[("A.X", "0.5")], "0.4")),
        ("负现金", Snapshot::new(&[("A.X", "1")], "-0.1")),
        ("超精度现金", Snapshot::new(&[], "0.9999999999999")),
    ] {
        assert_invalid(
            optimize(TradeConstraints {
                liquidity: Some(&caps),
                ..snapshot.constraints()
            }),
            case,
        );
    }
    let snapshot = Snapshot::new(&[], "1");
    for (case, turnover) in [
        ("换手为负", "-0.1"),
        ("换手上限超范围", "2.000000000001"),
        ("换手超精度", "0.5000000000001"),
    ] {
        assert_invalid(
            optimize(TradeConstraints {
                max_gross_turnover: Some(&d(turnover)),
                liquidity: Some(&caps),
                ..snapshot.constraints()
            }),
            case,
        );
    }
    assert_invalid(optimize(snapshot.constraints()), "未启用任何交易约束");
    assert_invalid(
        optimize(TradeConstraints {
            max_gross_turnover: Some(&d("0.5")),
            ..snapshot.constraints()
        }),
        "仅启用换手约束",
    );
    let valid = TradeConstraints {
        liquidity: Some(&caps),
        ..snapshot.constraints()
    };
    let axis = ["A.X".parse().unwrap()];
    let covariance = [vec![d("1")]];
    assert_invalid(
        optimize_with_trade_constraints(
            &rows,
            Selection::All,
            OptimizationObjective::MinimumVariance {
                instruments: &axis,
                covariance: &covariance,
            },
            &limits,
            &valid,
        ),
        "不支持的目标",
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
            optimize_with_trade_constraints(&rows, selection, objective, &limits, &valid),
            "不支持持仓感知选取",
        );
    }
}
