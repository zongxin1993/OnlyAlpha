use super::*;
use onlyalpha_analytics::{
    AttributionAssetReturn, AttributionCashReturn, AttributionCoverage, AttributionExposureTiming,
    AttributionFactorExposure, AttributionHoldings, AttributionPortfolioEvidence,
    AttributionPortfolioScope, AttributionPosition, IndustryBenchmarkReturn,
    IndustryClassification, IndustryClassificationVisibility,
};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, numeric::OnlyDecimal};
use std::collections::BTreeSet;

pub(super) struct EvidenceReader<'a> {
    pub reader: &'a dyn AttributionSourceReader,
    pub context: &'a SourceContext,
    pub records: BTreeMap<SourceKind, AttributionSourceEvidence>,
}

impl EvidenceReader<'_> {
    pub fn load<T>(
        &mut self,
        kind: SourceKind,
        pin: Option<&SourcePin>,
        project: impl FnOnce(SourceSnapshot) -> Result<T, SourceIssue>,
    ) -> Result<Result<T, SourceIssue>, BacktestAttributionError> {
        self.load_projected(kind, pin, |snapshot| {
            project(snapshot).map(Projection::complete)
        })
    }

    pub fn load_projected<T>(
        &mut self,
        kind: SourceKind,
        pin: Option<&SourcePin>,
        project: impl FnOnce(SourceSnapshot) -> Result<Projection<T>, SourceIssue>,
    ) -> Result<Result<T, SourceIssue>, BacktestAttributionError> {
        let result = read_source(self.reader, pin, kind, self.context).and_then(project);
        self.record_projection(kind, pin, result)
    }

    pub(super) fn record_projection<T>(
        &mut self,
        kind: SourceKind,
        pin: Option<&SourcePin>,
        result: Result<Projection<T>, SourceIssue>,
    ) -> Result<Result<T, SourceIssue>, BacktestAttributionError> {
        match result {
            Ok(Projection {
                value,
                rows,
                any_included,
            }) => {
                let selection = pin.expect("verified selection").clone();
                let record = if !any_included {
                    AttributionSourceEvidence::Omitted { selection, rows }
                } else if rows.is_empty() {
                    AttributionSourceEvidence::Consumed(selection)
                } else {
                    AttributionSourceEvidence::ConsumedWithOmissions { selection, rows }
                };
                self.records.insert(kind, record);
                Ok(Ok(value))
            }
            Err(SourceIssue::ContextMismatch) => {
                Err(BacktestAttributionError::SourceContextMismatch(kind))
            }
            Err(reason) => {
                self.records.insert(
                    kind,
                    AttributionSourceEvidence::Issue {
                        selection: pin.cloned(),
                        reason,
                    },
                );
                Ok(Err(reason))
            }
        }
    }
}

pub(super) struct Projection<T> {
    value: T,
    rows: Vec<AttributionSourceRowOmission>,
    any_included: bool,
}

impl<T> Projection<T> {
    fn complete(value: T) -> Self {
        Self {
            value,
            rows: Vec::new(),
            any_included: true,
        }
    }
}

fn select_row<T>(
    status: Result<Option<T>, SourceIssue>,
    binding: &SourceBinding,
    source_ref: &str,
    omissions: &mut Vec<AttributionSourceRowOmission>,
) -> Result<Option<T>, SourceIssue> {
    let reason = match status {
        Ok(Some(value)) => return Ok(Some(value)),
        Ok(None) => SourceIssue::Missing,
        Err(reason) if reason.is_omission() => reason,
        Err(error) => return Err(error),
    };
    omissions.push(AttributionSourceRowOmission {
        source_ref: binding.evidence_ref(source_ref),
        reason,
    });
    Ok(None)
}

