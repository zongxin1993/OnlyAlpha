use onlyalpha_strategy::callback::{
    InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyError, StrategyParameter,
    StrategyResult,
};

pub struct MovingAverageStrategy;

impl InstrumentStrategy for MovingAverageStrategy {
    const ENTRY_POINT: &'static str = "moving_average_strategy";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["fast", "slow"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let (Some(fast), Some(slow)) = (ctx.factors.get("fast")?, ctx.factors.get("slow")?) else {
            return InstrumentDecision::hold("均线缺值");
        };
        if fast > slow {
            let Some(StrategyParameter::Decimal(target)) = ctx.params.get("target_quantity") else {
                return Err(StrategyError::InvalidInput(
                    "target_quantity must be a decimal",
                ));
            };
            InstrumentDecision::target_quantity(target.clone(), "快线高于慢线")
        } else if fast < slow {
            InstrumentDecision::target_quantity("0".parse()?, "快线低于慢线")
        } else {
            InstrumentDecision::hold("均线持平")
        }
    }
}
