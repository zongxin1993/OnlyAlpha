//! 单标的分钟策略的开仓限制。只有已经观察到的实际仓位变化才改变轮次。
use crate::{
    callback::{StrategyError, StrategyResult},
    management::Management,
};
use onlyalpha_domain::numeric::OnlyDecimal;

const MINUTE: i64 = 60_000_000_000;
const DAY: i64 = 1440 * MINUTE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LossSize {
    pub after: i64,
    pub bps: i64,
}

/// 回撤触线时升级，收窄到更低的恢复线时才开始确认。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawdownTier {
    pub trigger_bps: i64,
    pub size_bps: i64,
    pub restore_bps: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawdownPlan {
    pub first: DrawdownTier,
    pub second: Option<DrawdownTier>,
    pub confirm_bars: i64,
}

/// 只从逐次可见的收盘权益推进。日内限制使用独立的当日高点。
#[derive(Debug)]
pub struct DrawdownState {
    pub high: OnlyDecimal,
    pub high_ns: i64,
    pub new_high: bool,
    pub underwater_bars: i64,
    pub stage: usize,
    pub tier: Option<DrawdownTier>,
    pub confirmed_bars: i64,
    pub reduced_ns: Option<i64>,
    pub restored_ns: Option<i64>,
    equity: OnlyDecimal,
}

impl DrawdownPlan {
    fn observe(
        self,
        last: Option<&EntryStatus>,
        at: i64,
        equity: &OnlyDecimal,
    ) -> StrategyResult<DrawdownState> {
        let prev = last.and_then(|s| s.drawdown.as_ref());
        let new_high = prev.is_some_and(|p| equity > &p.high);
        let (high, high_ns) = prev
            .filter(|_| !new_high)
            .map_or((equity, at), |p| (&p.high, p.high_ns));
        if high.is_negative() || high.is_zero() {
            return Err(StrategyError::InvalidInput("nonpositive equity peak"));
        }
        let tier = |stage| match stage {
            1 => Some(self.first),
            2 => self.second,
            _ => None,
        };
        let old = prev.map_or(0, |p| p.stage);
        let mut stage = old;
        let mut confirmed = 0;
        // 比较原始金额，不用复盘中已舍入的回撤率作决策。
        let value = equity.as_big_decimal() * 10000_i64;
        let line = |bps: i64| high.as_big_decimal() * (10000 - bps);
        if equity == high {
            stage = 0;
        } else if self.second.is_some_and(|t| value <= line(t.trigger_bps)) {
            stage = 2;
        } else if old == 0 && value <= line(self.first.trigger_bps) {
            stage = 1;
        } else if let (Some(current), Some(p)) = (tier(old), prev)
            && value >= line(current.restore_bps)
            && equity >= &p.equity
        {
            // 回撤扩大或离开恢复区间时清零。分钟断档后，当前柱只能作新的第一根。
            confirmed = if last.is_some_and(|s| s.at_ns.checked_add(MINUTE) == Some(at)) {
                p.confirmed_bars + 1
            } else {
                1
            };
            if confirmed >= self.confirm_bars {
                stage -= 1;
                confirmed = 0;
            }
        }
        Ok(DrawdownState {
            high: high.clone(),
            high_ns,
            new_high,
            underwater_bars: if equity < high {
                prev.map_or(1, |p| p.underwater_bars + 1)
            } else {
                0
            },
            stage,
            tier: tier(stage),
            confirmed_bars: confirmed,
            reduced_ns: (stage > old)
                .then_some(at)
                .or_else(|| prev.and_then(|p| p.reduced_ns)),
            restored_ns: (stage < old)
                .then_some(at)
                .or_else(|| prev.and_then(|p| p.restored_ns)),
            equity: equity.clone(),
        })
    }
}

/// 未命中的开仓限制视作原计划的 100%。
#[derive(Debug, Clone, Copy)]
pub struct SizeControl {
    pub exit_bps: Option<i64>,
    pub loss_bps: Option<i64>,
    pub drawdown_bps: Option<i64>,
}

impl SizeControl {
    pub fn effective_bps(self) -> i64 {
        self.exit_bps
            .unwrap_or(10000)
            .min(self.loss_bps.unwrap_or(10000))
            .min(self.drawdown_bps.unwrap_or(10000))
    }
}

impl Management {
    pub fn controls_size(self) -> bool {
        self.drawdown.is_some() || self.loss_sizes[0].is_some() || self.reentry.controls_size()
    }

    pub fn manages_entries(self) -> bool {
        self.max_daily_entries.is_some()
            || self.max_daily_loss_bps.is_some()
            || self.max_daily_drawdown_bps.is_some()
            || self.max_consecutive_losses.is_some()
            || self.entry_window.is_some()
            || self.controls_size()
    }
}

/// 一个收盘回调可见的状态，按规则顺序保留全部同时生效的原因。
#[derive(Debug)]
pub struct EntryStatus {
    pub at_ns: i64,
    pub daily_entries: i64,
    pub day_open: OnlyDecimal,
    pub day_high: OnlyDecimal,
    pub drawdown: Option<DrawdownState>,
    pub consecutive_losses: i64,
    pub loss_stage: usize,
    /// 最近一次因盈利清仓而实际退档的收盘时间。
    pub size_restored_ns: Option<i64>,
    /// 含当前收盘在内还需暂停的柱数。
    pub loss_cooldown_remaining: i64,
    pub active: Vec<&'static str>,
    pub started: Vec<&'static str>,
    pub ended: Vec<&'static str>,
    pub paused_since_ns: Option<i64>,
    pub resumed: bool,
}

