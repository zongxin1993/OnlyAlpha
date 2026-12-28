use super::{
    AttributionCoverage, AttributionCut, AttributionFlowEvidence, AttributionFlowKind,
    AttributionPortfolioEvidence, publish_ratio,
};
use crate::{
    AnalyticsError, Metric, UnavailableReason,
    numeric::{MAX_OBSERVATIONS, bounded_amount, output},
    position_cycle::validate_reference,
};
use bigdecimal::{BigDecimal, Zero};
use onlyalpha_domain::{identifiers::OnlyClusterId, numeric::OnlyDecimal};
use std::collections::{BTreeMap, BTreeSet};

pub const STRATEGY_ATTRIBUTION_CALCULATION_VERSION: &str = "ANALYTICS_STRATEGY_ATTRIBUTION@1";

/// The frozen strategy revision and ledger identified for a cluster in the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyClusterBinding {
    pub cluster_id: OnlyClusterId,
    pub strategy_id: String,
    pub strategy_revision: String,
    pub ledger_source_ref: String,
}

/// An attribution roster verified by the caller against the original run.
/// Its portfolio ID denotes the account and its scope source denotes the run.
pub struct StrategyAttributionRoster<'a> {
    pub evidence: AttributionPortfolioEvidence,
    pub coverage: AttributionCoverage,
    pub clusters: &'a [StrategyClusterBinding],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyEquityPoint {
    pub evidence: AttributionPortfolioEvidence,
    pub cut: AttributionCut,
    pub equity: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyClusterEquityPoint {
    /// The binding carried by this particular ledger observation.
    pub binding: StrategyClusterBinding,
    pub point: StrategyEquityPoint,
}

