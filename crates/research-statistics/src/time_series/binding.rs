//! 先核对计划、观测和值域，再把规范输入交给时序估计器。
use super::{
    Comparison, Diagnostics, Interval, METHOD, Metric, NUMERIC_POLICY, Observation, Plan,
    RANDOM_STREAM,
};
use crate::{
    Decimal, Error, error,
    input::{fingerprint, finish_digest},
    view::decimal_text,
};
use onlyalpha_operators::algebra::{MAX_INPUT_DIGITS, MAX_INPUT_SCALE};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write;

/// 单个统计区间最多容纳的网格行数。预热行不属于统计区间。
pub const MAX_ROWS: usize = 16_384;
/// 每个统计区间的网格行数与重采样次数的乘积上限。
pub const MAX_WORK: usize = 8_388_608;

fn grid_rows(start: i64, end: i64, bar: i64, horizon: usize) -> Result<usize, Error> {
    let width = end.abs_diff(start);
    if start >= end || bar <= 0 || !width.is_multiple_of(bar as u64) {
        return Err(error("RESEARCH_STATISTICS_INTERVAL"));
    }
    let rows = width / bar as u64;
    if rows > MAX_ROWS as u64 {
        return Err(error("RESEARCH_RESOURCE_BUDGET"));
    }
    if !(1..rows as usize).contains(&horizon) {
        return Err(error("RESEARCH_PLAN_INVALID"));
    }
    Ok(rows as usize)
}

impl Metric {
    fn name(self) -> &'static str {
        match self {
            Self::Pearson => "PEARSON",
            Self::Spearman => "SPEARMAN",
        }
    }
}

impl Plan {
    fn bindings(&self) -> [&str; 5] {
        [
            &self.dataset,
            &self.feature_result,
            &self.target_result,
            &self.factor_revision,
            &self.approved_study,
        ]
    }

    /// 只检查本次计划的格式、关联和上界。上游负责证明来源及试验族完整性。
    pub fn validate(&self) -> Result<(), Error> {
        self.canonical().map(|_| ())
    }

