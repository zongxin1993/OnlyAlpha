//! 扩展研究统计的有界机器读取视图。
use super::{
    Cell, DecayStatistics, DiagnosticStatus, DiagnosticValue, Error, FactorDiagnostics,
    FactorReport, FactorWeightPolicy, FamilyDependence, FoldAccessTrace, FoldConfirmation,
    FoldReport, FoldSampleCounts, FoldSampleStatus, ForwardReturnBasis, ForwardReturnDefinition,
    HypothesisOverlapSource, IcDecayReport, InferenceAlternative, InferenceIntervalStatus,
    InferenceMethod, InferenceStatus, MembershipTurnover, MultipleTestingMethod, RedundancyReport,
    ReturnDiagnosticsRow, SearchCoverage, SeriesBinding, SeriesStatistics, StatisticRow,
    TestFamilyMember, TestFamilyReport, TimeSlice, error,
    view::{MAX_VIEW_UNITS, decimal_text, status_name},
};
use serde_json::{Value, json};
use std::ops::Range;

const FORWARD_RETURN_FIELDS: usize = 5;

fn page(len: usize, offset: usize, limit: usize) -> Result<Range<usize>, Error> {
    if limit == 0 || offset > len {
        return Err(error("RESEARCH_VIEW_INTERVAL"));
    }
    check_units(limit)?;
    Ok(offset..offset.saturating_add(limit).min(len))
}

fn check_units(units: usize) -> Result<(), Error> {
    if units > MAX_VIEW_UNITS {
        return Err(error("RESEARCH_VIEW_BUDGET"));
    }
    Ok(())
}

fn render_page(
    total: usize,
    offset: usize,
    limit: usize,
    units_per_row: usize,
    render: impl FnMut(usize) -> Value,
) -> Result<(Vec<Value>, Option<usize>), Error> {
    let page = page(total, offset, limit)?;
    // 预留公共条件、所选对象引用和该页固定摘要的字段预算。
    let fixed_units = 128 + FORWARD_RETURN_FIELDS + 1;
    check_units(fixed_units.saturating_add(page.len().saturating_mul(units_per_row)))?;
    let next_offset = (page.end < total).then_some(page.end);
    Ok((page.map(render).collect(), next_offset))
}

fn decimal(value: &Cell) -> Option<String> {
    value.as_ref().map(decimal_text)
}

fn diagnostic_name(status: DiagnosticStatus) -> &'static str {
    use DiagnosticStatus::*;
    match status {
        Valid => "VALID",
        InsufficientMembers => "INSUFFICIENT_MEMBERS",
        EmptyGroup => "EMPTY_GROUP",
        NoObservedReturns => "NO_OBSERVED_RETURNS",
        MissingWeightedReturns => "MISSING_WEIGHTED_RETURNS",
        ZeroGrossExposure => "ZERO_GROSS_EXPOSURE",
        ReturnUnavailable => "RETURN_UNAVAILABLE",
        IncompleteSpread => "INCOMPLETE_SPREAD",
        NoCommonPeriods => "NO_COMMON_PERIODS",
        InsufficientCommonMembers => "INSUFFICIENT_COMMON_MEMBERS",
        ZeroRankVariance => "ZERO_RANK_VARIANCE",
        GridUnavailable => "GRID_UNAVAILABLE",
        NoPrehistory => "NO_PREHISTORY",
        PriorObservationMissing => "PRIOR_OBSERVATION_MISSING",
        CurrentGroupEmpty => "CURRENT_GROUP_EMPTY",
        PriorGroupEmpty => "PRIOR_GROUP_EMPTY",
        InsufficientTopKMembers => "INSUFFICIENT_TOP_K_MEMBERS",
    }
}

fn diagnostic(value: &DiagnosticValue) -> Value {
    json!({"status":diagnostic_name(value.status), "decimal_value":decimal(&value.value)})
}

fn subject(index: usize, binding: &SeriesBinding) -> Value {
    json!({
        "index":index,
        "name":binding.name,
        "expression_fingerprint":binding.fingerprint,
        "values_digest":binding.values_digest,
    })
}

fn forward_return(definition: &ForwardReturnDefinition) -> Value {
    json!({
        "entry_field":definition.entry_field(),
        "entry_offset":definition.entry_offset(),
        "exit_field":definition.exit_field(),
        "exit_offset":definition.exit_offset(),
        "holding_periods":definition.holding_periods(),
    })
}