pub(super) fn asset_returns(
    snapshot: SourceSnapshot,
    relevant_instruments: &BTreeSet<String>,
) -> Result<Projection<Vec<AttributionAssetReturn>>, SourceIssue> {
    let SourceFacts::AssetReturns(rows) = snapshot.facts else {
        return Err(SourceIssue::Invalid);
    };
    let binding = &snapshot.binding;
    let mut result = Vec::with_capacity(rows.len());
    let mut omissions = Vec::new();
    for row in rows {
        if !relevant(relevant_instruments, &row.instrument) {
            continue;
        }
        if !valid_total_return(&row.value)
            || row.basis != AssetReturnBasis::TotalReturnExcludingAccountFees
        {
            return Err(SourceIssue::Invalid);
        }
        if select_row(
            row.known_at.realized_key(binding, row.acquired_at.as_ref()),
            binding,
            &row.source_ref,
            &mut omissions,
        )?
        .is_some()
        {
            result.push(AttributionAssetReturn {
                instrument: row.instrument,
                period: binding.context.period.clone(),
                source_ref: binding.evidence_ref(&row.source_ref),
                value: row.value,
            });
        }
    }
    Ok(Projection {
        any_included: !result.is_empty(),
        value: result,
        rows: omissions,
    })
}

pub(super) fn account_cash_return(
    snapshot: SourceSnapshot,
) -> Result<AttributionCashReturn, SourceIssue> {
    let SourceFacts::CashReturn(row) = snapshot.facts else {
        return Err(SourceIssue::Invalid);
    };
    cash_return(&snapshot.binding, &snapshot.binding.context.portfolio, *row)
}

fn cash_return(
    binding: &SourceBinding,
    scope: &AttributionPortfolioScope,
    row: CashReturnFact,
) -> Result<AttributionCashReturn, SourceIssue> {
    row.validate(binding)?;
    if !valid_total_return(&row.value) {
        return Err(SourceIssue::Invalid);
    }
    Ok(AttributionCashReturn {
        evidence: AttributionPortfolioEvidence {
            scope: scope.clone(),
            period: binding.context.period.clone(),
            source_ref: binding.evidence_ref(&row.source_ref),
        },
        value: row.value,
    })
}

pub(super) struct IndustryData {
    pub taxonomy: String,
    pub version: String,
    pub level: String,
    pub classifications: Vec<IndustryClassification>,
}

pub(super) fn industry(
    snapshot: SourceSnapshot,
    relevant_instruments: &BTreeSet<String>,
) -> Result<Projection<IndustryData>, SourceIssue> {
    let SourceFacts::Industry(data) = snapshot.facts else {
        return Err(SourceIssue::Invalid);
    };
    let binding = &snapshot.binding;
    let mut classifications = Vec::with_capacity(data.classifications.len());
    let mut omissions = Vec::new();
    for row in data.classifications {
        if !relevant(relevant_instruments, &row.instrument) {
            continue;
        }
        let Some((effective_at, known_at)) = select_row(
            row.timing.keys(binding),
            binding,
            &row.source_ref,
            &mut omissions,
        )?
        else {
            continue;
        };
        classifications.push(IndustryClassification {
            instrument: row.instrument,
            taxonomy: data.taxonomy.clone(),
            version: data.version.clone(),
            industry: row.industry,
            source_ref: binding.evidence_ref(&row.source_ref),
            visibility: Some(IndustryClassificationVisibility {
                start: binding.context.period.start.clone(),
                effective_at,
                known_at,
            }),
        });
    }
    Ok(Projection {
        any_included: !classifications.is_empty(),
        rows: omissions,
        value: IndustryData {
            taxonomy: data.taxonomy,
            version: data.version,
            level: data.level,
            classifications,
        },
    })
}

pub(super) struct BenchmarkData {
    binding: SourceBinding,
    scope: AttributionPortfolioScope,
    total_value: OnlyDecimal,
    pub positions: Vec<AttributionPosition>,
    cash_value: Option<OnlyDecimal>,
    cash_return: Result<Option<AttributionCashReturn>, SourceIssue>,
    coverage: AttributionCoverage,
    references: Vec<IndustryReferenceFact>,
}

#[derive(Default)]
pub(super) struct IndustryReferences {
    pub rows: Vec<IndustryBenchmarkReturn>,
    pub issues: BTreeMap<IndustryGroup, SourceIssue>,
}

