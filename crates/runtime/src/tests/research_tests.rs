use super::*;

#[test]
fn time_series_limits_each_sample_and_preserves_resampling_budget() {
    use super::time_series::{Sampling, Study};
    let make = |rows: i64, replicates| {
        Study::new(
            1,
            1 + rows,
            1,
            1,
            Sampling {
                expected_block_length: 5,
                replicates,
                confidence_bps: 9500,
                seed: [13; 32],
            },
        )
    };
    assert!(make(4320, 2048).is_ok());
    assert!(make(4320, 4096).is_err());
    assert!(make(8192, 2048).is_ok());
    assert!(make(8192, 2049).is_err());
    assert!(make(8193, 400).is_ok());
    assert!(make(20_160, 800).is_ok());
    assert!(make(32_768, 512).is_ok());
    assert!(make(32_767, 513).is_err());
    assert!(make(32_769, 400).is_err());
}

#[test]
fn time_series_excludes_warmup_and_each_split_exit_and_binds_verified_members() {
    use super::time_series::{Sampling, Study};
    let study = Study::new(
        3,
        13,
        1,
        1,
        Sampling {
            expected_block_length: 5,
            replicates: 4096,
            confidence_bps: 9500,
            seed: [13; 32],
        },
    )
    .unwrap();
    let runtime = crate::OnlyAlphaRuntime::new().unwrap();
    let factor = FactorExpr::compile("Mean($close, 3)").unwrap();
    let make = |next| {
        ResearchPanel::new(
            SNAPSHOT,
            vec![instrument(
                "S.TEST",
                &(1..=12).collect::<Vec<_>>(),
                cohort(&[(
                    "close",
                    &[
                        "8", "8", "8", "16", "32", "16", "8", next, "16", "8", "4", "8",
                    ],
                )]),
            )],
            2,
        )
        .unwrap()
    };
    let first = runtime
        .run_time_series(&make("32"), &factor, SNAPSHOT, &study)
        .unwrap();
    let second = runtime
        .run_time_series(&make("64"), &factor, SNAPSHOT, &study)
        .unwrap();
    use onlyalpha_research_statistics::time_series::Point;
    // 去掉各段最后一根后，开发段均价秩 [1,2,3,4]，收益秩 [3.5,3.5,1.5,1.5]。
    // 中心化内积为 -4，平方和为 5 和 4，故 ρ = -2/√5。
    // 样本外均价秩 [3,3,3,1]，收益秩 [2,2,2,4]，故 ρ = -1。
    let mut members = first.members();
    let verify = |members: &Value| {
        study.verify_statistics(
            &members["CAUSAL_EVIDENCE"],
            members["CALCULATION_VALUES"].as_array().unwrap(),
            members["STATISTICS"].as_array().unwrap(),
        )
    };
    verify(&members).unwrap();
    let describe = |members: &Value| {
        study.describe(
            &members["CAUSAL_EVIDENCE"],
            members["CALCULATION_VALUES"].as_array().unwrap(),
            members["STATISTICS"].as_array().unwrap(),
        )
    };
    let signals = describe(&members).unwrap();
    let profile = signals.distribution().unwrap();
    assert_eq!(profile["samples"][0]["signal_count"], "5");
    assert_eq!(profile["samples"][0]["boundary_exclusions"], "1");
    assert_eq!(profile["samples"][1]["adjacent_pairs"], "4");
    let changed = describe(&second.members()).unwrap();
    assert_eq!(
        profile["boundaries"],
        changed.distribution().unwrap()["boundaries"]
    );
    let pairs = signals.correlations(&changed).unwrap();
    assert_eq!(pairs[0]["complete_pairs"], "5");
    assert_eq!(pairs[0]["pearson"]["decimal_value"], "1");
    let mut broken = members.clone();
    broken["STATISTICS"][1]["diagnostics"]["complete_pairs"] = 5.into();
    assert!(describe(&broken).is_err());
    let mut forged = members.clone();
    forged["CAUSAL_EVIDENCE"]["study"]["family"][0]["metric"] = "SPEARMAN".into();
    assert!(verify(&forged).is_err());
    let mut forged = members.clone();
    forged["CALCULATION_VALUES"][0]["feature"] = "9e0".into();
    assert!(verify(&forged).is_err());
    let mut forged = members.clone();
    forged["CALCULATION_VALUES"][2]["timestamp_ns"] = 2.into();
    assert!(verify(&forged).is_err());
    assert!(describe(&forged).is_err());
    let statistics = members["STATISTICS"].as_array().unwrap();
    let intervals = members["CAUSAL_EVIDENCE"]["study"]["samples"]
        .as_array()
        .unwrap();
    assert_eq!(statistics.len(), 2);
    assert_eq!(intervals.len(), 2);
    for (index, role, start, end, q12, decimal) in [
        (0, "DEVELOPMENT", 3, 8, -894_427_191_000, "-0.894427191"),
        (1, "OUT_OF_SAMPLE", 8, 13, -1_000_000_000_000, "-1"),
    ] {
        let sample = &first.samples()[index];
        assert_eq!((sample.plan().start_ns, sample.plan().end_ns), (start, end));
        assert_eq!(sample.diagnostics().complete_pairs, 4);
        assert_eq!(sample.diagnostics().boundary_exclusions, 1);
        assert_eq!(sample.spearman().point, Point::EstimateQ12(q12));
        let record = &statistics[index];
        assert_eq!(record["plan"]["start_ns"], start);
        assert_eq!(record["plan"]["end_ns"], end);
        assert_eq!(record["diagnostics"]["complete_pairs"], 4);
        assert_eq!(record["spearman"]["point"]["decimal_value"], decimal);
        assert_eq!(record, &sample.to_record());
        assert_eq!(intervals[index]["role"], role);
        assert_eq!(intervals[index]["start_ns"], start);
        assert_eq!(intervals[index]["end_ns"], end);
    }
    members["STATISTICS"].as_array_mut().unwrap().swap(0, 1);
    assert!(verify(&members).is_err());
    assert!(first.verify_members(&members).is_err());
    assert_eq!(first.samples()[0].pearson(), second.samples()[0].pearson());
    assert_eq!(
        first.samples()[0].spearman(),
        second.samples()[0].spearman()
    );
    let mut forged = first.members();
    first.verify_members(&forged).unwrap();
    forged["CALCULATION_VALUES"][2]["feature"] = "9".into();
    assert!(first.verify_members(&forged).is_err());
    assert!(second.verify_members(&first.members()).is_err());
    assert!(
        Study::new(
            3,
            13,
            1,
            1,
            Sampling {
                expected_block_length: 1,
                replicates: 4096,
                confidence_bps: 9500,
                seed: [13; 32]
            }
        )
        .is_err()
    );
}

