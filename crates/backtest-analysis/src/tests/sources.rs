use super::*;
use onlyalpha_domain::base::OnlyDomainModel;
use serde_json::json;

struct FixedReader(Result<Option<SourceSnapshot>, SourceReadError>);

impl AttributionSourceReader for FixedReader {
    fn read(
        &self,
        _: &SourcePin,
        _: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        self.0.clone()
    }
}

fn moment(nanos: i128) -> SourceMoment {
    SourceMoment {
        unix_nanos: nanos,
        opening: None,
        closing: None,
        cutoff: None,
    }
}

fn at(boundary: &str, order: Ordering) -> PhaseProof {
    PhaseProof {
        boundary: boundary.into(),
        order,
        source_ref: format!("owner-witness/{boundary}/{order:?}"),
    }
}

fn currency() -> OnlyCurrency {
    OnlyCurrency::from_record(&json!({
        "schema_version": 1,
        "code": "USD",
        "precision": 2,
        "currency_type": "FIAT"
    }))
    .unwrap()
}

fn snapshot() -> SourceSnapshot {
    SourceSnapshot {
        binding: SourceBinding {
            kind: SourceKind::CashReturn,
            source_id: "cash-policy".into(),
            revision: "1".into(),
            snapshot: "frozen-cash-window".into(),
            cutoff: SourceCutoff {
                unix_nanos: 50,
                identity: "report-cut".into(),
                closing: None,
            },
            context: SourceContext {
                run: "run-1".into(),
                portfolio: AttributionPortfolioScope {
                    portfolio_id: "account-1".into(),
                    source_ref: "execution-source".into(),
                },
                period: AttributionPeriod {
                    start: AttributionCut {
                        key: CycleEventKey {
                            unix_nanos: 10,
                            sequence: 0,
                        },
                        identity: "opening".into(),
                    },
                    end: AttributionCut {
                        key: CycleEventKey {
                            unix_nanos: 30,
                            sequence: 9,
                        },
                        identity: "closing".into(),
                    },
                    currency: currency(),
                },
            },
        },
        facts: SourceFacts::CashReturn(Box::new(CashReturnFact {
            source_ref: "rate-window-1".into(),
            value: "0".parse().unwrap(),
            known_at: moment(31),
            acquired_at: Some(moment(32)),
        })),
    }
}

fn pin(snapshot: &SourceSnapshot) -> SourcePin {
    let binding = &snapshot.binding;
    SourcePin {
        kind: binding.kind,
        source_id: binding.source_id.clone(),
        revision: binding.revision.clone(),
        snapshot: binding.snapshot.clone(),
        content_sha256: snapshot.content_sha256(),
        cutoff: binding.cutoff.clone(),
    }
}

#[test]
fn immutable_pin_validates_reader_content_and_selected_owner() {
    let original = snapshot();
    let selected = pin(&original);
    let context = &original.binding.context;
    let read = |record| {
        read_source(
            &FixedReader(Ok(Some(record))),
            Some(&selected),
            SourceKind::CashReturn,
            context,
        )
    };
    assert_eq!(read(original.clone()), Ok(original.clone()));

    let mut altered = original.clone();
    let SourceFacts::CashReturn(fact) = &mut altered.facts else {
        panic!("cash fixture")
    };
    fact.value = "0.01".parse().unwrap();
    assert_eq!(read(altered), Err(SourceIssue::Mismatch));

    for field in ["source", "revision", "snapshot", "cutoff"] {
        let mut inconsistent = original.clone();
        let binding = &mut inconsistent.binding;
        match field {
            "source" => binding.source_id = "different-owner".into(),
            "revision" => binding.revision = "2".into(),
            "snapshot" => binding.snapshot = "another-window".into(),
            _ => binding.cutoff.identity = "new-cutoff".into(),
        }
        let wrong_pin = SourcePin {
            content_sha256: inconsistent.content_sha256(),
            ..selected.clone()
        };
        assert_eq!(
            read_source(
                &FixedReader(Ok(Some(inconsistent))),
                Some(&wrong_pin),
                SourceKind::CashReturn,
                context,
            ),
            Err(SourceIssue::Mismatch),
            "{field}"
        );
    }
}

