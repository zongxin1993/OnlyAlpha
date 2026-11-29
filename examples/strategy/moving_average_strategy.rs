use onlyalpha_strategy::callback::{
    InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyResult,
};

pub struct MovingAverageStrategy;

impl InstrumentStrategy for MovingAverageStrategy {
    const FACTORS: &'static [&'static str] = &["fast", "slow"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let (Some(fast), Some(slow)) = (ctx.factors.get("fast")?, ctx.factors.get("slow")?) else {
            return InstrumentDecision::hold("均线缺值");
        };
        if fast > slow {
            InstrumentDecision::target_quantity("100".parse()?, "快线高于慢线")
        } else if fast < slow {
            InstrumentDecision::target_quantity("0".parse()?, "快线低于慢线")
        } else {
            InstrumentDecision::hold("均线持平")
        }
    }
}
