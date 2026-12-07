use super::*;
use crate::PhaseProof;

fn moment(unix_nanos: i128) -> SourceMoment {
    SourceMoment {
        unix_nanos,
        opening: None,
        closing: None,
        cutoff: None,
    }
}

#[derive(Clone)]
struct RetainedReceipt(Option<PublishedIndexReceipt>);

impl PublishedIndexReceiptReader for RetainedReceipt {
    fn read_receipt(
        &self,
        _: &PublishedIndexSelection,
    ) -> Result<Option<PublishedIndexReceipt>, SourceReadError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct RetainedOriginals([PublishedIndexOriginal; 2]);

impl PublishedIndexOriginalReader for RetainedOriginals {
    fn read_original(
        &self,
        original_ref: &str,
    ) -> Result<Option<PublishedIndexOriginal>, SourceReadError> {
        match original_ref {
            "start-original" => Ok(Some(self.0[0].clone())),
            "end-original" => Ok(Some(self.0[1].clone())),
            "inaccessible-end" => Err(SourceReadError::Unreadable),
            _ => Ok(None),
        }
    }
}

struct Case {
    cutoff: SourceCutoff,
    selection: PublishedIndexSelection,
    calendars: [String; 2],
    receipt: PublishedIndexReceipt,
    originals: RetainedOriginals,
}

fn case() -> Case {
    let selection = PublishedIndexSelection {
        publisher: "publisher".into(),
        series: "gross-index".into(),
        revision: "edition-1".into(),
        capture: "capture-1".into(),
        currency: OnlyCurrency::from_record(&json!({
            "schema_version":1,"code":"CNY","precision":2,"currency_type":"FIAT"
        }))
        .unwrap(),
        basis: PublishedIndexBasis::GrossDistributionsReinvested,
    };
    let original = |close_unix_nanos, level: &str| PublishedIndexOriginal {
        bytes: format!("controlled retained document {close_unix_nanos} {level}").into_bytes(),
        point: PublishedIndexPoint {
            selection: selection.clone(),
            close_unix_nanos,
            level: level.parse().unwrap(),
        },
    };
    let originals = [original(10, "94"), original(20, "100.2")];
    let endpoint =
        |suffix: &str, index: usize, published_at, acquired_at| PublishedIndexPointReceipt {
            original_ref: format!("{suffix}-original"),
            raw_sha256: onlyalpha_execution::digest(&originals[index].bytes),
            point_sha256: originals[index].point.content_sha256(),
            market_close_ref: format!("market-proof-{suffix}"),
            runtime_market_identity: format!("market-{suffix}"),
            published_at: moment(published_at),
            acquired_at: Some(moment(acquired_at)),
        };
    let calendars = [
        "first-market-calendar".to_owned(),
        "second-market-calendar".to_owned(),
    ];
    let receipt = PublishedIndexReceipt {
        selection: selection.clone(),
        receipt_ref: "independently-retained-delivery".into(),
        coverage_ref: "verified-both-published-endpoints".into(),
        methodology_ref: "publisher-verified-gross-return-methodology".into(),
        calendar_fingerprints: calendars.clone(),
        start: endpoint("start", 0, 11, 12),
        end: endpoint("end", 1, 21, 22),
        complete_at: Some(moment(23)),
    };
    Case {
        selection,
        calendars,
        receipt,
        originals: RetainedOriginals(originals),
        cutoff: SourceCutoff {
            identity: "report".into(),
            unix_nanos: 25,
            closing: None,
        },
    }
}

impl Case {
    fn window(&self) -> ComparisonWindow<'_> {
        let cut = |identity: &str, unix_nanos, sequence| AttributionCut {
            key: CycleEventKey {
                unix_nanos,
                sequence,
            },
            identity: identity.into(),
        };
        ComparisonWindow {
            run: "verified-run",
            execution: "verified-execution",
            input_pin: "verified-input",
            calendars: &self.calendars,
            start_market: "market-start",
            end_market: "market-end",
            period: AttributionPeriod {
                start: cut("exact-start", 10, 3),
                end: cut("exact-end", 20, 9),
                currency: self.selection.currency.clone(),
            },
        }
    }

    fn compare(
        &self,
        existing: Option<&PublishedIndexPin>,
    ) -> Result<PublishedIndexComparison, PublishedIndexError> {
        self.window().compare(
            &self.cutoff,
            &self.selection,
            existing,
            &RetainedReceipt(Some(self.receipt.clone())),
            &self.originals,
        )
    }
}

