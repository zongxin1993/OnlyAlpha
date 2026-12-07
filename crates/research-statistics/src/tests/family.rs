use super::*;
use crate::{
    InferenceAlternative, InferenceStatus,
    inference::{InferenceOverlap, infer_mean},
};

const METHODS: [MultipleTestingMethod; 4] = [
    MultipleTestingMethod::Bonferroni,
    MultipleTestingMethod::Holm,
    MultipleTestingMethod::BenjaminiHochberg,
    MultipleTestingMethod::BenjaminiYekutieli,
];

fn decimal(value: &str) -> Decimal {
    value.parse().unwrap()
}

fn p_order(values: &[Decimal]) -> Vec<usize> {
    let mut order: Vec<_> = (0..values.len()).collect();
    order.sort_unstable_by(|&left, &right| values[left].cmp(&values[right]).then(left.cmp(&right)));
    order
}

fn assert_decimal_close(actual: &Decimal, expected: &str) {
    assert!(
        (actual - decimal(expected)).abs() < decimal("1e-18"),
        "{actual} differs from {expected}"
    );
}

#[test]
fn the_four_adjustments_match_an_independent_tied_reference() {
    // 第四项为不可检验时校正算法使用的占位。m=5，H_m=137/60。
    let raw = ["0.02", "0.01", "0.01", "1", "0.04"].map(decimal);
    let order = p_order(&raw);
    let expected = [
        ["0.10", "0.05", "0.05", "1", "0.20"],
        ["0.06", "0.05", "0.05", "1", "0.08"],
        ["0.0333333333333333333", "0.025", "0.025", "1", "0.05"],
        [
            "0.0761111111111111111",
            "0.0570833333333333333",
            "0.0570833333333333333",
            "1",
            "0.1141666666666666667",
        ],
    ];
    for (method, expected) in METHODS.into_iter().zip(expected) {
        let actual = adjusted(&raw, &order, method).unwrap();
        for (value, expected) in actual.iter().zip(expected) {
            assert_decimal_close(value, expected);
        }
        assert_eq!(actual[1], actual[2]);
    }
}

#[test]
fn adjustment_preserves_zero_one_and_distinguishes_adjacent_thresholds() {
    let raw = ["0", "0.0125", "0.0125000000000001", "1"].map(decimal);
    let order = p_order(&raw);
    for method in METHODS {
        let result = adjusted(&raw, &order, method).unwrap();
        assert_eq!(result[0], decimal("0"));
        assert_eq!(result[3], decimal("1"));
    }
    let result = adjusted(&raw, &order, MultipleTestingMethod::Bonferroni).unwrap();
    assert_eq!(result[1], decimal("0.05"));
    assert!(result[2] > decimal("0.05"));
}

fn hypothesis(index: usize) -> ResearchHypothesis {
    ResearchHypothesis {
        id: format!("H{index:06}"),
        statistics_plan_digest: "a".repeat(64),
        snapshot: "b".repeat(64),
        panel_digest: "c".repeat(64),
        selection_digest: Some("d".repeat(64)),
        minimum_cross_section: 2,
        factor_fingerprint: format!("{index:064x}"),
        target_fingerprint: "e".repeat(64),
        measure: ResearchMeasure::PearsonIc,
        window: TestWindow::FullSample,
        sample_window: TimeSlice {
            start_ns: 0,
            end_ns: 4,
        },
        inputs: HypothesisInputs {
            factor_values_digest: "1".repeat(64),
            target_values_digest: "2".repeat(64),
            baseline_values_digest: None,
        },
        declared_overlap_periods: Some(1),
        inference: InferencePlan {
            null_mean: decimal("0"),
            alpha: decimal("0.05"),
            alternative: InferenceAlternative::TwoSided,
            minimum_observations: 2,
            method: InferenceMethod::NeweyWest { lag: 1 },
            dependence_assumption: "按已核对的相邻交易期推断".to_owned(),
        },
    }
}

fn family(
    hypotheses: Vec<ResearchHypothesis>,
    primary: MultipleTestingMethod,
    sensitivity: Vec<MultipleTestingMethod>,
    dependence: FamilyDependence,
) -> Result<TestFamilyPlan, Error> {
    TestFamilyPlan::new(
        hypotheses,
        primary,
        sensitivity,
        dependence,
        decimal("0.05"),
        SearchCoverage::DeclaredFamilyOnly,
    )
}

