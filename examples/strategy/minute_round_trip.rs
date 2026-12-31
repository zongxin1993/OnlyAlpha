//! 窗口内两次信号。策略参数来自冻结定义，价格和时间不从未来行情推断。

use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyTimeInForce},
    numeric::OnlyDecimal,
    strategy::OrderIntent,
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
};
use onlyalpha_strategy::callback::{
    InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyError, StrategyParameter,
    StrategyResult,
};

pub struct SpotRoundTrip;
pub struct UsdmDayLong;

fn positive(ctx: &InstrumentContext<'_>, name: &str) -> StrategyResult<OnlyDecimal> {
    match ctx.params.get(name) {
        Some(StrategyParameter::Decimal(value)) if !value.is_zero() && !value.is_negative() => {
            Ok(value.clone())
        }
        _ => Err(StrategyError::InvalidInput("positive decimal required")),
    }
}

#[derive(PartialEq, Eq)]
enum Signal {
    Open,
    CancelEntry,
    Close,
    Hold,
}

fn signal(ctx: &InstrumentContext<'_>, spot: bool) -> StrategyResult<Signal> {
    let (Some(StrategyParameter::Integer(open)), Some(StrategyParameter::Integer(close))) =
        (ctx.params.get("open_at_ns"), ctx.params.get("close_at_ns"))
    else {
        return Err(StrategyError::InvalidInput("minute signals required"));
    };
    const MINUTE: i64 = 60_000_000_000;
    if ctx.params.len() != 5 + onlyalpha_strategy::management::Management::count(ctx.params)
        || *open <= 0
        || open >= close
        || open % MINUTE != 0
        || close % MINUTE != 0
        || (if spot {
            !ctx.instrument.to_string().ends_with("USDT.BINANCE")
        } else {
            ctx.instrument.to_string() != "BTCUSDT-PERP.BINANCE"
        })
        || ctx.time.as_of != ctx.time.visible_until
        || ctx.account.timestamp != ctx.time.as_of
    {
        return Err(StrategyError::InvalidInput(
            "invalid minute strategy binding",
        ));
    }
    if ctx.time.as_of == &OnlyTimestamp::from_unix_nanos((*close).into())
        && matches!(
            ctx.params.get("cancel_on_reverse"),
            Some(StrategyParameter::Integer(1))
        )
        && matches!(ctx.open_orders,[order] if order.side==OnlyOrderSide::Buy)
        && ctx.factors.get("close")?.is_some()
    {
        return Ok(Signal::CancelEntry);
    }
    if ctx.factors.get("close")?.is_none() || !ctx.open_orders.is_empty() {
        return Ok(Signal::Hold);
    }
    if ctx.time.as_of == &OnlyTimestamp::from_unix_nanos((*open).into()) && ctx.position.is_none() {
        Ok(Signal::Open)
    } else if ctx.time.as_of == &OnlyTimestamp::from_unix_nanos((*close).into())
        && ctx
            .position
            .is_some_and(|p| p.side() == OnlyPositionSide::Long)
    {
        Ok(Signal::Close)
    } else {
        Ok(Signal::Hold)
    }
}

impl InstrumentStrategy for SpotRoundTrip {
    const ENTRY_POINT: &'static str = "official_minute_spot_round_trip";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let target = positive(ctx, "target_quantity")?;
        match signal(ctx, true)? {
            Signal::Open => InstrumentDecision::target_quantity(target, "open-spot"),
            Signal::Close => InstrumentDecision::target_quantity("0".parse()?, "close-spot"),
            Signal::CancelEntry => Ok(InstrumentDecision::cancel_entry()),
            Signal::Hold => InstrumentDecision::hold("hold-spot"),
        }
    }
}

impl InstrumentStrategy for UsdmDayLong {
    const ENTRY_POINT: &'static str = "official_minute_usdm_day_long";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let quantity = positive(ctx, "quantity")?;
        let (side, effect, constraint, price, reason) = match signal(ctx, false)? {
            Signal::Open => (
                OnlyOrderSide::Buy,
                OnlyPositionEffect::Open,
                OnlyExposureConstraint::None,
                ctx.limit_price(OnlyOrderSide::Buy)?,
                "open on day signal",
            ),
            Signal::Close => (
                OnlyOrderSide::Sell,
                OnlyPositionEffect::Close,
                OnlyExposureConstraint::ReduceOnly,
                ctx.limit_price(OnlyOrderSide::Sell)?,
                "reduce on day signal",
            ),
            Signal::CancelEntry => return Ok(InstrumentDecision::cancel_entry()),
            Signal::Hold => return InstrumentDecision::hold("hold-perpetual"),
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
