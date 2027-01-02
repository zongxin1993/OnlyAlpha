//! 单标的净多限价策略的可选退出条件。按可见回报计数，不从委托推断成交。
use crate::{
    callback::{
        InstrumentContext, InstrumentDecision, OpenOrderStatus, StrategyError, StrategyParameter,
        StrategyResult,
    },
    partial::{PartialExit, PartialStage},
    reentry::{AfterExit, PriceCheck, Reentry, ReentryClock},
    timing::{HoldingClock, ProgressTarget, Stagnation, TimeExits},
    weighted::LongAction,
};
use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyOrderStatus},
    identifiers::OnlyOrderRequestId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
    trading::{OnlyPositionEffect, OnlyPositionMode, OnlyPositionSide},
};
use std::collections::BTreeMap;

pub const PARAMETERS: [&str; 120] = [
    "drawdown_reduce_bps",
    "drawdown_reduce_close_bps",
    "second_drawdown_reduce_bps",
    "second_drawdown_reduce_close_bps",
    "drawdown_exit_bps",
    "drawdown_cooldown_bars",
    "drawdown_reentry_size_bps",
    "rearm_after_drawdown",
    "drawdown_pause_bps",
    "drawdown_pause_bars",
    "drawdown_resume_bps",
    "drawdown_probe_size_bps",
    "drawdown_probe_max_entries",
    "drawdown_repause_bars",
    "drawdown_trigger_bps",
    "drawdown_size_bps",
    "drawdown_restore_bps",
    "second_drawdown_trigger_bps",
    "second_drawdown_size_bps",
    "second_drawdown_restore_bps",
    "drawdown_restore_confirm_bars",
    "stop_size_bps",
    "take_profit_size_bps",
    "protection_size_bps",
    "time_size_bps",
    "signal_size_bps",
    "loss_size_after",
    "loss_size_bps",
    "second_loss_size_after",
    "second_loss_size_bps",
    "staged_size_restore",
    "stop_cooldown_bars",
    "take_profit_cooldown_bars",
    "protection_cooldown_bars",
    "time_cooldown_bars",
    "signal_cooldown_bars",
    "rearm_after_stop",
    "rearm_after_take_profit",
    "rearm_after_protection",
    "rearm_after_time",
    "rearm_after_signal",
    "fresh_reentry_confirm",
    "recovery_bps",
    "recovery_r_milli",
    "recovery_confirm_bars",
    "pullback_bps",
    "pullback_r_milli",
    "pullback_confirm_bars",
    "progress_check_bars",
    "progress_min_r_milli",
    "second_progress_check_bars",
    "second_progress_min_r_milli",
    "stagnation_trigger_r_milli",
    "stagnation_after_partial",
    "stagnation_bars",
    "partial_timeout_bars",
    "second_partial_timeout_bars",
    "profit_lock_trigger_r_milli",
    "profit_lock_after_partial",
    "profit_lock_r_milli",
    "second_profit_lock_trigger_r_milli",
    "second_profit_lock_after_partial",
    "second_profit_lock_r_milli",
    "trailing_stop_r_milli",
    "trailing_giveback_bps",
    "take_profit_r_milli",
    "partial_take_profit_r_milli",
    "second_partial_take_profit_r_milli",
    "breakeven_trigger_r_milli",
    "trailing_trigger_r_milli",
    "partial_take_profit_bps",
    "partial_close_bps",
    "second_partial_take_profit_bps",
    "second_partial_close_bps",
    "breakeven_after_partial",
    "trailing_after_partial",
    "daily_loss_trigger_bps",
    "daily_loss_size_bps",
    "second_daily_loss_trigger_bps",
    "second_daily_loss_size_bps",
    "daily_loss_restore_bps",
    "second_daily_loss_restore_bps",
    "daily_loss_restore_confirm_bars",
    "daily_drawdown_trigger_bps",
    "daily_drawdown_size_bps",
    "second_daily_drawdown_trigger_bps",
    "second_daily_drawdown_size_bps",
    "daily_drawdown_restore_bps",
    "second_daily_drawdown_restore_bps",
    "daily_drawdown_restore_confirm_bars",
    "daily_loss_reduce_bps",
    "daily_loss_reduce_close_bps",
    "second_daily_loss_reduce_bps",
    "second_daily_loss_reduce_close_bps",
    "daily_drawdown_reduce_bps",
    "daily_drawdown_reduce_close_bps",
    "second_daily_drawdown_reduce_bps",
    "second_daily_drawdown_reduce_close_bps",
    "max_daily_entries",
    "max_daily_loss_bps",
    "max_daily_drawdown_bps",
    "exit_on_daily_loss",
    "exit_on_daily_drawdown",
    "max_consecutive_losses",
    "loss_cooldown_bars",
    "entry_start_minute",
    "entry_end_minute",
    "stop_atr_milli",
    "trailing_atr_milli",
    "breakeven_trigger_bps",
    "breakeven_offset_bps",
    "trailing_trigger_bps",
    "max_position_bps",
    "cooldown_bars",
    "trailing_stop_bps",
    "max_pending_bars",
    "cancel_on_reverse",
    "take_profit_bps",
    "stop_loss_bps",
    "max_holding_bars",
];

/// 净多仓的上涨触发距离。基点相对成本，千分之一 R 相对开仓时每单位的初始风险。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfitTrigger {
    Bps(i64),
    RiskMilli(i64),
}

impl ProfitTrigger {
    fn follows(self, previous: Self) -> bool {
        match (self, previous) {
            (Self::Bps(next), Self::Bps(last)) | (Self::RiskMilli(next), Self::RiskMilli(last)) => {
                next > last
            }
            _ => false,
        }
    }

    /// 使用实际成交成本和初始止损距离。触发价不按委托网格提前取整。
    pub fn price(
        self,
        cost: &OnlyDecimal,
        risk: Option<&OnlyDecimal>,
    ) -> StrategyResult<OnlyDecimal> {
        Ok(only_add(cost, &self.distance(cost, risk)?)?)
    }
    pub(crate) fn distance(
        self,
        cost: &OnlyDecimal,
        risk: Option<&OnlyDecimal>,
    ) -> StrategyResult<OnlyDecimal> {
        match self {
            Self::Bps(n) => scaled(cost, n, "0.0001"),
            Self::RiskMilli(n) => scaled(
                risk.filter(|r| !r.is_negative() && !r.is_zero())
                    .ok_or(BAD_PRICE)?,
                n,
                "0.001",
            ),
        }
    }
}