fn mean_grid() -> [Cell; 4] {
    ["0.5", "0.6", "0.7", "0.8"].map(|value| Some(decimal(value)))
}

fn mean_result(plan: &InferencePlan, observed: bool) -> InferenceResult {
    let grid = mean_grid();
    infer_mean(
        observed.then_some(grid.as_slice()),
        InferenceOverlap::Known { periods: 1 },
        plan,
    )
    .unwrap()
}

fn bound_evidence(
    family: &TestFamilyPlan,
    hypothesis: &ResearchHypothesis,
    result: &InferenceResult,
) -> InferenceEvidence {
    let inputs = hypothesis.inputs.clone();
    let overlap_source = HypothesisOverlapSource::Declared { periods: 1 };
    let has_grid = result.status != InferenceStatus::GridUnavailable;
    let grid_digest = has_grid.then(|| "3".repeat(64));
    let aligned_series_digest = has_grid.then(|| input::column_digest(&mean_grid()).unwrap());
    let input_digest = hypothesis.input_digest(
        &inputs,
        grid_digest.as_deref(),
        aligned_series_digest.as_deref(),
        overlap_source,
    );
    InferenceEvidence {
        hypothesis: hypothesis.clone(),
        family_digest: Some(family.digest().to_owned()),
        inputs,
        grid_digest,
        aligned_series_digest,
        overlap_source,
        input_digest,
        result: result.clone(),
        confirmation: None,
    }
}

#[test]
fn family_keeps_unavailable_members_and_returns_canonical_order() {
    let planned = vec![hypothesis(2), hypothesis(0), hypothesis(1)];
    let primary = MultipleTestingMethod::Bonferroni;
    let sensitivity = vec![
        MultipleTestingMethod::BenjaminiYekutieli,
        MultipleTestingMethod::Holm,
    ];
    let plan = family(
        planned.clone(),
        primary,
        sensitivity.clone(),
        FamilyDependence::Unrestricted,
    )
    .unwrap();
    let reversed = family(
        planned.into_iter().rev().collect(),
        primary,
        sensitivity.into_iter().rev().collect(),
        FamilyDependence::Unrestricted,
    )
    .unwrap();
    assert_eq!(plan.digest(), reversed.digest());
    let hypotheses = plan.hypotheses();
    let tested = mean_result(&hypotheses[0].inference, true);
    let unavailable = mean_result(&hypotheses[2].inference, false);
    let evidence = [
        bound_evidence(&plan, &hypotheses[2], &unavailable),
        bound_evidence(&plan, &hypotheses[1], &tested),
        bound_evidence(&plan, &hypotheses[0], &tested),
    ];
    let report = plan.evaluate(&evidence).unwrap();
    let reordered = [
        evidence[1].clone(),
        evidence[0].clone(),
        evidence[2].clone(),
    ];
    assert_eq!(report, plan.evaluate(&reordered).unwrap());
    assert!(input::fingerprint(&report.input_digest));
    for (item, expected) in report.hypotheses.iter().zip(evidence.iter().rev()) {
        assert_eq!(item.inputs, expected.inputs);
        assert_eq!(item.input_digest, expected.input_digest);
    }
    let canonical: Vec<_> = report
        .hypotheses
        .iter()
        .map(|member| member.id.as_str())
        .collect();
    assert_eq!(canonical, ["H000000", "H000001", "H000002"]);
    let expected = tested.p_value.as_ref().unwrap() * Decimal::from(3u8);
    for member in &report.hypotheses[..2] {
        assert_eq!(member.adjusted_p.as_ref(), Some(&expected));
        assert_eq!(member.reject_null, Some(true));
        assert_eq!(member.sensitivity.len(), 2);
    }
    let member = &report.hypotheses[2];
    assert_eq!(member.inference.status, InferenceStatus::GridUnavailable);
    assert_eq!(
        (member.adjusted_p.clone(), member.reject_null),
        (None, None)
    );
    assert!(
        member
            .sensitivity
            .iter()
            .all(|(_, p_value)| p_value.is_none())
    );
}

