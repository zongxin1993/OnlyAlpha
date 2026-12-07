use super::*;
use crate::{
    industry::{IndustryQuery, MembershipSelection, parse_industry_members},
    industry_archive::{
        IndustryDateBoundary, IndustryDateRules, IndustryInstrumentEvidence,
        IndustryLifecycleWitness, IndustryPhaseWitness, OriginalIndustryPage,
        OriginalIndustryPageReceipt, OriginalIndustryReceipt,
    },
    industry_test_support::complete_taxonomy,
};
use onlyalpha_analytics::{IndustryGroup, Metric, UnavailableReason};
use onlyalpha_backtest_analysis::{
    AssetReturnBasis, AssetReturnFact, AttributionSourceEvidence, BacktestAttributionRequest,
    BacktestAttributionSources, SourceIssue, analyze_backtest_attribution,
};
use onlyalpha_domain::{base::OnlyDomainModel, instrument::OnlyInstrument};
use std::cell::Cell;

use crate::attribution_test_replay as backtest;

struct ConfirmedReceipt(OriginalIndustryReceipt);

impl IndustryReceiptReader for ConfirmedReceipt {
    fn read_receipt(
        &self,
        selection: &IndustryArchiveSelection,
    ) -> Result<Option<OriginalIndustryReceipt>, IndustryArchiveError> {
        Ok((&self.0.selection == selection).then(|| self.0.clone()))
    }
}

struct StoredOriginals {
    pages: Vec<OriginalIndustryPage>,
    available: Cell<bool>,
}

impl IndustryOriginalReader for StoredOriginals {
    fn read_original(
        &self,
        reference: &str,
    ) -> Result<Option<OriginalIndustryPage>, IndustryArchiveError> {
        if !self.available.get() {
            return Err(IndustryArchiveError::Unreadable);
        }
        Ok(self
            .pages
            .iter()
            .find(|page| page.reference == reference)
            .cloned())
    }
}

struct TotalReturn(SourceSnapshot);

impl AttributionSourceReader for TotalReturn {
    fn read(
        &self,
        pin: &SourcePin,
        context: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        assert_eq!(pin, &snapshot_pin(&self.0));
        assert_eq!(context, &self.0.binding.context);
        Ok(Some(self.0.clone()))
    }
}

fn at(unix_nanos: i128) -> IndustryMoment {
    IndustryMoment {
        unix_nanos,
        phase: None,
    }
}

