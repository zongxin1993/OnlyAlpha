use super::*;
use crate::industry_test_support::complete_taxonomy;
use std::cell::Cell;

const SECONDS_IN_NANOS: i128 = 1_000_000_000;
const OCT_22_CLOSE_UTC: i128 = 1_792_652_400 * SECONDS_IN_NANOS;
const OCT_23_OPEN_UTC: i128 = 1_792_719_000 * SECONDS_IN_NANOS;
const OCT_23_CLOSE_UTC: i128 = 1_792_738_800 * SECONDS_IN_NANOS;

struct Confirmations(Option<OriginalIndustryReceipt>);

impl IndustryReceiptReader for Confirmations {
    fn read_receipt(
        &self,
        _: &IndustryArchiveSelection,
    ) -> Result<Option<OriginalIndustryReceipt>> {
        Ok(self.0.clone())
    }
}

#[derive(Default)]
struct Originals {
    pages: Vec<OriginalIndustryPage>,
    unavailable: bool,
    read_count: Cell<usize>,
}

impl IndustryOriginalReader for Originals {
    fn read_original(&self, reference: &str) -> Result<Option<OriginalIndustryPage>> {
        self.read_count.set(self.read_count.get() + 1);
        if self.unavailable {
            return Err(IndustryArchiveError::Unreadable);
        }
        Ok(self
            .pages
            .iter()
            .find(|page| page.reference == reference)
            .cloned())
    }
}

struct Fixture {
    selection: IndustryArchiveSelection,
    calendar: OnlyTradingCalendar,
    receipt: OriginalIndustryReceipt,
    originals: Originals,
}

impl Fixture {
    fn read(&self) -> Result<VerifiedIndustryArchive> {
        verify_industry_archive(
            &self.selection,
            &self.calendar,
            &Confirmations(Some(self.receipt.clone())),
            &self.originals,
        )
    }

    fn read_with_cutoff(
        &self,
        relation: &ReportCutRelation<'_>,
    ) -> Result<VerifiedIndustryArchive> {
        verify_industry_archive_with_cutoff(
            &self.selection,
            &self.calendar,
            &Confirmations(Some(self.receipt.clone())),
            &self.originals,
            Some(relation),
        )
    }
}

fn moment(unix_nanos: i128) -> IndustryMoment {
    IndustryMoment {
        unix_nanos,
        phase: None,
    }
}

fn phase(cut_identity: &str, order: Ordering) -> IndustryPhaseWitness {
    IndustryPhaseWitness {
        cut_identity: cut_identity.into(),
        order,
        source_ref: "ordered-delivery-witness".into(),
    }
}

fn witnessed(nanos: i128, identity: &str, order: Ordering) -> IndustryMoment {
    IndustryMoment {
        unix_nanos: nanos,
        phase: Some(phase(identity, order)),
    }
}

