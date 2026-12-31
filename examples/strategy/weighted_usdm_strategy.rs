use onlyalpha_runtime::research::time_series::Descriptive;
use onlyalpha_strategy::callback::StrategyParameter;
use onlyalpha_strategy::{
    callback::{InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyResult},
    weighted,
};
use std::collections::BTreeMap;

pub struct WeightedUsdmStrategy;

impl InstrumentStrategy for WeightedUsdmStrategy {
    const ENTRY_POINT: &'static str = "weighted_usdm_strategy";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &[];

    fn declared_factors(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<Vec<&str>> {
        weighted::aliases(params)
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        weighted::long_action(ctx, Descriptive::weighted_signal)?
            .contract_decision(ctx, ["blend-open", "blend-close", "blend-hold"])
    }
}
