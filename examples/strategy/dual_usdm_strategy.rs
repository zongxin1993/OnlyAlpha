use onlyalpha_strategy::{
    callback::{InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyResult},
    weighted,
};

pub struct DualUsdmStrategy;

impl InstrumentStrategy for DualUsdmStrategy {
    const ENTRY_POINT: &'static str = "dual_usdm_strategy";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["entry_signal", "exit_signal"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        weighted::dual_action(ctx)?.contract_decision(ctx, ["dual-open", "dual-close", "dual-hold"])
    }
}
