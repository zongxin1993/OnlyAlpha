use onlyalpha_domain::numeric::OnlyDecimal;
use onlyalpha_strategy::callback::{
    PortfolioContext, PortfolioDecision, PortfolioStrategy, StrategyResult, TargetWeight,
};

pub struct WeeklyMomentumTop10;

impl PortfolioStrategy for WeeklyMomentumTop10 {
    const FACTORS: &'static [&'static str] = &["momentum"];

    fn on_rebalance(&self, ctx: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        if !ctx.open_orders.is_empty() {
            return PortfolioDecision::hold("存在未完结订单");
        }
        let ranked = ctx.universe.rank_descending("momentum")?;
        if ranked.len() < 10 {
            return PortfolioDecision::hold("有效动量标的不足十只");
        }
        let weight: OnlyDecimal = "0.10".parse()?;
        let weights = ranked[..10]
            .iter()
            .map(|instrument| TargetWeight {
                instrument: (*instrument).clone(),
                weight: weight.clone(),
            })
            .collect();
        PortfolioDecision::target_weights_unlisted_zero(ctx.universe, weights, "每周动量前十等权")
    }
}
