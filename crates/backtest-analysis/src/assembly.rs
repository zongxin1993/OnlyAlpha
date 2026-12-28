use super::{evidence::*, *};
use onlyalpha_analytics::{
    ActualPortfolioReturn, ActualReturnBasis, AttributionCoverage, AttributionFee,
    AttributionFeeEvidence, AttributionFlowEvidence, AttributionFlowKind, AttributionHoldings,
    AttributionHoldingsInput, AttributionPortfolioEvidence, AttributionPortfolioScope,
    AttributionPosition, CycleEventKey, FactorAttributionInput, HoldingsAttributionRequest,
    IndustryAttributionInput, StrategyAttributionRequest, StrategyAttributionRoster,
    StrategyClusterBinding, StrategyClusterEquity, StrategyClusterEquityPoint, StrategyEquityPoint,
    StrategyReconciliationProof, StrategyReconciliationRequirement, StrategyReconciliationStatus,
    analyze_factor_attribution_partial, analyze_holdings_attribution_partial,
    analyze_strategy_attribution,
};
use onlyalpha_domain::identifiers::OnlyClusterId;
use onlyalpha_runtime::trading::backtest::{
    VerifiedBacktestAttribution, VerifiedBacktestAttributionCut,
};
use std::collections::BTreeSet;

/// Assemble one read-only, unpublished attribution report from a verified
/// callback completion and the trusted readers for its frozen external inputs.
pub fn analyze_backtest_attribution(
    run: &VerifiedBacktestAttribution,
    request: &BacktestAttributionRequest,
    reader: &dyn AttributionSourceReader,
) -> Result<BacktestAttributionReport, BacktestAttributionError> {
    let context = source_context(run);
    let start = cut_evidence(run.start(), context.period.start.clone());
    let end = cut_evidence(run.end(), context.period.end.clone());
    let start_owner = run.start().owner();
    let end_owner = run.end().owner();
    let mut positions = Vec::with_capacity(start_owner.positions().len());
    for position in start_owner
        .positions()
        .iter()
        .filter(|position| !position.market_value.is_zero())
    {
        positions.push(AttributionPosition {
            instrument: position.instrument.clone(),
            value: position.market_value.clone(),
        });
    }
    let start_ledger = start_owner.ledger();
    let end_ledger = end_owner.ledger();
    if start_ledger.cluster != end_ledger.cluster || start_ledger.revision != end_ledger.revision {
        return Err(BacktestAttributionError::OwnerCalculation(
            AnalyticsError::InvalidInput(
                "strategy ledger owner changed within the verified window",
            ),
        ));
    }
    let ledgers = [LedgerWindow {
        cluster: &start_ledger.cluster,
        revision: &start_ledger.revision,
        start_checkpoint: &start_ledger.checkpoint,
        end_checkpoint: &end_ledger.checkpoint,
        start_equity: &start_ledger.equity,
        end_equity: &end_ledger.equity,
    }];
    let fees: Vec<_> = run
        .fees()
        .iter()
        .map(|row| {
            let fee = row.owner();
            BacktestAttributionFee {
                source_ref: fee_identity(&fee.transaction, &fee.trade, &fee.fee_instruction),
                event: CycleEventKey {
                    unix_nanos: row.time_nanos(),
                    sequence: row.event_ordinal(),
                },
                execution_prefix: fee.execution_prefix,
                transaction: fee.transaction.clone(),
                trade: fee.trade.clone(),
                fee_instruction: fee.fee_instruction.clone(),
                charges: fee.charges.clone(),
                rebates: fee.rebates.clone(),
            }
        })
        .collect();
    let owners = OwnerWindow {
        start: &start,
        end: &end,
        positions: &positions,
        cash: start_owner.cash(),
        start_equity: start_owner.equity(),
        end_equity: end_owner.equity(),
        fees: &fees,
        account_no_external_flows: run.account_no_external_flows(),
        ledger_no_capital_flows: run.ledger_no_capital_flows(),
        ledgers: &ledgers,
        end_reconciliation_source: run.end_reconciliation_source(),
    };
    let views = assemble(&context, request, reader, &owners)?;
    Ok(BacktestAttributionReport {
        run_fingerprint: context.run,
        execution_fingerprint: run.execution_fingerprint().into(),
        input_pin: run.input_pin().into(),
        calendar_fingerprint: run.calendar_fingerprint().into(),
        period: context.period,
        start,
        end,
        fees,
        cutoff: request.cutoff.clone(),
        sources: views.sources,
        absolute_holdings: views.absolute_holdings,
        relative_holdings: views.relative_holdings,
        strategy: views.strategy,
        absolute_factor: views.absolute_factor,
        relative_factor: views.relative_factor,
    })
}

