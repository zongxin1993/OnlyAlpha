//! Read-only selection and verification of immutable attribution input sources.

use onlyalpha_analytics::{
    AttributionCut, AttributionFactorDefinition, AttributionFactorReturnUnit, AttributionPeriod,
    AttributionPortfolioScope, AttributionPosition, CycleEventKey, IndustryGroup,
};
use onlyalpha_domain::{
    base::OnlyDomainModel, identifiers::OnlyInstrumentId, numeric::OnlyDecimal, value::OnlyCurrency,
};
use serde_json::{Value, json};
use std::{cmp::Ordering, collections::BTreeSet};

const MAX_REFERENCE_BYTES: usize = 256;
const MAX_ROWS: usize = 100_000;
const MAX_FACTORS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SourceKind {
    AssetReturns,
    CashReturn,
    Industry,
    Benchmark,
    Strategy,
    FactorModel,
    FactorExposures,
    FactorReturns,
}

impl SourceKind {
    fn tag(self) -> &'static str {
        match self {
            Self::AssetReturns => "asset-returns",
            Self::CashReturn => "cash-return",
            Self::Industry => "industry",
            Self::Benchmark => "benchmark",
            Self::Strategy => "strategy",
            Self::FactorModel => "factor-model",
            Self::FactorExposures => "factor-exposures",
            Self::FactorReturns => "factor-returns",
        }
    }
}

/// The immutable report evidence cutoff selected with the source revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceCutoff {
    pub unix_nanos: i128,
    pub identity: String,
    /// Required for a distinct cutoff at the same instant as the closing cut.
    pub closing: Option<PhaseProof>,
}

impl SourceCutoff {
    pub(crate) fn record(&self) -> Value {
        json!([
            self.unix_nanos.to_string(),
            self.identity,
            self.closing.as_ref().map(PhaseProof::record)
        ])
    }

