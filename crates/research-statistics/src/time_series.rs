//! 单标的时序关联与配对平稳自助法（ADR 0147）。
mod binding;
mod bootstrap;
mod descriptive;

use crate::{Decimal, Error, error, view::decimal_text};
pub use binding::{MAX_ROWS, MAX_WORK, calculation_value};
pub use descriptive::Descriptive;
use serde_json::{Value, json};

pub const METHOD: &str = "ONLYALPHA_TIME_SERIES_ASSOCIATION_V1";
pub const NUMERIC_POLICY: &str = "EXACT_DECIMAL_38_18_INTEGER_MOMENTS_Q12_HALF_EVEN_V1";
pub const RANDOM_STREAM: &str = "SHA256_COUNTER_UNIFORM_V1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Metric {
    Pearson,
    Spearman,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Comparison {
    pub start_ns: i64,
    pub end_ns: i64,
    pub horizon_bars: usize,
    pub metric: Metric,
}

/// 本段计划绑定获准的研究和实际输入，比较族包含所登记的全部区间和指标。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Plan {
    pub dataset: String,
    pub feature_result: String,
    pub target_result: String,
    pub factor_revision: String,
    pub approved_study: String,
    pub start_ns: i64,
    pub end_ns: i64,
    pub bar_ns: i64,
    pub horizon_bars: usize,
    pub expected_block_length: usize,
    pub replicates: usize,
    pub confidence_bps: u16,
    pub seed: [u8; 32],
    pub family: Vec<Comparison>,
}

/// 闭合柱上的因子值和前瞻收益，均以十进制文本提供，空值与零不同。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Observation {
    pub timestamp_ns: i64,
    pub feature: Option<String>,
    pub target: Option<String>,
}

