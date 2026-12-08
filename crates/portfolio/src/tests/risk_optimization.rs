use crate::{
    Allocation, Candidate, Constraints, PortfolioError, RiskCap, RiskCovariance, RiskLimits,
    Selection, TrackingErrorLimit, optimize_minimum_variance_with_risk_limits,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
};

const PERIOD: &str = "daily";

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

fn matrix<const N: usize, const M: usize>(rows: [[&str; N]; M]) -> Vec<Vec<OnlyDecimal>> {
    rows.into_iter()
        .map(|row| row.into_iter().map(d).collect())
        .collect()
}

fn constraints(invested: &str, cap: &str, cash: &str) -> Constraints {
    Constraints {
        invested_weight: d(invested),
        max_weight: d(cap),
        min_cash_weight: d(cash),
    }
}

fn weights(rows: &[(&str, &str)]) -> Vec<(OnlyInstrumentId, OnlyDecimal)> {
    rows.iter()
        .map(|(id, weight)| (id.parse().unwrap(), d(weight)))
        .collect()
}

fn assert_allocation(output: &Allocation, rows: &[(&str, &str)], cash: &str) {
    assert_eq!(output.weights, weights(rows));
    assert_eq!(output.cash_weight, d(cash));
}

fn risk_cap(limit: &OnlyDecimal) -> RiskCap<'_> {
    RiskCap {
        limit,
        period: PERIOD,
    }
}

fn tracking_limit<'a>(
    limit: &'a OnlyDecimal,
    benchmark_weights: &'a [(OnlyInstrumentId, OnlyDecimal)],
    benchmark_cash_weight: &'a OnlyDecimal,
) -> TrackingErrorLimit<'a> {
    TrackingErrorLimit {
        cap: risk_cap(limit),
        benchmark_weights,
        benchmark_cash_weight,
    }
}

fn optimize(
    candidates: &[Candidate],
    selection: Selection<'_>,
    constraints: &Constraints,
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
    limits: &RiskLimits<'_>,
) -> Result<Allocation, PortfolioError> {
    optimize_minimum_variance_with_risk_limits(
        candidates,
        selection,
        constraints,
        &RiskCovariance {
            instruments,
            covariance,
            period: PERIOD,
        },
        limits,
    )
}

fn squared_risks(
    output: &Allocation,
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
    benchmark: &[(OnlyInstrumentId, OnlyDecimal)],
) -> (OnlyDecimal, OnlyDecimal) {
    let targets: Vec<_> = instruments
        .iter()
        .map(|id| weight_of(&output.weights, id))
        .collect();
    let active: Vec<_> = instruments
        .iter()
        .zip(&targets)
        .map(|(id, weight)| only_subtract(weight, &weight_of(benchmark, id)).unwrap())
        .collect();
    (
        quadratic_form(&targets, covariance),
        quadratic_form(&active, covariance),
    )
}

fn weight_of(weights: &[(OnlyInstrumentId, OnlyDecimal)], id: &OnlyInstrumentId) -> OnlyDecimal {
    weights
        .iter()
        .find(|(instrument, _)| instrument == id)
        .map_or_else(|| d("0"), |(_, weight)| weight.clone())
}

fn quadratic_form(weights: &[OnlyDecimal], covariance: &[Vec<OnlyDecimal>]) -> OnlyDecimal {
    let mut value = d("0");
    for (row_index, row) in covariance.iter().enumerate() {
        for (column_index, entry) in row.iter().enumerate() {
            let weighted = only_multiply(entry, &weights[row_index]).unwrap();
            let product = only_multiply(&weighted, &weights[column_index]).unwrap();
            value = only_add(&value, &product).unwrap();
        }
    }
    value
}

fn assert_invalid(result: Result<Allocation, PortfolioError>) {
    assert!(
        matches!(result, Err(PortfolioError::InvalidInput(_))),
        "{result:?}"
    );
}

fn assert_infeasible(result: Result<Allocation, PortfolioError>) {
    assert!(
        matches!(result, Err(PortfolioError::Infeasible(_))),
        "{result:?}"
    );
}

fn assert_numeric(result: Result<Allocation, PortfolioError>, diagnostic: &str) {
    let error = result.unwrap_err();
    assert!(matches!(&error, PortfolioError::Numeric(_)), "{error}");
    assert!(error.to_string().contains(diagnostic), "{error}");
}

