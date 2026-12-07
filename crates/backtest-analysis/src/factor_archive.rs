//! Read-only verification of the three retained inputs to factor attribution.

use crate::{
    AttributionSourceReader, SourceBinding, SourceContext, SourceCutoff, SourceFacts, SourceIssue,
    SourceKind, SourceMoment, SourcePin, SourceReadError, SourceSnapshot,
    VerifiedDailyComparisonWindow,
    assembly::source_context,
    sources::{amount, digest, reference, sha256},
};
use onlyalpha_analytics::AttributionFactorReturnUnit;
use onlyalpha_domain::{
    base::OnlyDomainModel, identifiers::OnlyVenueId, numeric::only_multiply, time::OnlyTradingDay,
    value::OnlyCurrency,
};
use onlyalpha_runtime::trading::backtest::VerifiedBacktestAttribution;
use serde_json::{Value, json};
use std::cmp::Ordering;

const MAX_ORIGINAL_BYTES: usize = 64 * 1024 * 1024;

/// Exact delivery of one of the model, exposures, or realized returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorArchiveSelection {
    pub kind: SourceKind,
    pub source_id: String,
    pub revision: String,
}

/// Model conventions shared by all three deliveries. The definition digest
/// names the original definition even when a publisher reuses a version label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorArchiveModel {
    pub model_id: String,
    pub version: String,
    pub currency: OnlyCurrency,
    /// Publisher market mapped by the trusted adapter to its two covered
    /// venues, in the same order as the confirmed calendars.
    pub market_venues: [OnlyVenueId; 2],
    pub industry_classification: String,
    pub return_method: String,
    pub estimation_universe: String,
    pub definition_sha256: String,
}

impl FactorArchiveModel {
    fn record(&self) -> Value {
        json!([
            self.model_id,
            self.version,
            self.currency.to_record(),
            self.market_venues
                .each_ref()
                .map(OnlyDomainModel::to_record),
            self.industry_classification,
            self.return_method,
            self.estimation_universe,
            self.definition_sha256
        ])
    }
}

/// The original economic endpoints of a realized-return delivery. Each phase
/// witness relates that endpoint to the selected Runtime cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorArchivePeriod {
    pub dates: [OnlyTradingDay; 2],
    pub start: SourceMoment,
    pub end: SourceMoment,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorArchiveScope {
    pub model: FactorArchiveModel,
    pub calendar_fingerprints: [String; 2],
    /// Required for realized returns. Model and exposure validity is expressed
    /// by their effective intervals and acquisition evidence.
    pub period: Option<FactorArchivePeriod>,
}

impl FactorArchiveScope {
    fn record(&self) -> Value {
        json!([
            self.model.record(),
            self.calendar_fingerprints,
            self.period.as_ref().map(|period| json!([
                period.dates.map(|day| day.to_record()),
                period.start.record(),
                period.end.record()
            ]))
        ])
    }
}

/// Retained publisher bytes and a typed extraction supplied by an authorized
/// adapter. `facts` uses the publisher's model label and return units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorArchiveOriginal {
    pub reference: String,
    pub raw: Vec<u8>,
    pub scope: FactorArchiveScope,
    pub facts: SourceFacts,
}

impl FactorArchiveOriginal {
    /// Canonical digest of the typed original including original endpoints,
    /// model conventions, row multiplicity, units, and phase evidence.
    pub fn content_sha256(&self) -> String {
        digest(&json!([
            "factor-archive-original@1",
            self.scope.record(),
            self.facts.record()
        ]))
    }
}

/// Independent confirmation of the complete selected original and the typed
/// extraction. The confirmed content digest includes the complete delivered
/// row set, even when the publisher confirms that particular rows are absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorArchiveReceipt {
    pub selection: FactorArchiveSelection,
    pub original_ref: String,
    pub original_sha256: String,
    pub content_sha256: String,
    pub scope: FactorArchiveScope,
}

/// Trusted composition port. Authenticates the publisher, coverage, approved
/// instrument mapping, and release, receipt and phase evidence independently
/// of the original reader or the caller's pin. Returns None for missing proof.
pub trait FactorArchiveReceiptReader {
    fn read_receipt(
        &self,
        selection: &FactorArchiveSelection,
    ) -> Result<Option<FactorArchiveReceipt>, SourceReadError>;
}

/// Loads the exact retained original by authenticated reference. Adapters
/// bound their input size before loading and retain the declared units.
pub trait FactorArchiveOriginalReader {
    fn read_original(
        &self,
        reference: &str,
    ) -> Result<Option<FactorArchiveOriginal>, SourceReadError>;
}

