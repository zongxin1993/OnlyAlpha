//! 单标的净多仓的分档止盈。委托数量和剩余目标量使用同一份冻结网格。
use crate::{
    callback::{InstrumentContext, InstrumentDecision, StrategyError, StrategyResult},
    entry::{EntryStatus, daily_reached},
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

/// 每种保护独立记档。相同余仓目标按账户回撤、日亏损、日内回撤的顺序归因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReductionSource {
    Account,
    DailyLoss,
    DailyDrawdown,
}

impl ReductionSource {
    pub const ALL: [Self; 3] = [Self::Account, Self::DailyLoss, Self::DailyDrawdown];

    pub fn stages(self) -> [DrawdownStage; 2] {
        use DrawdownStage::*;
        match self {
            Self::Account => [First, Second],
            Self::DailyLoss => [Loss, SecondLoss],
            Self::DailyDrawdown => [Intraday, SecondIntraday],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawdownStage {
    First,
    Second,
    Loss,
    SecondLoss,
    Intraday,
    SecondIntraday,
}

impl DrawdownStage {
    pub fn source(self) -> ReductionSource {
        match self {
            Self::First | Self::Second => ReductionSource::Account,
            Self::Loss | Self::SecondLoss => ReductionSource::DailyLoss,
            Self::Intraday | Self::SecondIntraday => ReductionSource::DailyDrawdown,
        }
    }

    pub fn number(self) -> usize {
        if self.source().stages()[0] == self {
            1
        } else {
            2
        }
    }

    pub fn minimum_reason(self) -> &'static str {
        if self.source() == ReductionSource::Account {
            "drawdown-below-minimum"
        } else {
            "daily-reduce-below-minimum"
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::First => "drawdown-reduce",
            Self::Second => "drawdown-reduce-2",
            Self::Loss => "daily-loss-reduce",
            Self::SecondLoss => "daily-loss-reduce-2",
            Self::Intraday => "daily-drawdown-reduce",
            Self::SecondIntraday => "daily-drawdown-reduce-2",
        }
    }

    pub fn from_reason(reason: &str) -> Option<Self> {
        ReductionSource::ALL
            .into_iter()
            .flat_map(ReductionSource::stages)
            .find(|s| s.reason() == reason)
    }
}

#[derive(Clone, Debug)]
pub struct DailyTrigger {
    pub equity: OnlyDecimal,
    pub basis: OnlyDecimal,
    pub threshold_bps: i64,
    pub close_bps: i64,
}

#[derive(Debug)]
pub struct DrawdownStep {
    pub trigger_ns: i64,
    pub daily: Option<DailyTrigger>,
    pub target: Option<OnlyDecimal>,
    pub reached_ns: Option<i64>,
}

/// 每轮持仓分别固定账户回撤和日内减仓的实仓。日内两种基准共用一个累计卖量基数。
#[derive(Default, Debug)]
pub struct DrawdownPosition {
    pub exit_ns: Option<i64>,
    pub before: Option<OnlyDecimal>,
    pub daily_before: Option<OnlyDecimal>,
    daily_exiting: bool,
    steps: [Option<DrawdownStep>; 6],
    lowest: Option<OnlyDecimal>,
}

impl DrawdownPosition {
    pub fn step(&self, stage: DrawdownStage) -> Option<&DrawdownStep> {
        self.steps[stage as usize].as_ref()
    }

    pub fn jumped(&self, source: ReductionSource) -> bool {
        let [first, second] = source.stages();
        self.step(first)
            .zip(self.step(second))
            .is_some_and(|(a, b)| a.trigger_ns == b.trigger_ns)
    }

    pub fn observe(
        &mut self,
        rules: Management,
        status: &EntryStatus,
        held: Option<&OnlyDecimal>,
        opening: bool,
        grid: Option<&OnlyStaticLimitRules>,
    ) -> StrategyResult<()> {
        if held.is_none() && !opening {
            *self = Self::default();
            return Ok(());
        }
        if self
            .lowest
            .as_ref()
            .is_some_and(|q| opening || held.is_some_and(|h| h > q))
        {
            return Err(StrategyError::InvalidInput("increased drawdown position"));
        }
        let account = rules
            .drawdown
            .filter(|p| p.protects_position() && held.is_some());
        let d = status.drawdown.as_ref();
        if account.is_some() && d.is_none() {
            return Err(StrategyError::InvalidInput("missing drawdown"));
        }
        let exiting = self.exit_ns.is_some()
            || account
                .and_then(|p| p.exit_bps)
                .is_some_and(|line| d.is_some_and(|v| v.reached(line)));
        // 先算完所有目标再提交，网格缺失时仍能用原收盘复核。原买单终结前只记首次触线。
        let mut updates = [const { None }; 6];
        for source in ReductionSource::ALL {
            let (ladder, base) = match source {
                ReductionSource::Account => {
                    let Some(plan) = account else { continue };
                    ([plan.reduce, plan.second_reduce], None)
                }
                ReductionSource::DailyLoss => (rules.daily_loss, Some(&status.day_open)),
                ReductionSource::DailyDrawdown => (rules.daily_drawdown, Some(&status.day_high)),
            };
            let before = if base.is_some() {
                &self.daily_before
            } else {
                &self.before
            };
            for (stage, rule) in source.stages().into_iter().zip(ladder) {
                let Some(rule) = rule else { continue };
                let (trigger_ns, daily) = match self.step(stage) {
                    Some(level) if !opening && before.is_none() => {
                        (level.trigger_ns, level.daily.clone())
                    }
                    Some(_) => continue,
                    // 清仓覆盖新档位，但原买单此时终结仍须补齐此前已触发档的实仓证据。
                    None if exiting || status.daily_exit.is_some() => continue,
                    None => {
                        let daily = if let Some(basis) = base {
                            if !daily_reached(&status.equity, basis, rule.trigger_bps) {
                                continue;
                            }
                            Some(DailyTrigger {
                                equity: status.equity.clone(),
                                basis: basis.clone(),
                                threshold_bps: rule.trigger_bps,
                                close_bps: rule.close_bps,
                            })
                        } else {
                            if !d.is_some_and(|d| d.reached(rule.trigger_bps)) {
                                continue;
                            }
                            None
                        };
                        (status.at_ns, daily)
                    }
                };
                let target = if opening {
                    None
                } else {
                    let step = grid
                        .ok_or(StrategyError::InvalidInput("missing drawdown grid"))?
                        .quantity_step();
                    let basis = before
                        .as_ref()
                        .or(held)
                        .ok_or(StrategyError::InvalidInput("missing holding"))?;
                    split_lots(basis, rule.close_bps, step)?.map(|s| s.remaining)
                };
                updates[stage as usize] = Some(DrawdownStep {
                    trigger_ns,
                    daily,
                    target,
                    reached_ns: None,
                });
            }
        }
        self.daily_exiting = status.daily_exit.is_some();
        if !opening && self.lowest.as_ref() != held {
            self.lowest = held.cloned();
        }
        if exiting {
            self.exit_ns.get_or_insert(status.at_ns);
        }
        for (slot, update) in self.steps.iter_mut().zip(updates) {
            if let Some(step) = update {
                if !opening && let Some(held) = held {
                    let before = if step.daily.is_some() {
                        &mut self.daily_before
                    } else {
                        &mut self.before
                    };
                    before.get_or_insert_with(|| held.clone());
                }
                *slot = Some(step);
            }
            let Some(level) = slot else { continue };
            if held.zip(level.target.as_ref()).is_some_and(|(h, t)| h <= t) {
                level.reached_ns.get_or_insert(status.at_ns);
            }
        }
        Ok(())
    }

    /// 每种来源取最深档，以最低余仓为准。未固定基准或卖量不足一步的档位排在有效目标之后。
    pub fn selected(&self) -> Option<DrawdownStage> {
        if self.exit_ns.is_some() || self.daily_exiting {
            return None;
        }
        ReductionSource::ALL
            .into_iter()
            .filter_map(|source| {
                let (stage, step) = source
                    .stages()
                    .into_iter()
                    .rev()
                    .find_map(|stage| Some((stage, self.step(stage)?)))?;
                step.reached_ns
                    .is_none()
                    .then_some((stage, step.target.as_ref()))
            })
            .min_by_key(|(_, t)| (t.is_none(), t.map(OnlyDecimal::as_big_decimal)))
            .map(|(stage, _)| stage)
    }

    pub fn needs_reduction(&self) -> bool {
        self.selected().is_some()
    }

    pub fn split(
        &self,
        held: &OnlyDecimal,
        sell_limit: &OnlyDecimal,
        rules: &OnlyStaticLimitRules,
    ) -> StrategyResult<Option<Reduction>> {
        if self.lowest.as_ref() != Some(held) {
            return Err(StrategyError::InvalidInput("unverified drawdown quantity"));
        }
        let Some(target) = self
            .selected()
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
            || self.params.contains_key("daily_loss_reduce_bps")
            || self.params.contains_key("daily_drawdown_reduce_bps")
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
