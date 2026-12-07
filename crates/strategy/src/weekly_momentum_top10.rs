//! 每周按动量选取十只等权标的，可限制主动换出数量。

use crate::callback::{
    PortfolioContext, PortfolioDecision, PortfolioStrategy, StrategyError, StrategyParameter,
    StrategyResult, TargetWeight,
};
use onlyalpha_portfolio::{
    Candidate, Constraints, PortfolioError, Selection, Weighting, construct,
};

const PORTFOLIO_SIZE: usize = 10;

/// 冻结整数参数 `max_replacements` 可选。设置后启用 Top-K Dropout。
pub struct WeeklyMomentumTop10;

impl PortfolioStrategy for WeeklyMomentumTop10 {
    const ENTRY_POINT: &'static str = "weekly_momentum_top10";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["momentum"];

    fn on_rebalance(&self, ctx: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        let max_replacements = match ctx.params.get("max_replacements") {
            None => None,
            Some(StrategyParameter::Integer(value @ 0..=10)) => Some(*value as usize),
            Some(_) => {
                return Err(StrategyError::InvalidInput(
                    "max_replacements must be an integer from 0 to 10",
                ));
            }
        };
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
        let holdings;
        let (selection, reason) = if let Some(max_replacements) = max_replacements {
            holdings = ctx
                .positions
                .iter()
                .filter(|position| !position.quantity().is_zero())
                .map(|position| position.instrument().clone())
                .collect::<Vec<_>>();
            (
                Selection::TopKDropout {
                    k: PORTFOLIO_SIZE,
                    max_replacements,
                    holdings: &holdings,
                },
                "每周动量前十等权，限制换仓",
            )
        } else {
            (Selection::TopK(PORTFOLIO_SIZE), "每周动量前十等权")
        };
        let allocation = match construct(
            &candidates,
            selection,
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
            Err(PortfolioError::MissingHoldingCoverage(_)) => {
                return PortfolioDecision::hold("当前持仓缺少候选或动量评分");
            }
            Err(error) => return Err(StrategyError::Callback(error.to_string())),
        };
        let targets = allocation
            .weights
            .into_iter()
            .map(|(instrument, weight)| TargetWeight { instrument, weight })
            .collect();
        PortfolioDecision::target_weights_unlisted_zero(ctx.universe, targets, reason)
    }
}