#[test]
fn matching_bytes_do_not_prove_the_common_context() {
    let original = snapshot();
    for field in [
        "run",
        "account",
        "closing sequence",
        "closing cut",
        "currency",
    ] {
        let mut altered = original.clone();
        let context = &mut altered.binding.context;
        match field {
            "run" => context.run = "run-2".into(),
            "account" => context.portfolio.portfolio_id = "account-2".into(),
            "closing sequence" => context.period.end.key.sequence += 1,
            "closing cut" => context.period.end.identity = "other-closing".into(),
            _ => {
                context.period.currency = OnlyCurrency::from_record(&json!({
                    "schema_version": 1,
                    "code": "EUR",
                    "precision": 2,
                    "currency_type": "FIAT"
                }))
                .unwrap()
            }
        }
        let selected = pin(&altered);
        assert_eq!(
            read_source(
                &FixedReader(Ok(Some(altered))),
                Some(&selected),
                SourceKind::CashReturn,
                &original.binding.context,
            ),
            Err(SourceIssue::ContextMismatch),
            "{field}",
        );
    }
}

#[test]
fn source_absence_and_failure_remain_distinct() {
    let snapshot = snapshot();
    let selected = pin(&snapshot);
    let read = |result| {
        read_source(
            &FixedReader(result),
            Some(&selected),
            SourceKind::CashReturn,
            &snapshot.binding.context,
        )
    };
    assert_eq!(read(Ok(None)), Err(SourceIssue::Missing));
    assert_eq!(
        read(Err(SourceReadError::Unreadable)),
        Err(SourceIssue::Unreadable)
    );
    assert_eq!(
        read(Err(SourceReadError::Mismatch)),
        Err(SourceIssue::Mismatch)
    );
    assert_eq!(
        read_source(
            &FixedReader(Err(SourceReadError::Unreadable)),
            None,
            SourceKind::CashReturn,
            &snapshot.binding.context,
        ),
        Err(SourceIssue::Unselected)
    );
}

#[test]
fn opening_requires_effectiveness_and_visibility_at_the_verified_phase() {
    let bound = &snapshot().binding;
    let mut timing = OpeningTiming {
        effective_at: moment(5),
        known_at: moment(10),
        acquired_at: Some(moment(10)),
        effective_until: None,
    };
    assert_eq!(timing.keys(bound), Err(SourceIssue::UnprovedPhase));
    timing.known_at.opening = Some(at("opening", Ordering::Greater));
    assert_eq!(timing.keys(bound), Err(SourceIssue::InapplicableAtOpening));
    timing.known_at.opening = Some(at("another-opening", Ordering::Less));
    assert_eq!(timing.keys(bound), Err(SourceIssue::Mismatch));
    timing.known_at.opening = Some(at("opening", Ordering::Equal));
    assert_eq!(timing.keys(bound), Err(SourceIssue::UnprovedPhase));
    timing.acquired_at = Some(timing.known_at.clone());
    let (_, known) = timing.keys(bound).unwrap().unwrap();
    assert_eq!(known, bound.context.period.start.key);
    timing.effective_until = Some(SourceMoment {
        opening: Some(at("opening", Ordering::Equal)),
        ..moment(10)
    });
    assert_eq!(timing.keys(bound), Err(SourceIssue::InapplicableAtOpening));
    timing.effective_until.as_mut().unwrap().opening = Some(at("opening", Ordering::Greater));
    assert!(timing.keys(bound).unwrap().is_some());
}

