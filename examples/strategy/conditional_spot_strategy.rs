use onlyalpha_strategy::callback::StrategyParameter;
use onlyalpha_strategy::{
    callback::{InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyResult},
    conditions,
};
use std::collections::BTreeMap;

pub struct ConditionalSpotStrategy;

impl InstrumentStrategy for ConditionalSpotStrategy {
    const ENTRY_POINT: &'static str = "conditional_spot_strategy";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &[];

    fn declared_factors(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<Vec<&str>> {
        conditions::declared_aliases(params)
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        // 宿主统一处理日内限制、连亏暂停、时段撤单和分档止盈。减仓在途时仍传递清仓信号。
        conditions::action(ctx)?
            .spot_decision(ctx, ["condition-open", "condition-close", "condition-hold"])
    }
}