fn archived_industry(
    run: &VerifiedBacktestAttribution,
    calendar: &OnlyTradingCalendar,
    instrument: &OnlyInstrument,
    effective: &str,
    expiry: Option<&str>,
    acquired: IndustryMoment,
) -> (ConfirmedReceipt, StoredOriginals) {
    let selection = IndustryArchiveSelection {
        source_id: "controlled-tushare-delivery".into(),
        capture: "industry-original-capture".into(),
        revision: "issue-1".into(),
        instrument: run.start().instrument().clone(),
    };
    let member = |selection| IndustryQuery::Membership {
        instrument: run.start().instrument().clone(),
        selection,
    };
    let current = member(MembershipSelection::Current);
    let historical = member(MembershipSelection::Historical);
    let row = |flag| {
        json!([
            "600000.SH",
            "801780.SI",
            "银行",
            "801782.SI",
            "850913.SI",
            effective,
            expiry,
            flag
        ])
    };
    let scopes = [
        (
            IndustryQuery::Sw2021LevelOne,
            complete_taxonomy(vec![json!([
                "801780.SI",
                "银行",
                "0",
                "L1",
                "480000",
                "1",
                "SW"
            ])]),
        ),
        (
            current,
            if expiry.is_none() {
                vec![row("Y")]
            } else {
                vec![]
            },
        ),
        (
            historical,
            if expiry.is_some() {
                vec![row("N")]
            } else {
                vec![]
            },
        ),
    ];
    let pages: Vec<_> = scopes
        .iter()
        .enumerate()
        .map(|(index, (query, rows))| {
            let request = query.request_record().unwrap();
            let raw = serde_json::to_vec(&json!({
                "code":0,"data":{"fields":request["fields"].as_str().unwrap().split(',').collect::<Vec<_>>(),
                "items":rows}
            })).unwrap();
            OriginalIndustryPage {
                reference: format!("original-response-{index}"),
                request,
                raw,
            }
        })
        .collect();
    let index = if expiry.is_some() { 2 } else { 1 };
    let parsed = parse_industry_members(&scopes[index].0, &pages[index].raw).unwrap();
    let witnesses = parsed
        .into_iter()
        .map(|member| IndustryLifecycleWitness {
            member,
            publication: Some(at(run.start().time_nanos() - 5_000)),
            publication_ref: Some("original-dated-member-release".into()),
            effective_phase: None,
            expiry_phase: None,
        })
        .collect();
    let receipt = OriginalIndustryReceipt {
        selection,
        instrument_evidence: IndustryInstrumentEvidence {
            instrument: instrument.clone(),
            source_ref: "controlled-exchange-security-record".into(),
        },
        calendar_fingerprint: industry_calendar_fingerprint(calendar),
        original_ref: "separately-retained-original-delivery".into(),
        completeness_ref: Some("confirmed-security-history-coverage".into()),
        complete_at: Some(acquired.clone()),
        date_rules: Some(IndustryDateRules {
            source_ref: "controlled-rule-market-first-session".into(),
            inclusion: IndustryDateBoundary::FirstSessionOpen,
            removal: IndustryDateBoundary::FirstSessionOpen,
        }),
        taxonomy: Some(IndustryTaxonomyWitness {
            source_ref: "controlled-taxonomy-release".into(),
            effective_from: at(run.start().time_nanos() - 86_400_000_000_000),
            effective_until: None,
            published_at: at(run.start().time_nanos() - 9_000),
        }),
        pages: pages
            .iter()
            .map(|page| OriginalIndustryPageReceipt {
                reference: page.reference.clone(),
                request: page.request.clone(),
                raw_sha256: industry_raw_sha256(&page.raw),
                acquired_at: Some(at(acquired.unix_nanos - 10)),
            })
            .collect(),
        lifecycle: witnesses,
    };
    (
        ConfirmedReceipt(receipt),
        StoredOriginals {
            pages,
            available: Cell::new(true),
        },
    )
}

fn cutoff(run: &VerifiedBacktestAttribution) -> SourceCutoff {
    SourceCutoff {
        unix_nanos: run.end().time_nanos() + 10,
        identity: "controlled-report-cutoff".into(),
        closing: None,
    }
}

fn request(industry: &IndustryAttributionReader<'_>) -> BacktestAttributionRequest {
    BacktestAttributionRequest {
        cutoff: industry.cutoff.clone(),
        sources: BacktestAttributionSources {
            industry: industry.pin().unwrap(),
            ..Default::default()
        },
        strategy_requires_formal_reconciliation: false,
    }
}

