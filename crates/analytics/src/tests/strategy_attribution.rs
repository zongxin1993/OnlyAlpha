use super::*;
use crate::{AttributionPeriod, AttributionPortfolioScope, CycleEventKey};
use onlyalpha_domain::{enums::OnlyCurrencyType, value::OnlyCurrency};

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn value(value: &str) -> Metric<OnlyDecimal> {
    Metric::Value(decimal(value))
}

fn key(unix_nanos: i128, sequence: u64) -> CycleEventKey {
    CycleEventKey {
        unix_nanos,
        sequence,
    }
}

fn evidence() -> AttributionPortfolioEvidence {
    AttributionPortfolioEvidence {
        scope: AttributionPortfolioScope {
            portfolio_id: "account-1".into(),
            source_ref: "frozen-run-1".into(),
        },
        period: AttributionPeriod {
            start: AttributionCut {
                key: key(100, 10),
                identity: "cut-open".into(),
            },
            end: AttributionCut {
                key: key(200, 10),
                identity: "cut-close".into(),
            },
            currency: OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
        },
        source_ref: "frozen-roster".into(),
    }
}

fn binding(cluster: &str, strategy: &str, revision: &str) -> StrategyClusterBinding {
    StrategyClusterBinding {
        cluster_id: cluster.parse().unwrap(),
        strategy_id: strategy.into(),
        strategy_revision: revision.into(),
        ledger_source_ref: format!("ledger-{cluster}"),
    }
}

fn point(value: &str, opening: bool, source_ref: &str) -> StrategyEquityPoint {
    let mut evidence = evidence();
    evidence.source_ref = source_ref.into();
    let cut = if opening {
        evidence.period.start.clone()
    } else {
        evidence.period.end.clone()
    };
    StrategyEquityPoint {
        evidence,
        cut,
        equity: decimal(value),
    }
}

fn cluster(binding: &StrategyClusterBinding, start: &str, end: &str) -> StrategyClusterEquity {
    StrategyClusterEquity {
        cluster_id: binding.cluster_id.clone(),
        start: Some(StrategyClusterEquityPoint {
            binding: binding.clone(),
            point: point(start, true, &format!("{}-open", binding.ledger_source_ref)),
        }),
        end: Some(StrategyClusterEquityPoint {
            binding: binding.clone(),
            point: point(end, false, &format!("{}-close", binding.ledger_source_ref)),
        }),
    }
}

fn flows(events: &[CycleEventKey]) -> AttributionFlowEvidence<'_> {
    let mut evidence = evidence();
    evidence.source_ref = "frozen-capital-flows".into();
    AttributionFlowEvidence {
        evidence,
        kind: AttributionFlowKind::AccountAndStrategyCapital,
        events,
    }
}

fn request<'a>(
    bindings: &'a [StrategyClusterBinding],
    equities: &'a [StrategyClusterEquity],
    start: &'a StrategyEquityPoint,
    end: &'a StrategyEquityPoint,
    flows: Option<&'a AttributionFlowEvidence<'a>>,
) -> StrategyAttributionRequest<'a> {
    StrategyAttributionRequest {
        roster: StrategyAttributionRoster {
            evidence: evidence(),
            coverage: AttributionCoverage::Verified,
            clusters: bindings,
        },
        account_start: Some(start),
        account_end: Some(end),
        cluster_equities: equities,
        flows,
        start_reconciliation: StrategyReconciliationRequirement::Analytical,
        end_reconciliation: StrategyReconciliationRequirement::Analytical,
    }
}

fn reconciliation(
    clusters: &[StrategyClusterBinding],
    opening: bool,
) -> Box<StrategyReconciliationProof<'_>> {
    let mut evidence = evidence();
    evidence.source_ref = "execution-reconciliation".into();
    let cut = if opening {
        evidence.period.start.clone()
    } else {
        evidence.period.end.clone()
    };
    Box::new(StrategyReconciliationProof {
        evidence,
        cut,
        clusters,
        status: StrategyReconciliationStatus::Matched,
    })
}

