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
        Ok(conditions::plan(params)?.aliases())
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        conditions::action(ctx)?
            .contract_decision(ctx, ["condition-open", "condition-close", "condition-hold"])
    }
}