#[test]
fn verified_callback_closes_consume_the_frozen_industry_and_independent_total_return() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let (receipt, originals) = archived_industry(
        run,
        &calendar,
        &instrument,
        "20250106",
        None,
        at(run.start().time_nanos() - 1_000),
    );
    let industry = IndustryAttributionReader::new(
        run,
        &calendar,
        cutoff(run),
        receipt.0.selection.clone(),
        &receipt,
        &originals,
    )
    .unwrap();
    let mut request = request(&industry);
    let industry_only = analyze_backtest_attribution(run, &request, &industry).unwrap();
    let selection = request.sources.industry.clone().unwrap();
    assert_eq!(
        industry_only.sources[&SourceKind::Industry],
        AttributionSourceEvidence::Consumed(selection.clone()),
    );
    let Metric::Value(report) = &industry_only.absolute_holdings.report.industry else {
        panic!("the confirmed opening classification should be available");
    };
    let bank = report
        .rows
        .iter()
        .find(|row| row.group == IndustryGroup::Industry("480000".into()))
        .unwrap();
    assert_eq!(bank.portfolio_weight, Metric::Value("0.6".parse().unwrap()));
    assert!(matches!(
        bank.portfolio_contribution,
        Metric::Unavailable(_)
    ));

    let total_return = TotalReturn(SourceSnapshot {
        binding: SourceBinding {
            kind: SourceKind::AssetReturns,
            source_id: "controlled-distribution-adjusted-return".into(),
            revision: "1".into(),
            snapshot: "return-original".into(),
            cutoff: industry.cutoff.clone(),
            context: industry.context.clone(),
        },
        facts: SourceFacts::AssetReturns(vec![AssetReturnFact {
            instrument: run.start().instrument().clone(),
            source_ref: "fixture-return-proven-separately".into(),
            value: "0.1".parse().unwrap(),
            known_at: SourceMoment {
                unix_nanos: run.end().time_nanos() + 1,
                opening: None,
                closing: None,
                cutoff: None,
            },
            acquired_at: Some(SourceMoment {
                unix_nanos: run.end().time_nanos() + 2,
                opening: None,
                closing: None,
                cutoff: None,
            }),
            basis: AssetReturnBasis::TotalReturnExcludingAccountFees,
        }]),
    });
    request.sources.asset_returns = Some(snapshot_pin(&total_return.0));
    let industry = industry.with_other_sources(&total_return);
    let first = analyze_backtest_attribution(run, &request, &industry).unwrap();
    let Metric::Value(report) = &first.absolute_holdings.report.industry else {
        panic!("bank contribution expected");
    };
    assert_eq!(report.version, "SW2021");
    let bank = report
        .rows
        .iter()
        .find(|row| row.group == IndustryGroup::Industry("480000".into()))
        .unwrap();
    assert_eq!(
        bank.portfolio_contribution,
        Metric::Value("0.06".parse().unwrap())
    );
    assert_eq!(
        bank.active_contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionBenchmark)
    );

    let (cold_run, cold_calendar, _) = backtest::run();
    let cold_run = cold_run.attribution_window().unwrap();
    let cold = IndustryAttributionReader::new(
        cold_run,
        &cold_calendar,
        cutoff(cold_run),
        receipt.0.selection.clone(),
        &receipt,
        &originals,
    )
    .unwrap()
    .with_other_sources(&total_return);
    assert_eq!(cold.pin().unwrap(), Some(selection));
    assert_eq!(
        analyze_backtest_attribution(cold_run, &request, &cold).unwrap(),
        first
    );
    originals.available.set(false);
    let report = analyze_backtest_attribution(run, &request, &industry).unwrap();
    assert!(matches!(
        report.sources[&SourceKind::Industry],
        AttributionSourceEvidence::Issue {
            reason: SourceIssue::Unreadable,
            ..
        }
    ));
}

