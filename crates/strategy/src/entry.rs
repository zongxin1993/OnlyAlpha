//! 单标的分钟策略的开仓限制。只有已经观察到的实际仓位变化才改变轮次。
use crate::{
    callback::{StrategyError, StrategyResult},
    management::Management,
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_subtract};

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
    pub pause: Option<DrawdownPause>,
    pub reduce: Option<DrawdownReduction>,
    pub second_reduce: Option<DrawdownReduction>,
    pub exit_bps: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawdownReduction {
    pub trigger_bps: i64,
    /// 相对本轮首次触线后确认的实仓，累计应卖比例。
    pub close_bps: i64,
}

impl DrawdownPlan {
    pub fn protects_position(self) -> bool {
        self.reduce.is_some() || self.exit_bps.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawdownPause {
    pub trigger_bps: i64,
    pub bars: i64,
    pub resume_bps: i64,
    pub probe_bps: i64,
    pub max_entries: i64,
    pub repause_bars: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PausePhase {
    Paused,
    Probe,
    Recovering,
    Resumed,
}

impl PausePhase {
    pub fn probing(self) -> bool {
        matches!(self, Self::Probe | Self::Recovering)
    }
}

/// 第一次暂停后保留最近一轮的触发依据和最近一次已完成试探，供逐柱复盘。
#[derive(Debug, Clone)]
pub struct PauseStatus {
    pub phase: PausePhase,
    pub paused_ns: i64,
    pub pause_equity: OnlyDecimal,
    pub remaining: i64,
    pub entries: i64,
    pub probe_opened_ns: Option<i64>,
    pub probe_closed_ns: Option<i64>,
    pub probe_pnl: Option<OnlyDecimal>,
    pub repaused_ns: Option<i64>,
    pub resumed_ns: Option<i64>,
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
    pub pause: Option<PauseStatus>,
    equity: OnlyDecimal,
}

pub(crate) fn daily_reached(equity: &OnlyDecimal, base: &OnlyDecimal, bps: i64) -> bool {
    base.is_negative()
        || base.is_zero()
        || equity.as_big_decimal() * 10000_i64 <= base.as_big_decimal() * (10000 - bps)
}

impl DrawdownState {
    pub(crate) fn reached(&self, bps: i64) -> bool {
        self.equity.as_big_decimal() * 10000_i64 <= self.high.as_big_decimal() * (10000 - bps)
    }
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
            pause: None,
            equity: equity.clone(),
        })
    }
}