#[test]
fn publishes_the_exact_grid_weights_at_both_risk_caps() {
    let instruments = axis(&["A.X", "B.X"]);
    let covariance = matrix([["1.5", "0"], ["0", "2.5"]]);
    let benchmark = weights(&[("A.X", "1")]);
    let output = optimize(
        &candidates(&["A.X", "B.X"]),
        Selection::All,
        &constraints("1", "1", "0"),
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: Some(risk_cap(&d("1"))),
            tracking_error: Some(tracking_limit(&d(".5"), &benchmark, &d("0"))),
        },
    )
    .unwrap();

    // 方差与跟踪误差分别为 1 和 .5，两项恰好触限。
    assert_allocation(&output, &[("A.X", ".75"), ("B.X", ".25")], "0");
    assert_eq!(
        squared_risks(&output, &instruments, &covariance, &benchmark),
        (d("1"), d(".25"))
    );
}

#[test]
fn independently_feasible_risk_caps_can_be_jointly_infeasible() {
    let instruments = axis(&["A.X", "B.X"]);
    let rows = candidates(&["A.X", "B.X"]);
    let covariance = matrix([["1.5", "0"], ["0", "2.5"]]);
    let benchmark = weights(&[("A.X", "1")]);
    let tracking_cap = d(".5");
    let benchmark_cash = d("0");
    let tracking = tracking_limit(&tracking_cap, &benchmark, &benchmark_cash);
    let solve = |limits: &RiskLimits<'_>| {
        optimize(
            &rows,
            Selection::All,
            &constraints("1", "1", "0"),
            &instruments,
            &covariance,
            limits,
        )
    };

    let volatility_only = solve(&RiskLimits {
        max_volatility: Some(risk_cap(&d(".99"))),
        tracking_error: None,
    })
    .unwrap();
    assert_allocation(&volatility_only, &[("A.X", ".625"), ("B.X", ".375")], "0");
    assert_eq!(
        squared_risks(&volatility_only, &instruments, &covariance, &benchmark),
        (d(".9375"), d(".5625"))
    );

    let tracking_only = solve(&RiskLimits {
        max_volatility: None,
        tracking_error: Some(tracking),
    })
    .unwrap();
    assert_allocation(&tracking_only, &[("A.X", ".75"), ("B.X", ".25")], "0");
    assert_eq!(
        squared_risks(&tracking_only, &instruments, &covariance, &benchmark),
        (d("1"), d(".25"))
    );

    // 跟踪误差要求 A≥.75，方差在该区间上递增，故联立的方差至少为 1。
    assert_infeasible(solve(&RiskLimits {
        max_volatility: Some(risk_cap(&d(".99"))),
        tracking_error: Some(tracking),
    }));
    assert_infeasible(solve(&RiskLimits {
        max_volatility: Some(risk_cap(&d(".96"))),
        tracking_error: None,
    }));
}

#[test]
fn fixed_top_k_weights_include_the_benchmark_only_asset_and_cross_terms_in_tracking_error() {
    let rows = candidates(&["A.X", "B.X"]);
    let instruments = axis(&["A.X", "C.X"]);
    let covariance = matrix([["1", ".25"], [".25", "1"]]);
    let benchmark = weights(&[("A.X", ".3"), ("C.X", ".4")]);
    let budget = constraints(".8", ".8", ".2");
    assert_infeasible(optimize(
        &rows,
        Selection::TopK(1),
        &budget,
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: None,
            tracking_error: Some(tracking_limit(&d(".55"), &benchmark, &d(".3"))),
        },
    ));
    let output = optimize(
        &rows,
        Selection::TopK(1),
        &budget,
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: None,
            tracking_error: Some(tracking_limit(&d(".56"), &benchmark, &d(".3"))),
        },
    )
    .unwrap();
    assert_allocation(&output, &[("A.X", ".8")], ".2");
    assert_eq!(
        squared_risks(&output, &instruments, &covariance, &benchmark),
        (d(".64"), d(".31"))
    );

    assert_invalid(optimize(
        &rows,
        Selection::TopK(1),
        &budget,
        &instruments[..1],
        &matrix([["1"]]),
        &RiskLimits {
            max_volatility: None,
            tracking_error: Some(tracking_limit(&d(".56"), &benchmark, &d(".3"))),
        },
    ));
}

