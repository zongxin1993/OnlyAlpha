use onlyalpha_strategy::{
    callback::{InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyResult},
    weighted::long_when,
};

pub struct MovingAverageUsdmStrategy;

impl InstrumentStrategy for MovingAverageUsdmStrategy {
    const ENTRY_POINT: &'static str = "moving_average_usdm_strategy";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["fast", "slow"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let pair = ctx.factors.get("fast")?.zip(ctx.factors.get("slow")?);
        let open = pair.is_some_and(|(fast, slow)| fast > slow);
        let close = pair.is_some_and(|(fast, slow)| fast < slow);
        long_when(ctx, open, close)?
            .contract_decision(ctx, ["average-open", "average-close", "average-hold"])
    }
}
