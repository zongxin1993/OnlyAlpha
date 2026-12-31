use onlyalpha_strategy::{
    callback::{InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyResult},
    weighted,
};

pub struct ThresholdSpotStrategy;

impl InstrumentStrategy for ThresholdSpotStrategy {
    const ENTRY_POINT: &'static str = "threshold_spot_strategy";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["signal"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        weighted::threshold_action(ctx)?
            .spot_decision(ctx, ["threshold-open", "threshold-close", "threshold-hold"])
    }
}
