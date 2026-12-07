use super::*;

const NONOVERLAP: InferenceOverlap = InferenceOverlap::Known { periods: 1 };

fn decimal(text: &str) -> Decimal {
    text.parse().unwrap()
}

fn cells(values: &[&str]) -> Vec<Cell> {
    values.iter().map(|value| Some(decimal(value))).collect()
}

fn plan(method: InferenceMethod) -> InferencePlan {
    InferencePlan {
        null_mean: decimal("0"),
        alpha: decimal("0.05"),
        alternative: InferenceAlternative::TwoSided,
        minimum_observations: 2,
        method,
        dependence_assumption: "固定交易期连贯样本".to_owned(),
    }
}

fn block_plan(length: usize, replicates: usize) -> InferencePlan {
    plan(InferenceMethod::MovingBlockBootstrap {
        block_length: length,
        replicates,
        seed: [7; 32],
    })
}

fn approximately(value: &Decimal, expected: &str, tolerance: &str) {
    assert!(
        (value - decimal(expected)).abs() <= decimal(tolerance),
        "{value} != {expected}"
    );
}

#[test]
fn newey_west_uses_bartlett_covariance_for_the_mean() {
    let input = cells(&["-0.25", "0", "0.5", "0.75"]);
    let plan = plan(InferenceMethod::NeweyWest { lag: 1 });
    let report = infer_mean(Some(&input), NONOVERLAP, &plan).unwrap();
    assert_eq!(report.status, InferenceStatus::Valid);
    assert_eq!(report.estimate, Some(decimal("0.25")));
    let se = report.standard_error.unwrap();
    approximately(&(&se * &se), "0.05078125", "0.000000000001");
    approximately(
        report.statistic.as_ref().unwrap(),
        "1.109400392450",
        "0.000000000001",
    );
    approximately(
        report.p_value.as_ref().unwrap(),
        "0.267257493154388",
        "1e-14",
    );
    assert_eq!(report.interval_status, InferenceIntervalStatus::Available);
    let interval = report.interval.unwrap();
    approximately(&interval.lower, "-0.191671915270", "0.000000000001");
    approximately(&interval.upper, "0.691671915270", "0.000000000001");
}

#[test]
fn newey_west_protects_time_grid_and_overlap() {
    let mut input = cells(&["-0.25", "0", "0.5", "0.75"]);
    input.insert(0, None);
    input.push(None);
    let mut plan = plan(InferenceMethod::NeweyWest { lag: 1 });
    let report = infer_mean(Some(&input), NONOVERLAP, &plan).unwrap();
    assert_eq!((report.expected_periods, report.observations), (Some(6), 4));
    assert_eq!((report.trimmed_leading, report.trimmed_trailing), (1, 1));
    assert_eq!(report.status, InferenceStatus::Valid);
    assert_eq!(
        infer_mean(Some(&input), InferenceOverlap::Known { periods: 3 }, &plan)
            .unwrap()
            .status,
        InferenceStatus::InsufficientDependenceCoverage,
    );
    assert_eq!(
        infer_mean(Some(&input), InferenceOverlap::Unknown, &plan)
            .unwrap()
            .status,
        InferenceStatus::UnknownOverlap,
    );
    assert_eq!(
        infer_mean(None, NONOVERLAP, &plan).unwrap().status,
        InferenceStatus::GridUnavailable,
    );
    input[2] = None;
    assert_eq!(
        infer_mean(Some(&input), NONOVERLAP, &plan).unwrap().status,
        InferenceStatus::GapInGrid,
    );
    input[2] = Some(decimal("0"));
    plan.method = InferenceMethod::NeweyWest { lag: 4 };
    assert_eq!(
        infer_mean(Some(&input), NONOVERLAP, &plan).unwrap().status,
        InferenceStatus::InvalidBandwidth,
    );
    plan.method = InferenceMethod::NeweyWest { lag: 0 };
    let repeated = cells(&["0.5", "0.5", "0.5"]);
    let report = infer_mean(Some(&repeated), NONOVERLAP, &plan).unwrap();
    assert_eq!(report.status, InferenceStatus::DegenerateVariance);
    assert!(report.p_value.is_none());
}