fn return_row(row: &ReturnDiagnosticsRow, timestamp: String) -> Value {
    let quantiles: Vec<_> = row
        .quantiles
        .iter()
        .enumerate()
        .map(|(index, quantile)| {
            json!({
                "quantile":index + 1,
                "member_count":quantile.member_count,
                "observed_returns":quantile.observed_returns,
                "mean_return":diagnostic(&quantile.mean_return),
            })
        })
        .collect();
    let weighted = &row.weighted;
    json!({
        "ts_event_ns":timestamp,
        "quantiles":quantiles,
        "spread":diagnostic(&row.spread),
        "weighted":{
            "member_count":weighted.member_count,
            "nonzero_weight_count":weighted.nonzero_weight_count,
            "missing_weight_count":weighted.missing_weight_count,
            "missing_weight_exposure":decimal(&weighted.missing_weight_exposure),
            "portfolio_return":diagnostic(&weighted.portfolio_return),
        },
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldViewWindow {
    Development,
    Evaluation,
}

#[derive(Clone, Copy)]
enum TurnoverGroup {
    Quantile(usize),
    TopK(usize),
}

fn membership(turnover: &MembershipTurnover) -> Value {
    json!({
        "current_count":turnover.current_count,
        "previous_count":turnover.previous_count,
        "entrants":turnover.entrants,
        "exits":turnover.exits,
        "turnover":diagnostic(&turnover.turnover),
    })
}

fn statistic(row: &StatisticRow) -> Value {
    json!({
        "status":status_name(row.status),
        "sample_count":row.sample_count,
        "missing_counts":{
            "missing_factor_only":row.missing_counts.missing_factor_only,
            "missing_target_only":row.missing_counts.missing_target_only,
            "missing_both":row.missing_counts.missing_both,
        },
        "ic":decimal(&row.ic),
        "rank_ic":decimal(&row.rank_ic),
    })
}

fn effect(stats: &SeriesStatistics) -> Value {
    json!({
        "total_count":stats.total_count,
        "observations":stats.observations,
        "mean":{"status":status_name(stats.mean_status),"decimal_value":decimal(&stats.mean)},
        "sample_std":{"status":status_name(stats.std_status),"decimal_value":decimal(&stats.std)},
        "ir":{"status":status_name(stats.ir_status),"decimal_value":decimal(&stats.ir)},
    })
}

fn decay_support(stats: &DecayStatistics) -> Value {
    json!({
        "ic":effect(&stats.ic),
        "rank_ic":effect(&stats.rank_ic),
        "valid_periods":stats.coverage.valid_timestamp_count,
        "pair_count":stats.coverage.pair_count_total,
    })
}

fn interval_view(window: &TimeSlice) -> Value {
    json!({"start_ns":window.start_ns.to_string(),"end_ns":window.end_ns.to_string()})
}

fn fold_header(index: usize, report: &FoldReport) -> Value {
    json!({
        "index":index,
        "development":interval_view(&report.fold.development),
        "evaluation":interval_view(&report.fold.evaluation),
        "minimum_gap_ns":report.fold.minimum_gap_ns.to_string(),
        "comparison_count":report.comparisons.len(),
        "incremental_count":report.increments.len(),
    })
}

fn eligibility_name(status: FoldSampleStatus) -> &'static str {
    match status {
        FoldSampleStatus::Included => "INCLUDED",
        FoldSampleStatus::Warmup => "WARMUP",
        FoldSampleStatus::MissingTargetDependency => "MISSING_TARGET_DEPENDENCY",
        FoldSampleStatus::TargetOutsideAxis => "TARGET_OUTSIDE_AXIS",
        FoldSampleStatus::TargetCrossesBoundary => "TARGET_CROSSES_BOUNDARY",
        FoldSampleStatus::TargetHorizonUnavailable => "TARGET_HORIZON_UNAVAILABLE",
    }
}

fn eligibility_counts(counts: &FoldSampleCounts) -> Value {
    json!({
        "included":counts.included,
        "warmup":counts.warmup,
        "missing_target_dependency":counts.missing_target_dependency,
        "target_outside_axis":counts.target_outside_axis,
        "target_crosses_boundary":counts.target_crosses_boundary,
        "target_horizon_unavailable":counts.target_horizon_unavailable,
    })
}

fn access_view(trace: Option<&FoldAccessTrace>) -> Option<Value> {
    let trace = trace?;
    Some(json!({
        "scope":"SUPPLIED_AUTHORITY_TRACE",
        "authority_digest":trace.authority_digest,
        "trace_digest":trace.trace_digest,
        "freeze_sequence":trace.freeze_sequence.to_string(),
        "first_evaluation":{
            "sequence":trace.first_evaluation.sequence.to_string(),
            "run_digest":trace.first_evaluation.run_digest,
        },
        "current_evaluation":{
            "sequence":trace.current_evaluation.sequence.to_string(),
            "run_digest":trace.current_evaluation.run_digest,
        },
        "evaluation_access_count":trace.evaluation_access_count.to_string(),
    }))
}

impl FactorReport {
    fn forward_return_definition_view(&self, target_index: usize) -> Option<Value> {
        let definitions = &self.research().forward_returns;
        let target = self.targets()[target_index].name.as_str();
        let index = definitions
            .binary_search_by(|definition| definition.target().cmp(target))
            .ok()?;
        Some(forward_return(&definitions[index]))
    }

    fn forward_return_basis_name(&self) -> &'static str {
        match self.research().forward_return_basis() {
            ForwardReturnBasis::ExpectedGridPeriods => "EXPECTED_GRID_PERIODS",
            ForwardReturnBasis::ObservedPanelRows => "OBSERVED_PANEL_ROWS",
        }
    }

    /// 返回可用于定位扩展报告的来源、身份和计数，无逐期或成员数组。
    pub fn research_summary_view(&self) -> Value {
        let research = self.research();
        let grid = research.grid.as_ref().map(|grid| {
            json!({
                "digest":grid.digest(),
                "source_fingerprint":grid.source_fingerprint(),
                "sampling":grid.sampling(),
                "start_ns":grid.interval().start_ns.to_string(),
                "end_ns":grid.interval().end_ns.to_string(),
                "expected_period_count":grid.timestamps().len(),
            })
        });
        json!({
            "schema":"onlyalpha.research.diagnostics-summary-view@1",
            "scope":"IN_MEMORY_RESEARCH",
            "dataset_snapshot":self.snapshot(),
            "panel_content_digest":self.content_digest(),
            "observation_selection_digest":self.observation_selection_digest(),
            "statistics_plan_digest":research.statistics_plan_digest,
            "family_digest":research.family_digest,
            "grid":grid,
            "forward_return_basis":self.forward_return_basis_name(),
            "sample_first_ns":self.timestamps()[self.warmup()].unix_nanos().to_string(),
            "sample_last_ns":self.timestamps().last().map(|time| time.unix_nanos().to_string()),
            "observed_period_count":self.timestamps().len() - self.warmup(),
            "instrument_count":self.instruments().len(),
            "warmup":self.warmup(),
            "forward_return_definition_count":research.forward_returns.len(),
            "factor_diagnostics_count":research.factors.len(),
            "return_comparison_count":research.returns.len(),
            "ic_decay_count":research.ic_decay.len(),
            "fold_count":research.walk_forward.as_ref().map_or(0, |report| report.folds.len()),
            "walk_forward_plan_digest":research.walk_forward.as_ref().map(|report| &report.plan_digest),
            "redundancy_cluster_count":research.redundancy.as_ref().map_or(0, |report| report.clusters.len()),
            "redundancy_missing_pair_count":research.redundancy.as_ref().map_or(0, |report| report.insufficient_pairs.len()),
        })
    }

    /// 分页读取一组因子和收益标签的逐期诊断。offset 从预热后的第一条观测开始。
    pub fn research_return_view(
        &self,
        index: usize,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        let research = self.research();
        let comparison = research
            .returns
            .get(index)
            .ok_or_else(|| error("RESEARCH_VIEW_UNKNOWN_COMPARISON"))?;
        let metrics = &comparison.metrics;
        let total = metrics.rows.len();
        let page = page(total, offset, limit)?;
        let quantile_count = metrics.quantile_statistics.len();
        let per_period = 16usize.saturating_add(5usize.saturating_mul(quantile_count));
        let fixed_units = 64 + FORWARD_RETURN_FIELDS + 1;
        check_units(fixed_units.saturating_add(page.len().saturating_mul(per_period)))?;
        let next_offset = (page.end < total).then_some(page.end);
        let rows: Vec<_> = page
            .map(|i| {
                let time = &self.timestamps()[self.warmup() + i];
                return_row(&metrics.rows[i], time.unix_nanos().to_string())
            })
            .collect();
        let factor = &self.factors()[comparison.factor_index];
        let target = &self.targets()[comparison.target_index];
        let monotonicity = &metrics.monotonicity;
        let weight_policy = match metrics.weight_policy {
            FactorWeightPolicy::DemeanedGrossOne => "DEMEANED_GROSS_ONE",
        };
        Ok(json!({
            "schema":"onlyalpha.research.return-detail-view@1",
            "conditions":self.research_summary_view(),
            "index":index,
            "factor":subject(comparison.factor_index, factor),
            "target":subject(comparison.target_index, target),
            "forward_return":self.forward_return_definition_view(comparison.target_index),
            "weight_policy":weight_policy,
            "quantile_count":quantile_count,
            "monotonicity":{
                "common_periods":monotonicity.common_periods,
                "spearman":diagnostic(&monotonicity.spearman),
                "adjacent_increases":monotonicity.adjacent_increases,
                "adjacent_decreases":monotonicity.adjacent_decreases,
                "adjacent_ties":monotonicity.adjacent_ties,
            },
            "row_count":total,
            "offset":offset,
            "next_offset":next_offset,
            "rows":rows,
        }))
    }

    fn factor_diagnostics(&self, factor_index: usize) -> Result<&FactorDiagnostics, Error> {
        self.research()
            .factors
            .get(factor_index)
            .ok_or_else(|| error("RESEARCH_VIEW_UNKNOWN_FACTOR_DIAGNOSTICS"))
    }

    fn observation_time(&self, row: usize) -> String {
        self.timestamps()[self.warmup() + row]
            .unix_nanos()
            .to_string()
    }

    /// 分页读取一个因子逐期的截面规模和排名自相关。
    pub fn research_factor_view(
        &self,
        factor_index: usize,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        let result = self.factor_diagnostics(factor_index)?;
        let total = result.rows.len();
        let (rows, next_offset) = render_page(total, offset, limit, 12, |index| {
            let row = &result.rows[index];
            json!({
                "ts_event_ns":self.observation_time(index),
                "member_count":row.member_count,
                "tied_member_count":row.tied_member_count,
                "prior_observation_index":row.prior_observation_index,
                "prior_observation_ns":row.prior_observation_index.map(|prior| self.timestamps()[prior].unix_nanos().to_string()),
                "previous_member_count":row.previous_member_count,
                "common_rank_count":row.common_rank_count,
                "rank_autocorrelation":diagnostic(&row.rank_autocorrelation),
            })
        })?;
        let (quantile_count, top_k_count) = result.rows.first().map_or((0, 0), |row| {
            (row.quantile_turnover.len(), row.top_k_turnover.len())
        });
        Ok(json!({
            "schema":"onlyalpha.research.factor-diagnostic-view@1",
            "conditions":self.research_summary_view(),
            "factor":subject(factor_index,&self.factors()[factor_index]),
            "quantile_count":quantile_count,
            "top_k_count":top_k_count,
            "row_count":total,
            "offset":offset,
            "next_offset":next_offset,
            "rows":rows,
        }))
    }

    /// 分页读取一层的成员换手。quantile 是从 1 开始的层号。
    pub fn research_quantile_turnover_view(
        &self,
        factor_index: usize,
        quantile: usize,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        self.turnover_view(
            factor_index,
            TurnoverGroup::Quantile(quantile),
            offset,
            limit,
        )
    }

    /// 分页读取指定 Top-K 的成员换手。k 是计划中声明的成员数。
    pub fn research_top_k_turnover_view(
        &self,
        factor_index: usize,
        k: usize,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        self.turnover_view(factor_index, TurnoverGroup::TopK(k), offset, limit)
    }

    fn turnover_view(
        &self,
        factor_index: usize,
        group: TurnoverGroup,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        let result = self.factor_diagnostics(factor_index)?;
        let group_error = || error("RESEARCH_VIEW_UNKNOWN_TURNOVER_GROUP");
        let first = result.rows.first().ok_or_else(group_error)?;
        let (selector, group_index) = match group {
            TurnoverGroup::Quantile(quantile) => {
                let index = quantile
                    .checked_sub(1)
                    .filter(|&i| i < first.quantile_turnover.len())
                    .ok_or_else(group_error)?;
                (json!({"kind":"QUANTILE","quantile":quantile}), index)
            }
            TurnoverGroup::TopK(k) => {
                let index = first
                    .top_k_turnover
                    .binary_search_by_key(&k, |group| group.k)
                    .map_err(|_| group_error())?;
                (json!({"kind":"TOP_K","k":k}), index)
            }
        };
        let total = result.rows.len();
        let (rows, next_offset) = render_page(total, offset, limit, 14, |index| {
            let row = &result.rows[index];
            let (members, ties) = match group {
                TurnoverGroup::Quantile(_) => (&row.quantile_turnover[group_index], None),
                TurnoverGroup::TopK(_) => {
                    let top = &row.top_k_turnover[group_index];
                    (
                        &top.members,
                        Some(json!({
                            "current_boundary_tie_count":top.current_boundary_tie_count,
                            "previous_boundary_tie_count":top.previous_boundary_tie_count,
                        })),
                    )
                }
            };
            json!({
                "ts_event_ns":self.observation_time(index),
                "prior_observation_ns":row.prior_observation_index.map(|prior| self.timestamps()[prior].unix_nanos().to_string()),
                "members":membership(members),
                "top_k_ties":ties,
            })
        })?;
        Ok(json!({
            "schema":"onlyalpha.research.membership-turnover-view@1",
            "conditions":self.research_summary_view(),
            "factor":subject(factor_index,&self.factors()[factor_index]),
            "group":selector,
            "denominator":"CURRENT_MEMBER_COUNT",
            "row_count":total,
            "offset":offset,
            "next_offset":next_offset,
            "rows":rows,
        }))
    }

    fn ic_decay(&self, factor_index: usize) -> Result<&IcDecayReport, Error> {
        self.research()
            .ic_decay
            .get(factor_index)
            .ok_or_else(|| error("RESEARCH_VIEW_UNKNOWN_DECAY"))
    }

    /// 分页列出一份因子报告中的期限、标签和各自及共同样本的汇总。
    pub fn research_ic_decay_points_view(
        &self,
        factor_index: usize,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        let report = self.ic_decay(factor_index)?;
        let total = report.points.len();
        let (points, next_offset) =
            render_page(total, offset, limit, 56 + FORWARD_RETURN_FIELDS, |index| {
                let point = &report.points[index];
                json!({
                    "holding_periods":point.holding_periods,
                    "target":subject(point.target_index,&self.targets()[point.target_index]),
                    "forward_return":self.forward_return_definition_view(point.target_index),
                    "own_support":decay_support(&point.own_support),
                    "common_support":decay_support(&point.common_support),
                })
            })?;
        Ok(json!({
            "schema":"onlyalpha.research.ic-decay-points-view@1",
            "conditions":self.research_summary_view(),
            "factor":subject(factor_index,&self.factors()[factor_index]),
            "forward_return_basis":self.forward_return_basis_name(),
            "point_count":total,
            "offset":offset,
            "next_offset":next_offset,
            "points":points,
        }))
    }

    /// 分页读取指定期限逐期的各自样本和共同样本 IC/RankIC。
    pub fn research_ic_decay_view(
        &self,
        factor_index: usize,
        holding_periods: usize,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        let report = self.ic_decay(factor_index)?;
        let point = report
            .points
            .binary_search_by_key(&holding_periods, |point| point.holding_periods)
            .map(|index| &report.points[index])
            .map_err(|_| error("RESEARCH_VIEW_UNKNOWN_DECAY_HORIZON"))?;
        let total = point.own_support.rows.len();
        let (rows, next_offset) = render_page(total, offset, limit, 20, |index| {
            json!({
                "ts_event_ns":self.observation_time(index),
                "own_support":statistic(&point.own_support.rows[index]),
                "common_support":statistic(&point.common_support.rows[index]),
            })
        })?;
        Ok(json!({
            "schema":"onlyalpha.research.ic-decay-detail-view@1",
            "conditions":self.research_summary_view(),
            "factor":subject(factor_index,&self.factors()[factor_index]),
            "target":subject(point.target_index,&self.targets()[point.target_index]),
            "holding_periods":point.holding_periods,
            "forward_return":self.forward_return_definition_view(point.target_index),
            "forward_return_basis":self.forward_return_basis_name(),
            "row_count":total,
            "offset":offset,
            "next_offset":next_offset,
            "rows":rows,
        }))
    }

    fn fold_report(&self, index: usize) -> Result<&FoldReport, Error> {
        self.research()
            .walk_forward
            .as_ref()
            .and_then(|report| report.folds.get(index))
            .ok_or_else(|| error("RESEARCH_VIEW_UNKNOWN_FOLD"))
    }

    /// 分页读取一折中一组因子与目标的开发或评估窗口，包含标签清除状态。
    pub fn research_fold_view(
        &self,
        fold_index: usize,
        comparison_index: usize,
        window: FoldViewWindow,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        let fold = self.fold_report(fold_index)?;
        let comparison = fold
            .comparisons
            .get(comparison_index)
            .ok_or_else(|| error("RESEARCH_VIEW_UNKNOWN_COMPARISON"))?;
        let (scope, report) = match window {
            FoldViewWindow::Development => ("DEVELOPMENT", &comparison.development),
            FoldViewWindow::Evaluation => ("EVALUATION", &comparison.evaluation),
        };
        let total = report.rows.len();
        let (rows, next_offset) = render_page(total, offset, limit, 12, |index| {
            let row = &report.rows[index];
            json!({
                "ts_event_ns":row.timestamp.unix_nanos().to_string(),
                "eligibility":eligibility_name(row.eligibility),
                "statistic":row.statistic.as_ref().map(statistic),
            })
        })?;
        Ok(json!({
            "schema":"onlyalpha.research.fold-detail-view@1",
            "conditions":self.research_summary_view(),
            "fold":fold_header(fold_index,fold),
            "comparison_index":comparison_index,
            "factor":subject(comparison.factor_index, &self.factors()[comparison.factor_index]),
            "target":subject(comparison.target_index, &self.targets()[comparison.target_index]),
            "forward_return_basis":self.forward_return_basis_name(),
            "window":scope,
            "evaluation_confirmation":confirmation_name(comparison.confirmation),
            "evaluation_access":access_view(comparison.access_trace.as_ref()),
            "eligibility_counts":eligibility_counts(&report.sample_counts),
            "ic":effect(&report.ic),
            "rank_ic":effect(&report.rank_ic),
            "row_count":total,
            "offset":offset,
            "next_offset":next_offset,
            "rows":rows,
        }))
    }

    /// 分页读取一折中一组基线与增强预测的逐期配对增量。
    pub fn research_incremental_view(
        &self,
        fold_index: usize,
        index: usize,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        let fold = self.fold_report(fold_index)?;
        let result = fold
            .increments
            .get(index)
            .ok_or_else(|| error("RESEARCH_VIEW_UNKNOWN_INCREMENTAL"))?;
        let total = result.rows.len();
        let (rows, next_offset) = render_page(total, offset, limit, 26, |index| {
            let row = &result.rows[index];
            json!({
                "ts_event_ns":row.timestamp.unix_nanos().to_string(),
                "eligibility":eligibility_name(row.eligibility),
                "baseline":row.baseline.as_ref().map(statistic),
                "enhanced":row.enhanced.as_ref().map(statistic),
                "missing_baseline":row.missing_baseline,
                "missing_enhanced":row.missing_enhanced,
                "missing_target":row.missing_target,
                "delta_ic":decimal(&row.delta_ic),
                "delta_rank_ic":decimal(&row.delta_rank_ic),
            })
        })?;
        Ok(json!({
            "schema":"onlyalpha.research.incremental-detail-view@1",
            "conditions":self.research_summary_view(),
            "fold":fold_header(fold_index,fold),
            "index":index,
            "baseline":subject(result.baseline_index,&self.factors()[result.baseline_index]),
            "enhanced":subject(result.enhanced_index,&self.factors()[result.enhanced_index]),
            "target":subject(result.target_index,&self.targets()[result.target_index]),
            "forward_return_basis":self.forward_return_basis_name(),
            "window":"EVALUATION",
            "evaluation_confirmation":confirmation_name(result.confirmation),
            "evaluation_access":access_view(result.access_trace.as_ref()),
            "eligibility_counts":eligibility_counts(&result.sample_counts),
            "delta_ic":effect(&result.delta_ic),
            "delta_rank_ic":effect(&result.delta_rank_ic),
            "row_count":total,
            "offset":offset,
            "next_offset":next_offset,
            "rows":rows,
        }))
    }

    fn redundancy_report(&self) -> Result<&RedundancyReport, Error> {
        self.research()
            .redundancy
            .as_ref()
            .ok_or_else(|| error("RESEARCH_VIEW_UNKNOWN_REDUNDANCY"))
    }

    /// 分页读取一个冗余簇的成员及冻结因子身份。
    pub fn research_redundancy_cluster_view(
        &self,
        cluster_index: usize,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        let report = self.redundancy_report()?;
        let cluster = report
            .clusters
            .get(cluster_index)
            .ok_or_else(|| error("RESEARCH_VIEW_UNKNOWN_CLUSTER"))?;
        let total = cluster.len();
        let (members, next_offset) = render_page(total, offset, limit, 6, |index| {
            let factor = cluster[index];
            subject(factor, &self.factors()[factor])
        })?;
        Ok(json!({
            "schema":"onlyalpha.research.redundancy-cluster-view@1",
            "conditions":self.research_summary_view(),
            "cluster_index":cluster_index,
            "linkage":"COMPLETE",
            "distance":"ONE_MINUS_ABSOLUTE_MEAN_RANK_CORRELATION",
            "member_count":total,
            "offset":offset,
            "next_offset":next_offset,
            "members":members,
        }))
    }

    /// 分页读取阻止聚类的证据不足因子对。零个缺失对时返回空页。
    pub fn research_redundancy_missing_pairs_view(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<Value, Error> {
        let report = self.redundancy_report()?;
        let total = report.insufficient_pairs.len();
        let (pairs, next_offset) = render_page(total, offset, limit, 12, |index| {
            let pair = &report.insufficient_pairs[index];
            json!({
                "first":subject(pair.first_index,&self.factors()[pair.first_index]),
                "second":subject(pair.second_index,&self.factors()[pair.second_index]),
                "observed_periods":pair.observed_periods,
                "status":"INSUFFICIENT_PAIR_EVIDENCE",
            })
        })?;
        Ok(json!({
            "schema":"onlyalpha.research.redundancy-missing-pairs-view@1",
            "conditions":self.research_summary_view(),
            "pair_count":total,
            "offset":offset,
            "next_offset":next_offset,
            "pairs":pairs,
        }))
    }
}

fn adjustment_name(method: MultipleTestingMethod) -> &'static str {
    match method {
        MultipleTestingMethod::Bonferroni => "BONFERRONI",
        MultipleTestingMethod::Holm => "HOLM",
        MultipleTestingMethod::BenjaminiHochberg => "BENJAMINI_HOCHBERG",
        MultipleTestingMethod::BenjaminiYekutieli => "BENJAMINI_YEKUTIELI",
    }
}

fn inference_status_name(status: InferenceStatus) -> &'static str {
    use InferenceStatus::*;
    match status {
        Valid => "VALID",
        GridUnavailable => "GRID_UNAVAILABLE",
        GapInGrid => "GAP_IN_GRID",
        UnknownOverlap => "UNKNOWN_OVERLAP",
        InsufficientDependenceCoverage => "INSUFFICIENT_DEPENDENCE_COVERAGE",
        InsufficientObservations => "INSUFFICIENT_OBSERVATIONS",
        InvalidBandwidth => "INVALID_BANDWIDTH",
        DegenerateVariance => "DEGENERATE_VARIANCE",
        InsufficientBlocks => "INSUFFICIENT_BLOCKS",
    }
}