#[test]
fn checks_flow_capacity_before_submitted_equity() {
    let events = vec![key(150, 1); MAX_OBSERVATIONS + 1];
    let oversized_flows = flows(&events);
    let start = point("0", true, "account-open");
    let end = point("1000", false, "account-close");
    let request = request(&[], &[], &start, &end, Some(&oversized_flows));
    assert_eq!(
        analyze_strategy_attribution(&request),
        Err(AnalyticsError::InvalidInput(
            "too many attribution flow events"
        ))
    );
}

#[test]
fn checks_each_formal_proof_capacity_before_submitted_equity() {
    let bindings = [binding("a", "strategy", "rev-1")];
    let excessive_bindings = vec![bindings[0].clone(); MAX_OBSERVATIONS + 1];
    let equities = [cluster(&bindings[0], "1000", "-1")];
    let start = point("1000", true, "account-open");
    let end = point("1000", false, "account-close");
    for opening in [true, false] {
        let mut request = request(&bindings, &equities, &start, &end, None);
        let proof = StrategyReconciliationRequirement::Formal(Some(reconciliation(
            &excessive_bindings,
            opening,
        )));
        if opening {
            request.start_reconciliation = proof;
        } else {
            request.end_reconciliation = proof;
        }
        assert_eq!(
            analyze_strategy_attribution(&request),
            Err(AnalyticsError::InvalidInput(
                "too many strategy reconciliation clusters"
            ))
        );
    }
}

#[test]
fn attributes_ledger_delta_and_uncovered_account_balance_to_common_opening_equity() {
    let bindings = [
        binding("cluster-b", "strategy-b", "rev-1"),
        binding("cluster-a", "strategy-a", "rev-1"),
    ];
    let equities = [
        cluster(&bindings[0], "400", "408"),
        cluster(&bindings[1], "500", "534"),
    ];
    let start = point("1000", true, "account-open");
    let end = point("1040", false, "account-close");
    let flows = flows(&[]);
    let request = request(&bindings, &equities, &start, &end, Some(&flows));
    let report = analyze_strategy_attribution(&request).unwrap();
    assert_eq!(
        report.calculation_version,
        STRATEGY_ATTRIBUTION_CALCULATION_VERSION
    );
    assert_eq!(report.account_return, value(".04"));
    assert_eq!(report.clusters[0].binding.cluster_id.value(), "cluster-a");
    assert_eq!(report.clusters[0].contribution, value(".034"));
    assert_eq!(report.clusters[1].contribution, value(".008"));
    assert_eq!(report.opening_unattributed_equity, value("100"));
    assert_eq!(report.closing_unattributed_equity, value("98"));
    assert_eq!(report.unattributed_contribution, value("-.002"));
    assert_eq!(report.flow_evidence, Some(flows.evidence));
    assert_eq!(
        report.flow_kind,
        Some(AttributionFlowKind::AccountAndStrategyCapital)
    );
    assert_eq!(
        report.clusters[0]
            .opening_equity
            .as_ref()
            .unwrap()
            .evidence
            .source_ref,
        "ledger-cluster-a-open"
    );
}

#[test]
fn groups_by_strategy_and_revision_and_rounds_after_summing_the_group() {
    let bindings = [
        binding("b", "same", "rev-1"),
        binding("a", "same", "rev-1"),
        binding("c", "same", "rev-2"),
    ];
    let equities = [
        cluster(&bindings[2], "0", "0.0000000000000000005"),
        cluster(&bindings[1], "0", "0.0000000000000000005"),
        cluster(&bindings[0], "0", "0.0000000000000000005"),
    ];
    let start = point("1", true, "account-open");
    let end = point("1.0000000000000000015", false, "account-close");
    let flows = flows(&[]);
    let report =
        analyze_strategy_attribution(&request(&bindings, &equities, &start, &end, Some(&flows)))
            .unwrap();
    assert!(
        report
            .clusters
            .iter()
            .all(|cluster| cluster.contribution == value("0"))
    );
    assert_eq!(report.strategies.len(), 2);
    assert_eq!(report.strategies[0].strategy_revision, "rev-1");
    assert_eq!(report.strategies[0].contribution, value("1e-18"));
    assert_eq!(report.strategies[1].strategy_revision, "rev-2");
    assert_eq!(report.strategies[1].contribution, value("0"));
    assert_eq!(report.account_return, value("2e-18"));
    assert_eq!(report.unattributed_contribution, value("0"));
}