#[test]
fn historical_membership_controls_each_cross_section_and_signal_sample() {
    use onlyalpha_universe::{
        Adjustment, AdjustmentRevision, Anchor, Coverage, SourceEvidence, Universe,
    };

    let build_panel = |prices_a: &[&str], prices_c: &[&str]| {
        ResearchPanel::new(
            SNAPSHOT,
            vec![
                instrument("A.TEST", &[1, 2, 3], cohort(&[("close", prices_a)])),
                instrument(
                    "B.TEST",
                    &[1, 2, 3],
                    cohort(&[("close", &["2", "5", "20"])]),
                ),
                instrument("C.TEST", &[1, 2, 3], cohort(&[("close", prices_c)])),
            ],
            0,
        )
        .unwrap()
    };
    let panel = build_panel(&["1", "2", "4"], &["999", "1000", "2000"]);
    let known_at = panel.timestamps().to_vec();
    let source = |reference: &str| SourceEvidence {
        source: "test-origin".into(),
        version: "1".into(),
        reference: reference.into(),
    };
    let id = |value: &str| value.parse::<OnlyInstrumentId>().unwrap();
    let build_universe = |extra: Option<AdjustmentRevision>| {
        Universe::historical(
            Anchor {
                pool_id: "custom".into(),
                effective_at: known_at[0].clone(),
                available_at: known_at[0].clone(),
                members: vec![id("A.TEST"), id("B.TEST")],
                evidence: source("initial"),
            },
            vec![Coverage {
                effective_from: known_at[0].clone(),
                effective_through: known_at[2].clone(),
                known_from: known_at[0].clone(),
                known_through: known_at[2].clone(),
                evidence: source("coverage"),
            }],
            [AdjustmentRevision {
                batch_id: "rotate".into(),
                revision_id: "initial".into(),
                predecessor: None,
                effective_at: known_at[1].clone(),
                available_at: known_at[0].clone(),
                sequence: None,
                adjustment: Adjustment::Change {
                    added: vec![id("C.TEST")],
                    removed: vec![id("A.TEST")],
                },
                evidence: source("announced"),
            }]
            .into_iter()
            .chain(extra),
        )
        .unwrap()
    };
    let original = build_universe(None);
    let plan = plan(
        &[
            ("nested", "CSDemean(CSRank($close))"),
            ("price", "$close"),
            ("mean", "Mean($close,2)"),
        ],
        &[("next", "Ref($close,-1)/$close-1")],
        2,
    )
    .unwrap();
    let runtime = crate::OnlyAlphaRuntime::new().unwrap();
    let frozen = panel
        .with_universe(&original, &known_at, SNAPSHOT, SNAPSHOT)
        .unwrap();
    let report = runtime.run_research(&frozen, &plan).unwrap();
    assert_eq!(report.membership_digest(), frozen.membership_digest());
    assert!(
        report
            .factor_report()
            .observation_selection_digest()
            .is_some()
    );
    assert_eq!(
        report.factors()[0].values,
        vec![
            values(&["-0.5", "null", "null"]),
            values(&["0.5", "-0.5", "-0.5"]),
            values(&["null", "0.5", "0.5"])
        ]
    );
    assert_eq!(report.factors()[2].values[2][1], Some(d("999.5")));
    assert_eq!(report.targets()[0].values[0][0], Some(d("1")));
    let comparisons = &report.comparisons()[1].rows;
    assert_eq!(
        comparisons
            .iter()
            .map(|row| row.sample_count)
            .collect::<Vec<_>>(),
        [2, 2, 0]
    );
    assert_eq!(comparisons[0].rank_ic, Some(d("1")));
    assert_eq!(comparisons[1].rank_ic, Some(d("-1")));
    assert_eq!(comparisons[2].rank_ic, None);
    assert_eq!(comparisons[0].missing_counts, Default::default());
    assert_eq!(comparisons[2].missing_counts.missing_target_only, 2);

    let forward =
        ForwardReturnDefinition::new("next".into(), "close".into(), "close".into(), 0, 1).unwrap();
    let typed_statistics = StatisticsPlan::default()
        .with_research(ResearchOptions {
            grid: Some(
                ExpectedGrid::new(
                    SNAPSHOT.into(),
                    frozen.content_digest().to_owned(),
                    SNAPSHOT.into(),
                    "frozen_trading_sessions".into(),
                    TimeSlice {
                        start_ns: 1,
                        end_ns: 4,
                    },
                    known_at.clone(),
                )
                .unwrap(),
            ),
            diagnostics: Some(DiagnosticsPlan::new(2, vec![1], 1).unwrap()),
            forward_returns: vec![forward.clone()],
            ..ResearchOptions::default()
        })
        .unwrap();
    let typed_plan = ResearchPlan::new(
        factors(&[("price", "$close")]),
        vec![("next".into(), forward.expression().unwrap())],
        2,
    )
    .unwrap()
    .with_statistics(typed_statistics)
    .unwrap();
    let typed_report = runtime.run_research(&frozen, &typed_plan).unwrap();
    assert_eq!(typed_report.content_digest(), frozen.content_digest());
    assert_eq!(typed_report.membership_digest(), frozen.membership_digest());
    let diagnostics = &typed_report.factor_report().research().returns[0].metrics;
    assert_eq!(diagnostics.rows[0].spread.value, Some(d("0.5")));
    assert_eq!(diagnostics.rows[1].spread.value, Some(d("-2")));

    let corrected = build_universe(Some(AdjustmentRevision {
        batch_id: "rotate".into(),
        revision_id: "corrected".into(),
        predecessor: Some("initial".into()),
        effective_at: known_at[2].clone(),
        available_at: known_at[2].clone(),
        sequence: None,
        adjustment: Adjustment::Change {
            added: vec![id("C.TEST")],
            removed: vec![id("A.TEST")],
        },
        evidence: source("correction"),
    }));
    let changed = build_panel(&["1", "2", "100"], &["999", "1000", "5000"])
        .with_universe(&corrected, &known_at, SNAPSHOT, SNAPSHOT)
        .unwrap();
    let replay = runtime.run_research(&changed, &plan).unwrap();
    assert_ne!(report.content_digest(), replay.content_digest());
    frozen.verify_content(report.content_digest()).unwrap();
    assert!(changed.verify_content(report.content_digest()).is_err());
    let original_rows = report.membership_row_digests().unwrap();
    let corrected_rows = replay.membership_row_digests().unwrap();
    assert_eq!(&original_rows[..2], &corrected_rows[..2]);
    assert_ne!(original_rows[2], corrected_rows[2]);
    assert_eq!(
        frozen.membership_rows().unwrap()[..2],
        changed.membership_rows().unwrap()[..2]
    );
    for (before, after) in report.factors().iter().zip(replay.factors()) {
        for (before, after) in before.values.iter().zip(&after.values) {
            assert_eq!(before[..2], after[..2]);
        }
    }
    assert_eq!(
        report.targets()[0].values[2][0],
        replay.targets()[0].values[2][0]
    );
    assert_eq!(report.targets()[0].values[2][1], Some(d("1")));
    assert_eq!(replay.targets()[0].values[2][1], Some(d("4")));
    assert_eq!(replay.comparisons()[1].rows[0].rank_ic, Some(d("1")));
    assert_eq!(replay.comparisons()[1].rows[1].rank_ic, Some(d("1")));

    let other = Universe::fixed([id("D.TEST")]);
    assert_eq!(
        build_panel(&["1", "2", "4"], &["999", "1000", "2000"])
            .with_universe(&other, &known_at, SNAPSHOT, SNAPSHOT)
            .unwrap_err()
            .0,
        "RESEARCH_PANEL_MEMBER_OUTSIDE_AXIS"
    );
}
use StatisticStatus::{
    InsufficientObservations, NoValidObservations, Valid, ZeroVariance, ZeroVarianceFeature,
    ZeroVarianceTarget,
};
use std::str::FromStr;

const SNAPSHOT: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn d(text: &str) -> Decimal {
    Decimal::from_str(text).unwrap()
}

fn values(items: &[&str]) -> Vec<Cell> {
    items
        .iter()
        .map(|item| if *item == "null" { None } else { Some(d(item)) })
        .collect()
}

fn cohort(columns: &[(&str, &[&str])]) -> Cohort {
    columns
        .iter()
        .map(|(name, items)| ((*name).to_string(), values(items)))
        .collect()
}

fn timestamps(times: &[i64]) -> Vec<OnlyTimestamp> {
    times
        .iter()
        .map(|&t| OnlyTimestamp::from_unix_nanos(t.into()))
        .collect()
}

type InstrumentData = (OnlyInstrumentId, Vec<OnlyTimestamp>, Cohort);

fn instrument(id: &str, times: &[i64], columns: Cohort) -> InstrumentData {
    (id.parse().unwrap(), timestamps(times), columns)
}

fn panel(instruments: Vec<Cohort>) -> ResearchPanel {
    let data = instruments
        .into_iter()
        .enumerate()
        .map(|(i, columns)| {
            let len = columns.values().next().unwrap().len() as i64;
            instrument(
                &format!("S{i}.TEST"),
                &(1..=len).collect::<Vec<_>>(),
                columns,
            )
        })
        .collect();
    ResearchPanel::new(SNAPSHOT, data, 0).unwrap()
}

fn factors(definitions: &[(&str, &str)]) -> Vec<(String, FactorExpr)> {
    definitions
        .iter()
        .map(|&(name, source)| (name.into(), FactorExpr::compile(source).unwrap()))
        .collect()
}

fn plan(
    definitions: &[(&str, &str)],
    targets: &[(&str, &str)],
    minimum: usize,
) -> Result<ResearchPlan, Error> {
    ResearchPlan::new(
        factors(definitions),
        targets
            .iter()
            .map(|&(name, source)| (name.into(), TargetExpr::compile(source).unwrap()))
            .collect(),
        minimum,
    )
}

fn run(panel: &ResearchPanel, factor: &str, target: &str, minimum: usize) -> ResearchReport {
    let plan = plan(&[("signal", factor)], &[("label", target)], minimum).unwrap();
    ResearchEngine::new().unwrap().run(panel, &plan).unwrap()
}