impl BenchmarkData {
    pub fn holdings(&self) -> AttributionHoldings<'_> {
        AttributionHoldings {
            scope: self.scope.clone(),
            start: self.binding.context.period.start.clone(),
            total_value: self.total_value.clone(),
            coverage: self.coverage,
            positions: &self.positions,
            cash_value: self.cash_value.clone(),
            cash_return: self.cash_return.as_ref().ok().and_then(Clone::clone),
        }
    }

    pub fn cash_issue(&self) -> Option<SourceIssue> {
        self.cash_return.as_ref().err().copied()
    }

    pub fn reference_returns(
        &self,
        industry: &IndustryData,
        portfolio: &AttributionHoldings<'_>,
    ) -> IndustryReferences {
        let classifications: BTreeMap<_, _> = industry
            .classifications
            .iter()
            .map(|row| (row.instrument.to_string(), row.industry.as_str()))
            .collect();
        let (portfolio_groups, portfolio_complete) = groups(
            portfolio.positions,
            portfolio.cash_value.as_ref(),
            &classifications,
        );
        let (benchmark_groups, benchmark_complete) =
            groups(&self.positions, self.cash_value.as_ref(), &classifications);
        let benchmark_complete =
            benchmark_complete && self.coverage == AttributionCoverage::Verified;

        let mut result = IndustryReferences::default();
        let mut seen = BTreeSet::new();
        for row in &self.references {
            if !seen.insert(&row.group) {
                result
                    .issues
                    .insert(row.group.clone(), SourceIssue::Invalid);
            }
        }
        for row in &self.references {
            if result.issues.contains_key(&row.group) {
                continue;
            }
            let reference = self.reference_row(industry, row).and_then(|reference| {
                if (portfolio_complete && !portfolio_groups.contains(&row.group))
                    || benchmark_groups.contains(&row.group)
                {
                    return Err(SourceIssue::Mismatch);
                }
                if !portfolio_groups.contains(&row.group) || !benchmark_complete {
                    return Err(SourceIssue::Missing);
                }
                Ok(reference)
            });
            match reference {
                Ok(reference) => result.rows.push(reference),
                Err(reason) => {
                    result.issues.insert(row.group.clone(), reason);
                }
            }
        }
        result
    }

    fn reference_row(
        &self,
        industry: &IndustryData,
        row: &IndustryReferenceFact,
    ) -> Result<IndustryBenchmarkReturn, SourceIssue> {
        crate::sources::validate_industry_reference(row, &self.binding)?;
        if row.taxonomy != industry.taxonomy
            || row.version != industry.version
            || row.level != industry.level
        {
            return Err(SourceIssue::Mismatch);
        }
        if !valid_total_return(&row.value) {
            return Err(SourceIssue::Invalid);
        }
        Ok(IndustryBenchmarkReturn {
            evidence: AttributionPortfolioEvidence {
                scope: self.scope.clone(),
                period: self.binding.context.period.clone(),
                source_ref: self.binding.evidence_ref(&row.source_ref),
            },
            taxonomy: row.taxonomy.clone(),
            version: row.version.clone(),
            group: row.group.clone(),
            value: row.value.clone(),
        })
    }
}

fn groups(
    positions: &[AttributionPosition],
    cash: Option<&OnlyDecimal>,
    classifications: &BTreeMap<String, &str>,
) -> (BTreeSet<IndustryGroup>, bool) {
    let mut groups = BTreeSet::new();
    let mut complete = cash.is_some();
    for row in positions {
        match classifications.get(&row.instrument.to_string()) {
            Some(industry) => {
                groups.insert(IndustryGroup::Industry((*industry).to_owned()));
            }
            None => complete = false,
        }
    }
    if cash.is_some_and(|value| !value.is_zero()) {
        groups.insert(IndustryGroup::Cash);
    }
    (groups, complete)
}

pub(super) fn benchmark(snapshot: SourceSnapshot) -> Result<BenchmarkData, SourceIssue> {
    let SourceFacts::Benchmark(data) = snapshot.facts else {
        return Err(SourceIssue::Invalid);
    };
    let binding = snapshot.binding;
    if data.timing.keys(&binding)?.is_none() {
        return Err(SourceIssue::Missing);
    }
    let scope = AttributionPortfolioScope {
        portfolio_id: data.benchmark_id,
        source_ref: binding.evidence_ref(&data.version),
    };
    let cash_return = data
        .cash_return
        .map(|row| cash_return(&binding, &scope, row))
        .transpose();
    let coverage = match data.coverage_ref {
        Some(_) => AttributionCoverage::Verified,
        None => AttributionCoverage::Unverified,
    };
    Ok(BenchmarkData {
        binding,
        scope,
        total_value: data.total_value,
        positions: data.positions,
        cash_value: data.cash_value,
        cash_return,
        coverage,
        references: data.reference_returns,
    })
}