fn fee_identity(transaction: &str, trade: &str, fee_instruction: &str) -> String {
    let bytes = serde_json::to_vec(&[
        "backtest.attribution.fee.v1",
        transaction,
        trade,
        fee_instruction,
    ])
    .expect("serialize fee identity strings");
    onlyalpha_execution::digest(&bytes)
}

pub(crate) fn source_context(run: &VerifiedBacktestAttribution) -> SourceContext {
    SourceContext {
        run: run.run_fingerprint().into(),
        portfolio: AttributionPortfolioScope {
            portfolio_id: run.account_id().into(),
            source_ref: run.run_fingerprint().into(),
        },
        period: AttributionPeriod {
            start: attribution_cut(run.start()),
            end: attribution_cut(run.end()),
            currency: run.currency().clone(),
        },
    }
}

fn attribution_cut(row: &VerifiedBacktestAttributionCut) -> AttributionCut {
    AttributionCut {
        key: CycleEventKey {
            unix_nanos: row.time_nanos(),
            sequence: row.event_ordinal(),
        },
        identity: row.identity().into(),
    }
}

fn cut_evidence(row: &VerifiedBacktestAttributionCut, cut: AttributionCut) -> BacktestCutEvidence {
    let owner = row.owner();
    BacktestCutEvidence {
        cut,
        market_identity: row.market_identity().into(),
        bar_source: row.bar_source().into(),
        bar_source_sequence: row.bar_source_sequence(),
        execution_prefix: owner.execution_prefix(),
        account_sequence: owner.account_sequence(),
        account_checkpoint: owner.account_checkpoint().into(),
        position_sequence: owner.position_sequence(),
        position_checkpoint: owner.position_checkpoint().into(),
        valuation_source_ref: owner.valuation_source_ref().map(str::to_owned),
        ledger_sequence: owner.ledger().sequence,
        ledger_checkpoint: owner.ledger().checkpoint.clone(),
    }
}

struct LedgerWindow<'a> {
    cluster: &'a OnlyClusterId,
    revision: &'a str,
    start_checkpoint: &'a str,
    end_checkpoint: &'a str,
    start_equity: &'a OnlyDecimal,
    end_equity: &'a OnlyDecimal,
}

struct OwnerWindow<'a> {
    start: &'a BacktestCutEvidence,
    end: &'a BacktestCutEvidence,
    positions: &'a [AttributionPosition],
    cash: &'a OnlyDecimal,
    start_equity: &'a OnlyDecimal,
    end_equity: &'a OnlyDecimal,
    fees: &'a [BacktestAttributionFee],
    account_no_external_flows: bool,
    ledger_no_capital_flows: bool,
    ledgers: &'a [LedgerWindow<'a>],
    end_reconciliation_source: Option<&'a str>,
}

struct AttributionViews {
    sources: BTreeMap<SourceKind, AttributionSourceEvidence>,
    absolute_holdings: BacktestHoldingsAttribution,
    relative_holdings: AttributionView<BacktestHoldingsAttribution>,
    strategy: AttributionView<StrategyAttributionReport>,
    absolute_factor: AttributionView<BacktestFactorAttribution>,
    relative_factor: AttributionView<BacktestFactorAttribution>,
}

