//! 从已核对的两段观测派生描述统计，不重跑因子、标签或区块抽样。
use super::{
    Decimal, Error, Observation, Plan, Point, Value, binding, bootstrap, decimal_text, error, json,
};
use bigdecimal::{Signed, Zero, num_bigint::BigInt};
use std::collections::BTreeMap;

const LEVELS: usize = 5;
const ROLES: [&str; 2] = ["DEVELOPMENT", "OUT_OF_SAMPLE"];

/// 同一研究的开发段和样本外段。来源、权限和原发布的校验由调用方负责。
pub struct Descriptive {
    bar_ns: i64,
    samples: [Segment; 2],
}

struct Segment {
    start: i64,
    end: i64,
    // 保留空信号及没有可用标签的信号。收益才依赖段内完整配对。
    features: BTreeMap<i64, Option<i128>>,
    returns: binding::Sample,
}

impl Descriptive {
    /// 输入已去预热，按开发、样本外顺序提供。两段须连续，且除区间外使用同一份规范计划。
    pub fn new(segments: [(Plan, &[Observation]); 2]) -> Result<Self, Error> {
        let [(dev, first), (oos, last)] = segments;
        let (dev, n) = dev.canonical()?;
        let (oos, m) = oos.canonical()?;
        if dev.end_ns != oos.start_ns
            || dev
                != (Plan {
                    start_ns: dev.start_ns,
                    end_ns: dev.end_ns,
                    ..oos.clone()
                })
        {
            return Err(error("RESEARCH_STATISTICS_BINDING"));
        }
        Ok(Self {
            bar_ns: dev.bar_ns,
            samples: [
                Segment::read(&dev, n, first)?,
                Segment::read(&oos, m, last)?,
            ],
        })
    }

    /// 分段对照全部信号，包含缺值和不再有段内收益的尾部。允许预测周期不同。
    pub fn same_signals(&self, other: &Self) -> bool {
        self.bar_ns == other.bar_ns
            && self
                .samples
                .iter()
                .zip(&other.samples)
                .all(|(a, b)| a.start == b.start && a.end == b.end && a.features == b.features)
    }

    /// 核对两段的实际有效配对时刻和收益。调用方另外核对预测周期与来源。
    pub fn same_return_sample(&self, other: &Self) -> bool {
        self.bar_ns == other.bar_ns
            && self.samples.iter().zip(&other.samples).all(|(a, b)| {
                a.start == b.start
                    && a.end == b.end
                    && a.returns.pair_times == b.returns.pair_times
                    && a.returns
                        .pairs
                        .iter()
                        .map(|p| p.1)
                        .eq(b.returns.pairs.iter().map(|p| p.1))
            })
    }

    /// 开发段和样本外段各自的完整配对收益均值。直接汇总原标签，不平均分档均值。
    pub fn mean_returns(&self) -> [Option<String>; 2] {
        self.samples.each_ref().map(|segment| {
            let pairs = &segment.returns.pairs;
            mean(
                pairs.iter().map(|&(_, y)| BigInt::from(y)).sum(),
                pairs.len(),
            )
        })
    }

    /// 用开发段全部有效信号的最近秩确定四个含右端点的阈值。重复阈值保留空档。
    pub fn distribution(&self) -> Result<Value, Error> {
        let mut values = self.samples[0]
            .features
            .values()
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        values.sort_unstable();
        let cuts = if values.is_empty() {
            Vec::new()
        } else {
            (1..LEVELS)
                .map(|i| values[(i * values.len()).div_ceil(LEVELS) - 1])
                .collect()
        };
        let boundaries = cuts
            .iter()
            .map(|&value| decimal_text(&Decimal::new(value.into(), 18)))
            .collect::<Vec<_>>();
        let mut samples = Vec::new();
        for (role, segment) in ROLES.into_iter().zip(&self.samples) {
            samples.push(segment.distribution(role, self.bar_ns, &cuts)?);
        }
        Ok(json!({"boundaries":boundaries,"samples":samples}))
    }

    /// 两份研究须已由宿主核对标的、行情与原始窗口。仅按相同角色、相同时间戳计算信号相关。
    pub fn correlations(&self, other: &Self) -> Result<Value, Error> {
        if self.bar_ns != other.bar_ns
            || self.samples[0].start.rem_euclid(self.bar_ns)
                != other.samples[0].start.rem_euclid(self.bar_ns)
        {
            return Err(error("RESEARCH_TIME_SERIES_AXIS"));
        }
        let mut samples = Vec::new();
        for ((left, right), role) in self.samples.iter().zip(&other.samples).zip(ROLES) {
            let start = left.start.max(right.start);
            let end = left.end.min(right.end);
            let mut common = 0usize;
            let mut pairs = Vec::new();
            for (at, &a) in &left.features {
                if let Some(&b) = right.features.get(at) {
                    common += 1;
                    if let (Some(x), Some(y)) = (a, b) {
                        pairs.push((x, y));
                    }
                }
            }
            let (_, [pearson, spearman]) = bootstrap::original_points(&pairs)?;
            samples.push(json!({
                "role":role, "start_ns":(start<end).then(||start.to_string()), "end_ns":(start<end).then(||end.to_string()),
                "common_rows":common.to_string(), "complete_pairs":pairs.len().to_string(),
                "pearson":point(pearson), "spearman":point(spearman)
            }));
        }
        Ok(Value::Array(samples))
    }
}