/// Projects already retained factor data into the regular attribution reader.
pub struct FactorArchiveReader<'a> {
    window: &'a VerifiedDailyComparisonWindow,
    context: SourceContext,
    cutoff: &'a SourceCutoff,
    receipts: &'a dyn FactorArchiveReceiptReader,
    originals: &'a dyn FactorArchiveOriginalReader,
}

impl<'a> FactorArchiveReader<'a> {
    pub fn new(
        run: &VerifiedBacktestAttribution,
        window: &'a VerifiedDailyComparisonWindow,
        cutoff: &'a SourceCutoff,
        receipts: &'a dyn FactorArchiveReceiptReader,
        originals: &'a dyn FactorArchiveOriginalReader,
    ) -> Result<Self, SourceIssue> {
        if !window.matches(run) {
            return Err(SourceIssue::ContextMismatch);
        }
        let context = source_context(run);
        cutoff.validate_for(&context.period)?;
        Ok(Self {
            window,
            context,
            cutoff,
            receipts,
            originals,
        })
    }

    /// Verify an authorized delivery and freeze its identity in this window.
    /// Row visibility is reported by the ordinary attribution projection.
    pub fn pin(
        &self,
        selection: &FactorArchiveSelection,
    ) -> Result<Option<SourcePin>, SourceIssue> {
        Ok(self.load(selection, None)?.map(|snapshot| {
            let binding = &snapshot.binding;
            SourcePin {
                kind: binding.kind,
                source_id: binding.source_id.clone(),
                revision: binding.revision.clone(),
                snapshot: binding.snapshot.clone(),
                content_sha256: snapshot.content_sha256(),
                cutoff: binding.cutoff.clone(),
            }
        }))
    }

    fn load(
        &self,
        selection: &FactorArchiveSelection,
        expected: Option<&SourcePin>,
    ) -> Result<Option<SourceSnapshot>, SourceIssue> {
        reference(&selection.source_id)?;
        reference(&selection.revision)?;
        if !factor_source(selection.kind) {
            return Err(SourceIssue::Invalid);
        }
        let Some(receipt) = self.receipts.read_receipt(selection).map_err(read_issue)? else {
            return Ok(None);
        };
        if &receipt.selection != selection
            || !sha256(&receipt.original_sha256)
            || !sha256(&receipt.content_sha256)
        {
            return Err(SourceIssue::Mismatch);
        }
        reference(&receipt.original_ref)?;
        let snapshot = digest(&json!([
            "factor-archive-snapshot@1",
            selection.source_id,
            selection.revision,
            receipt.original_ref,
            receipt.original_sha256,
            receipt.content_sha256,
            receipt.scope.record()
        ]));
        if expected.is_some_and(|pin| pin.snapshot != snapshot) {
            return Err(SourceIssue::Mismatch);
        }

        let scope = self.verify_scope(selection.kind, &receipt);
        if !matches!(
            scope,
            Ok(()) | Err(SourceIssue::UnprovedPhase | SourceIssue::Missing)
        ) {
            scope?;
        }
        let original = self
            .originals
            .read_original(&receipt.original_ref)
            .map_err(read_issue)?;
        let original = original.ok_or(SourceIssue::Unreadable)?;
        if original.reference != receipt.original_ref
            || original.scope != receipt.scope
            || original.facts.kind() != selection.kind
            || original.raw.is_empty()
            || original.raw.len() > MAX_ORIGINAL_BYTES
            || onlyalpha_execution::digest(&original.raw) != receipt.original_sha256
        {
            return Err(SourceIssue::Mismatch);
        }

        let binding = SourceBinding {
            kind: selection.kind,
            source_id: selection.source_id.clone(),
            revision: selection.revision.clone(),
            snapshot,
            cutoff: self.cutoff.clone(),
            context: self.context.clone(),
        };
        original.facts.validate(&binding)?;
        if original.content_sha256() != receipt.content_sha256 {
            return Err(SourceIssue::Mismatch);
        }
        let facts = self.project(original.facts, &receipt.scope.model)?;
        scope?;
        let snapshot = SourceSnapshot { binding, facts };
        if expected.is_some_and(|pin| pin.content_sha256 != snapshot.content_sha256()) {
            return Err(SourceIssue::Mismatch);
        }
        Ok(Some(snapshot))
    }

