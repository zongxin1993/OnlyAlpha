use super::*;
use crate::{
    Decimal, DiagnosticsPlan, EvaluationAxis, EvaluationInput, ExpectedGrid, FactorSeriesRef,
    FoldEvaluationAccess, FoldEvidence, FoldEvidenceSubject, ForwardReturnDefinition,
    IncrementalContribution, OnlyTimestamp, RedundancyPlan, ResearchEvaluationEvidence,
    ResearchOptions, SeriesRef, StatisticsPlan, TargetSeriesRef, WalkForwardFold, WalkForwardPlan,
    evaluate_with_evidence, input, panel_content_digest,
};
use std::collections::BTreeMap;

const SNAPSHOT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ENHANCED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SOURCE: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const RUN: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

fn slice(start_ns: i64, end_ns: i128) -> TimeSlice {
    TimeSlice { start_ns, end_ns }
}

fn report(minimum_pair_periods: usize) -> FactorReport {
    report_with_settings(minimum_pair_periods, true, true)
}

fn report_with_settings(
    minimum_pair_periods: usize,
    diagnostics: bool,
    has_grid: bool,
) -> FactorReport {
    let instruments = ["A.TEST", "B.TEST", "C.TEST"].map(|id| id.parse().unwrap());
    let timestamps = [0, 10, 20, 30, 40, 50].map(|ns| OnlyTimestamp::from_unix_nanos(ns.into()));
    let prices = [
        [100, 110, 130, 150, 200, 250],
        [100; 6],
        [100, 90, 80, 70, 60, 50],
    ]
    .map(|column| {
        let values = column.map(|price| Some(Decimal::from(price))).to_vec();
        BTreeMap::from([("close".into(), values.clone()), ("open".into(), values)])
    });
    let panel = panel_content_digest(&instruments, &timestamps, &prices, 0, None).unwrap();
    let axis = EvaluationAxis {
        snapshot: SNAPSHOT,
        content_digest: &panel,
        instruments: &instruments,
        timestamps: &timestamps,
        warmup: 0,
    };
    let base = [-1, 0, 1].map(|score| vec![Some(Decimal::from(score)); timestamps.len()]);
    let plus = [1, 0, -1].map(|score| vec![Some(Decimal::from(score)); timestamps.len()]);
    let factors = [
        FactorSeriesRef(SeriesRef {
            axis,
            name: "base",
            fingerprint: SNAPSHOT,
            values: &base,
        }),
        FactorSeriesRef(SeriesRef {
            axis,
            name: "plus",
            fingerprint: ENHANCED,
            values: &plus,
        }),
    ];
    let next =
        ForwardReturnDefinition::new("next".into(), "close".into(), "close".into(), 0, 1).unwrap();
    let two =
        ForwardReturnDefinition::new("two".into(), "open".into(), "close".into(), 1, 3).unwrap();
    let (next_values, next_evidence) = next.evaluate(axis, &prices).unwrap();
    let (two_values, two_evidence) = two.evaluate(axis, &prices).unwrap();
    let targets = [
        TargetSeriesRef(SeriesRef {
            axis,
            name: "next",
            fingerprint: next.fingerprint(),
            values: &next_values,
        }),
        TargetSeriesRef(SeriesRef {
            axis,
            name: "two",
            fingerprint: two.fingerprint(),
            values: &two_values,
        }),
    ];
    let fold = WalkForwardFold {
        development: slice(0, 20),
        evaluation: slice(30, 50),
        minimum_gap_ns: 10,
    };
    let walk_forward = WalkForwardPlan::new(
        vec![fold],
        vec![IncrementalContribution {
            baseline: "base".into(),
            enhanced: "plus".into(),
            target: "next".into(),
        }],
    )
    .unwrap();
    let walk_forward_digest = walk_forward.digest().to_owned();
    let grid = ExpectedGrid::new(
        SNAPSHOT.into(),
        panel.clone(),
        SOURCE.into(),
        "fixture-grid".into(),
        slice(0, 60),
        timestamps.to_vec(),
    )
    .unwrap();
    let plan = StatisticsPlan::default()
        .with_research(ResearchOptions {
            grid: has_grid.then_some(grid),
            diagnostics: diagnostics.then(|| DiagnosticsPlan::new(2, vec![1], 1).unwrap()),
            forward_returns: vec![next.clone(), two.clone()],
            ic_decay: true,
            walk_forward: diagnostics.then_some(walk_forward),
            redundancy: diagnostics.then(|| {
                RedundancyPlan::new(
                    vec!["base".into(), "plus".into()],
                    Decimal::from(0),
                    minimum_pair_periods,
                )
                .unwrap()
            }),
        })
        .unwrap();
    let factor_bindings = input::bind(axis, factors.iter().map(|factor| factor.0)).unwrap();
    let make_evidence = |subject| {
        let access = FoldEvaluationAccess {
            sequence: u64::MAX,
            run_digest: RUN.into(),
        };
        FoldEvidence {
            fold_index: 0,
            walk_forward_plan_digest: walk_forward_digest.clone(),
            statistics_plan_digest: plan.digest(),
            family_digest: SOURCE.into(),
            panel_snapshot: SNAPSHOT.into(),
            panel_content_digest: panel.clone(),
            selection_digest: None,
            development_window: fold.development,
            evaluation_window: fold.evaluation,
            development_data: fold.development,
            subject,
            access: FoldAccessTrace {
                authority_digest: SNAPSHOT.into(),
                trace_digest: ENHANCED.into(),
                freeze_sequence: u64::MAX - 1,
                first_evaluation: access.clone(),
                current_evaluation: access,
                evaluation_access_count: 1,
            },
        }
    };
    let claims = [
        make_evidence(FoldEvidenceSubject::Comparison {
            factor: factor_bindings[0].clone(),
            target: next_evidence.binding().clone(),
        }),
        make_evidence(FoldEvidenceSubject::Incremental {
            baseline: factor_bindings[0].clone(),
            enhanced: factor_bindings[1].clone(),
            target: next_evidence.binding().clone(),
        }),
    ];
    evaluate_with_evidence(
        EvaluationInput {
            axis,
            factors: &factors,
            targets: &targets,
            minimum_observations: 2,
        },
        &plan,
        None,
        ResearchEvaluationEvidence {
            target_dependencies: &[],
            forward_returns: &[next_evidence, two_evidence],
            folds: if diagnostics { &claims } else { &[] },
            family_digest: diagnostics.then_some(SOURCE),
            evaluation_run: diagnostics.then_some(RUN),
        },
    )
    .unwrap()
}