#[test]
fn benchmark_only_cross_covariance_changes_the_optimal_weights() {
    let mut rows = candidates(&["A.X", "B.X"]);
    let instruments = axis(&["A.X", "B.X", "C.X"]);
    let covariance = matrix([["1", "0", ".5"], ["0", "1", "0"], [".5", "0", ".65625"]]);
    let benchmark = weights(&[("C.X", "1")]);
    let budget = constraints("1", "1", "0");
    let tracking_cap = d(".75");
    let benchmark_cash = d("0");
    let limits = RiskLimits {
        max_volatility: None,
        tracking_error: Some(tracking_limit(&tracking_cap, &benchmark, &benchmark_cash)),
    };
    let output = optimize(
        &rows,
        Selection::All,
        &budget,
        &instruments,
        &covariance,
        &limits,
    )
    .unwrap();
    assert_allocation(&output, &[("A.X", ".625"), ("B.X", ".375")], "0");
    assert_eq!(
        squared_risks(&output, &instruments, &covariance, &benchmark),
        (d(".53125"), d(".5625"))
    );

    rows.reverse();
    let permuted = optimize(
        &rows,
        Selection::TopK(2),
        &budget,
        &axis(&["C.X", "B.X", "A.X"]),
        &matrix([
            [".6562500", "0", ".50"],
            ["0", "1.0", "0"],
            [".500", "0", "1.00"],
        ]),
        &RiskLimits {
            max_volatility: None,
            tracking_error: Some(tracking_limit(
                &d(".7500"),
                &weights(&[("C.X", "1.00")]),
                &d("0.0"),
            )),
        },
    )
    .unwrap();
    assert_eq!(permuted, output);
}

#[test]
fn tracking_error_at_its_positive_minimum_proves_a_unique_continuous_allocation() {
    let instruments = axis(&["A.X", "B.X", "C.X"]);
    let rows = candidates(&["A.X", "B.X"]);
    let covariance = matrix([["1", "0", "0"], ["0", "1", "0"], ["0", "0", ".5"]]);
    let benchmark = weights(&[("A.X", ".3"), ("B.X", ".5"), ("C.X", ".2")]);
    let solve = |limits: &RiskLimits<'_>| {
        optimize(
            &rows,
            Selection::All,
            &constraints("1", "1", "0"),
            &instruments,
            &covariance,
            limits,
        )
    };
    let output = solve(&RiskLimits {
        max_volatility: None,
        tracking_error: Some(tracking_limit(&d(".2"), &benchmark, &d("0"))),
    })
    .unwrap();
    assert_allocation(&output, &[("A.X", ".4"), ("B.X", ".6")], "0");
    assert_eq!(
        squared_risks(&output, &instruments, &covariance, &benchmark),
        (d(".52"), d(".04"))
    );

    assert_infeasible(solve(&RiskLimits {
        max_volatility: None,
        tracking_error: Some(tracking_limit(&d(".199999999999"), &benchmark, &d("0"))),
    }));
    // 唯一达到最低跟踪误差的组合方差 .52 超过 .71²，纯最小方差 .5 低于该上限。
    assert_infeasible(solve(&RiskLimits {
        max_volatility: Some(risk_cap(&d(".71"))),
        tracking_error: Some(tracking_limit(&d(".2"), &benchmark, &d("0"))),
    }));
}

#[test]
fn zero_tracking_error_reproduces_the_benchmark_and_zero_volatility_is_infeasible() {
    let instruments = axis(&["A.X", "B.X"]);
    let rows = candidates(&["A.X", "B.X"]);
    let covariance = matrix([["1", "0"], ["0", "1"]]);
    let budget = constraints("1", "1", "0");
    let benchmark = weights(&[("A.X", ".3"), ("B.X", ".7")]);
    for reordered_benchmark in [
        benchmark.clone(),
        weights(&[("B.X", ".700"), ("A.X", ".30")]),
    ] {
        let output = optimize(
            &rows,
            Selection::All,
            &budget,
            &instruments,
            &covariance,
            &RiskLimits {
                max_volatility: None,
                tracking_error: Some(tracking_limit(&d("0"), &reordered_benchmark, &d("0"))),
            },
        )
        .unwrap();
        assert_allocation(&output, &[("A.X", ".3"), ("B.X", ".7")], "0");
        assert_eq!(
            squared_risks(&output, &instruments, &covariance, &benchmark),
            (d(".58"), d("0"))
        );
    }
    assert_infeasible(optimize(
        &rows,
        Selection::All,
        &budget,
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: Some(risk_cap(&d("0"))),
            tracking_error: None,
        },
    ));
}