fn assemble(
    context: &SourceContext,
    request: &BacktestAttributionRequest,
    reader: &dyn AttributionSourceReader,
    owner: &OwnerWindow<'_>,
) -> Result<AttributionViews, BacktestAttributionError> {
    let selections = &request.sources;
    let cutoff = &request.cutoff;
    cutoff
        .validate_for(&context.period)
        .map_err(|issue| match issue {
            SourceIssue::Invalid => BacktestAttributionError::InvalidCutoff,
            reason => BacktestAttributionError::CutoffIssue(reason),
        })?;
    if [
        &selections.asset_returns,
        &selections.cash_return,
        &selections.industry,
        &selections.benchmark,
        &selections.strategy,
        &selections.factor_model,
        &selections.factor_exposures,
        &selections.factor_returns,
    ]
    .into_iter()
    .flatten()
    .any(|pin| pin.cutoff != request.cutoff)
    {
        return Err(BacktestAttributionError::InvalidCutoff);
    }
    let mut read = EvidenceReader {
        context,
        reader,
        records: BTreeMap::new(),
    };
    let bench = read.load(
        SourceKind::Benchmark,
        selections.benchmark.as_ref(),
        benchmark,
    )?;
    let held = instruments(owner.positions);
    let mut relative_ids = held.clone();
    if let Ok(bench) = &bench {
        relative_ids.extend(instruments(&bench.positions));
    }
    let assets = read.load_projected(
        SourceKind::AssetReturns,
        selections.asset_returns.as_ref(),
        |snapshot| asset_returns(snapshot, &relative_ids),
    )?;
    let cash = read.load(
        SourceKind::CashReturn,
        selections.cash_return.as_ref(),
        account_cash_return,
    )?;
    let industry = read.load_projected(
        SourceKind::Industry,
        selections.industry.as_ref(),
        |snapshot| industry(snapshot, &relative_ids),
    )?;
    let strategy = read.load(
        SourceKind::Strategy,
        selections.strategy.as_ref(),
        |snapshot| strategy_bindings(snapshot, owner),
    )?;
    let factor_model = read.load(
        SourceKind::FactorModel,
        selections.factor_model.as_ref(),
        model,
    )?;
    if let Ok(model) = &factor_model
        && let Err(reason) = model.opening
    {
        read.records.insert(
            SourceKind::FactorModel,
            AttributionSourceEvidence::Issue {
                selection: selections.factor_model.clone(),
                reason,
            },
        );
    }
    let mut exposure_snapshot = read_source(
        reader,
        selections.factor_exposures.as_ref(),
        SourceKind::FactorExposures,
        context,
    );
    let mut return_snapshot = read_source(
        reader,
        selections.factor_returns.as_ref(),
        SourceKind::FactorReturns,
        context,
    );
    if factor_model.is_err()
        && let (Ok(exposures), Ok(returns)) = (&exposure_snapshot, &return_snapshot)
        && factor_deliveries_incompatible(exposures, returns)
    {
        // The delivery pair proves a conflict, but an unavailable model
        // cannot establish which delivery belongs to the selected model.
        exposure_snapshot = Err(SourceIssue::Mismatch);
        return_snapshot = Err(SourceIssue::Mismatch);
    }
    let exposures = read.record_projection(
        SourceKind::FactorExposures,
        selections.factor_exposures.as_ref(),
        exposure_snapshot.and_then(|snapshot| {
            if let Ok(model) = &factor_model {
                if model.opening.is_ok() {
                    return model.exposures(snapshot, &relative_ids);
                }
                model.validate_factor_relationships(&snapshot)?;
            }
            unavailable_factor_rows(snapshot, &relative_ids)
        }),
    )?;
    let factor_returns = read.record_projection(
        SourceKind::FactorReturns,
        selections.factor_returns.as_ref(),
        return_snapshot.and_then(|snapshot| {
            if let Ok(model) = &factor_model {
                if model.opening.is_ok() {
                    return model.returns(snapshot);
                }
                model.validate_factor_relationships(&snapshot)?;
            }
            unavailable_factor_rows(snapshot, &relative_ids)
        }),
    )?;
    let portfolio = AttributionHoldings {
        scope: context.portfolio.clone(),
        start: context.period.start.clone(),
        total_value: owner.start_equity.clone(),
        coverage: AttributionCoverage::Verified,
        positions: owner.positions,
        cash_value: Some(owner.cash.clone()),
        cash_return: cash.ok(),
    };
    let asset_returns = assets.unwrap_or_default();
    let active_assets = asset_returns
        .iter()
        .filter(|row| relevant(&held, &row.instrument))
        .cloned()
        .collect::<Vec<_>>();
    let absolute = AttributionHoldingsInput {
        period: context.period.clone(),
        portfolio,
        benchmark: None,
        asset_returns: &active_assets,
    };
    let absolute_holdings = holdings(
        context,
        owner,
        absolute.clone(),
        industry.as_ref().ok(),
        &held,
        None,
    )
    .map_err(BacktestAttributionError::OwnerCalculation)?;

    let relative = bench.as_ref().map(|data| AttributionHoldingsInput {
        period: context.period.clone(),
        portfolio: absolute.portfolio.clone(),
        benchmark: Some(data.holdings()),
        asset_returns: &asset_returns,
    });
    let relative_holdings = match (&relative, &bench) {
        (Ok(holdings_input), Ok(benchmark)) => calculated(holdings(
            context,
            owner,
            holdings_input.clone(),
            industry.as_ref().ok(),
            &relative_ids,
            Some(benchmark),
        )),
        (Err(issue), _) => AttributionView::SourceIssue(**issue),
        _ => unreachable!("relative input follows verified benchmark"),
    };

    let factor_results = FactorResults {
        model: &factor_model,
        exposures: exposures.as_deref().unwrap_or_default(),
        returns: factor_returns.as_deref().unwrap_or_default(),
    };
    let absolute_factor = factor_results.calculate(&absolute, &held);
    let relative_factor = match &relative {
        Ok(input) => factor_results.calculate(input, &relative_ids),
        Err(issue) => AttributionView::SourceIssue(**issue),
    };
    let strategy = match strategy {
        Ok(bindings) => calculated(strategy_report(
            context,
            owner,
            &bindings,
            request.strategy_requires_formal_reconciliation,
        )),
        Err(issue) => AttributionView::SourceIssue(issue),
    };
    Ok(AttributionViews {
        sources: read.records,
        absolute_holdings,
        relative_holdings,
        strategy,
        absolute_factor,
        relative_factor,
    })
}