pub(super) struct ModelData {
    pub model: AttributionFactorModel,
    pub factors: Vec<AttributionFactorDefinition>,
    pub opening: Result<(), SourceIssue>,
    source_id: String,
}

impl ModelData {
    pub fn exposures(
        &self,
        snapshot: SourceSnapshot,
        relevant_instruments: &BTreeSet<String>,
    ) -> Result<Projection<Vec<AttributionFactorExposure>>, SourceIssue> {
        self.validate_factor_relationships(&snapshot)?;
        let SourceFacts::FactorExposures(delivery) = snapshot.facts else {
            return Err(SourceIssue::Invalid);
        };
        let binding = &snapshot.binding;
        let mut exposures = Vec::with_capacity(delivery.rows.len());
        let mut omissions = Vec::new();
        for row in delivery.rows {
            if !relevant(relevant_instruments, &row.instrument) {
                continue;
            }
            let Some((effective_at, known_at)) = select_row(
                row.timing.keys(binding),
                binding,
                &row.source_ref,
                &mut omissions,
            )?
            else {
                continue;
            };
            exposures.push(AttributionFactorExposure {
                model: self.model.clone(),
                instrument: row.instrument,
                factor_id: row.factor_id,
                exposure_unit: row.exposure_unit,
                source_ref: binding.evidence_ref(&row.source_ref),
                timing: Some(AttributionExposureTiming {
                    start: binding.context.period.start.clone(),
                    effective_at,
                    known_at,
                }),
                value: row.value,
            });
        }
        Ok(Projection {
            any_included: !exposures.is_empty(),
            rows: omissions,
            value: exposures,
        })
    }

    pub fn returns(
        &self,
        snapshot: SourceSnapshot,
    ) -> Result<Projection<Vec<AttributionFactorReturn>>, SourceIssue> {
        self.validate_factor_relationships(&snapshot)?;
        let SourceFacts::FactorReturns(delivery) = snapshot.facts else {
            return Err(SourceIssue::Invalid);
        };
        let binding = &snapshot.binding;
        let mut returns = Vec::with_capacity(delivery.rows.len());
        let mut omissions = Vec::new();
        for row in delivery.rows {
            if let Some(known_at) = select_row(
                row.known_at.realized_key(binding, row.acquired_at.as_ref()),
                binding,
                &row.source_ref,
                &mut omissions,
            )? {
                returns.push(AttributionFactorReturn {
                    model: self.model.clone(),
                    factor_id: row.factor_id,
                    exposure_unit: row.exposure_unit,
                    source_ref: binding.evidence_ref(&row.source_ref),
                    period: binding.context.period.clone(),
                    known_at,
                    unit: row.unit,
                    value: row.value,
                });
            }
        }
        Ok(Projection {
            any_included: !returns.is_empty(),
            rows: omissions,
            value: returns,
        })
    }

    pub(super) fn validate_factor_relationships(
        &self,
        snapshot: &SourceSnapshot,
    ) -> Result<(), SourceIssue> {
        if snapshot.binding.source_id != self.source_id {
            return Err(SourceIssue::Mismatch);
        }
        let units: BTreeMap<_, _> = self
            .factors
            .iter()
            .map(|row| (row.factor_id.as_str(), row.exposure_unit.as_str()))
            .collect();
        let check_unit = |factor_id: &str, unit: &str| {
            if units.get(factor_id).copied() != Some(unit) {
                return Err(SourceIssue::Mismatch);
            }
            Ok(())
        };
        match &snapshot.facts {
            SourceFacts::FactorExposures(delivery) => {
                delivery.require_model(&self.model.model_id, &self.model.version)?;
                delivery
                    .rows
                    .iter()
                    .try_for_each(|row| check_unit(&row.factor_id, &row.exposure_unit))
            }
            SourceFacts::FactorReturns(delivery) => {
                delivery.require_model(&self.model.model_id, &self.model.version)?;
                delivery
                    .rows
                    .iter()
                    .try_for_each(|row| check_unit(&row.factor_id, &row.exposure_unit))
            }
            _ => Err(SourceIssue::Invalid),
        }
    }
}