fn interval_status_name(status: InferenceIntervalStatus) -> &'static str {
    use InferenceIntervalStatus::*;
    match status {
        Available => "AVAILABLE",
        InferenceUnavailable => "INFERENCE_UNAVAILABLE",
        InsufficientTailReplicates => "INSUFFICIENT_TAIL_REPLICATES",
        DegenerateInterval => "DEGENERATE_INTERVAL",
        NormalTailOutOfRange => "NORMAL_TAIL_OUT_OF_RANGE",
    }
}

fn confirmation_name(status: FoldConfirmation) -> &'static str {
    use FoldConfirmation::*;
    match status {
        EvidenceMissing => "EVIDENCE_MISSING",
        AccessedBeforeFreeze => "ACCESSED_BEFORE_FREEZE",
        EvaluationReused => "EVALUATION_REUSED",
        EvidenceConsistent => "EVIDENCE_CONSISTENT",
    }
}

fn inference_method(method: InferenceMethod) -> Value {
    match method {
        InferenceMethod::NeweyWest { lag } => json!({"name":"NEWEY_WEST","lag":lag}),
        InferenceMethod::MovingBlockBootstrap {
            block_length,
            replicates,
            seed,
        } => {
            let seed: String = seed.iter().map(|byte| format!("{byte:02x}")).collect();
            json!({
                "name":"MOVING_BLOCK_BOOTSTRAP",
                "block_length":block_length,
                "replicates":replicates,
                "seed":seed,
            })
        }
    }
}