    fn verify_scope(
        &self,
        kind: SourceKind,
        receipt: &FactorArchiveReceipt,
    ) -> Result<(), SourceIssue> {
        let model = &receipt.scope.model;
        for text in [
            &model.model_id,
            &model.version,
            &model.industry_classification,
            &model.return_method,
            &model.estimation_universe,
        ] {
            reference(text)?;
        }
        if &model.market_venues != self.window.venue_ids()
            || receipt.scope.calendar_fingerprints != *self.window.calendar_fingerprints()
            || model.currency != self.context.period.currency
            || !sha256(&model.definition_sha256)
            || (kind == SourceKind::FactorModel
                && model.definition_sha256 != receipt.original_sha256)
        {
            return Err(SourceIssue::Mismatch);
        }
        match (&receipt.scope.period, kind) {
            (Some(period), SourceKind::FactorReturns) => self.verify_period(period),
            (None, SourceKind::FactorReturns) => Err(SourceIssue::Missing),
            (Some(_), _) => Err(SourceIssue::Invalid),
            (None, _) => Ok(()),
        }
    }

    fn verify_period(&self, period: &FactorArchivePeriod) -> Result<(), SourceIssue> {
        let actual = &self.context.period;
        if period.dates != self.window.dates()
            || period.start.unix_nanos != actual.start.key.unix_nanos
            || period.end.unix_nanos != actual.end.key.unix_nanos
        {
            return Err(SourceIssue::Mismatch);
        }
        let start = period.start.relations_for(actual, self.cutoff)?[0];
        let end = period.end.relations_for(actual, self.cutoff)?[1];
        let orders = [start, end];
        if orders
            .iter()
            .flatten()
            .any(|order| *order != Ordering::Equal)
        {
            return Err(SourceIssue::Mismatch);
        }
        if orders.contains(&None) {
            return Err(SourceIssue::UnprovedPhase);
        }
        Ok(())
    }

    fn project(
        &self,
        mut facts: SourceFacts,
        model: &FactorArchiveModel,
    ) -> Result<SourceFacts, SourceIssue> {
        let version = digest(&json!(["factor-archive-model@1", model.record()]));
        match &mut facts {
            SourceFacts::FactorModel(definition) => {
                if definition.model_id != model.model_id
                    || definition.version != model.version
                    || definition.currency != model.currency
                {
                    return Err(SourceIssue::Mismatch);
                }
                definition.version = version;
            }
            SourceFacts::FactorExposures(delivery) => {
                delivery.require_model(&model.model_id, &model.version)?;
                delivery.model_version.clone_from(&version);
                for row in &mut delivery.rows {
                    if !model.market_venues.contains(row.instrument.venue()) {
                        return Err(SourceIssue::Mismatch);
                    }
                    row.model_version.clone_from(&version);
                }
            }
            SourceFacts::FactorReturns(delivery) => {
                delivery.require_model(&model.model_id, &model.version)?;
                delivery.model_version.clone_from(&version);
                for row in &mut delivery.rows {
                    let multiplier = match row.unit {
                        AttributionFactorReturnUnit::DecimalSimpleReturn => None,
                        AttributionFactorReturnUnit::PercentagePoints => Some("0.01"),
                        AttributionFactorReturnUnit::BasisPoints => Some("0.0001"),
                    };
                    if let Some(multiplier) = multiplier {
                        row.value = only_multiply(
                            &row.value,
                            &multiplier.parse().expect("fixed unit scale"),
                        )
                        .map_err(|_| SourceIssue::Invalid)?;
                        amount(&row.value)?;
                        row.unit = AttributionFactorReturnUnit::DecimalSimpleReturn;
                    }
                    row.model_version.clone_from(&version);
                }
            }
            _ => return Err(SourceIssue::Invalid),
        }
        Ok(facts)
    }
}

impl AttributionSourceReader for FactorArchiveReader<'_> {
    fn read(
        &self,
        pin: &SourcePin,
        context: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        if !factor_source(pin.kind) {
            return Ok(None);
        }
        if context != &self.context || &pin.cutoff != self.cutoff {
            return Err(SourceReadError::Mismatch);
        }
        let selection = FactorArchiveSelection {
            kind: pin.kind,
            source_id: pin.source_id.clone(),
            revision: pin.revision.clone(),
        };
        self.load(&selection, Some(pin))
            .map_err(|issue| match issue {
                SourceIssue::Unreadable => SourceReadError::Unreadable,
                _ => SourceReadError::Mismatch,
            })
    }
}

fn factor_source(kind: SourceKind) -> bool {
    matches!(
        kind,
        SourceKind::FactorModel | SourceKind::FactorExposures | SourceKind::FactorReturns
    )
}

fn read_issue(error: SourceReadError) -> SourceIssue {
    match error {
        SourceReadError::Unreadable => SourceIssue::Unreadable,
        SourceReadError::Mismatch => SourceIssue::Mismatch,
    }
}