pub(super) fn unavailable_factor_rows<T>(
    snapshot: SourceSnapshot,
    relevant_instruments: &BTreeSet<String>,
) -> Result<Projection<Vec<T>>, SourceIssue> {
    let binding = &snapshot.binding;
    let omission = |source_ref: &str, reason| AttributionSourceRowOmission {
        source_ref: binding.evidence_ref(source_ref),
        reason,
    };
    let rows: Vec<_> = match snapshot.facts {
        SourceFacts::FactorExposures(delivery) => delivery
            .rows
            .into_iter()
            .filter(|row| relevant(relevant_instruments, &row.instrument))
            .filter(|row| row.timing.keys(binding) == Err(SourceIssue::InapplicableAtOpening))
            .map(|row| omission(&row.source_ref, SourceIssue::InapplicableAtOpening))
            .collect(),
        SourceFacts::FactorReturns(delivery) => delivery
            .rows
            .into_iter()
            .filter(|row| {
                row.known_at.realized_key(binding, row.acquired_at.as_ref())
                    == Err(SourceIssue::OutsideCutoff)
            })
            .map(|row| omission(&row.source_ref, SourceIssue::OutsideCutoff))
            .collect(),
        _ => return Err(SourceIssue::Invalid),
    };
    if rows.is_empty() {
        return Err(SourceIssue::Missing);
    }
    Ok(Projection {
        value: Vec::new(),
        rows,
        any_included: false,
    })
}

pub(super) fn factor_deliveries_incompatible(
    exposures: &SourceSnapshot,
    returns: &SourceSnapshot,
) -> bool {
    let (
        SourceFacts::FactorExposures(exposure_delivery),
        SourceFacts::FactorReturns(return_delivery),
    ) = (&exposures.facts, &returns.facts)
    else {
        return false;
    };
    if exposures.binding.source_id != returns.binding.source_id
        || exposure_delivery.model_id != return_delivery.model_id
        || exposure_delivery.model_version != return_delivery.model_version
    {
        return true;
    }
    let return_units: BTreeMap<_, _> = return_delivery
        .rows
        .iter()
        .map(|row| (row.factor_id.as_str(), row.exposure_unit.as_str()))
        .collect();
    exposure_delivery.rows.iter().any(|row| {
        return_units
            .get(row.factor_id.as_str())
            .is_some_and(|&unit| unit != row.exposure_unit)
    })
}

pub(super) fn model(snapshot: SourceSnapshot) -> Result<ModelData, SourceIssue> {
    let SourceFacts::FactorModel(data) = snapshot.facts else {
        return Err(SourceIssue::Invalid);
    };
    let binding = snapshot.binding;
    if data.currency != binding.context.period.currency {
        return Err(SourceIssue::Mismatch);
    }
    let opening = data
        .timing
        .keys(&binding)
        .and_then(|keys| keys.map(|_| ()).ok_or(SourceIssue::Missing));
    if let Err(issue) = opening
        && issue != SourceIssue::Missing
        && !issue.is_omission()
    {
        return Err(issue);
    }
    Ok(ModelData {
        model: AttributionFactorModel {
            source_ref: binding.evidence_ref(&data.model_id),
            model_id: data.model_id,
            version: data.version,
            currency: data.currency,
        },
        factors: data.factors,
        opening,
        source_id: binding.source_id,
    })
}

pub(super) fn instruments(positions: &[AttributionPosition]) -> BTreeSet<String> {
    positions
        .iter()
        .map(|row| row.instrument.to_string())
        .collect()
}

pub(super) fn relevant(ids: &BTreeSet<String>, instrument: &OnlyInstrumentId) -> bool {
    ids.contains(&instrument.to_string())
}

fn valid_total_return(value: &OnlyDecimal) -> bool {
    value >= &"-1".parse::<OnlyDecimal>().expect("bounded decimal")
}
