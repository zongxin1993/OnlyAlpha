use super::*;
use crate::{Decimal, FactorSeriesRef, StatisticStatus, TargetSeriesRef};
use onlyalpha_domain::identifiers::OnlyInstrumentId;

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

fn window(start_ns: i64, end_ns: i128) -> TimeSlice {
    TimeSlice { start_ns, end_ns }
}

fn fold(development: TimeSlice, evaluation: TimeSlice, minimum_gap_ns: u64) -> WalkForwardFold {
    WalkForwardFold {
        development,
        evaluation,
        minimum_gap_ns,
    }
}

fn request() -> IncrementalContribution {
    IncrementalContribution {
        baseline: "base".into(),
        enhanced: "plus".into(),
        target: "label".into(),
    }
}

fn plan() -> WalkForwardPlan {
    WalkForwardPlan::new(
        vec![
            fold(window(0, 20), window(30, 50), 10),
            fold(window(0, 30), window(50, 80), 20),
        ],
        vec![request()],
    )
    .unwrap()
}

const DEPENDENCY: FoldTargetDependency<'static> = FoldTargetDependency {
    max_lookahead: Some(1),
    horizon_rows: None,
};

struct Fixture {
    instruments: [OnlyInstrumentId; 3],
    timestamps: [OnlyTimestamp; 8],
    base: [Vec<Cell>; 3],
    plus: [Vec<Cell>; 3],
    label: [Vec<Cell>; 3],
}

impl Fixture {
    fn new() -> Self {
        let values = |value: i32| vec![Some(Decimal::from(value)); 8];
        let mut base = [values(1), values(2), values(3)];
        base[0][6] = Some(Decimal::from(3));
        base[2][6] = Some(Decimal::from(4));
        let mut plus = [values(1), values(2), values(3)];
        plus[0][3] = Some(Decimal::from(3));
        plus[2][3] = Some(Decimal::from(1));
        plus[2][6] = None;
        Self {
            instruments: ["A.TEST", "B.TEST", "C.TEST"].map(|id| id.parse().unwrap()),
            timestamps: [0, 10, 20, 30, 40, 50, 60, 70]
                .map(|nanos| OnlyTimestamp::from_unix_nanos(nanos.into())),
            base,
            plus,
            label: [values(1), values(2), values(3)],
        }
    }

