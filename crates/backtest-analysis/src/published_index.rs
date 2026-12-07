//! Comparison from a retained publication of official index levels.

use crate::sources::{amount, cut_record, digest, reference, sha256};
use crate::{
    SourceCutoff, SourceIssue, SourceMoment, SourceReadError, VerifiedDailyComparisonWindow,
};
use onlyalpha_analytics::{AttributionCut, AttributionPeriod, CycleEventKey};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    numeric::{ONLY_NUMERIC_POLICY, OnlyDecimal, only_divide, only_subtract},
    value::OnlyCurrency,
};
use onlyalpha_runtime::trading::backtest::{
    VerifiedBacktestAttribution, VerifiedBacktestAttributionCut,
};
use serde_json::{Value, json};
use std::{cmp::Ordering, fmt};

const COMPARISON_VERSION: &str = "published-index-return@1";
const MAX_ORIGINAL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishedIndexBasis {
    GrossDistributionsReinvested,
    NetDistributionsReinvested,
    Price,
}

impl PublishedIndexBasis {
    fn key(self) -> &'static str {
        match self {
            Self::GrossDistributionsReinvested => "gross-distributions-reinvested",
            Self::NetDistributionsReinvested => "net-distributions-reinvested",
            Self::Price => "price",
        }
    }
}

/// Selects one already authorized publisher, series, edition and original delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedIndexSelection {
    pub publisher: String,
    pub series: String,
    pub revision: String,
    pub capture: String,
    pub currency: OnlyCurrency,
    pub basis: PublishedIndexBasis,
}

impl PublishedIndexSelection {
    fn record(&self) -> Value {
        json!([
            self.publisher,
            self.series,
            self.revision,
            self.capture,
            self.currency.to_record(),
            self.basis.key(),
        ])
    }
}

/// A typed interpretation of one endpoint from the publisher's retained original.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedIndexPoint {
    pub selection: PublishedIndexSelection,
    pub close_unix_nanos: i128,
    pub level: OnlyDecimal,
}

impl PublishedIndexPoint {
    pub fn content_sha256(&self) -> String {
        digest(&json!([
            "published-index-level@1",
            self.selection.record(),
            self.close_unix_nanos.to_string(),
            self.level.to_string(),
        ]))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedIndexOriginal {
    pub bytes: Vec<u8>,
    pub point: PublishedIndexPoint,
}

/// Original observation and its verified relation to the exact Runtime market cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedIndexPointReceipt {
    /// Endpoint locator in the retained original. Two locators can share the same original bytes.
    pub original_ref: String,
    pub raw_sha256: String,
    pub point_sha256: String,
    pub market_close_ref: String,
    pub runtime_market_identity: String,
    pub published_at: SourceMoment,
    pub acquired_at: Option<SourceMoment>,
}

impl PublishedIndexPointReceipt {
    fn record(&self) -> Value {
        json!([
            self.original_ref,
            self.raw_sha256,
            self.point_sha256,
            self.market_close_ref,
            self.runtime_market_identity,
            self.published_at.record(),
            self.acquired_at.as_ref().map(SourceMoment::record),
        ])
    }