#[test]
fn gaussian_tail_is_stable_beyond_display_resolution() {
    approximately(
        &from_float(normal_survival(8.0)).unwrap(),
        "6.22096057427178e-16",
        "1e-29",
    );
    let recovered = normal_quantile_from_survival(normal_survival(8.0)).unwrap();
    assert!((recovered - 8.0).abs() < 1e-14);
    let input = cells(&["0.75", "0.76", "0.77", "0.78"]);
    let plan = plan(InferenceMethod::NeweyWest { lag: 1 });
    let report = infer_mean(Some(&input), NONOVERLAP, &plan).unwrap();
    assert!(report.normal_tail_bounded);
    let p_value = report.p_value.unwrap();
    assert!(p_value > Decimal::zero() && p_value < decimal("1e-280"));
}

#[test]
fn block_bootstrap_uses_frozen_indices_and_exact_center() {
    let draws: Vec<_> = (0..4)
        .flat_map(|replicate| {
            (0..2).map(move |draw| block_index(&[7; 32], replicate, draw, 3).unwrap())
        })
        .collect();
    // 独立用 SHA-256 对固定域、种子和大端整数计算。
    assert_eq!(draws, [1, 0, 2, 1, 2, 0, 1, 0]);
    let input = cells(&["1", "-1", "0", "0"]);
    let mut plan = block_plan(2, 800);
    plan.null_mean = decimal("-0.125");
    let report = infer_mean(Some(&input), NONOVERLAP, &plan).unwrap();
    assert_eq!(report, infer_mean(Some(&input), NONOVERLAP, &plan).unwrap());
    assert_eq!(report.status, InferenceStatus::Valid);
    assert_eq!(report.interval_status, InferenceIntervalStatus::Available);
    assert_eq!(
        report.interval,
        Some(InferenceInterval {
            lower: decimal("-0.5"),
            upper: decimal("0")
        }),
    );
    let diagnostics = report.bootstrap.unwrap();
    assert_eq!(
        (
            diagnostics.candidate_starts,
            diagnostics.blocks_per_replicate
        ),
        (3, 2)
    );
    assert_eq!(diagnostics.conditional_mean, decimal("-0.166666666667"));
    assert_eq!(diagnostics.extreme_replicates, 450);
    approximately(
        report.p_value.as_ref().unwrap(),
        "0.5630461922596754",
        "1e-16",
    );
    approximately(
        &diagnostics.p_value_resolution,
        "0.001248439450686642",
        "1e-18",
    );
}

#[test]
fn block_bootstrap_truncates_final_block_and_reports_unavailable_intervals() {
    let input = cells(&["2", "-1", "0", "0", "3"]);
    let report = infer_mean(Some(&input), NONOVERLAP, &block_plan(2, 19)).unwrap();
    assert_eq!(report.status, InferenceStatus::Valid);
    assert_eq!(report.estimate, Some(decimal("0.8")));
    let diagnostics = report.bootstrap.unwrap();
    assert_eq!(diagnostics.conditional_mean, decimal("0.35"));
    assert_eq!(diagnostics.blocks_per_replicate, 3);
    assert_eq!(
        report.interval_status,
        InferenceIntervalStatus::InsufficientTailReplicates
    );
    assert!(report.interval.is_none() && report.p_value.is_some());
    assert_eq!(
        infer_mean(
            Some(&input),
            InferenceOverlap::Known { periods: 3 },
            &block_plan(2, 19)
        )
        .unwrap()
        .status,
        InferenceStatus::InsufficientDependenceCoverage,
    );
    assert_eq!(
        infer_mean(Some(&input[..2]), NONOVERLAP, &block_plan(2, 19))
            .unwrap()
            .status,
        InferenceStatus::InsufficientBlocks,
    );
    let equal_sums = cells(&["1", "-1", "1", "-1"]);
    assert_eq!(
        infer_mean(Some(&equal_sums), NONOVERLAP, &block_plan(2, 19))
            .unwrap()
            .status,
        InferenceStatus::DegenerateVariance,
    );
    assert_eq!(
        infer_mean(Some(&input), NONOVERLAP, &block_plan(2, usize::MAX))
            .unwrap_err()
            .0,
        "RESEARCH_RESOURCE_BUDGET",
    );
}

#[test]
fn bootstrap_can_report_a_p_value_when_the_percentile_interval_is_degenerate() {
    let mut input = vec![Some(decimal("0")); 20];
    input[19] = Some(decimal("1"));
    let mut plan = block_plan(2, 100);
    plan.alpha = decimal("0.99");
    // 独立起点向量中有 54 个重采样均值为零，覆盖两个分位的秩 50 和 51。
    let report = infer_mean(Some(&input), NONOVERLAP, &plan).unwrap();
    assert_eq!(report.status, InferenceStatus::Valid);
    assert_eq!(
        report.interval_status,
        InferenceIntervalStatus::DegenerateInterval
    );
    assert!(report.p_value.is_some() && report.interval.is_none());
}

