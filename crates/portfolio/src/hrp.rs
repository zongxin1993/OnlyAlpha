use super::{
    Allocation, AllocationRule, Budget, PortfolioError, Selected, allocate,
    covariance::{check_positive_definite, dot, matrix_product, selected_covariance},
    decimal_order, numeric,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{
        OnlyDecimal, only_add, only_divide, only_divide_rounded, only_multiply, only_remainder,
        only_sqrt, only_subtract,
    },
};
use std::{cmp::Ordering, collections::HashMap};

pub(super) fn construct(
    mut selected: Vec<Selected<'_>>,
    budget: Budget,
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
) -> Result<Allocation, PortfolioError> {
    selected.sort_unstable_by(|left, right| left.key.cmp(&right.key));
    let covariance = selected_covariance(&selected, instruments, covariance)?;
    check_positive_definite(&covariance)?;

    let distances = column_distances_squared(&covariance)?;
    let order = cluster_order(&distances, covariance.len())?;
    let mut bases = vec!["1".parse()?; selected.len()];
    bisect(&order, &covariance, &mut bases)?;

    for (candidate, basis) in selected.iter_mut().zip(bases) {
        candidate.basis = basis;
    }
    allocate(selected, budget, AllocationRule::HierarchicalRiskParity)
}

struct DistanceInterval {
    lower: OnlyDecimal,
    upper: OnlyDecimal,
}

impl DistanceInterval {
    fn point(value: &OnlyDecimal) -> Self {
        Self {
            lower: value.clone(),
            upper: value.clone(),
        }
    }

    fn squared_difference(&self, other: &Self, zero: &OnlyDecimal) -> Result<Self, PortfolioError> {
        let lower = only_subtract(&self.lower, &other.upper)?;
        let upper = only_subtract(&self.upper, &other.lower)?;
        let lower_squared = only_multiply(&lower, &lower)?;
        let upper_squared = only_multiply(&upper, &upper)?;
        let min = if &lower > zero {
            lower_squared.clone()
        } else if &upper < zero {
            upper_squared.clone()
        } else {
            zero.clone()
        };
        let max = if lower_squared > upper_squared {
            lower_squared
        } else {
            upper_squared
        };
        Ok(Self {
            lower: min,
            upper: max,
        })
    }
}

// 有符号相关系数用约分后的平方表示，避免把舍入后相等的两个相关系数混为一类。
#[derive(PartialEq, Eq, Hash)]
struct Correlation {
    negative: bool,
    numerator: OnlyDecimal,
    denominator: OnlyDecimal,
}

impl Correlation {
    fn new(
        covariance: &OnlyDecimal,
        left_variance: &OnlyDecimal,
        right_variance: &OnlyDecimal,
    ) -> Result<Self, PortfolioError> {
        let numerator = only_multiply(covariance, covariance)?;
        let denominator = only_multiply(left_variance, right_variance)?;
        let (mut a, mut b) = (denominator.clone(), numerator.clone());
        while !b.is_zero() {
            let remainder = only_remainder(&a, &b)?;
            a = b;
            b = remainder;
        }
        Ok(Self {
            negative: covariance.is_negative() && !covariance.is_zero(),
            numerator: only_divide(&numerator, &a)?,
            denominator: only_divide(&denominator, &a)?,
        })
    }

    // x≥0 时，比较 x 与 D 等价于比较 ρ 与 1−2x²。对同号相关系数用精确交叉平方。
    fn compare_distance(
        &self,
        x: &OnlyDecimal,
        one: &OnlyDecimal,
        two: &OnlyDecimal,
    ) -> Result<Ordering, PortfolioError> {
        let threshold = only_subtract(one, &only_multiply(two, &only_multiply(x, x)?)?)?;
        let negative_threshold = threshold.is_negative() && !threshold.is_zero();
        if self.negative != negative_threshold {
            return Ok(negative_threshold.cmp(&self.negative));
        }
        let scaled_threshold =
            only_multiply(&only_multiply(&threshold, &threshold)?, &self.denominator)?;
        let order = decimal_order(&self.numerator, &scaled_threshold);
        Ok(if self.negative {
            order.reverse()
        } else {
            order
        })
    }

