use super::{
    Cell, Decimal, Error, FoldConfirmation, InferenceMethod, InferencePlan, InferenceResult,
    InferenceStatus, TimeSlice, error, grid::valid_interval, input, math,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const MAX_HYPOTHESES: usize = 100_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResearchMeasure {
    PearsonIc,
    RankIc,
    QuantileReturn { quantile: usize, count: usize },
    LongShortSpread { count: usize },
    FactorWeightedReturn,
    IncrementalIc { baseline_fingerprint: String },
    IncrementalRankIc { baseline_fingerprint: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestWindow {
    FullSample,
    EvaluationFold(usize),
}

impl ResearchMeasure {
    pub(super) fn baseline_fingerprint(&self) -> Option<&str> {
        match self {
            Self::IncrementalIc {
                baseline_fingerprint,
            }
            | Self::IncrementalRankIc {
                baseline_fingerprint,
            } => Some(baseline_fingerprint),
            _ => None,
        }
    }
}

/// 冻结列内容的实际摘要，与表达式或预测版本标识独立。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HypothesisInputs {
    pub factor_values_digest: String,
    pub target_values_digest: String,
    pub baseline_values_digest: Option<String>,
}

impl HypothesisInputs {
    fn feed(&self, hash: &mut Sha256) {
        feed_text(hash, &self.factor_values_digest);
        feed_text(hash, &self.target_values_digest);
        feed_text(
            hash,
            self.baseline_values_digest.as_deref().unwrap_or_default(),
        );
    }
}

/// 推断使用的重叠周期来源。普通标签只消费调用方在假设里冻结的声明。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HypothesisOverlapSource {
    Unknown,
    Declared {
        periods: usize,
    },
    VerifiedForwardReturn {
        periods: usize,
        declaration: Option<usize>,
    },
}

impl HypothesisOverlapSource {
    pub(super) fn periods(self) -> Option<usize> {
        match self {
            Self::Unknown => None,
            Self::Declared { periods } | Self::VerifiedForwardReturn { periods, .. } => {
                Some(periods)
            }
        }
    }

    fn matches_declaration(self, expected: Option<usize>) -> bool {
        match self {
            Self::Unknown => expected.is_none(),
            Self::Declared { periods } => expected == Some(periods),
            Self::VerifiedForwardReturn {
                periods,
                declaration,
            } => {
                periods > 0
                    && expected == declaration
                    && declaration.is_none_or(|value| value == periods)
            }
        }
    }

    fn feed(self, hash: &mut Sha256) {
        match self {
            Self::Unknown => hash.update([0]),
            Self::Declared { periods } => {
                hash.update([1]);
                hash.update((periods as u64).to_be_bytes());
            }
            Self::VerifiedForwardReturn {
                periods,
                declaration,
            } => {
                hash.update([2]);
                hash.update((periods as u64).to_be_bytes());
                hash.update((declaration.unwrap_or(0) as u64).to_be_bytes());
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchHypothesis {
    pub id: String,
    pub statistics_plan_digest: String,
    pub snapshot: String,
    pub panel_digest: String,
    pub selection_digest: Option<String>,
    pub minimum_cross_section: usize,
    pub factor_fingerprint: String,
    pub target_fingerprint: String,
    pub measure: ResearchMeasure,
    pub window: TestWindow,
    pub sample_window: TimeSlice,
    pub inputs: HypothesisInputs,
    pub declared_overlap_periods: Option<usize>,
    pub inference: InferencePlan,
}

impl ResearchHypothesis {
    pub(super) fn validate(&self) -> Result<(), Error> {
        if !input::valid_name(&self.id)
            || self.minimum_cross_section < 2
            || !valid_interval(&self.sample_window)
            || self.declared_overlap_periods == Some(0)
            || [
                &self.statistics_plan_digest,
                &self.snapshot,
                &self.panel_digest,
                &self.factor_fingerprint,
                &self.target_fingerprint,
                &self.inputs.factor_values_digest,
                &self.inputs.target_values_digest,
            ]
            .into_iter()
            .any(|value| !input::fingerprint(value))
            || self
                .selection_digest
                .as_deref()
                .is_some_and(|value| !input::fingerprint(value))
        {
            return Err(error("RESEARCH_HYPOTHESIS_BINDING"));
        }
        if self.inputs.baseline_values_digest.is_some()
            != self.measure.baseline_fingerprint().is_some()
            || self
                .inputs
                .baseline_values_digest
                .as_deref()
                .is_some_and(|value| !input::fingerprint(value))
        {
            return Err(error("RESEARCH_HYPOTHESIS_BINDING"));
        }
        match &self.measure {
            ResearchMeasure::QuantileReturn { quantile, count }
                if *count < 2 || *quantile == 0 || quantile > count =>
            {
                return Err(error("RESEARCH_HYPOTHESIS_MEASURE"));
            }
            ResearchMeasure::LongShortSpread { count } if *count < 2 => {
                return Err(error("RESEARCH_HYPOTHESIS_MEASURE"));
            }
            ResearchMeasure::IncrementalIc {
                baseline_fingerprint,
            }
            | ResearchMeasure::IncrementalRankIc {
                baseline_fingerprint,
            } if !input::fingerprint(baseline_fingerprint)
                || baseline_fingerprint == &self.factor_fingerprint
                || self.window == TestWindow::FullSample =>
            {
                return Err(error("RESEARCH_HYPOTHESIS_MEASURE"));
            }
            _ => {}
        }
        self.inference.validate()
    }

    /// 由统计对象及样本范围定义。显示名称、描述分期和样本入口只用于定位。
    fn subject_digest(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(b"onlyalpha.research.hypothesis-subject.v2\0");
        hash.update(&self.snapshot);
        hash.update(&self.panel_digest);
        feed_text(
            &mut hash,
            self.selection_digest.as_deref().unwrap_or_default(),
        );
        // 分层收益与价差只以分层数限制成员数，其他指标消费截面最低样本数。
        if !matches!(
            self.measure,
            ResearchMeasure::QuantileReturn { .. } | ResearchMeasure::LongShortSpread { .. }
        ) {
            hash.update((self.minimum_cross_section as u64).to_be_bytes());
        }
        hash.update(&self.factor_fingerprint);
        hash.update(&self.target_fingerprint);
        let measure = match &self.measure {
            ResearchMeasure::PearsonIc => "pearson-ic",
            ResearchMeasure::RankIc => "rank-ic",
            ResearchMeasure::QuantileReturn { quantile, count } => {
                hash.update((*quantile as u64).to_be_bytes());
                hash.update((*count as u64).to_be_bytes());
                "quantile-return"
            }
            ResearchMeasure::LongShortSpread { count } => {
                hash.update((*count as u64).to_be_bytes());
                "long-short-spread"
            }
            ResearchMeasure::FactorWeightedReturn => "factor-weighted-return",
            ResearchMeasure::IncrementalIc {
                baseline_fingerprint,
            } => {
                hash.update(baseline_fingerprint);
                "incremental-ic"
            }
            ResearchMeasure::IncrementalRankIc {
                baseline_fingerprint,
            } => {
                hash.update(baseline_fingerprint);
                "incremental-rank-ic"
            }
        };
        feed_text(&mut hash, measure);
        hash.update(self.sample_window.start_ns.to_be_bytes());
        hash.update(self.sample_window.end_ns.to_be_bytes());
        feed_text(
            &mut hash,
            &self.inference.null_mean.normalized().to_string(),
        );
        hash.update([self.inference.alternative as u8]);
        input::finish_digest(hash)
    }

    fn feed_binding(&self, hash: &mut Sha256) {
        feed_text(hash, &self.subject_digest());
        feed_text(hash, &self.statistics_plan_digest);
        hash.update((self.minimum_cross_section as u64).to_be_bytes());
        match self.window {
            TestWindow::FullSample => hash.update([0]),
            TestWindow::EvaluationFold(index) => {
                hash.update([1]);
                hash.update((index as u64).to_be_bytes());
            }
        }
        hash.update((self.declared_overlap_periods.unwrap_or(0) as u64).to_be_bytes());
    }

    pub(super) fn input_digest(
        &self,
        inputs: &HypothesisInputs,
        grid_digest: Option<&str>,
        aligned_series_digest: Option<&str>,
        overlap: HypothesisOverlapSource,
    ) -> String {
        let mut hash = Sha256::new();
        hash.update(b"onlyalpha.research.inference-input.v1\0");
        self.feed_binding(&mut hash);
        inputs.feed(&mut hash);
        feed_text(&mut hash, grid_digest.unwrap_or_default());
        feed_text(&mut hash, aligned_series_digest.unwrap_or_default());
        overlap.feed(&mut hash);
        input::finish_digest(hash)
    }
}

pub(super) fn feed_text(hash: &mut Sha256, value: &str) {
    hash.update((value.len() as u64).to_be_bytes());
    hash.update(value);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MultipleTestingMethod {
    Bonferroni,
    Holm,
    BenjaminiHochberg,
    BenjaminiYekutieli,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FamilyDependence {
    Unrestricted,
    Independent,
    PositiveRegressionDependence,
}

/// 统计报告验证了声明家族内的成员，历史搜索覆盖由来源方声明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchCoverage {
    DeclaredFamilyOnly,
    DeclaredComplete { registration_fingerprint: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestFamilyPlan {
    hypotheses: Vec<ResearchHypothesis>,
    primary: MultipleTestingMethod,
    sensitivity: Vec<MultipleTestingMethod>,
    dependence: FamilyDependence,
    alpha: Decimal,
    coverage: SearchCoverage,
    digest: String,
}

impl TestFamilyPlan {
    pub fn new(
        mut hypotheses: Vec<ResearchHypothesis>,
        primary: MultipleTestingMethod,
        mut sensitivity: Vec<MultipleTestingMethod>,
        dependence: FamilyDependence,
        alpha: Decimal,
        coverage: SearchCoverage,
    ) -> Result<Self, Error> {
        if hypotheses.len() > MAX_HYPOTHESES {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        let Some(first) = hypotheses.first() else {
            return Err(error("RESEARCH_HYPOTHESIS_FAMILY"));
        };
        if alpha <= Decimal::from(0)
            || alpha >= Decimal::from(1)
            || alpha.digits() > 38
            || alpha.as_bigint_and_scale().1.unsigned_abs() > 300
            || (primary == MultipleTestingMethod::BenjaminiHochberg
                && dependence == FamilyDependence::Unrestricted)
            || sensitivity.len() > 3
        {
            return Err(error("RESEARCH_HYPOTHESIS_FAMILY"));
        }
        let mut subject_ids = BTreeSet::new();
        for hypothesis in &hypotheses {
            hypothesis.validate()?;
            if std::mem::discriminant(&hypothesis.inference.method)
                != std::mem::discriminant(&first.inference.method)
                || hypothesis.inference.alpha != alpha
                || !subject_ids.insert(hypothesis.subject_digest())
            {
                return Err(error("RESEARCH_HYPOTHESIS_FAMILY"));
            }
        }
        hypotheses.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        sensitivity.sort_unstable();
        if hypotheses.windows(2).any(|pair| pair[0].id == pair[1].id)
            || sensitivity.windows(2).any(|pair| pair[0] == pair[1])
            || sensitivity.contains(&primary)
        {
            return Err(error("RESEARCH_HYPOTHESIS_FAMILY"));
        }
        let mut hash = Sha256::new();
        hash.update(b"onlyalpha.research.test-family.v2\0");
        hash.update([primary as u8, dependence as u8]);
        hash.update([sensitivity.len() as u8]);
        for method in &sensitivity {
            hash.update([*method as u8]);
        }
        feed_text(&mut hash, &alpha.normalized().to_string());
        match &coverage {
            SearchCoverage::DeclaredFamilyOnly => hash.update([0]),
            SearchCoverage::DeclaredComplete {
                registration_fingerprint,
            } => {
                if !input::fingerprint(registration_fingerprint) {
                    return Err(error("RESEARCH_HYPOTHESIS_FAMILY"));
                }
                hash.update([1]);
                hash.update(registration_fingerprint);
            }
        }
        for hypothesis in &hypotheses {
            feed_text(&mut hash, &hypothesis.id);
            hypothesis.feed_binding(&mut hash);
            hypothesis.inputs.feed(&mut hash);
            hash.update((hypothesis.inference.minimum_observations as u64).to_be_bytes());
            feed_text(&mut hash, &hypothesis.inference.dependence_assumption);
            match &hypothesis.inference.method {
                InferenceMethod::NeweyWest { lag } => {
                    hash.update([0]);
                    hash.update((*lag as u64).to_be_bytes());
                }
                InferenceMethod::MovingBlockBootstrap {
                    block_length,
                    replicates,
                    seed,
                } => {
                    hash.update([1]);
                    hash.update((*block_length as u64).to_be_bytes());
                    hash.update((*replicates as u64).to_be_bytes());
                    hash.update(seed);
                }
            }
        }
        Ok(Self {
            hypotheses,
            primary,
            sensitivity,
            dependence,
            alpha,
            coverage,
            digest: input::finish_digest(hash),
        })
    }

    pub fn hypotheses(&self) -> &[ResearchHypothesis] {
        &self.hypotheses
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn evaluate(&self, evidence: &[InferenceEvidence]) -> Result<TestFamilyReport, Error> {
        if evidence.len() != self.hypotheses.len() {
            return Err(error("RESEARCH_HYPOTHESIS_FAMILY_MEMBERSHIP"));
        }
        let unit = Decimal::from(1);
        let zero = Decimal::from(0);
        let mut members: Vec<_> = evidence.iter().collect();
        members.sort_unstable_by(|a, b| a.hypothesis.id.cmp(&b.hypothesis.id));
        let mut p_values = Vec::with_capacity(members.len());
        let mut input_hash = Sha256::new();
        input_hash.update(b"onlyalpha.research.family-inputs.v1\0");
        feed_text(&mut input_hash, self.digest());
        for (evidence, planned) in members.iter().zip(&self.hypotheses) {
            let raw = evidence.result.p_value.as_ref();
            if &evidence.hypothesis != planned
                || evidence.family_digest.as_deref() != Some(self.digest())
                || evidence.inputs != planned.inputs
                || evidence.result.plan != planned.inference
                || !evidence
                    .overlap_source
                    .matches_declaration(planned.declared_overlap_periods)
                || evidence.result.overlap_periods != evidence.overlap_source.periods()
                || evidence.grid_digest.is_some() != evidence.aligned_series_digest.is_some()
                || (evidence.result.status == InferenceStatus::GridUnavailable)
                    != evidence.grid_digest.is_none()
                || evidence.input_digest
                    != planned.input_digest(
                        &evidence.inputs,
                        evidence.grid_digest.as_deref(),
                        evidence.aligned_series_digest.as_deref(),
                        evidence.overlap_source,
                    )
                || (evidence.result.status == InferenceStatus::Valid) != raw.is_some()
                || raw.is_some_and(|value| value < &zero || value > &unit)
            {
                return Err(error("RESEARCH_HYPOTHESIS_FAMILY_MEMBERSHIP"));
            }
            p_values.push(raw.cloned().unwrap_or_else(|| unit.clone()));
            feed_text(&mut input_hash, &planned.id);
            feed_text(&mut input_hash, &evidence.input_digest);
        }
        let mut order: Vec<_> = (0..members.len()).collect();
        order.sort_unstable_by(|&a, &b| p_values[a].cmp(&p_values[b]).then(a.cmp(&b)));
        let primary = adjusted(&p_values, &order, self.primary)?;
        let count = Decimal::from(p_values.len() as u64);
        let first_scale = if self.primary == MultipleTestingMethod::BenjaminiYekutieli {
            count * harmonic_number(p_values.len())?
        } else {
            count
        };
        let primary_first_threshold = math::divide(&self.alpha, &first_scale)?;
        let sensitivity = self
            .sensitivity
            .iter()
            .map(|&method| adjusted(&p_values, &order, method).map(|values| (method, values)))
            .collect::<Result<Vec<_>, _>>()?;
        let hypotheses = members
            .into_iter()
            .enumerate()
            .map(|(index, evidence)| {
                let tested = evidence.result.p_value.is_some();
                let primary_p = &primary[index];
                TestFamilyMember {
                    id: evidence.hypothesis.id.clone(),
                    inputs: evidence.inputs.clone(),
                    input_digest: evidence.input_digest.clone(),
                    overlap_source: evidence.overlap_source,
                    inference: evidence.result.clone(),
                    confirmation: evidence.confirmation,
                    bootstrap_reaches_first_threshold: evidence.result.bootstrap.as_ref().map(
                        |diagnostics| diagnostics.p_value_resolution <= primary_first_threshold,
                    ),
                    adjusted_p: tested.then(|| primary_p.clone()),
                    reject_null: tested.then(|| primary_p <= &self.alpha),
                    sensitivity: sensitivity
                        .iter()
                        .map(|(method, values)| (*method, tested.then(|| values[index].clone())))
                        .collect(),
                }
            })
            .collect();
        Ok(TestFamilyReport {
            family_digest: self.digest.clone(),
            input_digest: input::finish_digest(input_hash),
            alpha: self.alpha.clone(),
            primary_first_threshold,
            method: self.primary,
            dependence: self.dependence,
            coverage: self.coverage.clone(),
            hypotheses,
        })
    }
}

/// 仅由统计报告对已绑定的逐期估计生成。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceEvidence {
    pub(super) hypothesis: ResearchHypothesis,
    pub(super) family_digest: Option<String>,
    pub(super) inputs: HypothesisInputs,
    pub(super) grid_digest: Option<String>,
    pub(super) aligned_series_digest: Option<String>,
    pub(super) overlap_source: HypothesisOverlapSource,
    pub(super) input_digest: String,
    pub(super) result: InferenceResult,
    pub(super) confirmation: Option<FoldConfirmation>,
}

impl InferenceEvidence {
    pub fn hypothesis(&self) -> &ResearchHypothesis {
        &self.hypothesis
    }

    pub fn inputs(&self) -> &HypothesisInputs {
        &self.inputs
    }

    pub fn input_digest(&self) -> &str {
        &self.input_digest
    }

    pub fn overlap_source(&self) -> HypothesisOverlapSource {
        self.overlap_source
    }

    pub fn result(&self) -> &InferenceResult {
        &self.result
    }

    pub fn confirmation(&self) -> Option<FoldConfirmation> {
        self.confirmation
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestFamilyMember {
    pub id: String,
    pub inputs: HypothesisInputs,
    pub input_digest: String,
    pub overlap_source: HypothesisOverlapSource,
    pub inference: InferenceResult,
    pub confirmation: Option<FoldConfirmation>,
    /// Bootstrap 的最小可报 p 值是否能达到主方法的首个拒绝阈值。
    pub bootstrap_reaches_first_threshold: Option<bool>,
    pub adjusted_p: Cell,
    pub reject_null: Option<bool>,
    pub sensitivity: Vec<(MultipleTestingMethod, Cell)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestFamilyReport {
    pub family_digest: String,
    pub input_digest: String,
    pub alpha: Decimal,
    pub primary_first_threshold: Decimal,
    pub method: MultipleTestingMethod,
    pub dependence: FamilyDependence,
    pub coverage: SearchCoverage,
    pub hypotheses: Vec<TestFamilyMember>,
}

fn adjusted(
    p_values: &[Decimal],
    order: &[usize],
    method: MultipleTestingMethod,
) -> Result<Vec<Decimal>, Error> {
    let one = Decimal::from(1);
    let n = p_values.len();
    let mut output = vec![one.clone(); n];
    match method {
        MultipleTestingMethod::Bonferroni => {
            for (index, p) in p_values.iter().enumerate() {
                output[index] = (p * Decimal::from(n as u64)).min(one.clone());
            }
        }
        MultipleTestingMethod::Holm => {
            let mut running = Decimal::from(0);
            for (position, &index) in order.iter().enumerate() {
                let value =
                    (&p_values[index] * Decimal::from((n - position) as u64)).min(one.clone());
                running = running.max(value);
                output[index] = running.clone();
            }
        }
        MultipleTestingMethod::BenjaminiHochberg | MultipleTestingMethod::BenjaminiYekutieli => {
            let mut numerator_scale = Decimal::from(n as u64);
            if method == MultipleTestingMethod::BenjaminiYekutieli {
                numerator_scale = math::context().multiply(&numerator_scale, &harmonic_number(n)?);
            }
            let mut running = one;
            for (position, &index) in order.iter().enumerate().rev() {
                let numerator = &p_values[index] * &numerator_scale;
                running = running.min(math::divide(
                    &numerator,
                    &Decimal::from((position + 1) as u64),
                )?);
                output[index] = running.clone();
            }
        }
    }
    Ok(output)
}

fn harmonic_number(n: usize) -> Result<Decimal, Error> {
    let one = Decimal::from(1);
    let context = math::context();
    (1..=n).try_fold(Decimal::from(0), |harmonic, rank| {
        let next = math::divide(&one, &Decimal::from(rank as u64))?;
        Ok(context.add_refs(&harmonic, &next))
    })
}

#[cfg(test)]
#[path = "tests/family.rs"]
mod tests;