fn assert_row(
    row: &StatisticRow,
    count: usize,
    status: StatisticStatus,
    ic: Option<&str>,
    rank_ic: Option<&str>,
) {
    assert_eq!(row.sample_count, count);
    assert_eq!(row.status, status);
    assert_eq!(row.ic, ic.map(d));
    assert_eq!(row.rank_ic, rank_ic.map(d));
}

#[test]
fn slices_assign_full_panel_forward_returns_to_the_observation_time() {
    let panel = panel(vec![
        cohort(&[("close", &["2", "2", "4", "8"])]),
        cohort(&[("close", &["4", "4", "2", "1"])]),
    ]);
    let plan = plan(
        &[("price", "$close")],
        &[
            ("one", "Lead($close, 1) / $close - 1"),
            ("two", "Lead($close, 2)"),
            ("spot", "$close"),
        ],
        2,
    )
    .unwrap()
    .with_statistics(
        StatisticsPlan::new(
            vec![
                TimeSlice {
                    start_ns: 0,
                    end_ns: 1,
                },
                TimeSlice {
                    start_ns: 1,
                    end_ns: 3,
                },
                TimeSlice {
                    start_ns: 3,
                    end_ns: 5,
                },
            ],
            vec![],
        )
        .unwrap(),
    )
    .unwrap();
    let report = crate::OnlyAlphaRuntime::new()
        .unwrap()
        .run_research(&panel, &plan)
        .unwrap();
    let stats = report.factor_report();
    assert_eq!(
        report.targets()[0].values[0],
        values(&["0", "1", "1", "null"])
    );
    assert_eq!(
        report.targets()[0].values[1],
        values(&["0", "-0.5", "-0.5", "null"])
    );
    let slices = &stats.comparisons()[0].stability.as_ref().unwrap().slices;
    assert_eq!(slices[0].coverage.total_timestamp_count, 0);
    assert_eq!(slices[1].ic.mean, Some(d("-1")));
    assert_eq!(slices[2].ic.mean, Some(d("1")));
    assert_eq!(slices[2].coverage.insufficient_timestamp_count, 1);
    assert_eq!(report.target_lookahead_steps(), &[1, 2, 0]);
    assert_eq!(
        report.targets()[0]
            .target_lookahead_steps(&plan.targets[2].1)
            .unwrap_err()
            .0,
        "RESEARCH_STATISTICS_BINDING"
    );
    let summary = report.summary_view().unwrap();
    for (index, span) in [1, 2, 0].into_iter().enumerate() {
        let reference = ComparisonRef::FactorTarget(index);
        let comparison = report.comparison_view(reference).unwrap();
        let detail = report.detail_view(reference, 1, 5).unwrap();
        for locator in [
            &summary["comparisons"][index]["comparison_ref"],
            &comparison["comparison"]["comparison_ref"],
            &detail["comparison_ref"],
        ] {
            assert_eq!(
                locator["target"]["expression_fingerprint"],
                plan.targets[index].1.fingerprint()
            );
            assert_eq!(locator["target"]["max_lookahead_steps"], span);
        }
        for slice in 0..3 {
            let view = report.slice_view(index, slice).unwrap();
            assert_eq!(
                view["comparison_ref"]["target"]["max_lookahead_steps"],
                span
            );
            assert_eq!(
                view["conditions"]["slice_policy"]["time_axis"],
                "OBSERVATION_TIME"
            );
        }
    }
}

#[test]
fn linear_relation_gives_full_ic_and_a_flat_ic_series() {
    let panel = panel(vec![
        cohort(&[("close", &["1", "2", "3", "4", "5"])]),
        cohort(&[("close", &["2", "3", "4", "5", "6"])]),
        cohort(&[("close", &["3", "4", "5", "6", "7"])]),
        cohort(&[("close", &["4", "5", "6", "7", "8"])]),
    ]);
    let report = run(&panel, "$close", "Ref($close, -1)", 2);
    assert_eq!(report.instruments().len(), 4);
    assert_eq!(report.timestamps().len(), 5);
    assert_eq!(
        report.factors()[0].values[0],
        values(&["1", "2", "3", "4", "5"])
    );
    assert_eq!(
        report.targets()[0].values[0],
        values(&["2", "3", "4", "5", "null"])
    );
    let result = &report.comparisons()[0];
    assert_eq!(result.rows.len(), 5);
    for row in &result.rows[..4] {
        assert_row(row, 4, Valid, Some("1"), Some("1"));
    }
    assert_row(&result.rows[4], 0, InsufficientObservations, None, None);
    assert_eq!(result.ic_statistics, result.rank_ic_statistics);
    let stats = &result.ic_statistics;
    assert_eq!(stats.observations, 4);
    assert_eq!(stats.mean, Some(d("1")));
    assert_eq!(stats.mean_status, Valid);
    assert_eq!(stats.std, Some(d("0")));
    assert_eq!(stats.std_status, Valid);
    assert_eq!(stats.ir, None);
    assert_eq!(stats.ir_status, ZeroVariance);
}

#[test]
fn rank_ic_removes_monotone_distortion_and_one_observation_has_only_a_mean() {
    let panel = panel(vec![
        cohort(&[("close", &["1", "1"])]),
        cohort(&[("close", &["2", "4"])]),
        cohort(&[("close", &["3", "9"])]),
        cohort(&[("close", &["4", "16"])]),
    ]);
    let report = run(&panel, "$close", "Ref($close, -1)", 2);
    let result = &report.comparisons()[0];
    // 平方变换保留秩序。Pearson 系数为 25 / sqrt(645)。
    assert_row(&result.rows[0], 4, Valid, Some("0.984374038698"), Some("1"));
    assert_row(&result.rows[1], 0, InsufficientObservations, None, None);
    for (stats, mean) in [
        (&result.ic_statistics, &result.rows[0].ic),
        (&result.rank_ic_statistics, &result.rows[0].rank_ic),
    ] {
        assert_eq!(stats.observations, 1);
        assert_eq!(&stats.mean, mean);
        assert_eq!(stats.mean_status, Valid);
        assert_eq!(stats.std, None);
        assert_eq!(stats.std_status, InsufficientObservations);
        assert_eq!(stats.ir, None);
        assert_eq!(stats.ir_status, InsufficientObservations);
    }
}

#[test]
fn missing_first_instrument_does_not_hide_valid_ic() {
    let panel = panel(vec![
        cohort(&[("close", &["null"]), ("volume", &["5"])]),
        cohort(&[("close", &["1"]), ("volume", &["3"])]),
        cohort(&[("close", &["2"]), ("volume", &["1"])]),
    ]);
    let report = run(&panel, "$close", "$volume", 2);
    assert_row(
        &report.comparisons()[0].rows[0],
        2,
        Valid,
        Some("-1"),
        Some("-1"),
    );
}

#[test]
fn rank_ic_and_minimum_use_only_instruments_with_both_values() {
    let panel = panel(vec![
        cohort(&[("close", &["1"]), ("volume", &["10"])]),
        cohort(&[("close", &["2"]), ("volume", &["null"])]),
        cohort(&[("close", &["3"]), ("volume", &["20"])]),
        cohort(&[("close", &["4"]), ("volume", &["30"])]),
        cohort(&[("close", &["null"]), ("volume", &["25"])]),
    ]);
    let accepted = run(&panel, "$close", "$volume", 3);
    assert_eq!(accepted.comparisons()[0].rows[0].rank_ic, Some(d("1")));
    assert_eq!(accepted.comparisons()[0].rows[0].sample_count, 3);
    let insufficient = run(&panel, "$close", "$volume", 4);
    assert_row(
        &insufficient.comparisons()[0].rows[0],
        3,
        InsufficientObservations,
        None,
        None,
    );
}

#[test]
fn ic_preserves_small_differences_at_large_offsets() {
    let a = "9000000000000000.000000000001";
    let b = "9000000000000000.000000000002";
    let panel = panel(vec![
        cohort(&[("close", &["null", "null"]), ("volume", &["0", "0"])]),
        cohort(&[("close", &[a, a]), ("volume", &[a, b])]),
        cohort(&[("close", &[a, b]), ("volume", &[a, a])]),
    ]);
    let report = run(&panel, "$close", "$volume", 2);
    let rows = &report.comparisons()[0].rows;
    assert_row(&rows[0], 2, ZeroVarianceFeature, None, None);
    assert_row(&rows[1], 2, Valid, Some("-1"), Some("-1"));
}