    fn distance(
        &self,
        zero: &OnlyDecimal,
        one: &OnlyDecimal,
        two: &OnlyDecimal,
    ) -> Result<DistanceInterval, PortfolioError> {
        let squared = only_divide_rounded(&self.numerator, &self.denominator)?;
        let magnitude = only_sqrt(&squared)?;
        let distance_squared = if self.negative {
            only_add(one, &magnitude)?
        } else {
            only_subtract(one, &magnitude)?
        };
        let estimate = only_sqrt(&only_divide(&distance_squared, two)?)?;
        let order = self.compare_distance(&estimate, one, two)?;
        if order == Ordering::Equal {
            return Ok(DistanceInterval::point(&estimate));
        }
        // 估计只用于找候选区间。两端都由原始比例证明，不假定舍入误差的大小。
        for padding in ["1e-27", "1e-24", "1e-20"] {
            let padding = padding.parse()?;
            let interval = if order == Ordering::Less {
                DistanceInterval {
                    lower: estimate.clone(),
                    upper: only_add(&estimate, &padding)?,
                }
            } else {
                let lower = only_subtract(&estimate, &padding)?;
                DistanceInterval {
                    lower: if &lower < zero { zero.clone() } else { lower },
                    upper: estimate.clone(),
                }
            };
            if self.compare_distance(&interval.lower, one, two)? != Ordering::Greater
                && self.compare_distance(&interval.upper, one, two)? != Ordering::Less
            {
                return Ok(interval);
            }
        }
        Err(numeric(
            "hierarchical risk parity could not bound correlation distance",
        ))
    }
}

struct ColumnDistance {
    leaves: (usize, usize),
    interval: DistanceInterval,
    equality_group: usize,
}

impl ColumnDistance {
    fn same_distance(&self, other: &Self) -> bool {
        self.equality_group == other.equality_group
            || (self.interval.lower == self.interval.upper
                && other.interval.lower == other.interval.upper
                && self.interval.lower == other.interval.lower)
    }
}

fn column_distances_squared(
    covariance: &[Vec<OnlyDecimal>],
) -> Result<Vec<ColumnDistance>, PortfolioError> {
    let zero: OnlyDecimal = "0".parse()?;
    let one = "1".parse()?;
    let two = "2".parse()?;
    let size = covariance.len();
    let mut atoms = vec![DistanceInterval::point(&zero)];
    let mut by_correlation = HashMap::new();
    let mut distances = vec![vec![0; size]; size];
    for (i, row) in covariance.iter().enumerate() {
        for (j, value) in row.iter().enumerate().skip(i + 1) {
            let correlation = Correlation::new(value, &row[i], &covariance[j][j])?;
            let atom = match by_correlation.get(&correlation) {
                Some(&atom) => atom,
                None => {
                    let atom = atoms.len();
                    atoms.push(correlation.distance(&zero, &one, &two)?);
                    by_correlation.insert(correlation, atom);
                    atom
                }
            };
            distances[i][j] = atom;
            distances[j][i] = atom;
        }
    }

    let mut by_pairs = HashMap::new();
    let mut columns = Vec::new();
    for i in 0..size {
        for j in i + 1..size {
            let mut pairs: Vec<_> = distances
                .iter()
                .map(|row| (row[i], row[j]))
                .filter(|(a, b)| a != b)
                .map(|(a, b)| (a.min(b), a.max(b)))
                .collect();
            pairs.sort_unstable();
            let mut interval = DistanceInterval::point(&zero);
            for &(a, b) in &pairs {
                let term = atoms[a].squared_difference(&atoms[b], &zero)?;
                interval.lower = only_add(&interval.lower, &term.lower)?;
                interval.upper = only_add(&interval.upper, &term.upper)?;
            }
            // 无序原子对的多重集相同，平方距离的逐项表达式也相同。
            let next_group = by_pairs.len();
            let equality_group = *by_pairs.entry(pairs).or_insert(next_group);
            columns.push(ColumnDistance {
                leaves: (i, j),
                interval,
                equality_group,
            });
        }
    }
    Ok(columns)
}

fn cluster_order(distances: &[ColumnDistance], size: usize) -> Result<Vec<usize>, PortfolioError> {
    // 簇由最小规范索引代表，单链接取所有跨簇叶子边的最短距离。
    let mut owner: Vec<_> = (0..size).collect();
    let mut clusters: Vec<_> = (0..size).map(|index| Some(vec![index])).collect();
    for _ in 1..size {
        let (left, right) = closest_clusters(&owner, distances)?;
        let right = clusters[right]
            .take()
            .ok_or_else(|| numeric("hierarchical risk parity lost a cluster"))?;
        for &leaf in &right {
            owner[leaf] = left;
        }
        let left = clusters[left]
            .as_mut()
            .ok_or_else(|| numeric("hierarchical risk parity lost a cluster"))?;
        left.extend(right);
    }
    clusters
        .into_iter()
        .flatten()
        .next()
        .ok_or_else(|| numeric("hierarchical risk parity has no leaf order"))
}