impl EntryStatus {
    pub fn size_control(
        &self,
        rules: Management,
        reentry: &crate::reentry::ReentryClock,
    ) -> SizeControl {
        SizeControl {
            exit_bps: reentry.size_bps,
            drawdown_bps: self
                .drawdown
                .as_ref()
                .and_then(|s| s.tier)
                .map(|t| t.size_bps),
            loss_bps: self
                .loss_stage
                .checked_sub(1)
                .and_then(|n| rules.loss_sizes.get(n).copied().flatten())
                .map(|v| v.bps),
        }
    }

    pub fn block(&self) -> Option<&'static str> {
        self.active.first().copied()
    }
}

#[derive(Default)]
pub struct EntryClock {
    last: Option<EntryStatus>,
    holding: bool,
    flat_equity: Option<OnlyDecimal>,
}

impl EntryClock {
    /// 每根已闭合柱调用一次。成交、撤单和资金变动先由账户和仓位所属组件确认。
    pub fn advance(
        &mut self,
        rules: Management,
        at_ns: i64,
        equity: &OnlyDecimal,
        holding: bool,
    ) -> StrategyResult<&EntryStatus> {
        let last = self.last.as_ref();
        if last.is_some_and(|s| at_ns <= s.at_ns) {
            return Err(StrategyError::InvalidInput("unordered entry observations"));
        }
        let drawdown = rules
            .drawdown
            .map(|plan| plan.observe(last, at_ns, equity))
            .transpose()?;
        let today = last.filter(|s| s.at_ns.div_euclid(DAY) == at_ns.div_euclid(DAY));
        let daily_entries =
            today.map_or(0, |s| s.daily_entries) + i64::from(holding && !self.holding);
        // 分钟回放从空仓启动。首个收盘仍为初始权益，此后 UTC 零点的收盘权益即新日基准。
        let day_open = today.map_or(equity, |s| &s.day_open);
        let day_high = today
            .filter(|s| &s.day_high > equity)
            .map_or(equity, |s| &s.day_high);
        let mut active = Vec::new();
        if rules.max_daily_entries.is_some_and(|n| daily_entries >= n) {
            active.push("daily-entry-limit");
        }
        // 以原始权益交叉相乘，触线即锁定到下一交易日，反弹不提前解除。
        for (limit, base, reason) in [
            (rules.max_daily_loss_bps, day_open, "daily-loss-limit"),
            (
                rules.max_daily_drawdown_bps,
                day_high,
                "daily-drawdown-limit",
            ),
        ] {
            if let Some(bps) = limit
                && (today.is_some_and(|s| s.active.contains(&reason))
                    || base.is_negative()
                    || base.is_zero()
                    || equity.as_big_decimal() * 10000_i64 <= base.as_big_decimal() * (10000 - bps))
            {
                active.push(reason);
            }
        }
        let mut consecutive_losses = last.map_or(0, |s| s.consecutive_losses);
        let previous_stage = last.map_or(0, |s| s.loss_stage);
        let mut loss_stage = previous_stage;
        let mut loss_cooldown_remaining =
            last.map_or(0, |s| (s.loss_cooldown_remaining - 1).max(0));
        // 此模型为单标的、空仓启动、无外部出入金。两次空仓总权益差包含成交费用和已入账资金费。
        // 挂单预留只影响可用额；跨日持仓沿用开仓前的空仓基准。
        if !holding {
            if self.holding {
                let before = self
                    .flat_equity
                    .as_ref()
                    .ok_or(StrategyError::InvalidInput("missing flat equity"))?;
                if equity < before {
                    consecutive_losses += 1;
                    let hit = rules
                        .loss_sizes
                        .iter()
                        .flatten()
                        .filter(|s| consecutive_losses >= s.after)
                        .count();
                    loss_stage = loss_stage.max(hit);
                } else {
                    consecutive_losses = 0;
                    // 持平只打断连亏，盈利才解档。跨日及暂停均不重置。
                    if equity > before {
                        loss_stage = if rules.staged_size_restore {
                            loss_stage.saturating_sub(1)
                        } else {
                            0
                        };
                    }
                }
                if rules
                    .max_consecutive_losses
                    .is_some_and(|n| consecutive_losses >= n)
                {
                    loss_cooldown_remaining = rules
                        .loss_cooldown_bars
                        .ok_or(StrategyError::InvalidDefinition("missing loss cooldown"))?;
                }
            }
            self.flat_equity = Some(equity.clone());
        }
        if loss_cooldown_remaining > 0 {
            active.push("loss-cooldown");
        }
        if let Some((start, end)) = rules.entry_window {
            let minute = at_ns.rem_euclid(DAY) / MINUTE;
            let inside = if start < end {
                (start..end).contains(&minute)
            } else {
                minute >= start || minute < end
            };
            if !inside {
                active.push("outside-entry-window");
            }
        }
        let prior = last.map_or(&[][..], |s| s.active.as_slice());
        let started = active
            .iter()
            .copied()
            .filter(|r| !prior.contains(r))
            .collect();
        let ended = prior
            .iter()
            .copied()
            .filter(|r| !active.contains(r))
            .collect();
        let resumed = !prior.is_empty() && active.is_empty();
        let paused_since_ns =
            (!active.is_empty()).then(|| last.and_then(|s| s.paused_since_ns).unwrap_or(at_ns));
        self.holding = holding;
        Ok(self.last.insert(EntryStatus {
            at_ns,
            daily_entries,
            day_open: day_open.clone(),
            day_high: day_high.clone(),
            drawdown,
            consecutive_losses,
            loss_stage,
            size_restored_ns: if loss_stage < previous_stage {
                Some(at_ns)
            } else {
                last.and_then(|s| s.size_restored_ns)
            },
            loss_cooldown_remaining,
            active,
            started,
            ended,
            paused_since_ns,
            resumed,
        }))
    }
}

#[cfg(test)]
#[path = "tests/entry.rs"]
mod tests;