fn calculated<T>(value: Result<T, AnalyticsError>) -> AttributionView<T> {
    match value {
        Ok(value) => AttributionView::Available(value),
        Err(error) => AttributionView::CalculationError(error),
    }
}

fn portfolio_evidence(context: &SourceContext, source_ref: &str) -> AttributionPortfolioEvidence {
    AttributionPortfolioEvidence {
        scope: context.portfolio.clone(),
        period: context.period.clone(),
        source_ref: source_ref.into(),
    }
}

fn holdings(
    context: &SourceContext,
    owner: &OwnerWindow<'_>,
    input: AttributionHoldingsInput<'_>,
    industry: Option<&IndustryData>,
    ids: &BTreeSet<String>,
    benchmark: Option<&BenchmarkData>,
) -> Result<BacktestHoldingsAttribution, AnalyticsError> {
    let fees: Vec<_> = owner
        .fees
        .iter()
        .map(|row| AttributionFee {
            scope: context.portfolio.clone(),
            currency: context.period.currency.clone(),
            source_ref: row.source_ref.clone(),
            event: row.event,
            charges: row.charges.clone(),
            rebates: row.rebates.clone(),
        })
        .collect();
    let rows: Vec<_> = industry
        .into_iter()
        .flat_map(|value| &value.classifications)
        .filter(|row| relevant(ids, &row.instrument))
        .cloned()
        .collect();
    let IndustryReferences {
        rows: reference_rows,
        issues: industry_reference_issues,
    } = industry
        .zip(benchmark)
        .map(|(industry, benchmark)| benchmark.reference_returns(industry, &input.portfolio))
        .unwrap_or_default();
    let report_industry = industry.map(|value| IndustryAttributionInput {
        taxonomy: value.taxonomy.clone(),
        version: value.version.clone(),
        classifications: &rows,
        off_benchmark_returns: &reference_rows,
    });
    let mut request = HoldingsAttributionRequest {
        holdings: input,
        industry: report_industry,
        actual_return: Some(ActualPortfolioReturn {
            evidence: portfolio_evidence(context, &owner.end.account_checkpoint),
            basis: ActualReturnBasis::NoFlowNetEquity {
                closing_equity: owner.end_equity.clone(),
            },
        }),
        external_flows: owner
            .account_no_external_flows
            .then(|| AttributionFlowEvidence {
                evidence: portfolio_evidence(context, &context.period.end.identity),
                kind: AttributionFlowKind::AccountExternal,
                events: &[],
            }),
        fees: Some(AttributionFeeEvidence {
            evidence: portfolio_evidence(context, &context.period.end.identity),
            coverage: AttributionCoverage::Verified,
            additivity_verified: owner.account_no_external_flows,
            entries: &fees,
        }),
    };
    let (report, industry_error) = match analyze_holdings_attribution_partial(&request) {
        Err(error) if request.industry.is_some() => {
            request.industry = None;
            (analyze_holdings_attribution_partial(&request)?, Some(error))
        }
        result => (result?, None),
    };
    Ok(BacktestHoldingsAttribution {
        report,
        industry_error,
        industry_reference_issues,
        benchmark_cash_issue: benchmark.and_then(BenchmarkData::cash_issue),
    })
}