#[test]
fn one_quantum_enumerates_assets_before_deciding_feasibility() {
    let instruments = axis(&["A.X", "B.X"]);
    let rows = candidates(&["B.X", "A.X"]);
    let covariance = matrix([["1", "0"], ["0", "1"]]);
    let budget = constraints("1e-12", "1", "0");
    let benchmark = weights(&[("B.X", "1e-12")]);
    let output = optimize(
        &rows,
        Selection::All,
        &budget,
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: None,
            tracking_error: Some(tracking_limit(&d("0"), &benchmark, &d(".999999999999"))),
        },
    )
    .unwrap();
    assert_allocation(&output, &[("B.X", "1e-12")], ".999999999999");

    let tie = optimize(
        &rows,
        Selection::All,
        &budget,
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: Some(risk_cap(&d("1e-12"))),
            tracking_error: None,
        },
    )
    .unwrap();
    assert_allocation(&tie, &[("A.X", "1e-12")], ".999999999999");

    // 两个网格候选方差均为 q²，虽然连续最小方差 .5q² 低于 .64q²。
    assert_infeasible(optimize(
        &rows,
        Selection::All,
        &budget,
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: Some(risk_cap(&d("8e-13"))),
            tracking_error: None,
        },
    ));
}

#[test]
fn rounds_to_the_tracking_feasible_side_when_nearest_grid_weights_exceed_the_cap() {
    let instruments = axis(&["A.X", "B.X"]);
    let rows = candidates(&["A.X", "B.X"]);
    let covariance = matrix([["1", ".5"], [".5", "1"]]);
    let benchmark = weights(&[("A.X", "1")]);
    let tracking_cap = d(".4999999999996");
    let output = optimize(
        &rows,
        Selection::All,
        &constraints("1", "1", "0"),
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: None,
            tracking_error: Some(tracking_limit(&tracking_cap, &benchmark, &d("0"))),
        },
    )
    .unwrap();
    assert_allocation(
        &output,
        &[("A.X", ".500000000001"), ("B.X", ".499999999999")],
        "0",
    );
    let (variance, tracking_squared) =
        squared_risks(&output, &instruments, &covariance, &benchmark);
    assert_eq!(variance, d(".750000000000000000000001"));
    assert_eq!(tracking_squared, d(".249999999999000000000001"));
    assert!(tracking_squared <= only_multiply(&tracking_cap, &tracking_cap).unwrap());
}

#[test]
fn a_tracking_feasible_continuous_optimum_can_need_a_strictly_feasible_rounding_candidate() {
    let instruments = axis(&["A.X", "B.X"]);
    let rows = candidates(&["A.X", "B.X"]);
    let covariance = matrix([["3", "0"], ["0", "6"]]);
    let benchmark = weights(&[("B.X", "1")]);
    let output = optimize(
        &rows,
        Selection::All,
        &constraints("1", "1", "0"),
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: None,
            tracking_error: Some(tracking_limit(&d("2"), &benchmark, &d("0"))),
        },
    )
    .unwrap();
    assert_allocation(
        &output,
        &[("A.X", ".666666666666"), ("B.X", ".333333333334")],
        "0",
    );
    let (variance, tracking_squared) =
        squared_risks(&output, &instruments, &covariance, &benchmark);
    assert_eq!(variance, d("2.000000000000000000000004"));
    assert_eq!(tracking_squared, d("3.999999999992000000000004"));
}

#[test]
fn continuous_feasibility_does_not_certify_grid_risk_limits() {
    let instruments = axis(&["A.X", "B.X"]);
    let rows = candidates(&["A.X", "B.X"]);
    let budget = constraints("1", "1", "0");
    // .666…/.333… 是唯一满足方差上限的连续候选，A 权重无法落到网格。
    assert_numeric(
        optimize(
            &rows,
            Selection::All,
            &budget,
            &instruments,
            &matrix([["1.5", "0"], ["0", "3"]]),
            &RiskLimits {
                max_volatility: Some(risk_cap(&d("1"))),
                tracking_error: None,
            },
        ),
        "no risk-feasible published allocation",
    );
    // 联立时 A≥2/3 才满足跟踪误差，在该区间只有 A=2/3 达到波动率上限。
    assert_numeric(
        optimize(
            &rows,
            Selection::All,
            &budget,
            &instruments,
            &matrix([["3.75", "0"], ["0", "5.25"]]),
            &RiskLimits {
                max_volatility: Some(risk_cap(&d("1.5"))),
                tracking_error: Some(tracking_limit(&d("1"), &weights(&[("A.X", "1")]), &d("0"))),
            },
        ),
        "no risk-feasible published allocation",
    );
}