#[test]
fn family_rejects_malformed_plans_and_inapplicable_primary_methods() {
    let independent = FamilyDependence::Independent;
    let unrestricted = FamilyDependence::Unrestricted;
    let bh = MultipleTestingMethod::BenjaminiHochberg;
    let by = MultipleTestingMethod::BenjaminiYekutieli;
    let both = vec![hypothesis(0), hypothesis(1)];
    assert!(family(vec![], by, vec![], unrestricted).is_err());
    assert!(family(both.clone(), bh, vec![], unrestricted).is_err());
    assert!(family(both.clone(), bh, vec![], independent).is_ok());
    assert!(
        family(
            both.clone(),
            bh,
            vec![],
            FamilyDependence::PositiveRegressionDependence
        )
        .is_ok()
    );
    assert!(family(both.clone(), by, vec![by], unrestricted).is_err());
    assert!(family(both.clone(), by, vec![bh, bh], unrestricted).is_err());

    let mut duplicate_subject = both[0].clone();
    duplicate_subject.id = "different-label".to_owned();
    assert!(
        family(
            vec![both[0].clone(), duplicate_subject],
            by,
            vec![],
            unrestricted
        )
        .is_err()
    );

    let mut duplicate_id = both[1].clone();
    duplicate_id.id.clone_from(&both[0].id);
    assert!(
        family(
            vec![both[0].clone(), duplicate_id],
            by,
            vec![],
            unrestricted
        )
        .is_err()
    );

    let mut different_method = both[1].clone();
    different_method.inference.method = InferenceMethod::MovingBlockBootstrap {
        block_length: 2,
        replicates: 10,
        seed: [1; 32],
    };
    assert!(
        family(
            vec![both[0].clone(), different_method],
            by,
            vec![],
            unrestricted
        )
        .is_err()
    );

    let mut wrong_alpha = both[1].clone();
    wrong_alpha.inference.alpha = decimal("0.01");
    assert!(family(vec![both[0].clone(), wrong_alpha], by, vec![], unrestricted).is_err());
}

#[test]
fn scientific_hypothesis_identity_ignores_unrelated_plans_and_fold_indices() {
    let bh = MultipleTestingMethod::BenjaminiHochberg;
    let independence = FamilyDependence::Independent;
    let build = |first, second| family(vec![first, second], bh, vec![], independence);
    let original = hypothesis(0);
    let mut alias = original.clone();
    alias.id = "alias".into();
    alias.statistics_plan_digest = "f".repeat(64);
    assert_eq!(
        build(original.clone(), alias.clone()).unwrap_err().0,
        "RESEARCH_HYPOTHESIS_FAMILY"
    );
    alias.inputs.factor_values_digest = "4".repeat(64);
    assert_eq!(
        build(original.clone(), alias.clone()).unwrap_err().0,
        "RESEARCH_HYPOTHESIS_FAMILY"
    );

    let mut first_fold = original.clone();
    first_fold.window = TestWindow::EvaluationFold(0);
    let mut renamed_fold = alias.clone();
    renamed_fold.window = TestWindow::EvaluationFold(7);
    assert_eq!(
        build(first_fold.clone(), renamed_fold.clone())
            .unwrap_err()
            .0,
        "RESEARCH_HYPOTHESIS_FAMILY"
    );
    renamed_fold.sample_window = TimeSlice {
        start_ns: 4,
        end_ns: 8,
    };
    assert_eq!(
        build(first_fold, renamed_fold).unwrap().hypotheses().len(),
        2
    );

    let mut spread = original.clone();
    spread.measure = ResearchMeasure::LongShortSpread { count: 2 };
    let mut renamed_spread = alias.clone();
    renamed_spread.measure = spread.measure.clone();
    renamed_spread.minimum_cross_section = 5;
    assert!(build(spread, renamed_spread).is_err());

    let mut quartile = original;
    quartile.measure = ResearchMeasure::QuantileReturn {
        quantile: 1,
        count: 4,
    };
    alias.measure = ResearchMeasure::QuantileReturn {
        quantile: 1,
        count: 5,
    };
    assert_eq!(build(quartile, alias).unwrap().hypotheses().len(), 2);
}

#[test]
fn cross_kind_sample_aliases_share_a_subject_but_keep_exact_bindings() {
    let mut full = hypothesis(0);
    full.sample_window = TimeSlice {
        start_ns: 3,
        end_ns: 9,
    };
    let mut fold = full.clone();
    fold.window = TestWindow::EvaluationFold(0);
    assert_eq!(full.subject_digest(), fold.subject_digest());

    let build = |items| {
        family(
            items,
            MultipleTestingMethod::BenjaminiHochberg,
            vec![],
            FamilyDependence::Independent,
        )
    };
    assert_ne!(
        build(vec![full.clone()]).unwrap().digest(),
        build(vec![fold.clone()]).unwrap().digest(),
    );
    let overlap = HypothesisOverlapSource::Declared { periods: 1 };
    assert_ne!(
        full.input_digest(&full.inputs, None, None, overlap),
        fold.input_digest(&fold.inputs, None, None, overlap),
    );
    fold.id = "same-sample-via-fold".into();
    assert_eq!(
        build(vec![full.clone(), fold.clone()]).unwrap_err().0,
        "RESEARCH_HYPOTHESIS_FAMILY",
    );

    fold.sample_window.end_ns = 10;
    assert_eq!(build(vec![full, fold]).unwrap().hypotheses().len(), 2);
}

