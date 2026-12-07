use crate::{
    Allocation, BlackLittermanView, Candidate, Constraints, OptimizationObjective, PortfolioError,
    Selection, optimize,
};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, numeric::OnlyDecimal};

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn entries(values: &[(&str, &str)]) -> Vec<(OnlyInstrumentId, OnlyDecimal)> {
    values
        .iter()
        .map(|(id, value)| (id.parse().unwrap(), decimal(value)))
        .collect()
}

fn limits(invested: &str, cap: &str, cash: &str) -> Constraints {
    Constraints {
        invested_weight: decimal(invested),
        max_weight: decimal(cap),
        min_cash_weight: decimal(cash),
    }
}

fn allocation(weights: &[(&str, &str)], cash: &str) -> Allocation {
    Allocation {
        weights: entries(weights),
        cash_weight: decimal(cash),
    }
}

struct Market {
    candidates: Vec<Candidate>,
    axis: Vec<OnlyInstrumentId>,
    covariance: Vec<Vec<OnlyDecimal>>,
}

impl Market {
    fn new<const N: usize>(scores: [(&str, &str); N], covariance: [[&str; N]; N]) -> Self {
        let candidates: Vec<_> = entries(&scores)
            .into_iter()
            .map(|(instrument, score)| Candidate {
                instrument,
                score: Some(score),
            })
            .collect();
        Self {
            axis: candidates
                .iter()
                .map(|row| row.instrument.clone())
                .collect(),
            candidates,
            covariance: covariance
                .iter()
                .map(|row| row.iter().map(|value| decimal(value)).collect())
                .collect(),
        }
    }

    fn two_independent() -> Self {
        Self::new([("A.X", "3"), ("B.X", "2")], [["1", "0"], ["0", "1"]])
    }

    fn objective<'a>(
        &'a self,
        prior_returns: &'a [(OnlyInstrumentId, OnlyDecimal)],
        tau: &'a OnlyDecimal,
        views: &'a [BlackLittermanView<'a>],
        return_preference: &'a OnlyDecimal,
    ) -> OptimizationObjective<'a> {
        OptimizationObjective::BlackLitterman {
            instruments: &self.axis,
            covariance: &self.covariance,
            prior_returns,
            tau,
            views,
            return_preference,
        }
    }
}

fn assert_invalid(result: Result<Allocation, PortfolioError>, case: &str) {
    assert!(
        matches!(result, Err(PortfolioError::InvalidInput(_))),
        "{case}: {result:?}"
    );
}

#[test]
fn empty_views_reduce_to_scaled_mean_variance() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0.4"), ("B.X", "0")]);
    let constraints = limits("1", "1", "0");
    let result = optimize(
        &market.candidates,
        Selection::All,
        market.objective(&prior, &decimal("1"), &[], &decimal("1")),
        &constraints,
    );
    // C = 2Σ，按原协方差求解时，收益偏好等价于 0.5。
    assert_eq!(
        result,
        Ok(allocation(&[("A.X", "0.6"), ("B.X", "0.4")], "0"))
    );
    assert_eq!(
        result,
        optimize(
            &market.candidates,
            Selection::All,
            OptimizationObjective::MeanVariance {
                instruments: &market.axis,
                covariance: &market.covariance,
                expected_returns: &prior,
                return_preference: &decimal("0.5"),
            },
            &constraints,
        )
    );
}

#[test]
fn absolute_view_changes_risk_even_without_return_preference() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0"), ("B.X", "0")]);
    let views = [BlackLittermanView {
        exposures: &entries(&[("A.X", "1")]),
        target_return: &decimal("0.9"),
        error_variance: &decimal("1"),
    }];
    // C = diag(1.5, 2)，最小方差权重与方差倒数成正比。
    assert_eq!(
        optimize(
            &market.candidates,
            Selection::All,
            market.objective(&prior, &decimal("1"), &views, &decimal("0")),
            &limits("1", "1", "0"),
        ),
        Ok(allocation(
            &[("A.X", "0.571428571429"), ("B.X", "0.428571428571")],
            "0"
        )),
    );
}