impl DrawdownPause {
    fn observe(
        self,
        clock: &EntryClock,
        at: i64,
        current: &DrawdownState,
        holding: bool,
        pending_increase: bool,
    ) -> StrategyResult<Option<PauseStatus>> {
        let previous = clock
            .last
            .as_ref()
            .and_then(|s| s.drawdown.as_ref()?.pause.as_ref());
        let value = current.equity.as_big_decimal() * 10000_i64;
        let line = |bps: i64| current.high.as_big_decimal() * (10000 - bps);
        let Some(mut s) = previous.filter(|s| s.phase != PausePhase::Resumed).cloned() else {
            if !current.reached(self.trigger_bps) {
                return Ok(previous.cloned());
            }
            return Ok(Some(PauseStatus {
                phase: PausePhase::Paused,
                paused_ns: at,
                pause_equity: current.equity.clone(),
                remaining: self.bars,
                entries: 0,
                probe_opened_ns: None,
                probe_closed_ns: None,
                probe_pnl: None,
                repaused_ns: None,
                resumed_ns: None,
            }));
        };
        let recovered = value >= line(self.resume_bps);
        if s.phase == PausePhase::Paused {
            // 含触发当根。过期后原仓尚未退出且未恢复时，继续禁止增险。
            s.remaining = (s.remaining - 1).max(0);
            // 原增险单即使回报未知也必须等到终结，避免把原始规模的迟到成交算成试探。
            if s.remaining == 0 && !pending_increase {
                if recovered {
                    s.phase = PausePhase::Resumed;
                    s.resumed_ns = Some(at);
                } else if !holding {
                    s.phase = PausePhase::Probe;
                    s.entries = 0;
                }
            }
        } else if holding && !clock.holding {
            // 从零首次变为实仓才占一次额度。部分成交、部分退出均不另开一轮。
            s.entries += 1;
            s.probe_opened_ns = Some(at);
        } else if !holding && clock.holding {
            let before = clock
                .flat_equity
                .as_ref()
                .ok_or(StrategyError::InvalidInput("missing probe equity"))?;
            let pnl = only_subtract(&current.equity, before)
                .map_err(|_| StrategyError::InvalidInput("invalid probe equity"))?;
            s.probe_closed_ns = Some(at);
            if &current.equity > before && recovered {
                s.phase = PausePhase::Resumed;
                s.resumed_ns = Some(at);
            } else if pnl.is_negative() || s.entries >= self.max_entries {
                s.phase = PausePhase::Paused;
                s.paused_ns = at;
                s.pause_equity = current.equity.clone();
                s.repaused_ns = Some(at);
                s.remaining = self.repause_bars;
            } else if !pnl.is_zero() {
                s.phase = PausePhase::Recovering;
            }
            s.probe_pnl = Some(pnl);
        }
        Ok(Some(s))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DailySizeRecovery {
    pub restore_bps: i64,
    pub confirm_bars: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DailySizeTier {
    pub trigger_bps: i64,
    pub size_bps: i64,
    pub recovery: Option<DailySizeRecovery>,
}

/// 当前最深档首次触线时的收盘原件，日内反弹或创新高时不改写。
#[derive(Debug, Clone)]
pub struct DailySizeHit {
    pub stage: usize,
    pub tier: DailySizeTier,
    pub trigger_ns: i64,
    pub basis: OnlyDecimal,
    pub equity: OnlyDecimal,
    pub jumped: bool,
    /// 当日曾退档，此次重新进入已触发过的限制区间。
    pub retriggered: bool,
}

/// 同一来源在当前 UTC 日的缩量轨迹。保留首档原件，退档时不伪造一次新触线。
#[derive(Debug, Default)]
pub struct DailySizeProgress {
    hits: [Option<DailySizeHit>; 2],
    deepest: usize,
    pub confirmed_bars: i64,
    /// 仅在完成确认的收盘给出刚解除的档位，换日另记。
    pub recovered: Option<DailySizeHit>,
}

impl DailySizeProgress {
    pub fn current(&self) -> Option<&DailySizeHit> {
        self.hits[1].as_ref().or(self.hits[0].as_ref())
    }

    fn observe(
        tiers: [Option<DailySizeTier>; 2],
        prior: Option<(&EntryStatus, &Self)>,
        at_ns: i64,
        equity: &OnlyDecimal,
        basis: &OnlyDecimal,
    ) -> Self {
        let mut state = Self::default();
        if let Some((_, prev)) = prior {
            state.hits.clone_from(&prev.hits);
            state.deepest = prev.deepest;
        }
        let old = state.current().map_or(0, |hit| hit.stage);
        for (index, tier) in tiers.into_iter().enumerate().skip(old) {
            if let Some(tier) = tier
                && daily_reached(equity, basis, tier.trigger_bps)
            {
                state.hits[index] = Some(DailySizeHit {
                    stage: index + 1,
                    tier,
                    trigger_ns: at_ns,
                    basis: basis.clone(),
                    equity: equity.clone(),
                    jumped: index > old,
                    retriggered: old < state.deepest,
                });
            }
        }
        let stage = state.current().map_or(0, |hit| hit.stage);
        if stage > old {
            state.deepest = state.deepest.max(stage);
        } else if let Some((last, prev)) = prior
            && let Some(plan) = state.current().and_then(|h| h.tier.recovery)
            && !basis.is_negative()
            && !basis.is_zero()
            && equity >= &last.equity
            && equity.as_big_decimal() * 10000_i64
                >= basis.as_big_decimal() * (10000 - plan.restore_bps)
        {
            state.confirmed_bars = if last.at_ns.checked_add(MINUTE) == Some(at_ns) {
                prev.confirmed_bars + 1
            } else {
                1
            };
            if state.confirmed_bars >= plan.confirm_bars {
                state.recovered = state.hits[stage - 1].take();
                state.confirmed_bars = 0;
            }
        }
        state
    }
}

#[derive(Debug, Default)]
pub struct DailySizeState {
    pub loss: DailySizeProgress,
    pub drawdown: DailySizeProgress,
    /// 上一日有生效档位时，仅在新日首根收盘记录一次。
    pub restored: bool,
}

impl DailySizeState {
    pub fn active(&self) -> bool {
        self.loss.current().is_some() || self.drawdown.current().is_some()
    }
}

/// 未命中的开仓限制视作原计划的 100%。
#[derive(Debug, Clone, Copy)]
pub struct SizeControl {
    pub exit_bps: Option<i64>,
    pub daily_loss_bps: Option<i64>,
    pub daily_drawdown_bps: Option<i64>,
    pub loss_bps: Option<i64>,
    pub drawdown_bps: Option<i64>,
    pub probe_bps: Option<i64>,
}

impl SizeControl {
    pub fn effective_bps(self) -> i64 {
        self.exit_bps
            .unwrap_or(10000)
            .min(self.loss_bps.unwrap_or(10000))
            .min(self.drawdown_bps.unwrap_or(10000))
            .min(self.probe_bps.unwrap_or(10000))
            .min(self.daily_loss_bps.unwrap_or(10000))
            .min(self.daily_drawdown_bps.unwrap_or(10000))
    }
}

impl Management {
    pub fn controls_size(self) -> bool {
        self.drawdown.is_some()
            || self.loss_sizes[0].is_some()
            || self.reentry.controls_size()
            || self.has_daily_size()
    }

    pub fn has_daily_size(self) -> bool {
        self.daily_loss_sizes[0].is_some() || self.daily_drawdown_sizes[0].is_some()
    }

    pub fn has_daily_reduction(self) -> bool {
        self.daily_loss[0].is_some() || self.daily_drawdown[0].is_some()
    }

    pub fn protects_position(self) -> bool {
        self.has_daily_reduction() || self.drawdown.is_some_and(|p| p.protects_position())
    }

    pub fn manages_entries(self) -> bool {
        self.has_daily_reduction()
            || self.max_daily_entries.is_some()
            || self.max_daily_loss_bps.is_some()
            || self.max_daily_drawdown_bps.is_some()
            || self.max_consecutive_losses.is_some()
            || self.entry_window.is_some()
            || self.controls_size()
    }
}

/// 本轮日内清仓首次触线的收盘证据。撤单、反弹或跨日不改变基准与原因。
#[derive(Debug, Clone)]
pub struct DailyExit {
    pub trigger_ns: i64,
    pub equity: OnlyDecimal,
    pub basis: OnlyDecimal,
    pub threshold_bps: i64,
    pub reason: &'static str,
}

/// 一个收盘回调可见的状态，按规则顺序保留全部同时生效的原因。
#[derive(Debug)]
pub struct EntryStatus {
    pub at_ns: i64,
    pub daily_entries: i64,
    pub(crate) equity: OnlyDecimal,
    pub day_open: OnlyDecimal,
    pub day_high: OnlyDecimal,
    pub daily_exit: Option<DailyExit>,
    pub daily_size: DailySizeState,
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
            daily_loss_bps: self.daily_size.loss.current().map(|hit| hit.tier.size_bps),
            daily_drawdown_bps: self
                .daily_size
                .drawdown
                .current()
                .map(|hit| hit.tier.size_bps),
            probe_bps: self
                .drawdown
                .as_ref()
                .and_then(|d| d.pause.as_ref())
                .filter(|s| s.phase.probing())
                .and_then(|_| rules.drawdown?.pause.map(|p| p.probe_bps)),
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
    /// 每根已闭合柱调用一次。增险单未终结时 pending_increase 为真，含回报未知和撤单中。
    pub fn advance(
        &mut self,
        rules: Management,
        at_ns: i64,
        equity: &OnlyDecimal,
        holding: bool,
        pending_increase: bool,
    ) -> StrategyResult<&EntryStatus> {
        let last = self.last.as_ref();
        if last.is_some_and(|s| at_ns <= s.at_ns) {
            return Err(StrategyError::InvalidInput("unordered entry observations"));
        }
        let mut drawdown = rules
            .drawdown
            .map(|plan| plan.observe(last, at_ns, equity))
            .transpose()?;
        if let (Some(plan), Some(state)) = (rules.drawdown.and_then(|d| d.pause), &mut drawdown) {
            state.pause = plan.observe(self, at_ns, state, holding, pending_increase)?;
        }
        let today = last.filter(|s| s.at_ns.div_euclid(DAY) == at_ns.div_euclid(DAY));
        let daily_entries =
            today.map_or(0, |s| s.daily_entries) + i64::from(holding && !self.holding);
        // 分钟回放从空仓启动。首个收盘仍为初始权益，此后 UTC 零点的收盘权益即新日基准。
        let day_open = today.map_or(equity, |s| &s.day_open);
        let day_high = today
            .filter(|s| &s.day_high > equity)
            .map_or(equity, |s| &s.day_high);
        let daily_size = DailySizeState {
            loss: DailySizeProgress::observe(
                rules.daily_loss_sizes,
                today.map(|s| (s, &s.daily_size.loss)),
                at_ns,
                equity,
                day_open,
            ),
            drawdown: DailySizeProgress::observe(
                rules.daily_drawdown_sizes,
                today.map(|s| (s, &s.daily_size.drawdown)),
                at_ns,
                equity,
                day_high,
            ),
            restored: today.is_none() && last.is_some_and(|s| s.daily_size.active()),
        };
        let mut active = Vec::new();
        if rules.max_daily_entries.is_some_and(|n| daily_entries >= n) {
            active.push("daily-entry-limit");
        }
        // 先核实原增险单已终结且实仓归零，再解除上轮清仓。日界只重置日内限制。
        let exposed = holding || pending_increase;
        let mut daily_exit = last
            .and_then(|s| s.daily_exit.as_ref())
            .filter(|_| exposed)
            .cloned();
        // 同一收盘两线同时命中时日亏损先行，所有开仓限制仍逐项记录。
        for (limit, base, reason, enabled, exit_reason) in [
            (
                rules.max_daily_loss_bps,
                day_open,
                "daily-loss-limit",
                rules.exit_on_daily_loss,
                "daily-loss-exit",
            ),
            (
                rules.max_daily_drawdown_bps,
                day_high,
                "daily-drawdown-limit",
                rules.exit_on_daily_drawdown,
                "daily-drawdown-exit",
            ),
        ] {
            if let Some(bps) = limit
                && (today.is_some_and(|s| s.active.contains(&reason))
                    || daily_reached(equity, base, bps))
            {
                active.push(reason);
                if enabled && exposed && daily_exit.is_none() {
                    daily_exit = Some(DailyExit {
                        trigger_ns: at_ns,
                        equity: equity.clone(),
                        basis: base.clone(),
                        threshold_bps: bps,
                        reason: exit_reason,
                    });
                }
            }
        }
        if daily_exit
            .as_ref()
            .is_some_and(|exit| exit.trigger_ns.div_euclid(DAY) != at_ns.div_euclid(DAY))
        {
            active.push("daily-exit-pending");
        }
        if drawdown
            .as_ref()
            .and_then(|d| d.pause.as_ref())
            .is_some_and(|s| s.phase == PausePhase::Paused)
        {
            active.push("drawdown-pause");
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
            equity: equity.clone(),
            day_open: day_open.clone(),
            day_high: day_high.clone(),
            daily_exit,
            daily_size,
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
