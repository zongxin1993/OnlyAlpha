use super::*;
use crate::Constraints;

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn decimals<const N: usize>(values: [&str; N]) -> Vec<OnlyDecimal> {
    values.map(decimal).to_vec()
}

fn band(lower: &str, upper: &str) -> WeightBand {
    WeightBand {
        lower: decimal(lower),
        upper: decimal(upper),
    }
}

fn group(members: &[usize], lower: &str, upper: &str) -> ExposureGroup {
    ExposureGroup {
        members: members.to_vec(),
        band: band(lower, upper),
    }
}

fn budget(invested_weight: &str, max_weight: &str) -> Budget {
    Budget::new(&Constraints {
        invested_weight: decimal(invested_weight),
        max_weight: decimal(max_weight),
        min_cash_weight: decimal("0"),
    })
    .unwrap()
}

#[test]
fn feasible_start_supports_both_directions_at_each_group_interior() {
    let prepared = prepare(
        ExposureGeometry {
            assets: vec![
                band("0.05", "0.4"),
                band("0", "0.4"),
                band("0", "0.4"),
                band("0", "0.4"),
            ],
            groups: vec![group(&[0, 1], "0.3", "0.5"), group(&[2, 3], "0.3", "0.5")],
        },
        &budget("0.8", "0.4"),
    )
    .unwrap();
    let PreparedExposure::Variable(weights) = prepared else {
        panic!("the two groups have multiple feasible allocations");
    };
    assert_eq!(weights.starting, decimals(["0.4", "0.1", "0.3", "0"]));
    let denominator = decimal("20");
    let (coefficients, bounds) = weights.constraints(weights.movements.len()).unwrap();
    for (displacements, expected, feasible) in [
        (["7", "6", "0", "1", "0", "0"], ["1", "8", "7", "0"], true),
        (["0", "0", "0", "1", "0", "0"], ["8", "2", "7", "0"], false),
        (["0", "2", "0", "0", "2", "0"], ["8", "4", "4", "0"], false),
    ] {
        let displacements = decimals(displacements);
        assert_eq!(
            weights.recover(&displacements, &denominator).unwrap(),
            decimals(expected)
        );
        let certified = coefficients.iter().zip(&bounds).all(|(row, bound)| {
            let left = row.iter().zip(&displacements).fold(
                decimal("0"),
                |sum, (coefficient, displacement)| {
                    only_add(&sum, &only_multiply(coefficient, displacement).unwrap()).unwrap()
                },
            );
            left <= only_multiply(bound, &denominator).unwrap()
        });
        assert_eq!(certified, feasible);
    }
}

#[test]
fn fixed_group_totals_keep_variable_asset_weights() {
    let prepared = prepare(
        ExposureGeometry {
            assets: (0..4).map(|_| band("0", "0.4")).collect(),
            groups: vec![group(&[0, 1], "0.4", "0.4"), group(&[2, 3], "0.4", "0.4")],
        },
        &budget("0.8", "0.4"),
    )
    .unwrap();
    let PreparedExposure::Variable(weights) = prepared else {
        panic!("fixed group totals do not fix the individual asset weights");
    };
    assert_eq!(weights.starting, decimals(["0.4", "0", "0.4", "0"]));
    assert_eq!(
        weights
            .recover(&decimals(["3", "3", "1", "1"]), &decimal("10"))
            .unwrap(),
        decimals(["1", "3", "3", "1"])
    );
}

#[test]
fn fixed_asset_intervals_return_the_unique_feasible_weights() {
    let prepared = prepare(
        ExposureGeometry {
            assets: vec![band("0.1", "0.1"), band("0.2", "0.2")],
            groups: vec![group(&[0, 1], "0", "1")],
        },
        &budget("0.3", "1"),
    )
    .unwrap();
    let PreparedExposure::Fixed(weights) = prepared else {
        panic!("both individual weights are fixed");
    };
    assert_eq!(weights, decimals(["0.1", "0.2"]));
}

#[test]
fn group_capacity_and_total_budget_can_each_prove_infeasibility() {
    let budget = budget("0.5", "1");
    for groups in [
        vec![group(&[0], "0.6", "1"), group(&[1], "0", "1")],
        vec![group(&[0], "0.3", "1"), group(&[1], "0.3", "1")],
        vec![group(&[0], "0", "0.2"), group(&[1], "0", "0.2")],
        vec![group(&[], "0.1", "1"), group(&[0, 1], "0", "1")],
    ] {
        let result = prepare(
            ExposureGeometry {
                assets: vec![band("0", "0.5"), band("0", "0.5")],
                groups,
            },
            &budget,
        );
        assert!(matches!(result, Err(PortfolioError::Infeasible(_))));
    }
}

#[test]
fn publication_assigns_cross_group_then_asset_remainders() {
    let budget = budget("2e-12", "1");
    let prepared = prepare(
        ExposureGeometry {
            assets: (0..4).map(|_| band("0", "1")).collect(),
            groups: vec![group(&[0, 1], "0", "1"), group(&[2, 3], "0", "1")],
        },
        &budget,
    )
    .unwrap();
    let PreparedExposure::Variable(weights) = prepared else {
        panic!("both groups have allocatable assets");
    };
    let instruments = ["A.X", "B.X", "C.X", "D.X"].map(|key| key.parse().unwrap());
    let selected: Vec<_> = instruments
        .iter()
        .zip(["A.X", "B.X", "C.X", "D.X"])
        .map(|(instrument, key)| Selected {
            instrument,
            key: key.to_owned(),
            basis: decimal("1"),
        })
        .collect();
    for (numerators, expected, published_indices) in [
        (
            ["7.5e-13", "7.5e-13", "2.1e-12", "2.4e-12"],
            ["1e-12", "0", "0", "1e-12"],
            [0, 3],
        ),
        (
            ["6e-13", "6e-13", "2.1e-12", "2.7e-12"],
            ["0", "0", "1e-12", "1e-12"],
            [2, 3],
        ),
    ] {
        let (allocation, published) = weights
            .publish(&selected, &budget, &decimals(numerators), &decimal("3"))
            .unwrap();
        assert_eq!(published, decimals(expected));
        assert_eq!(
            allocation.weights,
            published_indices.map(|index| (instruments[index].clone(), decimal("1e-12")))
        );
        assert_eq!(allocation.cash_weight, decimal("0.999999999998"));
    }
}