/// 锁盈或停滞检查只选一种启动方式。按成交启动时只认实际减仓档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockActivation {
    PeakRiskMilli(i64),
    AfterPartial(PartialStage),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfitLock {
    pub activation: LockActivation,
    pub retained_r_milli: i64,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Management {
    pub drawdown: Option<crate::entry::DrawdownPlan>,
    pub reentry: Reentry,
    pub loss_sizes: [Option<crate::entry::LossSize>; 2],
    pub staged_size_restore: bool,
    pub time_exits: TimeExits,
    pub profit_locks: [Option<ProfitLock>; 2],
    pub trailing_stop_r_milli: Option<i64>,
    pub trailing_giveback_bps: Option<i64>,
    pub partial: Option<PartialExit>,
    pub second_partial: Option<PartialExit>,
    pub breakeven_after_partial: Option<PartialStage>,
    pub trailing_after_partial: Option<PartialStage>,
    pub daily_loss_sizes: [Option<crate::entry::DailySizeTier>; 2],
    pub daily_drawdown_sizes: [Option<crate::entry::DailySizeTier>; 2],
    pub daily_loss: [Option<crate::entry::DrawdownReduction>; 2],
    pub daily_drawdown: [Option<crate::entry::DrawdownReduction>; 2],
    pub max_daily_entries: Option<i64>,
    pub max_daily_loss_bps: Option<i64>,
    pub max_daily_drawdown_bps: Option<i64>,
    pub exit_on_daily_loss: bool,
    pub exit_on_daily_drawdown: bool,
    pub max_consecutive_losses: Option<i64>,
    pub loss_cooldown_bars: Option<i64>,
    /// UTC 日内分钟，左闭右开。开始大于结束表示跨午夜。
    pub entry_window: Option<(i64, i64)>,
    pub stop_atr_milli: Option<i64>,
    pub trailing_atr_milli: Option<i64>,
    pub breakeven_trigger: Option<ProfitTrigger>,
    pub breakeven_offset_bps: Option<i64>,
    pub trailing_trigger: Option<ProfitTrigger>,
    pub max_position_bps: Option<i64>,
    pub cooldown_bars: Option<i64>,
    pub trailing_stop_bps: Option<i64>,
    pub max_pending_bars: Option<i64>,
    pub cancel_on_reverse: bool,
    pub take_profit: Option<ProfitTrigger>,
    pub stop_loss_bps: Option<i64>,
    pub max_holding_bars: Option<i64>,
}
impl Management {
    /// 解析可选的订单管理参数。未配置的限制保持关闭。
    ///
    /// ```standalone_crate
    /// use onlyalpha_strategy::{callback::StrategyParameter, management::Management};
    /// use std::collections::BTreeMap;
    /// let mut params = BTreeMap::from([("max_pending_bars".into(), StrategyParameter::Integer(2))]);
    /// let rules = Management::parse(&params).unwrap();
    /// assert_eq!(rules.max_pending_bars, Some(2));
    /// assert!(!rules.cancel_on_reverse);
    /// params.insert("max_pending_bars".into(), StrategyParameter::Integer(0));
    /// assert!(Management::parse(&params).is_err());
    /// ```
    pub fn parse(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<Self> {
        let read = |name: &str| match params.get(name) {
            None => Ok(None),
            Some(StrategyParameter::Integer(value))
                if match name {
                    "drawdown_cooldown_bars"
                    | "stop_cooldown_bars"
                    | "take_profit_cooldown_bars"
                    | "protection_cooldown_bars"
                    | "time_cooldown_bars"
                    | "signal_cooldown_bars" => *value >= 0,
                    "rearm_after_drawdown"
                    | "rearm_after_stop"
                    | "rearm_after_take_profit"
                    | "rearm_after_protection"
                    | "rearm_after_time"
                    | "rearm_after_signal"
                    | "fresh_reentry_confirm"
                    | "staged_size_restore"
                    | "exit_on_daily_loss"
                    | "exit_on_daily_drawdown"
                    | "cancel_on_reverse" => matches!(value, 0 | 1),
                    "breakeven_after_partial"
                    | "stagnation_after_partial"
                    | "trailing_after_partial"
                    | "profit_lock_after_partial"
                    | "second_profit_lock_after_partial" => matches!(value, 0..=2),
                    "entry_start_minute" => (0..1440).contains(value),
                    "entry_end_minute" => (0..=1440).contains(value),
                    "breakeven_offset_bps" => *value >= 0,
                    "daily_loss_restore_bps"
                    | "second_daily_loss_restore_bps"
                    | "daily_drawdown_restore_bps"
                    | "second_daily_drawdown_restore_bps"
                    | "drawdown_restore_bps"
                    | "second_drawdown_restore_bps"
                    | "drawdown_resume_bps" => (0..10000).contains(value),
                    "trailing_giveback_bps"
                    | "daily_loss_trigger_bps"
                    | "second_daily_loss_trigger_bps"
                    | "daily_drawdown_trigger_bps"
                    | "second_daily_drawdown_trigger_bps"
                    | "daily_loss_reduce_bps"
                    | "second_daily_loss_reduce_bps"
                    | "daily_drawdown_reduce_bps"
                    | "second_daily_drawdown_reduce_bps"
                    | "drawdown_reduce_bps"
                    | "second_drawdown_reduce_bps"
                    | "drawdown_exit_bps"
                    | "drawdown_reentry_size_bps"
                    | "drawdown_pause_bps"
                    | "drawdown_trigger_bps"
                    | "second_drawdown_trigger_bps"
                    | "stop_size_bps"
                    | "take_profit_size_bps"
                    | "protection_size_bps"
                    | "time_size_bps"
                    | "signal_size_bps"
                    | "max_position_bps"
                    | "max_daily_loss_bps"
                    | "max_daily_drawdown_bps" => (1..=10000).contains(value),
                    "pullback_bps"
                    | "stop_loss_bps"
                    | "trailing_stop_bps"
                    | "loss_size_bps"
                    | "second_loss_size_bps"
                    | "drawdown_size_bps"
                    | "drawdown_probe_size_bps"
                    | "daily_loss_size_bps"
                    | "second_daily_loss_size_bps"
                    | "daily_drawdown_size_bps"
                    | "second_daily_drawdown_size_bps"
                    | "daily_loss_reduce_close_bps"
                    | "second_daily_loss_reduce_close_bps"
                    | "daily_drawdown_reduce_close_bps"
                    | "second_daily_drawdown_reduce_close_bps"
                    | "drawdown_reduce_close_bps"
                    | "second_drawdown_reduce_close_bps"
                    | "second_drawdown_size_bps"
                    | "partial_close_bps"
                    | "second_partial_close_bps" => (1..10000).contains(value),
                    _ => *value > 0,
                } =>
            {
                Ok(Some(*value))
            }
            _ => Err(StrategyError::InvalidDefinition(
                "invalid order management parameter",
            )),
        };
        let trigger = |bps, risk| -> StrategyResult<_> {
            match (read(bps)?, read(risk)?) {
                (None, None) => Ok(None),
                (Some(n), None) => Ok(Some(ProfitTrigger::Bps(n))),
                (None, Some(n)) => Ok(Some(ProfitTrigger::RiskMilli(n))),
                _ => Err(StrategyError::InvalidDefinition(
                    "conflicting price trigger units",
                )),
            }
        };
        let target = |bps, risk, size| -> StrategyResult<_> {
            Ok(match (trigger(bps, risk)?, read(size)?) {
                (None, None) => None,
                (Some(trigger), Some(close_bps)) => Some(PartialExit { trigger, close_bps }),
                _ => {
                    return Err(StrategyError::InvalidDefinition(
                        "partial exit requires price and size",
                    ));
                }
            })
        };
        let partial = target(
            "partial_take_profit_bps",
            "partial_take_profit_r_milli",
            "partial_close_bps",
        )?;
        let mut second_partial = target(
            "second_partial_take_profit_bps",
            "second_partial_take_profit_r_milli",
            "second_partial_close_bps",
        )?;
        if let Some(second) = &mut second_partial {
            let first = partial.ok_or(StrategyError::InvalidDefinition(
                "missing first partial exit",
            ))?;
            second.close_bps += first.close_bps;
            if !second.trigger.follows(first.trigger) || second.close_bps >= 10000 {
                return Err(StrategyError::InvalidDefinition(
                    "invalid second partial exit",
                ));
            }
        }
        let activation = |key| -> StrategyResult<_> {
            match read(key)? {
                None | Some(0) => Ok(None),
                Some(1) if partial.is_some() => Ok(Some(PartialStage::First)),
                Some(2) if second_partial.is_some() => Ok(Some(PartialStage::Second)),
                _ => Err(StrategyError::InvalidDefinition(
                    "missing partial activation stage",
                )),
            }
        };
        let lock = |trigger, after, retained| -> StrategyResult<_> {
            let (activation, retained_r_milli) =
                match (read(trigger)?, activation(after)?, read(retained)?) {
                    (None, None, None) => return Ok(None),
                    (Some(n), None, Some(r)) if r < n => (LockActivation::PeakRiskMilli(n), r),
                    (None, Some(stage), Some(r)) => {
                        let target = match stage {
                            PartialStage::First => partial,
                            PartialStage::Second => second_partial,
                        }
                        .ok_or(StrategyError::InvalidDefinition("missing lock stage"))?;
                        // 按固定基点减仓时，只有固定初始止损可在冻结时换算出档位 R。
                        let below = match target.trigger {
                            ProfitTrigger::RiskMilli(n) => r < n,
                            ProfitTrigger::Bps(n) => read("stop_loss_bps")?.is_some_and(|stop| {
                                i128::from(r) * i128::from(stop) < i128::from(n) * 1000
                            }),
                        };
                        if !below {
                            return Err(StrategyError::InvalidDefinition(
                                "lock must be below partial target",
                            ));
                        }
                        (LockActivation::AfterPartial(stage), r)
                    }
                    _ => return Err(StrategyError::InvalidDefinition("invalid profit lock")),
                };
            Ok(Some(ProfitLock {
                activation,
                retained_r_milli,
            }))
        };
        let first = lock(
            "profit_lock_trigger_r_milli",
            "profit_lock_after_partial",
            "profit_lock_r_milli",
        )?;
        let second = lock(
            "second_profit_lock_trigger_r_milli",
            "second_profit_lock_after_partial",
            "second_profit_lock_r_milli",
        )?;
        if let Some(next) = second {
            let prior = first.ok_or(StrategyError::InvalidDefinition(
                "missing first profit lock",
            ))?;
            let ordered = match (prior.activation, next.activation) {
                (LockActivation::PeakRiskMilli(a), LockActivation::PeakRiskMilli(b)) => a < b,
                (LockActivation::AfterPartial(a), LockActivation::AfterPartial(b)) => a < b,
                _ => true,
            };
            if !ordered || prior.retained_r_milli >= next.retained_r_milli {
                return Err(StrategyError::InvalidDefinition("unordered profit locks"));
            }
        }
        let progress = |bars, target| -> StrategyResult<_> {
            match (read(bars)?, read(target)?) {
                (None, None) => Ok(None),
                (Some(bars), Some(min_r_milli)) => Ok(Some(ProgressTarget { bars, min_r_milli })),
                _ => Err(StrategyError::InvalidDefinition(
                    "incomplete progress target",
                )),
            }
        };
        let first_check = progress("progress_check_bars", "progress_min_r_milli")?;
        let second_check = progress("second_progress_check_bars", "second_progress_min_r_milli")?;
        if let Some(b) = second_check
            && !first_check.is_some_and(|a| a.bars < b.bars && a.min_r_milli < b.min_r_milli)
        {
            return Err(StrategyError::InvalidDefinition(
                "unordered progress targets",
            ));
        }
        let stagnation = match (
            read("stagnation_bars")?,
            read("stagnation_trigger_r_milli")?,
            activation("stagnation_after_partial")?,
        ) {
            (None, None, None) => None,
            (Some(bars), Some(n), None) => Some(Stagnation {
                bars,
                activation: LockActivation::PeakRiskMilli(n),
            }),
            (Some(bars), None, Some(stage)) => Some(Stagnation {
                bars,
                activation: LockActivation::AfterPartial(stage),
            }),
            _ => return Err(StrategyError::InvalidDefinition("invalid stagnation rule")),
        };
        let partial_bars = [
            read("partial_timeout_bars")?,
            read("second_partial_timeout_bars")?,
        ];
        if (partial_bars[0].is_some() && partial.is_none())
            || (partial_bars[1].is_some() && second_partial.is_none())
        {
            return Err(StrategyError::InvalidDefinition(
                "missing partial timeout stage",
            ));
        }
        let loss_size = |after, bps| -> StrategyResult<_> {
            match (read(after)?, read(bps)?) {
                (None, None) => Ok(None),
                (Some(after), Some(bps)) => Ok(Some(crate::entry::LossSize { after, bps })),
                _ => Err(StrategyError::InvalidDefinition("incomplete loss size")),
            }
        };
        let first_size = loss_size("loss_size_after", "loss_size_bps")?;
        let second_size = loss_size("second_loss_size_after", "second_loss_size_bps")?;
        let restore = read("staged_size_restore")?;
        if (first_size.is_none() && (second_size.is_some() || restore.is_some()))
            || first_size
                .zip(second_size)
                .is_some_and(|(a, b)| b.after <= a.after || b.bps >= a.bps)
        {
            return Err(StrategyError::InvalidDefinition("invalid loss size ladder"));
        }
        let exit_on_daily_loss = read("exit_on_daily_loss")? == Some(1);
        let exit_on_daily_drawdown = read("exit_on_daily_drawdown")? == Some(1);
        let max_daily_loss_bps = read("max_daily_loss_bps")?;
        let max_daily_drawdown_bps = read("max_daily_drawdown_bps")?;
        if (exit_on_daily_loss && max_daily_loss_bps.is_none())
            || (exit_on_daily_drawdown && max_daily_drawdown_bps.is_none())
        {
            return Err(StrategyError::InvalidDefinition(
                "daily exit requires its daily limit",
            ));
        }
        let daily_sizes = |first, second, confirm| -> StrategyResult<_> {
            let bars = read(confirm)?;
            let tier = |(line, size, restore)| -> StrategyResult<_> {
                match (read(line)?, read(size)?, read(restore)?) {
                    (None, None, None) => Ok(None),
                    (Some(trigger_bps), Some(size_bps), restore)
                        if restore.is_none_or(|line| line < trigger_bps) =>
                    {
                        Ok(Some(crate::entry::DailySizeTier {
                            trigger_bps,
                            size_bps,
                            recovery: restore.map(|restore_bps| crate::entry::DailySizeRecovery {
                                restore_bps,
                                confirm_bars: bars.unwrap_or(1),
                            }),
                        }))
                    }
                    _ => Err(StrategyError::InvalidDefinition("invalid daily size tier")),
                }
            };
            let first = tier(first)?;
            let second = tier(second)?;
            if second.is_some_and(|s| {
                first.is_none_or(|f| {
                    s.trigger_bps <= f.trigger_bps
                        || s.size_bps >= f.size_bps
                        || s.recovery
                            .zip(f.recovery)
                            .is_some_and(|(b, a)| b.restore_bps <= a.restore_bps)
                })
            }) || (bars.is_some()
                && ![first, second]
                    .into_iter()
                    .flatten()
                    .any(|t| t.recovery.is_some()))
            {
                return Err(StrategyError::InvalidDefinition(
                    "invalid daily size ladder",
                ));
            }
            Ok([first, second])
        };
        let daily_loss_sizes = daily_sizes(
            (
                "daily_loss_trigger_bps",
                "daily_loss_size_bps",
                "daily_loss_restore_bps",
            ),
            (
                "second_daily_loss_trigger_bps",
                "second_daily_loss_size_bps",
                "second_daily_loss_restore_bps",
            ),
            "daily_loss_restore_confirm_bars",
        )?;
        let daily_drawdown_sizes = daily_sizes(
            (
                "daily_drawdown_trigger_bps",
                "daily_drawdown_size_bps",
                "daily_drawdown_restore_bps",
            ),
            (
                "second_daily_drawdown_trigger_bps",
                "second_daily_drawdown_size_bps",
                "second_daily_drawdown_restore_bps",
            ),
            "daily_drawdown_restore_confirm_bars",
        )?;
        let reduction = |line, size| -> StrategyResult<_> {
            match (read(line)?, read(size)?) {
                (None, None) => Ok(None),
                (Some(trigger_bps), Some(close_bps)) => Ok(Some(crate::entry::DrawdownReduction {
                    trigger_bps,
                    close_bps,
                })),
                _ => Err(StrategyError::InvalidDefinition(
                    "incomplete drawdown reduction",
                )),
            }
        };
        let ladder = |(first, size), (second, more), exit| -> StrategyResult<_> {
            let a = reduction(first, size)?;
            let b = reduction(second, more)?;
            if b.is_some_and(|s| {
                a.is_none_or(|r| s.trigger_bps <= r.trigger_bps || s.close_bps <= r.close_bps)
            }) || b
                .or(a)
                .zip(exit)
                .is_some_and(|(r, limit)| r.trigger_bps >= limit)
            {
                return Err(StrategyError::InvalidDefinition("invalid reduction ladder"));
            }
            Ok([a, b])
        };
        let daily_loss = ladder(
            ("daily_loss_reduce_bps", "daily_loss_reduce_close_bps"),
            (
                "second_daily_loss_reduce_bps",
                "second_daily_loss_reduce_close_bps",
            ),
            max_daily_loss_bps.filter(|_| exit_on_daily_loss),
        )?;
        let daily_drawdown = ladder(
            (
                "daily_drawdown_reduce_bps",
                "daily_drawdown_reduce_close_bps",
            ),
            (
                "second_daily_drawdown_reduce_bps",
                "second_daily_drawdown_reduce_close_bps",
            ),
            max_daily_drawdown_bps.filter(|_| exit_on_daily_drawdown),
        )?;
        let drawdown = {
            let tier = |trigger, size, restore, default| -> StrategyResult<_> {
                match (read(trigger)?, read(size)?, read(restore)?) {
                    (None, None, None) => Ok(None),
                    (Some(trigger_bps), Some(size_bps), restore)
                        if restore.unwrap_or(default) < trigger_bps =>
                    {
                        Ok(Some(crate::entry::DrawdownTier {
                            trigger_bps,
                            size_bps,
                            restore_bps: restore.unwrap_or(default),
                        }))
                    }
                    _ => Err(StrategyError::InvalidDefinition("invalid drawdown tier")),
                }
            };
            let first = tier(
                "drawdown_trigger_bps",
                "drawdown_size_bps",
                "drawdown_restore_bps",
                0,
            )?;
            let second = tier(
                "second_drawdown_trigger_bps",
                "second_drawdown_size_bps",
                "second_drawdown_restore_bps",
                first.map_or(0, |v| v.trigger_bps),
            )?;
            let confirm = read("drawdown_restore_confirm_bars")?;
            let exit_bps = read("drawdown_exit_bps")?;
            let [reduce, second_reduce] = ladder(
                ("drawdown_reduce_bps", "drawdown_reduce_close_bps"),
                (
                    "second_drawdown_reduce_bps",
                    "second_drawdown_reduce_close_bps",
                ),
                exit_bps,
            )?;
            if (first.is_none() && (reduce.is_some() || exit_bps.is_some()))
                || (exit_bps.is_none()
                    && !exit_on_daily_loss
                    && !exit_on_daily_drawdown
                    && [
                        "drawdown_cooldown_bars",
                        "drawdown_reentry_size_bps",
                        "rearm_after_drawdown",
                    ]
                    .iter()
                    .any(|key| params.contains_key(*key)))
            {
                return Err(StrategyError::InvalidDefinition(
                    "invalid drawdown position protection",
                ));
            }
            let pause = match (
                read("drawdown_pause_bps")?,
                read("drawdown_pause_bars")?,
                read("drawdown_resume_bps")?,
                read("drawdown_probe_size_bps")?,
                read("drawdown_probe_max_entries")?,
                read("drawdown_repause_bars")?,
            ) {
                (None, None, None, None, None, None) => None,
                (
                    Some(trigger_bps),
                    Some(bars),
                    Some(resume_bps),
                    Some(probe_bps),
                    limit,
                    retry,
                ) if resume_bps < trigger_bps
                    && second
                        .or(first)
                        .is_some_and(|t| t.trigger_bps < trigger_bps) =>
                {
                    Some(crate::entry::DrawdownPause {
                        trigger_bps,
                        bars,
                        resume_bps,
                        probe_bps,
                        max_entries: limit.unwrap_or(1),
                        repause_bars: retry.unwrap_or(bars),
                    })
                }
                _ => return Err(StrategyError::InvalidDefinition("invalid drawdown pause")),
            };
            match first {
                Some(first)
                    if second.is_none_or(|s| {
                        s.trigger_bps > first.trigger_bps
                            && s.size_bps < first.size_bps
                            && s.restore_bps > first.restore_bps
                    }) =>
                {
                    Some(crate::entry::DrawdownPlan {
                        first,
                        second,
                        confirm_bars: confirm.unwrap_or(1),
                        pause,
                        reduce,
                        second_reduce,
                        exit_bps,
                    })
                }
                None if second.is_none() && confirm.is_none() => None,
                _ => return Err(StrategyError::InvalidDefinition("invalid drawdown ladder")),
            }
        };
        let after = |bars, rearm, size| -> StrategyResult<_> {
            Ok(AfterExit {
                cooldown: read(bars)?,
                size_bps: read(size)?,
                rearm: read(rearm)? == Some(1),
            })
        };
        let check = |bps, risk, bars| -> StrategyResult<_> {
            match (trigger(bps, risk)?, read(bars)?) {
                (None, None) => Ok(None),
                (Some(distance), n) => Ok(Some(PriceCheck {
                    distance,
                    bars: n.unwrap_or(1),
                })),
                _ => Err(StrategyError::InvalidDefinition("missing reentry price")),
            }
        };
        let policy = Self {
            drawdown,
            loss_sizes: [first_size, second_size],
            staged_size_restore: restore == Some(1),
            reentry: Reentry {
                drawdown: after(
                    "drawdown_cooldown_bars",
                    "rearm_after_drawdown",
                    "drawdown_reentry_size_bps",
                )?,
                stop: after("stop_cooldown_bars", "rearm_after_stop", "stop_size_bps")?,
                take_profit: after(
                    "take_profit_cooldown_bars",
                    "rearm_after_take_profit",
                    "take_profit_size_bps",
                )?,
                protection: after(
                    "protection_cooldown_bars",
                    "rearm_after_protection",
                    "protection_size_bps",
                )?,
                time: after("time_cooldown_bars", "rearm_after_time", "time_size_bps")?,
                signal: after(
                    "signal_cooldown_bars",
                    "rearm_after_signal",
                    "signal_size_bps",
                )?,
                fresh_confirm: read("fresh_reentry_confirm")? == Some(1),
                recovery: check("recovery_bps", "recovery_r_milli", "recovery_confirm_bars")?,
                pullback: check("pullback_bps", "pullback_r_milli", "pullback_confirm_bars")?,
            },
            time_exits: TimeExits {
                progress: [first_check, second_check],
                stagnation,
                partial_bars,
            },
            profit_locks: [first, second],
            trailing_stop_r_milli: read("trailing_stop_r_milli")?,
            trailing_giveback_bps: read("trailing_giveback_bps")?,
            partial,
            second_partial,
            breakeven_after_partial: activation("breakeven_after_partial")?,
            trailing_after_partial: activation("trailing_after_partial")?,
            entry_window: match (read("entry_start_minute")?, read("entry_end_minute")?) {
                (None, None) => None,
                (Some(start), Some(end)) if start != end => Some((start, end)),
                _ => return Err(StrategyError::InvalidDefinition("invalid UTC entry window")),
            },
            daily_loss_sizes,
            daily_drawdown_sizes,
            daily_loss,
            daily_drawdown,
            max_daily_entries: read("max_daily_entries")?,
            max_daily_loss_bps,
            max_daily_drawdown_bps,
            exit_on_daily_loss,
            exit_on_daily_drawdown,
            max_consecutive_losses: read("max_consecutive_losses")?,
            loss_cooldown_bars: read("loss_cooldown_bars")?,
            stop_atr_milli: read("stop_atr_milli")?,
            trailing_atr_milli: read("trailing_atr_milli")?,
            breakeven_trigger: trigger("breakeven_trigger_bps", "breakeven_trigger_r_milli")?,
            breakeven_offset_bps: read("breakeven_offset_bps")?,
            trailing_trigger: trigger("trailing_trigger_bps", "trailing_trigger_r_milli")?,
            max_position_bps: read("max_position_bps")?,
            cooldown_bars: read("cooldown_bars")?,
            trailing_stop_bps: read("trailing_stop_bps")?,
            max_pending_bars: read("max_pending_bars")?,
            cancel_on_reverse: read("cancel_on_reverse")? == Some(1),
            take_profit: trigger("take_profit_bps", "take_profit_r_milli")?,
            stop_loss_bps: read("stop_loss_bps")?,
            max_holding_bars: read("max_holding_bars")?,
        };
        if policy.max_consecutive_losses.is_some() != policy.loss_cooldown_bars.is_some() {
            return Err(StrategyError::InvalidDefinition(
                "loss limit and cooldown required together",
            ));
        }
        if policy.reentry.pullback.is_some() && policy.take_profit.is_none() {
            return Err(StrategyError::InvalidDefinition(
                "pullback requires take profit",
            ));
        }
        if (policy.uses_r() || policy.reentry.recovery.is_some())
            && policy.stop_loss_bps.is_none()
            && policy.stop_atr_milli.is_none()
        {
            return Err(StrategyError::InvalidDefinition(
                "R trigger requires an initial stop",
            ));
        }
        if second_partial
            .or(partial)
            .is_some_and(|last| policy.take_profit.is_some_and(|n| !n.follows(last.trigger)))
            || (policy.breakeven_after_partial.is_some() && policy.breakeven_trigger.is_some())
            || (policy.trailing_after_partial.is_some()
                && (!policy.trails() || policy.trailing_trigger.is_some()))
        {
            return Err(StrategyError::InvalidDefinition(
                "conflicting partial exit rules",
            ));
        }
        let breakeven = policy.breakeven_trigger.or_else(|| {
            Some(
                match policy.breakeven_after_partial? {
                    PartialStage::First => partial?,
                    PartialStage::Second => second_partial?,
                }
                .trigger,
            )
        });
        if (policy.stop_loss_bps.is_some() && policy.stop_atr_milli.is_some())
            || policy.trail_distances().into_iter().flatten().count() > 1
            || (policy.trailing_giveback_bps.is_some()
                && policy.trailing_trigger.is_none()
                && policy.trailing_after_partial.is_none())
            || (policy.trailing_trigger.is_some() && !policy.trails())
            || policy
                .breakeven_offset_bps
                .is_some_and(|v| match breakeven {
                    None => true,
                    Some(ProfitTrigger::Bps(n)) => v >= n,
                    // ATR 在开仓前未知，只有零偏移可保证低于触发价。
                    Some(ProfitTrigger::RiskMilli(n)) => {
                        policy.stop_loss_bps.map_or(v != 0, |loss| {
                            i128::from(v) * 1000 >= i128::from(n) * i128::from(loss)
                        })
                    }
                })
        {
            return Err(StrategyError::InvalidDefinition(
                "conflicting or incomplete stop parameters",
            ));
        }
        Ok(policy)
    }
    /// 条件策略专属参数按键判定。显式传入关闭值也需要对应的条件计划。
    pub fn requires_conditions(name: &str) -> bool {
        matches!(
            name,
            "stop_atr_milli"
                | "trailing_atr_milli"
                | "rearm_after_stop"
                | "rearm_after_take_profit"
                | "rearm_after_protection"
                | "rearm_after_time"
                | "rearm_after_signal"
                | "rearm_after_drawdown"
                | "fresh_reentry_confirm"
        )
    }
    pub fn validate_plan(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<Self> {
        let policy = Self::parse(params)?;
        let risk = params
            .values()
            .any(|p| matches!(p, StrategyParameter::RiskBps(_)));
        if (params.keys().any(|k| Self::requires_conditions(k))
            && !matches!(
                params.get("conditions"),
                Some(StrategyParameter::Conditions(_))
            ))
            || (risk && policy.stop_loss_bps.is_none() && policy.stop_atr_milli.is_none())
            || (!risk && policy.max_position_bps.is_some())
        {
            return Err(StrategyError::InvalidDefinition(
                "missing or incompatible risk inputs",
            ));
        }
        Ok(policy)
    }
    pub fn entry_block(
        self,
        price: &OnlyDecimal,
        atr: Option<&OnlyDecimal>,
    ) -> StrategyResult<Option<&'static str>> {
        if self.uses_atr() && atr.is_none_or(|n| n.is_negative() || n.is_zero()) {
            return Ok(Some("atr-not-ready"));
        }
        if self.stop_atr_milli.is_some() && self.distance(price, atr)?.is_none_or(|d| d >= *price) {
            return Ok(Some("invalid-stop-distance"));
        }
        Ok(None)
    }
    pub fn count(params: &BTreeMap<String, StrategyParameter>) -> usize {
        PARAMETERS
            .iter()
            .filter(|k| params.contains_key(**k))
            .count()
    }
    pub fn uses_atr(self) -> bool {
        self.stop_atr_milli.is_some() || self.trailing_atr_milli.is_some()
    }
    /// 任一价格触发条件按本轮初始风险计量时，需要固定原开仓单的实际成本。
    pub fn uses_r(self) -> bool {
        self.reentry.needs_r()
            || self.time_exits.needs_opening_high(0)
            || self.profit_locks.iter().any(Option::is_some)
            || self.trailing_stop_r_milli.is_some()
            || self.trailing_giveback_bps.is_some()
            || [
                self.take_profit,
                self.partial.map(|p| p.trigger),
                self.second_partial.map(|p| p.trigger),
                self.breakeven_trigger,
                self.trailing_trigger,
            ]
            .into_iter()
            .any(|t| matches!(t, Some(ProfitTrigger::RiskMilli(_))))
    }
    fn trail_distances(self) -> [Option<i64>; 4] {
        [
            self.trailing_stop_bps,
            self.trailing_atr_milli,
            self.trailing_stop_r_milli,
            self.trailing_giveback_bps,
        ]
    }
    fn trails(self) -> bool {
        self.trail_distances().into_iter().any(|n| n.is_some())
    }
    pub fn needs_peak(self) -> bool {
        self.trails()
            || self.time_exits.enabled()
            || self.profit_locks.iter().any(Option::is_some)
            || self.breakeven_trigger.is_some()
            || self.breakeven_after_partial.is_some()
    }
    pub fn needs_price(self) -> bool {
        self.reentry.enabled()
            || self.controls_size()
            || self.has_daily_reduction()
            || self.partial.is_some()
            || self.take_profit.is_some()
            || self.stop_loss_bps.is_some()
            || self.uses_atr()
            || self.needs_peak()
    }
    /// 根据已入账的减仓启用保护。持仓内的峰值、计时和入场 ATR 不重置。
    pub fn for_position(mut self, filled: Option<PartialStage>) -> Self {
        for lock in &mut self.profit_locks {
            if lock.is_some_and(
                |v| matches!(v.activation, LockActivation::AfterPartial(s) if Some(s) > filled),
            ) {
                *lock = None;
            }
        }
        if self.trailing_after_partial > filled {
            self.trailing_stop_bps = None;
            self.trailing_atr_milli = None;
            self.trailing_stop_r_milli = None;
            self.trailing_giveback_bps = None;
        }
        if self.breakeven_after_partial > filled {
            self.breakeven_after_partial = None;
        }
        self
    }
    /// ATR 仅使用开仓信号时已闭合的值。倍率参数 1500 表示 1.5 倍。
    pub fn distance(
        self,
        price: &OnlyDecimal,
        atr: Option<&OnlyDecimal>,
    ) -> StrategyResult<Option<OnlyDecimal>> {
        if price.is_zero() || price.is_negative() {
            return Err(BAD_PRICE);
        }
        if let Some(n) = self.stop_atr_milli {
            return Ok(Some(atr_gap(atr, n)?));
        }
        self.stop_loss_bps
            .map(|n| scaled(price, n, "0.0001"))
            .transpose()
    }
    pub fn protection(
        self,
        cost: &OnlyDecimal,
        peak: Option<&OnlyDecimal>,
        atr: Option<&OnlyDecimal>,
    ) -> StrategyResult<Protection> {
        let mut levels = Protection {
            initial_risk_distance: self.distance(cost, atr)?,
            ..Default::default()
        };
        let risk = levels.initial_risk_distance.as_ref();
        if let Some(gap) = risk {
            levels.stop = Some(only_subtract(cost, gap)?);
        }
        if let Some(n) = self.take_profit {
            levels.take = Some(n.price(cost, risk)?);
        }
        if self.needs_peak() {
            let peak = peak
                .filter(|p| !p.is_zero() && !p.is_negative())
                .ok_or(BAD_PRICE)?;
            let reached = |trigger: ProfitTrigger| -> StrategyResult<bool> {
                Ok(peak >= &trigger.price(cost, risk)?)
            };
            if self.breakeven_after_partial.is_some()
                || self
                    .breakeven_trigger
                    .map(reached)
                    .transpose()?
                    .unwrap_or(false)
            {
                levels.breakeven = Some(only_add(
                    cost,
                    &scaled(
                        cost,
                        self.breakeven_offset_bps.unwrap_or_default(),
                        "0.0001",
                    )?,
                )?);
            }
            for (rule, line) in self.profit_locks.into_iter().zip(&mut levels.profit_locks) {
                if let Some(rule) = rule {
                    if let LockActivation::PeakRiskMilli(n) = rule.activation
                        && !reached(ProfitTrigger::RiskMilli(n))?
                    {
                        continue;
                    }
                    *line =
                        Some(ProfitTrigger::RiskMilli(rule.retained_r_milli).price(cost, risk)?);
                }
            }
            if self.trails()
                && match self.trailing_trigger {
                    Some(n) => reached(n)?,
                    None => true,
                }
            {
                let gap = if let Some(n) = self.trailing_stop_r_milli {
                    scaled(risk.ok_or(BAD_PRICE)?, n, "0.001")?
                } else if let Some(n) = self.trailing_giveback_bps {
                    if peak <= cost {
                        return Ok(levels);
                    }
                    scaled(&only_subtract(peak, cost)?, n, "0.0001")?
                } else if let Some(n) = self.trailing_atr_milli {
                    atr_gap(atr, n)?
                } else {
                    scaled(peak, self.trailing_stop_bps.ok_or(BAD_PRICE)?, "0.0001")?
                };
                levels.trailing = Some(only_subtract(peak, &gap)?);
            }
        }
        Ok(levels)
    }

    /// 成交可见当根为 0。保护价同时触及时，先初始止损，再保本、锁盈和移动止损。
    pub fn exit_reason(
        self,
        clock: &HoldingClock,
        prices: Option<(&OnlyDecimal, &OnlyDecimal)>,
        atr: Option<&OnlyDecimal>,
    ) -> StrategyResult<Option<&'static str>> {
        let held = clock
            .held
            .ok_or(StrategyError::InvalidInput("missing holding bar"))?;
        let peak = clock.peak.as_ref();
        if self.needs_price() {
            let (cost, close) = prices.ok_or(BAD_PRICE)?;
            if close.is_zero()
                || close.is_negative()
                || (self.needs_peak() && peak.is_none_or(|p| p < close))
            {
                return Err(BAD_PRICE);
            }
            let levels = self.protection(cost, peak, atr)?;
            for (line, why) in [
                (levels.stop.as_ref(), "stop-loss"),
                (levels.breakeven.as_ref(), "breakeven-stop"),
                (levels.profit_lock(), "profit-lock"),
                (
                    levels.trailing.as_ref(),
                    if self.trailing_giveback_bps.is_some() {
                        "profit-giveback"
                    } else {
                        "trailing-stop"
                    },
                ),
            ] {
                if line.is_some_and(|v| close <= v) {
                    return Ok(Some(why));
                }
            }
            if levels.take.as_ref().is_some_and(|v| close >= v) {
                return Ok(Some("take-profit"));
            }
        }
        if let Some(reason) = clock.timeout(self.time_exits) {
            return Ok(Some(reason));
        }
        Ok(self
            .max_holding_bars
            .filter(|n| held >= *n)
            .map(|_| "max-holding"))
    }
}

const BAD_PRICE: StrategyError = StrategyError::InvalidInput("invalid protection price");
pub(crate) fn scaled(value: &OnlyDecimal, n: i64, scale: &str) -> StrategyResult<OnlyDecimal> {
    let factor = only_multiply(&n.to_string().parse()?, &scale.parse()?)?;
    Ok(only_multiply(value, &factor)?)
}
fn atr_gap(atr: Option<&OnlyDecimal>, n: i64) -> StrategyResult<OnlyDecimal> {
    scaled(
        atr.filter(|v| !v.is_zero() && !v.is_negative())
            .ok_or(BAD_PRICE)?,
        n,
        "0.001",
    )
}
#[derive(Default)]
pub struct Protection {
    pub profit_locks: [Option<OnlyDecimal>; 2],
    pub initial_risk_distance: Option<OnlyDecimal>,
    pub stop: Option<OnlyDecimal>,
    pub take: Option<OnlyDecimal>,
    pub breakeven: Option<OnlyDecimal>,
    pub trailing: Option<OnlyDecimal>,
}
impl Protection {
    /// 两档可由不同事件启动，后激活的低档不得降低已生效的保护价。
    pub fn profit_lock(&self) -> Option<&OnlyDecimal> {
        self.profit_locks[1]
            .as_ref()
            .or(self.profit_locks[0].as_ref())
    }
    pub fn effective_stop(&self) -> Option<&OnlyDecimal> {
        [
            self.stop.as_ref(),
            self.breakeven.as_ref(),
            self.profit_lock(),
            self.trailing.as_ref(),
        ]
        .into_iter()
        .flatten()
        .reduce(|a, b| if a >= b { a } else { b })
    }
}

/// 由执行端口在装配时指定。原生策略的参数名称不决定订单语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitMode {
    SpotTarget,
    ContractOrder,
}

