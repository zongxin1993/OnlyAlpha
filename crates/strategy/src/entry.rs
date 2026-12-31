//! 单标的分钟策略的开仓限制。只有已经观察到的实际仓位变化才改变轮次。
use crate::{
    callback::{StrategyError, StrategyResult},
    management::Management,
};
use onlyalpha_domain::numeric::OnlyDecimal;

const MINUTE: i64 = 60_000_000_000;
const DAY: i64 = 1440 * MINUTE;

impl Management {
    pub fn manages_entries(self) -> bool {
        self.max_daily_entries.is_some()
            || self.max_daily_loss_bps.is_some()
            || self.max_daily_drawdown_bps.is_some()
            || self.max_consecutive_losses.is_some()
            || self.entry_window.is_some()
    }
}

/// 一个收盘回调可见的状态，按规则顺序保留全部同时生效的原因。
#[derive(Debug)]
pub struct EntryStatus {
    pub at_ns: i64,
    pub daily_entries: i64,
    pub day_open: OnlyDecimal,
    pub day_high: OnlyDecimal,
    pub consecutive_losses: i64,
    /// 含当前收盘在内还需暂停的柱数。
    pub loss_cooldown_remaining: i64,
    pub active: Vec<&'static str>,
    pub started: Vec<&'static str>,
    pub ended: Vec<&'static str>,
    pub paused_since_ns: Option<i64>,
    pub resumed: bool,
}

impl EntryStatus {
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
                consecutive_losses = if equity < before {
                    consecutive_losses + 1
                } else {
                    0
                };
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
            consecutive_losses,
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
