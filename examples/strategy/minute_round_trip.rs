//! 窗口内两次信号。策略参数来自冻结定义，价格和时间不从未来行情推断。

use onlyalpha_domain::{enums::OnlyOrderSide, time::OnlyTimestamp, trading::OnlyPositionSide};
use onlyalpha_strategy::callback::{
    InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyError, StrategyParameter,
    StrategyResult,
};
use onlyalpha_strategy::weighted::LongAction;

pub struct SpotRoundTrip;
pub struct UsdmDayLong;

fn signal(ctx: &InstrumentContext<'_>, spot: bool) -> StrategyResult<LongAction> {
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
        return Ok(LongAction::CancelEntry);
    }
    if ctx.factors.get("close")?.is_none()
        || (!ctx.open_orders.is_empty() && !ctx.should_observe_exit())
    {
        return Ok(LongAction::Hold);
    }
    if ctx.time.as_of == &OnlyTimestamp::from_unix_nanos((*open).into()) && ctx.position.is_none() {
        Ok(LongAction::Open)
    } else if ctx.time.as_of == &OnlyTimestamp::from_unix_nanos((*close).into())
        && ctx
            .position
            .is_some_and(|p| p.side() == OnlyPositionSide::Long)
    {
        Ok(LongAction::Close(
            ctx.position
                .ok_or(StrategyError::InvalidInput("missing position"))?
                .quantity()
                .clone(),
        ))
    } else {
        Ok(LongAction::Hold)
    }
}

impl InstrumentStrategy for SpotRoundTrip {
    const ENTRY_POINT: &'static str = "official_minute_spot_round_trip";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        signal(ctx, true)?.spot_decision(ctx, ["open-spot", "close-spot", "hold-spot"])
    }
}

impl InstrumentStrategy for UsdmDayLong {
    const ENTRY_POINT: &'static str = "official_minute_usdm_day_long";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        signal(ctx, false)?.contract_decision(
            ctx,
            [
                "open on day signal",
                "reduce on day signal",
                "hold-perpetual",
            ],
        )
    }
}