#[test]
fn risk_feasible_grid_weights_still_require_the_certified_variance_gap() {
    let instruments = axis(&["A.X", "B.X"]);
    let covariance = matrix([["1", "0"], ["0", "4"]]);
    // 连续最小方差是 3.2q²，三个网格值为 4q²、5q²、16q²，都在波动率上限之下。
    assert_numeric(
        optimize(
            &candidates(&["A.X", "B.X"]),
            Selection::All,
            &constraints("2e-12", "1", "0"),
            &instruments,
            &covariance,
            &RiskLimits {
                max_volatility: Some(risk_cap(&d("1"))),
                tracking_error: None,
            },
        ),
        "published variance exceeds the certified objective gap",
    );
}

#[test]
fn rejects_mismatched_risk_periods_and_invalid_period_identifiers() {
    let instruments = axis(&["A.X"]);
    let covariance = matrix([["1"]]);
    let rows = candidates(&["A.X"]);
    let budget = constraints("1", "1", "0");
    let model = RiskCovariance {
        instruments: &instruments,
        covariance: &covariance,
        period: PERIOD,
    };
    let cap = d("1");
    let benchmark_cash = d("1");
    let tracking = tracking_limit(&cap, &[], &benchmark_cash);
    for period in ["annual", "Daily", "", " daily", "daily ", "da\u{7f}ily"] {
        assert_invalid(optimize_minimum_variance_with_risk_limits(
            &rows,
            Selection::All,
            &budget,
            &model,
            &RiskLimits {
                max_volatility: Some(RiskCap {
                    limit: &d("1"),
                    period,
                }),
                tracking_error: Some(tracking),
            },
        ));
        assert_invalid(optimize_minimum_variance_with_risk_limits(
            &rows,
            Selection::All,
            &budget,
            &model,
            &RiskLimits {
                max_volatility: Some(risk_cap(&d("1"))),
                tracking_error: Some(TrackingErrorLimit {
                    cap: RiskCap {
                        limit: &d("1"),
                        period,
                    },
                    ..tracking
                }),
            },
        ));
    }
    for period in ["", " daily", "daily ", "da\u{7f}ily"] {
        assert_invalid(optimize_minimum_variance_with_risk_limits(
            &rows,
            Selection::All,
            &budget,
            &RiskCovariance {
                instruments: &instruments,
                covariance: &covariance,
                period,
            },
            &RiskLimits {
                max_volatility: Some(risk_cap(&d("1"))),
                tracking_error: None,
            },
        ));
    }
}

#[test]
fn checks_every_covariance_row_on_the_exact_asset_union() {
    let rows = candidates(&["A.X"]);
    let benchmark = weights(&[("C.X", "1")]);
    let budget = constraints("1", "1", "0");
    let tracking_cap = d("2");
    let benchmark_cash = d("0");
    let limits = RiskLimits {
        max_volatility: None,
        tracking_error: Some(tracking_limit(&tracking_cap, &benchmark, &benchmark_cash)),
    };
    let square = matrix([["1", "0"], ["0", "1"]]);
    for (instruments, covariance) in [
        (axis(&["A.X", "B.X"]), square.clone()),
        (axis(&["A.X", "A.X"]), square.clone()),
        (
            axis(&["A.X", "C.X", "B.X"]),
            matrix([["1", "0", "0"], ["0", "1", "0"], ["0", "0", "1"]]),
        ),
        (axis(&[]), vec![]),
        (axis(&["A.X", "C.X"]), matrix([["1", ".5"], ["0", "1"]])),
        (axis(&["A.X", "C.X"]), matrix([["1", "2"], ["2", "1"]])),
        (axis(&["A.X", "C.X"]), matrix([["1", "0"], ["0", "1e-25"]])),
        (
            axis(&["A.X", "C.X"]),
            vec![vec![d("1"), d("0")], vec![d("0")]],
        ),
    ] {
        assert_invalid(optimize(
            &rows,
            Selection::All,
            &budget,
            &instruments,
            &covariance,
            &limits,
        ));
    }
    assert_numeric(
        optimize(
            &rows,
            Selection::All,
            &budget,
            &axis(&["A.X", "C.X"]),
            &matrix([["1", "1"], ["1", "1.0000000000001"]]),
            &limits,
        ),
        "normalized pivot",
    );
    assert_invalid(optimize(
        &rows,
        Selection::All,
        &budget,
        &axis(&["A.X", "C.X"]),
        &square,
        &RiskLimits {
            max_volatility: Some(risk_cap(&d("2"))),
            tracking_error: None,
        },
    ));
}

