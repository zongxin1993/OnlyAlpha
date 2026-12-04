//! 每周选择动量前十并等权分配的原生组合策略。

use crate::callback::{
    PortfolioContext, PortfolioDecision, PortfolioStrategy, StrategyError, StrategyResult,
    TargetWeight,
};
use onlyalpha_portfolio::{
    Candidate, Constraints, PortfolioError, Selection, Weighting, construct,
};

pub struct WeeklyMomentumTop10;

impl PortfolioStrategy for WeeklyMomentumTop10 {
    const ENTRY_POINT: &'static str = "weekly_momentum_top10";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["momentum"];

    fn on_rebalance(&self, ctx: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        if !ctx.open_orders.is_empty() {
            return PortfolioDecision::hold("存在未完结订单");
        }
        let momentum = Self::FACTORS[0];
        if !ctx.universe.aliases().any(|alias| alias == momentum) {
            return Err(StrategyError::UndeclaredFactor(momentum.into()));
        }
        let candidates = ctx
            .universe
            .rows()
            .iter()
            .map(|row| {
                Ok(Candidate {
                    instrument: row.instrument.clone(),
                    score: row.factors.get(momentum)?.cloned(),
                })
            })
            .collect::<StrategyResult<Vec<_>>>()?;
        let allocation = match construct(
            &candidates,
            Selection::TopK(10),
            Weighting::Equal,
            &Constraints {
                invested_weight: "1".parse()?,
                max_weight: "1".parse()?,
                min_cash_weight: "0".parse()?,
            },
        ) {
            Ok(allocation) => allocation,
            Err(PortfolioError::InsufficientCandidates { .. }) => {
                return PortfolioDecision::hold("有效动量标的不足十只");
            }
            Err(error) => return Err(StrategyError::Callback(error.to_string())),
        };
        let targets = allocation
            .weights
            .into_iter()
            .map(|(instrument, weight)| TargetWeight { instrument, weight })
            .collect();
        PortfolioDecision::target_weights_unlisted_zero(ctx.universe, targets, "每周动量前十等权")
    }
}