fn fixture() -> Fixture {
    let instrument: OnlyInstrumentId = "600000.XSHG".parse().unwrap();
    let mut catalogue: Value = serde_json::from_str(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let data = &mut catalogue["record"];
    data["instrument_id"] = instrument.to_record();
    data["raw_symbol"]["value"] = json!("600000");
    data["quote_currency"]["code"] = json!("CNY");
    data["settlement_currency"]["code"] = json!("CNY");
    data["timezone"] = json!("Asia/Shanghai");

    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/settlement/common-v1.json"
    ))
    .unwrap();
    let mut calendar = fixture["calendar"].clone();
    data["trading_calendar_id"] = calendar["calendar_id"].clone();
    calendar["timezone"]["name"] = json!("Asia/Shanghai");
    let regular = |name: &str, open: &str, close: &str| {
        let mut session = calendar["sessions"][0].clone();
        session["name"] = json!(name);
        session["opens_at"] = json!(open);
        session["closes_at"] = json!(close);
        session
    };
    calendar["sessions"] = json!([
        regular("morning", "09:30:00", "11:30:00"),
        regular("afternoon", "13:00:00", "15:00:00")
    ]);
    let calendar = OnlyTradingCalendar::from_record(&calendar).unwrap();

    let selection = IndustryArchiveSelection {
        source_id: "controlled-tushare-delivery".into(),
        capture: "retained-scope-20261023".into(),
        revision: "r1".into(),
        instrument: instrument.clone(),
    };
    let request = |selection| IndustryQuery::Membership {
        instrument: instrument.clone(),
        selection,
    };
    let queries = [
        IndustryQuery::Sw2021LevelOne,
        request(MembershipSelection::Current),
        request(MembershipSelection::Historical),
    ];
    let taxonomy_rows = complete_taxonomy(vec![
        json!(["801780.SI", "银行", "0", "L1", "480000", "1", "SW"]),
        json!(["801790.SI", "非银金融", "0", "L1", "490000", "1", "SW"]),
    ]);
    let current_rows = vec![json!([
        "600000.SH",
        "801790.SI",
        "非银金融",
        "801792.SI",
        "850921.SI",
        "20261023",
        null,
        "Y"
    ])];
    let historical_rows = vec![json!([
        "600000.SH",
        "801780.SI",
        "银行",
        "801782.SI",
        "850913.SI",
        "20261021",
        "20261022",
        "N"
    ])];
    let pages = queries
        .iter()
        .zip([taxonomy_rows, current_rows, historical_rows])
        .enumerate()
        .map(|(index, (query, rows))| page(index, query, rows))
        .collect::<Vec<_>>();
    let complete_at = OCT_23_CLOSE_UTC - 10;
    let acquisition = pages
        .iter()
        .enumerate()
        .map(|(index, page)| OriginalIndustryPageReceipt {
            reference: page.reference.clone(),
            request: page.request.clone(),
            raw_sha256: industry_raw_sha256(&page.raw),
            acquired_at: Some(moment(complete_at - (2 - index as i128))),
        })
        .collect();
    let lifecycle = queries[1..]
        .iter()
        .zip(&pages[1..])
        .flat_map(|(query, page)| parse_industry_members(query, &page.raw).unwrap())
        .map(|member| {
            let historical = member.selection == MembershipSelection::Historical;
            IndustryLifecycleWitness {
                member,
                publication: Some(moment(OCT_22_CLOSE_UTC - 500)),
                publication_ref: Some("independently-verified-publication".into()),
                effective_phase: None,
                expiry_phase: historical.then(|| phase("removed", Ordering::Equal)),
            }
        })
        .collect();
    let receipt = OriginalIndustryReceipt {
        selection: selection.clone(),
        instrument_evidence: IndustryInstrumentEvidence {
            instrument: OnlyInstrument::from_record(data).unwrap(),
            source_ref: "independently-frozen-exchange-catalogue".into(),
        },
        calendar_fingerprint: industry_calendar_fingerprint(&calendar),
        original_ref: "independently-retained-delivery".into(),
        completeness_ref: Some("independently-confirmed-complete-scope".into()),
        complete_at: Some(moment(complete_at)),
        date_rules: Some(IndustryDateRules {
            source_ref: "independently-verified-date-rule".into(),
            inclusion: IndustryDateBoundary::FirstSessionOpen,
            removal: IndustryDateBoundary::LastSessionClose,
        }),
        taxonomy: Some(IndustryTaxonomyWitness {
            effective_from: moment(OCT_22_CLOSE_UTC),
            effective_until: None,
            published_at: moment(OCT_22_CLOSE_UTC - 600),
            source_ref: "independently-confirmed-edition".into(),
        }),
        pages: acquisition,
        lifecycle,
    };
    Fixture {
        selection,
        calendar,
        receipt,
        originals: Originals {
            pages,
            ..Originals::default()
        },
    }
}

fn page(index: usize, query: &IndustryQuery, rows: Vec<Value>) -> OriginalIndustryPage {
    let request = query.request_record().unwrap();
    let fields = request["fields"]
        .as_str()
        .unwrap()
        .split(',')
        .collect::<Vec<_>>();
    let raw =
        serde_json::to_vec(&json!({ "code": 0, "data": { "fields": fields, "items": rows } }))
            .unwrap();
    OriginalIndustryPage {
        reference: format!("retained-page-{index}"),
        request,
        raw,
    }
}