#[test]
fn requires_actual_formal_proof_even_when_complete_balances_equal() {
    let bindings = [binding("a", "one", "rev-1"), binding("b", "two", "rev-1")];
    let equities = [
        cluster(&bindings[0], "600", "632"),
        cluster(&bindings[1], "400", "408"),
    ];
    let start = point("1000", true, "account-open");
    let end = point("1040", false, "account-close");
    let flows = flows(&[]);
    let proof_bindings = [bindings[1].clone(), bindings[0].clone()];
    let mut request = request(&bindings, &equities, &start, &end, Some(&flows));
    request.start_reconciliation =
        StrategyReconciliationRequirement::Formal(Some(reconciliation(&proof_bindings, true)));
    request.end_reconciliation = StrategyReconciliationRequirement::Formal(None);
    let report = analyze_strategy_attribution(&request).unwrap();
    assert_eq!(
        report.closing_unattributed_equity,
        Metric::Unavailable(UnavailableReason::MissingAttributionReconciliation)
    );
    assert_eq!(
        report.unattributed_contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionReconciliation)
    );
    assert_eq!(report.account_return, value(".04"));
    request.end_reconciliation =
        StrategyReconciliationRequirement::Formal(Some(reconciliation(&proof_bindings, false)));
    let report = analyze_strategy_attribution(&request).unwrap();
    assert!(report.start_reconciliation_required && report.end_reconciliation_required);
    assert_eq!(
        report.end_reconciliation_proof.unwrap().source_ref,
        "execution-reconciliation"
    );
    assert_eq!(report.clusters[0].contribution, value(".032"));
    assert_eq!(report.clusters[1].contribution, value(".008"));
    assert_eq!(report.unattributed_contribution, value("0"));
}

#[test]
fn rejects_formal_shortfall_and_overage_even_with_other_evidence_missing() {
    let bindings = [binding("a", "one", "rev-1"), binding("b", "two", "rev-1")];
    let start = point("1000", true, "account-open");
    let end = point("1040", false, "account-close");
    for (first_start, first_end, expected) in [
        (
            "500",
            "534",
            "formal strategy equity does not match account equity",
        ),
        ("600", "634", "strategy equity exceeds account equity"),
    ] {
        let equities = [
            cluster(&bindings[0], first_start, first_end),
            cluster(&bindings[1], "400", "408"),
        ];
        let mut request = request(&bindings, &equities, &start, &end, None);
        request.end_reconciliation = StrategyReconciliationRequirement::Formal(None);
        assert_eq!(
            analyze_strategy_attribution(&request),
            Err(AnalyticsError::InvalidInput(expected))
        );
    }
}

#[test]
fn nonnegative_subset_can_prove_overage_but_not_shortfall() {
    let bindings = [binding("a", "one", "rev-1"), binding("b", "two", "rev-1")];
    let start = point("1000", true, "account-open");
    let end = point("1040", false, "account-close");
    let flows = flows(&[]);
    let subset = [cluster(&bindings[0], "500", "534")];
    let mut request = request(&bindings, &subset, &start, &end, Some(&flows));
    request.end_reconciliation = StrategyReconciliationRequirement::Formal(None);
    let report = analyze_strategy_attribution(&request).unwrap();
    assert_eq!(
        report.closing_unattributed_equity,
        Metric::Unavailable(UnavailableReason::MissingAttributionEquity)
    );
    assert_eq!(
        report.unattributed_contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionEquity)
    );
    assert_eq!(report.account_return, value(".04"));
    let excessive = [cluster(&bindings[0], "500", "1041")];
    request.cluster_equities = &excessive;
    request.roster.coverage = AttributionCoverage::Unverified;
    assert_eq!(
        analyze_strategy_attribution(&request),
        Err(AnalyticsError::InvalidInput(
            "strategy equity exceeds account equity"
        ))
    );
}