fn strategy_bindings(
    snapshot: SourceSnapshot,
    owner: &OwnerWindow<'_>,
) -> Result<Vec<StrategyClusterBinding>, SourceIssue> {
    let SourceFacts::Strategy(rows) = snapshot.facts else {
        return Err(SourceIssue::Invalid);
    };
    let mut bindings = Vec::with_capacity(rows.len());
    for row in rows {
        let ledger = owner
            .ledgers
            .iter()
            .find(|ledger| ledger.cluster.value() == row.cluster)
            .ok_or(SourceIssue::Mismatch)?;
        if ledger.revision != row.revision {
            return Err(SourceIssue::Mismatch);
        }
        let identity = serde_json::to_vec(&[
            "backtest.attribution.ledger.v1",
            &snapshot.binding.context.run,
            ledger.cluster.value(),
        ])
        .expect("serialize ledger identity strings");
        bindings.push(StrategyClusterBinding {
            cluster_id: ledger.cluster.clone(),
            strategy_id: row.strategy_id,
            strategy_revision: row.revision,
            ledger_source_ref: onlyalpha_execution::digest(&identity),
        });
    }
    if bindings.len() != owner.ledgers.len() {
        return Err(SourceIssue::Missing);
    }
    Ok(bindings)
}

fn strategy_report(
    context: &SourceContext,
    owner: &OwnerWindow<'_>,
    bindings: &[StrategyClusterBinding],
    formal: bool,
) -> Result<StrategyAttributionReport, AnalyticsError> {
    let point = |cut: &AttributionCut, source: &str, equity: &OnlyDecimal| StrategyEquityPoint {
        evidence: portfolio_evidence(context, source),
        cut: cut.clone(),
        equity: equity.clone(),
    };
    let account_start = point(
        &context.period.start,
        &owner.start.account_checkpoint,
        owner.start_equity,
    );
    let account_end = point(
        &context.period.end,
        &owner.end.account_checkpoint,
        owner.end_equity,
    );
    let mut equities = Vec::with_capacity(bindings.len());
    for binding in bindings {
        let ledger = owner
            .ledgers
            .iter()
            .find(|row| row.cluster == &binding.cluster_id)
            .ok_or(AnalyticsError::InvalidInput(
                "missing verified strategy ledger",
            ))?;
        equities.push(StrategyClusterEquity {
            cluster_id: binding.cluster_id.clone(),
            start: Some(StrategyClusterEquityPoint {
                binding: binding.clone(),
                point: point(
                    &context.period.start,
                    ledger.start_checkpoint,
                    ledger.start_equity,
                ),
            }),
            end: Some(StrategyClusterEquityPoint {
                binding: binding.clone(),
                point: point(
                    &context.period.end,
                    ledger.end_checkpoint,
                    ledger.end_equity,
                ),
            }),
        });
    }
    let flows = (owner.account_no_external_flows && owner.ledger_no_capital_flows).then(|| {
        AttributionFlowEvidence {
            evidence: portfolio_evidence(context, &context.period.end.identity),
            kind: AttributionFlowKind::AccountAndStrategyCapital,
            events: &[],
        }
    });
    let (start_reconciliation, end_reconciliation) = if formal {
        (
            StrategyReconciliationRequirement::Formal(None),
            StrategyReconciliationRequirement::Formal(owner.end_reconciliation_source.map(
                |source| {
                    Box::new(StrategyReconciliationProof {
                        evidence: portfolio_evidence(context, source),
                        cut: context.period.end.clone(),
                        clusters: bindings,
                        status: StrategyReconciliationStatus::Matched,
                    })
                },
            )),
        )
    } else {
        (
            StrategyReconciliationRequirement::Analytical,
            StrategyReconciliationRequirement::Analytical,
        )
    };
    analyze_strategy_attribution(&StrategyAttributionRequest {
        roster: StrategyAttributionRoster {
            evidence: portfolio_evidence(context, &context.run),
            coverage: AttributionCoverage::Verified,
            clusters: bindings,
        },
        account_start: Some(&account_start),
        account_end: Some(&account_end),
        cluster_equities: &equities,
        flows: flows.as_ref(),
        start_reconciliation,
        end_reconciliation,
    })
}