#[test]
fn rank_ic_uses_exact_average_ranks_for_ties() {
    let panel = panel(vec![
        cohort(&[("close", &["null"]), ("volume", &["1"])]),
        cohort(&[("close", &["0"]), ("volume", &["0"])]),
        cohort(&[("close", &["1"]), ("volume", &["0"])]),
        cohort(&[("close", &["2"]), ("volume", &["1"])]),
        cohort(&[("close", &["3"]), ("volume", &["0"])]),
    ]);
    let report = run(&panel, "$close", "$volume", 2);
    // 有效秩为 (1,2,3,4) 和 (2,2,4,2)，相关系数是 1/sqrt(15)。
    assert_row(
        &report.comparisons()[0].rows[0],
        4,
        Valid,
        Some("0.258198889747"),
        Some("0.258198889747"),
    );
}

#[test]
fn rank_ic_assigns_midpoints_to_ties_and_preserves_later_rank_positions() {
    let panel = panel(vec![
        cohort(&[("close", &["1"]), ("volume", &["1"])]),
        cohort(&[("close", &["2"]), ("volume", &["1"])]),
        cohort(&[("close", &["3"]), ("volume", &["2"])]),
        cohort(&[("close", &["4"]), ("volume", &["3"])]),
    ]);
    let report = run(&panel, "$close", "$volume", 2);
    // 标签的平均秩为 (1.5, 1.5, 3, 4)，RankIC 为 3/√10。稠密秩会给出原始 IC。
    assert_row(
        &report.comparisons()[0].rows[0],
        4,
        Valid,
        Some("0.943879807449"),
        Some("0.948683298051"),
    );
}

#[test]
fn statistics_cover_every_defined_event_and_ignore_the_rest() {
    let panel = panel(vec![
        cohort(&[("close", &["1", "null", "3"]), ("volume", &["1", "2", "3"])]),
        cohort(&[("close", &["2", "null", "4"]), ("volume", &["2", "3", "4"])]),
        cohort(&[("close", &["3", "3", "2"]), ("volume", &["3", "4", "5"])]),
    ]);
    let report = run(&panel, "$close", "$volume", 2);
    let result = &report.comparisons()[0];
    assert_row(&result.rows[0], 3, Valid, Some("1"), Some("1"));
    assert_row(&result.rows[1], 1, InsufficientObservations, None, None);
    assert_row(&result.rows[2], 3, Valid, Some("-0.5"), Some("-0.5"));
    for stats in [&result.ic_statistics, &result.rank_ic_statistics] {
        assert_eq!(stats.observations, 2);
        assert_eq!(stats.mean, Some(d("0.25")));
        // 两个有效时点的样本标准差为 3√2/4，非年化 IR 为 √2/6。
        assert_eq!(stats.std, Some(d("1.060660171780")));
        assert_eq!(stats.ir, Some(d("0.235702260396")));
        assert_eq!(stats.mean_status, Valid);
        assert_eq!(stats.std_status, Valid);
        assert_eq!(stats.ir_status, Valid);
    }
}

#[test]
fn information_ratio_uses_the_unrounded_sample_deviation() {
    let panel = panel(vec![
        cohort(&[("close", &["1", "1"]), ("volume", &["1", "1"])]),
        cohort(&[("close", &["2", "2"]), ("volume", &["2", "2"])]),
        cohort(&[("close", &["3", "3"]), ("volume", &["3", "1"])]),
    ]);
    let report = run(&panel, "$close", "$volume", 2);
    let result = &report.comparisons()[0];
    assert_row(&result.rows[0], 3, Valid, Some("1"), Some("1"));
    assert_row(&result.rows[1], 3, Valid, Some("0"), Some("0"));
    // (1,0) 的样本标准差和 IR 都等于 √2/2。先舍入分母会使 IR 的末位变为 6。
    for stats in [&result.ic_statistics, &result.rank_ic_statistics] {
        assert_eq!(stats.observations, 2);
        assert_eq!(stats.mean, Some(d("0.5")));
        assert_eq!(stats.std, Some(d("0.707106781187")));
        assert_eq!(stats.ir, Some(d("0.707106781187")));
    }
}

#[test]
fn constant_sides_and_empty_pairs_preserve_the_reason_for_absent_statistics() {
    let panel = panel(vec![
        cohort(&[("close", &["1", "1", "null"]), ("volume", &["1", "4", "1"])]),
        cohort(&[("close", &["1", "2", "null"]), ("volume", &["2", "4", "2"])]),
        cohort(&[("close", &["1", "3", "null"]), ("volume", &["3", "4", "3"])]),
    ]);
    let report = run(&panel, "$close", "$volume", 2);
    let result = &report.comparisons()[0];
    assert_row(&result.rows[0], 3, ZeroVarianceFeature, None, None);
    assert_row(&result.rows[1], 3, ZeroVarianceTarget, None, None);
    assert_row(&result.rows[2], 0, InsufficientObservations, None, None);
    for stats in [&result.ic_statistics, &result.rank_ic_statistics] {
        assert_eq!(stats.observations, 0);
        assert_eq!(stats.mean, None);
        assert_eq!(stats.mean_status, NoValidObservations);
        assert_eq!(stats.std, None);
        assert_eq!(stats.std_status, InsufficientObservations);
        assert_eq!(stats.ir, None);
        assert_eq!(stats.ir_status, InsufficientObservations);
    }
}

#[test]
fn cross_section_factors_run_over_the_aligned_panel() {
    let panel = panel(vec![
        cohort(&[("close", &["1", "2"])]),
        cohort(&[("close", &["2", "4"])]),
        cohort(&[("close", &["3", "1"])]),
        cohort(&[("close", &["4", "3"])]),
    ]);
    let report = run(&panel, "CSDemean($close)", "$close", 2);
    assert_eq!(report.factors()[0].values[0], values(&["-1.5", "-0.5"]));
    for row in &report.comparisons()[0].rows {
        assert_row(row, 4, Valid, Some("1"), Some("1"));
    }
}

#[test]
fn each_factor_target_pair_uses_its_frozen_definitions_axes_and_sample() {
    let times = [10, 30];
    let axes = vec![
        instrument(
            "A.TEST",
            &times,
            cohort(&[
                ("close", &["1", "3"]),
                ("volume", &["0", "3"]),
                ("open", &["5", "1"]),
            ]),
        ),
        instrument(
            "B.TEST",
            &times,
            cohort(&[
                ("close", &["3", "5"]),
                ("volume", &["0", "1"]),
                ("open", &["5", "3"]),
            ]),
        ),
        instrument(
            "C.TEST",
            &times,
            cohort(&[
                ("close", &["5", "7"]),
                ("volume", &["0", "2"]),
                ("open", &["5", "2"]),
            ]),
        ),
    ];
    let ids: Vec<_> = axes.iter().map(|(id, _, _)| id.clone()).collect();
    let ordered = ResearchPanel::new(SNAPSHOT, axes.clone(), 1).unwrap();
    let panel = ResearchPanel::new(SNAPSHOT, axes.into_iter().rev().collect(), 1).unwrap();
    panel.verify_content(ordered.content_digest()).unwrap();
    let plan = plan(
        &[("price", "Mean($close, 2)"), ("quantity", "$volume")],
        &[("today", "$close"), ("opening", "$open")],
        3,
    )
    .unwrap();
    let engine = ResearchEngine::new().unwrap();
    let report = engine.run(&panel, &plan).unwrap();
    assert_eq!(engine.run(&panel, &plan).unwrap(), report);
    assert_eq!(panel.instrument_ids(), ids.as_slice());
    assert_eq!(panel.timestamps(), timestamps(&times).as_slice());
    assert_eq!(report.instruments(), ids);
    assert_eq!(report.timestamps(), timestamps(&times));
    assert_eq!(report.snapshot(), SNAPSHOT);
    assert_eq!(report.content_digest(), panel.content_digest());
    panel.verify_content(report.content_digest()).unwrap();
    assert_eq!(report.warmup(), 1);
    assert_eq!(report.minimum_observations(), 3);
    assert_eq!(report.factors().len(), 2);
    assert_eq!(report.targets().len(), 2);
    for (series, name, fingerprint, matrix) in [
        (
            &report.factors()[0],
            "price",
            FactorExpr::compile("Mean($close, 2)")
                .unwrap()
                .fingerprint()
                .to_owned(),
            [
                values(&["null", "2"]),
                values(&["null", "4"]),
                values(&["null", "6"]),
            ],
        ),
        (
            &report.factors()[1],
            "quantity",
            FactorExpr::compile("$volume")
                .unwrap()
                .fingerprint()
                .to_owned(),
            [
                values(&["0", "3"]),
                values(&["0", "1"]),
                values(&["0", "2"]),
            ],
        ),
        (
            &report.targets()[0],
            "today",
            TargetExpr::compile("$close")
                .unwrap()
                .fingerprint()
                .to_owned(),
            [
                values(&["1", "3"]),
                values(&["3", "5"]),
                values(&["5", "7"]),
            ],
        ),
        (
            &report.targets()[1],
            "opening",
            TargetExpr::compile("$open")
                .unwrap()
                .fingerprint()
                .to_owned(),
            [
                values(&["5", "1"]),
                values(&["5", "3"]),
                values(&["5", "2"]),
            ],
        ),
    ] {
        assert_eq!(series.name, name);
        assert_eq!(series.fingerprint, fingerprint);
        assert_eq!(series.values, matrix);
    }
    let expected = [["1", "0.5"], ["-0.5", "-1"]];
    assert_eq!(report.comparisons().len(), 4);
    let mut seen = BTreeSet::new();
    for pair in report.comparisons() {
        assert!(seen.insert((pair.factor_index, pair.target_index)));
        let value = expected[pair.factor_index][pair.target_index];
        assert_eq!(pair.rows.len(), 1);
        assert_row(&pair.rows[0], 3, Valid, Some(value), Some(value));
        for stats in [&pair.ic_statistics, &pair.rank_ic_statistics] {
            assert_eq!(stats.observations, 1);
            assert_eq!(stats.mean, Some(d(value)));
        }
    }
}

