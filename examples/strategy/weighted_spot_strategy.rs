use onlyalpha_runtime::research::time_series::Descriptive;
use onlyalpha_strategy::{
    callback::{
        InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyError,
        StrategyParameter, StrategyResult,
    },
    weighted::{self, LongAction},
};
use std::collections::BTreeMap;

pub struct WeightedSpotStrategy;

impl InstrumentStrategy for WeightedSpotStrategy {
    const ENTRY_POINT: &'static str = "weighted_spot_strategy";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &[];

    fn declared_factors(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<Vec<&str>> {
        weighted::aliases(params)
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        match weighted::long_action(ctx, Descriptive::weighted_signal)? {
            LongAction::Open => {
                let q = match ctx.params.get("target_quantity") {
                    Some(StrategyParameter::Decimal(q)) if !q.is_negative() && !q.is_zero() => q,
                    _ => {
                        return Err(StrategyError::InvalidInput(
                            "positive target quantity required",
                        ));
                    }
                };
                InstrumentDecision::target_quantity(q.clone(), "blend-open")
            }
            LongAction::Close(_) => {
                InstrumentDecision::target_quantity("0".parse()?, "blend-close")
            }
            LongAction::Hold => InstrumentDecision::hold("blend-hold"),
        }
    }
}
