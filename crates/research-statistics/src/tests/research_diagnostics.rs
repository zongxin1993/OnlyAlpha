use super::*;
use std::collections::BTreeMap;

const SNAPSHOT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PANEL: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const CALENDAR: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const FOURTH: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const DAY: i64 = 86_400_000_000_000;

fn timestamps(days: &[i64]) -> Vec<OnlyTimestamp> {
    days.iter()
        .map(|&day| OnlyTimestamp::from_unix_nanos((day * DAY).into()))
        .collect()
}

fn symbols() -> [OnlyInstrumentId; 4] {
    ["A.TEST", "B.TEST", "C.TEST", "D.TEST"].map(|symbol| symbol.parse().unwrap())
}

fn axis<'a>(
    instruments: &'a [OnlyInstrumentId],
    timestamps: &'a [OnlyTimestamp],
) -> EvaluationAxis<'a> {
    EvaluationAxis {
        snapshot: SNAPSHOT,
        content_digest: PANEL,
        instruments,
        timestamps,
        warmup: 0,
    }
}

fn grid(panel_digest: &str, days: &[i64]) -> ExpectedGrid {
    ExpectedGrid::new(
        SNAPSHOT.into(),
        panel_digest.into(),
        CALENDAR.into(),
        "session-close".into(),
        TimeSlice {
            start_ns: 0,
            end_ns: i128::from(days.last().unwrap() + 1) * i128::from(DAY),
        },
        timestamps(days),
    )
    .unwrap()
}

fn repeated(values: &[i32], length: usize) -> Vec<Vec<Cell>> {
    values
        .iter()
        .map(|&value| vec![Some(Decimal::from(value)); length])
        .collect()
}

fn prices(values: &[[Option<i32>; 5]]) -> Vec<BTreeMap<String, Vec<Cell>>> {
    values
        .iter()
        .map(|column| {
            BTreeMap::from([(
                "close".into(),
                column
                    .iter()
                    .map(|value| value.map(Decimal::from))
                    .collect(),
            )])
        })
        .collect()
}

fn simple_prices() -> Vec<BTreeMap<String, Vec<Cell>>> {
    prices(&[
        [Some(100), Some(200), Some(300), Some(400), Some(500)],
        [Some(100); 5],
        [Some(100), Some(80), Some(60), Some(40), Some(20)],
    ])
}

fn factor<'a>(
    axis: EvaluationAxis<'a>,
    name: &'a str,
    fingerprint: &'a str,
    values: &'a [Vec<Cell>],
) -> FactorSeriesRef<'a> {
    FactorSeriesRef(SeriesRef {
        axis,
        name,
        fingerprint,
        values,
    })
}

fn target<'a>(
    axis: EvaluationAxis<'a>,
    name: &'a str,
    fingerprint: &'a str,
    values: &'a [Vec<Cell>],
) -> TargetSeriesRef<'a> {
    TargetSeriesRef(SeriesRef {
        axis,
        name,
        fingerprint,
        values,
    })
}

fn input<'a>(
    axis: EvaluationAxis<'a>,
    factors: &'a [FactorSeriesRef<'a>],
    targets: &'a [TargetSeriesRef<'a>],
) -> EvaluationInput<'a> {
    EvaluationInput {
        axis,
        factors,
        targets,
        minimum_observations: 2,
    }
}

fn one_period_options(grid: ExpectedGrid, definition: &ForwardReturnDefinition) -> ResearchOptions {
    ResearchOptions {
        grid: Some(grid),
        diagnostics: Some(DiagnosticsPlan::new(2, vec![1], 1).unwrap()),
        forward_returns: vec![definition.clone()],
        ..ResearchOptions::default()
    }
}