#[test]
fn cannot_use_proof_from_another_scope_cut_or_cluster_set() {
    let bindings = [binding("a", "one", "rev-1"), binding("b", "two", "rev-1")];
    let equities = [
        cluster(&bindings[0], "600", "632"),
        cluster(&bindings[1], "400", "408"),
    ];
    let start = point("1000", true, "account-open");
    let end = point("1040", false, "account-close");
    let duplicates = [bindings[0].clone(), bindings[0].clone()];
    let mut wrong_scope = reconciliation(&bindings, false);
    wrong_scope.evidence.scope.source_ref = "another-run".into();
    let mut wrong_key = reconciliation(&bindings, false);
    wrong_key.cut.key.sequence -= 1;
    let mut explicitly_mismatched = reconciliation(&bindings, false);
    explicitly_mismatched.status = StrategyReconciliationStatus::Mismatched;
    for proof in [
        wrong_scope,
        wrong_key,
        reconciliation(&duplicates, false),
        explicitly_mismatched,
    ] {
        let mut request = request(&bindings, &equities, &start, &end, None);
        request.end_reconciliation = StrategyReconciliationRequirement::Formal(Some(proof));
        assert!(matches!(
            analyze_strategy_attribution(&request),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
}

#[test]
fn formal_proof_cannot_be_reused_after_rebinding_the_same_cluster_id() {
    let original = [binding("a", "one", "rev-1")];
    let start = point("1000", true, "account-open");
    let end = point("1040", false, "account-close");
    let combined_flows = flows(&[]);
    let mut revised = original[0].clone();
    revised.strategy_revision = "rev-2".into();
    let mut different_ledger = original[0].clone();
    different_ledger.ledger_source_ref = "different-ledger".into();
    for replacement in [revised, different_ledger] {
        let bindings = [replacement];
        let equities = [cluster(&bindings[0], "1000", "1040")];
        let mut request = request(&bindings, &equities, &start, &end, Some(&combined_flows));
        request.end_reconciliation =
            StrategyReconciliationRequirement::Formal(Some(reconciliation(&original, false)));
        assert_eq!(
            analyze_strategy_attribution(&request),
            Err(AnalyticsError::InvalidInput(
                "strategy reconciliation roster mismatch"
            ))
        );
    }
}

#[test]
fn matched_balances_and_no_external_flow_do_not_prove_no_strategy_transfer() {
    let bindings = [binding("a", "one", "rev-1"), binding("b", "two", "rev-1")];
    let equities = [
        cluster(&bindings[0], "600", "500"),
        cluster(&bindings[1], "400", "500"),
    ];
    let start = point("1000", true, "account-open");
    let end = point("1000", false, "account-close");
    let external_only = AttributionFlowEvidence {
        kind: AttributionFlowKind::AccountExternal,
        ..flows(&[])
    };
    let capital_events = [key(150, 1)];
    let combined_flows = flows(&capital_events);
    let mut request = request(&bindings, &equities, &start, &end, Some(&external_only));
    request.start_reconciliation =
        StrategyReconciliationRequirement::Formal(Some(reconciliation(&bindings, true)));
    request.end_reconciliation =
        StrategyReconciliationRequirement::Formal(Some(reconciliation(&bindings, false)));
    let report = analyze_strategy_attribution(&request).unwrap();
    assert_eq!(report.flow_kind, Some(AttributionFlowKind::AccountExternal));
    assert_eq!(report.opening_unattributed_equity, value("0"));
    assert_eq!(report.closing_unattributed_equity, value("0"));
    for cluster in &report.clusters {
        assert_eq!(
            cluster.contribution,
            Metric::Unavailable(UnavailableReason::MissingAttributionFlowEvidence)
        );
    }
    assert_eq!(
        report.unattributed_contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionFlowEvidence)
    );

    request.flows = Some(&combined_flows);
    let report = analyze_strategy_attribution(&request).unwrap();
    assert_eq!(
        report.clusters[0].contribution,
        Metric::Unavailable(UnavailableReason::AttributionCapitalFlow)
    );
    let external_movement = AttributionFlowEvidence {
        kind: AttributionFlowKind::AccountExternal,
        ..flows(&capital_events)
    };
    request.flows = Some(&external_movement);
    let report = analyze_strategy_attribution(&request).unwrap();
    assert_eq!(
        report.clusters[0].contribution,
        Metric::Unavailable(UnavailableReason::AttributionCapitalFlow)
    );
}

#[test]
fn uses_left_open_right_closed_event_keys_for_capital_flow_evidence() {
    let bindings = [binding("a", "one", "rev-1")];
    let equities = [cluster(&bindings[0], "1000", "1040")];
    let start = point("1000", true, "account-open");
    let end = point("1040", false, "account-close");
    for (event, in_window) in [
        (key(100, 9), false),
        (key(100, 10), false),
        (key(100, 11), true),
        (key(200, 9), true),
        (key(200, 10), true),
        (key(200, 11), false),
    ] {
        let events = [event];
        let flows = flows(&events);
        let report = analyze_strategy_attribution(&request(
            &bindings,
            &equities,
            &start,
            &end,
            Some(&flows),
        ))
        .unwrap();
        let expected = if in_window {
            Metric::Unavailable(UnavailableReason::AttributionCapitalFlow)
        } else {
            value(".04")
        };
        assert_eq!(report.clusters[0].contribution, expected);
    }
    // An outward movement and a later compensating movement still break this bridge.
    let events = [key(120, 1), key(180, 1)];
    let flows = flows(&events);
    let report =
        analyze_strategy_attribution(&request(&bindings, &equities, &start, &end, Some(&flows)))
            .unwrap();
    assert_eq!(
        report.unattributed_contribution,
        Metric::Unavailable(UnavailableReason::AttributionCapitalFlow)
    );
}

#[test]
fn missing_flow_evidence_differs_from_no_flows_and_incomplete_scope_stays_unavailable() {
    let bindings = [binding("a", "one", "rev-1")];
    let equities = [cluster(&bindings[0], "1000", "1040")];
    let start = point("1000", true, "account-open");
    let end = point("1040", false, "account-close");
    let mut request = request(&bindings, &equities, &start, &end, None);
    let report = analyze_strategy_attribution(&request).unwrap();
    assert_eq!(
        report.account_return,
        Metric::Unavailable(UnavailableReason::MissingAttributionFlowEvidence)
    );
    assert_eq!(
        report.unattributed_contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionFlowEvidence)
    );
    let flows = flows(&[]);
    request.flows = Some(&flows);
    request.roster.coverage = AttributionCoverage::Unverified;
    let report = analyze_strategy_attribution(&request).unwrap();
    assert_eq!(
        report.clusters[0].contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionCoverage)
    );
    assert_eq!(report.account_return, value(".04"));
}