#[test]
fn opening_scope_excludes_future_expired_unordered_and_late_records() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let close = run.start().time_nanos();
    for (effective, expiry, acquired, expected) in [
        (
            "20250107",
            None,
            at(close - 1_000),
            SourceIssue::InapplicableAtOpening,
        ),
        (
            "20250103",
            Some("20250106"),
            at(close - 1_000),
            SourceIssue::InapplicableAtOpening,
        ),
        ("20250106", None, at(close), SourceIssue::UnprovedPhase),
        (
            "20250106",
            None,
            at(close + 1_000),
            SourceIssue::InapplicableAtOpening,
        ),
    ] {
        let (receipt, originals) =
            archived_industry(run, &calendar, &instrument, effective, expiry, acquired);
        let reader = IndustryAttributionReader::new(
            run,
            &calendar,
            cutoff(run),
            receipt.0.selection.clone(),
            &receipt,
            &originals,
        )
        .unwrap();
        let report = analyze_backtest_attribution(run, &request(&reader), &reader).unwrap();
        assert!(
            matches!(
                &report.sources[&SourceKind::Industry],
                AttributionSourceEvidence::Omitted { rows, .. }
                    if rows.len() == 1 && rows[0].reason == expected
            ),
            "{effective} {expiry:?} {:?} => {:?}",
            expected,
            report.sources[&SourceKind::Industry]
        );
    }

    let (mut receipt, originals) = archived_industry(
        run,
        &calendar,
        &instrument,
        "20250106",
        None,
        IndustryMoment {
            unix_nanos: close,
            phase: Some(IndustryPhaseWitness {
                cut_identity: run.start().identity().into(),
                order: Ordering::Less,
                source_ref: "confirmed-before-close".into(),
            }),
        },
    );
    receipt.0.pages[2].acquired_at = Some(at(close));
    let reader = IndustryAttributionReader::new(
        run,
        &calendar,
        cutoff(run),
        receipt.0.selection.clone(),
        &receipt,
        &originals,
    )
    .unwrap();
    let report = analyze_backtest_attribution(run, &request(&reader), &reader).unwrap();
    assert!(matches!(
        report.sources[&SourceKind::Industry],
        AttributionSourceEvidence::Consumed(_)
    ));
}

#[test]
fn an_unobserved_required_response_cannot_show_as_acquired() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let (mut receipt, originals) = archived_industry(
        run,
        &calendar,
        &instrument,
        "20250106",
        None,
        at(run.start().time_nanos() - 1_000),
    );
    // A completion timestamp without the original acquisition of every required response
    // cannot attest when the complete history was available.
    receipt.0.pages[2].acquired_at = None;
    let reader = IndustryAttributionReader::new(
        run,
        &calendar,
        cutoff(run),
        receipt.0.selection.clone(),
        &receipt,
        &originals,
    )
    .unwrap();
    let report = analyze_backtest_attribution(run, &request(&reader), &reader).unwrap();
    assert!(matches!(
        &report.sources[&SourceKind::Industry],
        AttributionSourceEvidence::Omitted { rows, .. }
            if rows.len() == 1 && rows[0].reason == SourceIssue::MissingAcquisition
    ));
}

#[test]
fn backdated_membership_is_bounded_by_the_frozen_taxonomy_edition() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let close = run.start().time_nanos();
    let (mut receipt, originals) = archived_industry(
        run,
        &calendar,
        &instrument,
        "20250103",
        None,
        at(close - 1_000),
    );
    receipt.0.taxonomy.as_mut().unwrap().effective_from = at(close + 1_000);
    let reader = IndustryAttributionReader::new(
        run,
        &calendar,
        cutoff(run),
        receipt.0.selection.clone(),
        &receipt,
        &originals,
    )
    .unwrap();
    let report = analyze_backtest_attribution(run, &request(&reader), &reader).unwrap();
    assert!(matches!(
        &report.sources[&SourceKind::Industry],
        AttributionSourceEvidence::Omitted { rows, .. }
            if rows.len() == 1 && rows[0].reason == SourceIssue::InapplicableAtOpening
    ));
}

#[test]
fn a_mapping_from_a_later_security_version_cannot_bind_the_opening_cut() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let (mut receipt, originals) = archived_industry(
        run,
        &calendar,
        &instrument,
        "20250106",
        None,
        at(run.start().time_nanos() - 1_000),
    );
    let mut mapping = instrument.to_record();
    mapping["effective_from"] = json!("2025-01-07T07:00:00Z");
    receipt.0.instrument_evidence.instrument = OnlyInstrument::from_record(&mapping).unwrap();
    let reader = IndustryAttributionReader::new(
        run,
        &calendar,
        cutoff(run),
        receipt.0.selection.clone(),
        &receipt,
        &originals,
    )
    .unwrap();
    assert_eq!(reader.pin(), Err(SourceReadError::Mismatch));
}