#[test]
fn dsr_matches_the_original_papers_worked_example() {
    let variance = divide(&decimal("0.5"), &decimal("250")).unwrap();
    let sharpe = divide(&decimal("2.5"), &sqrt(&decimal("250")).unwrap()).unwrap();
    let maximum = expected_maximum_sharpe(&variance, &decimal("100")).unwrap();
    approximately(&maximum, "0.113172001865132", "1e-14");
    let (probability, bounded) =
        dsr_probability(&sharpe, &maximum, &decimal("-3"), &decimal("10"), 1250)
            .unwrap()
            .unwrap();
    approximately(&probability, "0.900396834449390", "1e-12");
    assert!(!bounded);
}

#[test]
fn dsr_binds_the_chosen_nonoverlapping_series_and_search_history() {
    let source = "a".repeat(64);
    let convention = "b".repeat(64);
    let evidence = "c".repeat(64);
    let other_source = "d".repeat(64);
    let observations: Vec<_> = ["-1", "0", "2", "3"]
        .iter()
        .enumerate()
        .map(|(index, value)| DsrReturnObservation {
            start_ns: index as i64,
            end_ns: index as i64 + 1,
            excess_return: decimal(value),
        })
        .collect();
    let mut input = DsrInput {
        selected: DsrReturnSeries {
            trial_id: "selected",
            source_digest: &source,
            convention_digest: &convention,
            sampling: DsrSampling::NonOverlapping {
                evidence_digest: &evidence,
            },
            observations: &observations,
        },
        history: None,
    };
    let report = deflated_sharpe_ratio(&input).unwrap();
    assert_eq!(report.status, DsrStatus::TrialHistoryUnavailable);
    assert!(report.probability.is_none());
    assert_eq!(report.selected_sharpe, Some(decimal("0.547722557505")));
    assert_eq!(report.skewness, Some(decimal("0")));
    assert_eq!(report.kurtosis, Some(decimal("1.36")));

    let selected = DsrSharpeTrial {
        trial_id: "selected",
        source_digest: &source,
        convention_digest: &convention,
        period_sharpe: decimal("0.547722557505"),
    };
    let other = DsrSharpeTrial {
        trial_id: "other",
        source_digest: &other_source,
        convention_digest: &convention,
        period_sharpe: decimal("0.2"),
    };
    let trials = [selected.clone(), other.clone()];
    let reversed = [other, selected];
    let effective = DsrEffectiveTrials {
        count: decimal("2"),
        evidence_digest: &evidence,
    };
    let history = DsrTrialHistory {
        coverage: DsrTrialCoverage::Complete {
            evidence_digest: &evidence,
        },
        effective_trials: Some(&effective),
        trials: &trials,
    };
    input.history = Some(history);
    let report = deflated_sharpe_ratio(&input).unwrap();
    assert_eq!(report.status, DsrStatus::Valid);
    assert!(report.probability.is_some());
    input.history = Some(DsrTrialHistory {
        trials: &reversed,
        ..history
    });
    assert_eq!(report, deflated_sharpe_ratio(&input).unwrap());
    input.history = Some(DsrTrialHistory {
        coverage: DsrTrialCoverage::Incomplete {
            evidence_digest: &evidence,
        },
        ..history
    });
    let incomplete = deflated_sharpe_ratio(&input).unwrap();
    assert_eq!(incomplete.status, DsrStatus::TrialHistoryIncomplete);
    assert!(incomplete.probability.is_none());
    input.history = Some(DsrTrialHistory {
        trials: &trials[1..],
        effective_trials: None,
        ..history
    });
    assert_eq!(
        deflated_sharpe_ratio(&input).unwrap_err().0,
        "RESEARCH_DSR_BINDING"
    );

    let mut overlapping = observations.clone();
    overlapping[0].end_ns = 2;
    input.selected.observations = &overlapping;
    input.history = Some(history);
    let overlap = deflated_sharpe_ratio(&input).unwrap();
    assert_eq!(overlap.status, DsrStatus::OverlappingReturns);
    assert!(overlap.probability.is_none());
}