#[test]
fn maps_official_dates_to_frozen_sessions_and_keeps_release_and_delivery_distinct() {
    let fixture = fixture();
    let archive = fixture.read().unwrap();
    assert_eq!(archive.selection(), &fixture.selection);
    assert_eq!(
        archive.calendar_fingerprint(),
        fixture.receipt.calendar_fingerprint
    );
    let [current, historical] = archive.rows() else {
        panic!("expected both retained revisions of membership")
    };
    assert_eq!(current.industry_code, "490000");
    assert_eq!(historical.industry_code, "480000");
    assert_eq!(current.effective_at.unix_nanos, OCT_23_OPEN_UTC);
    assert_eq!(current.effective_until, None);
    let end = historical.effective_until.as_ref().unwrap();
    assert_eq!(end.unix_nanos, OCT_22_CLOSE_UTC);
    assert_eq!(end.phase, Some(phase("removed", Ordering::Equal)));
    assert_eq!(current.published_at.unix_nanos, OCT_22_CLOSE_UTC - 500);
    assert_eq!(
        current.acquired_at.as_ref().unwrap().unix_nanos,
        OCT_23_CLOSE_UTC - 10
    );
    assert_ne!(current.source_ref, historical.source_ref);
}

#[test]
fn rejects_self_sealed_originals_and_mismatched_request_scope() {
    let mut fixture = fixture();
    assert_eq!(
        verify_industry_archive(
            &fixture.selection,
            &fixture.calendar,
            &Confirmations(None),
            &fixture.originals,
        ),
        Err(IndustryArchiveError::Missing)
    );
    assert_eq!(fixture.originals.read_count.get(), 0);

    let original = fixture.originals.pages[1].clone();
    let mut body: Value = serde_json::from_slice(&original.raw).unwrap();
    body["data"]["items"][0][5] = json!("20261022");
    let fabricated_digest = industry_raw_sha256(&serde_json::to_vec(&body).unwrap());
    body["sha256"] = json!(fabricated_digest);
    fixture.originals.pages[1].raw = serde_json::to_vec(&body).unwrap();
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));

    fixture.originals.pages[1] = original;
    let bad_request =
        json!({"api_name":"index_member_all","params":{"ts_code":"600000.SH"},"fields":"*"});
    fixture.originals.pages[1].request = bad_request.clone();
    fixture.receipt.pages[1].request = bad_request;
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
}

#[test]
fn requires_complete_readable_originals_and_preserves_missing_acquisition() {
    let mut fixture = fixture();
    let page = fixture.originals.pages.pop().unwrap();
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Missing));
    fixture.originals.pages.push(page);
    fixture.originals.unavailable = true;
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Unreadable));
    fixture.originals.unavailable = false;

    let completeness = fixture.receipt.completeness_ref.take();
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Missing));
    fixture.receipt.completeness_ref = completeness;
    let page = fixture.receipt.pages.pop().unwrap();
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Missing));
    fixture.receipt.pages.push(page);

    fixture.receipt.pages[2].acquired_at = None;
    assert!(
        fixture
            .read()
            .unwrap()
            .rows()
            .iter()
            .all(|row| row.acquired_at.is_none())
    );
    fixture.receipt.pages[2].acquired_at = fixture.receipt.complete_at.take();
    assert!(
        fixture
            .read()
            .unwrap()
            .rows()
            .iter()
            .all(|row| row.acquired_at.is_none())
    );
}

#[test]
fn rejects_acquisition_and_publication_contradictions_at_clock_and_phase_boundaries() {
    let mut fixture = fixture();
    let batch = fixture.receipt.complete_at.clone().unwrap();
    fixture.receipt.pages[2].acquired_at = Some(moment(batch.unix_nanos + 1));
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
    let complete_phase = phase("batch-cut", Ordering::Less);
    fixture.receipt.complete_at.as_mut().unwrap().phase = Some(complete_phase.clone());
    fixture.receipt.pages[2].acquired_at = Some(IndustryMoment {
        unix_nanos: batch.unix_nanos,
        phase: Some(phase("batch-cut", Ordering::Greater)),
    });
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
    fixture.receipt.pages[2].acquired_at = Some(batch.clone());
    let read = fixture.read().unwrap();
    let acquired = read.rows()[0].acquired_at.as_ref().unwrap();
    assert_eq!(acquired.unix_nanos, batch.unix_nanos);
    assert_eq!(acquired.phase, Some(complete_phase.clone()));
    fixture.receipt.pages[2].acquired_at.as_mut().unwrap().phase = Some(complete_phase.clone());
    assert_eq!(
        fixture.read().unwrap().rows()[0]
            .acquired_at
            .as_ref()
            .unwrap()
            .phase,
        Some(complete_phase)
    );

    let publication = fixture.receipt.lifecycle[0]
        .publication
        .replace(moment(batch.unix_nanos + 1));
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
    fixture.receipt.lifecycle[0].publication = publication;
    fixture.receipt.lifecycle[0].publication_ref = None;
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Missing));
}