struct FactorResults<'a> {
    model: &'a Result<ModelData, SourceIssue>,
    exposures: &'a [AttributionFactorExposure],
    returns: &'a [AttributionFactorReturn],
}

impl FactorResults<'_> {
    fn calculate(
        &self,
        holdings: &AttributionHoldingsInput<'_>,
        ids: &BTreeSet<String>,
    ) -> AttributionView<BacktestFactorAttribution> {
        let model = match self.model {
            Ok(model) => model,
            Err(issue) => return AttributionView::SourceIssue(*issue),
        };
        if let Err(issue) = model.opening {
            return AttributionView::SourceIssue(issue);
        }
        let exposures: Vec<_> = self
            .exposures
            .iter()
            .filter(|row| relevant(ids, &row.instrument))
            .cloned()
            .collect();
        let result = analyze_factor_attribution_partial(&FactorAttributionInput {
            holdings,
            model: &model.model,
            factors: &model.factors,
            exposures: &exposures,
            factor_returns: self.returns,
        });
        calculated(result.map(|report| {
            BacktestFactorAttribution {
                calculation_version: report.calculation_version,
                model: report.model.clone(),
                exposures: report.exposures.into_iter().cloned().collect(),
                rows: report
                    .rows
                    .into_iter()
                    .map(|row| BacktestFactorContribution {
                        factor: row.factor.clone(),
                        exposure: row.exposure,
                        contribution: row.contribution,
                        factor_return: row.factor_return.cloned(),
                    })
                    .collect(),
                static_return: report.static_return,
                model_residual: report.model_residual,
            }
        }))
    }
}

#[cfg(test)]
#[path = "tests/assembly.rs"]
mod tests;