#[test]
fn rank_and_turnover_views_page_the_bound_subject_timeline() {
    let report = report(2);
    let first = report.research_factor_view(0, 0, 1).unwrap();
    assert_eq!(first["factor"]["expression_fingerprint"], SNAPSHOT);
    assert_eq!(
        first["factor"]["values_digest"],
        report.factors()[0].values_digest
    );
    assert_eq!(
        first["conditions"]["panel_content_digest"],
        report.content_digest()
    );
    assert_eq!(first["quantile_count"], 2);
    assert_eq!(first["next_offset"], 1);
    assert_eq!(
        first["rows"][0]["rank_autocorrelation"]["status"],
        "NO_PREHISTORY"
    );
    let second = report.research_factor_view(0, 1, 1).unwrap();
    assert_eq!(second["rows"][0]["ts_event_ns"], "10");
    assert_eq!(second["rows"][0]["prior_observation_ns"], "0");
    assert_eq!(
        second["rows"][0]["rank_autocorrelation"]["decimal_value"],
        "1"
    );

    let quantile = report.research_quantile_turnover_view(0, 2, 1, 1).unwrap();
    assert_eq!(quantile["group"]["quantile"], 2);
    assert_eq!(quantile["rows"][0]["members"]["current_count"], 2);
    assert_eq!(
        quantile["rows"][0]["members"]["turnover"]["decimal_value"],
        "0"
    );
    let top = report.research_top_k_turnover_view(0, 1, 5, 1).unwrap();
    assert_eq!(top["group"]["k"], 1);
    assert_eq!(top["rows"][0]["members"]["entrants"], 0);
    assert_eq!(
        top["rows"][0]["top_k_ties"]["current_boundary_tie_count"],
        0
    );
    assert_eq!(top["next_offset"], Value::Null);

    assert_eq!(
        report.research_factor_view(2, 0, 1).unwrap_err().0,
        "RESEARCH_VIEW_UNKNOWN_FACTOR_DIAGNOSTICS"
    );
    assert_eq!(
        report.research_factor_view(0, 7, 1).unwrap_err().0,
        "RESEARCH_VIEW_INTERVAL"
    );
    assert_eq!(
        report
            .research_factor_view(0, 0, MAX_VIEW_UNITS + 1)
            .unwrap_err()
            .0,
        "RESEARCH_VIEW_BUDGET"
    );
    assert_eq!(
        report
            .research_quantile_turnover_view(0, 0, 0, 1)
            .unwrap_err()
            .0,
        "RESEARCH_VIEW_UNKNOWN_TURNOVER_GROUP"
    );
    assert_eq!(
        report
            .research_top_k_turnover_view(0, 2, 0, 1)
            .unwrap_err()
            .0,
        "RESEARCH_VIEW_UNKNOWN_TURNOVER_GROUP"
    );
}