#[derive(Default)]
struct Bucket {
    signals: usize,
    pairs: usize,
    sum: BigInt,
}

impl Segment {
    fn read(plan: &Plan, expected: usize, rows: &[Observation]) -> Result<Self, Error> {
        let returns = binding::Sample::read(plan, expected, rows)?;
        let features = rows
            .iter()
            .map(|row| {
                let value = row.feature.as_deref().map(binding::scaled).transpose()?;
                Ok((row.timestamp_ns, value))
            })
            .collect::<Result<_, Error>>()?;
        Ok(Self {
            start: plan.start_ns,
            end: plan.end_ns,
            features,
            returns,
        })
    }

    fn distribution(&self, role: &str, bar_ns: i64, cuts: &[i128]) -> Result<Value, Error> {
        let level = |x| cuts.partition_point(|&cut| cut < x);
        let mut buckets: [Bucket; LEVELS] = Default::default();
        let mut signals = 0usize;
        let mut adjacent = Vec::new();
        let mut transitions = 0usize;
        let mut previous = None;
        for (&at, &feature) in &self.features {
            let Some(value) = feature else {
                previous = None;
                continue;
            };
            signals += 1;
            if !cuts.is_empty() {
                buckets[level(value)].signals += 1;
            }
            if let Some((time, prior)) = previous
                && at.abs_diff(time) == bar_ns as u64
            {
                adjacent.push((prior, value));
                transitions += usize::from(level(prior) != level(value));
            }
            previous = Some((at, value));
        }
        let (_, [acf, _]) = bootstrap::original_points(&adjacent)?;
        let transition_rate = if cuts.is_empty() {
            None
        } else {
            ratio(transitions.into(), adjacent.len().into())
        };
        if !cuts.is_empty() {
            for &(x, y) in &self.returns.pairs {
                let bucket = &mut buckets[level(x)];
                bucket.pairs += 1;
                bucket.sum += BigInt::from(y);
            }
        }
        // 高低档之差在原始精度交叉相乘，不能相减两个已舍入的均值。
        let low = &buckets[0];
        let high = &buckets[LEVELS - 1];
        let spread = mean(
            &high.sum * low.pairs - &low.sum * high.pairs,
            high.pairs * low.pairs,
        );
        let rows=buckets.into_iter().enumerate().map(|(i,bucket)|json!({
            "level":(i+1).to_string(), "signal_count":bucket.signals.to_string(),
            "complete_pairs":bucket.pairs.to_string(),"mean_return":mean(bucket.sum,bucket.pairs)
        })).collect::<Vec<_>>();
        let d = &self.returns.diagnostics;
        Ok(json!({
            "role":role, "start_ns":self.start.to_string(), "end_ns":self.end.to_string(),
            "signal_count":signals.to_string(),"missing_signals":(d.expected_rows-signals).to_string(),
            "boundary_exclusions":d.boundary_exclusions.to_string(),"missing_targets":d.missing_target.to_string(),
            "adjacent_pairs":adjacent.len().to_string(),"transitions":transitions.to_string(),
            "autocorrelation":point(acf),"transition_rate":transition_rate,
            "spread":spread,"buckets":rows
        }))
    }
}

fn point(value: Point) -> Value {
    let mut output = value.record();
    if output.get("decimal_value").is_none() {
        output["decimal_value"] = Value::Null;
    }
    output
}

fn mean(sum_q18: BigInt, count: usize) -> Option<String> {
    ratio(sum_q18, BigInt::from(count) * 1_000_000_000_000_000_000u64)
}

/// 对精确整数分子和非负分母直接舍入至 Q12，符号在中点判定之后恢复。
fn ratio(numerator: BigInt, denominator: BigInt) -> Option<String> {
    if denominator.is_zero() {
        return None;
    }
    let scaled = numerator.abs() * 1_000_000_000_000u64;
    let mut q = &scaled / &denominator;
    let twice = scaled % &denominator * 2u8;
    if twice > denominator || (twice == denominator && q.bit(0)) {
        q += 1u8;
    }
    if numerator.is_negative() {
        q = -q;
    }
    Some(decimal_text(&Decimal::new(q, 12)))
}
