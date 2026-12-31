use onlyalpha_strategy::callback::StrategyParameter;
use onlyalpha_strategy::{
    callback::{InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyResult},
    conditions,
};
use std::collections::BTreeMap;

pub struct ConditionalUsdmStrategy;

impl InstrumentStrategy for ConditionalUsdmStrategy {
    const ENTRY_POINT: &'static str = "conditional_usdm_strategy";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &[];

    fn declared_factors(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<Vec<&str>> {
        conditions::declared_aliases(params)
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        // 日内限制、连亏暂停和时段撤单由宿主在收到意图后统一处理。
        conditions::action(ctx)?
            .contract_decision(ctx, ["condition-open", "condition-close", "condition-hold"])
    }
}
