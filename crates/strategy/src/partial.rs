//! 单标的净多仓的分档止盈。委托数量和剩余目标量使用同一份冻结网格。
use crate::{
    callback::{InstrumentContext, InstrumentDecision, StrategyError, StrategyResult},
    entry::{DrawdownPlan, EntryStatus},
    management::{ExitMode, Management, ProfitTrigger},
    weighted::LongAction,
};
use onlyalpha_domain::{
    enums::OnlyOrderSide,
    market_rules::OnlyStaticLimitRules,
    numeric::{OnlyDecimal, only_multiply, only_quantize, only_remainder, only_subtract},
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
    pub trigger: ProfitTrigger,
    /// 按实际初仓计算的累计减仓比例。
    pub close_bps: i64,
}

impl Management {
    /// 仅选择当前收盘能达到的最高未成交档。跳档时合并成一笔。
    pub fn partial_target(
        self,
        cost: &OnlyDecimal,
        close: &OnlyDecimal,
        entry_atr: Option<&OnlyDecimal>,
        filled: Option<PartialStage>,
    ) -> StrategyResult<Option<(PartialStage, PartialExit)>> {
        let risk = self.distance(cost, entry_atr)?;
        for (stage, plan) in [
            (PartialStage::Second, self.second_partial),
            (PartialStage::First, self.partial),
        ] {
            if filled < Some(stage)
                && let Some(plan) = plan
                && close >= &plan.trigger.price(cost, risk.as_ref())?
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

/// 回撤档位按触线推进，独立于止盈的成交档位。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DrawdownStage {
    First,
    Second,
}

impl DrawdownStage {
    pub const ALL: [Self; 2] = [Self::First, Self::Second];

    pub fn reason(self) -> &'static str {
        match self {
            Self::First => "drawdown-reduce",
            Self::Second => "drawdown-reduce-2",
        }
    }

    pub fn from_reason(reason: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.reason() == reason)
    }
}

#[derive(Debug)]
pub struct DrawdownStep {
    pub trigger_ns: i64,
    pub target: Option<OnlyDecimal>,
    pub reached_ns: Option<i64>,
}

/// 每轮持仓只固定一次基准。每档记录首次触线和实际达标时刻，不能据此推断成交归属。
#[derive(Default, Debug)]
pub struct DrawdownPosition {
    pub exit_ns: Option<i64>,
    pub before: Option<OnlyDecimal>,
    steps: [Option<DrawdownStep>; 2],
    lowest: Option<OnlyDecimal>,
}

impl DrawdownPosition {
    pub fn step(&self, stage: DrawdownStage) -> Option<&DrawdownStep> {
        self.steps[stage as usize].as_ref()
    }

    pub fn deepest(&self) -> Option<DrawdownStage> {
        DrawdownStage::ALL
            .into_iter()
            .rev()
            .find(|&s| self.step(s).is_some())
    }

    pub fn jumped(&self) -> bool {
        self.step(DrawdownStage::First)
            .zip(self.step(DrawdownStage::Second))
            .is_some_and(|(a, b)| a.trigger_ns == b.trigger_ns)
    }