pub struct StrategyClusterEquity {
    pub cluster_id: OnlyClusterId,
    pub start: Option<StrategyClusterEquityPoint>,
    pub end: Option<StrategyClusterEquityPoint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrategyReconciliationStatus {
    Matched,
    Mismatched,
}

/// The caller verifies the official Execution result and supplies its original
/// binding, including each cluster's frozen strategy revision and ledger source
/// at the exact economic cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyReconciliationProof<'a> {
    pub evidence: AttributionPortfolioEvidence,
    pub cut: AttributionCut,
    pub clusters: &'a [StrategyClusterBinding],
    pub status: StrategyReconciliationStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrategyReconciliationRequirement<'a> {
    Analytical,
    Formal(Option<Box<StrategyReconciliationProof<'a>>>),
}

pub struct StrategyAttributionRequest<'a> {
    pub roster: StrategyAttributionRoster<'a>,
    pub account_start: Option<&'a StrategyEquityPoint>,
    pub account_end: Option<&'a StrategyEquityPoint>,
    pub cluster_equities: &'a [StrategyClusterEquity],
    /// To establish no flows, supply evidence covering external account flows
    /// and all strategy capital movements in (start, end]. External-only
    /// evidence can establish that a flow occurred.
    pub flows: Option<&'a AttributionFlowEvidence<'a>>,
    pub start_reconciliation: StrategyReconciliationRequirement<'a>,
    pub end_reconciliation: StrategyReconciliationRequirement<'a>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyClusterContribution {
    pub binding: StrategyClusterBinding,
    pub opening_equity: Option<StrategyEquityPoint>,
    pub closing_equity: Option<StrategyEquityPoint>,
    pub contribution: Metric<OnlyDecimal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyRevisionContribution {
    pub strategy_id: String,
    pub strategy_revision: String,
    pub contribution: Metric<OnlyDecimal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyAttributionReport {
    pub calculation_version: &'static str,
    pub evidence: AttributionPortfolioEvidence,
    pub coverage: AttributionCoverage,
    pub flow_evidence: Option<AttributionPortfolioEvidence>,
    pub flow_kind: Option<AttributionFlowKind>,
    pub account_start: Option<StrategyEquityPoint>,
    pub account_end: Option<StrategyEquityPoint>,
    pub start_reconciliation_required: bool,
    pub end_reconciliation_required: bool,
    pub start_reconciliation_proof: Option<AttributionPortfolioEvidence>,
    pub end_reconciliation_proof: Option<AttributionPortfolioEvidence>,
    pub account_return: Metric<OnlyDecimal>,
    pub opening_unattributed_equity: Metric<OnlyDecimal>,
    pub closing_unattributed_equity: Metric<OnlyDecimal>,
    pub clusters: Vec<StrategyClusterContribution>,
    pub strategies: Vec<StrategyRevisionContribution>,
    pub unattributed_contribution: Metric<OnlyDecimal>,
}

/// Attribute an account's single-period return to its verified strategy ledgers.
/// Each contribution uses the same opening account equity. The caller verifies
/// original account, ledger, reconciliation and capital movement evidence.
pub fn analyze_strategy_attribution(
    request: &StrategyAttributionRequest<'_>,
) -> Result<StrategyAttributionReport, AnalyticsError> {
    if request.roster.clusters.len() > MAX_OBSERVATIONS
        || request.cluster_equities.len() > request.roster.clusters.len()
    {
        return Err(AnalyticsError::InvalidInput(
            "too many strategy attribution rows",
        ));
    }
    if let Some(flows) = request.flows {
        flows.validate_size()?;
    }
    for requirement in [&request.start_reconciliation, &request.end_reconciliation] {
        if let StrategyReconciliationRequirement::Formal(Some(proof)) = requirement
            && proof.clusters.len() > MAX_OBSERVATIONS
        {
            return Err(AnalyticsError::InvalidInput(
                "too many strategy reconciliation clusters",
            ));
        }
    }
    let evidence = &request.roster.evidence;
    let period = &evidence.period;
    period.validate()?;
    evidence.scope.validate()?;
    evidence.validate_for(&evidence.scope, period)?;
    let start = validate_account_point(request.account_start, evidence, &period.start, true)?;
    let end = validate_account_point(request.account_end, evidence, &period.end, false)?;
    let flows = request
        .flows
        .map(|flows| flows.has_flows(&evidence.scope, period))
        .transpose()?;
    let flow_kind = request.flows.map(|flows| flows.kind);

    let bindings = validate_roster(request.roster.clusters)?;
    let mut equities = BTreeMap::new();
    let mut opening = EquitySum::default();
    let mut closing = EquitySum::default();
    for row in request.cluster_equities {
        let binding = bindings
            .get(&row.cluster_id)
            .ok_or(AnalyticsError::InvalidInput(
                "strategy equity belongs to a cluster outside the roster",
            ))?;
        let start = validate_cluster_point(row.start.as_ref(), binding, evidence, &period.start)?;
        let end = validate_cluster_point(row.end.as_ref(), binding, evidence, &period.end)?;
        opening.add(start.as_ref());
        closing.add(end.as_ref());
        let change = start.zip(end).map(|(start, end)| end - start);
        if equities.insert(&row.cluster_id, (row, change)).is_some() {
            return Err(AnalyticsError::InvalidInput(
                "duplicate strategy equity row",
            ));
        }
    }

    let start_status = validate_reconciliation(
        &request.start_reconciliation,
        evidence,
        &period.start,
        &bindings,
    )?;
    let end_status = validate_reconciliation(
        &request.end_reconciliation,
        evidence,
        &period.end,
        &bindings,
    )?;
    let opening_gap = unattributed_equity(start.as_ref(), opening, &request.roster, start_status)?;
    let closing_gap = unattributed_equity(end.as_ref(), closing, &request.roster, end_status)?;
    let flow_status = match (flows, flow_kind) {
        (Some(false), Some(AttributionFlowKind::AccountAndStrategyCapital)) => Ok(()),
        (Some(true), _) => Err(UnavailableReason::AttributionCapitalFlow),
        _ => Err(UnavailableReason::MissingAttributionFlowEvidence),
    };
    let return_inputs = flow_status.and_then(|()| {
        start
            .as_ref()
            .zip(end.as_ref())
            .ok_or(UnavailableReason::MissingAttributionEquity)
    });
    let bridge = return_inputs.and_then(|(basis, _)| {
        Ok((
            basis,
            opening_gap.as_ref().map_err(|&reason| reason)?,
            closing_gap.as_ref().map_err(|&reason| reason)?,
        ))
    });
    let account_return = match return_inputs {
        Ok((start, end)) => publish_ratio(&(end - start), start)?,
        Err(reason) => Metric::Unavailable(reason),
    };
    let unattributed_contribution = match bridge {
        Ok((basis, opening, closing)) => publish_ratio(&(closing - opening), basis)?,
        Err(reason) => Metric::Unavailable(reason),
    };

    let mut clusters = Vec::with_capacity(bindings.len());
    let mut strategies = BTreeMap::new();
    for binding in bindings.values() {
        let equity = equities.get(&binding.cluster_id);
        let aggregate_change = strategies
            .entry((
                binding.strategy_id.as_str(),
                binding.strategy_revision.as_str(),
            ))
            .or_insert_with(BigDecimal::zero);
        let contribution = match bridge {
            Ok((basis, _, _)) => {
                let change = equity.and_then(|(_, change)| change.as_ref()).ok_or(
                    AnalyticsError::InvalidInput("incomplete strategy attribution bridge"),
                )?;
                *aggregate_change += change;
                publish_ratio(change, basis)?
            }
            Err(reason) => Metric::Unavailable(reason),
        };
        clusters.push(StrategyClusterContribution {
            binding: (*binding).clone(),
            opening_equity: equity
                .and_then(|(row, _)| row.start.as_ref().map(|input| input.point.clone())),
            closing_equity: equity
                .and_then(|(row, _)| row.end.as_ref().map(|input| input.point.clone())),
            contribution,
        });
    }
    let strategies = strategies
        .into_iter()
        .map(|((id, revision), change)| {
            let contribution = match bridge {
                Ok((basis, _, _)) => publish_ratio(&change, basis)?,
                Err(reason) => Metric::Unavailable(reason),
            };
            Ok(StrategyRevisionContribution {
                strategy_id: id.to_owned(),
                strategy_revision: revision.to_owned(),
                contribution,
            })
        })
        .collect::<Result<_, AnalyticsError>>()?;

    Ok(StrategyAttributionReport {
        calculation_version: STRATEGY_ATTRIBUTION_CALCULATION_VERSION,
        evidence: evidence.clone(),
        coverage: request.roster.coverage,
        flow_evidence: request.flows.map(|flows| flows.evidence.clone()),
        flow_kind,
        account_start: request.account_start.cloned(),
        account_end: request.account_end.cloned(),
        start_reconciliation_required: start_status.is_some(),
        end_reconciliation_required: end_status.is_some(),
        start_reconciliation_proof: start_status.flatten().cloned(),
        end_reconciliation_proof: end_status.flatten().cloned(),
        account_return,
        opening_unattributed_equity: publish_equity_gap(opening_gap)?,
        closing_unattributed_equity: publish_equity_gap(closing_gap)?,
        clusters,
        strategies,
        unattributed_contribution,
    })
}

type ClusterBindings<'a> = BTreeMap<&'a OnlyClusterId, &'a StrategyClusterBinding>;

fn validate_roster(
    clusters: &[StrategyClusterBinding],
) -> Result<ClusterBindings<'_>, AnalyticsError> {
    let mut bindings = BTreeMap::new();
    for binding in clusters {
        validate_reference(binding.cluster_id.value(), "invalid attribution cluster id")?;
        validate_reference(&binding.strategy_id, "invalid attribution strategy id")?;
        validate_reference(
            &binding.strategy_revision,
            "invalid attribution strategy revision",
        )?;
        validate_reference(
            &binding.ledger_source_ref,
            "invalid attribution ledger source",
        )?;
        if bindings.insert(&binding.cluster_id, binding).is_some() {
            return Err(AnalyticsError::InvalidInput(
                "duplicate attribution cluster id",
            ));
        }
    }
    Ok(bindings)
}

fn validate_account_point(
    point: Option<&StrategyEquityPoint>,
    evidence: &AttributionPortfolioEvidence,
    cut: &AttributionCut,
    opening: bool,
) -> Result<Option<BigDecimal>, AnalyticsError> {
    point
        .map(|point| {
            let equity = validate_equity_point(point, evidence, cut)?;
            if opening && equity.is_zero() {
                return Err(AnalyticsError::InvalidInput(
                    "opening account equity must be positive",
                ));
            }
            Ok(equity)
        })
        .transpose()
}

fn validate_cluster_point(
    input: Option<&StrategyClusterEquityPoint>,
    binding: &StrategyClusterBinding,
    evidence: &AttributionPortfolioEvidence,
    cut: &AttributionCut,
) -> Result<Option<BigDecimal>, AnalyticsError> {
    input
        .map(|input| {
            if &input.binding != binding {
                return Err(AnalyticsError::InvalidInput(
                    "strategy ledger binding mismatch",
                ));
            }
            validate_equity_point(&input.point, evidence, cut)
        })
        .transpose()
}

fn validate_equity_point(
    point: &StrategyEquityPoint,
    evidence: &AttributionPortfolioEvidence,
    cut: &AttributionCut,
) -> Result<BigDecimal, AnalyticsError> {
    point
        .evidence
        .validate_for(&evidence.scope, &evidence.period)?;
    if &point.cut != cut {
        return Err(AnalyticsError::InvalidInput("strategy equity cut mismatch"));
    }
    let equity = bounded_amount(
        &point.equity,
        "strategy attribution equity outside input range",
    )?;
    if equity < BigDecimal::zero() {
        return Err(AnalyticsError::InvalidInput(
            "strategy attribution requires nonnegative equity",
        ));
    }
    Ok(equity)
}

// None denotes an analytical cut. A required formal cut can lack a proof.
type Reconciliation<'a> = Option<Option<&'a AttributionPortfolioEvidence>>;

fn validate_reconciliation<'a>(
    requirement: &'a StrategyReconciliationRequirement<'_>,
    evidence: &AttributionPortfolioEvidence,
    cut: &AttributionCut,
    bindings: &ClusterBindings<'_>,
) -> Result<Reconciliation<'a>, AnalyticsError> {
    let proof = match requirement {
        StrategyReconciliationRequirement::Analytical => return Ok(None),
        StrategyReconciliationRequirement::Formal(None) => return Ok(Some(None)),
        StrategyReconciliationRequirement::Formal(Some(proof)) => proof,
    };
    proof
        .evidence
        .validate_for(&evidence.scope, &evidence.period)?;
    if &proof.cut != cut || proof.clusters.len() != bindings.len() {
        return Err(AnalyticsError::InvalidInput(
            "strategy reconciliation cut or roster mismatch",
        ));
    }
    let mut seen = BTreeSet::new();
    for cluster in proof.clusters {
        if bindings.get(&cluster.cluster_id).copied() != Some(cluster)
            || !seen.insert(&cluster.cluster_id)
        {
            return Err(AnalyticsError::InvalidInput(
                "strategy reconciliation roster mismatch",
            ));
        }
    }
    if proof.status == StrategyReconciliationStatus::Mismatched {
        return Err(AnalyticsError::InvalidInput(
            "formal strategy reconciliation mismatched",
        ));
    }
    Ok(Some(Some(&proof.evidence)))
}