#[test]
fn discarded_raw_phases_are_validated_before_interval_intersection() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let close = run.start().time_nanos();
    for member_phase in [true, false] {
        let witness = IndustryPhaseWitness {
            cut_identity: run.start().identity().into(),
            order: Ordering::Less,
            source_ref: "wrong-timestamp-for-verified-cut".into(),
        };
        let (mut receipt, originals) = archived_industry(
            run,
            &calendar,
            &instrument,
            "20250103",
            None,
            at(close - 1_000),
        );
        if member_phase {
            receipt.0.lifecycle[0].effective_phase = Some(witness);
        } else {
            receipt.0.complete_at.as_mut().unwrap().phase = Some(witness);
            receipt.0.pages[2].acquired_at = Some(at(close - 1_000));
        }
        let reader = IndustryAttributionReader::new(
            run,
            &calendar,
            cutoff(run),
            receipt.0.selection.clone(),
            &receipt,
            &originals,
        )
        .unwrap();
        assert_eq!(reader.pin(), Err(SourceReadError::Mismatch));
    }
}

#[test]
fn a_proved_later_edition_boundary_decides_a_coincident_interval() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let close = run.start().time_nanos();
    for (phase, expected) in [
        (Some(Ordering::Greater), SourceIssue::InapplicableAtOpening),
        (Some(Ordering::Less), SourceIssue::UnprovedPhase),
        (None, SourceIssue::UnprovedPhase),
    ] {
        let (mut receipt, originals) = archived_industry(
            run,
            &calendar,
            &instrument,
            "20250106",
            None,
            at(close - 1_000),
        );
        receipt.0.date_rules.as_mut().unwrap().inclusion = IndustryDateBoundary::LastSessionClose;
        receipt.0.taxonomy.as_mut().unwrap().effective_from = IndustryMoment {
            unix_nanos: close,
            phase: phase.map(|order| IndustryPhaseWitness {
                cut_identity: run.start().identity().into(),
                order,
                source_ref: "published-edition-relative-to-close".into(),
            }),
        };
        let reader = IndustryAttributionReader::new(
            run,
            &calendar,
            cutoff(run),
            receipt.0.selection.clone(),
            &receipt,
            &originals,
        )
        .unwrap();
        let report = analyze_backtest_attribution(run, &request(&reader), &reader).unwrap();
        assert!(matches!(
            &report.sources[&SourceKind::Industry],
            AttributionSourceEvidence::Omitted { rows, .. } if rows[0].reason == expected
        ));
    }
}

#[test]
fn a_different_original_confirmed_snapshot_is_a_mismatch_even_with_no_rows() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let (receipt, originals) = archived_industry(
        run,
        &calendar,
        &instrument,
        "20250106",
        None,
        at(run.start().time_nanos() - 1_000),
    );
    let reader = IndustryAttributionReader::new(
        run,
        &calendar,
        cutoff(run),
        receipt.0.selection.clone(),
        &receipt,
        &originals,
    )
    .unwrap();
    let request = request(&reader);
    assert!(request.sources.industry.is_some());

    let mut empty_receipt = ConfirmedReceipt(receipt.0.clone());
    let mut empty_originals = StoredOriginals {
        pages: originals.pages.clone(),
        available: Cell::new(true),
    };
    let current = &mut empty_originals.pages[1].raw;
    let mut record: serde_json::Value = serde_json::from_slice(current).unwrap();
    record["data"]["items"] = json!([]);
    *current = serde_json::to_vec(&record).unwrap();
    empty_receipt.0.pages[1].raw_sha256 = industry_raw_sha256(current);
    empty_receipt.0.lifecycle.clear();
    let changed = IndustryAttributionReader::new(
        run,
        &calendar,
        cutoff(run),
        empty_receipt.0.selection.clone(),
        &empty_receipt,
        &empty_originals,
    )
    .unwrap();
    assert_eq!(changed.pin(), Ok(None));
    let report = analyze_backtest_attribution(run, &request, &changed).unwrap();
    assert!(matches!(
        report.sources[&SourceKind::Industry],
        AttributionSourceEvidence::Issue {
            reason: SourceIssue::Mismatch,
            ..
        }
    ));
}

