//! 单标的净多仓的分档止盈。委托数量和剩余目标量使用同一份冻结网格。
use crate::{
    callback::{InstrumentContext, InstrumentDecision, StrategyError, StrategyResult},
    management::{ExitMode, Management},
    weighted::LongAction,
};
use onlyalpha_domain::{
    enums::OnlyOrderSide,
    market_rules::OnlyStaticLimitRules,
    numeric::{OnlyDecimal, only_add, only_multiply, only_quantize, only_remainder, only_subtract},
};

/// 一次成交可直接达到第二档。档位与成交笔数分别记录。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PartialStage {
    First,
    Second,
}

impl PartialStage {
    pub fn reason(self) -> &'static str {
        match self {
            Self::First => "partial-take-profit",
            Self::Second => "partial-take-profit-2",
        }
    }

    pub fn from_reason(reason: &str) -> Option<Self> {
        [Self::First, Self::Second]
            .into_iter()
            .find(|s| s.reason() == reason)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartialExit {
    pub trigger_bps: i64,
    /// 按实际初仓计算的累计减仓比例。
    pub close_bps: i64,
}

impl Management {
    /// 仅选择当前收盘能达到的最高未成交档。跳档时合并成一笔。
    pub fn partial_target(
        self,
        cost: &OnlyDecimal,
        close: &OnlyDecimal,
        filled: Option<PartialStage>,
    ) -> StrategyResult<Option<(PartialStage, PartialExit)>> {
        for (stage, plan) in [
            (PartialStage::Second, self.second_partial),
            (PartialStage::First, self.partial),
        ] {
            if filled < Some(stage)
                && let Some(plan) = plan
                && close >= &plan.line(cost)?
            {
                return Ok(Some((stage, plan)));
            }
        }
        Ok(None)
    }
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

    /// 先向下取整累计应卖量，再扣除已成交量。本次卖量和余仓都须满足最小交易限制。
    /// 余仓真正退出时仍须按其当时的价格通过交易准入。
    pub fn split(
        self,
        initial: &OnlyDecimal,
        held: &OnlyDecimal,
        sell_limit: &OnlyDecimal,
        rules: &OnlyStaticLimitRules,
    ) -> StrategyResult<Option<Reduction>> {
        let step = rules.quantity_step();
        if held > initial || held.is_negative() || !only_remainder(held, step)?.is_zero() {
            return Err(StrategyError::InvalidInput("invalid remaining lots"));
        }
        let Some(mut split) = split_lots(initial, self.close_bps, step)? else {
            return Ok(None);
        };
        if held <= &split.remaining {
            return Ok(None);
        }
        split.sell = only_quantize(&only_subtract(held, &split.remaining)?, step)?;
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
        stage: PartialStage,
        mode: ExitMode,
        ctx: &InstrumentContext<'_>,
    ) -> StrategyResult<InstrumentDecision> {
        if mode == ExitMode::SpotTarget {
            InstrumentDecision::target_quantity(self.remaining, stage.reason())
        } else {
            LongAction::Close(self.sell).contract_decision(ctx, [stage.reason(); 3])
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