    fn with_input<R>(&self, f: impl FnOnce(EvaluationInput<'_>) -> R) -> R {
        let axis = EvaluationAxis {
            snapshot: A,
            content_digest: B,
            instruments: &self.instruments,
            timestamps: &self.timestamps,
            warmup: 1,
        };
        let factors = [
            FactorSeriesRef(SeriesRef {
                axis,
                name: "base",
                fingerprint: A,
                values: &self.base,
            }),
            FactorSeriesRef(SeriesRef {
                axis,
                name: "plus",
                fingerprint: B,
                values: &self.plus,
            }),
        ];
        let targets = [TargetSeriesRef(SeriesRef {
            axis,
            name: "label",
            fingerprint: C,
            values: &self.label,
        })];
        f(EvaluationInput {
            axis,
            factors: &factors,
            targets: &targets,
            minimum_observations: 2,
        })
    }

    fn evidence(&self, plan: &WalkForwardPlan, fold_index: usize) -> FoldEvidence {
        self.with_input(|input| {
            let mut factors = input::bind(
                input.axis,
                input.factors.iter().map(|reference| reference.0),
            )
            .unwrap();
            let mut targets = input::bind(
                input.axis,
                input.targets.iter().map(|reference| reference.0),
            )
            .unwrap();
            let enhanced = factors.pop().unwrap();
            let baseline = factors.pop().unwrap();
            let target = targets.pop().unwrap();
            let fold = plan.folds[fold_index];
            let event = FoldEvaluationAccess {
                sequence: 5,
                run_digest: D.into(),
            };
            FoldEvidence {
                fold_index,
                walk_forward_plan_digest: plan.digest().into(),
                statistics_plan_digest: A.into(),
                family_digest: C.into(),
                panel_snapshot: A.into(),
                panel_content_digest: B.into(),
                selection_digest: None,
                development_window: fold.development,
                evaluation_window: fold.evaluation,
                development_data: fold.development,
                subject: FoldEvidenceSubject::Incremental {
                    baseline,
                    enhanced,
                    target,
                },
                access: FoldAccessTrace {
                    authority_digest: A.into(),
                    trace_digest: B.into(),
                    freeze_sequence: 4,
                    first_evaluation: event.clone(),
                    current_evaluation: event,
                    evaluation_access_count: 1,
                },
            }
        })
    }

    fn evaluate(
        &self,
        plan: &WalkForwardPlan,
        dependencies: &[FoldTargetDependency<'_>],
        evidence: &[FoldEvidence],
        selection: Option<&[Vec<bool>]>,
    ) -> Result<WalkForwardReport, Error> {
        self.with_input(|input| {
            let factors = input::bind(
                input.axis,
                input.factors.iter().map(|reference| reference.0),
            )?;
            let targets = input::bind(
                input.axis,
                input.targets.iter().map(|reference| reference.0),
            )?;
            evaluate_walk_forward(
                &input,
                &factors,
                &targets,
                selection,
                plan,
                FoldEvaluationContext {
                    targets: dependencies,
                    evidence,
                    statistics_plan_digest: A,
                    family_digest: Some(C),
                    selection_digest: selection.map(|_| B),
                    evaluation_run: Some(D),
                },
            )
        })
    }
}

#[test]
fn forward_folds_reject_overlap_bad_windows_and_unmet_gap() {
    let first = fold(window(0, 20), window(30, 50), 10);
    for invalid in [
        vec![],
        vec![fold(window(0, 20), window(30, 50), 11)],
        vec![fold(window(0, 0), window(30, 50), 10)],
        vec![fold(window(20, 31), window(30, 50), 0)],
        vec![first, fold(window(0, 20), window(40, 60), 20)],
        vec![first, fold(window(0, 10), window(20, 30), 10)],
    ] {
        assert_eq!(
            WalkForwardPlan::new(invalid, vec![]).unwrap_err().0,
            "RESEARCH_FOLD_INTERVAL"
        );
    }
    let original = plan();
    let mut changed = original.folds().to_vec();
    changed[1].minimum_gap_ns -= 1;
    assert_ne!(
        WalkForwardPlan::new(changed, vec![request()])
            .unwrap()
            .digest(),
        original.digest()
    );
    assert_eq!(
        original
            .check_budget(usize::MAX, usize::MAX, usize::MAX, 1)
            .unwrap_err()
            .0,
        "RESEARCH_RESOURCE_BUDGET"
    );
}

#[test]
fn windows_exclude_warmup_crossing_tail_and_unproven_horizon() {
    let fixture = Fixture::new();
    let mut horizon = [true; 8];
    horizon[5] = false;
    let dependency = FoldTargetDependency {
        horizon_rows: Some(&horizon),
        ..DEPENDENCY
    };
    let report = fixture.evaluate(&plan(), &[dependency], &[], None).unwrap();
    let first = &report.folds[0].comparisons[0];
    assert_eq!(first.development.sample_counts.warmup, 1);
    assert_eq!(first.development.sample_counts.target_crosses_boundary, 1);
    assert!(
        first
            .development
            .rows
            .iter()
            .all(|row| row.statistic.is_none())
    );
    assert_eq!(
        first.evaluation.rows[0].timestamp.to_unix_nanos(),
        BigInt::from(30)
    );
    assert_eq!(
        first.evaluation.rows[0].statistic.as_ref().unwrap().ic,
        Some(Decimal::from(1))
    );
    assert_eq!(
        first.evaluation.rows[1].timestamp.to_unix_nanos(),
        BigInt::from(40)
    );
    assert_eq!(
        first.evaluation.rows[1].eligibility,
        FoldSampleStatus::TargetCrossesBoundary
    );
    assert!(first.evaluation.rows[1].statistic.is_none());
    let second = &report.folds[1].comparisons[0].evaluation;
    assert_eq!(second.sample_counts.target_horizon_unavailable, 1);
    assert_eq!(second.sample_counts.target_outside_axis, 1);
    assert_eq!(second.sample_counts.included, 1);
    assert_eq!(second.rows[0].timestamp.to_unix_nanos(), BigInt::from(50));

    let unknown = fixture.evaluate(&plan(), &[], &[], None).unwrap();
    let evaluation = &unknown.folds[0].comparisons[0].evaluation;
    assert_eq!(evaluation.sample_counts.missing_target_dependency, 2);
    assert_eq!(evaluation.ic.observations, 0);
    assert_eq!(
        fixture
            .evaluate(
                &plan(),
                &[FoldTargetDependency {
                    horizon_rows: Some(&[true]),
                    ..DEPENDENCY
                }],
                &[],
                None
            )
            .unwrap_err()
            .0,
        "RESEARCH_FOLD_TARGET"
    );
}

#[test]
fn exact_access_proof_changes_confirmation_and_preserves_numeric_results() {
    let fixture = Fixture::new();
    let plan = plan();
    let verified = fixture.evidence(&plan, 0);
    let mut early = verified.clone();
    early.access.freeze_sequence = early.access.first_evaluation.sequence;
    let mut reused = verified.clone();
    reused.access.first_evaluation.sequence -= 1;
    reused.access.first_evaluation.run_digest = B.into();
    reused.access.freeze_sequence = 3;
    reused.access.evaluation_access_count = 2;
    for (claims, expected) in [
        (vec![], FoldConfirmation::EvidenceMissing),
        (vec![verified], FoldConfirmation::EvidenceConsistent),
        (vec![early], FoldConfirmation::AccessedBeforeFreeze),
        (vec![reused], FoldConfirmation::EvaluationReused),
    ] {
        let result = fixture
            .evaluate(&plan, &[DEPENDENCY], &claims, None)
            .unwrap();
        let fold = &result.folds[0];
        assert_eq!(fold.increments[0].confirmation, expected);
        assert_eq!(
            fold.increments[0].access_trace.as_ref(),
            claims.first().map(|claim| &claim.access)
        );
        assert_eq!(fold.increments[0].delta_ic.mean, Some(Decimal::from(-2)));
        assert_eq!(
            fold.comparisons[0].confirmation,
            FoldConfirmation::EvidenceMissing
        );
    }
}

#[test]
fn comparison_proof_applies_only_to_the_bound_subject_and_fold() {
    let fixture = Fixture::new();
    let plan = plan();
    let mut comparison = fixture.evidence(&plan, 1);
    let FoldEvidenceSubject::Incremental {
        baseline, target, ..
    } = comparison.subject
    else {
        unreachable!();
    };
    comparison.subject = FoldEvidenceSubject::Comparison {
        factor: baseline,
        target,
    };
    let report = fixture
        .evaluate(&plan, &[DEPENDENCY], &[comparison], None)
        .unwrap();
    assert_eq!(
        report.folds[0].comparisons[0].confirmation,
        FoldConfirmation::EvidenceMissing
    );
    assert_eq!(
        report.folds[1].comparisons[0].confirmation,
        FoldConfirmation::EvidenceConsistent
    );
    assert_eq!(
        report.folds[1].comparisons[1].confirmation,
        FoldConfirmation::EvidenceMissing
    );
    assert_eq!(
        report.folds[1].increments[0].confirmation,
        FoldConfirmation::EvidenceMissing
    );
}

#[test]
fn claimed_evidence_must_bind_exact_fold_prediction_run_and_scope() {
    let fixture = Fixture::new();
    let plan = plan();
    let valid = fixture.evidence(&plan, 0);
    let mut wrong_fold = valid.clone();
    wrong_fold.fold_index = 1;
    let mut wrong_prediction = valid.clone();
    let FoldEvidenceSubject::Incremental { enhanced, .. } = &mut wrong_prediction.subject else {
        unreachable!();
    };
    enhanced.values_digest = D.into();
    let mut wrong_family = valid.clone();
    wrong_family.family_digest = D.into();
    let mut wrong_plan = valid.clone();
    wrong_plan.statistics_plan_digest = D.into();
    let mut wrong_panel = valid.clone();
    wrong_panel.panel_content_digest = C.into();
    let mut wrong_run = valid.clone();
    wrong_run.access.current_evaluation.run_digest = A.into();
    for claim in [
        wrong_fold,
        wrong_prediction,
        wrong_family,
        wrong_plan,
        wrong_panel,
        wrong_run,
    ] {
        assert_eq!(
            fixture
                .evaluate(&plan, &[DEPENDENCY], &[claim], None)
                .unwrap_err()
                .0,
            "RESEARCH_FOLD_EVIDENCE_BINDING"
        );
    }
    let mut wrong_scope = valid.clone();
    wrong_scope.development_data = window(0, 21);
    assert_eq!(
        fixture
            .evaluate(&plan, &[DEPENDENCY], &[wrong_scope], None)
            .unwrap_err()
            .0,
        "RESEARCH_FOLD_EVIDENCE_SCOPE"
    );
    let mut invalid_access = valid.clone();
    invalid_access.access.current_evaluation.sequence += 1;
    assert_eq!(
        fixture
            .evaluate(&plan, &[DEPENDENCY], &[invalid_access], None)
            .unwrap_err()
            .0,
        "RESEARCH_FOLD_ACCESS_TRACE"
    );
    assert_eq!(
        fixture
            .evaluate(&plan, &[DEPENDENCY], &[valid.clone(), valid], None)
            .unwrap_err()
            .0,
        "RESEARCH_FOLD_EVIDENCE_DUPLICATE"
    );
}

#[test]
fn incremental_delta_uses_joint_observations_and_keeps_unavailable_status() {
    let fixture = Fixture::new();
    let result = fixture.evaluate(&plan(), &[DEPENDENCY], &[], None).unwrap();
    assert_eq!(
        result.folds[0].increments[0].rows[0].delta_ic,
        Some(Decimal::from(-2))
    );
    let rows = &result.folds[1].increments[0].rows;
    assert_eq!(rows[0].delta_ic, Some(Decimal::from(0)));
    assert_eq!(rows[1].missing_enhanced, 1);
    assert_eq!(rows[1].baseline.as_ref().unwrap().sample_count, 2);
    assert_eq!(rows[1].enhanced.as_ref().unwrap().sample_count, 2);
    assert_eq!(rows[1].delta_ic, Some(Decimal::from(2)));
    assert_eq!(rows[1].delta_rank_ic, Some(Decimal::from(2)));
    assert_eq!(rows[2].eligibility, FoldSampleStatus::TargetOutsideAxis);
    assert_eq!(rows[2].delta_ic, None);
    assert_eq!(
        result.folds[1].increments[0].delta_ic.mean,
        Some(Decimal::from(1))
    );

    let mut membership = vec![vec![true; 3]; 8];
    membership[6][0] = false;
    let result = fixture
        .evaluate(&plan(), &[DEPENDENCY], &[], Some(&membership))
        .unwrap();
    let no_support = &result.folds[1].increments[0].rows[1];
    let baseline = no_support.baseline.as_ref().unwrap();
    assert_eq!(baseline.sample_count, 1);
    assert_eq!(baseline.status, StatisticStatus::InsufficientObservations);
    assert_eq!(no_support.delta_ic, None);
}