#[test]
fn missing_session_and_market_closure_preserve_different_horizons() {
    // 周五、周一、周三、周四、周五的实到价格。只有周二的开市安排在两份计划间不同。
    let observed_days = [0, 3, 5, 6, 7];
    let times = timestamps(&observed_days);
    let instruments = symbols();
    let prices = simple_prices();
    let digest = panel_content_digest(&instruments[..3], &times, &prices, 0, None).unwrap();
    let axis = EvaluationAxis {
        content_digest: &digest,
        ..axis(&instruments[..3], &times)
    };
    let signal = repeated(&[-1, 0, 1], times.len());
    let factors = [factor(axis, "signal", SNAPSHOT, &signal)];
    let definition =
        ForwardReturnDefinition::new("next".into(), "close".into(), "close".into(), 0, 1).unwrap();
    let (returns, evidence) = definition.evaluate(axis, &prices).unwrap();
    assert_eq!(returns[0][0], Some(Decimal::from(1)));
    assert_eq!(returns[0][1], Some("0.5".parse().unwrap()));
    let targets = [target(axis, "next", definition.fingerprint(), &returns)];

    let evaluate_grid = |grid| {
        let plan = StatisticsPlan::default()
            .with_research(one_period_options(grid, &definition))
            .unwrap();
        evaluate_with_evidence(
            input(axis, &factors, &targets),
            &plan,
            None,
            ResearchEvaluationEvidence {
                forward_returns: std::slice::from_ref(&evidence),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let open_tuesday = evaluate_grid(grid(&digest, &[0, 3, 4, 5, 6, 7]));
    let closed_tuesday = evaluate_grid(grid(&digest, &observed_days));
    let open = open_tuesday.research();
    let closed = closed_tuesday.research();
    let open_returns = &open.returns[0].metrics.rows;
    let closed_returns = &closed.returns[0].metrics.rows;
    assert_eq!(open_returns[0].spread.status, DiagnosticStatus::Valid);
    assert_eq!(closed_returns[0].spread, open_returns[0].spread);
    assert_eq!(
        open_returns[1].weighted.portfolio_return.status,
        DiagnosticStatus::ReturnUnavailable
    );
    assert_eq!(
        closed_returns[1].weighted.portfolio_return.status,
        DiagnosticStatus::Valid
    );
    assert_eq!(
        open_returns[1].quantiles[0].member_count,
        closed_returns[1].quantiles[0].member_count
    );
    assert_eq!(open_returns[1].quantiles[0].observed_returns, 0);
    assert_eq!(open.factors[0].rows[1].prior_observation_index, Some(0));
    assert_eq!(
        open.factors[0].rows[2].rank_autocorrelation.status,
        DiagnosticStatus::PriorObservationMissing
    );
    assert_eq!(closed.factors[0].rows[2].prior_observation_index, Some(1));
    assert_eq!(
        closed.factors[0].rows[2].rank_autocorrelation.value,
        Some(Decimal::from(1))
    );
    // 通用 IC 仍消费原矩阵值，诊断专用的定长收益约束只影响相应诊断。
    assert_eq!(
        open_tuesday.comparisons()[0].rows[1],
        closed_tuesday.comparisons()[0].rows[1]
    );
    assert_eq!(
        open_tuesday.comparisons()[0].rows[1].rank_ic,
        Some(Decimal::from(-1))
    );
}

#[test]
fn return_diagnostics_refuse_level_labels_and_wrong_values_with_a_valid_fingerprint() {
    let times = timestamps(&[0, 1, 2, 3, 4]);
    let instruments = symbols();
    let prices = simple_prices();
    let digest = panel_content_digest(&instruments[..3], &times, &prices, 0, None).unwrap();
    let axis = EvaluationAxis {
        content_digest: &digest,
        ..axis(&instruments[..3], &times)
    };
    let signal = repeated(&[-1, 0, 1], times.len());
    let factors = [factor(axis, "signal", SNAPSHOT, &signal)];
    let definition =
        ForwardReturnDefinition::new("next".into(), "close".into(), "close".into(), 0, 1).unwrap();
    let (mut returns, evidence) = definition.evaluate(axis, &prices).unwrap();
    let plan = StatisticsPlan::default()
        .with_research(one_period_options(
            grid(&digest, &[0, 1, 2, 3, 4]),
            &definition,
        ))
        .unwrap();
    let check = |fingerprint: &str, values: &[Vec<Cell>]| {
        let targets = [target(axis, "next", fingerprint, values)];
        evaluate_with_evidence(
            input(axis, &factors, &targets),
            &plan,
            None,
            ResearchEvaluationEvidence {
                forward_returns: std::slice::from_ref(&evidence),
                ..Default::default()
            },
        )
    };
    assert!(check(definition.fingerprint(), &returns).is_ok());
    let mut changed_prices = prices.clone();
    changed_prices[0].get_mut("close").unwrap()[0] = Some(Decimal::from(101));
    assert!(definition.evaluate(axis, &changed_prices).is_err());

    let shifted_axis_timestamps = timestamps(&[1, 2, 3, 4, 5]);
    let shifted_axis = EvaluationAxis {
        timestamps: &shifted_axis_timestamps,
        ..axis
    };
    let shifted_factors = [factor(shifted_axis, "signal", SNAPSHOT, &signal)];
    let shifted_targets = [target(
        shifted_axis,
        "next",
        definition.fingerprint(),
        &returns,
    )];
    let axis_check_plan = StatisticsPlan::default()
        .with_research(ResearchOptions {
            forward_returns: vec![definition.clone()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        evaluate_with_evidence(
            input(shifted_axis, &shifted_factors, &shifted_targets),
            &axis_check_plan,
            None,
            ResearchEvaluationEvidence {
                forward_returns: std::slice::from_ref(&evidence),
                ..Default::default()
            },
        )
        .unwrap_err()
        .0,
        "RESEARCH_RETURN_EVIDENCE",
    );

    let wrong_value = Some(Decimal::from(42));
    returns[0][0] = wrong_value;
    assert_eq!(
        check(definition.fingerprint(), &returns).unwrap_err().0,
        "RESEARCH_RETURN_EVIDENCE"
    );

    for source in ["$close", "Lead($close, 1)"] {
        let expression = onlyalpha_calculation::factor_expr::TargetExpr::compile(source).unwrap();
        let levels = expression.evaluate_panel(&prices).unwrap();
        assert_eq!(
            check(expression.fingerprint(), &levels).unwrap_err().0,
            "RESEARCH_RETURN_EVIDENCE"
        );
    }
}

#[test]
fn decay_compares_each_horizon_on_its_own_and_common_security_support() {
    let times = timestamps(&[0, 1, 2, 3, 4]);
    let instruments = symbols();
    let prices = prices(&[
        [Some(100), Some(110), Some(121), Some(133), Some(146)],
        [Some(100); 5],
        [Some(100), Some(90), None, Some(81), Some(72)],
        [Some(100), None, Some(150), Some(80), Some(95)],
    ]);
    let digest = panel_content_digest(&instruments, &times, &prices, 0, None).unwrap();
    let axis = EvaluationAxis {
        content_digest: &digest,
        ..axis(&instruments, &times)
    };
    let signal = repeated(&[0, 1, 2, 3], times.len());
    let factors = [factor(axis, "signal", SNAPSHOT, &signal)];
    let shorter =
        ForwardReturnDefinition::new("next".into(), "close".into(), "close".into(), 0, 1).unwrap();
    let longer =
        ForwardReturnDefinition::new("two".into(), "close".into(), "close".into(), 0, 2).unwrap();
    let (next, next_evidence) = shorter.evaluate(axis, &prices).unwrap();
    let (two, two_evidence) = longer.evaluate(axis, &prices).unwrap();
    let targets = [
        target(axis, "two", longer.fingerprint(), &two),
        target(axis, "next", shorter.fingerprint(), &next),
    ];
    let plan = StatisticsPlan::default()
        .with_research(ResearchOptions {
            grid: Some(grid(&digest, &[0, 1, 2, 3, 4])),
            forward_returns: vec![longer.clone(), shorter.clone()],
            ic_decay: true,
            ..ResearchOptions::default()
        })
        .unwrap();
    let report = evaluate_with_evidence(
        input(axis, &factors, &targets),
        &plan,
        None,
        ResearchEvaluationEvidence {
            forward_returns: &[next_evidence, two_evidence],
            ..Default::default()
        },
    )
    .unwrap();
    let decay = &report.research().ic_decay[0];
    assert_eq!(decay.factor_index, 0);
    assert_eq!(decay.points.len(), 2);
    let short = decay
        .points
        .iter()
        .find(|point| point.holding_periods == 1)
        .unwrap();
    let long = decay
        .points
        .iter()
        .find(|point| point.holding_periods == 2)
        .unwrap();
    assert_eq!((short.target_index, long.target_index), (1, 0));
    assert_eq!(short.own_support.rows[0].sample_count, 3);
    assert_eq!(long.own_support.rows[0].sample_count, 3);
    assert_eq!(short.common_support.rows[0].sample_count, 2);
    assert_eq!(long.common_support.rows[0].sample_count, 2);
    assert_eq!(
        long.own_support.rows[0].rank_ic,
        Some("0.5".parse().unwrap())
    );
    for point in [short, long] {
        assert_eq!(
            point.common_support.rows[0].rank_ic,
            Some(Decimal::from(-1))
        );
        assert_eq!(point.common_support.rows[3].sample_count, 0);
    }
}

#[test]
fn gap_aware_inference_stays_in_its_predeclared_family_as_unavailable() {
    let times = timestamps(&[0, 3, 5, 6, 7]);
    let instruments = symbols();
    let prices = simple_prices();
    let digest = panel_content_digest(&instruments[..3], &times, &prices, 0, None).unwrap();
    let axis = EvaluationAxis {
        content_digest: &digest,
        ..axis(&instruments[..3], &times)
    };
    let signal = repeated(&[-1, 0, 1], times.len());
    let factors = [factor(axis, "signal", SNAPSHOT, &signal)];
    let definition =
        ForwardReturnDefinition::new("next".into(), "close".into(), "close".into(), 0, 1).unwrap();
    let (returns, evidence) = definition.evaluate(axis, &prices).unwrap();
    let targets = [target(axis, "next", definition.fingerprint(), &returns)];
    let plan = StatisticsPlan::default()
        .with_research(one_period_options(
            grid(&digest, &[0, 3, 4, 5, 6, 7]),
            &definition,
        ))
        .unwrap();
    let run = |family_digest: Option<&str>| {
        evaluate_with_evidence(
            input(axis, &factors, &targets),
            &plan,
            None,
            ResearchEvaluationEvidence {
                family_digest,
                forward_returns: std::slice::from_ref(&evidence),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let descriptive = run(None);
    let alpha: Decimal = "0.05".parse().unwrap();
    let hypothesis = ResearchHypothesis {
        id: "spread".into(),
        statistics_plan_digest: plan.digest(),
        snapshot: SNAPSHOT.into(),
        panel_digest: digest.clone(),
        selection_digest: None,
        minimum_cross_section: 2,
        factor_fingerprint: SNAPSHOT.into(),
        target_fingerprint: definition.fingerprint().into(),
        measure: ResearchMeasure::LongShortSpread { count: 2 },
        window: TestWindow::FullSample,
        sample_window: descriptive
            .hypothesis_sample_window(TestWindow::FullSample)
            .unwrap(),
        inputs: HypothesisInputs {
            factor_values_digest: descriptive.factors()[0].values_digest.clone(),
            target_values_digest: descriptive.targets()[0].values_digest.clone(),
            baseline_values_digest: None,
        },
        declared_overlap_periods: None,
        inference: InferencePlan {
            null_mean: Decimal::from(0),
            alpha: alpha.clone(),
            alternative: InferenceAlternative::TwoSided,
            minimum_observations: 2,
            method: InferenceMethod::NeweyWest { lag: 1 },
            dependence_assumption: "daily signal observed on calendar sessions".into(),
        },
    };
    let family = TestFamilyPlan::new(
        vec![hypothesis.clone()],
        MultipleTestingMethod::BenjaminiYekutieli,
        vec![MultipleTestingMethod::Holm],
        FamilyDependence::Unrestricted,
        alpha,
        SearchCoverage::DeclaredFamilyOnly,
    )
    .unwrap();
    let report = run(Some(family.digest()));
    assert_eq!(
        report.research().returns[0]
            .metrics
            .spread_statistics
            .observations,
        3
    );
    let result = report.infer(&hypothesis).unwrap();
    assert_eq!(result.result().expected_periods, Some(6));
    assert_eq!(result.result().status, InferenceStatus::GapInGrid);
    assert_eq!(result.result().p_value, None);
    let family_report = family.evaluate(&[result]).unwrap();
    assert_eq!(family_report.hypotheses.len(), 1);
    assert_eq!(family_report.hypotheses[0].id, "spread");
    assert_eq!(family_report.hypotheses[0].adjusted_p, None);
    assert_eq!(family_report.hypotheses[0].reject_null, None);
    assert!(family.evaluate(&[]).is_err());
    assert!(
        family
            .evaluate(&[run(None).infer(&hypothesis).unwrap()])
            .is_err()
    );
}

#[test]
fn redundancy_uses_complete_linkage_absolute_correlation_and_stable_ties() {
    let times = timestamps(&[0, 1]);
    let instruments = symbols();
    let axis = axis(&instruments, &times);
    let a = repeated(&[1, 2, 3, 4], times.len());
    let b = repeated(&[2, 1, 3, 4], times.len());
    let c = repeated(&[2, 1, 4, 3], times.len());
    let d = repeated(&[4, 3, 2, 1], times.len());
    let factors = [
        factor(axis, "a", SNAPSHOT, &a),
        factor(axis, "b", PANEL, &b),
        factor(axis, "c", CALENDAR, &c),
        factor(axis, "reverse_a", FOURTH, &d),
    ];
    let permuted = [factors[2], factors[3], factors[1], factors[0]];
    let evaluate = |factors: &[FactorSeriesRef<'_>], minimum_pair_periods| {
        let redundancy = RedundancyPlan::new(
            ["c", "b", "reverse_a", "a"].map(str::to_owned).to_vec(),
            "0.2".parse().unwrap(),
            minimum_pair_periods,
        )
        .unwrap();
        let plan = StatisticsPlan::default()
            .with_research(ResearchOptions {
                redundancy: Some(redundancy),
                ..ResearchOptions::default()
            })
            .unwrap();
        evaluate_with_evidence(input(axis, factors, &[]), &plan, None, Default::default()).unwrap()
    };
    for factors in [&factors, &permuted] {
        let report = evaluate(factors, 2);
        let redundancy = report.research().redundancy.as_ref().unwrap();
        let clusters: Vec<Vec<_>> = redundancy
            .clusters
            .iter()
            .map(|members| {
                members
                    .iter()
                    .map(|&index| report.factors()[index].name.as_str())
                    .collect()
            })
            .collect();
        assert_eq!(clusters, vec![vec!["a", "b", "reverse_a"], vec!["c"]]);
        assert!(redundancy.insufficient_pairs.is_empty());
    }
    let insufficient = evaluate(&factors, 3);
    let redundancy = insufficient.research().redundancy.as_ref().unwrap();
    assert!(redundancy.clusters.is_empty());
    assert_eq!(redundancy.insufficient_pairs.len(), 6);
    assert!(
        redundancy
            .insufficient_pairs
            .iter()
            .all(|pair| pair.observed_periods == 2)
    );
}

#[test]
fn first_observed_date_distinguishes_missing_predecessor_from_warmup() {
    let times = timestamps(&[1, 2, 3]);
    let instruments = symbols();
    let signal = repeated(&[-1, 0, 1], times.len());
    let plan = StatisticsPlan::default()
        .with_research(ResearchOptions {
            grid: Some(grid(PANEL, &[0, 1, 2, 3])),
            diagnostics: Some(DiagnosticsPlan::new(2, vec![1], 1).unwrap()),
            ..Default::default()
        })
        .unwrap();
    for (warmup, expected) in [
        (0, DiagnosticStatus::PriorObservationMissing),
        (1, DiagnosticStatus::NoPrehistory),
    ] {
        let axis = EvaluationAxis {
            warmup,
            ..axis(&instruments[..3], &times)
        };
        let factors = [factor(axis, "signal", SNAPSHOT, &signal)];
        let report = evaluate(input(axis, &factors, &[]), &plan).unwrap();
        let first = &report.research().factors[0].rows[0];
        assert_eq!(first.rank_autocorrelation.status, expected);
        assert_eq!(first.top_k_turnover[0].members.turnover.status, expected);
    }
}

#[test]
fn diagnostic_budget_counts_return_summaries_across_all_factors() {
    let definition =
        ForwardReturnDefinition::new("next".into(), "close".into(), "close".into(), 0, 1).unwrap();
    let plan = StatisticsPlan::default()
        .with_research(ResearchOptions {
            diagnostics: Some(DiagnosticsPlan::new(100, Vec::new(), 1).unwrap()),
            forward_returns: vec![definition],
            ..Default::default()
        })
        .unwrap();
    assert!(plan.check_budget(4, 1, 0, 1, 1).is_ok());
    assert_eq!(
        plan.check_budget(4, 1, 0, 700, 1).unwrap_err().0,
        "RESEARCH_RESOURCE_BUDGET"
    );
}

#[test]
fn no_grid_preserves_descriptive_decay_and_certified_fold_cutoff() {
    let times = timestamps(&[0, 1, 2, 3, 4]);
    let instruments = symbols();
    let prices = simple_prices();
    let digest = panel_content_digest(&instruments[..3], &times, &prices, 0, None).unwrap();
    let axis = EvaluationAxis {
        content_digest: &digest,
        ..axis(&instruments[..3], &times)
    };
    let signal = repeated(&[-1, 0, 1], times.len());
    let factors = [factor(axis, "signal", SNAPSHOT, &signal)];
    let next =
        ForwardReturnDefinition::new("next".into(), "close".into(), "close".into(), 0, 1).unwrap();
    let two =
        ForwardReturnDefinition::new("two".into(), "close".into(), "close".into(), 0, 2).unwrap();
    let (next_values, next_evidence) = next.evaluate(axis, &prices).unwrap();
    let (two_values, two_evidence) = two.evaluate(axis, &prices).unwrap();
    let fold = WalkForwardFold {
        development: TimeSlice {
            start_ns: 0,
            end_ns: i128::from(2 * DAY),
        },
        evaluation: TimeSlice {
            start_ns: 2 * DAY,
            end_ns: i128::from(4 * DAY),
        },
        minimum_gap_ns: 0,
    };
    let plan = StatisticsPlan::default()
        .with_research(ResearchOptions {
            diagnostics: Some(DiagnosticsPlan::new(2, vec![1], 1).unwrap()),
            forward_returns: vec![next, two],
            ic_decay: true,
            walk_forward: Some(WalkForwardPlan::new(vec![fold], Vec::new()).unwrap()),
            ..Default::default()
        })
        .unwrap();
    let definitions = plan.forward_returns();
    let targets = [
        target(axis, "next", definitions[0].fingerprint(), &next_values),
        target(axis, "two", definitions[1].fingerprint(), &two_values),
    ];
    let report = evaluate_with_evidence(
        input(axis, &factors, &targets),
        &plan,
        None,
        ResearchEvaluationEvidence {
            forward_returns: &[next_evidence, two_evidence],
            ..Default::default()
        },
    )
    .unwrap();
    let research = report.research();
    assert_eq!(
        research.forward_return_basis(),
        ForwardReturnBasis::ObservedPanelRows
    );
    assert_eq!(
        research.factors[0].rows[1].rank_autocorrelation.status,
        DiagnosticStatus::GridUnavailable
    );
    assert!(research.returns[0].metrics.rows[2].spread.value.is_some());
    let decay = &research.ic_decay[0].points;
    assert_eq!(decay[0].own_support.ic.observations, 4);
    assert_eq!(decay[1].own_support.ic.observations, 3);
    assert_eq!(decay[0].common_support.ic.observations, 3);
    let comparisons = &research.walk_forward.as_ref().unwrap().folds[0].comparisons;
    let one_period = &comparisons[0].evaluation;
    assert_eq!(one_period.sample_counts.included, 1);
    assert_eq!(one_period.sample_counts.target_horizon_unavailable, 0);
    assert_eq!(
        one_period.rows[1].eligibility,
        FoldSampleStatus::TargetCrossesBoundary
    );
    assert!(
        one_period.rows[0]
            .statistic
            .as_ref()
            .unwrap()
            .rank_ic
            .is_some()
    );
    assert_eq!(
        comparisons[1]
            .evaluation
            .sample_counts
            .target_crosses_boundary,
        1
    );
    assert_eq!(
        comparisons[1].evaluation.sample_counts.target_outside_axis,
        1
    );
}