#[test]
fn realized_publication_requires_a_comparable_close_and_frozen_cutoff() {
    let bound = &snapshot().binding;
    let observe = |publication: &SourceMoment| publication.realized_key(bound, Some(publication));
    assert_eq!(observe(&moment(29)), Err(SourceIssue::Invalid));
    assert_eq!(observe(&moment(30)), Err(SourceIssue::UnprovedPhase));
    assert_eq!(observe(&moment(51)), Err(SourceIssue::OutsideCutoff));
    let mut closure = moment(30);
    closure.closing = Some(at("closing", Ordering::Less));
    assert_eq!(observe(&closure), Err(SourceIssue::Invalid));
    closure.closing = Some(at("closing", Ordering::Equal));
    assert_eq!(observe(&closure), Ok(Some(bound.context.period.end.key)));
    let mut cutoff = moment(50);
    assert_eq!(observe(&cutoff), Err(SourceIssue::UnprovedPhase));
    cutoff.cutoff = Some(at("report-cut", Ordering::Greater));
    assert_eq!(observe(&cutoff), Err(SourceIssue::OutsideCutoff));
    cutoff.cutoff = Some(at("report-cut", Ordering::Equal));
    assert!(observe(&cutoff).unwrap().is_some());
}

#[test]
fn one_phase_witness_can_bind_the_same_close_and_report_cut() {
    let mut bound = snapshot().binding;
    bound.cutoff = SourceCutoff {
        unix_nanos: bound.context.period.end.key.unix_nanos,
        identity: bound.context.period.end.identity.clone(),
        closing: None,
    };
    let mut publication = moment(bound.cutoff.unix_nanos);
    publication.closing = Some(at(&bound.cutoff.identity, Ordering::Equal));
    assert_eq!(
        publication.realized_key(&bound, Some(&publication)),
        Ok(Some(bound.context.period.end.key))
    );
    publication.cutoff = Some(at(&bound.cutoff.identity, Ordering::Less));
    assert_eq!(
        publication.realized_key(&bound, Some(&publication)),
        Err(SourceIssue::Mismatch)
    );
}

#[test]
fn distinct_same_instant_witnesses_cannot_reverse_close_and_cutoff() {
    let mut bound = snapshot().binding;
    bound.cutoff.unix_nanos = bound.context.period.end.key.unix_nanos;
    assert_eq!(
        bound.cutoff.validate_for(&bound.context.period),
        Err(SourceIssue::UnprovedPhase)
    );
    bound.cutoff.closing = Some(at(&bound.context.period.end.identity, Ordering::Less));
    assert_eq!(
        bound.cutoff.validate_for(&bound.context.period),
        Err(SourceIssue::Mismatch)
    );
    bound.cutoff.closing = Some(at("foreign-close", Ordering::Greater));
    assert_eq!(
        bound.cutoff.validate_for(&bound.context.period),
        Err(SourceIssue::Mismatch)
    );
    bound.cutoff.closing = Some(at(&bound.context.period.end.identity, Ordering::Greater));
    assert_eq!(bound.cutoff.validate_for(&bound.context.period), Ok(()));
    let mut publication = moment(bound.cutoff.unix_nanos);
    publication.closing = Some(at(&bound.context.period.end.identity, Ordering::Equal));
    publication.cutoff = Some(at(&bound.cutoff.identity, Ordering::Greater));
    assert_eq!(
        publication.realized_key(&bound, Some(&publication)),
        Err(SourceIssue::Mismatch)
    );
    publication.cutoff = Some(at(&bound.cutoff.identity, Ordering::Equal));
    assert_eq!(
        publication.realized_key(&bound, Some(&publication)),
        Err(SourceIssue::Mismatch)
    );
    publication.cutoff = Some(at(&bound.cutoff.identity, Ordering::Less));
    assert_eq!(
        publication.realized_key(&bound, Some(&publication)),
        Ok(Some(bound.context.period.end.key))
    );
}

#[test]
fn publication_cannot_stand_in_for_acquisition() {
    let bound = &snapshot().binding;
    let published = moment(31);
    assert_eq!(
        published.realized_key(bound, None),
        Err(SourceIssue::MissingAcquisition)
    );
    assert_eq!(
        published.realized_key(bound, Some(&moment(51))),
        Err(SourceIssue::OutsideCutoff)
    );
    assert_eq!(
        published.realized_key(bound, Some(&moment(50))),
        Err(SourceIssue::UnprovedPhase)
    );
    assert_eq!(
        published.realized_key(bound, Some(&moment(30))),
        Err(SourceIssue::Invalid)
    );
    let mut timing = OpeningTiming {
        effective_at: moment(5),
        known_at: moment(7),
        acquired_at: None,
        effective_until: None,
    };
    assert_eq!(timing.keys(bound), Err(SourceIssue::MissingAcquisition));
    timing.acquired_at = Some(moment(11));
    assert_eq!(timing.keys(bound), Err(SourceIssue::InapplicableAtOpening));
}