#[test]
fn compares_distinct_anchors_only_when_the_verified_cut_relation_proves_later() {
    use Ordering::{Equal, Greater, Less};

    let nanos = OCT_23_CLOSE_UTC;
    let closing = "run-close";
    let cutoff = "report-cutoff";
    let mut relation = ReportCutRelation {
        closing,
        cutoff,
        unix_nanos: nanos,
        order: Greater,
    };
    for (left, right, later) in [
        ((cutoff, Equal), (closing, Equal), true),
        ((cutoff, Equal), (closing, Less), true),
        ((cutoff, Greater), (closing, Equal), true),
        ((closing, Equal), (cutoff, Equal), false),
        ((cutoff, Less), (closing, Less), false),
        ((cutoff, Greater), (closing, Greater), false),
        ((closing, Greater), (cutoff, Less), false),
        (("unrelated-boundary", Greater), (closing, Equal), false),
    ] {
        let left = witnessed(nanos, left.0, left.1);
        let right = witnessed(nanos, right.0, right.1);
        assert_eq!(left.proved_after(&right, Some(&relation)), later);
        assert!(!left.proved_after(&right, None));
    }

    relation.order = Equal;
    for (left, right, later) in [
        ((cutoff, Equal), (closing, Less), true),
        ((closing, Greater), (cutoff, Equal), true),
        ((closing, Equal), (cutoff, Equal), false),
        ((cutoff, Less), (closing, Greater), false),
        (("unrelated-boundary", Greater), (closing, Equal), false),
    ] {
        let left = witnessed(nanos, left.0, left.1);
        let right = witnessed(nanos, right.0, right.1);
        assert_eq!(left.proved_after(&right, Some(&relation)), later);
    }
    let cutoff_moment = witnessed(nanos, cutoff, Greater);
    assert!(!cutoff_moment.proved_after(&witnessed(nanos + 1, closing, Less), Some(&relation)));
    assert!(cutoff_moment.proved_after(&witnessed(nanos - 1, closing, Greater), Some(&relation)));
    assert!(cutoff_moment.proved_after(&witnessed(nanos, cutoff, Equal), Some(&relation)));
    assert!(!cutoff_moment.proved_after(&moment(nanos), Some(&relation)));
    assert!(
        !witnessed(nanos - 1, cutoff, Greater)
            .proved_after(&witnessed(nanos - 1, closing, Less), Some(&relation))
    );
}

#[test]
fn checks_cross_boundary_consistency_of_delivery_and_each_publication() {
    let relation = ReportCutRelation {
        closing: "run-close",
        cutoff: "report-cutoff",
        unix_nanos: OCT_23_CLOSE_UTC - 10,
        order: Ordering::Greater,
    };
    let close = witnessed(relation.unix_nanos, relation.closing, Ordering::Equal);
    let cutoff = witnessed(relation.unix_nanos, relation.cutoff, Ordering::Equal);
    let assert_conflict = |fixture: &Fixture| {
        assert_eq!(
            fixture.read_with_cutoff(&relation),
            Err(IndustryArchiveError::Mismatch)
        );
        assert!(fixture.read().is_ok());
    };

    let mut delivery = fixture();
    delivery.receipt.complete_at = Some(close.clone());
    delivery.receipt.pages[2].acquired_at = Some(cutoff.clone());
    assert_conflict(&delivery);
    delivery.receipt.pages[2].acquired_at = Some(witnessed(
        relation.unix_nanos,
        relation.cutoff,
        Ordering::Less,
    ));
    assert!(delivery.read_with_cutoff(&relation).is_ok());

    let mut member = fixture();
    member.receipt.complete_at = Some(moment(relation.unix_nanos + 1));
    member.receipt.pages[1].acquired_at = Some(close.clone());
    member.receipt.lifecycle[0].publication = Some(cutoff.clone());
    assert_conflict(&member);
    member.receipt.complete_at = Some(close.clone());
    member.receipt.pages[1].acquired_at = None;
    assert_conflict(&member);

    let mut taxonomy = fixture();
    taxonomy.receipt.complete_at = Some(moment(relation.unix_nanos + 1));
    taxonomy.receipt.pages[0].acquired_at = Some(close.clone());
    taxonomy.receipt.taxonomy.as_mut().unwrap().published_at = cutoff;
    assert_conflict(&taxonomy);
    taxonomy.receipt.complete_at = Some(close);
    taxonomy.receipt.pages[0].acquired_at = None;
    assert_conflict(&taxonomy);
}