#[test]
fn refuses_wrong_revision_cut_scope_and_unrostered_cluster_before_missing_evidence() {
    let bindings = [binding("a", "one", "rev-1")];
    let start = point("1000", true, "account-open");
    let end = point("1040", false, "account-close");
    for defect in ["revision", "cut", "scope", "cluster", "negative"] {
        let mut row = cluster(&bindings[0], "1000", "1040");
        row.start = None;
        let close = row.end.as_mut().unwrap();
        match defect {
            "revision" => close.binding.strategy_revision = "rev-2".into(),
            "cut" => close.point.cut.identity = "wrong-prefix".into(),
            "scope" => close.point.evidence.scope.portfolio_id = "different-account".into(),
            "cluster" => row.cluster_id = "different-cluster".parse().unwrap(),
            "negative" => close.point.equity = decimal("-1"),
            _ => unreachable!(),
        }
        assert!(
            matches!(
                analyze_strategy_attribution(&request(&bindings, &[row], &start, &end, None)),
                Err(AnalyticsError::InvalidInput(_))
            ),
            "{defect}"
        );
    }
    let mut row = cluster(&bindings[0], "1000", "1040");
    row.end = None;
    let flows = flows(&[]);
    let report =
        analyze_strategy_attribution(&request(&bindings, &[row], &start, &end, Some(&flows)))
            .unwrap();
    assert_eq!(report.opening_unattributed_equity, value("0"));
    assert_eq!(
        report.closing_unattributed_equity,
        Metric::Unavailable(UnavailableReason::MissingAttributionEquity)
    );
    assert_eq!(
        report.strategies[0].contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionEquity)
    );
}
