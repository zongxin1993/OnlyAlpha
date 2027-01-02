//! 单标的净多仓再入场。只有可见的清仓成交和同刻空仓一起成立才换轮。
use crate::{
    callback::{StrategyError, StrategyResult},
    management::{Management, ProfitTrigger},
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_add, only_subtract};

#[cfg(test)]
#[path = "tests/reentry.rs"]
mod tests;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct AfterExit {
    pub cooldown: Option<i64>,
    pub size_bps: Option<i64>,
    pub rearm: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PriceCheck {
    pub distance: ProfitTrigger,
    pub bars: i64,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reentry {
    pub drawdown: AfterExit,
    pub stop: AfterExit,
    pub take_profit: AfterExit,
    pub protection: AfterExit,
    pub time: AfterExit,
    pub signal: AfterExit,
    pub fresh_confirm: bool,
    pub recovery: Option<PriceCheck>,
    pub pullback: Option<PriceCheck>,
}

impl Reentry {
    fn exits(self) -> [AfterExit; 6] {
        [
            self.drawdown,
            self.stop,
            self.take_profit,
            self.protection,
            self.time,
            self.signal,
        ]
    }

    /// 仅调整下一轮数量时，不创建等待或解除事件。
    pub fn enabled(self) -> bool {
        self.fresh_confirm
            || self.recovery.is_some()
            || self.pullback.is_some()
            || self
                .exits()
                .iter()
                .any(|rule| rule.cooldown.is_some() || rule.rearm)
    }

    pub(crate) fn controls_size(self) -> bool {
        self.exits().iter().any(|rule| rule.size_bps.is_some())
    }

    /// 需要按实际清仓成交归因的策略，包括只设置了开仓比例的策略。
    pub fn tracks_exit(self) -> bool {
        self.enabled() || self.controls_size()
    }

    pub(crate) fn needs_r(self) -> bool {
        [self.recovery, self.pullback]
            .into_iter()
            .flatten()
            .any(|c| matches!(c.distance, ProfitTrigger::RiskMilli(_)))
    }

    fn select(self, reason: &str) -> (AfterExit, Option<PriceCheck>) {
        match reason {
            "drawdown-exit" | "daily-loss-exit" | "daily-drawdown-exit" => (self.drawdown, None),
            "stop-loss" => (self.stop, self.recovery),
            "take-profit" => (self.take_profit, self.pullback),
            "breakeven-stop" | "profit-lock" | "trailing-stop" | "profit-giveback" => {
                (self.protection, None)
            }
            "max-holding" | "progress-timeout" | "profit-stagnation" | "partial-timeout" => {
                (self.time, None)
            }
            _ => (self.signal, None),
        }
    }
}

/// 由执行事实的持有者根据清仓委托和实际成交构造。时间取首次看见归零的收盘。
pub struct ClosingFill {
    pub reason: String,
    pub price: OnlyDecimal,
}

pub struct ReentryState {
    pub exit: ClosingFill,
    pub exit_ns: i64,

    pub cooldown_bars: i64,
    pub remaining: i64,
    pub rearm: bool,
    pub fresh_confirm: bool,
    pub threshold: Option<OnlyDecimal>,
    pub required: i64,
    pub confirmed: i64,
    pub confirmed_ns: Option<i64>,
    pub released_ns: Option<i64>,
    cooling: bool,
}

impl ReentryState {
    /// 价格和时间分别推进。最后一根冷却收盘的剩余数已为零，当根仍受限。
    pub fn block(&self) -> Option<&'static str> {
        if self.cooling {
            Some("cooldown")
        } else if self.threshold.is_some() && self.confirmed_ns.is_none() {
            Some(if self.exit.reason == "stop-loss" {
                "reentry-recovery"
            } else {
                "reentry-pullback"
            })
        } else {
            None
        }
    }
}

#[derive(Default)]
pub struct ReentryClock {
    holding: bool,
    risk: Option<OnlyDecimal>,
    last: Option<i64>,
    state: Option<ReentryState>,
    /// 保留到下一次实际建仓，挂单、撤单和到期都不会消耗。
    pub(crate) size_bps: Option<i64>,
}

impl ReentryClock {
    pub(crate) fn prepared(&self, at: i64) -> bool {
        self.last == Some(at)
    }
    pub fn state(&self) -> Option<&ReentryState> {
        self.state.as_ref()
    }

    /// 每个闭合分钟推进一次。传入本轮持仓实际成本和入场信号的 ATR，不能用后续 ATR 替换。
    pub fn advance(
        &mut self,
        rules: Management,
        at: i64,
        close: &OnlyDecimal,
        cost: Option<&OnlyDecimal>,
        atr: Option<&OnlyDecimal>,
        exit: Option<ClosingFill>,
    ) -> StrategyResult<()> {
        let policy = rules.reentry;
        if !policy.tracks_exit() {
            return Ok(());
        }
        if close.is_zero()
            || close.is_negative()
            || self.last.is_some_and(|last| at <= last)
            || exit.is_some() != (self.holding && cost.is_none())
        {
            return Err(StrategyError::InvalidInput(
                "inconsistent reentry observation",
            ));
        }
        if let Some(cost) = cost {
            if policy.needs_r() {
                self.risk = rules.distance(cost, atr)?;
            }
            self.size_bps = None;
            self.state = None;
        } else if let Some(exit) = exit {
            if exit.price.is_zero() || exit.price.is_negative() || exit.reason.is_empty() {
                return Err(StrategyError::InvalidInput("invalid closing fill"));
            }
            let (after, check) = policy.select(&exit.reason);
            let bars = after.cooldown.or(rules.cooldown_bars).unwrap_or(0);
            let threshold = check
                .map(|p| -> StrategyResult<OnlyDecimal> {
                    let distance = p.distance.distance(&exit.price, self.risk.as_ref())?;
                    Ok(if exit.reason == "stop-loss" {
                        only_add(&exit.price, &distance)?
                    } else {
                        only_subtract(&exit.price, &distance)?
                    })
                })
                .transpose()?;
            self.size_bps = after.size_bps;
            self.state = policy.enabled().then_some(ReentryState {
                exit,
                exit_ns: at,
                cooldown_bars: bars,
                remaining: bars,
                rearm: after.rearm,
                fresh_confirm: policy.fresh_confirm,
                threshold,
                required: check.map_or(0, |c| c.bars),
                confirmed: 0,
                confirmed_ns: None,
                released_ns: None,
                cooling: false,
            });
            self.risk = None;
        }
        if let Some(state) = &mut self.state {
            state.cooling = state.remaining > 0;
            if state.cooling {
                state.remaining -= 1;
            }
            if let Some(line) = &state.threshold
                && state.confirmed_ns.is_none()
            {
                let hit = if state.exit.reason == "stop-loss" {
                    close >= line
                } else {
                    close <= line
                };
                if !hit
                    || self
                        .last
                        .is_some_and(|last| last.checked_add(60_000_000_000) != Some(at))
                {
                    state.confirmed = 0;
                }
                if hit {
                    state.confirmed += 1;
                    if state.confirmed == state.required {
                        state.confirmed_ns = Some(at);
                    }
                }
            }
            if state.block().is_none() {
                state.released_ns.get_or_insert(at);
            }
        }
        self.holding = cost.is_some();
        self.last = Some(at);
        Ok(())
    }
}