#[test]
fn binds_original_named_cuts_even_when_the_projected_acquisition_is_missing() {
    let mut fixture = fixture();
    let edition = fixture.receipt.taxonomy.as_mut().unwrap();
    edition.effective_from.phase = Some(phase("edition-start", Ordering::Equal));
    edition.published_at.phase = Some(phase("edition-release", Ordering::Equal));
    edition.effective_until = Some(IndustryMoment {
        unix_nanos: OCT_23_CLOSE_UTC + 1,
        phase: Some(phase("edition-end", Ordering::Equal)),
    });
    fixture.receipt.lifecycle[0].effective_phase = Some(phase("member-start", Ordering::Equal));
    fixture.receipt.lifecycle[0]
        .publication
        .as_mut()
        .unwrap()
        .phase = Some(phase("member-release", Ordering::Less));
    fixture.receipt.complete_at.as_mut().unwrap().phase = Some(phase("batch-cut", Ordering::Less));
    let page_ids = ["taxonomy-page", "current-page", "history-page"];
    for (page, identity) in fixture.receipt.pages.iter_mut().zip(page_ids) {
        page.acquired_at.as_mut().unwrap().phase = Some(phase(identity, Ordering::Equal));
    }

    let assert_bound = |archive: &VerifiedIndustryArchive, identity, nanos| {
        assert_eq!(archive.verify_cut_timestamp(identity, nanos), Ok(()));
        assert_eq!(
            archive.verify_cut_timestamp(identity, nanos + 1),
            Err(IndustryArchiveError::Mismatch)
        );
    };
    let archive = fixture.read().unwrap();
    for (identity, nanos) in [
        ("batch-cut", OCT_23_CLOSE_UTC - 10),
        ("taxonomy-page", OCT_23_CLOSE_UTC - 12),
        ("current-page", OCT_23_CLOSE_UTC - 11),
        ("history-page", OCT_23_CLOSE_UTC - 10),
        ("edition-start", OCT_22_CLOSE_UTC),
        ("edition-release", OCT_22_CLOSE_UTC - 600),
        ("edition-end", OCT_23_CLOSE_UTC + 1),
        ("member-start", OCT_23_OPEN_UTC),
        ("member-release", OCT_22_CLOSE_UTC - 500),
        ("removed", OCT_22_CLOSE_UTC),
    ] {
        assert_bound(&archive, identity, nanos);
    }
    assert_eq!(archive.verify_cut_timestamp("different-cut", 0), Ok(()));

    fixture.receipt.pages[2].acquired_at = None;
    let archive = fixture.read().unwrap();
    assert!(archive.rows().iter().all(|row| row.acquired_at.is_none()));
    assert_bound(&archive, "batch-cut", OCT_23_CLOSE_UTC - 10);

    // A different nanosecond for the same identity contradicts the original
    // binding even where the page timestamp is earlier than batch completion.
    fixture.receipt.pages[1].acquired_at.as_mut().unwrap().phase =
        Some(phase("batch-cut", Ordering::Less));
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
}

#[test]
fn requires_all_31_categories_despite_a_claimed_complete_delivery() {
    let mut fixture = fixture();
    let mut body: Value = serde_json::from_slice(&fixture.originals.pages[0].raw).unwrap();
    for count in [30, 28] {
        body["data"]["items"]
            .as_array_mut()
            .unwrap()
            .truncate(count);
        fixture.originals.pages[0].raw = serde_json::to_vec(&body).unwrap();
        fixture.receipt.pages[0].raw_sha256 = industry_raw_sha256(&fixture.originals.pages[0].raw);
        assert_eq!(fixture.read(), Err(IndustryArchiveError::Missing));
    }
}

