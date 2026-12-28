use super::{
    Error, EvaluationAxis, EvaluationInput, ExpectedGrid, FactorDiagnostics, FactorPairComparison,
    FoldEvidence, ForwardReturnDefinition, ForwardReturnEvidence, IcDecayReport, RedundancyPlan,
    RedundancyReport, ReturnDiagnostics, SeriesBinding, StatisticsPlan, TargetSeriesRef,
    WalkForwardPlan, WalkForwardReport, decay,
    diagnostics::{self, DiagnosticsTarget, PriorObservation},
    error,
    family::feed_text,
    folds::{self, FoldEvaluationContext, FoldTargetDependency},
    input,
    panel_binding::panel_axis_digest,
    redundancy,
};
use onlyalpha_calculation::factor_expr::TargetExpr;
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticsPlan {
    quantiles: usize,
    top_k: Vec<usize>,
    lag: usize,
}

impl DiagnosticsPlan {
    pub fn new(quantiles: usize, mut top_k: Vec<usize>, lag: usize) -> Result<Self, Error> {
        if quantiles > MAX_CELLS
            || top_k.len() > MAX_CELLS
            || lag > MAX_CELLS
            || top_k.iter().any(|&k| k > MAX_CELLS)
        {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        top_k.sort_unstable();
        if quantiles < 2
            || lag == 0
            || top_k.first() == Some(&0)
            || top_k.windows(2).any(|pair| pair[0] == pair[1])
        {
            return Err(error("RESEARCH_DIAGNOSTICS_PLAN"));
        }
        Ok(Self {
            quantiles,
            top_k,
            lag,
        })
    }

    pub fn quantiles(&self) -> usize {
        self.quantiles
    }

    pub fn top_k(&self) -> &[usize] {
        &self.top_k
    }

    pub fn lag(&self) -> usize {
        self.lag
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResearchOptions {
    pub grid: Option<ExpectedGrid>,
    pub diagnostics: Option<DiagnosticsPlan>,
    pub forward_returns: Vec<ForwardReturnDefinition>,
    pub ic_decay: bool,
    pub walk_forward: Option<WalkForwardPlan>,
    pub redundancy: Option<RedundancyPlan>,
}

impl ResearchOptions {
    pub(super) fn validate(&mut self) -> Result<(), Error> {
        if self.forward_returns.len() > MAX_CELLS {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        self.forward_returns
            .sort_unstable_by(|a, b| a.target().cmp(b.target()));
        if self
            .forward_returns
            .windows(2)
            .any(|pair| pair[0].target() == pair[1].target())
        {
            return Err(error("RESEARCH_RETURN_DEFINITION"));
        }
        if self.ic_decay {
            let horizons: BTreeSet<_> = self
                .forward_returns
                .iter()
                .map(ForwardReturnDefinition::holding_periods)
                .collect();
            if horizons.len() < 2 || horizons.len() != self.forward_returns.len() {
                return Err(error("RESEARCH_DECAY_HORIZONS"));
            }
        }
        Ok(())
    }

    pub(super) fn check_budget(
        &self,
        instruments: usize,
        periods: usize,
        warmup: usize,
        factors: usize,
        targets: usize,
    ) -> Result<(), Error> {
        if self.forward_returns.len() > targets {
            return Err(error("RESEARCH_RETURN_DEFINITION"));
        }
        let dates = periods - warmup;
        let factor_dates = dates.saturating_mul(factors);
        let returns = self.forward_returns.len();
        let mut work = 0usize;
        let mut cells = periods.saturating_mul(returns);
        if let Some(plan) = &self.diagnostics {
            let cost = diagnostics::diagnostic_cost(
                instruments,
                dates,
                plan.quantiles,
                plan.top_k.len(),
                returns,
            );
            work = cost.work.saturating_mul(factors);
            cells = cells.saturating_add(
                cost.result_slots
                    .saturating_mul(factors)
                    .saturating_add(cost.working_slots),
            );
        }
        if self.ic_decay {
            work = work.saturating_add(
                factor_dates
                    .saturating_mul(instruments)
                    .saturating_mul(returns)
                    .saturating_mul(returns.saturating_add(4)),
            );
            cells = cells.saturating_add(factor_dates.saturating_mul(returns).saturating_mul(12));
        }
        if let Some(walk_forward) = &self.walk_forward {
            walk_forward.check_budget(instruments, periods, factors, targets)?;
        }
        if cells > MAX_CELLS || work > MAX_WINDOW_WORK {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        Ok(())
    }

    pub(super) fn digest(&self, base: &StatisticsPlan) -> String {
        let mut hash = Sha256::new();
        hash.update(b"onlyalpha.research.study-plan.v1\0");
        hash.update((base.slices().len() as u64).to_be_bytes());
        for slice in base.slices() {
            hash.update(slice.start_ns.to_be_bytes());
            hash.update(slice.end_ns.to_be_bytes());
        }
        hash.update((base.pairs().len() as u64).to_be_bytes());
        for (first, second) in base.pairs() {
            feed_text(&mut hash, first);
            feed_text(&mut hash, second);
        }
        feed_text(
            &mut hash,
            self.grid.as_ref().map_or("", ExpectedGrid::digest),
        );
        match &self.diagnostics {
            None => hash.update([0]),
            Some(plan) => {
                hash.update([1]);
                hash.update((plan.quantiles as u64).to_be_bytes());
                hash.update((plan.lag as u64).to_be_bytes());
                hash.update((plan.top_k.len() as u64).to_be_bytes());
                for &k in &plan.top_k {
                    hash.update((k as u64).to_be_bytes());
                }
            }
        }
        hash.update((self.forward_returns.len() as u64).to_be_bytes());
        for definition in &self.forward_returns {
            feed_text(&mut hash, definition.target());
            hash.update(definition.fingerprint());
        }
        hash.update([u8::from(self.ic_decay)]);
        feed_text(
            &mut hash,
            self.walk_forward
                .as_ref()
                .map_or("", WalkForwardPlan::digest),
        );
        match &self.redundancy {
            None => hash.update([0]),
            Some(plan) => {
                hash.update([1]);
                feed_text(&mut hash, &plan.threshold().normalized().to_string());
                hash.update((plan.minimum_pair_periods() as u64).to_be_bytes());
                hash.update((plan.factors().len() as u64).to_be_bytes());
                for factor in plan.factors() {
                    feed_text(&mut hash, factor);
                }
            }
        }
        input::finish_digest(hash)
    }
}

/// 将编译目标的前视界限与统计消费的目标列绑定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetDependencyEvidence {
    snapshot: String,
    panel_digest: String,
    axis_digest: String,
    binding: SeriesBinding,
    max_lookahead: usize,
}

impl TargetDependencyEvidence {
    pub fn new(target: TargetSeriesRef<'_>, expression: &TargetExpr) -> Result<Self, Error> {
        if target.0.fingerprint != expression.fingerprint() {
            return Err(error("RESEARCH_STATISTICS_BINDING"));
        }
        let axis = target.0.axis;
        axis.validate()?;
        let binding = input::bind(axis, std::iter::once(target.0))?
            .pop()
            .expect("已绑定唯一目标");
        Ok(Self {
            snapshot: axis.snapshot.to_owned(),
            panel_digest: axis.content_digest.to_owned(),
            axis_digest: panel_axis_digest(axis),
            binding,
            max_lookahead: expression.max_lookahead(),
        })
    }

    fn matches(&self, axis: EvaluationAxis<'_>, target: &SeriesBinding) -> bool {
        self.snapshot == axis.snapshot
            && self.panel_digest == axis.content_digest
            && self.axis_digest == panel_axis_digest(axis)
            && &self.binding == target
    }
}

/// 由求值和样本保护边界传递的统计来源证据。
#[derive(Clone, Copy, Debug, Default)]
pub struct ResearchEvaluationEvidence<'a> {
    pub target_dependencies: &'a [TargetDependencyEvidence],
    pub forward_returns: &'a [ForwardReturnEvidence],
    pub folds: &'a [FoldEvidence],
    pub family_digest: Option<&'a str>,
    pub evaluation_run: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReturnComparison {
    pub factor_index: usize,
    pub target_index: usize,
    pub metrics: ReturnDiagnostics,
}

/// 收益偏移使用的时间坐标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardReturnBasis {
    ObservedPanelRows,
    ExpectedGridPeriods,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchDiagnostics {
    pub statistics_plan_digest: String,
    pub grid: Option<ExpectedGrid>,
    pub factors: Vec<FactorDiagnostics>,
    pub returns: Vec<ReturnComparison>,
    pub ic_decay: Vec<IcDecayReport>,
    pub walk_forward: Option<WalkForwardReport>,
    pub redundancy: Option<RedundancyReport>,
    pub forward_returns: Vec<ForwardReturnDefinition>,
    pub family_digest: Option<String>,
}

impl ResearchDiagnostics {
    pub fn forward_return_basis(&self) -> ForwardReturnBasis {
        if self.grid.is_some() {
            ForwardReturnBasis::ExpectedGridPeriods
        } else {
            ForwardReturnBasis::ObservedPanelRows
        }
    }
}

pub(super) struct ResearchBindings<'a> {
    pub factors: &'a [SeriesBinding],
    pub targets: &'a [SeriesBinding],
    pub pairs: &'a [FactorPairComparison],
}

pub(super) fn evaluate_research(
    input: EvaluationInput<'_>,
    plan: &StatisticsPlan,
    selection: Option<&[Vec<bool>]>,
    selection_digest: Option<&str>,
    evidence: ResearchEvaluationEvidence<'_>,
    ResearchBindings {
        factors,
        targets,
        pairs,
    }: ResearchBindings<'_>,
) -> Result<ResearchDiagnostics, Error> {
    let options = plan.research_options();
    let axis = input.axis;
    if evidence
        .family_digest
        .is_some_and(|value| !input::fingerprint(value))
        || evidence
            .evaluation_run
            .is_some_and(|value| !input::fingerprint(value))
        || evidence.target_dependencies.len() > targets.len()
        || (options.walk_forward.is_none()
            && (!evidence.folds.is_empty() || evidence.evaluation_run.is_some()))
    {
        return Err(error("RESEARCH_STATISTICS_BINDING"));
    }
    let digest = plan.digest();
    let grid = options
        .grid
        .as_ref()
        .map(|grid| grid.bind(axis))
        .transpose()?;
    let target_indices: BTreeMap<_, _> = targets
        .iter()
        .enumerate()
        .map(|(i, binding)| (binding.name.as_str(), i))
        .collect();
    let lookup = |name: &str| {
        target_indices
            .get(name)
            .copied()
            .ok_or_else(|| error("RESEARCH_RETURN_DEFINITION"))
    };
    let mut dependencies = vec![FoldTargetDependency::default(); targets.len()];
    for dependency in evidence.target_dependencies {
        let index = lookup(&dependency.binding.name)?;
        if !dependency.matches(axis, &targets[index]) || dependencies[index].max_lookahead.is_some()
        {
            return Err(error("RESEARCH_STATISTICS_BINDING"));
        }
        dependencies[index].max_lookahead = Some(dependency.max_lookahead);
    }
    if options.forward_returns.len() != evidence.forward_returns.len() {
        return Err(error("RESEARCH_RETURN_EVIDENCE"));
    }
    let mut proofs = BTreeMap::new();
    for proof in evidence.forward_returns {
        if proofs
            .insert(proof.binding().name.as_str(), proof)
            .is_some()
        {
            return Err(error("RESEARCH_RETURN_EVIDENCE"));
        }
    }
    let return_targets = options
        .forward_returns
        .iter()
        .map(|definition| {
            let index = lookup(definition.target())?;
            if !proofs
                .get(definition.target())
                .is_some_and(|proof| proof.matches(axis, definition, &targets[index]))
            {
                return Err(error("RESEARCH_RETURN_EVIDENCE"));
            }
            let availability = grid
                .as_ref()
                .map(|grid| grid.horizon_rows(definition.entry_offset(), definition.exit_offset()));
            Ok((index, definition, availability))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    for (index, definition, mask) in &return_targets {
        let dependency = &mut dependencies[*index];
        if dependency
            .max_lookahead
            .is_some_and(|steps| steps != definition.exit_offset())
        {
            return Err(error("RESEARCH_RETURN_EVIDENCE"));
        }
        dependency.max_lookahead = Some(definition.exit_offset());
        dependency.horizon_rows = mask.as_deref();
    }

    let mut factor_reports = Vec::new();
    let mut returns = Vec::new();
    if let Some(settings) = &options.diagnostics {
        let predecessors = grid.as_ref().map_or_else(
            || vec![PriorObservation::GridUnavailable; axis.timestamps.len()],
            |grid| grid.predecessors(settings.lag()),
        );
        let diagnostic_targets = return_targets
            .iter()
            .map(|(index, _, mask)| DiagnosticsTarget {
                values: input.targets[*index].0.values,
                available: mask.as_deref(),
            })
            .collect::<Vec<_>>();
        for (factor_index, factor) in input.factors.iter().enumerate() {
            let (diagnostics, return_reports) = diagnostics::evaluate_diagnostics(
                factor.0,
                selection,
                settings.quantiles(),
                settings.top_k(),
                input.minimum_observations,
                &predecessors,
                &diagnostic_targets,
            )?;
            factor_reports.push(diagnostics);
            returns.extend(return_targets.iter().zip(return_reports).map(
                |((target_index, _, _), metrics)| ReturnComparison {
                    factor_index,
                    target_index: *target_index,
                    metrics,
                },
            ));
        }
    }
    let mut decay_reports = Vec::new();
    if options.ic_decay {
        let mut targets = return_targets
            .iter()
            .map(|(index, definition, mask)| decay::DecayTarget {
                index: *index,
                holding_periods: definition.holding_periods(),
                horizon_rows: mask.as_deref(),
            })
            .collect::<Vec<_>>();
        targets.sort_unstable_by_key(|target| target.holding_periods);
        decay_reports = decay::evaluate_decay(input, selection, &targets)?;
    }
    let redundancy = options
        .redundancy
        .as_ref()
        .map(|settings| redundancy::cluster(settings, factors, pairs))
        .transpose()?;
    let walk_forward = options
        .walk_forward
        .as_ref()
        .map(|settings| {
            folds::evaluate_walk_forward(
                &input,
                factors,
                targets,
                selection,
                settings,
                FoldEvaluationContext {
                    targets: &dependencies,
                    evidence: evidence.folds,
                    statistics_plan_digest: &digest,
                    family_digest: evidence.family_digest,
                    selection_digest,
                    evaluation_run: evidence.evaluation_run,
                },
            )
        })
        .transpose()?;
    Ok(ResearchDiagnostics {
        statistics_plan_digest: digest,
        grid: options.grid.clone(),
        factors: factor_reports,
        returns,
        ic_decay: decay_reports,
        walk_forward,
        redundancy,
        forward_returns: options.forward_returns.clone(),
        family_digest: evidence.family_digest.map(str::to_owned),
    })
}