#[test]
fn a_proved_coincident_cutoff_uses_the_shared_contract_and_freezes_its_witness() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let (receipt, originals) = archived_industry(
        run,
        &calendar,
        &instrument,
        "20250106",
        None,
        at(run.start().time_nanos() - 1_000),
    );
    let mut limit = SourceCutoff {
        identity: "original-report-cutoff-at-close".into(),
        unix_nanos: run.end().time_nanos(),
        closing: None,
    };
    let install = |limit| {
        IndustryAttributionReader::new(
            run,
            &calendar,
            limit,
            receipt.0.selection.clone(),
            &receipt,
            &originals,
        )
    };
    assert!(matches!(
        install(limit.clone()),
        Err(SourceReadError::Mismatch)
    ));
    let mut snapshot_ids = Vec::new();
    for order in [Ordering::Equal, Ordering::Greater, Ordering::Less] {
        limit.closing = Some(PhaseProof {
            boundary: run.end().identity().into(),
            order,
            source_ref: "owner-compared-report-and-close".into(),
        });
        let reader = install(limit.clone());
        if order == Ordering::Less {
            assert!(matches!(reader, Err(SourceReadError::Mismatch)));
            continue;
        }
        let reader = reader.unwrap();
        let request = request(&reader);
        let report = analyze_backtest_attribution(run, &request, &reader).unwrap();
        assert!(matches!(
            report.sources[&SourceKind::Industry],
            AttributionSourceEvidence::Consumed(_)
        ));
        snapshot_ids.push(request.sources.industry.unwrap().snapshot);
    }
    assert_ne!(snapshot_ids[0], snapshot_ids[1]);
}

#[test]
fn compares_same_nanosecond_page_and_completion_with_different_cut_anchors() {
    let (completed, calendar, instrument) = backtest::run();
    let run = completed.attribution_window().unwrap();
    let close = run.end().time_nanos();
    for (cutoff_order, batch_order, page_order, mismatch) in [
        (Ordering::Greater, Ordering::Equal, Ordering::Equal, true),
        (Ordering::Equal, Ordering::Less, Ordering::Equal, true),
        (Ordering::Greater, Ordering::Greater, Ordering::Equal, false),
        (Ordering::Equal, Ordering::Equal, Ordering::Less, false),
    ] {
        let limit = SourceCutoff {
            unix_nanos: close,
            identity: "owner-verified-report-boundary".into(),
            closing: Some(PhaseProof {
                boundary: run.end().identity().into(),
                order: cutoff_order,
                source_ref: "original-common-order".into(),
            }),
        };
        let (mut receipt, originals) = archived_industry(
            run,
            &calendar,
            &instrument,
            "20250106",
            None,
            IndustryMoment {
                unix_nanos: close,
                phase: Some(IndustryPhaseWitness {
                    cut_identity: run.end().identity().into(),
                    order: batch_order,
                    source_ref: "original-completion-phase".into(),
                }),
            },
        );
        receipt.0.pages[2].acquired_at = Some(IndustryMoment {
            unix_nanos: close,
            phase: Some(IndustryPhaseWitness {
                cut_identity: limit.identity.clone(),
                order: page_order,
                source_ref: "original-last-page-phase".into(),
            }),
        });
        let reader = IndustryAttributionReader::new(
            run,
            &calendar,
            limit,
            receipt.0.selection.clone(),
            &receipt,
            &originals,
        )
        .unwrap();
        if mismatch {
            assert_eq!(reader.pin(), Err(SourceReadError::Mismatch));
        } else {
            let report = analyze_backtest_attribution(run, &request(&reader), &reader).unwrap();
            assert!(matches!(
                &report.sources[&SourceKind::Industry],
                AttributionSourceEvidence::Omitted { rows, .. }
                    if rows[0].reason == SourceIssue::InapplicableAtOpening
            ));
        }
    }
}
