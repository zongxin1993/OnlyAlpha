//! 最小 CVaR 和稳健收益共用的权重起点、位移映射与结果复核。

use super::{
    Allocation, Budget, PortfolioError, Selected,
    capped_allocation::{StartingWeights, publish, validate_weights},
    exposure_constraints::ExposureLimits,
    exposure_weights::{ExposureWeights, PreparedExposure},
    numeric,
    trade_constraints::{PreparedTrade, TradeLimits, TradeWeights},
    turnover::{Turnover, TurnoverWeights},
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_multiply, only_subtract};
use std::borrow::Cow;

#[derive(Clone, Copy)]
pub(super) enum LinearOptimization<'a> {
    Turnover(&'a Turnover),
    Limits(&'a TradeLimits),
    Exposure(&'a ExposureLimits),
}

impl LinearOptimization<'_> {
    pub(super) fn allows_single_unit(
        self,
        asset: usize,
        budget: &Budget,
    ) -> Result<bool, PortfolioError> {
        match self {
            Self::Turnover(limit) => limit.allows_single_unit(asset, budget),
            Self::Limits(limits) => limits.allows_single_unit(asset, budget),
            Self::Exposure(limits) => limits.allows_single_unit(asset, budget),
        }
    }

    fn verify(
        self,
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
    ) -> Result<(), PortfolioError> {
        match self {
            Self::Turnover(limit) => limit.verify(weights, denominator, budget),
            Self::Limits(limits) => limits.verify(weights, denominator, budget),
            Self::Exposure(limits) => limits.verify(weights, denominator, budget),
        }
    }
}

pub(super) enum OptimizationStart<'a> {
    Variable(OptimizationWeights<'a>),
    Fixed(LinearOptimization<'a>, Vec<OnlyDecimal>),
}

impl<'a> OptimizationStart<'a> {
    pub(super) fn new(
        asset_count: usize,
        budget: &Budget,
        limits: Option<LinearOptimization<'a>>,
    ) -> Result<Self, PortfolioError> {
        let weights = match limits {
            None => OptimizationWeights::Unconstrained(StartingWeights::new(asset_count, budget)?),
            Some(LinearOptimization::Turnover(limit)) => {
                OptimizationWeights::Turnover(limit, limit.prepare(budget)?)
            }
            Some(limits @ LinearOptimization::Limits(trade)) => match trade.prepare(budget)? {
                PreparedTrade::Fixed(weights) => return Ok(Self::Fixed(limits, weights)),
                PreparedTrade::Variable(weights) => OptimizationWeights::Trade(trade, weights),
            },
            Some(limits @ LinearOptimization::Exposure(exposure)) => {
                match exposure.prepare(budget)? {
                    PreparedExposure::Fixed(weights) => return Ok(Self::Fixed(limits, weights)),
                    PreparedExposure::Variable(weights) => {
                        OptimizationWeights::Exposure(exposure, weights)
                    }
                }
            }
        };
        Ok(Self::Variable(weights))
    }
}

pub(super) enum OptimizationWeights<'a> {
    Unconstrained(StartingWeights),
    Turnover(&'a Turnover, TurnoverWeights),
    Trade(&'a TradeLimits, Box<TradeWeights>),
    Exposure(&'a ExposureLimits, ExposureWeights),
    Holding(ExposureWeights),
}

pub(super) struct ObjectiveBound {
    pub(super) numerator: OnlyDecimal,
    pub(super) denominator: OnlyDecimal,
}

pub(super) struct Movement<'a> {
    pub(super) asset: usize,
    pub(super) anchor: Option<usize>,
    pub(super) direction: &'a OnlyDecimal,
}

impl Movement<'_> {
    pub(super) fn project(
        &self,
        coefficients: &[OnlyDecimal],
    ) -> Result<OnlyDecimal, PortfolioError> {
        let coefficient = &coefficients[self.asset];
        if let Some(anchor) = self.anchor {
            let spread = only_subtract(coefficient, &coefficients[anchor])?;
            Ok(only_multiply(&spread, self.direction)?)
        } else {
            Ok(only_multiply(coefficient, self.direction)?)
        }
    }
}

impl OptimizationWeights<'_> {
    pub(super) fn movements(&self) -> impl ExactSizeIterator<Item = Movement<'_>> {
        // 暴露和持仓约束以组合投资额等式守恒，其余模式由锚点吸收反向位移。
        let (movements, assets, anchor): (&[_], Option<&[usize]>, Option<usize>) = match self {
            Self::Unconstrained(initial) => (&initial.movements, None, Some(initial.anchor)),
            Self::Turnover(_, weights) => (
                &weights.starting.movements,
                Some(&weights.assets),
                Some(weights.assets[weights.starting.anchor]),
            ),
            Self::Trade(_, weights) => (
                &weights.starting.movements,
                Some(&weights.assets),
                Some(weights.assets[weights.starting.anchor]),
            ),
            Self::Exposure(_, weights) | Self::Holding(weights) => (&weights.movements, None, None),
        };
        movements.iter().map(move |(coordinate, direction)| {
            let asset = assets.map_or(*coordinate, |axis| axis[*coordinate]);
            Movement {
                asset,
                anchor,
                direction,
            }
        })
    }

    pub(super) fn constraints(
        &self,
        width: usize,
    ) -> Result<(Vec<Vec<OnlyDecimal>>, Vec<OnlyDecimal>), PortfolioError> {
        match self {
            Self::Unconstrained(initial) => initial.constraints(width),
            Self::Turnover(_, weights) => weights.constraints(width),
            Self::Trade(_, weights) => weights.constraints(width),
            Self::Exposure(_, weights) | Self::Holding(weights) => weights.constraints(width),
        }
    }

    pub(super) fn initial_asset_weights(&self) -> Result<Cow<'_, [OnlyDecimal]>, PortfolioError> {
        match self {
            Self::Unconstrained(initial) => Ok(Cow::Borrowed(&initial.weights)),
            Self::Turnover(_, weights) => {
                Ok(Cow::Owned(weights.aggregate(&weights.starting.weights)?))
            }
            Self::Trade(_, weights) => Ok(Cow::Owned(
                weights.aggregate(&weights.starting.weights, &"1".parse()?)?,
            )),
            Self::Exposure(_, weights) | Self::Holding(weights) => {
                Ok(Cow::Borrowed(&weights.starting))
            }
        }
    }

    pub(super) fn recover(
        &self,
        displacements: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        match self {
            Self::Unconstrained(initial) => initial.recover(displacements, denominator),
            Self::Turnover(_, weights) => weights.starting.recover(displacements, denominator),
            Self::Trade(_, weights) => weights.starting.recover(displacements, denominator),
            Self::Exposure(_, weights) | Self::Holding(weights) => {
                weights.recover(displacements, denominator)
            }
        }
    }

    pub(super) fn continuous_asset_weights<'a>(
        &self,
        numerators: &'a [OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
    ) -> Result<Cow<'a, [OnlyDecimal]>, PortfolioError> {
        match self {
            Self::Unconstrained(_) | Self::Holding(_) => {
                validate_weights(numerators, denominator, budget)?;
                Ok(Cow::Borrowed(numerators))
            }
            Self::Turnover(limit, weights) => {
                let aggregate = weights.aggregate(numerators)?;
                limit.verify(&aggregate, denominator, budget)?;
                Ok(Cow::Owned(aggregate))
            }
            Self::Trade(limits, weights) => {
                let aggregate = weights.aggregate(numerators, denominator)?;
                limits.verify(&aggregate, denominator, budget)?;
                Ok(Cow::Owned(aggregate))
            }
            Self::Exposure(limits, _) => {
                limits.verify(numerators, denominator, budget)?;
                Ok(Cow::Borrowed(numerators))
            }
        }
    }

    pub(super) fn publish(
        &self,
        selected: &[Selected<'_>],
        budget: &Budget,
        numerators: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<(Allocation, Vec<OnlyDecimal>), PortfolioError> {
        let (allocation, published, limits) = match self {
            Self::Unconstrained(_) => return publish(selected, budget, numerators),
            Self::Holding(weights) => {
                return weights.publish(selected, budget, numerators, denominator);
            }
            Self::Turnover(limit, weights) => {
                let (allocation, published) =
                    weights.publish(selected, budget, numerators, denominator)?;
                (allocation, published, LinearOptimization::Turnover(limit))
            }
            Self::Trade(limits, weights) => {
                let (allocation, published) =
                    weights.publish(selected, budget, numerators, denominator)?;
                (allocation, published, LinearOptimization::Limits(limits))
            }
            Self::Exposure(limits, weights) => {
                let (allocation, published) =
                    weights.publish(selected, budget, numerators, denominator)?;
                (allocation, published, LinearOptimization::Exposure(limits))
            }
        };
        limits.verify(&published, &"1".parse()?, budget)?;
        Ok((allocation, published))
    }
}

pub(super) fn publish_single_unit(
    selected: &[Selected<'_>],
    budget: &Budget,
    weights: &[OnlyDecimal],
    limits: Option<LinearOptimization<'_>>,
) -> Result<Allocation, PortfolioError> {
    let (allocation, published) = publish(selected, budget, weights)?;
    if let Some(limits) = limits {
        limits.verify(&published, &"1".parse()?, budget)?;
    }
    Ok(allocation)
}

pub(super) fn publish_fixed(
    selected: &[Selected<'_>],
    budget: &Budget,
    limits: LinearOptimization<'_>,
    fixed_weights: &[OnlyDecimal],
) -> Result<(Allocation, Vec<OnlyDecimal>), PortfolioError> {
    let (allocation, published) = publish(selected, budget, fixed_weights)?;
    limits.verify(&published, &"1".parse()?, budget)?;
    if published.as_slice() != fixed_weights {
        return Err(numeric(
            "published weights differ from the unique feasible allocation",
        ));
    }
    Ok((allocation, published))
}