#[test]
fn relative_view_allocation_respects_cap_and_cash() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0"), ("B.X", "0")]);
    let views = [BlackLittermanView {
        exposures: &entries(&[("A.X", "1"), ("B.X", "-1")]),
        target_return: &decimal("0.6"),
        error_variance: &decimal("1"),
    }];
    let tau = decimal("1");
    let preference = decimal("1");
    let objective = market.objective(&prior, &tau, &views, &preference);
    // μ = (0.2, -0.2)，C 的对角为 5/3、非对角为 1/3。
    assert_eq!(
        optimize(
            &market.candidates,
            Selection::All,
            objective,
            &limits("1", "1", "0"),
        ),
        Ok(allocation(&[("A.X", "0.65"), ("B.X", "0.35")], "0"))
    );
    assert_eq!(
        optimize(
            &market.candidates,
            Selection::All,
            objective,
            &limits("0.9", "0.55", "0.1"),
        ),
        Ok(allocation(&[("A.X", "0.55"), ("B.X", "0.35")], "0.1"))
    );
    for constraints in [limits("0.9", "0.4", "0.1"), limits("0.9", "1", "0.2")] {
        assert!(matches!(
            optimize(&market.candidates, Selection::All, objective, &constraints),
            Err(PortfolioError::Infeasible(_))
        ));
    }
}

#[test]
fn absolute_and_relative_views_are_solved_jointly() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0"), ("B.X", "0")]);
    let views = [
        BlackLittermanView {
            exposures: &entries(&[("A.X", "1")]),
            target_return: &decimal("0.85"),
            error_variance: &decimal("1"),
        },
        BlackLittermanView {
            exposures: &entries(&[("A.X", "1"), ("B.X", "-1")]),
            target_return: &decimal("0.20"),
            error_variance: &decimal("1"),
        },
    ];
    // S = [[2,1],[1,3]]，μ = (0.38, 0.09)，C = [[1.4,0.2],[0.2,1.6]]。
    assert_eq!(
        optimize(
            &market.candidates,
            Selection::All,
            market.objective(&prior, &decimal("1"), &views, &decimal("1")),
            &limits("1", "1", "0"),
        ),
        Ok(allocation(&[("A.X", "0.65"), ("B.X", "0.35")], "0"))
    );
}

#[test]
fn independent_views_with_the_same_exposure_can_disagree() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0"), ("B.X", "0")]);
    let first = BlackLittermanView {
        exposures: &entries(&[("A.X", "1")]),
        target_return: &decimal("0.1"),
        error_variance: &decimal("1"),
    };
    let views = [
        first,
        BlackLittermanView {
            target_return: &decimal("0.5"),
            ..first
        },
    ];
    // 两条独立观点等价于目标收益 0.3、误差方差 0.5 的一条观点。
    // 后验均值为 (0.2, 0)，预测协方差为 diag(4/3, 2)。
    assert_eq!(
        optimize(
            &market.candidates,
            Selection::All,
            market.objective(&prior, &decimal("1"), &views, &decimal("1")),
            &limits("1", "1", "0"),
        ),
        Ok(allocation(&[("A.X", "0.66"), ("B.X", "0.34")], "0"))
    );
}

#[test]
fn nonuniform_inputs_match_analytic_weights_on_permuted_and_selected_axes() {
    let market = Market::new([("A.X", "3"), ("B.X", "2")], [["2", "1"], ["1", "3"]]);
    let permuted = Market::new([("B.X", "2"), ("A.X", "3")], [["3", "1"], ["1", "2"]]);
    let extended = Market::new(
        [("C.X", "1"), ("B.X", "2"), ("A.X", "3")],
        [["4", "0", "0"], ["0", "3", "1"], ["0", "1", "2"]],
    );
    let prior = entries(&[("A.X", "0.1"), ("B.X", "-0.05")]);
    let reversed_prior = entries(&[("B.X", "-0.05"), ("A.X", "0.1")]);
    let absolute = BlackLittermanView {
        exposures: &entries(&[("A.X", "1")]),
        target_return: &decimal("0.325"),
        error_variance: &decimal("1"),
    };
    let relative = BlackLittermanView {
        exposures: &entries(&[("A.X", "1"), ("B.X", "-1")]),
        target_return: &decimal("0.375"),
        error_variance: &decimal("2"),
    };
    let views = [absolute, relative];
    let reversed_views = [
        BlackLittermanView {
            exposures: &entries(&[("B.X", "-1"), ("A.X", "1")]),
            ..relative
        },
        absolute,
    ];
    let tau = decimal("0.5");
    let preference = decimal("0.4");
    let constraints = limits("1", "1", "0");
    // μ = (0.225, -0.05)，C = [[67,36],[36,108]]/27，w_A = 7497/10300。
    let expected = allocation(&[("A.X", "0.727864077670"), ("B.X", "0.272135922330")], "0");
    for (market, selection, prior, views) in [
        (&market, Selection::All, &prior, &views),
        (&permuted, Selection::All, &reversed_prior, &reversed_views),
        (
            &extended,
            Selection::TopK(2),
            &reversed_prior,
            &reversed_views,
        ),
    ] {
        assert_eq!(
            optimize(
                &market.candidates,
                selection,
                market.objective(prior, &tau, views, &preference),
                &constraints,
            ),
            Ok(expected.clone()),
        );
    }
    let excluded_view = [BlackLittermanView {
        exposures: &entries(&[("C.X", "1")]),
        ..absolute
    }];
    assert_invalid(
        optimize(
            &extended.candidates,
            Selection::TopK(2),
            extended.objective(&prior, &tau, &excluded_view, &preference),
            &constraints,
        ),
        "落选标的出现在观点中",
    );
}

