use super::*;
use crate::{Constraints, TransactionCostConstraint};

fn d(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn selected(ids: &[OnlyInstrumentId]) -> Vec<Selected<'_>> {
    ids.iter()
        .map(|instrument| Selected {
            instrument,
            key: instrument.to_string(),
            basis: d("1"),
        })
        .collect()
}

fn budget(invested: &str, cap: &str) -> Budget {
    Budget::new(&Constraints {
        invested_weight: d(invested),
        max_weight: d(cap),
        min_cash_weight: d("0"),
    })
    .unwrap()
}

fn rate(id: &OnlyInstrumentId, buy: &str, sell: &str) -> (OnlyInstrumentId, TradeCostRate) {
    (
        id.clone(),
        TradeCostRate {
            buy_rate: d(buy),
            sell_rate: d(sell),
        },
    )
}

#[test]
fn cheapest_origin_minimizes_cost_and_turnover_in_both_directions() {
    let ids = ["A.X", "B.X"].map(|id| id.parse().unwrap());
    let selected = selected(&ids);
    for (current, cash, invested, fees, max_cost, max_turnover, expected) in [
        (
            vec![],
            "1",
            "1",
            [rate(&ids[0], ".03", "0"), rate(&ids[1], ".01", "0")],
            ".01",
            "1",
            ["0", "1"],
        ),
        (
            ids.iter().cloned().map(|id| (id, d(".5"))).collect(),
            "0",
            ".6",
            [rate(&ids[0], "0", ".01"), rate(&ids[1], "0", ".03")],
            ".004",
            ".4",
            [".1", ".5"],
        ),
    ] {
        let limits = TradeLimits::new(
            &selected,
            &TradeConstraints {
                current_weights: &current,
                current_cash_weight: &d(cash),
                transaction_cost: Some(TransactionCostConstraint {
                    max_cost: &d(max_cost),
                    rates: &fees,
                }),
                liquidity: None,
                max_gross_turnover: Some(&d(max_turnover)),
            },
        )
        .unwrap();
        let PreparedTrade::Variable(weights) = limits.prepare(&budget(invested, "1")).unwrap()
        else {
            panic!("expected a linear model with active trading constraints");
        };
        let origin = weights
            .aggregate(&weights.starting.weights, &d("1"))
            .unwrap();
        assert_eq!(origin, expected.map(d));
        let totals = limits.totals(&origin, &d("1")).unwrap();
        assert_eq!(totals.cost, d(max_cost));
        assert_eq!(totals.turnover, d(max_turnover));
        assert_eq!(weights.cost_slack, Some(d("0")));
        assert_eq!(weights.turnover_slack, Some(d("0")));
    }
}

#[test]
fn fee_priority_precedes_remainders_on_each_side() {
    let ids = ["A.X", "B.X", "C.X", "D.X"].map(|id| id.parse().unwrap());
    let selected = selected(&ids);
    let current = [(ids[0].clone(), d("1e-12")), (ids[1].clone(), d("1e-12"))];
    let rates = [
        rate(&ids[0], "0", ".2"),
        rate(&ids[1], "0", ".1"),
        rate(&ids[2], ".3", "0"),
        rate(&ids[3], ".1", "0"),
    ];
    let limits = TradeLimits::new(
        &selected,
        &TradeConstraints {
            current_weights: &current,
            current_cash_weight: &d(".999999999998"),
            transaction_cost: Some(TransactionCostConstraint {
                max_cost: &d("3.8e-13"),
                rates: &rates,
            }),
            liquidity: None,
            max_gross_turnover: None,
        },
    )
    .unwrap();
    let budget = budget("2e-12", "1e-12");
    let PreparedTrade::Variable(weights) = limits.prepare(&budget).unwrap() else {
        panic!("expected a linear model with both tranches");
    };
    assert_eq!(weights.assets, [0, 1, 3, 2]);
    let numerators = ["4e-12", "6e-12", "4e-12", "6e-12"].map(d);
    let denominator = d("10");
    let continuous = weights.aggregate(&numerators, &denominator).unwrap();
    assert_eq!(
        limits.totals(&continuous, &denominator).unwrap().cost,
        d("3.8e-12"),
    );
    let (_, published) = weights
        .publish(&selected, &budget, &numerators, &denominator)
        .unwrap();
    assert_eq!(published, ["1e-12", "0", "0", "1e-12"].map(d));
    limits.verify(&published, &d("1"), &budget).unwrap();
    assert_eq!(limits.totals(&published, &d("1")).unwrap().cost, d("2e-13"));
}

