//! 最小 CVaR 和稳健收益目标共用的交易约束接线。

use super::{
    Allocation, Budget, PortfolioError, Selected,
    capped_allocation::{StartingWeights, publish},
    numeric,
    trade_constraints::{PreparedTrade, TradeLimits, TradeWeights},
    turnover::{Turnover, TurnoverWeights},
};
use onlyalpha_domain::numeric::OnlyDecimal;

#[derive(Clone, Copy)]
pub(super) enum TradeOptimization<'a> {
    Turnover(&'a Turnover),
    Limits(&'a TradeLimits),
}

impl TradeOptimization<'_> {
    pub(super) fn allows_single_unit(
        self,
        asset: usize,
        budget: &Budget,
    ) -> Result<bool, PortfolioError> {
        match self {
            Self::Turnover(limit) => limit.allows_single_unit(asset, budget),
            Self::Limits(limits) => limits.allows_single_unit(asset, budget),
        }
    }
}

pub(super) enum OptimizationStart<'a> {
    Unconstrained(StartingWeights),
    Constrained(ConstrainedWeights<'a>),
    Fixed(&'a TradeLimits, Vec<OnlyDecimal>),
}

impl<'a> OptimizationStart<'a> {
    pub(super) fn new(
        asset_count: usize,
        budget: &Budget,
        trading: Option<TradeOptimization<'a>>,
    ) -> Result<Self, PortfolioError> {
        match trading {
            None => Ok(Self::Unconstrained(StartingWeights::new(
                asset_count,
                budget,
            )?)),
            Some(TradeOptimization::Turnover(limit)) => Ok(Self::Constrained(
                ConstrainedWeights::Turnover(limit, limit.prepare(budget)?),
            )),
            Some(TradeOptimization::Limits(limits)) => match limits.prepare(budget)? {
                PreparedTrade::Fixed(weights) => Ok(Self::Fixed(limits, weights)),
                PreparedTrade::Variable(weights) => Ok(Self::Constrained(
                    ConstrainedWeights::Limits(limits, weights),
                )),
            },
        }
    }
}

pub(super) enum ConstrainedWeights<'a> {
    Turnover(&'a Turnover, TurnoverWeights),
    Limits(&'a TradeLimits, TradeWeights),
}

impl ConstrainedWeights<'_> {
    pub(super) fn starting(&self) -> &StartingWeights {
        match self {
            Self::Turnover(_, weights) => &weights.starting,
            Self::Limits(_, weights) => &weights.starting,
        }
    }

    pub(super) fn asset_at(&self, coordinate: usize) -> usize {
        match self {
            Self::Turnover(_, weights) => weights.assets[coordinate],
            Self::Limits(_, weights) => weights.assets[coordinate],
        }
    }

    pub(super) fn constraints(
        &self,
        width: usize,
    ) -> Result<(Vec<Vec<OnlyDecimal>>, Vec<OnlyDecimal>), PortfolioError> {
        match self {
            Self::Turnover(_, weights) => weights.constraints(width),
            Self::Limits(_, weights) => weights.constraints(width),
        }
    }

    pub(super) fn aggregate(
        &self,
        numerators: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        match self {
            Self::Turnover(_, weights) => weights.aggregate(numerators),
            Self::Limits(_, weights) => weights.aggregate(numerators, denominator),
        }
    }

    pub(super) fn verify(
        &self,
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
    ) -> Result<(), PortfolioError> {
        match self {
            Self::Turnover(limit, _) => limit.verify(weights, denominator, budget),
            Self::Limits(limits, _) => limits.verify(weights, denominator, budget),
        }
    }

    pub(super) fn publish(
        &self,
        selected: &[Selected<'_>],
        budget: &Budget,
        numerators: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<(Allocation, Vec<OnlyDecimal>), PortfolioError> {
        let (allocation, published) = match self {
            Self::Turnover(_, weights) => {
                weights.publish(selected, budget, numerators, denominator)
            }
            Self::Limits(_, weights) => weights.publish(selected, budget, numerators, denominator),
        }?;
        self.verify(&published, &"1".parse()?, budget)?;
        Ok((allocation, published))
    }
}

pub(super) fn publish_single_unit(
    selected: &[Selected<'_>],
    budget: &Budget,
    weights: &[OnlyDecimal],
    trading: Option<TradeOptimization<'_>>,
) -> Result<Allocation, PortfolioError> {
    let (allocation, published) = publish(selected, budget, weights)?;
    match trading {
        Some(TradeOptimization::Turnover(limit)) => {
            limit.verify(&published, &"1".parse()?, budget)?;
        }
        Some(TradeOptimization::Limits(limits)) => {
            limits.verify(&published, &"1".parse()?, budget)?;
        }
        None => {}
    }
    Ok(allocation)
}

pub(super) fn publish_fixed(
    selected: &[Selected<'_>],
    budget: &Budget,
    limits: &TradeLimits,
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
