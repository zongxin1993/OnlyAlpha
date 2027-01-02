use onlyalpha_strategy::callback::{
    InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyParameter, StrategyResult,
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
            let management = onlyalpha_strategy::management::Management::parse(ctx.params)?;
            if management.partial.is_some()
                || management.controls_size()
                || management.has_daily_reduction()
                || ctx
                    .params
                    .get("target_quantity")
                    .is_some_and(StrategyParameter::dynamic_size)
            {
                if let Some(position) = ctx.position {
                    return InstrumentDecision::target_quantity(
                        position.quantity().clone(),
                        "快线高于慢线",
                    );
                }
                if !ctx.open_orders.is_empty() {
                    return InstrumentDecision::hold("买单在途");
                }
            }
            onlyalpha_strategy::weighted::LongAction::Open.spot_decision(ctx, ["快线高于慢线"; 3])
        } else if fast < slow {
            InstrumentDecision::target_quantity("0".parse()?, "快线低于慢线")
        } else {
            InstrumentDecision::hold("均线持平")
        }
    }
}