#[test]
fn successive_runs_bind_same_named_series_to_each_frozen_input() {
    let runtime = crate::OnlyAlphaRuntime::new().unwrap();
    let prices = |middle| {
        panel(vec![
            cohort(&[("close", &["1", middle, "6"])]),
            cohort(&[("close", &["3", "2", "5"])]),
        ])
    };
    let definitions =
        |factor, target| plan(&[("signal", factor)], &[("label", target)], 2).unwrap();
    let frozen = prices("4");
    let original = definitions("$close", "Lead($close, 1)");
    let run = |plan: &ResearchPlan| runtime.run_research(&frozen, plan).unwrap();
    let check_ic = |report: &ResearchReport, index: usize, value: &str| {
        let row = &report.comparisons()[0].rows[index];
        assert_row(row, 2, Valid, Some(value), Some(value));
    };
    let first = run(&original);
    // 模拟纳秒 1、2、3 的两只标的按收盘价排序，先反转一次，随后保持不变。
    check_ic(&first, 0, "-1");
    check_ic(&first, 1, "1");
    assert_eq!(first.factors()[0].values[0], values(&["1", "4", "6"]));
    assert_eq!(first.targets()[0].values[0], values(&["4", "6", "null"]));
    assert_eq!(first.target_lookahead_steps(), &[1]);
    assert!(first.comparisons()[0].stability.is_none());

    let lagged = definitions("Ref($close, 1)", "Lead($close, 1)");
    let signal = run(&lagged);
    assert_eq!(
        signal.factors()[0].fingerprint,
        lagged.factors[0].1.fingerprint()
    );
    assert_eq!(signal.factors()[0].values[0], values(&["null", "1", "4"]));
    assert_eq!(signal.targets(), first.targets());
    check_ic(&signal, 1, "-1");

    let current = definitions("$close", "$close");
    let label = run(&current);
    assert_eq!(label.factors(), first.factors());
    assert_eq!(
        label.targets()[0].fingerprint,
        current.targets[0].1.fingerprint()
    );
    assert_eq!(label.targets()[0].values[0], values(&["1", "4", "6"]));
    assert_eq!(label.target_lookahead_steps(), &[0]);
    check_ic(&label, 0, "1");

    let interval = TimeSlice {
        start_ns: 1,
        end_ns: 2,
    };
    let statistics = StatisticsPlan::new(vec![interval], vec![]).unwrap();
    let sliced_plan = original.clone().with_statistics(statistics).unwrap();
    let sliced = run(&sliced_plan);
    assert_eq!(
        sliced.factor_report().research().statistics_plan_digest,
        sliced_plan.statistics.digest()
    );
    assert_eq!(sliced.comparisons()[0].rows, first.comparisons()[0].rows);
    let slices = &sliced.comparisons()[0].stability.as_ref().unwrap().slices;
    assert_eq!(slices.len(), 1);
    assert_eq!(slices[0].interval, interval);
    assert_eq!(slices[0].ic.mean, Some(d("-1")));

    // 快照标识、时间轴和名称不变，只替换第一只标的的中间一格。
    let revised = prices("1");
    let changed = runtime.run_research(&revised, &original).unwrap();
    assert_ne!(changed.content_digest(), first.content_digest());
    assert_eq!(changed.content_digest(), revised.content_digest());
    assert_eq!(changed.factors()[0].values[0], values(&["1", "1", "6"]));
    assert_eq!(changed.targets()[0].values[0], values(&["1", "6", "null"]));
    check_ic(&changed, 0, "1");
    check_ic(&changed, 1, "-1");
    assert_eq!(run(&original), first);
}

#[test]
fn frozen_content_digest_binds_the_sample_axes_fields_and_values() {
    let make = |id, times: &[i64], field, first, last, warmup| {
        let columns = cohort(&[(field, &[first, last])]);
        ResearchPanel::new(SNAPSHOT, vec![instrument(id, times, columns)], warmup).unwrap()
    };
    let original = make("A.TEST", &[10, 20], "close", "1", "null", 0);
    let digest = original.content_digest();
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    );
    make("A.TEST", &[10, 20], "close", "1.00", "null", 0)
        .verify_content(digest)
        .unwrap();
    for changed in [
        make("B.TEST", &[10, 20], "close", "1", "null", 0),
        make("A.TEST", &[10, 21], "close", "1", "null", 0),
        make("A.TEST", &[10, 20], "open", "1", "null", 0),
        make("A.TEST", &[10, 20], "close", "1", "0", 0),
        make("A.TEST", &[10, 20], "close", "1", "null", 1),
    ] {
        assert_ne!(changed.content_digest(), digest);
        assert!(changed.verify_content(digest).is_err());
    }
}

#[test]
fn plans_reject_duplicate_names_empty_definitions_and_invalid_minimum() {
    let factors = [("x", "$close"), ("x", "$volume")];
    let targets = [("y", "$close"), ("y", "$volume")];
    assert!(plan(&factors, &targets[..1], 2).is_err());
    assert!(plan(&factors[..1], &targets, 2).is_err());
    assert!(plan(&[], &targets[..1], 2).is_err());
    assert!(plan(&factors[..1], &[], 2).is_err());
    assert!(plan(&factors[..1], &targets[..1], 1).is_err());
    assert!(plan(&[("", "$close")], &targets[..1], 2).is_err());
}

#[test]
fn plan_rejects_a_cross_section_operator_nested_in_a_target() {
    let targets = [
        ("next_close", "Ref($close, -1)"),
        ("adjusted", "Mean(CSDemean($close), 2)"),
    ];
    let failure = plan(&[("price", "$close")], &targets, 2).unwrap_err();
    assert_eq!(failure, Error("RESEARCH_TARGET_SHAPE".into()));
}

#[test]
fn cumulative_dag_budget_counts_both_factor_and_target_work() {
    // 256 个单元格上，一个十万期窗口约需 2560 万工作量，两者叠加超过 5000 万。
    let panel = panel(vec![Cohort::from([("close".into(), vec![None; 256])])]);
    let rolling = "Mean($close, 100000)";
    let engine = ResearchEngine::new().unwrap();
    for (factor, target) in [(rolling, "$close"), ("$close", rolling)] {
        let single_window = plan(&[("price", factor)], &[("label", target)], 2).unwrap();
        engine.run(&panel, &single_window).unwrap();
    }
    let both_windows = plan(&[("price", rolling)], &[("label", rolling)], 2).unwrap();
    let failure = engine.run(&panel, &both_windows).unwrap_err();
    assert_eq!(failure, Error("RESEARCH_RESOURCE_BUDGET".into()));
}