    pub fn observe(
        &mut self,
        plan: DrawdownPlan,
        status: &EntryStatus,
        held: Option<&OnlyDecimal>,
        opening: bool,
        grid: Option<&OnlyStaticLimitRules>,
    ) -> StrategyResult<()> {
        let Some(held) = held else {
            *self = Self::default();
            return Ok(());
        };
        // 只有原买单在途时允许分次增加。终结后，矛盾的快照不能重新扩大应卖量。
        if self.lowest.as_ref().is_some_and(|q| held > q || opening) {
            return Err(StrategyError::InvalidInput("increased drawdown position"));
        }
        let d = status
            .drawdown
            .as_ref()
            .ok_or(StrategyError::InvalidInput("missing drawdown"))?;
        let exiting = self.exit_ns.is_some() || plan.exit_bps.is_some_and(|line| d.reached(line));
        // 两档都算完才推进持仓状态。缺少网格或计算失败时，允许用完整输入复核同一收盘。
        let mut updates = [None, None];
        if !exiting {
            for (i, rule) in [plan.reduce, plan.second_reduce].into_iter().enumerate() {
                let Some(rule) = rule else { continue };
                let trigger_ns = match &self.steps[i] {
                    None if d.reached(rule.trigger_bps) => status.at_ns,
                    // 买单在途时先记触线，等原单终结后再按确认实仓固定两档共同的基准。
                    Some(level) if !opening && self.before.is_none() => level.trigger_ns,
                    _ => continue,
                };
                let target = if opening {
                    None
                } else {
                    let step = grid
                        .ok_or(StrategyError::InvalidInput("missing drawdown grid"))?
                        .quantity_step();
                    let basis = self.before.as_ref().unwrap_or(held);
                    split_lots(basis, rule.close_bps, step)?.map(|s| s.remaining)
                };
                updates[i] = Some(DrawdownStep {
                    trigger_ns,
                    target,
                    reached_ns: None,
                });
            }
        }
        if !opening && self.lowest.as_ref() != Some(held) {
            self.lowest = Some(held.clone());
        }
        if exiting {
            self.exit_ns.get_or_insert(status.at_ns);
        }
        for (slot, update) in self.steps.iter_mut().zip(updates) {
            if update.is_some() {
                if !opening {
                    self.before.get_or_insert_with(|| held.clone());
                }
                *slot = update;
            }
            let Some(level) = slot else { continue };
            // 跳档、步长取整为相同目标、其他卖单先成交，均只按实际余仓判断。
            if level.target.as_ref().is_some_and(|t| held <= t) {
                level.reached_ns.get_or_insert(status.at_ns);
            }
        }
        Ok(())
    }

    /// 已触发且尚未达标。原买单在途时据此撤单，等待实仓基准固定后再调用 split。
    pub fn needs_reduction(&self) -> bool {
        self.exit_ns.is_none()
            && self
                .deepest()
                .and_then(|s| self.step(s))
                .is_some_and(|s| s.reached_ns.is_none())
    }

    pub fn split(
        &self,
        held: &OnlyDecimal,
        sell_limit: &OnlyDecimal,
        rules: &OnlyStaticLimitRules,
    ) -> StrategyResult<Option<Reduction>> {
        if self.before.is_none() || self.lowest.as_ref() != Some(held) {
            return Err(StrategyError::InvalidInput("unverified drawdown quantity"));
        }
        let Some(target) = self
            .deepest()
            .filter(|_| self.exit_ns.is_none())
            .and_then(|s| self.step(s))
            .and_then(|s| s.target.as_ref())
        else {
            return Ok(None);
        };
        Reduction::to_target(held, target.clone(), sell_limit, rules)
    }
}

impl PartialExit {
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
        let Some(split) = split_lots(initial, self.close_bps, step)? else {
            return Ok(None);
        };
        Reduction::to_target(held, split.remaining, sell_limit, rules)
    }
}

impl Reduction {
    fn to_target(
        held: &OnlyDecimal,
        remaining: OnlyDecimal,
        sell_limit: &OnlyDecimal,
        rules: &OnlyStaticLimitRules,
    ) -> StrategyResult<Option<Self>> {
        let step = rules.quantity_step();
        if held <= &remaining {
            return Ok(None);
        }
        if !only_remainder(held, step)?.is_zero() {
            return Err(StrategyError::InvalidInput("invalid remaining lots"));
        }
        let split = Self {
            sell: only_quantize(&only_subtract(held, &remaining)?, step)?,
            remaining,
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
        reason: &'static str,
        mode: ExitMode,
        ctx: &InstrumentContext<'_>,
    ) -> StrategyResult<InstrumentDecision> {
        if mode == ExitMode::SpotTarget {
            InstrumentDecision::target_quantity(self.remaining, reason)
        } else {
            LongAction::Close(self.sell).contract_decision(ctx, [reason; 3])
        }
    }
}

impl InstrumentContext<'_> {
    /// 减仓单在途时继续向订单时钟传递清仓信号。缺少余量时只观察，不能据此发单。
    pub fn should_observe_exit(&self) -> bool {
        (self.params.contains_key("partial_close_bps")
            || self.params.contains_key("drawdown_reduce_bps")
            || self.params.contains_key("drawdown_exit_bps")
            || ["exit_on_daily_loss", "exit_on_daily_drawdown"]
                .iter()
                .any(|name| {
                    matches!(
                        self.params.get(*name),
                        Some(crate::callback::StrategyParameter::Integer(1))
                    )
                }))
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