#[test]
fn uses_exact_levels_and_replays_a_pinned_comparison() {
    let sealed = case();
    let original = sealed.compare(None).unwrap();
    assert_eq!(
        original.value.to_string(),
        "0.06595744680851063829787234043"
    );
    assert_eq!(original.start.level, "94".parse().unwrap());
    assert_eq!(original.end.level, "100.2".parse().unwrap());
    assert_eq!(
        original.receipt.receipt_ref,
        "independently-retained-delivery"
    );
    assert_eq!(original.calculation_version, COMPARISON_VERSION);
    assert_eq!(sealed.compare(Some(&original.pin)).unwrap(), original);

    let mut changed = case();
    changed.cutoff.unix_nanos += 1;
    let new = changed.compare(None).unwrap();
    assert_eq!(new.value, original.value);
    assert_ne!(new.pin.projection_sha256, original.pin.projection_sha256);
    assert_eq!(
        changed.compare(Some(&original.pin)),
        Err(PublishedIndexEvidenceScope::Delivery.issue(SourceIssue::Mismatch))
    );

    let mut corrected = case();
    corrected.selection.revision = "edition-2".into();
    corrected.receipt.selection = corrected.selection.clone();
    corrected.receipt.receipt_ref = "independent-correction".into();
    for original in &mut corrected.originals.0 {
        original.point.selection = corrected.selection.clone();
    }
    corrected.receipt.start.point_sha256 = corrected.originals.0[0].point.content_sha256();
    corrected.receipt.end.point_sha256 = corrected.originals.0[1].point.content_sha256();
    assert_ne!(corrected.compare(None).unwrap().pin, original.pin);
    assert_eq!(sealed.compare(Some(&original.pin)).unwrap(), original);

    let mut changed_calendar = case();
    changed_calendar.calendars[1] = "independently-verified-second-revision".into();
    changed_calendar.receipt.calendar_fingerprints = changed_calendar.calendars.clone();
    assert_ne!(changed_calendar.compare(None).unwrap().pin, original.pin);
    assert_eq!(
        changed_calendar.compare(Some(&original.pin)),
        Err(PublishedIndexEvidenceScope::Delivery.issue(SourceIssue::Mismatch))
    );
}

#[test]
fn rejects_substitute_series_currency_edition_and_market_cut() {
    let rejected = PublishedIndexEvidenceScope::Delivery.issue(SourceIssue::Mismatch);
    for basis in [
        PublishedIndexBasis::NetDistributionsReinvested,
        PublishedIndexBasis::Price,
    ] {
        let mut input = case();
        input.receipt.selection.basis = basis;
        assert_eq!(input.compare(None), Err(rejected));
        input.selection.basis = basis;
        assert_eq!(
            input.compare(None),
            Err(PublishedIndexEvidenceScope::Delivery.issue(SourceIssue::Invalid))
        );
    }
    let mut input = case();
    input.receipt.selection.series = "different-index".into();
    assert_eq!(input.compare(None), Err(rejected));
    input.receipt.selection.series = input.selection.series.clone();
    input.receipt.selection.currency = OnlyCurrency::from_record(&json!({
        "schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"
    }))
    .unwrap();
    assert_eq!(input.compare(None), Err(rejected));
    input.receipt.selection.currency = input.selection.currency.clone();
    input.receipt.calendar_fingerprints[1] = "foreign-calendar".into();
    assert_eq!(input.compare(None), Err(rejected));
    input.receipt.calendar_fingerprints = input.calendars.clone();
    input.receipt.end.runtime_market_identity = "a different market event at the same ns".into();
    assert_eq!(
        input.compare(None),
        Err(PublishedIndexEvidenceScope::EndPoint.issue(SourceIssue::Mismatch))
    );
}

#[test]
fn original_bytes_and_typed_point_are_independently_confirmed() {
    let mut input = case();
    let mismatch = PublishedIndexEvidenceScope::EndPoint.issue(SourceIssue::Mismatch);
    input.originals.0[1].point.level = "100.3".parse().unwrap();
    assert_eq!(input.compare(None), Err(mismatch));
    input.originals.0[1].point.level = "100.2".parse().unwrap();
    input.originals.0[1].bytes = b"rewritten raw file".to_vec();
    assert_eq!(input.compare(None), Err(mismatch));
    input.receipt.end.raw_sha256 = onlyalpha_execution::digest(&input.originals.0[1].bytes);
    input.originals.0[1].point.close_unix_nanos = 19;
    input.receipt.end.point_sha256 = input.originals.0[1].point.content_sha256();
    assert_eq!(input.compare(None), Err(mismatch));
    input.originals.0[1].point.close_unix_nanos = 20;
    input.originals.0[1].point.level = "0".parse().unwrap();
    input.receipt.end.point_sha256 = input.originals.0[1].point.content_sha256();
    assert_eq!(
        input.compare(None),
        Err(PublishedIndexEvidenceScope::EndPoint.issue(SourceIssue::Invalid))
    );
}

