//! 以相同的配对下标计算原样本和每一次重抽样的两个统计量。
use super::{Estimate, Interval, Plan, Point, binding::Sample};
use crate::{Error, error};
use bigdecimal::{Signed, ToPrimitive, Zero, num_bigint::BigInt};
use sha2::{Digest, Sha256};

pub(super) fn uniform(bound: usize, mut next: impl FnMut() -> u64) -> Result<usize, Error> {
    let bound = bound as u64;
    let threshold = bound.wrapping_neg() % bound;
    for _ in 0..64 {
        let draw = next();
        if draw >= threshold {
            return Ok((draw % bound) as usize);
        }
    }
    Err(error("RESEARCH_TIME_SERIES_DRAW_EXHAUSTED"))
}

pub(super) fn sample(
    seed: &[u8; 32],
    replicate: usize,
    count: usize,
    length: usize,
) -> Result<Vec<usize>, Error> {
    let mut prefix = Sha256::new();
    prefix.update(b"ONLYALPHA_STATIONARY_BOOTSTRAP_V1");
    prefix.update(seed);
    prefix.update((replicate as u64).to_be_bytes());
    let mut counter = 0u64;
    let mut next = || {
        let mut hash = prefix.clone();
        hash.update(counter.to_be_bytes());
        counter += 1;
        let mut first = [0; 8];
        first.copy_from_slice(&hash.finalize()[..8]);
        u64::from_be_bytes(first)
    };
    let mut indices = Vec::with_capacity(count);
    let mut index = uniform(count, &mut next)?;
    indices.push(index);
    for _ in 1..count {
        index = if uniform(length, &mut next)? == 0 {
            uniform(count, &mut next)?
        } else {
            (index + 1) % count
        };
        indices.push(index);
    }
    Ok(indices)
}

/// floor(sqrt(floor(z))) 与 floor(sqrt(z)) 相等。比较中点时须恢复完整分子。
pub(super) fn quantize(c: BigInt, ab: BigInt) -> Result<i64, Error> {
    let square = (&c * 1_000_000_000_000u64).pow(2);
    let mut floor = (&square / &ab).sqrt();
    let midpoint = (&floor * 2u8 + 1u8).pow(2) * ab;
    let four = square * 4u8;
    if four > midpoint || (four == midpoint && floor.bit(0)) {
        floor += 1u8;
    }
    let magnitude = floor
        .to_i64()
        .ok_or_else(|| error("RESEARCH_NUMERIC_FAILURE"))?;
    Ok(if c.is_negative() {
        -magnitude
    } else {
        magnitude
    })
}

/// 预先保留相等值分组，每次根据本次出现次数重新计算二倍中秩。
fn groups(pairs: &[(i128, i128)], key: impl Fn(&(i128, i128)) -> i128) -> Vec<usize> {
    let mut order: Vec<_> = (0..pairs.len()).collect();
    order.sort_unstable_by_key(|&i| key(&pairs[i]));
    let mut group = vec![0; pairs.len()];
    for (id, tied) in order
        .chunk_by(|&a, &b| key(&pairs[a]) == key(&pairs[b]))
        .enumerate()
    {
        for &i in tied {
            group[i] = id;
        }
    }
    group
}

fn ranks(groups: &[usize], indices: &[usize]) -> Vec<i64> {
    let mut counts = vec![0i64; groups.len()];
    for &i in indices {
        counts[groups[i]] += 1;
    }
    let mut before = 0;
    for slot in &mut counts {
        let count = *slot;
        *slot = 2 * before + count + 1;
        before += count;
    }
    counts
}

/// 每行的五个整数贡献只依赖原始配对。抽样不变的是数值，变化的是取用次数和秩。
pub(super) struct Series {
    moments: Vec<[BigInt; 5]>,
    x_groups: Vec<usize>,
    y_groups: Vec<usize>,
}

impl Series {
    fn new(pairs: &[(i128, i128)]) -> Self {
        let moments = pairs
            .iter()
            .map(|&(x, y)| {
                let (x, y) = (BigInt::from(x), BigInt::from(y));
                [&x * &x, &y * &y, &x * &y, x, y]
            })
            .collect();
        Self {
            moments,
            x_groups: groups(pairs, |p| p.0),
            y_groups: groups(pairs, |p| p.1),
        }
    }