#[test]
fn nearly_collinear_views_can_still_supply_distinct_information() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0"), ("B.X", "0")]);
    let views = [
        BlackLittermanView {
            exposures: &entries(&[("A.X", "1")]),
            target_return: &decimal("0"),
            error_variance: &decimal("1e-24"),
        },
        BlackLittermanView {
            exposures: &entries(&[("A.X", "1"), ("B.X", "1e-12")]),
            target_return: &decimal("0"),
            error_variance: &decimal("1e-24"),
        },
    ];
    // 消元时两行的差为 1e-12，第二资产的预测方差仍从 2 降到约 5/3。
    assert_eq!(
        optimize(
            &market.candidates,
            Selection::All,
            market.objective(&prior, &decimal("1"), &views, &decimal("0")),
            &limits("1", "1", "0"),
        ),
        Ok(allocation(&[("A.X", "0.625"), ("B.X", "0.375")], "0"))
    );
}

#[test]
fn single_quantum_uses_the_posterior_and_omits_zero_weight() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0"), ("B.X", "0")]);
    let views = [BlackLittermanView {
        exposures: &entries(&[("A.X", "1"), ("B.X", "-1")]),
        target_return: &decimal("-0.6"),
        error_variance: &decimal("1"),
    }];
    assert_eq!(
        optimize(
            &market.candidates,
            Selection::All,
            market.objective(&prior, &decimal("1"), &views, &decimal("1")),
            &limits("1e-12", "1", "0"),
        ),
        Ok(allocation(&[("B.X", "1e-12")], "0.999999999999"))
    );
}

#[test]
fn single_asset_allocation_still_validates_views() {
    let market = Market::new([("A.X", "1")], [["2"]]);
    let prior = entries(&[("A.X", "0.1")]);
    let view = BlackLittermanView {
        exposures: &entries(&[("A.X", "1")]),
        target_return: &decimal("0.3"),
        error_variance: &decimal("2"),
    };
    let tau = decimal("1");
    let preference = decimal("1");
    let constraints = limits("0.8", "0.8", "0.2");
    assert_eq!(
        optimize(
            &market.candidates,
            Selection::All,
            market.objective(&prior, &tau, &[view], &preference),
            &constraints,
        ),
        Ok(allocation(&[("A.X", "0.8")], "0.2"))
    );
    assert_invalid(
        optimize(
            &market.candidates,
            Selection::All,
            market.objective(
                &prior,
                &tau,
                &[BlackLittermanView {
                    error_variance: &decimal("0"),
                    ..view
                }],
                &preference,
            ),
            &constraints,
        ),
        "唯一可行权重下的零观点方差",
    );
}

#[test]
fn rejects_invalid_priors_and_model_parameters() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0"), ("B.X", "0")]);
    let one = decimal("1");
    let constraints = limits("1", "1", "0");
    for (case, malformed_prior) in [
        ("缺少先验", entries(&[("A.X", "0")])),
        ("重复先验", entries(&[("A.X", "0"), ("A.X", "1")])),
        ("未知标的先验", entries(&[("A.X", "0"), ("C.X", "0")])),
        ("先验超精度", entries(&[("A.X", "1e-25"), ("B.X", "0")])),
    ] {
        assert_invalid(
            optimize(
                &market.candidates,
                Selection::All,
                market.objective(&malformed_prior, &one, &[], &one),
                &constraints,
            ),
            case,
        );
    }
    for (case, tau, preference) in [
        ("零 τ", "0", "1"),
        ("负 τ", "-1", "1"),
        ("τ 超精度", "1e-25", "1"),
        ("负收益偏好", "1", "-1"),
    ] {
        assert_invalid(
            optimize(
                &market.candidates,
                Selection::All,
                market.objective(&prior, &decimal(tau), &[], &decimal(preference)),
                &constraints,
            ),
            case,
        );
    }
}