#[test]
fn unavailable_original_receipt_and_proven_pin_mismatch_are_distinct() {
    let mut input = case();
    let first = input.compare(None).unwrap();
    let unavailable = input.window().compare(
        &input.cutoff,
        &input.selection,
        Some(&first.pin),
        &RetainedReceipt(None),
        &input.originals,
    );
    assert_eq!(
        unavailable,
        Err(PublishedIndexEvidenceScope::Delivery.issue(SourceIssue::Missing))
    );
    input.receipt.end.original_ref = "inaccessible-end".into();
    assert_eq!(
        input.compare(None),
        Err(PublishedIndexEvidenceScope::EndPoint.issue(SourceIssue::Unreadable))
    );
    input.receipt.end.original_ref = "absent-end".into();
    assert_eq!(
        input.compare(None),
        Err(PublishedIndexEvidenceScope::EndPoint.issue(SourceIssue::Unreadable))
    );
    assert_eq!(
        input.compare(Some(&first.pin)),
        Err(PublishedIndexEvidenceScope::Delivery.issue(SourceIssue::Mismatch))
    );
}

#[test]
fn a_definite_point_contradiction_outweighs_the_other_unreadable_original() {
    use PublishedIndexEvidenceScope::{EndPoint, StartPoint};
    let mut missing_start = case();
    missing_start.receipt.start.original_ref = "absent-start".into();
    missing_start.originals.0[1].bytes.push(0);
    assert_eq!(
        missing_start.compare(None),
        Err(EndPoint.issue(SourceIssue::Mismatch))
    );

    let mut missing_end = case();
    missing_end.receipt.end.original_ref = "inaccessible-end".into();
    missing_end.originals.0[0].point.level = "0".parse().unwrap();
    missing_end.receipt.start.point_sha256 = missing_end.originals.0[0].point.content_sha256();
    assert_eq!(
        missing_end.compare(None),
        Err(StartPoint.issue(SourceIssue::Invalid))
    );
}

#[test]
fn unavailable_originals_do_not_hide_independently_certified_time_contradictions() {
    use PublishedIndexEvidenceScope::{EndPoint, StartPoint};
    let mut missing_start = case();
    missing_start.receipt.start.original_ref = "absent-start".into();
    missing_start.receipt.start.acquired_at = None;
    missing_start.receipt.end.published_at = moment(19);
    assert_eq!(
        missing_start.compare(None),
        Err(EndPoint.issue(SourceIssue::Mismatch))
    );

    let mut missing_end = case();
    missing_end.receipt.end.original_ref = "inaccessible-end".into();
    missing_end.receipt.end.acquired_at = None;
    missing_end.receipt.start.acquired_at = Some(moment(9));
    assert_eq!(
        missing_end.compare(None),
        Err(StartPoint.issue(SourceIssue::Mismatch))
    );
}

#[test]
fn publication_acquisition_and_completion_use_their_independent_times() {
    use PublishedIndexEvidenceScope::{Delivery, EndPoint, StartPoint};
    let mut input = case();
    input.receipt.start.acquired_at = None;
    assert_eq!(
        input.compare(None),
        Err(StartPoint.issue(SourceIssue::MissingAcquisition))
    );
    input.receipt.end.published_at = moment(19);
    assert_eq!(
        input.compare(None),
        Err(EndPoint.issue(SourceIssue::Mismatch))
    );
    input.receipt.start.acquired_at = Some(moment(12));
    input.receipt.end.published_at = moment(21);
    input.receipt.complete_at = None;
    assert_eq!(
        input.compare(None),
        Err(Delivery.issue(SourceIssue::MissingAcquisition))
    );
    input.receipt.complete_at = Some(moment(26));
    assert_eq!(
        input.compare(None),
        Err(Delivery.issue(SourceIssue::OutsideCutoff))
    );
    input.receipt.complete_at = Some(moment(27));
    input.receipt.end.acquired_at = Some(moment(26));
    assert_eq!(
        input.compare(None),
        Err(EndPoint.issue(SourceIssue::OutsideCutoff))
    );
}

#[test]
fn uses_verified_common_order_at_a_coincident_report_cutoff() {
    use PublishedIndexEvidenceScope::EndPoint;
    let mut input = case();
    input.cutoff.unix_nanos = 20;
    input.cutoff.closing = Some(PhaseProof {
        boundary: "exact-end".into(),
        order: Ordering::Greater,
        source_ref: "cutoff-witness".into(),
    });
    let close_witness = PhaseProof {
        boundary: "exact-end".into(),
        order: Ordering::Equal,
        source_ref: "close-witness".into(),
    };
    let cutoff_witness = PhaseProof {
        boundary: "report".into(),
        order: Ordering::Equal,
        source_ref: "report-witness".into(),
    };
    input.receipt.end.published_at = moment(20);
    input.receipt.end.acquired_at = Some(SourceMoment {
        cutoff: Some(cutoff_witness.clone()),
        ..moment(20)
    });
    input.receipt.complete_at = input.receipt.end.acquired_at.clone();
    assert_eq!(
        input.compare(None),
        Err(EndPoint.issue(SourceIssue::UnprovedPhase))
    );
    input.receipt.end.published_at.closing = Some(close_witness.clone());
    assert!(input.compare(None).is_ok());
    input.receipt.complete_at = Some(SourceMoment {
        closing: Some(close_witness),
        ..moment(20)
    });
    assert_eq!(
        input.compare(None),
        Err(EndPoint.issue(SourceIssue::Mismatch))
    );
}