/// 轴缺口按全段计，缺失值按未跨界的行逐列计。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Diagnostics {
    pub expected_rows: usize,
    pub observed_rows: usize,
    pub boundary_exclusions: usize,
    pub complete_pairs: usize,
    pub missing_feature: usize,
    pub missing_target: usize,
    pub axis_gaps: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Point {
    /// 有符号整数，每个单位为 10^-12。
    EstimateQ12(i64),
    InsufficientPairs,
    ZeroVarianceFeature,
    ZeroVarianceTarget,
    ZeroVarianceBoth,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Interval {
    /// 端点和点估计使用相同的 10^-12 单位。
    Bounds {
        lower_q12: i64,
        upper_q12: i64,
    },
    PointUnavailable,
    InsufficientPairs,
    InsufficientBlocks,
    MissingGrid,
    MissingPairs,
    TailResolution,
    DegenerateReplicates(usize),
    DegenerateDistribution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Estimate {
    pub point: Point,
    pub interval: Interval,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Report {
    plan: Plan,
    plan_digest: String,
    input_digest: String,
    diagnostics: Diagnostics,
    pearson: Estimate,
    spearman: Estimate,
}

impl Report {
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn plan_digest(&self) -> &str {
        &self.plan_digest
    }
    pub fn input_digest(&self) -> &str {
        &self.input_digest
    }
    pub fn diagnostics(&self) -> &Diagnostics {
        &self.diagnostics
    }
    pub fn pearson(&self) -> &Estimate {
        &self.pearson
    }
    pub fn spearman(&self) -> &Estimate {
        &self.spearman
    }
    /// 一个样本段一条记录，含完整配置、两项统计、适用范围和诊断。
    pub fn to_record(&self) -> Value {
        let d = &self.diagnostics;
        json!({
            "plan": self.plan.canonical_record(),
            "plan_digest": self.plan_digest, "input_digest": self.input_digest,
            "pearson": self.pearson.record(), "spearman": self.spearman.record(),
            "diagnostics": {
                "expected_rows": d.expected_rows, "observed_rows": d.observed_rows,
                "boundary_exclusions": d.boundary_exclusions, "complete_pairs": d.complete_pairs,
                "missing_feature": d.missing_feature, "missing_target": d.missing_target,
                "axis_gaps": d.axis_gaps,
            },
            "uncertainty": "PAIRED_STATIONARY_BOOTSTRAP_PERCENTILE",
            "coverage": "APPROXIMATE", "assumptions": ["WEAK_DEPENDENCE", "STATIONARITY", "REGULARITY"],
            "correction": "BONFERRONI",
            "selection_scope": "REGISTERED_FAMILY_ONLY",
            "across_study_selection": "UNCORRECTED",
        })
    }

    /// 用独立重算生成的本报告检查未受信记录；不能单凭记录恢复完成证明。
    pub fn verify_record(&self, record: &Value) -> Result<(), Error> {
        if record != &self.to_record() {
            return Err(error("RESEARCH_TIME_SERIES_RESULT_MISMATCH"));
        }
        Ok(())
    }
}

fn decimal(q12: i64) -> String {
    decimal_text(&Decimal::new(q12.into(), 12))
}

impl Point {
    fn record(self) -> Value {
        match self {
            Point::EstimateQ12(value) => json!({"status":"VALID","decimal_value":decimal(value)}),
            Point::InsufficientPairs => json!({"status":"INSUFFICIENT_PAIRS"}),
            Point::ZeroVarianceFeature => json!({"status":"ZERO_VARIANCE_FEATURE"}),
            Point::ZeroVarianceTarget => json!({"status":"ZERO_VARIANCE_TARGET"}),
            Point::ZeroVarianceBoth => json!({"status":"ZERO_VARIANCE_BOTH"}),
        }
    }
}

impl Estimate {
    fn record(&self) -> Value {
        let point = self.point.record();
        let interval = match self.interval {
            Interval::Bounds {
                lower_q12,
                upper_q12,
            } => json!({
                "status":"AVAILABLE", "lower":decimal(lower_q12), "upper":decimal(upper_q12),
            }),
            Interval::PointUnavailable => json!({"status":"POINT_UNAVAILABLE"}),
            Interval::InsufficientPairs => json!({"status":"INSUFFICIENT_PAIRS"}),
            Interval::InsufficientBlocks => json!({"status":"INSUFFICIENT_BLOCKS"}),
            Interval::MissingGrid => json!({"status":"MISSING_GRID"}),
            Interval::MissingPairs => json!({"status":"MISSING_PAIRS"}),
            Interval::TailResolution => json!({"status":"TAIL_RESOLUTION"}),
            Interval::DegenerateReplicates(count) => json!({
                "status":"DEGENERATE_REPLICATES", "undefined_replicates":count,
            }),
            Interval::DegenerateDistribution => json!({"status":"DEGENERATE_DISTRIBUTION"}),
        };
        json!({"point":point,"interval":interval})
    }
}

impl Plan {
    /// 从原观测核对单段记录。重算点估计及抽样资格，区间只核对状态和规范格式。
    /// 不重新抽样，不生成可发布的完成证明。
    pub fn verify_segment(
        &self,
        observations: &[Observation],
        record: &Value,
    ) -> Result<(), Error> {
        let (plan, expected) = self.canonical()?;
        let data = binding::Sample::read(&plan, expected, observations)?;
        let (_, [p, s], blocked) = bootstrap::original(&plan, &data)?;
        let estimate = |metric: &str, point| -> Result<Estimate, Error> {
            let interval = match blocked {
                Some(reason) => reason,
                None => read_interval(&record[metric]["interval"], plan.replicates)?,
            };
            Ok(Estimate { point, interval })
        };
        let pearson = estimate("pearson", p)?;
        let spearman = estimate("spearman", s)?;
        // 两项共用配对样本，原值与中秩在同一次抽样中同时零方差。分布退化则各自判定。
        let undefined_replicates = |interval| match interval {
            Interval::DegenerateReplicates(count) => count,
            _ => 0,
        };
        if undefined_replicates(pearson.interval) != undefined_replicates(spearman.interval) {
            return Err(error("RESEARCH_TIME_SERIES_RESULT_MISMATCH"));
        }
        Report {
            plan_digest: plan.canonical_digest(),
            plan,
            input_digest: data.input_digest,
            diagnostics: data.diagnostics,
            pearson,
            spearman,
        }
        .verify_record(record)
    }
}

// 只有满足抽样前提的原样本才允许以下三个结果。外层按规范记录逐字段比对。
fn read_interval(value: &Value, replicates: usize) -> Result<Interval, Error> {
    let invalid = || error("RESEARCH_TIME_SERIES_RESULT_MISMATCH");
    let bound = |v: &Value| {
        let raw = binding::scaled(v.as_str().ok_or_else(invalid)?)?;
        if raw.abs() > 1_000_000_000_000_000_000 || raw % 1_000_000 != 0 {
            return Err(invalid());
        }
        Ok((raw / 1_000_000) as i64)
    };
    match value["status"].as_str() {
        Some("AVAILABLE") => {
            let lower_q12 = bound(&value["lower"])?;
            let upper_q12 = bound(&value["upper"])?;
            if lower_q12 > upper_q12 {
                return Err(invalid());
            }
            Ok(Interval::Bounds {
                lower_q12,
                upper_q12,
            })
        }
        Some("DEGENERATE_REPLICATES") => {
            let count = value["undefined_replicates"]
                .as_u64()
                .filter(|n| (1..=replicates as u64).contains(n))
                .ok_or_else(invalid)?;
            Ok(Interval::DegenerateReplicates(count as usize))
        }
        Some("DEGENERATE_DISTRIBUTION") => Ok(Interval::DegenerateDistribution),
        _ => Err(invalid()),
    }
}

/// 仅评估给定区间，预热输入在上游求值，未观测时点保持为缺口。
pub fn evaluate(plan: &Plan, observations: &[Observation]) -> Result<Report, Error> {
    let (plan, expected) = plan.canonical()?;
    let data = binding::Sample::read(&plan, expected, observations)?;
    let [pearson, spearman] = bootstrap::estimates(&plan, &data)?;
    Ok(Report {
        plan_digest: plan.canonical_digest(),
        plan,
        input_digest: data.input_digest,
        diagnostics: data.diagnostics,
        pearson,
        spearman,
    })
}

#[cfg(test)]
#[path = "tests/time_series.rs"]
mod tests;