#[test]
fn reported_known_at_uses_acquisition_instant_and_phase() {
    let mut bound = snapshot().binding;
    bound.context.period.start.key.sequence = 4;
    let mut opening = OpeningTiming {
        effective_at: moment(5),
        known_at: moment(7),
        acquired_at: Some(moment(8)),
        effective_until: None,
    };
    let (effective, known) = opening.keys(&bound).unwrap().unwrap();
    assert_eq!(effective.unix_nanos, 5);
    assert_eq!(known.unix_nanos, 8);

    opening.known_at = SourceMoment {
        opening: Some(at("opening", Ordering::Less)),
        ..moment(10)
    };
    opening.acquired_at = Some(SourceMoment {
        opening: Some(at("opening", Ordering::Equal)),
        ..moment(10)
    });
    assert_eq!(
        opening.keys(&bound).unwrap().unwrap().1,
        bound.context.period.start.key
    );

    let realized = moment(31).realized_key(&bound, Some(&moment(32))).unwrap();
    assert_eq!(realized.unwrap().unix_nanos, 32);

    let publication = SourceMoment {
        closing: Some(at("closing", Ordering::Equal)),
        ..moment(30)
    };
    let acquisition = SourceMoment {
        closing: Some(at("closing", Ordering::Greater)),
        ..moment(30)
    };
    assert_eq!(
        publication
            .realized_key(&bound, Some(&acquisition))
            .unwrap(),
        Some(CycleEventKey {
            unix_nanos: bound.context.period.end.key.unix_nanos,
            sequence: bound.context.period.end.key.sequence + 1,
        })
    );
}

#[test]
fn the_pin_commits_acquisition_and_cutoff_witnesses() {
    let mut baseline = snapshot();
    baseline.binding.cutoff.unix_nanos = baseline.binding.context.period.end.key.unix_nanos;
    baseline.binding.cutoff.closing = Some(at("closing", Ordering::Greater));
    let frozen = baseline.content_sha256();
    let mut mutated = baseline.clone();
    let SourceFacts::CashReturn(row) = &mut mutated.facts else {
        panic!("cash fixture")
    };
    row.acquired_at = None;
    assert_ne!(frozen, mutated.content_sha256());
    let mut mutated = baseline;
    mutated.binding.cutoff.closing.as_mut().unwrap().source_ref = "updated-witness".into();
    assert_ne!(frozen, mutated.content_sha256());
}