#[test]
fn decay_views_find_horizons_and_distinguish_own_and_common_support() {
    let report = report(2);
    let points = report.research_ic_decay_points_view(0, 0, 1).unwrap();
    assert_eq!(points["point_count"], 2);
    assert_eq!(points["next_offset"], 1);
    assert_eq!(points["points"][0]["holding_periods"], 1);
    assert_eq!(points["points"][0]["target"]["name"], "next");
    assert_eq!(points["points"][0]["own_support"]["valid_periods"], 5);
    assert_eq!(points["points"][0]["common_support"]["valid_periods"], 3);
    let detail = report.research_ic_decay_view(0, 1, 4, 1).unwrap();
    assert_eq!(detail["next_offset"], 5);
    assert_eq!(detail["rows"][0]["ts_event_ns"], "40");
    assert_eq!(detail["rows"][0]["own_support"]["sample_count"], 3);
    assert_eq!(
        detail["rows"][0]["common_support"]["status"],
        "INSUFFICIENT_OBSERVATIONS"
    );
    assert_eq!(detail["rows"][0]["common_support"]["rank_ic"], Value::Null);
    assert_eq!(
        report.research_ic_decay_points_view(0, 0, 0).unwrap_err().0,
        "RESEARCH_VIEW_INTERVAL"
    );
    assert_eq!(
        report.research_ic_decay_view(0, 3, 0, 1).unwrap_err().0,
        "RESEARCH_VIEW_UNKNOWN_DECAY_HORIZON"
    );
}

#[test]
fn decay_only_views_include_typed_return_fields_and_period_basis() {
    let first_return = json!({
        "entry_field":"close", "entry_offset":0, "exit_field":"close", "exit_offset":1, "holding_periods":1,
    });
    let delayed_return = json!({
        "entry_field":"open", "entry_offset":1, "exit_field":"close", "exit_offset":3, "holding_periods":2,
    });
    for (has_grid, expected_basis) in [
        (true, "EXPECTED_GRID_PERIODS"),
        (false, "OBSERVED_PANEL_ROWS"),
    ] {
        let report = report_with_settings(2, false, has_grid);
        assert_eq!(
            report.research_summary_view()["forward_return_basis"],
            expected_basis
        );
        assert_eq!(
            report.research_return_view(0, 0, 1).unwrap_err().0,
            "RESEARCH_VIEW_UNKNOWN_COMPARISON"
        );
        let points = report.research_ic_decay_points_view(0, 0, 2).unwrap();
        assert_eq!(points["forward_return_basis"], expected_basis);
        assert_eq!(points["points"][0]["forward_return"], first_return);
        assert_eq!(points["points"][1]["forward_return"], delayed_return);
        for (holding_periods, definition) in [(1, &first_return), (2, &delayed_return)] {
            let horizon = report
                .research_ic_decay_view(0, holding_periods, 0, 1)
                .unwrap();
            assert_eq!(horizon["forward_return_basis"], expected_basis);
            assert_eq!(&horizon["forward_return"], definition);
        }
    }
    let report = report(2);
    let returns = report.research_return_view(0, 0, 1).unwrap();
    assert_eq!(returns["forward_return"], first_return);
    assert_eq!(
        returns["conditions"]["forward_return_basis"],
        "EXPECTED_GRID_PERIODS"
    );
}

