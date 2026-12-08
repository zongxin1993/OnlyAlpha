use super::*;
use crate::{Constraints, GroupWeightLimit};

fn d(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn active(benchmark: &str, under: &str, over: &str) -> ActiveWeightLimit {
    ActiveWeightLimit {
        benchmark_weight: d(benchmark),
        max_underweight: d(under),
        max_overweight: d(over),
    }
}

#[test]
fn continuous_and_grid_checks_use_original_groups_and_benchmark_differences() {
    let ids = ["A.X", "B.X"].map(|id| id.parse().unwrap());
    let selected =
        ids.each_ref().map(
            |id: &onlyalpha_domain::identifiers::OnlyInstrumentId| Selected {
                instrument: id,
                key: id.to_string(),
                basis: d("1"),
            },
        );
    let limits = ExposureLimits::new(
        &selected,
        &ExposureConstraints {
            group_weights: Some(GroupWeightConstraint {
                membership: &[(ids[0].clone(), "X"), (ids[1].clone(), "Y")],
                limits: &[
                    (
                        "X",
                        GroupWeightLimit {
                            min_weight: d("0"),
                            max_weight: d(".5"),
                        },
                    ),
                    (
                        "Y",
                        GroupWeightLimit {
                            min_weight: d("0"),
                            max_weight: d(".8"),
                        },
                    ),
                ],
            }),
            active_weights: Some(ActiveWeightConstraint {
                assets: &[
                    (ids[0].clone(), active(".4", ".1", ".4")),
                    (ids[1].clone(), active(".4", ".2", ".4")),
                ],
                cash: &active(".2", "0", "0"),
            }),
        },
        d(".2"),
    )
    .unwrap();
    let budget = Budget::new(&Constraints {
        invested_weight: d(".8"),
        max_weight: d(".8"),
        min_cash_weight: d(".2"),
    })
    .unwrap();
    limits
        .verify(&["1.5", ".9"].map(d), &d("3"), &budget)
        .unwrap();
    for (numerators, denominator, message) in [
        (["1.6", ".8"], "3", "group violates"),
        ([".299999999999", ".500000000001"], "1", "asset violates"),
    ] {
        let error = limits
            .verify(&numerators.map(d), &d(denominator), &budget)
            .unwrap_err();
        assert!(matches!(error, PortfolioError::Numeric(_)), "{error}");
        assert!(error.to_string().contains(message), "{error}");
    }
}
