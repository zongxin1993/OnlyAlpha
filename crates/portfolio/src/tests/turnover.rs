use super::*;
use crate::Constraints;
use onlyalpha_domain::identifiers::OnlyInstrumentId;

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn budget(invested: &str, cap: &str) -> Budget {
    Budget::new(&Constraints {
        invested_weight: decimal(invested),
        max_weight: decimal(cap),
        min_cash_weight: decimal("0"),
    })
    .unwrap()
}

fn selected(instruments: &[OnlyInstrumentId]) -> Vec<Selected<'_>> {
    instruments
        .iter()
        .map(|instrument| Selected {
            instrument,
            key: instrument.to_string(),
            basis: decimal("1"),
        })
        .collect()
}

#[test]
fn retaining_first_certifies_the_minimum_and_produces_an_exact_lp_row() {
    let instruments = ["A.X".parse().unwrap(), "B.X".parse().unwrap()];
    let selected = selected(&instruments);
    let current = [
        (instruments[0].clone(), decimal("0.5")),
        (instruments[1].clone(), decimal("0.1")),
        ("C.X".parse().unwrap(), decimal("0.3")),
    ];
    let mut limit = TurnoverConstraint {
        current_weights: &current,
        current_cash_weight: &decimal("0.1"),
        max_gross_turnover: &decimal("0.6"),
    };
    let budget = budget("0.8", "0.6");
    let turnover = Turnover::new(&selected, &limit).unwrap();
    let tranches = turnover.prepare(&budget).unwrap();
    assert_eq!(tranches.assets, [0, 1, 0, 1]);
    assert_eq!(
        tranches.starting.caps,
        ["0.5", "0.1", "0.1", "0.5"].map(decimal)
    );
    assert_eq!(
        tranches.starting.weights,
        ["0.5", "0.1", "0.1", "0.1"].map(decimal)
    );
    assert_eq!(tranches.starting.anchor, 3);
    let (coefficients, bounds) = tranches.constraints(4).unwrap();
    assert_eq!(
        coefficients.last().unwrap(),
        &["2", "2", "0", "0"].map(decimal)
    );
    assert_eq!(bounds.last().unwrap(), &decimal("0.1"));

    let tighter = decimal("0.499999999999");
    limit.max_gross_turnover = &tighter;
    assert!(matches!(
        Turnover::new(&selected, &limit).unwrap().prepare(&budget),
        Err(PortfolioError::Infeasible(_))
    ));
}

#[test]
fn original_asset_verification_rejects_excess_turnover_at_the_correct_cash_budget() {
    let turnover = Turnover {
        current: ["0.5", "0.1"].map(decimal).to_vec(),
        total_current: decimal("0.9"),
        excluded_current: decimal("0.3"),
        limit: decimal("0.6"),
    };
    let budget = budget("0.8", "0.6");
    let denominator = decimal("2");
    turnover
        .verify(&["0.9", "0.7"].map(decimal), &denominator, &budget)
        .unwrap();

    // 组合本身可行，但买卖量为 0.1 + 0.3 + 0.3。
    let error = turnover
        .verify(&["0.4", "0.4"].map(decimal), &decimal("1"), &budget)
        .unwrap_err();
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(
        error.to_string().contains("gross turnover exceeds"),
        "{error}"
    );
}

#[test]
fn half_unit_rounding_preserves_the_hard_limit_and_asset_axis() {
    let instruments = ["A.X".parse().unwrap(), "Z.X".parse().unwrap()];
    let selected = selected(&instruments);
    let turnover = Turnover::new(
        &selected,
        &TurnoverConstraint {
            current_weights: &[(instruments[1].clone(), decimal("1"))],
            current_cash_weight: &decimal("0"),
            max_gross_turnover: &decimal("1e-12"),
        },
    )
    .unwrap();
    let budget = budget("1", "1");
    let tranches = turnover.prepare(&budget).unwrap();
    assert_eq!(tranches.assets, [1, 0]);
    let denominator = decimal("2");
    let optimum = ["1.999999999999", "1e-12"].map(decimal);
    let continuous = tranches.aggregate(&optimum).unwrap();
    assert_eq!(continuous, ["1e-12", "1.999999999999"].map(decimal));
    turnover.verify(&continuous, &denominator, &budget).unwrap();

    let (allocation, weights) = tranches
        .publish(&selected, &budget, &optimum, &denominator)
        .unwrap();
    assert_eq!(weights, ["0", "1"].map(decimal));
    assert_eq!(allocation.weights, [(instruments[1].clone(), decimal("1"))]);
    assert_eq!(allocation.cash_weight, decimal("0"));
    turnover.verify(&weights, &decimal("1"), &budget).unwrap();
}

#[test]
fn group_rounding_uses_original_remainders_and_resolves_ties_by_axis_order() {
    assert_eq!(
        round_group(&["4", "4", "1"].map(decimal), &decimal("10"), true).unwrap(),
        ["1", "0", "0"].map(decimal),
    );
    assert_eq!(
        round_group(&["4", "9", "9"].map(decimal), &decimal("10"), false).unwrap(),
        ["0", "1", "1"].map(decimal),
    );
}
