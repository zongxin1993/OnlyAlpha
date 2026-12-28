//! Native replay of independently confirmed Tushare industry deliveries.

use crate::{
    industry::{
        IndustryMemberRow, IndustryQuery, MembershipSelection, SW2021_LEVEL_ONE_COUNT,
        classify_member, parse_industry_members, parse_industry_taxonomy,
    },
    protocol,
};
use jiff::civil::Date;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    identifiers::OnlyInstrumentId,
    instrument::OnlyInstrument,
    time::{OnlyTimestamp, OnlyTradingDay},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

const PROJECTION_VERSION: &str = "tushare-sw2021-l1-industry@1";
const MAX_REFERENCE_BYTES: usize = 256;
const QUERY_COUNT: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryArchiveSelection {
    pub source_id: String,
    pub capture: String,
    pub revision: String,
    pub instrument: OnlyInstrumentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndustryArchiveError {
    Missing,
    Unreadable,
    Mismatch,
    Invalid,
}

impl std::fmt::Display for IndustryArchiveError {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self {
            Self::Missing => "missing industry scope or record evidence",
            Self::Unreadable => "industry archive is unreadable",
            Self::Mismatch => "industry archive does not match its original delivery receipt",
            Self::Invalid => "invalid industry archive or lifecycle evidence",
        };
        output.write_str(reason)
    }
}

impl std::error::Error for IndustryArchiveError {}

type Result<T> = std::result::Result<T, IndustryArchiveError>;

/// Phase relative to an explicitly identified event on the attribution timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryPhaseWitness {
    pub cut_identity: String,
    pub order: Ordering,
    pub source_ref: String,
}

/// A UTC event with optional evidence for coincident timestamps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryMoment {
    pub unix_nanos: i128,
    pub phase: Option<IndustryPhaseWitness>,
}

/// Semantic boundary asserted by the original publisher rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndustryDateBoundary {
    CivilMidnight,
    FirstSessionOpen,
    LastSessionClose,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryDateRules {
    pub source_ref: String,
    pub inclusion: IndustryDateBoundary,
    pub removal: IndustryDateBoundary,
}

/// Publisher evidence for the edition of the taxonomy used by these records.
/// An absent end denotes a verified open edition window for the retained issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryTaxonomyWitness {
    pub effective_from: IndustryMoment,
    pub effective_until: Option<IndustryMoment>,
    pub published_at: IndustryMoment,
    pub source_ref: String,
}

/// Original market publication and optional common-order evidence for this exact row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryLifecycleWitness {
    pub member: IndustryMemberRow,
    pub publication: Option<IndustryMoment>,
    pub publication_ref: Option<String>,
    pub effective_phase: Option<IndustryPhaseWitness>,
    pub expiry_phase: Option<IndustryPhaseWitness>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalIndustryPageReceipt {
    pub reference: String,
    pub request: Value,
    pub raw_sha256: String,
    pub acquired_at: Option<IndustryMoment>,
}

/// Authority-owned security-catalogue mapping frozen with the delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryInstrumentEvidence {
    pub instrument: OnlyInstrument,
    pub source_ref: String,
}

/// A confirmed delivery for these exact taxonomy/current/history selectors.
///
/// The authenticated owner binds all three responses to one retained revision.
/// The independently retained confirmation covers the full relevant membership
/// history for this security and the selected edition's applicability window.
/// Acquisition is the original completion event covering all three required
/// responses. It may share the final response's nanosecond if the original
/// confirmation establishes that completion includes that response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalIndustryReceipt {
    pub selection: IndustryArchiveSelection,
    pub instrument_evidence: IndustryInstrumentEvidence,
    pub calendar_fingerprint: String,
    pub original_ref: String,
    pub completeness_ref: Option<String>,
    pub complete_at: Option<IndustryMoment>,
    pub date_rules: Option<IndustryDateRules>,
    pub taxonomy: Option<IndustryTaxonomyWitness>,
    pub pages: Vec<OriginalIndustryPageReceipt>,
    pub lifecycle: Vec<IndustryLifecycleWitness>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalIndustryPage {
    pub reference: String,
    pub request: Value,
    pub raw: Vec<u8>,
}

