use super::*;
use onlyalpha_calculation::factor_expr::TargetExpr;

#[test]
fn target_dependency_requires_the_exact_frozen_axis() {
    let symbols = ["A.TEST", "B.TEST"].map(|symbol| symbol.parse().unwrap());
    let timestamps_a = [0, 1, 2, 4, 5].map(|t| OnlyTimestamp::from_unix_nanos(t.into()));
    let timestamps_b = [0, 1, 2, 3, 5].map(|t| OnlyTimestamp::from_unix_nanos(t.into()));
    let axis_a = EvaluationAxis {
        snapshot: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        content_digest: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        instruments: &symbols,
        timestamps: &timestamps_a,
        warmup: 0,
    };
    let axis_b = EvaluationAxis {
        timestamps: &timestamps_b,
        ..axis_a
    };
    let signal = [vec![Some(1.into()); 5], vec![Some(2.into()); 5]];
    let label = [
        vec![
            Some(5.into()),
            Some(7.into()),
            Some(9.into()),
            Some(11.into()),
            None,
        ],
        vec![
            Some(10.into()),
            Some(12.into()),
            Some(14.into()),
            Some(16.into()),
            None,
        ],
    ];
    let expression = TargetExpr::compile("Lead($close, 1)").unwrap();
    let target = |axis| {
        TargetSeriesRef(SeriesRef {
            axis,
            name: "next_close",
            fingerprint: expression.fingerprint(),
            values: &label,
        })
    };
    let plan = StatisticsPlan::default()
        .with_research(ResearchOptions {
            walk_forward: Some(
                WalkForwardPlan::new(
                    vec![WalkForwardFold {
                        development: TimeSlice {
                            start_ns: 0,
                            end_ns: 1,
                        },
                        evaluation: TimeSlice {
                            start_ns: 1,
                            end_ns: 4,
                        },
                        minimum_gap_ns: 0,
                    }],
                    vec![],
                )
                .unwrap(),
            ),
            ..ResearchOptions::default()
        })
        .unwrap();
    let run = |axis, dependency| {
        evaluate_with_evidence(
            EvaluationInput {
                axis,
                factors: &[FactorSeriesRef(SeriesRef {
                    axis,
                    name: "signal",
                    fingerprint: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                    values: &signal,
                })],
                targets: &[target(axis)],
                minimum_observations: 2,
            },
            &plan,
            None,
            ResearchEvaluationEvidence {
                target_dependencies: std::slice::from_ref(dependency),
                ..ResearchEvaluationEvidence::default()
            },
        )
    };
    let row_at_two = |report: &FactorReport| {
        let comparison = &report.research().walk_forward.as_ref().unwrap().folds[0].comparisons[0];
        assert_eq!(comparison.confirmation, FoldConfirmation::EvidenceMissing);
        comparison
            .evaluation
            .rows
            .iter()
            .find(|row| row.timestamp == timestamps_a[2])
            .unwrap()
            .eligibility
    };

    let evidence_a = TargetDependencyEvidence::new(target(axis_a), &expression).unwrap();
    let report_a = run(axis_a, &evidence_a).unwrap();
    assert_eq!(
        row_at_two(&report_a),
        FoldSampleStatus::TargetCrossesBoundary
    );
    assert_eq!(
        run(axis_b, &evidence_a).unwrap_err().0,
        "RESEARCH_STATISTICS_BINDING"
    );

    let evidence_b = TargetDependencyEvidence::new(target(axis_b), &expression).unwrap();
    let report_b = run(axis_b, &evidence_b).unwrap();
    assert_eq!(row_at_two(&report_b), FoldSampleStatus::Included);
}
