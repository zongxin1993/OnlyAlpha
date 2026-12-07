use super::{Decimal, Error, FactorPairComparison, SeriesBinding, error, input::valid_name};
use onlyalpha_operators::algebra::MAX_WINDOW_WORK;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedundancyPlan {
    factors: Vec<String>,
    threshold: Decimal,
    minimum_pair_periods: usize,
}

impl RedundancyPlan {
    pub fn new(
        mut factors: Vec<String>,
        threshold: Decimal,
        minimum_pair_periods: usize,
    ) -> Result<Self, Error> {
        let count = factors.len();
        if count.saturating_pow(3) > MAX_WINDOW_WORK {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        factors.sort_unstable();
        if count < 2
            || !factors.iter().all(|name| valid_name(name))
            || factors.windows(2).any(|pair| pair[0] == pair[1])
            || !(Decimal::from(0)..=Decimal::from(1)).contains(&threshold)
            || minimum_pair_periods == 0
        {
            return Err(error("RESEARCH_REDUNDANCY_PLAN"));
        }
        Ok(Self {
            factors,
            threshold,
            minimum_pair_periods,
        })
    }

    pub fn factors(&self) -> &[String] {
        &self.factors
    }

    pub fn threshold(&self) -> &Decimal {
        &self.threshold
    }

    pub fn minimum_pair_periods(&self) -> usize {
        self.minimum_pair_periods
    }

    pub(super) fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.factors.iter().enumerate().flat_map(|(index, name)| {
            self.factors[index + 1..]
                .iter()
                .map(move |other| (name.as_str(), other.as_str()))
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedundancyReport {
    /// 成员下标指向同一 FactorReport 的 factors。
    pub clusters: Vec<Vec<usize>>,
    pub insufficient_pairs: Vec<InsufficientFactorPair>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InsufficientFactorPair {
    pub first_index: usize,
    pub second_index: usize,
    pub observed_periods: usize,
}

pub(super) fn cluster(
    plan: &RedundancyPlan,
    factors: &[SeriesBinding],
    comparisons: &[FactorPairComparison],
) -> Result<RedundancyReport, Error> {
    let indices: BTreeMap<_, _> = factors
        .iter()
        .enumerate()
        .map(|(i, factor)| (factor.name.as_str(), i))
        .collect();
    let mut members = plan
        .factors
        .iter()
        .map(|name| {
            indices
                .get(name.as_str())
                .copied()
                .ok_or_else(|| error("RESEARCH_FACTOR_PAIR"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    members.sort_unstable_by_key(|&index| &factors[index].fingerprint);
    let canonical = |first: usize, second: usize| (first.min(second), first.max(second));
    let pair_statistics: BTreeMap<_, _> = comparisons
        .iter()
        .map(|pair| {
            (
                canonical(pair.first_index, pair.second_index),
                &pair.rank_correlation,
            )
        })
        .collect();
    let n = members.len();
    let mut distances = vec![vec![Decimal::from(0); n]; n];
    let mut insufficient_pairs = Vec::new();
    for first in 0..n {
        for second in first + 1..n {
            let (first_index, second_index) = (members[first], members[second]);
            let evidence = pair_statistics.get(&canonical(first_index, second_index));
            let observed_periods = evidence.map_or(0, |stats| stats.observations);
            if let Some(mean) = evidence
                .filter(|_| observed_periods >= plan.minimum_pair_periods)
                .and_then(|stats| stats.mean.as_ref())
            {
                let distance = Decimal::from(1) - mean.abs();
                distances[first][second] = distance.clone();
                distances[second][first] = distance;
            } else {
                insufficient_pairs.push(InsufficientFactorPair {
                    first_index,
                    second_index,
                    observed_periods,
                });
            }
        }
    }
    if !insufficient_pairs.is_empty() {
        return Ok(RedundancyReport {
            clusters: Vec::new(),
            insufficient_pairs,
        });
    }
    let mut clusters: Vec<_> = members.into_iter().map(|member| vec![member]).collect();
    loop {
        let mut closest: Option<(usize, usize)> = None;
        for first in 0..n {
            for second in first + 1..n {
                if !clusters[first].is_empty()
                    && !clusters[second].is_empty()
                    && distances[first][second] <= plan.threshold
                    && closest.is_none_or(|(a, b)| distances[first][second] < distances[a][b])
                {
                    closest = Some((first, second));
                }
            }
        }
        let Some((first, second)) = closest else {
            break;
        };
        // 每次取距离并列时字典序最小的一对，簇的代表是最小的因子指纹。
        let moved = std::mem::take(&mut clusters[second]);
        clusters[first].extend(moved);
        clusters[first].sort_unstable_by_key(|&index| &factors[index].fingerprint);
        for other in 0..n {
            if other != first && !clusters[other].is_empty() {
                let distance = distances[first][other]
                    .clone()
                    .max(distances[second][other].clone());
                distances[first][other] = distance.clone();
                distances[other][first] = distance;
            }
        }
    }
    clusters.retain(|cluster| !cluster.is_empty());
    Ok(RedundancyReport {
        clusters,
        insufficient_pairs,
    })
}
