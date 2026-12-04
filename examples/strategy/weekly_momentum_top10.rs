use onlyalpha_strategy::callback::{
    PortfolioContext, PortfolioDecision, PortfolioStrategy, StrategyResult,
};
use onlyalpha_strategy::weekly_momentum_top10::WeeklyMomentumTop10 as SharedWeeklyMomentumTop10;

pub struct WeeklyMomentumTop10;

impl PortfolioStrategy for WeeklyMomentumTop10 {
    const ENTRY_POINT: &'static str = SharedWeeklyMomentumTop10::ENTRY_POINT;
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = SharedWeeklyMomentumTop10::FACTORS;

    fn on_rebalance(&self, ctx: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        SharedWeeklyMomentumTop10::INSTANCE.on_rebalance(ctx)
    }
}