/// Installed by the authorized composition owner. This port must independently
/// authenticate the original delivery and completeness confirmation, catalogue
/// and calendar identities, edition and effective-date rules, and record-scoped
/// publication, acquisition and ordering witnesses. The original confirmation
/// comes from its trusted owner independently of the payload archive. Neither a
/// receipt reference nor a hash generated by the payload store authenticates it.
pub trait IndustryReceiptReader {
    fn read_receipt(
        &self,
        selection: &IndustryArchiveSelection,
    ) -> Result<Option<OriginalIndustryReceipt>>;
}

/// Retrieves only bounded original bytes for the owner-selected page identity.
/// The receipt reader and this byte source serve different integrity roles.
pub trait IndustryOriginalReader {
    fn read_original(&self, reference: &str) -> Result<Option<OriginalIndustryPage>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedIndustryRow {
    pub industry_code: String,
    pub effective_at: IndustryMoment,
    pub effective_until: Option<IndustryMoment>,
    pub published_at: IndustryMoment,
    pub acquired_at: Option<IndustryMoment>,
    pub source_ref: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedIndustryArchive {
    selection: IndustryArchiveSelection,
    instrument: OnlyInstrument,
    calendar_fingerprint: String,
    evidence_ref: String,
    taxonomy: IndustryTaxonomyWitness,
    rows: Vec<VerifiedIndustryRow>,
    cut_timestamps: BTreeMap<String, i128>,
}

impl VerifiedIndustryArchive {
    pub fn selection(&self) -> &IndustryArchiveSelection {
        &self.selection
    }

    pub(crate) fn instrument(&self) -> &OnlyInstrument {
        &self.instrument
    }

    pub fn calendar_fingerprint(&self) -> &str {
        &self.calendar_fingerprint
    }

    pub fn evidence_ref(&self) -> &str {
        &self.evidence_ref
    }

    pub fn taxonomy(&self) -> &IndustryTaxonomyWitness {
        &self.taxonomy
    }

    pub fn rows(&self) -> &[VerifiedIndustryRow] {
        &self.rows
    }

    /// Check all original witnesses that name this cut before choosing rows or
    /// combining timestamps for the attribution projection.
    pub(crate) fn verify_cut_timestamp(&self, identity: &str, unix_nanos: i128) -> Result<()> {
        if self
            .cut_timestamps
            .get(identity)
            .is_some_and(|time| *time != unix_nanos)
        {
            return Err(IndustryArchiveError::Mismatch);
        }
        Ok(())
    }
}

pub fn industry_calendar_fingerprint(calendar: &OnlyTradingCalendar) -> String {
    industry_raw_sha256(&onlyalpha_json::compact_bytes(&calendar.to_record()))
}

pub fn industry_raw_sha256(raw: &[u8]) -> String {
    Sha256::digest(raw)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Re-read the fixed three original documents. The original confirmation is
/// resolved before touching archive bytes. The read cannot request market data.
pub fn verify_industry_archive(
    selection: &IndustryArchiveSelection,
    calendar: &OnlyTradingCalendar,
    receipts: &dyn IndustryReceiptReader,
    originals: &dyn IndustryOriginalReader,
) -> Result<VerifiedIndustryArchive> {
    verify_industry_archive_with_cutoff(selection, calendar, receipts, originals, None)
}

/// Verified report cutoff's order relative to the closing event at their shared
/// nanosecond. The caller validates the cutoff against the run before passing it.
pub(crate) struct ReportCutRelation<'a> {
    pub closing: &'a str,
    pub cutoff: &'a str,
    pub unix_nanos: i128,
    pub order: Ordering,
}

impl ReportCutRelation<'_> {
    fn proves_after(&self, left: &IndustryPhaseWitness, right: &IndustryPhaseWitness) -> bool {
        let cutoff_then_close =
            left.cut_identity == self.cutoff && right.cut_identity == self.closing;
        match self.order {
            Ordering::Equal => {
                let close_then_cutoff =
                    left.cut_identity == self.closing && right.cut_identity == self.cutoff;
                (cutoff_then_close || close_then_cutoff) && left.order > right.order
            }
            Ordering::Greater => {
                cutoff_then_close && left.order >= Ordering::Equal && right.order <= Ordering::Equal
            }
            Ordering::Less => false,
        }
    }
}

pub(crate) fn verify_industry_archive_with_cutoff(
    selection: &IndustryArchiveSelection,
    calendar: &OnlyTradingCalendar,
    receipts: &dyn IndustryReceiptReader,
    originals: &dyn IndustryOriginalReader,
    relation: Option<&ReportCutRelation<'_>>,
) -> Result<VerifiedIndustryArchive> {
    references([
        &selection.source_id,
        &selection.capture,
        &selection.revision,
    ])?;
    let calendar_fingerprint = industry_calendar_fingerprint(calendar);
    if calendar.venue_id() != selection.instrument.venue()
        || calendar.timezone().name() != "Asia/Shanghai"
        || !matches!(calendar.venue_id().value(), "XSHG" | "XSHE")
    {
        return Err(IndustryArchiveError::Mismatch);
    }

    let receipt = receipts
        .read_receipt(selection)?
        .ok_or(IndustryArchiveError::Missing)?;
    if &receipt.selection != selection || receipt.calendar_fingerprint != calendar_fingerprint {
        return Err(IndustryArchiveError::Mismatch);
    }
    receipt.instrument_evidence.validate(selection, calendar)?;
    references([&receipt.original_ref])?;
    let completeness_ref = receipt
        .completeness_ref
        .as_ref()
        .ok_or(IndustryArchiveError::Missing)?;
    let date_rules = receipt
        .date_rules
        .as_ref()
        .ok_or(IndustryArchiveError::Missing)?;
    let edition = receipt
        .taxonomy
        .as_ref()
        .ok_or(IndustryArchiveError::Missing)?;
    references([completeness_ref, &date_rules.source_ref])?;
    if let Some(complete_at) = &receipt.complete_at {
        complete_at.validate()?;
    }
    let queries = [
        IndustryQuery::Sw2021LevelOne,
        IndustryQuery::Membership {
            instrument: selection.instrument.clone(),
            selection: MembershipSelection::Current,
        },
        IndustryQuery::Membership {
            instrument: selection.instrument.clone(),
            selection: MembershipSelection::Historical,
        },
    ];
    let [tax_page, current_page, history_page] =
        read_pages(&receipt, &queries, originals, relation)?;
    edition.validate(&receipt, relation)?;
    let taxonomy = parse_industry_taxonomy(&tax_page.raw).map_err(parser_error)?;
    if taxonomy.len() != SW2021_LEVEL_ONE_COUNT {
        return Err(IndustryArchiveError::Missing);
    }
    let current = parse_industry_members(&queries[1], &current_page.raw).map_err(parser_error)?;
    let history = parse_industry_members(&queries[2], &history_page.raw).map_err(parser_error)?;
    let member_count = current.len() + history.len();
    match receipt.lifecycle.len().cmp(&member_count) {
        Ordering::Less => return Err(IndustryArchiveError::Missing),
        Ordering::Greater => return Err(IndustryArchiveError::Mismatch),
        Ordering::Equal => (),
    }
    let evidence_ref = receipt_evidence(&receipt, completeness_ref, date_rules, edition);
    let members = current.into_iter().chain(history).collect();
    let rows = verify_lifecycles(
        &receipt,
        date_rules,
        calendar,
        &taxonomy,
        members,
        &evidence_ref,
        relation,
    )?;
    let cut_timestamps = cut_timestamps(&receipt, edition, &rows)?;
    Ok(VerifiedIndustryArchive {
        selection: selection.clone(),
        instrument: receipt.instrument_evidence.instrument,
        calendar_fingerprint,
        evidence_ref,
        taxonomy: edition.clone(),
        rows,
        cut_timestamps,
    })
}

fn complete_acquisition(receipt: &OriginalIndustryReceipt) -> Option<IndustryMoment> {
    // The independent completion witness covers inclusion of every required
    // page at its exact phase. The original page timestamps must all be known,
    // and read_pages rejects any page proved later than that completion.
    receipt
        .complete_at
        .as_ref()
        .filter(|_| receipt.pages.iter().all(|page| page.acquired_at.is_some()))
        .cloned()
}

fn cut_timestamps(
    receipt: &OriginalIndustryReceipt,
    edition: &IndustryTaxonomyWitness,
    rows: &[VerifiedIndustryRow],
) -> Result<BTreeMap<String, i128>> {
    let timestamps = receipt
        .complete_at
        .iter()
        .chain(
            receipt
                .pages
                .iter()
                .filter_map(|page| page.acquired_at.as_ref()),
        )
        .chain([&edition.effective_from, &edition.published_at])
        .chain(edition.effective_until.iter())
        .chain(rows.iter().flat_map(|row| {
            [&row.effective_at, &row.published_at]
                .into_iter()
                .chain(row.effective_until.iter())
        }));
    let mut cuts = BTreeMap::new();
    for time in timestamps {
        if let Some(phase) = &time.phase {
            let previous = cuts.insert(phase.cut_identity.clone(), time.unix_nanos);
            if previous.is_some_and(|previous| previous != time.unix_nanos) {
                return Err(IndustryArchiveError::Mismatch);
            }
        }
    }
    Ok(cuts)
}

fn read_pages(
    receipt: &OriginalIndustryReceipt,
    queries: &[IndustryQuery; QUERY_COUNT],
    originals: &dyn IndustryOriginalReader,
    relation: Option<&ReportCutRelation<'_>>,
) -> Result<[OriginalIndustryPage; QUERY_COUNT]> {
    if receipt.pages.len() < QUERY_COUNT {
        return Err(IndustryArchiveError::Missing);
    }
    if receipt.pages.len() != QUERY_COUNT {
        return Err(IndustryArchiveError::Mismatch);
    }
    let mut ids = BTreeSet::new();
    for (page, query) in receipt.pages.iter().zip(queries) {
        references([&page.reference])?;
        if !ids.insert(&page.reference)
            || page.request != query.request_record().map_err(parser_error)?
            || !valid_digest(&page.raw_sha256)
        {
            return Err(IndustryArchiveError::Mismatch);
        }
        if let Some(acquired) = &page.acquired_at {
            acquired.validate()?;
            if receipt
                .complete_at
                .as_ref()
                .is_some_and(|complete| acquired.proved_after(complete, relation))
            {
                return Err(IndustryArchiveError::Mismatch);
            }
        }
    }
    let pages = receipt
        .pages
        .iter()
        .map(|expected| {
            let page = originals
                .read_original(&expected.reference)?
                .ok_or(IndustryArchiveError::Missing)?;
            if page.reference != expected.reference || page.request != expected.request {
                return Err(IndustryArchiveError::Mismatch);
            }
            if page.raw.len() > protocol::MAX_RESPONSE {
                return Err(IndustryArchiveError::Invalid);
            }
            if industry_raw_sha256(&page.raw) != expected.raw_sha256 {
                return Err(IndustryArchiveError::Mismatch);
            }
            Ok(page)
        })
        .collect::<Result<Vec<_>>>()?;
    pages.try_into().map_err(|_| IndustryArchiveError::Invalid)
}

fn verify_lifecycles(
    receipt: &OriginalIndustryReceipt,
    rules: &IndustryDateRules,
    calendar: &OnlyTradingCalendar,
    taxonomy: &[crate::industry::IndustryTaxonomyRow],
    mut members: Vec<IndustryMemberRow>,
    evidence_ref: &str,
    relation: Option<&ReportCutRelation<'_>>,
) -> Result<Vec<VerifiedIndustryRow>> {
    let mut witnesses = BTreeMap::new();
    for witness in &receipt.lifecycle {
        if witnesses
            .insert(member_key(&witness.member), witness)
            .is_some()
        {
            return Err(IndustryArchiveError::Mismatch);
        }
    }
    let acquired_at = complete_acquisition(receipt);
    let mut verified = Vec::with_capacity(witnesses.len());
    members.sort_by_cached_key(member_key);
    for member in members {
        if member.selection == MembershipSelection::Historical && member.out_date.is_none() {
            return Err(IndustryArchiveError::Missing);
        }
        let witness = witnesses
            .remove(&member_key(&member))
            .ok_or(IndustryArchiveError::Mismatch)?;
        if witness.member != member {
            return Err(IndustryArchiveError::Mismatch);
        }
        let industry = classify_member(taxonomy, &member).map_err(parser_error)?;
        let published_at = witness
            .publication
            .as_ref()
            .ok_or(IndustryArchiveError::Missing)?;
        let publication_ref = witness
            .publication_ref
            .as_ref()
            .ok_or(IndustryArchiveError::Missing)?;
        references([publication_ref])?;
        published_at.validate()?;
        let page_index = match member.selection {
            MembershipSelection::Current => 1,
            MembershipSelection::Historical => 2,
        };
        let page_receipt = &receipt.pages[page_index];
        if [
            page_receipt.acquired_at.as_ref(),
            receipt.complete_at.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|acquired| published_at.proved_after(acquired, relation))
        {
            return Err(IndustryArchiveError::Mismatch);
        }
        let effective_at = date_moment(
            calendar,
            member.in_date,
            rules.inclusion,
            &witness.effective_phase,
        )?;
        let effective_until = member
            .out_date
            .map(|date| date_moment(calendar, date, rules.removal, &witness.expiry_phase))
            .transpose()?;
        if (effective_until.is_none() && witness.expiry_phase.is_some())
            || effective_until
                .as_ref()
                .is_some_and(|end| effective_at.unix_nanos >= end.unix_nanos)
        {
            return Err(IndustryArchiveError::Invalid);
        }
        let source_ref = fingerprint(&json!([
            "tushare-industry-row@1",
            evidence_ref,
            page_receipt.reference,
            page_receipt.raw_sha256,
            member_key(&member),
            industry.industry_code,
            publication_ref,
            published_at.record(),
            effective_at.record(),
            effective_until.as_ref().map(IndustryMoment::record)
        ]));
        verified.push(VerifiedIndustryRow {
            industry_code: industry.industry_code.clone(),
            effective_at,
            effective_until,
            published_at: published_at.clone(),
            acquired_at: acquired_at.clone(),
            source_ref,
        });
    }
    Ok(verified)
}

fn member_key(
    row: &IndustryMemberRow,
) -> (u8, String, String, String, String, String, Option<String>) {
    let selection = match row.selection {
        MembershipSelection::Current => 0,
        MembershipSelection::Historical => 1,
    };
    (
        selection,
        row.instrument.to_string(),
        row.l1_code.clone(),
        row.l2_code.clone(),
        row.l3_code.clone(),
        row.in_date.to_string(),
        row.out_date.map(|date| date.to_string()),
    )
}

fn date_moment(
    calendar: &OnlyTradingCalendar,
    date: Date,
    boundary: IndustryDateBoundary,
    phase: &Option<IndustryPhaseWitness>,
) -> Result<IndustryMoment> {
    let day = OnlyTradingDay::new(date).map_err(|_| IndustryArchiveError::Invalid)?;
    if !calendar.is_effective_on(day) {
        return Err(IndustryArchiveError::Missing);
    }
    let instant = match boundary {
        IndustryDateBoundary::CivilMidnight => calendar
            .to_utc(date.at(0, 0, 0, 0), None)
            .map_err(|_| IndustryArchiveError::Invalid)?,
        IndustryDateBoundary::FirstSessionOpen | IndustryDateBoundary::LastSessionClose => {
            let sessions = calendar
                .session_intervals_for_trading_day(day)
                .map_err(|_| IndustryArchiveError::Invalid)?;
            (if boundary == IndustryDateBoundary::FirstSessionOpen {
                sessions.iter().map(|(open, _)| *open).min()
            } else {
                sessions.iter().map(|(_, close)| *close).max()
            })
            .ok_or(IndustryArchiveError::Missing)?
        }
    };
    let moment = IndustryMoment {
        unix_nanos: i128::try_from(OnlyTimestamp::from_datetime(instant).unix_nanos())
            .map_err(|_| IndustryArchiveError::Invalid)?,
        phase: phase.clone(),
    };
    moment.validate()?;
    Ok(moment)
}

impl IndustryMoment {
    pub(crate) fn validate(&self) -> Result<()> {
        if let Some(phase) = &self.phase {
            references([&phase.cut_identity, &phase.source_ref])?;
        }
        Ok(())
    }