#[test]
fn constant_dags_count_the_panel_columns_scanned_to_determine_series_length() {
    use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};

    let field_count = 5000;
    let columns = (0..field_count)
        .map(|i| (format!("f{i}"), vec![None]))
        .collect();
    let panel = panel(vec![columns]);
    let constant = FactorExpr::compile("1").unwrap();
    assert!(constant.inputs().is_empty());
    let constant_count = MAX_WINDOW_WORK / field_count + 1;
    // 首个因子缺列。若遗漏预算检查，会直接返回缺列错误，避免实际执行全部扫描。
    let mut factors = vec![("missing".into(), FactorExpr::compile("$close").unwrap())];
    factors.extend((0..constant_count).map(|i| (format!("k{i}"), constant.clone())));
    let targets = vec![("label".into(), TargetExpr::compile("1").unwrap())];
    // 单标的、单时点的矩阵格数等于定义数，配对槽位等于因子数乘以标签数。
    assert!(factors.len() + targets.len() < MAX_CELLS);
    assert!(factors.len() * targets.len() < MAX_WINDOW_WORK);
    assert!(constant_count * field_count > MAX_WINDOW_WORK);
    let plan = ResearchPlan::new(factors, targets, 2).unwrap();
    let failure = ResearchEngine::new()
        .unwrap()
        .run(&panel, &plan)
        .unwrap_err();
    assert_eq!(failure, Error("RESEARCH_RESOURCE_BUDGET".into()));
}

#[test]
fn panel_field_name_accepts_the_byte_limit_and_rejects_one_extra_byte() {
    use onlyalpha_calculation::factor_expr::MAX_IDENT_LEN;

    let make = |name: &str| {
        let data = instrument("A.TEST", &[1], cohort(&[(name, &["1"])]));
        ResearchPanel::new(SNAPSHOT, vec![data], 0)
    };
    let at_limit = "x".repeat(MAX_IDENT_LEN);
    make(&at_limit).unwrap();
    let failure = make(&format!("{at_limit}x")).unwrap_err();
    assert_eq!(failure, Error("RESEARCH_PANEL_SCHEMA".into()));
}

#[test]
fn input_budget_counts_every_field_before_digesting_any_cell() {
    let periods = 1000;
    let field_count = onlyalpha_operators::algebra::MAX_CELLS / periods + 1;
    let mut columns: Cohort = (0..field_count)
        .map(|i| (format!("field{i}"), vec![None; periods]))
        .collect();
    // 摘要函数会拒绝此数值。如果先计算摘要，此处会得到数值错误而非预算错误。
    columns.get_mut("field0").unwrap()[0] = Some(d("1e1025"));
    let times: Vec<_> = (0..periods as i64).collect();
    let failure =
        ResearchPanel::new(SNAPSHOT, vec![instrument("A.TEST", &times, columns)], 0).unwrap_err();
    assert_eq!(failure, Error("RESEARCH_RESOURCE_BUDGET".into()));
}

#[test]
fn panel_time_axis_accepts_both_i64_nanosecond_endpoints_and_rejects_their_neighbors() {
    let endpoints = [i64::MIN, i64::MAX];
    let data = instrument("A.TEST", &endpoints, cohort(&[("close", &["1", "2"])]));
    let panel = ResearchPanel::new(SNAPSHOT, vec![data], 0).unwrap();
    assert_eq!(panel.timestamps(), timestamps(&endpoints));
    for outside in [i128::from(i64::MIN) - 1, i128::from(i64::MAX) + 1] {
        let axis = vec![OnlyTimestamp::from_unix_nanos(outside.into())];
        let data = (
            "A.TEST".parse().unwrap(),
            axis,
            cohort(&[("close", &["1"])]),
        );
        let failure = ResearchPanel::new(SNAPSHOT, vec![data], 0).unwrap_err();
        assert_eq!(failure, Error("RESEARCH_PANEL_TIME_AXIS".into()));
    }
}

#[test]
fn a_batch_above_the_comparison_budget_is_rejected_before_evaluation() {
    let panel = panel(vec![cohort(&[("close", &["2"])])]);
    // 缺少 volume 列能区分预算检查和表达式求值，避免测试错误地分配百万个结果。
    let factor = FactorExpr::compile("$volume").unwrap();
    let target = TargetExpr::compile("$close").unwrap();
    let factors = (0..1001)
        .map(|i| (format!("f{i}"), factor.clone()))
        .collect();
    let targets = (0..1000)
        .map(|i| (format!("t{i}"), target.clone()))
        .collect();
    let plan = ResearchPlan::new(factors, targets, 2).unwrap();
    let failure = ResearchEngine::new()
        .unwrap()
        .run(&panel, &plan)
        .unwrap_err();
    assert_eq!(failure, Error("RESEARCH_RESOURCE_BUDGET".into()));
}

#[test]
fn runtime_reports_observed_pairs_signs_and_the_last_timestamp_slice() {
    let times = [i64::MAX - 3, i64::MAX - 2, i64::MAX - 1, i64::MAX];
    let panel = ResearchPanel::new(
        SNAPSHOT,
        vec![
            instrument(
                "A.TEST",
                &times,
                cohort(&[
                    ("close", &["1", "1", "1", "null"]),
                    ("volume", &["1", "3", "2", "1"]),
                ]),
            ),
            instrument(
                "B.TEST",
                &times,
                cohort(&[
                    ("close", &["2", "2", "2", "2"]),
                    ("volume", &["2", "2", "1", "null"]),
                ]),
            ),
            instrument(
                "C.TEST",
                &times,
                cohort(&[
                    ("close", &["3", "3", "3", "3"]),
                    ("volume", &["3", "1", "2", "3"]),
                ]),
            ),
        ],
        0,
    )
    .unwrap();
    let base = plan(
        &[("price", "$close"), ("quantity", "$volume")],
        &[("label", "$volume")],
        2,
    )
    .unwrap();
    let slices = vec![
        TimeSlice {
            start_ns: 0,
            end_ns: 1,
        },
        TimeSlice {
            start_ns: times[0],
            end_ns: times[1].into(),
        },
        TimeSlice {
            start_ns: times[1],
            end_ns: times[2].into(),
        },
        TimeSlice {
            start_ns: times[2],
            end_ns: times[3].into(),
        },
        TimeSlice {
            start_ns: times[3],
            end_ns: i128::from(i64::MAX) + 1,
        },
    ];
    let runtime = crate::OnlyAlphaRuntime::new().unwrap();
    let run_pair = |first: &str, second: &str| {
        let statistics =
            StatisticsPlan::new(slices.clone(), vec![(first.into(), second.into())]).unwrap();
        runtime
            .run_research(&panel, &base.clone().with_statistics(statistics).unwrap())
            .unwrap()
    };
    let report = run_pair("price", "quantity");
    let stats = report.factor_report();
    assert_eq!(stats, run_pair("quantity", "price").factor_report());
    assert_eq!(stats.pairs().len(), 1);
    let pair = &stats.pairs()[0];
    assert!(
        stats.factors()[pair.first_index].fingerprint
            < stats.factors()[pair.second_index].fingerprint
    );
    let comparison = &report.comparisons()[0];
    for (row, pair_row) in comparison.rows.iter().zip(&pair.rows) {
        assert_eq!(pair_row.correlation, row.ic);
        assert_eq!(pair_row.rank_correlation, row.rank_ic);
    }
    let signs = &comparison.ic_statistics.signs;
    assert_eq!(
        (signs.positive_count, signs.negative_count, signs.zero_count),
        (1, 1, 1)
    );
    let coverage = &comparison.coverage;
    assert_eq!(
        (
            coverage.total_timestamp_count,
            coverage.valid_timestamp_count,
            coverage.pair_count_total
        ),
        (4, 3, 10)
    );
    let stability = comparison.stability.as_ref().unwrap();
    assert_eq!(stability.slices[0].coverage.total_timestamp_count, 0);
    assert_eq!(stability.ic.valid_slice_count, 3);
    assert_eq!(stability.ic.min_slice_mean, Some(d("-1")));
    assert_eq!(stability.slices[4].coverage.insufficient_timestamp_count, 1);
    assert_eq!(
        stats.slice_view(0, 4).unwrap()["interval"]["end_ns"],
        "9223372036854775808"
    );
}