fn hypothesis_member(member: &TestFamilyMember) -> Value {
    let result = &member.inference;
    let plan = &result.plan;
    let alternative = match plan.alternative {
        InferenceAlternative::TwoSided => "TWO_SIDED",
        InferenceAlternative::Greater => "GREATER",
        InferenceAlternative::Less => "LESS",
    };
    let sensitivity: Vec<_> = member
        .sensitivity
        .iter()
        .map(|(method, value)| {
            json!({
                "method":adjustment_name(*method), "adjusted_p_value":decimal(value),
            })
        })
        .collect();
    let interval = result.interval.as_ref().map(|interval| {
        json!({
            "lower":decimal_text(&interval.lower),
            "upper":decimal_text(&interval.upper),
        })
    });
    let bootstrap = result.bootstrap.as_ref().map(|bootstrap| {
        json!({
            "candidate_starts":bootstrap.candidate_starts,
            "blocks_per_replicate":bootstrap.blocks_per_replicate,
            "extreme_replicates":bootstrap.extreme_replicates,
            "conditional_mean":decimal_text(&bootstrap.conditional_mean),
            "p_value_resolution":decimal_text(&bootstrap.p_value_resolution),
        })
    });
    let overlap_source = match member.overlap_source {
        HypothesisOverlapSource::Unknown => json!({"status":"UNKNOWN"}),
        HypothesisOverlapSource::Declared { periods } => {
            json!({"status":"DECLARED","periods":periods})
        }
        HypothesisOverlapSource::VerifiedForwardReturn {
            periods,
            declaration,
        } => {
            json!({"status":"VERIFIED_FORWARD_RETURN","periods":periods,"declaration":declaration})
        }
    };
    json!({
        "id":member.id,
        "input_digest":member.input_digest,
        "inputs":{
            "factor_values_digest":member.inputs.factor_values_digest,
            "target_values_digest":member.inputs.target_values_digest,
            "baseline_values_digest":member.inputs.baseline_values_digest,
        },
        "confirmation":member.confirmation.map(confirmation_name),
        "raw_p_value":decimal(&result.p_value),
        "adjusted_p_value":decimal(&member.adjusted_p),
        "reject_null":member.reject_null,
        "bootstrap_reaches_first_threshold":member.bootstrap_reaches_first_threshold,
        "sensitivity":sensitivity,
        "inference":{
            "version":result.version,
            "status":inference_status_name(result.status),
            "method":inference_method(plan.method),
            "alternative":alternative,
            "alpha":decimal_text(&plan.alpha),
            "null_mean":decimal_text(&plan.null_mean),
            "minimum_observations":plan.minimum_observations,
            "dependence_assumption":plan.dependence_assumption,
            "expected_periods":result.expected_periods,
            "observations":result.observations,
            "trimmed_leading":result.trimmed_leading,
            "trimmed_trailing":result.trimmed_trailing,
            "overlap_periods":result.overlap_periods,
            "overlap_source":overlap_source,
            "estimate":decimal(&result.estimate),
            "standard_error":decimal(&result.standard_error),
            "statistic":decimal(&result.statistic),
            "normal_tail_bounded":result.normal_tail_bounded,
            "interval_status":interval_status_name(result.interval_status),
            "interval":interval,
            "bootstrap":bootstrap,
        },
    })
}