#[test]
fn equal_fee_rates_break_ties_by_remainder_then_instrument() {
    let ids = ["A.X", "B.X", "C.X", "D.X"].map(|id| id.parse().unwrap());
    let selected = selected(&ids);
    let current = [(ids[0].clone(), d("1e-12")), (ids[1].clone(), d("1e-12"))];
    let rates = ids.each_ref().map(|id| rate(id, ".1", ".2"));
    let limits = TradeLimits::new(
        &selected,
        &TradeConstraints {
            current_weights: &current,
            current_cash_weight: &d(".999999999998"),
            transaction_cost: Some(TransactionCostConstraint {
                max_cost: &d("3e-13"),
                rates: &rates,
            }),
            liquidity: None,
            max_gross_turnover: None,
        },
    )
    .unwrap();
    let budget = budget("2e-12", "1e-12");
    let PreparedTrade::Variable(weights) = limits.prepare(&budget).unwrap() else {
        panic!("expected a linear model with two tranches per group");
    };
    assert_eq!(weights.assets, [0, 1, 2, 3]);
    for (numerators, expected) in [
        (
            ["4e-12", "6e-12", "4e-12", "6e-12"],
            ["0", "1e-12", "0", "1e-12"],
        ),
        (["5e-12"; 4], ["1e-12", "0", "1e-12", "0"]),
    ] {
        let (_, published) = weights
            .publish(&selected, &budget, &numerators.map(d), &d("10"))
            .unwrap();
        assert_eq!(published, expected.map(d));
        limits.verify(&published, &d("1"), &budget).unwrap();
        assert_eq!(limits.totals(&published, &d("1")).unwrap().cost, d("3e-13"));
    }
}

#[test]
fn publication_verifies_the_original_assets_and_each_active_hard_limit() {
    let ids = ["A.X", "B.X", "C.X"].map(|id| id.parse().unwrap());
    let selected = selected(&ids[..2]);
    let current = [
        (ids[0].clone(), d(".5")),
        (ids[1].clone(), d(".1")),
        (ids[2].clone(), d(".3")),
    ];
    let rates = [
        rate(&ids[0], "0", ".01"),
        rate(&ids[1], ".02", "0"),
        rate(&ids[2], "0", ".03"),
    ];
    let liquidity = [(&ids[0], "1"), (&ids[1], ".22"), (&ids[2], "1")].map(|(id, buy)| {
        (
            id.clone(),
            TradeLiquidityLimit {
                buy_limit: d(buy),
                sell_limit: d("1"),
            },
        )
    });
    let mut wide_liquidity = liquidity.clone();
    wide_liquidity[1].1.buy_limit = d("1");
    let cost = TransactionCostConstraint {
        max_cost: &d(".0136"),
        rates: &rates,
    };
    let turnover = d(".54");
    let budget = budget(".8", ".6");
    for (transaction_cost, liquidity, max_gross_turnover, message) in [
        (Some(cost), None, None, "transaction cost exceeds"),
        (
            None,
            Some(liquidity.as_slice()),
            None,
            "directional liquidity",
        ),
        (
            None,
            Some(wide_liquidity.as_slice()),
            Some(&turnover),
            "gross turnover exceeds",
        ),
    ] {
        let limits = TradeLimits::new(
            &selected,
            &TradeConstraints {
                current_weights: &current,
                current_cash_weight: &d(".1"),
                transaction_cost,
                liquidity,
                max_gross_turnover,
            },
        )
        .unwrap();
        limits
            .verify(&[".48", ".32"].map(d), &d("1"), &budget)
            .unwrap();
        let error = limits
            .verify(&[".92", ".68"].map(d), &d("2"), &budget)
            .unwrap_err();
        assert!(matches!(error, PortfolioError::Numeric(_)));
        assert!(error.to_string().contains(message), "{error}");
    }
}
