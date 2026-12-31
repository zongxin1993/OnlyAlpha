//! 单标的净多仓的首次止盈。委托数量和剩余目标量使用同一份冻结网格。
use crate::{
    callback::{InstrumentContext, InstrumentDecision, StrategyError, StrategyResult},
    management::ExitMode,
    weighted::LongAction,
};
use onlyalpha_domain::{
    enums::OnlyOrderSide,
    market_rules::OnlyStaticLimitRules,
    numeric::{OnlyDecimal, only_add, only_multiply, only_quantize, only_remainder, only_subtract},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartialExit {
    pub trigger_bps: i64,
    pub close_bps: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Reduction {
    pub sell: OnlyDecimal,
    pub remaining: OnlyDecimal,
}

impl PartialExit {
    pub fn line(self, cost: &OnlyDecimal) -> StrategyResult<OnlyDecimal> {
        only_add(
            cost,
            &super::management::scaled(cost, self.trigger_bps, "0.0001")?,
        )
        .map_err(Into::into)
    }

    /// 只向下取整本次卖量。两边都须达到最小数量和按当前卖出价计算的最低名义额。
    /// 余仓真正退出时仍须按其当时的价格通过交易准入。
    pub fn split(
        self,
        held: &OnlyDecimal,
        sell_limit: &OnlyDecimal,
        rules: &OnlyStaticLimitRules,
    ) -> StrategyResult<Option<Reduction>> {
        let Some(split) = split_lots(held, self.close_bps, rules.quantity_step())? else {
            return Ok(None);
        };
        let price = only_multiply(sell_limit, rules.multiplier())?;
        for quantity in [&split.sell, &split.remaining] {
            let amount = only_multiply(quantity, &price)?;
            if rules
                .minimum_quantity()
                .as_ref()
                .is_some_and(|min| quantity < min)
                || rules
                    .minimum_notional()
                    .as_ref()
                    .is_some_and(|min| &amount < min)
            {
                return Ok(None);
            }
        }
        Ok(Some(split))
    }
}

fn split_lots(
    held: &OnlyDecimal,
    bps: i64,
    step: &OnlyDecimal,
) -> StrategyResult<Option<Reduction>> {
    if !(1..10000).contains(&bps)
        || held.is_negative()
        || step.is_negative()
        || step.is_zero()
        || !only_remainder(held, step)?.is_zero()
    {
        return Err(StrategyError::InvalidInput("invalid partial exit lots"));
    }
    let raw = super::management::scaled(held, bps, "0.0001")?;
    // 去掉不足一手的尾量后再还原步长精度，避免比例乘法的尾零进入数量原件。
    let lots = only_subtract(&raw, &only_remainder(&raw, step)?)?;
    let sell = only_quantize(&lots, step)?;
    let remaining = only_subtract(held, &sell)?;
    Ok((!sell.is_zero() && !remaining.is_zero()).then_some(Reduction { sell, remaining }))
}

impl Reduction {
    pub(crate) fn decision(
        self,
        mode: ExitMode,
        ctx: &InstrumentContext<'_>,
    ) -> StrategyResult<InstrumentDecision> {
        if mode == ExitMode::SpotTarget {
            InstrumentDecision::target_quantity(self.remaining, "partial-take-profit")
        } else {
            LongAction::Close(self.sell).contract_decision(ctx, ["partial-take-profit"; 3])
        }
    }
}

impl InstrumentContext<'_> {
    /// 减仓单在途时继续向订单时钟传递清仓信号。缺少余量时只观察，不能据此发单。
    pub fn should_observe_exit(&self) -> bool {
        self.params.contains_key("partial_close_bps")
            && matches!((self.position, self.open_orders), (Some(p), [order])
                if p.instrument() == self.instrument && &order.instrument == self.instrument
                   && p.side() == onlyalpha_domain::trading::OnlyPositionSide::Long
                   && order.reduces_exposure && order.side == OnlyOrderSide::Sell
                   && order.remaining_quantity.as_ref().is_none_or(|q| !q.is_negative() && !q.is_zero() && q < p.quantity()))
    }
}

#[cfg(test)]
#[path = "tests/partial.rs"]
mod tests;