    /// Check the cutoff and its closing-phase witness against the selected period.
    /// The trusted composition boundary establishes the origin of the witness.
    pub fn validate_for(&self, period: &AttributionPeriod) -> Result<(), SourceIssue> {
        reference(&self.identity)?;
        let end = &period.end;
        if self.identity == period.start.identity
            || self.unix_nanos < end.key.unix_nanos
            || (self.identity == end.identity && self.unix_nanos != end.key.unix_nanos)
        {
            return Err(SourceIssue::Invalid);
        }
        if self.unix_nanos != end.key.unix_nanos || self.identity == end.identity {
            return if self.closing.is_some() {
                Err(SourceIssue::Mismatch)
            } else {
                Ok(())
            };
        }
        let proof = self.closing.as_ref().ok_or(SourceIssue::UnprovedPhase)?;
        reference(&proof.source_ref)?;
        if proof.boundary != end.identity || proof.order == Ordering::Less {
            return Err(SourceIssue::Mismatch);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePin {
    pub kind: SourceKind,
    pub source_id: String,
    pub revision: String,
    pub snapshot: String,
    pub content_sha256: String,
    pub cutoff: SourceCutoff,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceContext {
    pub run: String,
    pub portfolio: AttributionPortfolioScope,
    pub period: AttributionPeriod,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceBinding {
    pub kind: SourceKind,
    pub source_id: String,
    pub revision: String,
    pub snapshot: String,
    pub cutoff: SourceCutoff,
    pub context: SourceContext,
}

impl SourceBinding {
    fn record(&self) -> Value {
        let period = &self.context.period;
        json!([
            self.kind.tag(),
            self.source_id,
            self.revision,
            self.snapshot,
            self.cutoff.record(),
            self.context.run,
            self.context.portfolio.portfolio_id,
            self.context.portfolio.source_ref,
            cut_record(&period.start),
            cut_record(&period.end),
            period.currency.to_record()
        ])
    }

    /// A bounded row reference namespaced to the verified snapshot and report context.
    pub fn evidence_ref(&self, fact_ref: &str) -> String {
        digest(&json!([
            "attribution-source-row@1",
            self.record(),
            fact_ref
        ]))
    }
}

pub(crate) fn cut_record(cut: &AttributionCut) -> Value {
    json!([
        cut.key.unix_nanos.to_string(),
        cut.key.sequence,
        cut.identity
    ])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceReadError {
    Unreadable,
    Mismatch,
}

/// A reader installed at the trusted composition boundary. It must resolve the
/// pinned authority and revision, re-read and verify that authority's retained
/// content and prove the binding and phase witnesses before returning a snapshot.
/// A caller-selected pin, its fingerprint and public input types are selectors
/// and integrity checks. They do not authorize a reader or attest origin.
pub trait AttributionSourceReader {
    fn read(
        &self,
        pin: &SourcePin,
        context: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceIssue {
    Unselected,
    Missing,
    Unreadable,
    Invalid,
    Mismatch,
    ContextMismatch,
    UnprovedPhase,
    MissingAcquisition,
    OutsideCutoff,
    InapplicableAtOpening,
}

impl SourceIssue {
    pub(crate) fn is_omission(self) -> bool {
        matches!(
            self,
            Self::UnprovedPhase
                | Self::MissingAcquisition
                | Self::OutsideCutoff
                | Self::InapplicableAtOpening
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSnapshot {
    pub binding: SourceBinding,
    pub facts: SourceFacts,
}

impl SourceSnapshot {
    /// Fingerprint of the typed content and full binding. Independent row order
    /// is immaterial. Row multiplicity and every source and phase reference remain bound.
    pub fn content_sha256(&self) -> String {
        digest(&json!([
            "attribution-source-content@2",
            self.binding.record(),
            self.facts.record()
        ]))
    }
}

pub(crate) fn read_source(
    reader: &dyn AttributionSourceReader,
    pin: Option<&SourcePin>,
    expected: SourceKind,
    context: &SourceContext,
) -> Result<SourceSnapshot, SourceIssue> {
    let pin = pin.ok_or(SourceIssue::Unselected)?;
    let period = &context.period;
    for id in [
        &pin.source_id,
        &pin.revision,
        &pin.snapshot,
        &context.run,
        &context.portfolio.portfolio_id,
        &context.portfolio.source_ref,
        &period.start.identity,
        &period.end.identity,
    ] {
        reference(id)?;
    }
    if pin.kind != expected
        || !sha256(&pin.content_sha256)
        || period.start.key.unix_nanos >= period.end.key.unix_nanos
        || period.start.identity == period.end.identity
    {
        return Err(SourceIssue::Invalid);
    }
    pin.cutoff.validate_for(period)?;
    let mut snapshot = reader
        .read(pin, context)
        .map_err(|error| match error {
            SourceReadError::Unreadable => SourceIssue::Unreadable,
            SourceReadError::Mismatch => SourceIssue::Mismatch,
        })?
        .ok_or(SourceIssue::Missing)?;
    let binding = &snapshot.binding;
    if &binding.context != context {
        return Err(SourceIssue::ContextMismatch);
    }
    if binding.kind != expected
        || snapshot.facts.kind() != expected
        || binding.source_id != pin.source_id
        || binding.revision != pin.revision
        || binding.snapshot != pin.snapshot
        || binding.cutoff != pin.cutoff
    {
        return Err(SourceIssue::Mismatch);
    }
    snapshot.facts.validate(binding)?;
    if snapshot.content_sha256() != pin.content_sha256 {
        return Err(SourceIssue::Mismatch);
    }
    if let SourceFacts::FactorReturns(delivery) = &snapshot.facts
        && delivery
            .rows
            .iter()
            .any(|row| row.unit != AttributionFactorReturnUnit::DecimalSimpleReturn)
    {
        return Err(SourceIssue::Invalid);
    }
    snapshot.facts.sort_rows();
    Ok(snapshot)
}

pub(crate) fn reference(value: &str) -> Result<(), SourceIssue> {
    if value.is_empty() || value.len() > MAX_REFERENCE_BYTES || value.trim() != value {
        return Err(SourceIssue::Invalid);
    }
    Ok(())
}

pub(crate) fn sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn digest(record: &Value) -> String {
    let bytes = serde_json::to_vec(record).expect("typed attribution digest record");
    onlyalpha_execution::digest(&bytes)
}

/// Relation of an occurrence to an exact boundary in the common event order.
/// The reader verifies the witness against the owning source. Vendor-local
/// counters are deliberately absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhaseProof {
    pub boundary: String,
    pub order: Ordering,
    pub source_ref: String,
}

impl PhaseProof {
    fn record(&self) -> Value {
        let order = match self.order {
            Ordering::Less => "before",
            Ordering::Equal => "at",
            Ordering::Greater => "after",
        };
        json!([self.boundary, order, self.source_ref])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceMoment {
    pub unix_nanos: i128,
    /// A phase witness is needed only at a coincident boundary nanosecond.
    pub opening: Option<PhaseProof>,
    pub closing: Option<PhaseProof>,
    pub cutoff: Option<PhaseProof>,
}

impl SourceMoment {
    pub(crate) fn record(&self) -> Value {
        json!([
            self.unix_nanos.to_string(),
            self.opening.as_ref().map(PhaseProof::record),
            self.closing.as_ref().map(PhaseProof::record),
            self.cutoff.as_ref().map(PhaseProof::record)
        ])
    }

    fn relative_to(
        &self,
        nanos: i128,
        identity: &str,
        phase: Option<&PhaseProof>,
    ) -> Result<Option<Ordering>, SourceIssue> {
        let order = self.unix_nanos.cmp(&nanos);
        match (order, phase) {
            (Ordering::Equal, Some(proof)) => {
                reference(&proof.source_ref)?;
                if proof.boundary != identity {
                    return Err(SourceIssue::Mismatch);
                }
                Ok(Some(proof.order))
            }
            (Ordering::Equal, None) => Ok(None),
            (_, None) => Ok(Some(order)),
            (_, Some(_)) => Err(SourceIssue::Mismatch),
        }
    }

    fn relations(&self, binding: &SourceBinding) -> Result<[Option<Ordering>; 3], SourceIssue> {
        self.relations_for(&binding.context.period, &binding.cutoff)
    }

    pub(crate) fn relations_for(
        &self,
        period: &AttributionPeriod,
        cutoff: &SourceCutoff,
    ) -> Result<[Option<Ordering>; 3], SourceIssue> {
        let opening = self.relative_to(
            period.start.key.unix_nanos,
            &period.start.identity,
            self.opening.as_ref(),
        )?;
        let closing = self.relative_to(
            period.end.key.unix_nanos,
            &period.end.identity,
            self.closing.as_ref(),
        )?;
        let limit = self.relative_to(cutoff.unix_nanos, &cutoff.identity, self.cutoff.as_ref())?;
        if cutoff.identity == period.end.identity
            || cutoff
                .closing
                .as_ref()
                .is_some_and(|proof| proof.order == Ordering::Equal)
        {
            if matches!((closing, limit), (Some(left), Some(right)) if left != right) {
                return Err(SourceIssue::Mismatch);
            }
            let shared = closing.or(limit);
            return Ok([opening, shared, shared]);
        }
        // Distinct phases in the same nanosecond may be compared via the
        // cutoff's independently checked relation to the close.
        let strictly_later = cutoff.unix_nanos > period.end.key.unix_nanos
            || cutoff
                .closing
                .as_ref()
                .is_some_and(|proof| proof.order == Ordering::Greater);
        if matches!((closing, limit), (Some(close), Some(limit)) if close < limit
            || (strictly_later && close == Ordering::Equal && limit == Ordering::Equal))
        {
            return Err(SourceIssue::Mismatch);
        }
        let closing = closing.or_else(|| match limit {
            Some(Ordering::Equal | Ordering::Greater) if strictly_later => Some(Ordering::Greater),
            _ => None,
        });
        let limit = limit.or_else(|| match closing {
            Some(Ordering::Equal | Ordering::Less) if strictly_later => Some(Ordering::Less),
            _ => None,
        });
        Ok([opening, closing, limit])
    }

    fn key_at(&self, boundary: CycleEventKey, order: Ordering) -> CycleEventKey {
        // Analytics receives a comparison key, while the original phase
        // witness remains in the frozen input and its verified digest.
        let sequence = if self.unix_nanos == boundary.unix_nanos {
            match order {
                Ordering::Less => boundary.sequence.saturating_sub(1),
                Ordering::Equal => boundary.sequence,
                Ordering::Greater => boundary.sequence.saturating_add(1),
            }
        } else {
            0
        };
        CycleEventKey {
            unix_nanos: self.unix_nanos,
            sequence,
        }
    }

    /// Compare an authenticated observation with the frozen report cutoff.
    /// A coincident timestamp without a usable phase witness gives no ordering.
    pub fn relative_to_report_cutoff(
        &self,
        binding: &SourceBinding,
    ) -> Result<Option<Ordering>, SourceIssue> {
        Ok(self.relations(binding)?[2])
    }

    /// Check whether a realized fact is available at the frozen report cutoff.
    /// Source adapters can use this check before disclosing a derived diagnostic.
    pub fn validate_realized_visibility(
        &self,
        binding: &SourceBinding,
        acquired_at: Option<&Self>,
    ) -> Result<(), SourceIssue> {
        self.realized_key(binding, acquired_at).map(|_| ())
    }

    pub(crate) fn realized_key(
        &self,
        binding: &SourceBinding,
        acquired_at: Option<&Self>,
    ) -> Result<Option<CycleEventKey>, SourceIssue> {
        let publication = self.relations(binding)?;
        let acquisition = self.acquisition_relations(binding, publication, acquired_at)?;
        let [_, publication_close, publication_cutoff] = publication;
        let acquisition_close = acquisition.map(|[_, close, _]| close);
        let acquisition_cutoff = acquisition.map(|[_, _, cutoff]| cutoff);
        if publication_close == Some(Ordering::Less)
            || acquisition_close == Some(Some(Ordering::Less))
        {
            return Err(SourceIssue::Invalid);
        }
        if publication_cutoff == Some(Ordering::Greater)
            || acquisition_cutoff == Some(Some(Ordering::Greater))
        {
            return Err(SourceIssue::OutsideCutoff);
        }
        let (occurrence, [_, closing, cutoff]) = acquired_at
            .zip(acquisition)
            .ok_or(SourceIssue::MissingAcquisition)?;
        let closing = closing.ok_or(SourceIssue::UnprovedPhase)?;
        if publication_close.is_none() || publication_cutoff.is_none() || cutoff.is_none() {
            return Err(SourceIssue::UnprovedPhase);
        }
        Ok(Some(
            occurrence.key_at(binding.context.period.end.key, closing),
        ))
    }

    fn acquisition_relations(
        &self,
        binding: &SourceBinding,
        publication: [Option<Ordering>; 3],
        acquired_at: Option<&Self>,
    ) -> Result<Option<[Option<Ordering>; 3]>, SourceIssue> {
        let Some(acquired_at) = acquired_at else {
            return Ok(None);
        };
        let acquisition = acquired_at.relations(binding)?;
        if acquired_at.unix_nanos < self.unix_nanos
            || acquisition
                .into_iter()
                .zip(publication)
                .any(|(acquired, published)| {
                    matches!((acquired, published), (Some(left), Some(right)) if left < right)
                })
        {
            return Err(SourceIssue::Invalid);
        }
        Ok(Some(acquisition))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpeningTiming {
    pub effective_at: SourceMoment,
    pub known_at: SourceMoment,
    pub acquired_at: Option<SourceMoment>,
    /// First point outside the effective interval. None is an open-ended revision.
    pub effective_until: Option<SourceMoment>,
}

impl OpeningTiming {
    fn record(&self) -> Value {
        json!([
            self.effective_at.record(),
            self.known_at.record(),
            self.acquired_at.as_ref().map(SourceMoment::record),
            self.effective_until.as_ref().map(SourceMoment::record)
        ])
    }

    pub(crate) fn keys(
        &self,
        binding: &SourceBinding,
    ) -> Result<Option<(CycleEventKey, CycleEventKey)>, SourceIssue> {
        let [effective, _, _] = self.effective_at.relations(binding)?;
        let publication = self.known_at.relations(binding)?;
        let acquisition =
            self.known_at
                .acquisition_relations(binding, publication, self.acquired_at.as_ref())?;
        let known = publication[0];
        let expiry = if let Some(until) = &self.effective_until {
            let [expiry, _, _] = until.relations(binding)?;
            if until.unix_nanos < self.effective_at.unix_nanos
                || (until.unix_nanos == self.effective_at.unix_nanos
                    && matches!((effective, expiry), (Some(from), Some(to)) if to < from))
            {
                return Err(SourceIssue::Invalid);
            }
            expiry
        } else {
            Some(Ordering::Greater)
        };
        if effective == Some(Ordering::Greater)
            || known == Some(Ordering::Greater)
            || acquisition.is_some_and(|value| value[0] == Some(Ordering::Greater))
            || matches!(expiry, Some(Ordering::Less | Ordering::Equal))
        {
            return Err(SourceIssue::InapplicableAtOpening);
        }
        let (occurrence, [acquired, _, _]) = self
            .acquired_at
            .as_ref()
            .zip(acquisition)
            .ok_or(SourceIssue::MissingAcquisition)?;
        let effective = effective.ok_or(SourceIssue::UnprovedPhase)?;
        let acquired = acquired.ok_or(SourceIssue::UnprovedPhase)?;
        if known.is_none() || expiry.is_none() {
            return Err(SourceIssue::UnprovedPhase);
        }
        let start = binding.context.period.start.key;
        Ok(Some((
            self.effective_at.key_at(start, effective),
            occurrence.key_at(start, acquired),
        )))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetReturnBasis {
    TotalReturnExcludingAccountFees,
    PriceReturn,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetReturnFact {
    pub instrument: OnlyInstrumentId,
    pub source_ref: String,
    pub value: OnlyDecimal,
    pub known_at: SourceMoment,
    pub acquired_at: Option<SourceMoment>,
    pub basis: AssetReturnBasis,
}

/// The cash authority proves explicit zeros over the exact bounded period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashReturnFact {
    pub source_ref: String,
    pub value: OnlyDecimal,
    pub known_at: SourceMoment,
    pub acquired_at: Option<SourceMoment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustrySnapshot {
    pub taxonomy: String,
    pub version: String,
    pub level: String,
    pub classifications: Vec<IndustryFact>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryFact {
    pub instrument: OnlyInstrumentId,
    pub industry: String,
    pub source_ref: String,
    pub timing: OpeningTiming,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchmarkSnapshot {
    pub benchmark_id: String,
    pub version: String,
    pub total_value: OnlyDecimal,
    pub positions: Vec<AttributionPosition>,
    pub cash_value: Option<OnlyDecimal>,
    pub cash_return: Option<CashReturnFact>,
    pub timing: OpeningTiming,
    /// The independently verified coverage witness of the complete opening composition.
    pub coverage_ref: Option<String>,
    pub reference_returns: Vec<IndustryReferenceFact>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryReferenceFact {
    pub taxonomy: String,
    pub version: String,
    pub level: String,
    pub group: IndustryGroup,
    pub source_ref: String,
    pub value: OnlyDecimal,
    pub known_at: SourceMoment,
    pub acquired_at: Option<SourceMoment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyIdentityFact {
    pub cluster: String,
    pub revision: String,
    pub strategy_id: String,
    pub source_ref: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorModelFact {
    pub model_id: String,
    pub version: String,
    pub currency: OnlyCurrency,
    pub factors: Vec<AttributionFactorDefinition>,
    pub timing: OpeningTiming,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorExposureFact {
    pub model_id: String,
    pub model_version: String,
    pub instrument: OnlyInstrumentId,
    pub factor_id: String,
    pub exposure_unit: String,
    pub source_ref: String,
    pub timing: OpeningTiming,
    pub value: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorReturnFact {
    pub model_id: String,
    pub model_version: String,
    pub factor_id: String,
    pub exposure_unit: String,
    pub source_ref: String,
    pub known_at: SourceMoment,
    pub acquired_at: Option<SourceMoment>,
    pub unit: AttributionFactorReturnUnit,
    pub value: OnlyDecimal,
}

/// Model identity attested for an entire factor delivery, including an empty one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorDelivery<T> {
    pub model_id: String,
    pub model_version: String,
    pub rows: Vec<T>,
}

impl<T> FactorDelivery<T> {
    pub(crate) fn require_model(&self, model_id: &str, version: &str) -> Result<(), SourceIssue> {
        if self.model_id != model_id || self.model_version != version {
            return Err(SourceIssue::Mismatch);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceFacts {
    AssetReturns(Vec<AssetReturnFact>),
    CashReturn(CashReturnFact),
    Industry(IndustrySnapshot),
    Benchmark(BenchmarkSnapshot),
    Strategy(Vec<StrategyIdentityFact>),
    FactorModel(FactorModelFact),
    FactorExposures(FactorDelivery<FactorExposureFact>),
    FactorReturns(FactorDelivery<FactorReturnFact>),
}

impl SourceFacts {
    pub(crate) fn kind(&self) -> SourceKind {
        match self {
            Self::AssetReturns(_) => SourceKind::AssetReturns,
            Self::CashReturn(_) => SourceKind::CashReturn,
            Self::Industry(_) => SourceKind::Industry,
            Self::Benchmark(_) => SourceKind::Benchmark,
            Self::Strategy(_) => SourceKind::Strategy,
            Self::FactorModel(_) => SourceKind::FactorModel,
            Self::FactorExposures(_) => SourceKind::FactorExposures,
            Self::FactorReturns(_) => SourceKind::FactorReturns,
        }
    }

    pub(crate) fn record(&self) -> Value {
        let body = match self {
            Self::AssetReturns(rows) => json!(row_digests(rows, |row| {
                let basis = match row.basis {
                    AssetReturnBasis::TotalReturnExcludingAccountFees => "total-ex-fees",
                    AssetReturnBasis::PriceReturn => "price",
                };
                json!([
                    row.instrument.to_record(),
                    row.source_ref,
                    row.value.to_string(),
                    row.known_at.record(),
                    row.acquired_at.as_ref().map(SourceMoment::record),
                    basis
                ])
            })),
            Self::CashReturn(row) => row.record(),
            Self::Industry(industry) => json!([
                industry.taxonomy,
                industry.version,
                industry.level,
                row_digests(&industry.classifications, |row| json!([
                    row.instrument.to_record(),
                    row.industry,
                    row.source_ref,
                    row.timing.record()
                ]))
            ]),
            Self::Benchmark(benchmark) => json!([
                benchmark.benchmark_id,
                benchmark.version,
                benchmark.total_value.to_string(),
                row_digests(&benchmark.positions, |row| json!([
                    row.instrument.to_record(),
                    row.value.to_string()
                ])),
                benchmark.cash_value.as_ref().map(ToString::to_string),
                benchmark.cash_return.as_ref().map(CashReturnFact::record),
                benchmark.timing.record(),
                benchmark.coverage_ref,
                row_digests(&benchmark.reference_returns, IndustryReferenceFact::record)
            ]),
            Self::Strategy(rows) => json!(row_digests(rows, |row| json!([
                row.cluster,
                row.revision,
                row.strategy_id,
                row.source_ref
            ]))),
            Self::FactorModel(model) => json!([
                model.model_id,
                model.version,
                model.currency.to_record(),
                row_digests(&model.factors, |row| json!([
                    row.factor_id,
                    row.exposure_unit
                ])),
                model.timing.record()
            ]),
            Self::FactorExposures(delivery) => json!([
                delivery.model_id,
                delivery.model_version,
                row_digests(&delivery.rows, |row| json!([
                    row.model_id,
                    row.model_version,
                    row.instrument.to_record(),
                    row.factor_id,
                    row.exposure_unit,
                    row.source_ref,
                    row.timing.record(),
                    row.value.to_string()
                ]))
            ]),
            Self::FactorReturns(delivery) => json!([
                delivery.model_id,
                delivery.model_version,
                row_digests(&delivery.rows, |row| {
                    let unit = match row.unit {
                        AttributionFactorReturnUnit::DecimalSimpleReturn => "decimal",
                        AttributionFactorReturnUnit::PercentagePoints => "percentage-points",
                        AttributionFactorReturnUnit::BasisPoints => "basis-points",
                    };
                    json!([
                        row.model_id,
                        row.model_version,
                        row.factor_id,
                        row.exposure_unit,
                        row.source_ref,
                        row.known_at.record(),
                        row.acquired_at.as_ref().map(SourceMoment::record),
                        unit,
                        row.value.to_string()
                    ])
                })
            ]),
        };
        json!([self.kind().tag(), body])
    }

    pub(crate) fn validate(&self, binding: &SourceBinding) -> Result<(), SourceIssue> {
        match self {
            Self::AssetReturns(rows) => {
                row_keys(rows, MAX_ROWS, |row| row.instrument.to_string())?;
                for row in rows {
                    reference(&row.source_ref)?;
                    amount(&row.value)?;
                    consistent(row.known_at.realized_key(binding, row.acquired_at.as_ref()))?;
                }
            }
            Self::CashReturn(row) => consistent(row.validate(binding))?,
            Self::Industry(industry) => {
                references([&industry.taxonomy, &industry.version, &industry.level])?;
                row_keys(&industry.classifications, MAX_ROWS, |row| {
                    row.instrument.to_string()
                })?;
                for row in &industry.classifications {
                    references([&row.industry, &row.source_ref])?;
                    consistent(row.timing.keys(binding))?;
                }
            }
            Self::Benchmark(benchmark) => benchmark.validate(binding)?,
            Self::Strategy(rows) => {
                row_keys(rows, MAX_ROWS, |row| row.cluster.as_str())?;
                for row in rows {
                    references([
                        &row.cluster,
                        &row.revision,
                        &row.strategy_id,
                        &row.source_ref,
                    ])?;
                }
            }
            Self::FactorModel(model) => {
                references([&model.model_id, &model.version])?;
                if model.factors.is_empty() {
                    return Err(SourceIssue::Invalid);
                }
                row_keys(&model.factors, MAX_FACTORS, |row| row.factor_id.as_str())?;
                for row in &model.factors {
                    references([&row.factor_id, &row.exposure_unit])?;
                }
                consistent(model.timing.keys(binding))?;
            }
            Self::FactorExposures(delivery) => {
                references([&delivery.model_id, &delivery.model_version])?;
                row_keys(&delivery.rows, MAX_ROWS, |row| {
                    (row.instrument.to_string(), row.factor_id.as_str())
                })?;
                for row in &delivery.rows {
                    delivery.require_model(&row.model_id, &row.model_version)?;
                    references([&row.factor_id, &row.exposure_unit, &row.source_ref])?;
                    amount(&row.value)?;
                    consistent(row.timing.keys(binding))?;
                }
            }
            Self::FactorReturns(delivery) => {
                references([&delivery.model_id, &delivery.model_version])?;
                row_keys(&delivery.rows, MAX_FACTORS, |row| row.factor_id.as_str())?;
                for row in &delivery.rows {
                    delivery.require_model(&row.model_id, &row.model_version)?;
                    references([&row.factor_id, &row.exposure_unit, &row.source_ref])?;
                    amount(&row.value)?;
                    consistent(row.known_at.realized_key(binding, row.acquired_at.as_ref()))?;
                }
            }
        }
        Ok(())
    }

    fn sort_rows(&mut self) {
        match self {
            Self::AssetReturns(rows) => rows.sort_by_cached_key(|row| row.instrument.to_string()),
            Self::CashReturn(_) => (),
            Self::Industry(industry) => industry
                .classifications
                .sort_by_cached_key(|row| row.instrument.to_string()),
            Self::Benchmark(benchmark) => {
                benchmark
                    .positions
                    .sort_by_cached_key(|row| row.instrument.to_string());
                benchmark.reference_returns.sort_by(|left, right| {
                    left.group
                        .cmp(&right.group)
                        .then_with(|| digest(&left.record()).cmp(&digest(&right.record())))
                });
            }
            Self::Strategy(rows) => rows.sort_by(|left, right| left.cluster.cmp(&right.cluster)),
            Self::FactorModel(model) => model
                .factors
                .sort_by(|left, right| left.factor_id.cmp(&right.factor_id)),
            Self::FactorExposures(delivery) => delivery
                .rows
                .sort_by_cached_key(|row| (row.instrument.to_string(), row.factor_id.clone())),
            Self::FactorReturns(delivery) => {
                delivery
                    .rows
                    .sort_by(|left, right| left.factor_id.cmp(&right.factor_id));
            }
        }
    }
}

impl CashReturnFact {
    fn record(&self) -> Value {
        json!([
            self.source_ref,
            self.value.to_string(),
            self.known_at.record(),
            self.acquired_at.as_ref().map(SourceMoment::record)
        ])
    }

    pub(crate) fn validate(&self, binding: &SourceBinding) -> Result<(), SourceIssue> {
        reference(&self.source_ref)?;
        amount(&self.value)?;
        self.known_at
            .realized_key(binding, self.acquired_at.as_ref())?;
        Ok(())
    }
}

impl IndustryReferenceFact {
    fn record(&self) -> Value {
        json!([
            self.taxonomy,
            self.version,
            self.level,
            group_record(&self.group),
            self.source_ref,
            self.value.to_string(),
            self.known_at.record(),
            self.acquired_at.as_ref().map(SourceMoment::record)
        ])
    }
}

impl BenchmarkSnapshot {
    fn validate(&self, binding: &SourceBinding) -> Result<(), SourceIssue> {
        references([&self.benchmark_id, &self.version])?;
        row_keys(&self.positions, MAX_ROWS, |row| row.instrument.to_string())?;
        if self.reference_returns.len() > MAX_ROWS {
            return Err(SourceIssue::Invalid);
        }
        amount(&self.total_value)?;
        consistent(self.timing.keys(binding))?;
        if let Some(coverage) = &self.coverage_ref {
            reference(coverage)?;
        }
        for row in &self.positions {
            amount(&row.value)?;
        }
        if let Some(value) = &self.cash_value {
            amount(value)?;
        }
        if let Some(row) = &self.cash_return {
            bound_realized_encoding(
                [&row.source_ref],
                &row.value,
                &row.known_at,
                row.acquired_at.as_ref(),
            )?;
        }
        for row in &self.reference_returns {
            bound_realized_encoding(
                [&row.taxonomy, &row.version, &row.level, &row.source_ref],
                &row.value,
                &row.known_at,
                row.acquired_at.as_ref(),
            )?;
            if let IndustryGroup::Industry(group) = &row.group {
                bound_text_encoding(group)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn validate_industry_reference(
    row: &IndustryReferenceFact,
    binding: &SourceBinding,
) -> Result<(), SourceIssue> {
    references([&row.taxonomy, &row.version, &row.level, &row.source_ref])?;
    if let IndustryGroup::Industry(group) = &row.group {
        reference(group)?;
    }
    amount(&row.value)?;
    row.known_at
        .realized_key(binding, row.acquired_at.as_ref())?;
    Ok(())
}

fn consistent<T>(validation: Result<T, SourceIssue>) -> Result<(), SourceIssue> {
    match validation {
        Err(issue) if !issue.is_omission() => Err(issue),
        _ => Ok(()),
    }
}

// Bound the optional content hashed by the snapshot independently of whether
// its cash or industry evidence is semantically eligible in a report.
fn bound_realized_encoding<'a>(
    text: impl IntoIterator<Item = &'a String>,
    amount: &OnlyDecimal,
    publication: &SourceMoment,
    acquisition: Option<&SourceMoment>,
) -> Result<(), SourceIssue> {
    const MAX_ENCODING_DIGITS: i64 = 256;
    if amount.fractional_precision() > MAX_ENCODING_DIGITS
        || amount
            .to_bounded_plain_string(MAX_ENCODING_DIGITS as u64, MAX_ENCODING_DIGITS)
            .is_none()
    {
        return Err(SourceIssue::Invalid);
    }
    for value in text {
        bound_text_encoding(value)?;
    }
    for moment in [Some(publication), acquisition].into_iter().flatten() {
        for phase in [&moment.opening, &moment.closing, &moment.cutoff]
            .into_iter()
            .flatten()
        {
            bound_text_encoding(&phase.boundary)?;
            bound_text_encoding(&phase.source_ref)?;
        }
    }
    Ok(())
}

fn bound_text_encoding(text: &str) -> Result<(), SourceIssue> {
    if text.len() > MAX_REFERENCE_BYTES {
        return Err(SourceIssue::Invalid);
    }
    Ok(())
}

fn group_record(group: &IndustryGroup) -> Value {
    match group {
        IndustryGroup::Industry(industry) => json!(["industry", industry]),
        IndustryGroup::Cash => json!(["cash"]),
    }
}

fn references<'a>(values: impl IntoIterator<Item = &'a String>) -> Result<(), SourceIssue> {
    values.into_iter().try_for_each(|value| reference(value))
}

pub(crate) fn amount(value: &OnlyDecimal) -> Result<(), SourceIssue> {
    let plain = value
        .to_bounded_plain_string(92, 64)
        .ok_or(SourceIssue::Invalid)?;
    let absolute = plain.strip_prefix('-').unwrap_or(&plain);
    let integer = absolute
        .split_once('.')
        .map_or(absolute, |(integer, _)| integer);
    if integer.len() > 28 {
        return Err(SourceIssue::Invalid);
    }
    Ok(())
}

fn row_keys<'a, T: 'a, K: Ord>(
    rows: &'a [T],
    limit: usize,
    key: impl FnMut(&'a T) -> K,
) -> Result<(), SourceIssue> {
    if rows.len() > limit {
        return Err(SourceIssue::Invalid);
    }
    let mut unique = BTreeSet::new();
    if rows.iter().map(key).any(|key| !unique.insert(key)) {
        return Err(SourceIssue::Invalid);
    }
    Ok(())
}

fn row_digests<T>(rows: &[T], encode: impl Fn(&T) -> Value) -> Vec<String> {
    let mut hashes: Vec<_> = rows.iter().map(|row| digest(&encode(row))).collect();
    hashes.sort_unstable();
    hashes
}

#[cfg(test)]
#[path = "tests/sources.rs"]
mod tests;