    pub(crate) fn proved_after(
        &self,
        other: &Self,
        relation: Option<&ReportCutRelation<'_>>,
    ) -> bool {
        match self.unix_nanos.cmp(&other.unix_nanos) {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal => {
                self.phase
                    .as_ref()
                    .zip(other.phase.as_ref())
                    .is_some_and(|(left, right)| {
                        if left.cut_identity == right.cut_identity {
                            left.order > right.order
                        } else {
                            relation.is_some_and(|cuts| {
                                cuts.unix_nanos == self.unix_nanos && cuts.proves_after(left, right)
                            })
                        }
                    })
            }
        }
    }

    fn record(&self) -> Value {
        json!([
            self.unix_nanos.to_string(),
            self.phase.as_ref().map(IndustryPhaseWitness::record)
        ])
    }
}

impl IndustryPhaseWitness {
    fn record(&self) -> Value {
        let order = match self.order {
            Ordering::Less => "before",
            Ordering::Equal => "at",
            Ordering::Greater => "after",
        };
        json!([self.cut_identity, order, self.source_ref])
    }
}

impl IndustryTaxonomyWitness {
    fn validate(
        &self,
        receipt: &OriginalIndustryReceipt,
        relation: Option<&ReportCutRelation<'_>>,
    ) -> Result<()> {
        references([&self.source_ref])?;
        self.effective_from.validate()?;
        self.published_at.validate()?;
        if let Some(until) = &self.effective_until {
            until.validate()?;
            if self.effective_from.unix_nanos >= until.unix_nanos {
                return Err(IndustryArchiveError::Invalid);
            }
        }
        if [
            receipt.pages[0].acquired_at.as_ref(),
            receipt.complete_at.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|acquired| self.published_at.proved_after(acquired, relation))
        {
            return Err(IndustryArchiveError::Mismatch);
        }
        Ok(())
    }