#[test]
fn optional_benchmark_children_are_bound_and_validated_independently() {
    let mut baseline = snapshot();
    baseline.binding.kind = SourceKind::Benchmark;
    baseline.facts = SourceFacts::Benchmark(Box::new(BenchmarkSnapshot {
        benchmark_id: "official-index".into(),
        version: "constituents-v1".into(),
        total_value: "100".parse().unwrap(),
        positions: Vec::new(),
        cash_value: Some("100".parse().unwrap()),
        cash_return: Some(CashReturnFact {
            source_ref: "cash-invalid-phase".into(),
            value: "0".parse().unwrap(),
            known_at: moment(29),
            acquired_at: Some(moment(29)),
        }),
        timing: OpeningTiming {
            effective_at: moment(4),
            known_at: moment(5),
            acquired_at: Some(moment(6)),
            effective_until: None,
        },
        coverage_ref: Some("composition-proof".into()),
        reference_returns: vec![
            IndustryReferenceFact {
                taxonomy: "fixture".into(),
                version: "1".into(),
                level: "sector".into(),
                group: IndustryGroup::Industry("outside-index".into()),
                source_ref: "return-1".into(),
                value: "1e28".parse().unwrap(),
                known_at: moment(32),
                acquired_at: Some(moment(32)),
            },
            IndustryReferenceFact {
                taxonomy: "fixture".into(),
                version: "1".into(),
                level: "sector".into(),
                group: IndustryGroup::Industry("outside-index".into()),
                source_ref: "return-2".into(),
                value: "0.01".parse().unwrap(),
                known_at: moment(32),
                acquired_at: Some(moment(32)),
            },
        ],
    }));
    let selected = pin(&baseline);
    let read = |record| {
        read_source(
            &FixedReader(Ok(Some(record))),
            Some(&selected),
            SourceKind::Benchmark,
            &baseline.binding.context,
        )
    };
    let accepted = read(baseline.clone()).unwrap();
    let mut reordered = baseline.clone();
    let SourceFacts::Benchmark(benchmark) = &mut reordered.facts else {
        panic!("benchmark fixture")
    };
    benchmark.reference_returns.reverse();
    assert_eq!(read(reordered), Ok(accepted.clone()));
    let SourceFacts::Benchmark(benchmark) = &accepted.facts else {
        panic!("benchmark fixture")
    };
    assert_eq!(
        benchmark
            .cash_return
            .as_ref()
            .unwrap()
            .validate(&accepted.binding),
        Err(SourceIssue::Invalid)
    );
    let mut row_checks = benchmark.reference_returns.iter().map(|row| {
        (
            row.source_ref.as_str(),
            validate_industry_reference(row, &accepted.binding),
        )
    });
    assert!(row_checks.any(|entry| entry == ("return-1", Err(SourceIssue::Invalid))));
    assert!(benchmark.reference_returns.iter().any(|row| {
        row.source_ref == "return-2" && validate_industry_reference(row, &accepted.binding).is_ok()
    }));
    let mut altered = baseline.clone();
    let SourceFacts::Benchmark(benchmark) = &mut altered.facts else {
        panic!("benchmark fixture")
    };
    benchmark.cash_return = None;
    assert_eq!(read(altered), Err(SourceIssue::Mismatch));
}

#[test]
fn evidence_amounts_follow_the_analytics_magnitude_and_scale_limits() {
    assert_eq!(
        amount(&"9999999999999999999999999999".parse().unwrap()),
        Ok(())
    );
    assert_eq!(amount(&"1e-64".parse().unwrap()), Ok(()));
    assert_eq!(amount(&"1e28".parse().unwrap()), Err(SourceIssue::Invalid));
    assert_eq!(amount(&"-1e28".parse().unwrap()), Err(SourceIssue::Invalid));
    assert_eq!(amount(&"1e-65".parse().unwrap()), Err(SourceIssue::Invalid));
}

#[test]
fn canonical_row_digest_ignores_row_order_but_keeps_membership_and_multiplicity() {
    let mut first = snapshot();
    first.binding.kind = SourceKind::Strategy;
    let strategy = |cluster: &str| StrategyIdentityFact {
        cluster: cluster.into(),
        revision: "revision".into(),
        strategy_id: "strategy".into(),
        source_ref: format!("binding/{cluster}"),
    };
    first.facts = SourceFacts::Strategy(vec![strategy("cluster-2"), strategy("cluster-1")]);
    let mut reordered = first.clone();
    let SourceFacts::Strategy(rows) = &mut reordered.facts else {
        panic!("strategy fixture")
    };
    rows.reverse();
    assert_eq!(first.content_sha256(), reordered.content_sha256());
    let selected = pin(&first);
    let read = |snapshot| {
        read_source(
            &FixedReader(Ok(Some(snapshot))),
            Some(&selected),
            SourceKind::Strategy,
            &first.binding.context,
        )
        .unwrap()
    };
    assert_eq!(read(first.clone()), read(reordered.clone()));
    let SourceFacts::Strategy(rows) = &mut reordered.facts else {
        panic!("strategy fixture")
    };
    rows.push(strategy("cluster-1"));
    assert_ne!(first.content_sha256(), reordered.content_sha256());
}