#[test]
fn family_rejects_missing_duplicate_unbound_and_foreign_evidence() {
    let plan = family(
        vec![hypothesis(0), hypothesis(1)],
        MultipleTestingMethod::Holm,
        vec![],
        FamilyDependence::Unrestricted,
    )
    .unwrap();
    let hypotheses = plan.hypotheses();
    let result = mean_result(&hypotheses[0].inference, true);
    let first = bound_evidence(&plan, &hypotheses[0], &result);
    let second = bound_evidence(&plan, &hypotheses[1], &result);
    let check = |evidence: &[InferenceEvidence]| {
        assert_eq!(
            plan.evaluate(evidence).unwrap_err().0,
            "RESEARCH_HYPOTHESIS_FAMILY_MEMBERSHIP"
        );
    };
    check(std::slice::from_ref(&first));
    check(&[first.clone(), first.clone()]);

    let mut unbound = second.clone();
    unbound.family_digest = None;
    check(&[first.clone(), unbound]);

    let other = family(
        hypotheses.to_vec(),
        MultipleTestingMethod::Bonferroni,
        vec![],
        FamilyDependence::Unrestricted,
    )
    .unwrap();
    let foreign = bound_evidence(&other, &hypotheses[1], &result);
    check(&[first.clone(), foreign]);

    let mut foreign = second.clone();
    foreign.hypothesis.target_fingerprint = "f".repeat(64);
    check(&[first.clone(), foreign]);
    let mut substituted = second.clone();
    substituted.inputs.target_values_digest = "4".repeat(64);
    substituted.input_digest = substituted.hypothesis.input_digest(
        &substituted.inputs,
        substituted.grid_digest.as_deref(),
        substituted.aligned_series_digest.as_deref(),
        substituted.overlap_source,
    );
    check(&[first.clone(), substituted]);

    let mut altered_series = second.clone();
    altered_series.aligned_series_digest = Some("5".repeat(64));
    check(&[first.clone(), altered_series]);

    let mut altered_overlap = second.clone();
    altered_overlap.overlap_source = HypothesisOverlapSource::Declared { periods: 2 };
    check(&[first.clone(), altered_overlap]);

    let mut invalid_probability = second;
    invalid_probability.result.p_value = Some(decimal("1.0001"));
    check(&[first, invalid_probability]);
}

#[test]
fn a_complete_family_keeps_all_one_hundred_thousand_members_aligned() {
    let n = 100_000;
    let plan = family(
        (0..n).rev().map(hypothesis).collect(),
        MultipleTestingMethod::Bonferroni,
        vec![],
        FamilyDependence::Unrestricted,
    )
    .unwrap();
    let result = mean_result(&plan.hypotheses()[0].inference, true);
    let expected = (result.p_value.as_ref().unwrap() * Decimal::from(n as u64)).min(decimal("1"));
    let evidence: Vec<_> = plan
        .hypotheses()
        .iter()
        .rev()
        .map(|item| bound_evidence(&plan, item, &result))
        .collect();
    let report = plan.evaluate(&evidence).unwrap();
    assert_eq!(report.hypotheses.len(), n);
    for (member, planned) in report.hypotheses.iter().zip(plan.hypotheses()) {
        assert_eq!(member.id, planned.id);
        assert_eq!(member.adjusted_p.as_ref(), Some(&expected));
    }

    let mut p_values = vec![decimal("1"); n];
    p_values[0] = decimal("0.0000001");
    p_values[n / 2] = decimal("0.0000005");
    p_values[n - 1] = decimal("0.000001");
    let order = p_order(&p_values);
    let bh = adjusted(&p_values, &order, MultipleTestingMethod::BenjaminiHochberg).unwrap();
    assert_eq!(bh[0], decimal("0.01"));
    assert_eq!(bh[n / 2], decimal("0.025"));
    assert_decimal_close(&bh[n - 1], "0.0333333333333333333");
    assert_eq!(bh[1], decimal("1"));
}