#[test]
fn benchmark_validation_rejects_bad_rows_before_mathematical_infeasibility() {
    let instruments = axis(&["A.X"]);
    let covariance = matrix([["1"]]);
    let rows = candidates(&["A.X"]);
    for (benchmark, cash) in [
        (weights(&[("A.X", ".5"), ("A.X", ".5")]), "0"),
        (weights(&[("A.X", "0")]), "1"),
        (weights(&[("A.X", "-.1")]), "1"),
        (weights(&[("A.X", "1.1")]), "0"),
        (weights(&[("A.X", ".5")]), ".49"),
        (weights(&[("A.X", ".5")]), "-.1"),
        (weights(&[]), "1.1"),
        (weights(&[("A.X", ".4999999999999")]), ".5000000000001"),
    ] {
        assert_invalid(optimize(
            &rows,
            Selection::All,
            &constraints("1", ".5", ".2"),
            &instruments,
            &covariance,
            &RiskLimits {
                max_volatility: None,
                tracking_error: Some(tracking_limit(&d("2"), &benchmark, &d(cash))),
            },
        ));
    }
    // 缺少基准独有标的的协方差和周期不匹配都不能被最低现金或组合容量错误遮蔽。
    assert_invalid(optimize(
        &rows,
        Selection::All,
        &constraints("1", ".5", ".2"),
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: None,
            tracking_error: Some(tracking_limit(&d("2"), &weights(&[("C.X", "1")]), &d("0"))),
        },
    ));
    assert_invalid(optimize(
        &rows,
        Selection::All,
        &constraints("1", ".5", ".2"),
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: Some(RiskCap {
                limit: &d("2"),
                period: "annual",
            }),
            tracking_error: None,
        },
    ));
    assert_infeasible(optimize(
        &rows,
        Selection::All,
        &constraints("1", ".5", "0"),
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: Some(risk_cap(&d("2"))),
            tracking_error: None,
        },
    ));
    assert_infeasible(optimize(
        &rows,
        Selection::All,
        &constraints("1", "1", ".2"),
        &instruments,
        &covariance,
        &RiskLimits {
            max_volatility: Some(risk_cap(&d("2"))),
            tracking_error: None,
        },
    ));
}

#[test]
fn accepts_exact_cap_precision_and_rejects_invalid_limits_and_selections() {
    let instruments = axis(&["A.X"]);
    let covariance = matrix([["1e-24"]]);
    let rows = candidates(&["A.X"]);
    let budget = constraints("1e-12", "1", "0");
    let solve = |selection, limits: &RiskLimits<'_>| {
        optimize(&rows, selection, &budget, &instruments, &covariance, limits)
    };
    let output = solve(
        Selection::All,
        &RiskLimits {
            max_volatility: Some(risk_cap(&d("1e-24"))),
            tracking_error: Some(tracking_limit(&d("1e-24"), &[], &d("1"))),
        },
    )
    .unwrap();
    assert_allocation(&output, &[("A.X", "1e-12")], ".999999999999");

    for limit in ["-1e-24", "1e-25"] {
        assert_invalid(solve(
            Selection::All,
            &RiskLimits {
                max_volatility: Some(risk_cap(&d(limit))),
                tracking_error: None,
            },
        ));
        assert_invalid(solve(
            Selection::All,
            &RiskLimits {
                max_volatility: None,
                tracking_error: Some(tracking_limit(&d(limit), &[], &d("1"))),
            },
        ));
    }
    assert_invalid(solve(
        Selection::All,
        &RiskLimits {
            max_volatility: None,
            tracking_error: None,
        },
    ));
    let volatility_cap = d("1");
    let limits = RiskLimits {
        max_volatility: Some(risk_cap(&volatility_cap)),
        tracking_error: None,
    };
    assert_invalid(solve(
        Selection::RankBuffer {
            k: 1,
            exit_rank: 1,
            holdings: &[],
        },
        &limits,
    ));
    assert_eq!(
        solve(Selection::TopK(2), &limits),
        Err(PortfolioError::InsufficientCandidates {
            required: 2,
            available: 1
        })
    );
}
