use super::*;
use crate::Constraints;
use crate::capped_allocation::validate_weights;
use onlyalpha_domain::identifiers::OnlyInstrumentId;

fn d(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

#[test]
fn risk_search_propagates_exact_endpoint_working_set_exhaustion() {
    let ids = ["A.X", "B.X"].map(|id| id.parse::<OnlyInstrumentId>().unwrap());
    let selected: Vec<_> = ids
        .iter()
        .map(|instrument| Selected {
            instrument,
            key: instrument.to_string(),
            basis: d("1"),
        })
        .collect();
    // (1, 0) 的方差满足上限，但沿减持 A 的方向仍可下降。
    let covariance = [
        vec![d("1"), d(".999999999999998")],
        vec![d(".999999999999998"), d("2")],
    ];
    let input = RiskCovariance {
        instruments: &ids,
        covariance: &covariance,
        period: "trading-session",
    };
    let max_volatility = d("1");
    let limits = RiskLimits {
        max_volatility: Some(RiskCap {
            limit: &max_volatility,
            period: input.period,
        }),
        tracking_error: None,
    };
    let budget = Budget::new(&Constraints {
        invested_weight: d("1"),
        max_weight: d("1"),
        min_cash_weight: d("0"),
    })
    .unwrap();
    let model = RiskModel::new(&selected, &input, &limits).unwrap();
    let allocation = solver::construct(&selected, &budget, &model).unwrap();
    assert_eq!(allocation.weights, vec![(ids[0].clone(), d("1"))]);

    let error = solver::construct_with_working_set_steps(&selected, &budget, &model, 0)
        .expect_err("endpoint must have an exact working set certificate");
    assert_eq!(
        error,
        numeric("quadratic working set exhausted its step budget")
    );
}

#[test]
fn original_axis_measures_reject_either_hard_cap_at_valid_weights() {
    let ids = ["C.X", "A.X"].map(|id| id.parse::<OnlyInstrumentId>().unwrap());
    let selected = [Selected {
        instrument: &ids[1],
        key: ids[1].to_string(),
        basis: d("1"),
    }];
    let covariance = [vec![d("1"), d(".25")], vec![d(".25"), d("1")]];
    let input = RiskCovariance {
        instruments: &ids,
        covariance: &covariance,
        period: "trading-session",
    };
    let holdings = [(ids[0].clone(), d(".4")), (ids[1].clone(), d(".3"))];
    let cash = d(".3");
    let budget = Budget::new(&Constraints {
        invested_weight: d(".8"),
        max_weight: d(".8"),
        min_cash_weight: d(".2"),
    })
    .unwrap();
    for (max_volatility, max_tracking, expected) in [
        (".8", ".56", true),
        (".7", ".56", false),
        (".8", ".55", false),
    ] {
        let limits = RiskLimits {
            max_volatility: Some(RiskCap {
                limit: &d(max_volatility),
                period: input.period,
            }),
            tracking_error: Some(TrackingErrorLimit {
                cap: RiskCap {
                    limit: &d(max_tracking),
                    period: input.period,
                },
                benchmark_weights: &holdings,
                benchmark_cash_weight: &cash,
            }),
        };
        let model = RiskModel::new(&selected, &input, &limits).unwrap();
        assert_eq!(model.benchmark_exposures.as_deref(), Some(&[d(".4")][..]));
        for (weight, denominator, unit_risk, active_risk) in
            [(".8", "1", ".64", ".31"), ("2.4", "3", "5.76", "2.79")]
        {
            let weights = [d(weight)];
            let denominator = d(denominator);
            validate_weights(&weights, &denominator, &budget).unwrap();
            let measured = model.measure(&weights, &denominator).unwrap();
            assert_eq!(measured.variance, d(unit_risk));
            assert_eq!(measured.tracking, Some(d(active_risk)));
            assert_eq!(model.allows(&measured).unwrap(), expected);
        }
    }
}