    fn points(&self, indices: &[usize]) -> Result<[Point; 2], Error> {
        let n = indices.len() as i64;
        if n < 2 {
            return Ok([Point::InsufficientPairs; 2]);
        }
        let mut sums: [BigInt; 5] = Default::default();
        for &i in indices {
            for (sum, value) in sums.iter_mut().zip(&self.moments[i]) {
                *sum += value;
            }
        }
        let [xx, yy, xy, x, y] = sums;
        let a = xx * n - &x * &x;
        let b = yy * n - &y * &y;
        // 二倍中秩与原序列恰好在相同的样本上为常量。
        let absent = match (a.is_zero(), b.is_zero()) {
            (true, true) => Some(Point::ZeroVarianceBoth),
            (true, false) => Some(Point::ZeroVarianceFeature),
            (false, true) => Some(Point::ZeroVarianceTarget),
            (false, false) => None,
        };
        if let Some(status) = absent {
            return Ok([status; 2]);
        }
        let pearson = quantize(xy * n - x * y, a * b)?;

        // 二倍中秩 ≤ 2n，n·Σx² ≤ 4n⁴，乘方差前转大整数。
        const { assert!(4 * (super::MAX_ROWS as u128).pow(4) <= i64::MAX as u128) };
        let x_ranks = ranks(&self.x_groups, indices);
        let y_ranks = ranks(&self.y_groups, indices);
        let (mut xx, mut yy, mut xy) = (0i64, 0i64, 0i64);
        for &i in indices {
            let x = x_ranks[self.x_groups[i]];
            let y = y_ranks[self.y_groups[i]];
            xx += x * x;
            yy += y * y;
            xy += x * y;
        }
        let sum_squared = (n * (n + 1)).pow(2);
        let ab = BigInt::from(n * xx - sum_squared) * (n * yy - sum_squared);
        let spearman = quantize((n * xy - sum_squared).into(), ab)?;
        Ok([Point::EstimateQ12(pearson), Point::EstimateQ12(spearman)])
    }
}

fn percentile(mut values: Vec<i64>, planned: usize, lower: usize) -> Interval {
    if values.len() != planned {
        return Interval::DegenerateReplicates(planned - values.len());
    }
    values.sort_unstable();
    if values.first() == values.last() {
        return Interval::DegenerateDistribution;
    }
    // 一基上界 ceil((R+1)(1-p)) 等于 R+1-floor((R+1)p)。
    Interval::Bounds {
        lower_q12: values[lower - 1],
        upper_q12: values[planned - lower],
    }
}

fn tail(plan: &Plan) -> (usize, usize) {
    (
        10_000 - usize::from(plan.confidence_bps),
        20_000 * plan.family.len(),
    )
}

/// 按原顺序计算点估计，供描述统计与已登记的推断共用。
pub(super) fn original_points(pairs: &[(i128, i128)]) -> Result<(Series, [Point; 2]), Error> {
    let series = Series::new(pairs);
    let points = series.points(&(0..pairs.len()).collect::<Vec<_>>())?;
    Ok((series, points))
}

/// 仅用原配对确定点估计和抽样资格。读回时止于此处。
pub(super) fn original(
    plan: &Plan,
    data: &Sample,
) -> Result<(Series, [Point; 2], Option<Interval>), Error> {
    let count = data.pairs.len();
    let (series, points) = original_points(&data.pairs)?;
    let (numerator, denominator) = tail(plan);
    let blocked = if !matches!(points[0], Point::EstimateQ12(_)) {
        Some(Interval::PointUnavailable)
    } else if data.interior_gap.is_some() {
        data.interior_gap
    } else if count < 40 {
        Some(Interval::InsufficientPairs)
    } else if count / 10 < plan.expected_block_length {
        Some(Interval::InsufficientBlocks)
    } else if plan.replicates * numerator < 20 * denominator {
        Some(Interval::TailResolution)
    } else {
        None
    };
    Ok((series, points, blocked))
}

pub(super) fn estimates(plan: &Plan, data: &Sample) -> Result<[Estimate; 2], Error> {
    let (series, points, blocked) = original(plan, data)?;
    if let Some(interval) = blocked {
        return Ok(points.map(|point| Estimate { point, interval }));
    }

    let count = data.pairs.len();
    let (numerator, denominator) = tail(plan);
    let r = plan.replicates;
    let lower = ((r + 1) * numerator / denominator).max(1);
    let mut values = [Vec::with_capacity(r), Vec::with_capacity(r)];
    for replicate in 0..r {
        let indices = sample(&plan.seed, replicate, count, plan.expected_block_length)?;
        for (estimates, point) in values.iter_mut().zip(series.points(&indices)?) {
            if let Point::EstimateQ12(value) = point {
                estimates.push(value);
            }
        }
    }
    let [pearson, spearman] = values;
    Ok([
        Estimate {
            point: points[0],
            interval: percentile(pearson, r, lower),
        },
        Estimate {
            point: points[1],
            interval: percentile(spearman, r, lower),
        },
    ])
}
