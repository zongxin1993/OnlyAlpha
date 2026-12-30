use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyTimeInForce},
    strategy::OrderIntent,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
};
use onlyalpha_runtime::research::time_series::Descriptive;
use onlyalpha_strategy::{
    callback::{
        InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyError,
        StrategyParameter, StrategyResult,
    },
    weighted::{self, LongAction},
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
        let decimal = |name: &str| match ctx.params.get(name) {
            Some(StrategyParameter::Decimal(q)) if !q.is_negative() && !q.is_zero() => {
                Ok(q.clone())
            }
            _ => Err(StrategyError::InvalidInput("positive decimal required")),
        };
        let (side, effect, constraint, quantity, price, reason) =
            match weighted::long_action(ctx, Descriptive::weighted_signal)? {
                LongAction::Open => (
                    OnlyOrderSide::Buy,
                    OnlyPositionEffect::Open,
                    OnlyExposureConstraint::None,
                    decimal("quantity")?,
                    decimal("buy_limit")?,
                    "blend-open",
                ),
                LongAction::Close(actual) => (
                    OnlyOrderSide::Sell,
                    OnlyPositionEffect::Close,
                    OnlyExposureConstraint::ReduceOnly,
                    actual,
                    decimal("sell_limit")?,
                    "blend-close",
                ),
                LongAction::Hold => return InstrumentDecision::hold("blend-hold"),
            };
        let execution = OnlyExecutionIntent::new(
            side,
            OnlyPositionSide::Long,
            effect,
            OnlyCloseScope::Any,
            constraint,
            OnlyPositionMode::Netting,
        )?;
        InstrumentDecision::contract_order(OrderIntent::contract_limit(
            ctx.instrument.clone(),
            execution,
            quantity,
            price,
            OnlyTimeInForce::Gtc,
            reason,
        )?)
    }
}
