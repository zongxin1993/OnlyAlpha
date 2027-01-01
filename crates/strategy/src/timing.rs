//! 净多仓的持仓期限与盈利进度。仅使用本轮已经闭合的收盘及可见的实际减仓。
use crate::{
    callback::{StrategyError, StrategyResult},
    management::{LockActivation, Management, ProfitTrigger},
    partial::PartialStage,
};
use onlyalpha_domain::numeric::OnlyDecimal;

#[cfg(test)]
#[path = "tests/timing.rs"]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressTarget {
    pub bars: i64,
    pub min_r_milli: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stagnation {
    pub bars: i64,
    pub activation: LockActivation,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TimeExits {
    pub progress: [Option<ProgressTarget>; 2],
    pub stagnation: Option<Stagnation>,
    pub partial_bars: [Option<i64>; 2],
}
impl TimeExits {
    pub fn enabled(self) -> bool {
        self != Self::default()
    }
    pub(crate) fn needs_opening_high(self, index: i64) -> bool {
        self.progress.into_iter().flatten().any(|t| index <= t.bars)
            || self
                .stagnation
                .is_some_and(|s| matches!(s.activation, LockActivation::PeakRiskMilli(_)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldingBar {
    pub index: i64,
    pub at_ns: i64,
}

#[derive(Default)]
pub struct HoldingClock {
    pub held: Option<i64>,
    pub peak: Option<OnlyDecimal>,
    pub last_high: Option<HoldingBar>,
    pub reached: [Option<HoldingBar>; 2],
    pub stagnation_start: Option<HoldingBar>,
    pub partial_at: [Option<HoldingBar>; 2],
    // 原买单分次成交时成本未定。仅严格新高可能是按最终成本首次越线的收盘。
    opening_highs: Vec<(HoldingBar, OnlyDecimal)>,
}

impl HoldingClock {
    #[cfg(test)]
    pub(crate) fn sample(held: i64, peak: Option<&OnlyDecimal>) -> Self {
        Self {
            held: Some(held),
            peak: peak.cloned(),
            ..Self::default()
        }
    }
    fn record(&mut self, bar: HoldingBar, close: &OnlyDecimal) {
        self.held = Some(bar.index);
        if self.peak.as_ref().is_none_or(|v| v < close) {
            self.peak = Some(close.clone());
            self.last_high = Some(bar);
        }
    }

    /// 原买单未结束时只记录可见峰值，不按临时持仓均价启动任何 R 规则。
    pub(crate) fn observe_opening(
        &mut self,
        plan: TimeExits,
        at_ns: i64,
        close: &OnlyDecimal,
    ) -> StrategyResult<()> {
        if close.is_zero() || close.is_negative() {
            return Err(StrategyError::InvalidInput("invalid holding close"));
        }
        let index = self.held.map_or(0, |n| n.saturating_add(1));
        let bar = HoldingBar { index, at_ns };
        if plan.needs_opening_high(index) && self.peak.as_ref().is_none_or(|v| v < close) {
            self.opening_highs
                .try_reserve(1)
                .map_err(|e| StrategyError::Callback(e.to_string()))?;
            self.opening_highs.push((bar, close.clone()));
        }
        self.record(bar, close);
        Ok(())
    }

    /// 每根有仓收盘推进一次，含在途、撤单和跨日。清仓后下一轮使用新时钟。
    /// 成交可见当根为 0。第 N 根收盘仍可达标，超期后不回填先前未达标的档位。
    pub fn advance(
        &mut self,
        rules: Management,
        at_ns: i64,
        close: Option<&OnlyDecimal>,
        cost: Option<&OnlyDecimal>,
        atr: Option<&OnlyDecimal>,
        filled: Option<PartialStage>,
    ) -> StrategyResult<()> {
        let index = self.held.map_or(0, |n| n.saturating_add(1));
        let bar = HoldingBar { index, at_ns };
        let Some(close) = close.filter(|v| !v.is_zero() && !v.is_negative()) else {
            if rules.needs_peak() {
                return Err(StrategyError::InvalidInput("missing holding close"));
            }
            self.held = Some(index);
            return Ok(());
        };
        let plan = rules.time_exits;
        let first_hit = |n| -> StrategyResult<Option<HoldingBar>> {
            let cost = cost.ok_or(StrategyError::InvalidInput("missing risk cost"))?;
            let risk = rules.distance(cost, atr)?;
            let threshold = ProfitTrigger::RiskMilli(n).price(cost, risk.as_ref())?;
            let i = self
                .opening_highs
                .partition_point(|(_, price)| price < &threshold);
            Ok(self
                .opening_highs
                .get(i)
                .map(|(at, _)| *at)
                .or_else(|| (close >= &threshold).then_some(bar)))
        };
        let mut reached = self.reached;
        for (target, time) in plan.progress.into_iter().zip(&mut reached) {
            if let Some(t) = target
                && time.is_none()
                && (index <= t.bars || !self.opening_highs.is_empty())
            {
                *time = first_hit(t.min_r_milli)?.filter(|at| at.index <= t.bars);
            }
        }
        if let Some(s) = plan.stagnation
            && self.stagnation_start.is_none()
        {
            self.stagnation_start = match s.activation {
                LockActivation::PeakRiskMilli(n) => first_hit(n)?,
                LockActivation::AfterPartial(stage) => (filled >= Some(stage)).then_some(bar),
            };
        }
        self.opening_highs = Vec::new();
        self.record(bar, close);
        self.reached = reached;
        // 跳档可同时启动两个期限。后续减仓不延长已生效的期限。
        if let Some(stage) = filled {
            self.partial_at[0].get_or_insert(bar);
            if stage == PartialStage::Second {
                self.partial_at[1].get_or_insert(bar);
            }
        }
        Ok(())
    }

    /// 从激活或上次严格创新高中较晚的一根开始计数。平峰不清零。
    pub fn stagnant_bars(&self) -> Option<i64> {
        Some(self.held? - self.stagnation_start?.index.max(self.last_high?.index))
    }

    /// 仅返回时间规则的判断，实际退出还须按价格保护、在途状态和订单准入处理。
    pub fn timeout(&self, plan: TimeExits) -> Option<&'static str> {
        let held = self.held?;
        if plan
            .progress
            .into_iter()
            .zip(self.reached)
            .any(|(target, at)| target.is_some_and(|t| held >= t.bars && at.is_none()))
        {
            return Some("progress-timeout");
        }
        if let Some(s) = plan.stagnation
            && self.stagnant_bars().is_some_and(|n| n >= s.bars)
        {
            return Some("profit-stagnation");
        }
        if plan
            .partial_bars
            .into_iter()
            .zip(self.partial_at)
            .any(|(limit, at)| {
                limit
                    .zip(at)
                    .is_some_and(|(n, start)| held - start.index >= n)
            })
        {
            return Some("partial-timeout");
        }
        None
    }
}