#[test]
fn runtime_checks_slice_summary_budget_before_evaluating_missing_fields() {
    let panel = panel(vec![cohort(&[("close", &["2"])])]);
    let factor = FactorExpr::compile("$volume").unwrap();
    let factors = (0..1000)
        .map(|i| (format!("f{i}"), factor.clone()))
        .collect();
    let targets = vec![("label".into(), TargetExpr::compile("$close").unwrap())];
    let slices = (0..999)
        .map(|i| TimeSlice {
            start_ns: i,
            end_ns: i128::from(i) + 1,
        })
        .collect();
    let statistics = StatisticsPlan::new(slices, vec![]).unwrap();
    let plan = ResearchPlan::new(factors, targets, 2)
        .unwrap()
        .with_statistics(statistics)
        .unwrap();
    let failure = crate::OnlyAlphaRuntime::new()
        .unwrap()
        .run_research(&panel, &plan)
        .unwrap_err();
    assert_eq!(failure, Error("RESEARCH_RESOURCE_BUDGET".into()));
}

#[test]
fn factor_pair_rows_and_bindings_are_independent_of_target_presence() {
    use onlyalpha_research_statistics::PairStatus;

    let panel = panel(vec![
        cohort(&[("close", &["1", "1", "4"]), ("volume", &["3", "1", "1"])]),
        cohort(&[("close", &["2", "null", "4"]), ("volume", &["2", "2", "2"])]),
        cohort(&[("close", &["3", "3", "4"]), ("volume", &["1", "null", "3"])]),
    ]);
    let definitions = [("a", "$close"), ("b", "$volume")];
    let pairs = vec![("a".into(), "b".into())];
    let only = ResearchPlan::for_factor_pairs(factors(&definitions), pairs.clone(), 2).unwrap();
    let with_label = plan(&definitions, &[("today", "$close")], 2)
        .unwrap()
        .with_statistics(StatisticsPlan::new(vec![], pairs).unwrap())
        .unwrap();
    let runtime = crate::OnlyAlphaRuntime::new().unwrap();
    let report = runtime.run_research(&panel, &only).unwrap();
    let mixed = runtime.run_research(&panel, &with_label).unwrap();
    let stats = report.factor_report();
    assert!(report.targets().is_empty());
    assert!(stats.targets().is_empty());
    assert!(report.comparisons().is_empty());
    assert_eq!(stats.factors(), mixed.factor_report().factors());
    assert_eq!(stats.pairs(), mixed.factor_report().pairs());
    assert_eq!(stats.pairs().len(), 1);
    let pair = &stats.pairs()[0];
    let rows = &pair.rows;
    assert_eq!(rows[0].sample_count, 3);
    assert_eq!(rows[0].status, PairStatus::Valid);
    assert_eq!(rows[0].correlation, Some(d("-1")));
    assert_eq!(rows[0].rank_correlation, Some(d("-1")));
    assert_eq!(rows[1].sample_count, 1);
    assert_eq!(rows[1].status, PairStatus::InsufficientObservations);
    let constant_side = if stats.factors()[pair.first_index].name == "a" {
        PairStatus::ZeroVarianceFirstFactor
    } else {
        PairStatus::ZeroVarianceSecondFactor
    };
    assert_eq!(rows[2].status, constant_side);
    for row in &rows[1..] {
        assert_eq!(
            (row.correlation.as_ref(), row.rank_correlation.as_ref()),
            (None, None)
        );
    }
}

#[test]
fn factor_pair_only_plans_require_an_applicable_comparison() {
    let definitions = factors(&[("a", "$close"), ("b", "$volume")]);
    let pair = (String::from("a"), String::from("b"));
    let make = |pairs| ResearchPlan::for_factor_pairs(definitions.clone(), pairs, 2);
    for pairs in [vec![], vec![("a".into(), "unknown".into())]] {
        assert_eq!(make(pairs).unwrap_err().0, "RESEARCH_PLAN_INVALID");
    }
    assert_eq!(
        make(vec![pair.clone(), ("b".into(), "a".into())])
            .unwrap_err()
            .0,
        "RESEARCH_FACTOR_PAIR"
    );
    let slice = TimeSlice {
        start_ns: 0,
        end_ns: 1,
    };
    let sliced = StatisticsPlan::new(vec![slice], vec![pair.clone()]).unwrap();
    for statistics in [StatisticsPlan::default(), sliced] {
        assert_eq!(
            statistics.check_budget(3, 1, 0, 2, 0).unwrap_err().0,
            "RESEARCH_PLAN_INVALID"
        );
        let failure = make(vec![pair.clone()])
            .unwrap()
            .with_statistics(statistics)
            .unwrap_err();
        assert_eq!(failure.0, "RESEARCH_PLAN_INVALID");
    }
    let aliases = factors(&[("a", "$close"), ("b", "$close")]);
    let only = ResearchPlan::for_factor_pairs(aliases, vec![pair], 2).unwrap();
    let runtime = crate::OnlyAlphaRuntime::new().unwrap();
    let panel = panel(vec![cohort(&[("close", &["1"])])]);
    assert_eq!(
        runtime.run_research(&panel, &only).unwrap_err().0,
        "RESEARCH_FACTOR_PAIR"
    );
}

#[test]
fn factor_pair_only_budget_rejects_excess_work_before_reading_columns() {
    let panel = panel(vec![Cohort::from([("close".into(), vec![None; 256])])]);
    let definitions = factors(&[
        ("a", "Mean($volume, 100000)"),
        ("b", "Mean($close, 100000)"),
    ]);
    let only =
        ResearchPlan::for_factor_pairs(definitions, vec![("a".into(), "b".into())], 2).unwrap();
    let runtime = crate::OnlyAlphaRuntime::new().unwrap();
    assert_eq!(
        runtime.run_research(&panel, &only).unwrap_err().0,
        "RESEARCH_RESOURCE_BUDGET"
    );
}

#[test]
fn panels_require_a_snapshot_and_aligned_unique_instrument_and_time_axes() {
    let data = |id, times: &[i64]| instrument(id, times, cohort(&[("close", &["1", "2"])]));
    for snapshot in [
        "",
        &SNAPSHOT[..63],
        &SNAPSHOT.to_uppercase(),
        &"g".repeat(64),
    ] {
        assert!(ResearchPanel::new(snapshot, vec![data("A.TEST", &[1, 2])], 0).is_err());
    }
    assert!(ResearchPanel::new(SNAPSHOT, vec![], 0).is_err());
    assert!(ResearchPanel::new(SNAPSHOT, vec![data("A.TEST", &[1, 2])], 2).is_err());
    for times in [&[1, 1][..], &[2, 1], &[1], &[]] {
        assert!(ResearchPanel::new(SNAPSHOT, vec![data("A.TEST", times)], 0).is_err());
    }
    for second in [data("A.TEST", &[1, 2]), data("B.TEST", &[1, 3])] {
        assert!(ResearchPanel::new(SNAPSHOT, vec![data("A.TEST", &[1, 2]), second], 0).is_err());
    }
}

#[test]
fn panel_shape_and_schema_are_strict() {
    let no_fields = instrument("A.TEST", &[1, 2], Cohort::new());
    assert_eq!(
        ResearchPanel::new(SNAPSHOT, vec![no_fields], 0).unwrap_err(),
        Error("RESEARCH_PANEL_NO_FIELDS".into())
    );
    let first = instrument("A.TEST", &[1, 2], cohort(&[("close", &["1", "2"])]));
    for columns in [
        cohort(&[("volume", &["1", "2"])]),
        cohort(&[("close", &["1"])]),
    ] {
        let other = instrument("B.TEST", &[1, 2], columns);
        assert!(ResearchPanel::new(SNAPSHOT, vec![first.clone(), other], 0).is_err());
    }
    let empty = instrument("A.TEST", &[], cohort(&[("close", &[])]));
    assert!(ResearchPanel::new(SNAPSHOT, vec![empty], 0).is_err());
}