#[test]
fn fold_views_expose_boundary_exclusion_proof_and_paired_increment() {
    let report = report(2);
    let development = report
        .research_fold_view(0, 0, FoldViewWindow::Development, 1, 1)
        .unwrap();
    assert_eq!(development["window"], "DEVELOPMENT");
    assert_eq!(development["forward_return_basis"], "EXPECTED_GRID_PERIODS");
    assert_eq!(development["fold"]["development"]["end_ns"], "20");
    assert_eq!(development["fold"]["minimum_gap_ns"], "10");
    assert_eq!(development["rows"][0]["ts_event_ns"], "10");
    assert_eq!(
        development["rows"][0]["eligibility"],
        "TARGET_CROSSES_BOUNDARY"
    );
    assert_eq!(development["rows"][0]["statistic"], Value::Null);

    let evaluation = report
        .research_fold_view(0, 0, FoldViewWindow::Evaluation, 0, 1)
        .unwrap();
    assert_eq!(evaluation["window"], "EVALUATION");
    assert_eq!(evaluation["next_offset"], 1);
    assert_eq!(evaluation["rows"][0]["statistic"]["rank_ic"], "-1");
    assert_eq!(evaluation["evaluation_confirmation"], "EVIDENCE_CONSISTENT");
    assert_eq!(
        evaluation["evaluation_access"]["current_evaluation"]["run_digest"],
        RUN
    );
    assert_eq!(
        evaluation["evaluation_access"]["current_evaluation"]["sequence"],
        u64::MAX.to_string()
    );
    let comparison_without_evidence = report
        .research_fold_view(0, 1, FoldViewWindow::Evaluation, 0, 1)
        .unwrap();
    assert_eq!(
        comparison_without_evidence["evaluation_confirmation"],
        "EVIDENCE_MISSING"
    );
    assert_eq!(
        comparison_without_evidence["evaluation_access"],
        Value::Null
    );

    let incremental = report.research_incremental_view(0, 0, 0, 1).unwrap();
    assert_eq!(incremental["baseline"]["name"], "base");
    assert_eq!(incremental["enhanced"]["name"], "plus");
    assert_eq!(
        incremental["evaluation_confirmation"],
        "EVIDENCE_CONSISTENT"
    );
    assert_eq!(incremental["rows"][0]["baseline"]["sample_count"], 3);
    assert_eq!(incremental["rows"][0]["enhanced"]["sample_count"], 3);
    assert_eq!(incremental["rows"][0]["delta_rank_ic"], "2");
    assert_eq!(incremental["delta_rank_ic"]["mean"]["decimal_value"], "2");
    let next = report.research_incremental_view(0, 0, 1, 1).unwrap();
    assert_eq!(next["rows"][0]["eligibility"], "TARGET_CROSSES_BOUNDARY");
    assert_eq!(next["rows"][0]["delta_rank_ic"], Value::Null);
    assert_eq!(next["next_offset"], Value::Null);
    assert_eq!(
        report
            .research_fold_view(1, 0, FoldViewWindow::Evaluation, 0, 1)
            .unwrap_err()
            .0,
        "RESEARCH_VIEW_UNKNOWN_FOLD"
    );
    assert_eq!(
        report.research_incremental_view(0, 1, 0, 1).unwrap_err().0,
        "RESEARCH_VIEW_UNKNOWN_INCREMENTAL"
    );
}

#[test]
fn redundancy_pages_members_and_pairs_without_inventing_clusters() {
    let complete = report(2);
    let first = complete.research_redundancy_cluster_view(0, 0, 1).unwrap();
    assert_eq!(first["linkage"], "COMPLETE");
    assert_eq!(first["member_count"], 2);
    assert_eq!(first["next_offset"], 1);
    assert_eq!(first["members"][0]["name"], "base");
    let second = complete.research_redundancy_cluster_view(0, 1, 1).unwrap();
    assert_eq!(second["members"][0]["name"], "plus");
    assert_eq!(second["next_offset"], Value::Null);
    assert_eq!(
        complete
            .research_redundancy_missing_pairs_view(0, 1)
            .unwrap()["pairs"],
        json!([])
    );

    let incomplete = report(7);
    let pairs = incomplete
        .research_redundancy_missing_pairs_view(0, 1)
        .unwrap();
    assert_eq!(pairs["pair_count"], 1);
    assert_eq!(pairs["pairs"][0]["first"]["name"], "base");
    assert_eq!(pairs["pairs"][0]["second"]["name"], "plus");
    assert_eq!(pairs["pairs"][0]["observed_periods"], 6);
    assert_eq!(pairs["pairs"][0]["status"], "INSUFFICIENT_PAIR_EVIDENCE");
    assert_eq!(
        incomplete
            .research_redundancy_cluster_view(0, 0, 1)
            .unwrap_err()
            .0,
        "RESEARCH_VIEW_UNKNOWN_CLUSTER"
    );
    assert_eq!(
        incomplete
            .research_redundancy_missing_pairs_view(2, 1)
            .unwrap_err()
            .0,
        "RESEARCH_VIEW_INTERVAL"
    );
}

#[test]
fn page_budget_accounts_for_fields_before_rendering_any_rows() {
    let render = |_| panic!("超预算时不得读取行");
    assert_eq!(
        render_page(1000, 0, 1000, 12, render).unwrap_err().0,
        "RESEARCH_VIEW_BUDGET"
    );
    assert!(render_page(1000, 1000, 1, 12, render).unwrap().0.is_empty());
}