#[test]
fn verifies_edition_release_and_validity_separately_from_member_dates() {
    let mut fixture = fixture();
    let replayed = fixture.read().unwrap();
    let edition = fixture.receipt.taxonomy.take().unwrap();
    assert_eq!(replayed.taxonomy(), &edition);
    assert!(replayed.rows()[1].effective_at.unix_nanos < edition.effective_from.unix_nanos);
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Missing));

    let mut altered = edition.clone();
    altered.effective_until = Some(moment(OCT_23_CLOSE_UTC));
    fixture.receipt.taxonomy = Some(altered.clone());
    assert_ne!(
        fixture.read().unwrap().evidence_ref(),
        replayed.evidence_ref()
    );
    altered.published_at = moment(OCT_23_CLOSE_UTC - 11);
    fixture.receipt.taxonomy = Some(altered.clone());
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
    fixture.receipt.pages[0].acquired_at = None;
    altered.published_at = moment(OCT_23_CLOSE_UTC - 9);
    fixture.receipt.taxonomy = Some(altered);
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
}

#[test]
fn treats_capped_history_and_absent_historical_end_as_missing_evidence() {
    let mut fixture = fixture();
    let original = fixture.originals.pages[2].clone();
    let mut body: Value = serde_json::from_slice(&original.raw).unwrap();
    let row = body["data"]["items"][0].clone();
    body["data"]["items"] = json!(vec![row.clone(); 2_000]);
    fixture.originals.pages[2].raw = serde_json::to_vec(&body).unwrap();
    fixture.receipt.pages[2].raw_sha256 = industry_raw_sha256(&fixture.originals.pages[2].raw);
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Missing));

    let mut incomplete = row;
    incomplete[6] = Value::Null;
    body["data"]["items"] = json!([incomplete]);
    fixture.receipt.lifecycle[1].member.out_date = None;
    fixture.receipt.lifecycle[1].expiry_phase = None;
    fixture.originals.pages[2].raw = serde_json::to_vec(&body).unwrap();
    fixture.receipt.pages[2].raw_sha256 = industry_raw_sha256(&fixture.originals.pages[2].raw);
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Missing));
}

#[test]
fn rejects_wrong_revision_calendar_catalogue_and_lifecycle_link() {
    let mut fixture = fixture();
    fixture.receipt.selection.revision = "r2".into();
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
    fixture.receipt.selection = fixture.selection.clone();

    let fingerprint = fixture.receipt.calendar_fingerprint.clone();
    fixture.receipt.calendar_fingerprint = "00".repeat(32);
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
    fixture.receipt.calendar_fingerprint = fingerprint;

    let instrument = fixture.receipt.instrument_evidence.instrument.clone();
    let mut record = instrument.to_record();
    record["instrument_id"] = "600001.XSHG"
        .parse::<OnlyInstrumentId>()
        .unwrap()
        .to_record();
    fixture.receipt.instrument_evidence.instrument = OnlyInstrument::from_record(&record).unwrap();
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
    fixture.receipt.instrument_evidence.instrument = instrument;

    fixture.receipt.lifecycle[0].member.l1_name = "消费".into();
    assert_eq!(fixture.read(), Err(IndustryArchiveError::Mismatch));
}

#[test]
fn old_capture_replays_without_using_newer_receipts_or_witness_order() {
    let mut fixture = fixture();
    let first = fixture.read().unwrap();
    fixture.receipt.lifecycle.reverse();
    assert_eq!(fixture.read().unwrap(), first);

    let mut corrected = fixture.receipt.clone();
    corrected.selection.revision = "r2".into();
    corrected.original_ref = "independently-retained-correction".into();
    let replay = verify_industry_archive(
        &corrected.selection,
        &fixture.calendar,
        &Confirmations(Some(corrected.clone())),
        &fixture.originals,
    )
    .unwrap();
    assert_ne!(replay.evidence_ref(), first.evidence_ref());
    assert_ne!(replay.rows()[0].source_ref, first.rows()[0].source_ref);
    assert_eq!(
        verify_industry_archive(
            &fixture.selection,
            &fixture.calendar,
            &Confirmations(Some(corrected)),
            &fixture.originals,
        ),
        Err(IndustryArchiveError::Mismatch)
    );
    assert_eq!(fixture.read().unwrap(), first);
}