#[test]
fn rejects_invalid_or_duplicate_views() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0"), ("B.X", "0")]);
    let one = decimal("1");
    let constraints = limits("1", "1", "0");
    let view = BlackLittermanView {
        exposures: &entries(&[("A.X", "1"), ("B.X", "-1")]),
        target_return: &decimal("0.1"),
        error_variance: &one,
    };
    for (case, exposures) in [
        ("空观点行", vec![]),
        ("零暴露", entries(&[("A.X", "1"), ("B.X", "0")])),
        ("重复标的", entries(&[("A.X", "1"), ("A.X", "-1")])),
        ("未知标的", entries(&[("C.X", "1")])),
        ("暴露超精度", entries(&[("A.X", "1e-25")])),
    ] {
        let views = [BlackLittermanView {
            exposures: &exposures,
            ..view
        }];
        assert_invalid(
            optimize(
                &market.candidates,
                Selection::All,
                market.objective(&prior, &one, &views, &one),
                &constraints,
            ),
            case,
        );
    }
    for (case, target_return, error_variance) in [
        ("目标收益超精度", "1e-25", "1"),
        ("观点方差超精度", "0.1", "1e-25"),
        ("负观点方差", "0.1", "-1"),
        ("零观点方差", "0.1", "0"),
    ] {
        assert_invalid(
            optimize(
                &market.candidates,
                Selection::All,
                market.objective(
                    &prior,
                    &one,
                    &[BlackLittermanView {
                        target_return: &decimal(target_return),
                        error_variance: &decimal(error_variance),
                        ..view
                    }],
                    &one,
                ),
                &constraints,
            ),
            case,
        );
    }

    let duplicate = BlackLittermanView {
        exposures: &entries(&[("B.X", "-1.0"), ("A.X", "1.00")]),
        target_return: &decimal("0.10"),
        error_variance: &decimal("1.00"),
    };
    assert_invalid(
        optimize(
            &market.candidates,
            Selection::All,
            market.objective(&prior, &one, &[view, duplicate], &one),
            &constraints,
        ),
        "不同顺序和十进制格式的重复观点",
    );

    let targets: Vec<_> = (1..=33).map(|value| decimal(&value.to_string())).collect();
    let excess_views: Vec<_> = targets
        .iter()
        .map(|target_return| BlackLittermanView {
            target_return,
            ..view
        })
        .collect();
    assert_invalid(
        optimize(
            &market.candidates,
            Selection::All,
            market.objective(&prior, &one, &excess_views, &one),
            &constraints,
        ),
        "超过 32 条观点",
    );
}

#[test]
fn rejects_zero_investment_bad_covariance_and_holdings_selection() {
    let market = Market::two_independent();
    let prior = entries(&[("A.X", "0"), ("B.X", "0")]);
    let one = decimal("1");
    let constraints = limits("1", "1", "0");
    let objective = market.objective(&prior, &one, &[], &one);
    assert_invalid(
        optimize(
            &market.candidates,
            Selection::All,
            objective,
            &limits("0", "1", "0"),
        ),
        "零投资",
    );
    assert_invalid(
        optimize(
            &market.candidates,
            Selection::TopKDropout {
                k: 1,
                max_replacements: 1,
                holdings: &market.axis[..1],
            },
            objective,
            &constraints,
        ),
        "持仓感知选择",
    );
    for covariance in [[["1", "1"], ["1", "1"]], [["1", "0"], ["1", "2"]]] {
        let malformed = Market::new([("A.X", "3"), ("B.X", "2")], covariance);
        assert_invalid(
            optimize(
                &malformed.candidates,
                Selection::All,
                malformed.objective(&prior, &one, &[], &one),
                &constraints,
            ),
            "不可接受的先验协方差",
        );
    }
}