struct PendingOrder {
    id: OnlyOrderRequestId,
    waited: i64,
    partial: bool,
    cancelling: bool,
    deferred_exit: Option<(&'static str, OnlyDecimal)>,
}

struct ExpectedReduction {
    stage: PartialStage,
    before: OnlyDecimal,
    target: OnlyDecimal,
}

struct PartialPosition {
    initial: OnlyDecimal,
    lowest: OnlyDecimal,
    filled: Option<PartialStage>,
    expected: Option<ExpectedReduction>,
}

impl PartialPosition {
    fn new(quantity: &OnlyDecimal) -> Self {
        Self {
            initial: quantity.clone(),
            lowest: quantity.clone(),
            filled: None,
            expected: None,
        }
    }

    // 实际持仓减少也可能来自作者主动减仓。只确认本轮发出、委托身份连续且已达到余仓目标的档位。
    fn observe(
        &mut self,
        held: &OnlyDecimal,
        ctx: &InstrumentContext<'_>,
        previous: Option<&PendingOrder>,
    ) -> StrategyResult<()> {
        if held > &self.lowest {
            self.expected = None;
            return Ok(());
        }
        if held < &self.lowest {
            self.lowest = held.clone();
        }
        let Some(expected) = self.expected.as_ref() else {
            return Ok(());
        };
        match ctx.open_orders {
            [] => {
                if held == &expected.target {
                    self.filled = Some(expected.stage);
                }
            }
            [order]
                if ctx.should_observe_exit()
                    && previous.is_none_or(|p| p.id == order.request_id)
                    && held >= &expected.target
                    && only_subtract(&expected.before, held)? == order.filled_quantity =>
            {
                // 已减仓量必须来自本单。未知时只核对可见的累计成交，不推算余量。
                if let Some(remaining) = &order.remaining_quantity {
                    if only_subtract(held, remaining)? == expected.target {
                        return Ok(());
                    }
                } else if order.status == OpenOrderStatus::Unknown {
                    return Ok(());
                }
            }
            _ => {}
        }
        self.expected = None;
        Ok(())
    }
}

/// 单策略、单标的的有序回调。调用方保证仓位与委托均来自本策略的同一执行链，
/// 两次回调间不能混入外部成交。正式受理与成交身份由执行端口核对。
pub struct OrderClock {
    reentry: ReentryClock,
    managed_exit: Option<&'static str>,
    risk_cost: Option<OnlyDecimal>,
    mode: ExitMode,
    partial: Option<PartialPosition>,
    drawdown_position: crate::partial::DrawdownPosition,
    entries: crate::entry::EntryClock,
    entry_atr: Option<OnlyDecimal>,
    pending: Option<PendingOrder>,
    holding: HoldingClock,
    cooldown: i64,
}
impl OrderClock {
    pub fn new(mode: ExitMode) -> Self {
        Self {
            reentry: ReentryClock::default(),
            managed_exit: None,
            risk_cost: None,
            mode,
            partial: None,
            drawdown_position: Default::default(),
            entries: Default::default(),
            entry_atr: None,
            pending: None,
            holding: HoldingClock::default(),
            cooldown: 0,
        }
    }