impl TestFamilyReport {
    /// 分页读取已校正的成员，可定位原始检验的方法、适用条件和不可检验原因。
    pub fn member_view(&self, offset: usize, limit: usize) -> Result<Value, Error> {
        let total = self.hypotheses.len();
        let page = page(total, offset, limit)?;
        let slice = &self.hypotheses[page.clone()];
        let units = slice.iter().fold(16usize, |units, member| {
            units
                .saturating_add(50)
                .saturating_add(member.sensitivity.len().saturating_mul(2))
        });
        check_units(units)?;
        let members: Vec<_> = slice.iter().map(hypothesis_member).collect();
        let dependence = match self.dependence {
            FamilyDependence::Unrestricted => "UNRESTRICTED",
            FamilyDependence::Independent => "INDEPENDENT",
            FamilyDependence::PositiveRegressionDependence => "POSITIVE_REGRESSION_DEPENDENCE",
        };
        let search_coverage = match &self.coverage {
            SearchCoverage::DeclaredFamilyOnly => json!({"status":"DECLARED_FAMILY_ONLY"}),
            SearchCoverage::DeclaredComplete {
                registration_fingerprint,
            } => json!({
                "status":"DECLARED_COMPLETE", "registration_fingerprint":registration_fingerprint,
            }),
        };
        Ok(json!({
            "schema":"onlyalpha.research.test-family-member-view@1",
            "family_digest":self.family_digest,
            "input_digest":self.input_digest,
            "primary_method":adjustment_name(self.method),
            "primary_first_threshold":decimal_text(&self.primary_first_threshold),
            "alpha":decimal_text(&self.alpha),
            "dependence":dependence,
            "correction_scope":"DECLARED_HYPOTHESIS_FAMILY",
            "search_coverage":search_coverage,
            "family_size":total,
            "offset":offset,
            "next_offset":(page.end < total).then_some(page.end),
            "members":members,
        }))
    }
}

#[cfg(test)]
#[path = "tests/research_view.rs"]
mod tests;