#[derive(Default)]
struct EquitySum {
    amount: BigDecimal,
    count: usize,
}

impl EquitySum {
    fn add(&mut self, value: Option<&BigDecimal>) {
        if let Some(value) = value {
            self.amount += value;
            self.count += 1;
        }
    }
}

fn unattributed_equity(
    account: Option<&BigDecimal>,
    ledger: EquitySum,
    roster: &StrategyAttributionRoster<'_>,
    reconciliation: Reconciliation<'_>,
) -> Result<Result<BigDecimal, UnavailableReason>, AnalyticsError> {
    let Some(account) = account else {
        return Ok(Err(UnavailableReason::MissingAttributionEquity));
    };
    if &ledger.amount > account {
        return Err(AnalyticsError::InvalidInput(
            "strategy equity exceeds account equity",
        ));
    }
    if roster.coverage != AttributionCoverage::Verified {
        return Ok(Err(UnavailableReason::MissingAttributionCoverage));
    }
    if ledger.count != roster.clusters.len() {
        return Ok(Err(UnavailableReason::MissingAttributionEquity));
    }
    if reconciliation.is_some() && &ledger.amount != account {
        return Err(AnalyticsError::InvalidInput(
            "formal strategy equity does not match account equity",
        ));
    }
    if reconciliation == Some(None) {
        return Ok(Err(UnavailableReason::MissingAttributionReconciliation));
    }
    Ok(Ok(account - ledger.amount))
}

fn publish_equity_gap(
    gap: Result<BigDecimal, UnavailableReason>,
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    match gap {
        Ok(gap) => Ok(Metric::Value(output(gap)?)),
        Err(reason) => Ok(Metric::Unavailable(reason)),
    }
}

#[cfg(test)]
#[path = "../tests/strategy_attribution.rs"]
mod tests;