    fn verify_binding(
        &self,
        market_identity: &str,
        scope: PublishedIndexEvidenceScope,
    ) -> Result<(), PublishedIndexError> {
        for key in [&self.original_ref, &self.market_close_ref] {
            reference(key).map_err(|issue| scope.issue(issue))?;
        }
        if self.runtime_market_identity != market_identity {
            return Err(scope.issue(SourceIssue::Mismatch));
        }
        if !sha256(&self.raw_sha256) || !sha256(&self.point_sha256) {
            return Err(scope.issue(SourceIssue::Invalid));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedIndexReceipt {
    pub selection: PublishedIndexSelection,
    pub receipt_ref: String,
    pub coverage_ref: String,
    pub methodology_ref: String,
    pub calendar_fingerprints: [String; 2],
    pub start: PublishedIndexPointReceipt,
    pub end: PublishedIndexPointReceipt,
    pub complete_at: Option<SourceMoment>,
}

/// Installed by the authorized composition boundary. The receipt resolves the
/// trusted publisher and frozen edition, authenticates both original byte and
/// interpreted point digests, and verifies the original publication, observed
/// acquisition, batch completion and their order. It also attests the index's
/// market-close convention and the linkage of both index observations to the
/// exact Runtime market events, on both verified market calendars. The trusted
/// reader verifies that the configured publisher and series are the official
/// gross-distribution-reinvested close series. A timestamp with reduced precision
/// cannot substitute for a verified acquisition boundary or phase witness. A date
/// label, payload hash or a receipt prepared by the original file reader does
/// not establish these facts. Missing authority or coverage returns None.
pub trait PublishedIndexReceiptReader {
    fn read_receipt(
        &self,
        selection: &PublishedIndexSelection,
    ) -> Result<Option<PublishedIndexReceipt>, SourceReadError>;
}

/// Reads the exact bounded bytes and typed point from the retained delivery.
/// An endpoint's authenticity comes from the separately resolved receipt. If a
/// receipt confirms the endpoint, absence of its original is unreadable.
pub trait PublishedIndexOriginalReader {
    fn read_original(
        &self,
        original_ref: &str,
    ) -> Result<Option<PublishedIndexOriginal>, SourceReadError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedIndexPin {
    pub selection: PublishedIndexSelection,
    pub projection_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedIndexComparison {
    pub calculation_version: &'static str,
    pub pin: PublishedIndexPin,
    pub period: AttributionPeriod,
    pub cutoff: SourceCutoff,
    pub receipt: PublishedIndexReceipt,
    pub start: PublishedIndexPoint,
    pub end: PublishedIndexPoint,
    pub value: OnlyDecimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishedIndexEvidenceScope {
    Window,
    Delivery,
    StartPoint,
    EndPoint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublishedIndexError {
    pub scope: PublishedIndexEvidenceScope,
    pub reason: SourceIssue,
}

impl fmt::Display for PublishedIndexError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "published index {:?}: {:?}", self.scope, self.reason)
    }
}

impl std::error::Error for PublishedIndexError {}

impl PublishedIndexEvidenceScope {
    fn issue(self, reason: SourceIssue) -> PublishedIndexError {
        PublishedIndexError {
            scope: self,
            reason,
        }
    }

    fn io_issue(self, error: SourceReadError) -> PublishedIndexError {
        self.issue(match error {
            SourceReadError::Unreadable => SourceIssue::Unreadable,
            SourceReadError::Mismatch => SourceIssue::Mismatch,
        })
    }
}

/// Computes the publisher's realized gross total return independently of any
/// holdings benchmark. The independently verified daily window binds the two
/// common market closes and calendars to this run. On replay, pass the
/// previously returned pin. The composition boundary verifies the cutoff's
/// phase witness before the call.
pub fn compare_published_index(
    run: &VerifiedBacktestAttribution,
    daily_window: &VerifiedDailyComparisonWindow,
    cutoff: &SourceCutoff,
    selection: &PublishedIndexSelection,
    existing: Option<&PublishedIndexPin>,
    receipts: &dyn PublishedIndexReceiptReader,
    originals: &dyn PublishedIndexOriginalReader,
) -> Result<PublishedIndexComparison, PublishedIndexError> {
    if !daily_window.matches(run) {
        return Err(PublishedIndexEvidenceScope::Window.issue(SourceIssue::Mismatch));
    }
    let cut = |row: &VerifiedBacktestAttributionCut| AttributionCut {
        key: CycleEventKey {
            unix_nanos: row.time_nanos(),
            sequence: row.event_ordinal(),
        },
        identity: row.identity().into(),
    };
    let window = ComparisonWindow {
        run: run.run_fingerprint(),
        execution: run.execution_fingerprint(),
        input_pin: run.input_pin(),
        calendars: daily_window.calendar_fingerprints(),
        start_market: run.start().market_identity(),
        end_market: run.end().market_identity(),
        period: AttributionPeriod {
            start: cut(run.start()),
            end: cut(run.end()),
            currency: run.currency().clone(),
        },
    };
    window.compare(cutoff, selection, existing, receipts, originals)
}

struct ComparisonWindow<'a> {
    run: &'a str,
    execution: &'a str,
    input_pin: &'a str,
    calendars: &'a [String; 2],
    start_market: &'a str,
    end_market: &'a str,
    period: AttributionPeriod,
}

impl ComparisonWindow<'_> {
    fn compare(
        self,
        cutoff: &SourceCutoff,
        selection: &PublishedIndexSelection,
        existing: Option<&PublishedIndexPin>,
        receipts: &dyn PublishedIndexReceiptReader,
        originals: &dyn PublishedIndexOriginalReader,
    ) -> Result<PublishedIndexComparison, PublishedIndexError> {
        use PublishedIndexEvidenceScope::{Delivery, EndPoint, StartPoint, Window};

        cutoff
            .validate_for(&self.period)
            .map_err(|issue| Window.issue(issue))?;
        for key in [
            &selection.publisher,
            &selection.series,
            &selection.revision,
            &selection.capture,
        ] {
            reference(key).map_err(|issue| Delivery.issue(issue))?;
        }
        if selection.basis != PublishedIndexBasis::GrossDistributionsReinvested {
            return Err(Delivery.issue(SourceIssue::Invalid));
        }
        if selection.currency != self.period.currency
            || existing.is_some_and(|pin| &pin.selection != selection)
        {
            return Err(Delivery.issue(SourceIssue::Mismatch));
        }

        let receipt = receipts
            .read_receipt(selection)
            .map_err(|error| Delivery.io_issue(error))?
            .ok_or_else(|| Delivery.issue(SourceIssue::Missing))?;
        if &receipt.selection != selection
            || &receipt.calendar_fingerprints != self.calendars
            || receipt.start.original_ref == receipt.end.original_ref
        {
            return Err(Delivery.issue(SourceIssue::Mismatch));
        }
        for key in [
            &receipt.receipt_ref,
            &receipt.coverage_ref,
            &receipt.methodology_ref,
        ] {
            reference(key).map_err(|issue| Delivery.issue(issue))?;
        }
        receipt
            .start
            .verify_binding(self.start_market, StartPoint)?;
        receipt.end.verify_binding(self.end_market, EndPoint)?;
        let pin = self.pin(cutoff, &receipt);
        if existing.is_some_and(|expected| expected != &pin) {
            return Err(Delivery.issue(SourceIssue::Mismatch));
        }

        let start = read_point(
            &receipt.start,
            selection,
            &self.period.start,
            originals,
            StartPoint,
        );
        let end = read_point(
            &receipt.end,
            selection,
            &self.period.end,
            originals,
            EndPoint,
        );
        let timing = validate_timing(&self.period, cutoff, &receipt);
        for error in [
            start.as_ref().err(),
            end.as_ref().err(),
            timing.as_ref().err(),
        ]
        .into_iter()
        .flatten()
        {
            if matches!(error.reason, SourceIssue::Mismatch | SourceIssue::Invalid) {
                return Err(*error);
            }
        }
        let start = start?;
        let end = end?;
        timing?;
        let change = only_subtract(&end.level, &start.level)
            .map_err(|_| Delivery.issue(SourceIssue::Invalid))?;
        let value =
            only_divide(&change, &start.level).map_err(|_| Delivery.issue(SourceIssue::Invalid))?;
        Ok(PublishedIndexComparison {
            calculation_version: COMPARISON_VERSION,
            pin,
            period: self.period,
            cutoff: cutoff.clone(),
            receipt,
            start,
            end,
            value,
        })
    }

    fn pin(&self, cutoff: &SourceCutoff, receipt: &PublishedIndexReceipt) -> PublishedIndexPin {
        PublishedIndexPin {
            selection: receipt.selection.clone(),
            projection_sha256: digest(&json!([
                COMPARISON_VERSION,
                ONLY_NUMERIC_POLICY,
                self.run,
                self.execution,
                self.input_pin,
                self.calendars,
                cut_record(&self.period.start),
                cut_record(&self.period.end),
                cutoff.record(),
                receipt.selection.record(),
                receipt.receipt_ref,
                receipt.coverage_ref,
                receipt.methodology_ref,
                receipt.start.record(),
                receipt.end.record(),
                receipt.complete_at.as_ref().map(SourceMoment::record),
            ])),
        }
    }
}

fn read_point(
    receipt: &PublishedIndexPointReceipt,
    selection: &PublishedIndexSelection,
    cut: &AttributionCut,
    originals: &dyn PublishedIndexOriginalReader,
    scope: PublishedIndexEvidenceScope,
) -> Result<PublishedIndexPoint, PublishedIndexError> {
    let original = originals
        .read_original(&receipt.original_ref)
        .map_err(|error| scope.io_issue(error))?
        .ok_or_else(|| scope.issue(SourceIssue::Unreadable))?;
    if original.bytes.is_empty() || original.bytes.len() > MAX_ORIGINAL_BYTES {
        return Err(scope.issue(SourceIssue::Invalid));
    }
    if original.point.selection != *selection
        || original.point.close_unix_nanos != cut.key.unix_nanos
        || onlyalpha_execution::digest(&original.bytes) != receipt.raw_sha256
    {
        return Err(scope.issue(SourceIssue::Mismatch));
    }
    amount(&original.point.level).map_err(|issue| scope.issue(issue))?;
    if original.point.content_sha256() != receipt.point_sha256 {
        return Err(scope.issue(SourceIssue::Mismatch));
    }
    if original.point.level.is_zero() || original.point.level.is_negative() {
        return Err(scope.issue(SourceIssue::Invalid));
    }
    Ok(original.point)
}

#[derive(Clone, Copy)]
struct ReportMoment {
    unix_nanos: i128,
    relations: [Option<Ordering>; 3],
}

impl ReportMoment {
    fn new(
        moment: &SourceMoment,
        period: &AttributionPeriod,
        cutoff: &SourceCutoff,
        scope: PublishedIndexEvidenceScope,
    ) -> Result<Self, PublishedIndexError> {
        Ok(Self {
            unix_nanos: moment.unix_nanos,
            relations: moment
                .relations_for(period, cutoff)
                .map_err(|issue| scope.issue(issue))?,
        })
    }

    fn proved_before(self, other: Self) -> bool {
        self.unix_nanos < other.unix_nanos
            || (self.unix_nanos == other.unix_nanos
                && self
                    .relations
                    .into_iter()
                    .zip(other.relations)
                    .any(|(left, right)| matches!((left, right), (Some(a), Some(b)) if a < b)))
    }

    fn close_relation(self, scope: PublishedIndexEvidenceScope) -> Option<Ordering> {
        let [opening, closing, _] = self.relations;
        if scope == PublishedIndexEvidenceScope::StartPoint {
            opening
        } else {
            closing
        }
    }

    fn verify_window(self, scope: PublishedIndexEvidenceScope) -> Result<(), PublishedIndexError> {
        let close = self.close_relation(scope);
        let cutoff = self.relations[2];
        if close == Some(Ordering::Less) {
            return Err(scope.issue(SourceIssue::Mismatch));
        }
        if cutoff == Some(Ordering::Greater) {
            return Err(scope.issue(SourceIssue::OutsideCutoff));
        }
        if close.is_none() || cutoff.is_none() {
            return Err(scope.issue(SourceIssue::UnprovedPhase));
        }
        Ok(())
    }
}

fn validate_timing(
    period: &AttributionPeriod,
    cutoff: &SourceCutoff,
    receipt: &PublishedIndexReceipt,
) -> Result<(), PublishedIndexError> {
    use PublishedIndexEvidenceScope::{Delivery, EndPoint, StartPoint};
    let completion = receipt
        .complete_at
        .as_ref()
        .map(|time| ReportMoment::new(time, period, cutoff, Delivery))
        .transpose();
    let complete = completion.as_ref().ok().copied().flatten();
    let read_point_times = |point: &PublishedIndexPointReceipt,
                            scope: PublishedIndexEvidenceScope| {
        let published = ReportMoment::new(&point.published_at, period, cutoff, scope)?;
        let acquired = point
            .acquired_at
            .as_ref()
            .map(|time| ReportMoment::new(time, period, cutoff, scope))
            .transpose()?;
        if published.close_relation(scope) == Some(Ordering::Less)
            || acquired.is_some_and(|observed| observed.proved_before(published))
            || complete.is_some_and(|done| {
                done.proved_before(published)
                    || acquired.is_some_and(|observed| done.proved_before(observed))
            })
        {
            return Err(scope.issue(SourceIssue::Mismatch));
        }
        Ok((published, acquired, scope))
    };
    let start = read_point_times(&receipt.start, StartPoint);
    let end = read_point_times(&receipt.end, EndPoint);
    let complete = completion?;
    for (published, acquired, scope) in [start?, end?] {
        published.verify_window(scope)?;
        acquired
            .ok_or_else(|| scope.issue(SourceIssue::MissingAcquisition))?
            .verify_window(scope)?;
    }
    complete
        .ok_or_else(|| Delivery.issue(SourceIssue::MissingAcquisition))?
        .verify_window(Delivery)
}

#[cfg(test)]
#[path = "tests/published_index.rs"]
mod tests;