fn closest_clusters(
    owner: &[usize],
    distances: &[ColumnDistance],
) -> Result<(usize, usize), PortfolioError> {
    let active_edges = || {
        distances.iter().filter_map(|edge| {
            let (a, b) = edge.leaves;
            let (a, b) = (owner[a], owner[b]);
            (a != b).then_some(((a.min(b), a.max(b)), edge))
        })
    };
    let (pair, candidate) = active_edges()
        .min_by(|(left_pair, left), (right_pair, right)| {
            decimal_order(&left.interval.upper, &right.interval.upper)
                .then_with(|| left_pair.cmp(right_pair))
        })
        .ok_or_else(|| numeric("hierarchical risk parity has no cluster pair"))?;
    // 同一簇对只需一条边证实优于其他簇对。非最短边之间的重叠不影响选择。
    for (other_pair, other) in active_edges() {
        if pair == other_pair || candidate.interval.upper < other.interval.lower {
            continue;
        }
        if pair < other_pair
            && (candidate.same_distance(other) || candidate.interval.upper == other.interval.lower)
        {
            continue;
        }
        return Err(numeric(
            "hierarchical risk parity could not order cluster distances",
        ));
    }
    Ok(pair)
}

struct ClusterVariance {
    numerator: OnlyDecimal,
    denominator: OnlyDecimal,
}

fn cluster_variance(
    indexes: &[usize],
    covariance: &[Vec<OnlyDecimal>],
) -> Result<ClusterVariance, PortfolioError> {
    if let [index] = indexes {
        return Ok(ClusterVariance {
            numerator: covariance[*index][*index].clone(),
            denominator: "1".parse()?,
        });
    }

    // 公共乘积消去逆方差分母，保持子组合的方差比值精确。
    let product = indexes.iter().try_fold("1".parse()?, |total, &i| {
        only_multiply(&total, &covariance[i][i])
    })?;
    let bases: Vec<_> = indexes
        .iter()
        .map(|&i| only_divide(&product, &covariance[i][i]))
        .collect::<Result<_, _>>()?;
    let sum = bases
        .iter()
        .try_fold("0".parse()?, |total, basis| only_add(&total, basis))?;
    let covariance: Vec<Vec<_>> = indexes
        .iter()
        .map(|&i| indexes.iter().map(|&j| covariance[i][j].clone()).collect())
        .collect();
    let numerator = dot(&bases, &matrix_product(&covariance, &bases)?)?;
    let zero: OnlyDecimal = "0".parse()?;
    if numerator <= zero {
        return Err(numeric(
            "hierarchical risk parity has nonpositive cluster variance",
        ));
    }
    Ok(ClusterVariance {
        numerator,
        denominator: only_multiply(&sum, &sum)?,
    })
}

fn bisect(
    order: &[usize],
    covariance: &[Vec<OnlyDecimal>],
    bases: &mut [OnlyDecimal],
) -> Result<OnlyDecimal, PortfolioError> {
    if let [index] = order {
        return Ok(bases[*index].clone());
    }
    let (left, right) = order.split_at(order.len() / 2);
    let left_variance = cluster_variance(left, covariance)?;
    let right_variance = cluster_variance(right, covariance)?;
    let left_share = only_multiply(&right_variance.numerator, &left_variance.denominator)?;
    let right_share = only_multiply(&left_variance.numerator, &right_variance.denominator)?;
    let left_total = bisect(left, covariance, bases)?;
    let right_total = bisect(right, covariance, bases)?;

    // 将子组合基数同比缩放到公共分母。比例仍精确，可直接交给尾差分配。
    let left_scale = only_multiply(&left_share, &right_total)?;
    let right_scale = only_multiply(&right_share, &left_total)?;
    for (indexes, scale) in [(left, &left_scale), (right, &right_scale)] {
        for &index in indexes {
            bases[index] = only_multiply(&bases[index], scale)?;
        }
    }
    Ok(only_add(
        &only_multiply(&left_total, &left_scale)?,
        &only_multiply(&right_total, &right_scale)?,
    )?)
}

#[cfg(test)]
#[path = "tests/hierarchical_risk_parity.rs"]
mod tests;