    pub(super) fn canonical(&self) -> Result<(Self, usize), Error> {
        if !self.bindings().into_iter().all(fingerprint) {
            return Err(error("RESEARCH_STATISTICS_BINDING"));
        }
        let rows = grid_rows(self.start_ns, self.end_ns, self.bar_ns, self.horizon_bars)?;
        if self.expected_block_length <= self.horizon_bars
            || !(400..=8192).contains(&self.replicates)
            || !(8000..=9900).contains(&self.confidence_bps)
        {
            return Err(error("RESEARCH_PLAN_INVALID"));
        }
        if self.family.len() > 32 || rows * self.replicates > MAX_WORK {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        let mut plan = self.clone();
        plan.family.sort_unstable();
        for c in &plan.family {
            grid_rows(c.start_ns, c.end_ns, self.bar_ns, c.horizon_bars)?;
        }
        if plan.family.windows(2).any(|p| p[0] == p[1])
            || [Metric::Pearson, Metric::Spearman].iter().any(|&metric| {
                !plan.family.contains(&Comparison {
                    start_ns: self.start_ns,
                    end_ns: self.end_ns,
                    horizon_bars: self.horizon_bars,
                    metric,
                })
            })
        {
            return Err(error("RESEARCH_TIME_SERIES_FAMILY"));
        }
        Ok((plan, rows))
    }

    pub fn digest(&self) -> Result<String, Error> {
        Ok(self.canonical()?.0.canonical_digest())
    }

    pub(super) fn canonical_digest(&self) -> String {
        let mut hash = Sha256::new();
        for version in [METHOD, NUMERIC_POLICY, RANDOM_STREAM] {
            hash.update(version);
            hash.update([0]);
        }
        for digest in self.bindings() {
            hash.update(digest);
        }
        for t in [self.start_ns, self.end_ns, self.bar_ns] {
            hash.update(t.to_be_bytes());
        }
        for n in [
            self.horizon_bars,
            self.expected_block_length,
            self.replicates,
        ] {
            hash.update((n as u64).to_be_bytes());
        }
        hash.update(self.confidence_bps.to_be_bytes());
        hash.update(self.seed);
        hash.update((self.family.len() as u64).to_be_bytes());
        for c in &self.family {
            hash.update(c.start_ns.to_be_bytes());
            hash.update(c.end_ns.to_be_bytes());
            hash.update((c.horizon_bars as u64).to_be_bytes());
            hash.update(c.metric.name());
        }
        finish_digest(hash)
    }

    pub fn to_record(&self) -> Result<Value, Error> {
        Ok(self.canonical()?.0.canonical_record())
    }

    pub(super) fn canonical_record(&self) -> Value {
        let mut seed = String::with_capacity(64);
        for byte in self.seed {
            write!(seed, "{byte:02x}").expect("写入 String 不会失败");
        }
        let family: Vec<_> = self
            .family
            .iter()
            .map(|c| {
                json!({
                    "start_ns": c.start_ns, "end_ns": c.end_ns, "horizon_bars": c.horizon_bars,
                    "metric": c.metric.name(),
                })
            })
            .collect();
        json!({
            "method": METHOD, "numeric_policy": NUMERIC_POLICY, "random_stream": RANDOM_STREAM,
            "dataset": self.dataset, "feature_result": self.feature_result,
            "target_result": self.target_result, "factor_revision": self.factor_revision,
            "approved_study": self.approved_study,
            "start_ns": self.start_ns, "end_ns": self.end_ns, "bar_ns": self.bar_ns,
            "horizon_bars": self.horizon_bars, "expected_block_length": self.expected_block_length,
            "replicates": self.replicates, "confidence_bps": self.confidence_bps,
            "seed": seed, "family": family,
        })
    }
}

fn invalid_number() -> Error {
    error("RESEARCH_TIME_SERIES_NUMBER")
}

/// 限定输入格式后按 10^-18 统一编码，38 位系数小于 i128::MAX。
pub(super) fn scaled(text: &str) -> Result<i128, Error> {
    if text.len() > 40 {
        return Err(invalid_number());
    }
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (integer, fraction) = match unsigned.split_once('.') {
        Some((_, "")) => return Err(invalid_number()),
        Some(parts) => parts,
        None => (unsigned, ""),
    };
    if integer.is_empty() || integer.len() > 20 || fraction.len() > 18 {
        return Err(invalid_number());
    }
    let mut coefficient = 0i128;
    for digit in integer.bytes().chain(fraction.bytes()) {
        if !digit.is_ascii_digit() {
            return Err(invalid_number());
        }
        coefficient = coefficient * 10 + i128::from(digit - b'0');
    }
    coefficient *= 10i128.pow(18 - fraction.len() as u32);
    Ok(if text.starts_with('-') {
        -coefficient
    } else {
        coefficient
    })
}

/// 无损转换已求值的 Decimal。生成普通十进制文本前先限制指数和系数。
pub fn calculation_value(value: &Decimal) -> Result<String, Error> {
    if value.as_bigint_and_scale().1.unsigned_abs() > MAX_INPUT_SCALE as u64
        || value.digits() > MAX_INPUT_DIGITS
    {
        return Err(invalid_number());
    }
    let text = decimal_text(value);
    scaled(&text)?;
    Ok(text)
}

pub(super) struct Sample {
    pub pairs: Vec<(i128, i128)>,
    pub pair_times: Vec<i64>,
    pub diagnostics: Diagnostics,
    pub interior_gap: Option<Interval>,
    pub input_digest: String,
}

impl Sample {
    pub fn read(plan: &Plan, expected: usize, rows: &[Observation]) -> Result<Self, Error> {
        if rows.len() > MAX_ROWS {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        if rows.len() > expected
            || rows
                .windows(2)
                .any(|w| w[0].timestamp_ns >= w[1].timestamp_ns)
        {
            return Err(error("RESEARCH_TIME_SERIES_AXIS"));
        }
        let mut diagnostics = Diagnostics {
            expected_rows: expected,
            observed_rows: rows.len(),
            axis_gaps: expected - rows.len(),
            ..Diagnostics::default()
        };
        let mut hash = Sha256::new();
        hash.update(b"onlyalpha.research.time-series-input.v1\0");
        hash.update((rows.len() as u64).to_be_bytes());
        let mut pairs = Vec::with_capacity(rows.len());
        let mut pair_times = Vec::with_capacity(rows.len());
        let mut previous = None;
        let mut interior_gap = None;
        for (index, row) in rows.iter().enumerate() {
            let offset = row.timestamp_ns.abs_diff(plan.start_ns);
            if !(plan.start_ns..plan.end_ns).contains(&row.timestamp_ns)
                || !offset.is_multiple_of(plan.bar_ns as u64)
            {
                return Err(error("RESEARCH_TIME_SERIES_AXIS"));
            }
            let slot = (offset / plan.bar_ns as u64) as usize;
            let feature = row.feature.as_deref().map(scaled).transpose()?;
            let target = row.target.as_deref().map(scaled).transpose()?;
            hash.update(row.timestamp_ns.to_be_bytes());
            for value in [feature, target] {
                hash.update([u8::from(value.is_some())]);
                if let Some(v) = value {
                    hash.update(v.to_be_bytes());
                }
            }
            if slot >= expected - plan.horizon_bars {
                diagnostics.boundary_exclusions += 1;
                continue;
            }
            diagnostics.missing_feature += usize::from(feature.is_none());
            diagnostics.missing_target += usize::from(target.is_none());
            if let (Some(x), Some(y)) = (feature, target) {
                // 只有首尾完整配对之间的缺口影响区间。区分缺行与已观测行上的缺值。
                if let Some((last_index, last_slot)) = previous {
                    if slot - last_slot > index - last_index {
                        interior_gap = Some(Interval::MissingGrid);
                    } else if index > last_index + 1 {
                        interior_gap.get_or_insert(Interval::MissingPairs);
                    }
                }
                previous = Some((index, slot));
                pair_times.push(row.timestamp_ns);
                pairs.push((x, y));
            }
        }
        diagnostics.complete_pairs = pairs.len();
        Ok(Self {
            pairs,
            pair_times,
            diagnostics,
            interior_gap,
            input_digest: finish_digest(hash),
        })
    }
}