    /// 在本根条件计算前关联执行端已经核实的成交。没有清仓成交时传 None。
    pub fn prepare_reentry(
        &mut self,
        rules: Management,
        at: i64,
        close: &OnlyDecimal,
        cost: Option<&OnlyDecimal>,
        exit: Option<crate::reentry::ClosingFill>,
    ) -> StrategyResult<Option<&crate::reentry::ReentryState>> {
        let cost = cost.map(|p| self.risk_cost.as_ref().unwrap_or(p));
        self.reentry
            .advance(rules, at, close, cost, self.entry_atr.as_ref(), exit)?;
        Ok(self.reentry.state())
    }

    /// 最近一次 apply 由宿主实际触发的清仓原因。策略自己的原因文本不参与分类。
    pub fn managed_exit(&self) -> Option<&'static str> {
        self.managed_exit
    }

    pub fn apply(
        &mut self,
        rules: Management,
        ctx: &InstrumentContext<'_>,
        decision: InstrumentDecision,
    ) -> StrategyResult<InstrumentDecision> {
        self.managed_exit = None;
        let long = ctx.position.filter(|p| p.side() == OnlyPositionSide::Long);
        let opening = ctx.open_orders.iter().find(|order| {
            &order.instrument == ctx.instrument
                && order.side == OnlyOrderSide::Buy
                && !order.reduces_exposure
        });
        // 从首次见单开始核对。原买单分次成交时，等原单结束后再固定初仓。
        let uses_r = rules.uses_r();
        let single_entry = rules.partial.is_some()
            || uses_r
            || rules.controls_size()
            || rules.has_daily_reduction();
        if single_entry && let Some(buy) = opening {
            let matches_position = match long {
                Some(p) => &buy.filled_quantity == p.quantity(),
                None => buy.filled_quantity.is_zero(),
            };
            if (long.is_some() && (self.partial.is_some() || self.risk_cost.is_some()))
                || ctx.open_orders.len() != 1
                || self
                    .pending
                    .as_ref()
                    .is_some_and(|previous| previous.id != buy.request_id)
                || !matches_position
            {
                return Err(StrategyError::InvalidInput("inconsistent opening order"));
            }
            self.partial = None;
        } else if let Some(p) = long
            && rules.partial.is_some()
        {
            self.partial
                .get_or_insert_with(|| PartialPosition::new(p.quantity()))
                .observe(p.quantity(), ctx, self.pending.as_ref())?;
        } else {
            self.partial = None;
        }
        let filled = self.partial.as_ref().and_then(|state| state.filled);
        // 只在原买单结束、实际持仓可见时固定 R 的成本。部分卖出、保本、跟踪均不改写。
        if long.is_none() {
            self.risk_cost = None;
        } else if uses_r && opening.is_none() && self.risk_cost.is_none() {
            self.risk_cost = Some(
                long.and_then(|p| p.average_cost())
                    .ok_or(BAD_PRICE)?
                    .clone(),
            );
        }
        let minute_time = || {
            i64::try_from(ctx.time.as_of.unix_nanos())
                .map_err(|_| StrategyError::InvalidInput("invalid minute timestamp"))
        };
        if rules.reentry.tracks_exit() && !self.reentry.prepared(minute_time()?) {
            return Err(StrategyError::InvalidInput("missing reentry observation"));
        }
        let guarded = rules.has_daily_size()
            || rules.has_daily_reduction()
            || rules.exit_on_daily_loss
            || rules.exit_on_daily_drawdown
            || rules
                .drawdown
                .is_some_and(|plan| plan.pause.is_some() || plan.protects_position());
        let (entry_block, size_bps, daily_exit) = if rules.manages_entries() {
            let status = self.entries.advance(
                rules,
                minute_time()?,
                ctx.account.total_equity,
                ctx.position.is_some_and(|p| {
                    !p.quantity().is_zero() && (!guarded || p.side() == OnlyPositionSide::Long)
                }),
                ctx.open_orders.iter().any(|o| !o.reduces_exposure),
            )?;
            if rules.protects_position() {
                self.drawdown_position.observe(
                    rules,
                    status,
                    long.map(|p| p.quantity()),
                    opening.is_some(),
                    ctx.limit_basis
                        .and_then(|b| b.rules)
                        .filter(|r| r.instrument_id() == ctx.instrument),
                )?;
            }
            (
                status.block(),
                status.size_control(rules, &self.reentry).effective_bps(),
                status.daily_exit.as_ref().map(|d| d.reason),
            )
        } else {
            (None, 10000, None)
        };
        // 只跟随可见持仓变化。卖出意图、撤单和未确认委托都不能启动冷却。
        let cost = self
            .risk_cost
            .as_ref()
            .or_else(|| long.and_then(|p| p.average_cost()));
        let close = ctx.limit_basis.map(|b| b.close);
        if long.is_some() {
            let at = minute_time()?;
            if opening.is_some() && uses_r && rules.time_exits.enabled() {
                self.holding
                    .observe_opening(rules.time_exits, at, close.ok_or(BAD_PRICE)?)?;
            } else {
                self.holding
                    .advance(rules, at, close, cost, self.entry_atr.as_ref(), filled)?;
            }
        } else if self.holding.held.is_some() {
            if !rules.reentry.enabled() {
                self.cooldown = rules.cooldown_bars.unwrap_or_default();
            }
            self.holding = HoldingClock::default();
        }
        let order = match ctx.open_orders {
            [] => None,
            [order] => Some(order),
            _ => {
                if let Some(pending) = &mut self.pending {
                    pending.deferred_exit = None;
                }
                return InstrumentDecision::hold("order-unconfirmed");
            }
        };
        let watch_partial = ctx.should_observe_exit();
        let exit = if long.is_some() && (order.is_none() || watch_partial) {
            rules
                .for_position(filled)
                .exit_reason(&self.holding, cost.zip(close), self.entry_atr.as_ref())?
                .or(self.drawdown_position.exit_ns.map(|_| "drawdown-exit"))
                .or(daily_exit)
        } else {
            None
        };
        // 只把同标的、覆盖全部实仓的退出信号延续到撤单后。
        // 原生回调也能明确要求只卖一部分，不能将其放大为整仓退出。
        let (exiting, reducing) = if self.mode == ExitMode::SpotTarget {
            (
                decision.quantity().is_some_and(OnlyDecimal::is_zero),
                decision
                    .quantity()
                    .is_some_and(|q| long.is_some_and(|p| q < p.quantity())),
            )
        } else {
            let sell = decision
                .order_intent()
                .filter(|intent| {
                    intent.instrument() == ctx.instrument
                        && intent.side() == OnlyOrderSide::Sell
                        && intent
                            .execution_intent()
                            .is_some_and(|e| e.reduces_exposure())
                })
                .and_then(|intent| intent.contract_quantity());
            (
                long.is_some_and(|p| sell == Some(p.quantity())),
                sell.is_some_and(|q| long.is_some_and(|p| q <= p.quantity())),
            )
        };
        let execution = decision
            .order_intent()
            .and_then(|intent| intent.execution_intent());
        let increasing = decision
            .quantity()
            .is_some_and(|q| long.map_or(!q.is_zero(), |p| q > p.quantity()))
            || execution.is_some_and(|e| !e.reduces_exposure());
        let opens_net_long = ctx.position.is_none()
            && match self.mode {
                ExitMode::SpotTarget => decision.quantity().is_some_and(|q| !q.is_zero()),
                ExitMode::ContractOrder => execution.is_some_and(|e| {
                    e.position_mode() == OnlyPositionMode::Netting
                        && e.position_side() == OnlyPositionSide::Long
                        && e.position_effect() == OnlyPositionEffect::Open
                        && e.side() == OnlyOrderSide::Buy
                }),
            };
        // 归零时可能仍有未成交的增仓单。已确认的单子沿用风险撤单，未知单只观察。
        let reentry_block = self.reentry.state().and_then(|s| s.block());
        let blocked = if increasing && single_entry && (long.is_some() || opening.is_some()) {
            Some(if rules.partial.is_some() {
                "partial-no-increase"
            } else {
                "risk-no-increase"
            })
        } else if guarded && increasing && (!opens_net_long || order.is_some()) {
            // 净多试探不能借原生开空或其他在途单绕过缩量，减险与原单撤回仍优先处理。
            Some("risk-no-increase")
        } else {
            entry_block.or(reentry_block).filter(|_| increasing)
        };
        if let Some(order) = order {
            if let Some(previous) = &mut self.pending
                && previous.id != order.request_id
            {
                // 不能把另一张订单的消失当作旧委托的撤单回报。
                if previous.cancelling {
                    previous.deferred_exit = None;
                    return InstrumentDecision::hold("order-unconfirmed");
                }
                self.pending = None;
            }
            let pending = self.pending.get_or_insert_with(|| PendingOrder {
                id: order.request_id.clone(),
                waited: 0,
                partial: false,
                cancelling: false,
                deferred_exit: None,
            });
            // 未知时不推算余量、不发命令。清仓信号只跟随这张委托，
            // 需要先有可核对的减仓数量，恢复后才可据此撤单或清仓。
            if watch_partial {
                if order.remaining_quantity.is_some() && order.status != OpenOrderStatus::Unknown {
                    pending.partial = true;
                }
                if pending.deferred_exit.is_none()
                    && let Some(reason) = exit.or(exiting.then_some("signal-exit"))
                    && let Some(held) = long
                {
                    pending.deferred_exit = Some((reason, held.quantity().clone()));
                }
            }
            if pending.cancelling
                || (watch_partial
                    && order.status == OpenOrderStatus::Known(OnlyOrderStatus::PendingCancel))
            {
                return InstrumentDecision::hold("cancel-pending");
            }
            if !matches!(
                order.status,
                OpenOrderStatus::Known(
                    OnlyOrderStatus::Accepted | OnlyOrderStatus::PartiallyFilled
                )
            ) || (watch_partial && order.remaining_quantity.is_none())
            {
                return InstrumentDecision::hold("order-unconfirmed");
            }
            if decision.cancel_reason().is_some()
                && (!rules.cancel_on_reverse
                    || order.side != OnlyOrderSide::Buy
                    || order.reduces_exposure)
            {
                return Err(StrategyError::InvalidDecision(
                    "entry cancellation requires a pending buy",
                ));
            }
            pending.waited = pending.waited.saturating_add(1);
            if rules.max_pending_bars.is_some_and(|n| pending.waited >= n) {
                pending.cancelling = true;
                return Ok(InstrumentDecision::cancel_timeout());
            }
            if pending.partial && watch_partial {
                if pending.deferred_exit.is_some() {
                    pending.cancelling = true;
                    return Ok(InstrumentDecision::cancel_partial());
                }
                return InstrumentDecision::hold("partial-pending");
            }
            if !order.reduces_exposure
                && (entry_block.is_some()
                    || reentry_block.is_some()
                    || self.drawdown_position.needs_reduction()
                    || self.drawdown_position.exit_ns.is_some()
                    || (guarded && order.side != OnlyOrderSide::Buy))
            {
                pending.cancelling = true;
                return Ok(InstrumentDecision::cancel_risk_entry());
            }
            if order.side == OnlyOrderSide::Buy
                && !order.reduces_exposure
                && rules.cancel_on_reverse
                && (decision.cancel_reason().is_some()
                    || decision.quantity().is_some_and(OnlyDecimal::is_zero))
            {
                pending.cancelling = true;
                return Ok(InstrumentDecision::cancel_entry());
            }
            // 现货目标量会扣除在途量。合约直接返回订单，即使其他保护接管或减仓已达标，也须等原整仓单终结。
            if (daily_exit.is_some() || rules.has_daily_reduction())
                && order.reduces_exposure
                && execution.is_some_and(|e| e.reduces_exposure())
            {
                return InstrumentDecision::hold(if daily_exit.is_some() {
                    "daily-exit-pending"
                } else {
                    "sell-pending"
                });
            }
            return match blocked {
                Some(reason) => InstrumentDecision::hold(reason),
                None => Ok(decision),
            };
        }
        // 首次观察即未知时没有余量可核对。若直接入账，必须看见原仓位确已减少。
        let deferred_exit = self.pending.take().and_then(|order| {
            let (reason, before) = order.deferred_exit?;
            (order.partial || long.is_some_and(|p| p.quantity() < &before)).then_some(reason)
        });
        if decision.cancel_reason().is_some() {
            return Err(StrategyError::InvalidDecision("no pending entry"));
        }
        if self.cooldown > 0 && long.is_none() {
            self.cooldown -= 1;
            return InstrumentDecision::hold("cooldown");
        }
        if let Some(reason) = reentry_block {
            return InstrumentDecision::hold(reason);
        }
        if rules.uses_atr() && long.is_none() {
            self.entry_atr = if decision.quantity().is_some_and(|q| !q.is_zero())
                || decision.order_intent().is_some()
            {
                Some(
                    ctx.factors
                        .get("atr")?
                        .filter(|v| !v.is_zero() && !v.is_negative())
                        .ok_or(BAD_PRICE)?
                        .clone(),
                )
            } else {
                None
            };
        }
        if let Some(p) = long
            && let Some(reason) = deferred_exit.or(exit)
        {
            let action = LongAction::Close(p.quantity().clone());
            let close = if self.mode == ExitMode::SpotTarget {
                action.spot_decision(ctx, [reason; 3])
            } else {
                action.contract_decision(ctx, [reason; 3])
            }?;
            self.managed_exit = Some(reason);
            return Ok(close);
        }
        let mut minimum = None;
        if let Some(p) = long
            && let Some(stage) = self.drawdown_position.selected()
            && !exiting
        {
            let grid = ctx
                .limit_basis
                .and_then(|b| b.rules)
                .filter(|r| r.instrument_id() == ctx.instrument)
                .ok_or(BAD_PRICE)?;
            let limit = ctx.limit_price(OnlyOrderSide::Sell)?;
            if let Some(change) = self.drawdown_position.split(p.quantity(), &limit, grid)? {
                return change.decision(stage.reason(), self.mode, ctx);
            }
            // 回撤卖量不足下限时仍保留原生减仓，或继续检查独立止盈。
            if reducing {
                return Ok(decision);
            }
            minimum = Some(stage.minimum_reason());
        }
        if let (Some(p), Some(state)) = (long, self.partial.as_mut())
            // 数量异常回升时不能按回升后的持仓重复卖出。
            && p.quantity() == &state.lowest
            && decision.order_intent().is_none()
            && decision
                .quantity()
                .is_none_or(|target| target == p.quantity())
        {
            let basis = ctx.limit_basis.ok_or(BAD_PRICE)?;
            let cost = self
                .risk_cost
                .as_ref()
                .or_else(|| p.average_cost())
                .ok_or(BAD_PRICE)?;
            if let Some((stage, partial)) =
                rules.partial_target(cost, basis.close, self.entry_atr.as_ref(), filled)?
            {
                let grid = basis
                    .rules
                    .filter(|r| r.instrument_id() == ctx.instrument)
                    .ok_or(BAD_PRICE)?;
                let sell = ctx.limit_price(OnlyOrderSide::Sell)?;
                return match partial.split(&state.initial, p.quantity(), &sell, grid)? {
                    Some(change) => {
                        let target = change.remaining.clone();
                        let intent = change.decision(stage.reason(), self.mode, ctx)?;
                        state.expected = Some(ExpectedReduction {
                            stage,
                            before: p.quantity().clone(),
                            target,
                        });
                        Ok(intent)
                    }
                    None => InstrumentDecision::hold(minimum.unwrap_or("partial-below-minimum")),
                };
            }
        }
        if let Some(reason) = minimum.or(blocked) {
            if long.is_none() {
                self.entry_atr = None;
            }
            return InstrumentDecision::hold(reason);
        }

        if opens_net_long && size_bps < 10000 {
            return ctx.reduce_opening(&decision, size_bps, rules, self.entry_atr.as_ref());
        }
        Ok(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_waits_for_confirmation_and_rechecks_the_actual_position() {
        use crate::callback::{AccountSummary, DecisionTime, OpenOrder, StrategyFactors};
        use onlyalpha_domain::{
            identifiers::OnlyInstrumentId, strategy::ReadonlyPosition, time::OnlyTimestamp,
        };
        let instrument: OnlyInstrumentId = "A.X".parse().unwrap();
        let now = OnlyTimestamp::from_unix_nanos(60_000_000_000_i64.into());
        let cash: OnlyDecimal = "100".parse().unwrap();
        let params = BTreeMap::from([(
            "target_quantity".into(),
            StrategyParameter::Decimal(cash.clone()),
        )]);
        let position = ReadonlyPosition::new(
            instrument.clone(),
            "0.12".parse().unwrap(),
            Some(cash.clone()),
        )
        .unwrap();
        let order = OpenOrder {
            request_id: "buy".parse().unwrap(),
            instrument: instrument.clone(),
            side: OnlyOrderSide::Buy,
            reduces_exposure: false,
            status: OpenOrderStatus::Known(OnlyOrderStatus::PartiallyFilled),
            filled_quantity: "0.12".parse().unwrap(),
            remaining_quantity: Some("0.88".parse().unwrap()),
        };
        let mut unknown = order.clone();
        unknown.status = OpenOrderStatus::Unknown;
        unknown.remaining_quantity = None;
        let factors = StrategyFactors::new(BTreeMap::new());
        let mut ctx = InstrumentContext {
            previous_factors: None,
            condition_triggers: None,
            time: DecisionTime {
                as_of: &now,
                visible_until: &now,
                calendar_version: "test",
            },
            account: AccountSummary {
                timestamp: &now,
                cash_available: &cash,
                total_equity: &cash,
            },
            instrument: &instrument,
            open_orders: std::slice::from_ref(&unknown),
            factors: &factors,
            position: Some(&position),
            params: &params,
            limit_basis: None,
        };
        let mut clock = OrderClock::new(ExitMode::SpotTarget);
        let policy = Management {
            cancel_on_reverse: true,
            max_holding_bars: Some(1),
            ..Management::default()
        };
        assert_eq!(
            clock
                .apply(policy, &ctx, InstrumentDecision::cancel_entry())
                .unwrap()
                .reason(),
            "order-unconfirmed"
        );
        ctx.open_orders = std::slice::from_ref(&order);
        assert_eq!(
            clock
                .apply(policy, &ctx, InstrumentDecision::cancel_entry())
                .unwrap()
                .cancel_reason(),
            Some("reverse-entry")
        );
        assert_eq!(
            clock
                .apply(policy, &ctx, InstrumentDecision::cancel_entry())
                .unwrap()
                .reason(),
            "cancel-pending"
        );
        ctx.open_orders = &[];
        let sell = clock
            .apply(policy, &ctx, InstrumentDecision::hold("hold").unwrap())
            .unwrap();
        assert_eq!(sell.reason(), "max-holding");
        assert!(sell.quantity().unwrap().is_zero());
        let cooling = Management {
            cooldown_bars: Some(2),
            ..policy
        };
        let buy = || InstrumentDecision::target_quantity("1".parse().unwrap(), "open").unwrap();
        // 已请求平仓，仓位仍在时不得启动计时。
        assert_eq!(
            clock.apply(cooling, &ctx, buy()).unwrap().reason(),
            "max-holding"
        );
        ctx.position = None;
        for reason in ["cooldown", "cooldown", "open"] {
            assert_eq!(clock.apply(cooling, &ctx, buy()).unwrap().reason(), reason);
        }
        // 时段外买单只能撤一次，未确认时不能补发。已成交部分仍由原退出规则处理。
        let restricted = Management {
            entry_window: Some((1, 2)),
            max_holding_bars: Some(1),
            ..Default::default()
        };
        let mut guarded = OrderClock::new(ExitMode::SpotTarget);
        let mut exit = order.clone();
        exit.side = OnlyOrderSide::Sell;
        exit.reduces_exposure = true;
        for (minute, held, pending, reason) in [
            (1, false, None, "open"),
            (2, true, Some(&unknown), "order-unconfirmed"),
            (3, true, Some(&order), "risk-entry-cancel"),
            (4, true, Some(&order), "cancel-pending"),
            (5, true, None, "max-holding"),
            (6, true, Some(&exit), "hold"),
            (7, false, None, "outside-entry-window"),
        ] {
            let at = OnlyTimestamp::from_unix_nanos((minute * 60_000_000_000_i64).into());
            let current = InstrumentContext {
                time: DecisionTime {
                    as_of: &at,
                    visible_until: &at,
                    calendar_version: "test",
                },
                position: held.then_some(&position),
                open_orders: pending.map_or(&[][..], std::slice::from_ref),
                ..ctx
            };
            let action = if held {
                InstrumentDecision::hold("hold").unwrap()
            } else {
                buy()
            };
            let decision = guarded.apply(restricted, &current, action).unwrap();
            assert_eq!(decision.reason(), reason);
            assert_eq!(decision.cancel_reason().is_some(), minute == 3);
            if minute == 5 {
                assert!(decision.quantity().unwrap().is_zero());
            }
        }
        // 清仓时仍有一张增险单，先观察未知状态，确认可撤后只撤一次。
        let mut guarded = OrderClock::new(ExitMode::SpotTarget);
        let mut reentry = Management::default();
        reentry.reentry.signal.cooldown = Some(3);
        guarded
            .prepare_reentry(reentry, 0, &cash, Some(&cash), None)
            .unwrap();
        let mut active = order.clone();
        active.filled_quantity = "0".parse().unwrap();
        active.status = OpenOrderStatus::Known(OnlyOrderStatus::Accepted);
        for (minute, pending, reason) in [
            (1, Some(&unknown), "order-unconfirmed"),
            (2, Some(&active), "risk-entry-cancel"),
            (3, Some(&active), "cancel-pending"),
            (4, None, "open"),
        ] {
            let ns = minute * 60_000_000_000_i64;
            let at = OnlyTimestamp::from_unix_nanos(ns.into());
            let current = InstrumentContext {
                time: DecisionTime {
                    as_of: &at,
                    visible_until: &at,
                    calendar_version: "test",
                },
                position: None,
                open_orders: pending.map_or(&[][..], std::slice::from_ref),
                ..ctx
            };
            guarded
                .prepare_reentry(
                    reentry,
                    ns,
                    &cash,
                    None,
                    (minute == 1).then(|| crate::reentry::ClosingFill {
                        reason: "signal-exit".into(),
                        price: cash.clone(),
                    }),
                )
                .unwrap();
            let action = guarded.apply(reentry, &current, buy()).unwrap();
            assert_eq!(action.reason(), reason);
            assert_eq!(action.cancel_reason().is_some(), minute == 2);
        }
        let trailing = Management {
            trailing_stop_bps: Some(100),
            ..Default::default()
        };
        let peak = "120".parse().unwrap();
        let normal = "100".parse().unwrap();
        let tick = "0.01".parse().unwrap();
        for (held, price, reason) in [
            (true, &peak, "hold"),
            (true, &normal, "trailing-stop"),
            (false, &normal, "hold"),
            (true, &normal, "hold"),
        ] {
            ctx.position = held.then_some(&position);
            ctx.limit_basis = Some(crate::limits::LimitBasis {
                close: price,
                tick: &tick,
                rules: None,
            });
            let decision = clock
                .apply(trailing, &ctx, InstrumentDecision::hold("hold").unwrap())
                .unwrap();
            assert_eq!(decision.reason(), reason);
        }
    }
    #[test]
    fn activation_and_exit_use_closed_prices_and_frozen_volatility() {
        let d = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let p = Management {
            stop_atr_milli: Some(1500),
            breakeven_trigger: Some(ProfitTrigger::Bps(100)),
            breakeven_offset_bps: Some(5),
            trailing_atr_milli: Some(1000),
            trailing_trigger: Some(ProfitTrigger::Bps(200)),
            ..Default::default()
        };
        let levels = |peak: &str| {
            p.protection(&d("100"), Some(&d(peak)), Some(&d("2")))
                .unwrap()
        };
        assert_eq!(levels("100.999").effective_stop(), Some(&d("97")));
        assert_eq!(levels("101").effective_stop(), Some(&d("100.05")));
        assert_eq!(levels("101.999").trailing, None);
        assert_eq!(levels("102").trailing, Some(d("100")));
        assert_eq!(levels("105").effective_stop(), Some(&d("103")));
        let exit = |last: &str| {
            p.exit_reason(
                &HoldingClock::sample(1, Some(&d("105"))),
                Some((&d("100"), &d(last))),
                Some(&d("2")),
            )
            .unwrap()
        };
        assert_eq!(exit("103.01"), None);
        assert_eq!(exit("103"), Some("trailing-stop"));
        assert_eq!(exit("100.05"), Some("breakeven-stop"));
        assert_eq!(exit("97"), Some("stop-loss"));
        for price in [d("0"), d("-1")] {
            assert!(p.distance(&price, Some(&d("1"))).is_err());
            assert!(
                p.protection(&d("100"), Some(&price), Some(&d("1")))
                    .is_err()
            );
        }
    }
    #[test]
    fn incompatible_risk_parameters_are_rejected() {
        use StrategyParameter::{Integer, RiskBps};
        for values in [
            vec![("quantity", RiskBps(10))],
            vec![("max_position_bps", Integer(1000))],
            vec![("breakeven_offset_bps", Integer(1))],
            vec![
                ("breakeven_trigger_bps", Integer(5)),
                ("breakeven_offset_bps", Integer(5)),
            ],
            vec![("trailing_trigger_bps", Integer(1))],
            vec![("stop_atr_milli", Integer(1))],
            vec![
                ("stop_loss_bps", Integer(50)),
                ("stop_atr_milli", Integer(1000)),
            ],
            vec![
                ("trailing_stop_bps", Integer(50)),
                ("trailing_atr_milli", Integer(1000)),
            ],
        ] {
            assert!(
                Management::validate_plan(
                    &values
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), v))
                        .collect()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn trailing_stop_uses_exact_peak_and_fixed_stop_has_precedence() {
        let policy = Management {
            trailing_stop_bps: Some(250),
            stop_loss_bps: Some(100),
            take_profit: Some(ProfitTrigger::Bps(1)),
            ..Default::default()
        };
        let peak = "120".parse().unwrap();
        let cost = "100".parse().unwrap();
        for (close, reason) in [
            ("117.000000000001", "take-profit"),
            ("117", "trailing-stop"),
            ("99", "stop-loss"),
        ] {
            assert_eq!(
                policy
                    .exit_reason(
                        &HoldingClock::sample(0, Some(&peak)),
                        Some((&cost, &close.parse().unwrap())),
                        None
                    )
                    .unwrap(),
                Some(reason)
            );
        }
        assert!(
            policy
                .exit_reason(&HoldingClock::sample(1, None), Some((&cost, &peak)), None)
                .is_err()
        );
    }
    #[test]
    fn exact_cost_boundaries_and_exit_precedence() {
        let policy = Management {
            take_profit: Some(ProfitTrigger::Bps(125)),
            stop_loss_bps: Some(250),
            max_holding_bars: Some(2),
            ..Management::default()
        };
        let cost = "80".parse().unwrap();
        for (close, age, expected) in [
            ("78", 2, Some("stop-loss")),
            ("81", 0, Some("take-profit")),
            ("78.0001", 1, None),
            ("80.9999", 2, Some("max-holding")),
        ] {
            assert_eq!(
                policy
                    .exit_reason(
                        &HoldingClock::sample(age, None),
                        Some((&cost, &close.parse().unwrap())),
                        None
                    )
                    .unwrap(),
                expected
            );
        }
        assert!(
            policy
                .exit_reason(&HoldingClock::sample(0, None), None, None)
                .is_err()
        );
        for (key, value) in [
            ("cancel_on_reverse", 2),
            ("max_pending_bars", 0),
            ("stop_loss_bps", 10000),
            ("trailing_stop_bps", 10000),
            ("cooldown_bars", 0),
            ("take_profit_bps", -1),
            ("max_holding_bars", 0),
        ] {
            assert!(
                Management::parse(&BTreeMap::from([(
                    key.to_string(),
                    StrategyParameter::Integer(value)
                )]))
                .is_err()
            );
        }
    }
}