#[test]
fn runtime_reuses_frozen_forward_returns_for_ic_and_return_diagnostics() {
    let observed = &[1, 2, 4, 5];
    let panel = ResearchPanel::new(
        SNAPSHOT,
        vec![
            instrument(
                "A.TEST",
                observed,
                cohort(&[
                    ("signal", &["1", "1", "1", "1"]),
                    ("close", &["100", "110", "121", "121"]),
                ]),
            ),
            instrument(
                "B.TEST",
                observed,
                cohort(&[
                    ("signal", &["2", "2", "2", "2"]),
                    ("close", &["100", "120", "132", "132"]),
                ]),
            ),
            instrument(
                "C.TEST",
                observed,
                cohort(&[
                    ("signal", &["3", "3", "3", "3"]),
                    ("close", &["100", "130", "143", "143"]),
                ]),
            ),
            instrument(
                "D.TEST",
                observed,
                cohort(&[
                    ("signal", &["4", "4", "4", "4"]),
                    ("close", &["100", "140", "154", "154"]),
                ]),
            ),
        ],
        0,
    )
    .unwrap();
    let definition =
        ForwardReturnDefinition::new("next_return".into(), "close".into(), "close".into(), 0, 1)
            .unwrap();
    let stats = StatisticsPlan::default()
        .with_research(ResearchOptions {
            grid: Some(
                ExpectedGrid::new(
                    panel.snapshot().to_owned(),
                    panel.content_digest().to_owned(),
                    SNAPSHOT.to_owned(),
                    "frozen_trading_sessions".into(),
                    TimeSlice {
                        start_ns: 1,
                        end_ns: 6,
                    },
                    timestamps(&[1, 2, 3, 4, 5]),
                )
                .unwrap(),
            ),
            diagnostics: Some(DiagnosticsPlan::new(2, vec![2], 1).unwrap()),
            forward_returns: vec![definition.clone()],
            ..ResearchOptions::default()
        })
        .unwrap();
    let research = ResearchPlan::new(
        factors(&[("rank", "$signal")]),
        vec![
            ("next_return".into(), definition.expression().unwrap()),
            ("level".into(), TargetExpr::compile("$close").unwrap()),
            (
                "shifted".into(),
                TargetExpr::compile("Lead($close, 1)").unwrap(),
            ),
        ],
        2,
    )
    .unwrap()
    .with_statistics(stats.clone())
    .unwrap();
    let runtime = crate::OnlyAlphaRuntime::new().unwrap();
    let report = runtime.run_research(&panel, &research).unwrap();
    assert_eq!(report.target_lookahead_steps(), &[1, 0, 1]);
    assert_eq!(report.targets()[0].values[0][0], Some(d("0.1")));
    assert_eq!(report.targets()[1].values[0][0], Some(d("100")));
    assert_eq!(report.targets()[2].values[0][0], Some(d("110")));
    assert_eq!(report.targets()[0].values[0][3], None);
    assert_eq!(report.comparisons()[0].rows[0].ic, Some(d("1")));

    let diagnostics = report.factor_report().research();
    let signal_rows = &diagnostics.factors[0].rows;
    assert_eq!(
        signal_rows[2].rank_autocorrelation.status,
        onlyalpha_research_statistics::DiagnosticStatus::PriorObservationMissing
    );
    assert_eq!(signal_rows[3].prior_observation_index, Some(2));
    assert_eq!(diagnostics.returns.len(), 1);
    let comparison = &diagnostics.returns[0];
    assert_eq!((comparison.factor_index, comparison.target_index), (0, 0));
    let row = &comparison.metrics.rows[0];
    assert_eq!(row.quantiles[0].mean_return.value, Some(d("0.15")));
    assert_eq!(row.quantiles[1].mean_return.value, Some(d("0.35")));
    assert_eq!(row.spread.value, Some(d("0.2")));

    for price_level in ["$close", "Lead($close, 1)"] {
        let wrong = plan(&[("rank", "$signal")], &[("next_return", price_level)], 2).unwrap();
        assert_eq!(
            wrong.with_statistics(stats.clone()).unwrap_err(),
            Error("RESEARCH_RETURN_BINDING".into())
        );
    }
}

#[test]
fn runtime_generic_ic_can_produce_family_bound_significance() {
    use onlyalpha_research_statistics::{
        FamilyDependence, HypothesisInputs, HypothesisOverlapSource, InferenceAlternative,
        InferenceMethod, InferencePlan, InferenceStatus, MultipleTestingMethod, ResearchHypothesis,
        ResearchMeasure, SearchCoverage, TestFamilyPlan, TestWindow,
    };

    let dates = [1, 2, 3, 4, 5];
    let panel = ResearchPanel::new(
        SNAPSHOT,
        [
            ("A.TEST", ["1"; 5], ["1", "1", "3", "1", "3"]),
            ("B.TEST", ["2"; 5], ["2", "3", "1", "2", "2"]),
            ("C.TEST", ["3"; 5], ["3", "2", "2", "3", "1"]),
        ]
        .into_iter()
        .map(|(id, signal, close)| {
            instrument(
                id,
                &dates,
                cohort(&[("signal", &signal), ("close", &close)]),
            )
        })
        .collect(),
        0,
    )
    .unwrap();
    let statistics = StatisticsPlan::default()
        .with_research(ResearchOptions {
            grid: Some(
                ExpectedGrid::new(
                    panel.snapshot().into(),
                    panel.content_digest().into(),
                    "e".repeat(64),
                    "session-close".into(),
                    TimeSlice {
                        start_ns: 1,
                        end_ns: 6,
                    },
                    timestamps(&dates),
                )
                .unwrap(),
            ),
            ..Default::default()
        })
        .unwrap();
    let selected = plan(&[("signal", "$signal")], &[("level", "$close")], 2)
        .unwrap()
        .with_statistics(statistics.clone())
        .unwrap();
    let runtime = crate::OnlyAlphaRuntime::new().unwrap();
    let exploratory = runtime.run_research(&panel, &selected).unwrap();
    let sources = exploratory.factor_report();
    let hypothesis = ResearchHypothesis {
        id: "absolute-level-ic".into(),
        statistics_plan_digest: statistics.digest(),
        snapshot: panel.snapshot().into(),
        panel_digest: panel.content_digest().into(),
        selection_digest: None,
        minimum_cross_section: 2,
        factor_fingerprint: sources.factors()[0].fingerprint.clone(),
        target_fingerprint: sources.targets()[0].fingerprint.clone(),
        measure: ResearchMeasure::PearsonIc,
        window: TestWindow::FullSample,
        sample_window: sources
            .hypothesis_sample_window(TestWindow::FullSample)
            .unwrap(),
        inputs: HypothesisInputs {
            factor_values_digest: sources.factors()[0].values_digest.clone(),
            target_values_digest: sources.targets()[0].values_digest.clone(),
            baseline_values_digest: None,
        },
        declared_overlap_periods: Some(1),
        inference: InferencePlan {
            null_mean: d("0"),
            alpha: d("0.05"),
            alternative: InferenceAlternative::TwoSided,
            minimum_observations: 5,
            method: InferenceMethod::NeweyWest { lag: 1 },
            dependence_assumption: "每期一次点时价格观测，使用一期 Bartlett 滞后".into(),
        },
    };
    let mut unknown = hypothesis.clone();
    unknown.declared_overlap_periods = None;
    assert_eq!(
        sources.infer(&unknown).unwrap().result().status,
        InferenceStatus::UnknownOverlap
    );
    let family = TestFamilyPlan::new(
        vec![hypothesis.clone()],
        MultipleTestingMethod::Holm,
        vec![],
        FamilyDependence::Unrestricted,
        d("0.05"),
        SearchCoverage::DeclaredFamilyOnly,
    )
    .unwrap();
    let selected = selected.with_research_evidence(ResearchRunEvidence {
        family_digest: Some(family.digest().into()),
        ..Default::default()
    });
    let report = runtime.run_research(&panel, &selected).unwrap();
    let inference = report.factor_report().infer(&hypothesis).unwrap();
    assert_eq!(inference.result().status, InferenceStatus::Valid);
    assert_eq!(inference.result().estimate, Some(d("0.2")));
    assert_eq!(
        inference.overlap_source(),
        HypothesisOverlapSource::Declared { periods: 1 }
    );
    let raw_p = inference.result().p_value.clone().unwrap();
    assert!(raw_p > d("0.05") && raw_p < d("1"));
    let input_digest = inference.input_digest().to_owned();
    let corrected = family.evaluate(&[inference]).unwrap();
    assert_eq!(corrected.hypotheses[0].adjusted_p, Some(raw_p));
    assert_eq!(corrected.hypotheses[0].input_digest, input_digest);
    assert_eq!(corrected.hypotheses[0].reject_null, Some(false));
}