    fn record(&self) -> Value {
        json!([
            self.source_ref,
            self.effective_from.record(),
            self.published_at.record(),
            self.effective_until.as_ref().map(IndustryMoment::record),
        ])
    }
}

impl IndustryInstrumentEvidence {
    fn validate(
        &self,
        selection: &IndustryArchiveSelection,
        calendar: &OnlyTradingCalendar,
    ) -> Result<()> {
        references([&self.source_ref])?;
        let specification = self.instrument.specification();
        if specification.instrument_id() != &selection.instrument
            || specification.asset_class().as_str() != "EQUITY"
            || specification.instrument_type().as_str() != "EQUITY"
            || specification.market_type().as_str() != "CASH"
            || specification.quote_currency().code() != "CNY"
            || specification.settlement_currency().code() != "CNY"
            || specification.timezone() != calendar.timezone().name()
            || specification
                .trading_calendar_id()
                .as_ref()
                .is_some_and(|id| id != calendar.calendar_id())
        {
            return Err(IndustryArchiveError::Mismatch);
        }
        Ok(())
    }
}

fn receipt_evidence(
    receipt: &OriginalIndustryReceipt,
    completeness_ref: &str,
    rules: &IndustryDateRules,
    edition: &IndustryTaxonomyWitness,
) -> String {
    let pages = receipt
        .pages
        .iter()
        .map(|page| {
            json!([
                page.reference,
                page.request,
                page.raw_sha256,
                page.acquired_at.as_ref().map(IndustryMoment::record)
            ])
        })
        .collect::<Vec<_>>();
    let mut witnesses = receipt.lifecycle.iter().collect::<Vec<_>>();
    witnesses.sort_by_cached_key(|witness| member_key(&witness.member));
    let lifecycle = witnesses
        .into_iter()
        .map(|witness| {
            json!([
                member_key(&witness.member),
                witness.member.l1_name,
                witness.publication.as_ref().map(IndustryMoment::record),
                witness.publication_ref,
                witness
                    .effective_phase
                    .as_ref()
                    .map(IndustryPhaseWitness::record),
                witness
                    .expiry_phase
                    .as_ref()
                    .map(IndustryPhaseWitness::record)
            ])
        })
        .collect::<Vec<_>>();
    let boundary = |value| match value {
        IndustryDateBoundary::CivilMidnight => "civil-midnight",
        IndustryDateBoundary::FirstSessionOpen => "first-session-open",
        IndustryDateBoundary::LastSessionClose => "last-session-close",
    };
    fingerprint(&json!([
        PROJECTION_VERSION,
        receipt.selection.source_id,
        receipt.selection.capture,
        receipt.selection.revision,
        receipt.selection.instrument.to_record(),
        receipt.calendar_fingerprint,
        receipt.original_ref,
        completeness_ref,
        receipt.instrument_evidence.source_ref,
        receipt.instrument_evidence.instrument.to_record(),
        rules.source_ref,
        boundary(rules.inclusion),
        boundary(rules.removal),
        edition.record(),
        receipt.complete_at.as_ref().map(IndustryMoment::record),
        pages,
        lifecycle
    ]))
}

fn fingerprint(record: &Value) -> String {
    industry_raw_sha256(&onlyalpha_json::compact_bytes(record))
}

fn parser_error(error: protocol::Error) -> IndustryArchiveError {
    match error {
        protocol::Error::Empty | protocol::Error::TooLarge => IndustryArchiveError::Missing,
        protocol::Error::Evidence | protocol::Error::Conflict => IndustryArchiveError::Mismatch,
        _ => IndustryArchiveError::Invalid,
    }
}

fn references<'a>(values: impl IntoIterator<Item = &'a String>) -> Result<()> {
    if values.into_iter().any(|reference| {
        reference.is_empty()
            || reference.len() > MAX_REFERENCE_BYTES
            || reference.trim() != reference
    }) {
        return Err(IndustryArchiveError::Invalid);
    }
    Ok(())
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
#[path = "tests/industry_archive_tests.rs"]
mod tests;
