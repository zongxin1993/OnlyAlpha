//! 从已核对的两段观测派生描述统计，不重跑因子、标签或区块抽样。
use super::{
    Decimal, Diagnostics, Error, Observation, Plan, Point, Value, binding, bootstrap, decimal_text,
    error, json,
};
use bigdecimal::{Signed, ToPrimitive, Zero, num_bigint::BigInt};
use std::collections::BTreeMap;

const LEVELS: usize = 5;
const ROLES: [&str; 2] = ["DEVELOPMENT", "OUT_OF_SAMPLE"];
const UNIT: i128 = 1_000_000_000_000_000_000;

/// 同一研究的开发段和样本外段。来源、权限和原发布的校验由调用方负责。
pub struct Descriptive {
    bar_ns: i64,
    horizon_bars: usize,
    samples: [Segment; 2],
}

#[derive(Clone, Copy)]
struct Cell {
    feature: Option<i128>,
    target: Option<i128>,
}

struct Segment {
    start: i64,
    end: i64,
    // 保留空信号及没有可用标签的信号。收益才依赖段内完整配对。
    rows: BTreeMap<i64, Cell>,
    pairs: Vec<(i128, i128)>,
    pair_times: Vec<i64>,
    diagnostics: Diagnostics,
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
            horizon_bars: dev.horizon_bars,
            samples: [
                Segment::read(&dev, n, first)?,
                Segment::read(&oos, m, last)?,
            ],
        })
    }

    /// 分段对照全部信号，包含缺值和不再有段内收益的尾部。允许预测周期不同。
    pub fn same_signals(&self, other: &Self) -> bool {
        self.bar_ns == other.bar_ns
            && self.samples.iter().zip(&other.samples).all(|(a, b)| {
                a.start == b.start
                    && a.end == b.end
                    && a.rows
                        .iter()
                        .map(|(at, row)| (at, row.feature))
                        .eq(b.rows.iter().map(|(at, row)| (at, row.feature)))
            })
    }

    /// 核对两段的实际有效配对时刻和收益。调用方另外核对预测周期与来源。
    pub fn same_return_sample(&self, other: &Self) -> bool {
        self.bar_ns == other.bar_ns
            && self.samples.iter().zip(&other.samples).all(|(a, b)| {
                a.start == b.start
                    && a.end == b.end
                    && a.pair_times == b.pair_times
                    && a.pairs.iter().map(|p| p.1).eq(b.pairs.iter().map(|p| p.1))
            })
    }

    /// 开发段和样本外段各自的完整配对收益均值。直接汇总原标签，不平均分档均值。
    pub fn mean_returns(&self) -> [Option<String>; 2] {
        self.samples.each_ref().map(|segment| {
            let pairs = &segment.pairs;
            mean(
                pairs.iter().map(|&(_, y)| BigInt::from(y)).sum(),
                pairs.len(),
            )
        })
    }

    /// 用开发段全部有效信号的最近秩确定四个含右端点的阈值。重复阈值保留空档。
    pub fn distribution(&self) -> Result<Value, Error> {
        let mut values = self.samples[0]
            .rows
            .values()
            .filter_map(|row| row.feature)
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

    /// 2 至 8 个有符号、非零的规范十进制权重，最多 18 位小数，绝对值之和严格等于 1。
    pub fn validate_weights(weights: &[&str]) -> Result<(), Error> {
        weights_q18(weights.iter().copied()).map(|_| ())
    }

    /// 在同一时刻按 (信号, 权重) 求组合值。各信号均须有效；缺值时调用方保留缺失状态。
    /// 与分段分析共用一次半偶舍入，禁止在交易侧逐项舍入或从近似数值推断方向。
    pub fn weighted_signal<S: AsRef<str>>(inputs: &[(S, S)]) -> Result<String, Error> {
        let weights = weights_q18(inputs.iter().map(|(_, weight)| weight.as_ref()))?;
        let values = inputs
            .iter()
            .map(|(x, _)| binding::scaled(x.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        let value = weighted_sum(&values, &weights, &BigInt::from(UNIT))?;
        Ok(decimal_text(&Decimal::new(value.into(), 18)))
    }

    /// 使用已发布信号作描述性对照。宿主核对标的、来源、原始窗口与发布身份。
    /// 组合及各成员共用同角色、同网格、同预测周期的有效样本，不生成发布或置信区间。
    pub fn blend(inputs: &[(&Self, &str)]) -> Result<Value, Error> {
        let weights = weights_q18(inputs.iter().map(|&(_, weight)| weight))?;
        let first = inputs[0].0;
        if inputs.iter().any(|(series, _)| {
            series.horizon_bars != first.horizon_bars
                || series.bar_ns != first.bar_ns
                || series.samples[0].start.rem_euclid(first.bar_ns)
                    != first.samples[0].start.rem_euclid(first.bar_ns)
        }) {
            return Err(error("RESEARCH_TIME_SERIES_AXIS"));
        }
        let dev = Segment::align(inputs, &weights, 0)?;
        let oos = Segment::align(inputs, &weights, 1)?;
        let mut series = dev.into_iter().zip(oos).map(|(a, b)| {
            Self {
                bar_ns: first.bar_ns,
                horizon_bars: first.horizon_bars,
                samples: [a, b],
            }
            .comparison()
        });
        let combination = series
            .next()
            .ok_or_else(|| error("RESEARCH_STATISTICS_BINDING"))??;
        let components = series.collect::<Result<Vec<_>, _>>()?;
        Ok(json!({"combination":combination, "components":components}))
    }

    fn comparison(&self) -> Result<Value, Error> {
        let mut view = self.distribution()?;
        for (i, mean) in self.mean_returns().into_iter().enumerate() {
            let pairs = &self.samples[i].pairs;
            let (_, [pearson, spearman]) = bootstrap::original_points(pairs)?;
            let sample = &mut view["samples"][i];
            sample["complete_pairs"] = json!(pairs.len().to_string());
            sample["mean_return"] = json!(mean);
            sample["pearson"] = point(pearson);
            sample["spearman"] = point(spearman);
        }
        Ok(view)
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
            for (at, a) in &left.rows {
                if let Some(b) = right.rows.get(at) {
                    common += 1;
                    if let (Some(x), Some(y)) = (a.feature, b.feature) {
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

fn weights_q18<'a>(weights: impl ExactSizeIterator<Item = &'a str>) -> Result<Vec<i128>, Error> {
    let invalid = || error("RESEARCH_TIME_SERIES_WEIGHTS");
    if !(2..=8).contains(&weights.len()) {
        return Err(invalid());
    }
    let mut result = Vec::with_capacity(weights.len());
    let mut gross = 0;
    for text in weights {
        // 至少两个非零权重，故单项绝对值严格小于 1。
        if !text.strip_prefix('-').unwrap_or(text).starts_with("0.") || text.ends_with('0') {
            return Err(invalid());
        }
        let value = binding::scaled(text).map_err(|_| invalid())?;
        gross += value.abs();
        result.push(value);
    }
    if gross != UNIT {
        return Err(invalid());
    }
    Ok(result)
}

// 每项乘积保留全部 36 位小数，求和后只舍入一次。绝对权重和为 1，结果仍在原值域内。
fn weighted_sum(values: &[i128], weights: &[i128], unit: &BigInt) -> Result<i128, Error> {
    let total = values
        .iter()
        .zip(weights)
        .map(|(&x, &w)| BigInt::from(x) * w)
        .sum();
    round_even(total, unit)
        .to_i128()
        .ok_or_else(|| error("RESEARCH_NUMERIC_FAILURE"))
}

#[derive(Default)]
struct Bucket {
    signals: usize,
    pairs: usize,
    sum: BigInt,
}

impl Segment {
    /// 同一时点只有一套可用性和收益。首列是加权信号，其余列按输入顺序保留成员原值。
    fn align(
        inputs: &[(&Descriptive, &str)],
        weights: &[i128],
        role: usize,
    ) -> Result<Vec<Self>, Error> {
        let first = inputs[0].0;
        let sources = inputs
            .iter()
            .map(|(s, _)| &s.samples[role])
            .collect::<Vec<_>>();
        let start = sources.iter().fold(i64::MIN, |at, s| at.max(s.start));
        let end = sources.iter().fold(i64::MAX, |at, s| at.min(s.end));
        if start >= end {
            return Err(error("RESEARCH_TIME_SERIES_AXIS"));
        }
        let expected_rows = (end.abs_diff(start) / first.bar_ns as u64) as usize;
        let eligible = expected_rows.saturating_sub(first.horizon_bars);
        let mut views = (0..=sources.len())
            .map(|_| Self {
                start,
                end,
                rows: BTreeMap::new(),
                pairs: Vec::with_capacity(eligible),
                pair_times: Vec::with_capacity(eligible),
                diagnostics: Diagnostics::default(),
            })
            .collect::<Vec<_>>();
        let mut diagnostics = Diagnostics {
            expected_rows,
            ..Default::default()
        };
        let unit = BigInt::from(UNIT);
        let mut values = Vec::with_capacity(inputs.len());
        for slot in 0..expected_rows {
            let at = start
                .checked_add_unsigned(slot as u64 * first.bar_ns as u64)
                .ok_or_else(|| error("RESEARCH_TIME_SERIES_AXIS"))?;
            values.clear();
            let mut observed = true;
            let mut labelled = true;
            let mut shared = None;
            for source in &sources {
                let Some(row) = source.rows.get(&at) else {
                    observed = false;
                    continue;
                };
                if let Some(x) = row.feature {
                    values.push(x);
                }
                if slot < eligible {
                    match row.target {
                        Some(y) if shared.is_some_and(|prior| prior != y) => {
                            return Err(error("RESEARCH_STATISTICS_BINDING"));
                        }
                        Some(y) => shared = Some(y),
                        None => labelled = false,
                    }
                }
            }
            // 与原研究保持一致，缺行单记为轴缺口。缺值与跨界诊断只统计观测行。
            if !observed {
                diagnostics.axis_gaps += 1;
                continue;
            }
            diagnostics.observed_rows += 1;
            let target = if labelled { shared } else { None };
            let combined = if values.len() == inputs.len() {
                Some(weighted_sum(&values, weights, &unit)?)
            } else {
                None
            };
            if slot >= eligible {
                diagnostics.boundary_exclusions += 1;
            } else {
                diagnostics.missing_feature += usize::from(combined.is_none());
                diagnostics.missing_target += usize::from(target.is_none());
                diagnostics.complete_pairs += usize::from(combined.is_some() && target.is_some());
            }
            for (i, view) in views.iter_mut().enumerate() {
                let feature = if i == 0 {
                    combined
                } else {
                    combined.map(|_| values[i - 1])
                };
                view.rows.insert(at, Cell { feature, target });
                if let (Some(x), Some(y)) = (feature, target) {
                    view.pairs.push((x, y));
                    view.pair_times.push(at);
                }
            }
        }
        for view in &mut views {
            view.diagnostics = diagnostics;
        }
        Ok(views)
    }

    fn read(plan: &Plan, expected: usize, rows: &[Observation]) -> Result<Self, Error> {
        let returns = binding::Sample::read(plan, expected, rows)?;
        let rows = rows
            .iter()
            .map(|row| {
                let feature = row.feature.as_deref().map(binding::scaled).transpose()?;
                let target = row.target.as_deref().map(binding::scaled).transpose()?;
                Ok((row.timestamp_ns, Cell { feature, target }))
            })
            .collect::<Result<_, Error>>()?;
        Ok(Self {
            start: plan.start_ns,
            end: plan.end_ns,
            rows,
            pairs: returns.pairs,
            pair_times: returns.pair_times,
            diagnostics: returns.diagnostics,
        })
    }

    fn distribution(&self, role: &str, bar_ns: i64, cuts: &[i128]) -> Result<Value, Error> {
        let level = |x| cuts.partition_point(|&cut| cut < x);
        let mut buckets: [Bucket; LEVELS] = Default::default();
        let mut signals = 0usize;
        let mut adjacent = Vec::new();
        let mut transitions = 0usize;
        let mut previous = None;
        for (&at, row) in &self.rows {
            let Some(value) = row.feature else {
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
            for &(x, y) in &self.pairs {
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
        let d = &self.diagnostics;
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
    ratio(sum_q18, BigInt::from(count) * UNIT)
}

/// 对精确整数分子和非负分母直接舍入至 Q12，符号在中点判定之后恢复。
fn ratio(numerator: BigInt, denominator: BigInt) -> Option<String> {
    if denominator.is_zero() {
        return None;
    }
    let q = round_even(numerator * 1_000_000_000_000u64, &denominator);
    Some(decimal_text(&Decimal::new(q, 12)))
}

fn round_even(numerator: BigInt, denominator: &BigInt) -> BigInt {
    let scaled = numerator.abs();
    let mut q = &scaled / denominator;
    let twice = scaled % denominator * 2u8;
    if &twice > denominator || (&twice == denominator && q.bit(0)) {
        q += 1u8;
    }
    if numerator.is_negative() {
        q = -q;
    }
    q
}
