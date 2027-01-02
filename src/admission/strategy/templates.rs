//! 模板只描述作者可编辑的初始选择，不携带发布身份或执行权限。
use super::*;
use onlyalpha_calculation::factor_expr::FactorExpr;

const CATALOG: [(&str, &str); 76] = [
    ("average", "双均线"),
    ("threshold", "单因子阈值"),
    ("dual", "独立开平"),
    ("blend", "多因子权重组合"),
    ("ema_trend", "EMA 趋势"),
    ("macd_trend", "MACD 趋势"),
    ("reentry", "布林带回归"),
    ("breakout", "唐奇安突破"),
    ("ema_risk", "EMA 趋势与 ATR 风险仓位"),
    ("macd_protected", "MACD 趋势与保本移动止损"),
    ("reentry_atr", "布林带回归与 ATR 止损"),
    ("breakout_risk", "唐奇安突破与 ATR 移动止损"),
    ("ema_daily", "EMA 趋势与日内风险限制"),
    ("macd_session", "MACD 跨午夜开仓与连亏暂停"),
    ("partial_profit", "分钟动量与两档止盈"),
    ("partial_trailing", "分钟动量与减仓后移动保护"),
    ("partial_ladder", "分钟动量与三档止盈"),
    ("partial_staged", "分钟动量与分档保本移动保护"),
    ("fixed_risk_reward", "固定止损与 3R 止盈"),
    ("atr_risk_reward", "ATR 止损与 1.5R 止盈"),
    ("risk_ladder", "按初始风险分三档止盈"),
    ("risk_staged", "1R 保本与 2R 移动保护"),
    ("risk_profit_lock", "2R 后锁定 0.5R 浮盈"),
    ("risk_trailing", "2R 后按 1R 距离移动保护"),
    ("risk_step_lock", "1R 保本与两档减仓后锁盈"),
    ("risk_giveback", "2R 后浮盈回吐四成退出"),
    ("risk_progress", "限时未达到 3R 退出"),
    ("risk_progress_staged", "分阶段检查 1R 和 3R"),
    ("risk_stagnation", "2R 后连续两根未创新高退出"),
    ("risk_partial_timeout", "分档减仓后余仓限时退出"),
    ("reentry_cooldown", "按退出原因差异化冷却"),
    ("reentry_confirm", "时间退出后重新确认开仓"),
    ("reentry_recovery", "止损后等待价格恢复"),
    ("reentry_pullback", "止盈后回踩再入场"),
    ("size_after_stop", "止损后下轮减半开仓"),
    ("size_loss_ladder", "连亏两档缩减开仓金额"),
    ("size_win_restore", "盈利后逐档恢复权益仓位"),
    ("size_reentry_risk", "止损后等待价格恢复并缩减风险预算"),
    ("drawdown_size", "账户权益回撤后减半开仓"),
    ("drawdown_ladder", "权益回撤两档缩减开仓金额"),
    ("drawdown_restore", "回撤收窄后确认并恢复仓位"),
    ("drawdown_loss_risk", "权益回撤与连亏联合限制风险预算"),
    ("drawdown_pause", "深度回撤后跨日暂停开仓"),
    ("drawdown_probe", "暂停后按受限金额试探开仓"),
    ("drawdown_probe_retry", "风险预算试探亏损后延长暂停"),
    ("drawdown_recovery", "权益回撤暂停后分步恢复"),
    ("drawdown_reduce", "权益回撤减仓与分批止盈"),
    ("drawdown_exit", "权益深度回撤清仓"),
    ("drawdown_reduce_exit", "权益回撤先减仓再清仓"),
    ("drawdown_exit_recovery", "回撤清仓后暂停与试探恢复"),
    ("drawdown_reduce_ladder", "权益回撤逐档减仓"),
    ("drawdown_reduce_jump", "权益回撤跳档减仓"),
    ("drawdown_reduce_ladder_exit", "权益回撤两档减仓后清仓"),
    ("drawdown_reduce_mixed", "分批止盈后按权益回撤逐档减仓"),
    ("daily_loss_size", "日亏损后减半开仓"),
    ("daily_drawdown_size", "日内回撤后减半开仓"),
    ("daily_loss_size_ladder", "日亏损两档缩减开仓金额"),
    ("daily_drawdown_size_ladder", "日内回撤两档缩减开仓数量"),
    ("daily_size_restore", "日亏损缩量后换日恢复权益比例"),
    (
        "daily_size_mixed",
        "日内缩量与连亏和账户回撤共同限制风险预算",
    ),
    ("daily_loss_size_recovery", "日亏损收窄后恢复开仓"),
    ("daily_drawdown_size_recovery", "日内回撤修复后恢复开仓"),
    (
        "daily_loss_size_staged_recovery",
        "日亏损收窄后逐档恢复开仓",
    ),
    (
        "daily_drawdown_size_staged_recovery",
        "日内回撤修复后逐档恢复开仓",
    ),
    ("daily_size_retrigger", "日内恢复后再次回撤缩量"),
    (
        "daily_size_recovery_mixed",
        "日内分别恢复并保留连亏和账户回撤限制",
    ),
    ("daily_loss_reduce", "日亏损触线减仓"),
    ("daily_drawdown_reduce", "日内权益回撤减仓"),
    ("daily_loss_reduce_ladder", "日亏损两档累计减仓"),
    ("daily_drawdown_reduce_ladder", "日内权益回撤两档累计减仓"),
    ("daily_reduce_exit", "日亏损先减仓再清仓"),
    ("daily_reduce_mixed", "分批止盈与日内和账户回撤联合减仓"),
    ("daily_loss_exit", "日亏损触线清仓"),
    ("daily_drawdown_exit", "日内权益回撤清仓"),
    ("daily_risk_exit", "日亏损与日内回撤联合清仓"),
    ("daily_exit_recovery", "日内清仓后跨日恢复与缩量开仓"),
];

fn target(market: &str, instrument: &str, id: &str) -> Result<Value> {
    let pair = match id {
        "average" => (MOVING_AVERAGE_ENTRY, USDM_MEAN_ENTRY),
        "threshold" => (SPOT_THRESHOLD_ENTRY, USDM_THRESHOLD_ENTRY),
        "dual" => (SPOT_DUAL_ENTRY, USDM_DUAL_ENTRY),
        "blend" => (SPOT_BLEND_ENTRY, USDM_BLEND_ENTRY),
        _ => (SPOT_CONDITIONAL_ENTRY, USDM_CONDITIONAL_ENTRY),
    };
    let (entry, internal) = match market {
        "BINANCE_SPOT" => (pair.0, "SPOT"),
        "BINANCE_USDM" => (pair.1, "USDM"),
        _ => return Err(Error::Invalid),
    };
    market_input(entry, internal, instrument).map_err(|_| Error::Invalid)?;
    Ok(json!({"entry_point":entry,"market":market,"instrument_id":instrument}))
}

fn describe(market: &str, instrument: &str, id: &str, title: &str) -> Result<Value> {
    let variant = id;
    let id = match variant {
        "ema_risk" | "ema_daily" => "ema_trend",
        "macd_protected" | "macd_session" => "macd_trend",
        "reentry_atr" => "reentry",
        "breakout_risk" => "breakout",
        "partial_ladder"
        | "partial_staged"
        | "partial_trailing"
        | "fixed_risk_reward"
        | "atr_risk_reward"
        | "risk_ladder"
        | "risk_staged"
        | "risk_profit_lock"
        | "risk_trailing"
        | "risk_step_lock"
        | "risk_giveback"
        | "risk_progress"
        | "risk_progress_staged"
        | "risk_stagnation"
        | "risk_partial_timeout"
        | "reentry_cooldown"
        | "reentry_confirm"
        | "reentry_recovery"
        | "reentry_pullback"
        | "size_after_stop"
        | "size_loss_ladder"
        | "size_win_restore"
        | "size_reentry_risk"
        | "drawdown_size"
        | "drawdown_ladder"
        | "drawdown_restore"
        | "drawdown_loss_risk"
        | "drawdown_pause"
        | "drawdown_probe"
        | "drawdown_probe_retry"
        | "drawdown_recovery"
        | "drawdown_reduce"
        | "drawdown_exit"
        | "drawdown_reduce_exit"
        | "drawdown_reduce_ladder"
        | "drawdown_reduce_jump"
        | "drawdown_reduce_ladder_exit"
        | "drawdown_reduce_mixed"
        | "drawdown_exit_recovery"
        | "daily_loss_size"
        | "daily_drawdown_size"
        | "daily_loss_size_ladder"
        | "daily_drawdown_size_ladder"
        | "daily_size_restore"
        | "daily_size_mixed"
        | "daily_loss_size_recovery"
        | "daily_drawdown_size_recovery"
        | "daily_loss_size_staged_recovery"
        | "daily_drawdown_size_staged_recovery"
        | "daily_size_retrigger"
        | "daily_size_recovery_mixed"
        | "daily_loss_reduce"
        | "daily_drawdown_reduce"
        | "daily_loss_reduce_ladder"
        | "daily_drawdown_reduce_ladder"
        | "daily_reduce_exit"
        | "daily_reduce_mixed"
        | "daily_loss_exit"
        | "daily_drawdown_exit"
        | "daily_risk_exit"
        | "daily_exit_recovery" => "partial_profit",
        other => other,
    };
    let target = target(market, instrument, id)?;
    let mut params = json!({"buy_offset_bps":{"integer":"35"},"sell_offset_bps":{"integer":"-35"}});
    let key = if market == "BINANCE_SPOT" {
        "target_quantity"
    } else {
        "quantity"
    };
    params[key] = if matches!(id, "ema_trend" | "breakout") {
        json!({"equity_bps":"2000"})
    } else {
        json!({"notional":"200"})
    };
    let mut factors = json!({});
    let mut add = |alias: &str, asset: &str, period: Option<u32>| {
        factors[alias] = json!({"asset":asset,"period":period});
    };
    let term = |alias: &str, op: &str, right: Value| json!({"left":{"factor":alias},"op":op,"right":right});
    let gt = |a: &str, b: &str| term(a, "GT", json!({"factor":b}));
    match id {
        "partial_profit" => {
            add("price", "$close", None);
            let previous = json!({"previous":"price"});
            params["conditions"] = json!({
                "entry":{"mode":"ALL","items":[term("price","GT",previous.clone())]},
                "exit":{"mode":"ALL","items":[term("price","LT",previous)],"confirm_bars":3}
            });
        }
        "average" => {
            add("fast", "ema", Some(5));
            add("slow", "ema", Some(20));
        }
        "threshold" => {
            add("signal", "roc", Some(10));
            params["open_threshold"] = json!({"decimal":"0.2"});
            params["close_threshold"] = json!({"decimal":"0"});
        }
        "dual" => {
            add("entry_signal", "macd_gold_cross", None);
            add("exit_signal", "macd_dead_cross", None);
            for name in ["open_threshold", "close_threshold"] {
                params[name] = json!({"decimal":"0.5"});
            }
            for name in ["entry_direction", "exit_direction"] {
                params[name] = json!({"integer":"1"});
            }
        }
        "blend" => {}
        _ => {
            add("price", "$close", None);
            if id != "reentry" {
                add("trend", "ema", Some(60));
            }
            let trend = gt("price", "trend");
            let (entry, exit) = match id {
                "ema_trend" => {
                    add("fast", "ema", Some(5));
                    add("slow", "ema", Some(20));
                    let cross = term("fast", "CROSS_ABOVE", json!({"factor":"slow"}));
                    (
                        json!({"mode":"ALL","items":[cross,trend,{"mode":"ANY","items":[gt("price","slow"),gt("fast","trend")]}],"confirm_bars":2}),
                        term("fast", "CROSS_BELOW", json!({"factor":"slow"})),
                    )
                }
                "macd_trend" => {
                    for alias in ["macd_gold_cross", "macd_dead_cross"] {
                        add(alias, alias, None);
                    }
                    params["trailing_stop_bps"] = json!({"integer":"25"});
                    let cross = |name: &str| term(name, "GT", json!({"decimal":"0.5"}));
                    (
                        json!({"mode":"ALL","items":[trend,cross("macd_gold_cross")]}),
                        cross("macd_dead_cross"),
                    )
                }
                "reentry" => {
                    for alias in ["bbands_lower", "bbands_middle"] {
                        add(alias, alias, None);
                    }
                    params["stop_loss_bps"] = json!({"integer":"120"});
                    let cross = term("price", "CROSS_ABOVE", json!({"factor":"bbands_lower"}));
                    (
                        json!({"mode":"ALL","items":[cross],"rearm_after_close":true}),
                        term("price", "GE", json!({"factor":"bbands_middle"})),
                    )
                }
                "breakout" => {
                    for alias in ["donchian_upper", "donchian_lower"] {
                        add(alias, alias, None);
                    }
                    params["trailing_stop_bps"] = json!({"integer":"30"});
                    let above = term("price", "GT", json!({"previous":"donchian_upper"}));
                    (
                        json!({"mode":"ALL","items":[trend,above],"on_change":true}),
                        term("price", "LT", json!({"previous":"donchian_lower"})),
                    )
                }
                _ => return Err(Error::Invalid),
            };
            params["conditions"] = json!({"entry":entry,"exit":{"mode":"ANY","items":[exit]}});
        }
    }
    let integer = |n: i64| json!({"integer":n.to_string()});
    if id == "partial_profit" {
        // 复用四种既有开仓计划，仅增加深度回撤约束。对外保留原模板 ID。
        let mut pause = |trigger, bars, resume, size, entries, retry| {
            params["drawdown_pause_bps"] = integer(trigger);
            params["drawdown_pause_bars"] = integer(bars);
            params["drawdown_resume_bps"] = integer(resume);
            params["drawdown_probe_size_bps"] = integer(size);
            params["drawdown_probe_max_entries"] = integer(entries);
            params["drawdown_repause_bars"] = integer(retry);
        };
        let variant = match variant {
            "drawdown_pause" => {
                pause(2, 12, 1, 2500, 1, 12);
                "drawdown_size"
            }
            "drawdown_probe" => {
                pause(3, 6, 1, 3000, 2, 6);
                "drawdown_ladder"
            }
            "drawdown_probe_retry" => {
                pause(2, 4, 1, 3500, 2, 12);
                "drawdown_loss_risk"
            }
            "drawdown_recovery" => {
                pause(3, 4, 2, 5000, 3, 8);
                "drawdown_restore"
            }
            "drawdown_exit_recovery" => {
                pause(3, 4, 2, 5000, 3, 8);
                variant
            }
            other => other,
        };
        params["buy_offset_bps"] = integer(0);
        params["sell_offset_bps"] = integer(-1);
        params["max_holding_bars"] = integer(30);
        params["max_daily_entries"] = integer(if variant.starts_with("reentry_") {
            2
        } else {
            1
        });
        params["cooldown_bars"] = integer(2);
        let drawdown = variant.starts_with("drawdown_");
        if variant.starts_with("size_") || drawdown {
            params["max_daily_entries"] = integer(if drawdown { 2 } else { 3 });
            params["entry_start_minute"] = integer(1);
            params["entry_end_minute"] = integer(1440);
            if drawdown {
                params["drawdown_trigger_bps"] = integer(1);
                params["drawdown_size_bps"] = integer(5000);
            }
            if matches!(
                variant,
                "size_loss_ladder"
                    | "size_win_restore"
                    | "size_reentry_risk"
                    | "drawdown_loss_risk"
            ) {
                params["loss_size_after"] = integer(1);
                params["loss_size_bps"] = integer(7500);
                params["second_loss_size_after"] = integer(2);
                params["second_loss_size_bps"] = integer(4000);
            }
        }
        // 00:00 收盘只更新新日基准，避免三日窗口末端再挂一笔无下一开盘的买单。
        let daily_size_orders = |params: &mut Value, holding, confirm: u64, enter_on_fall: bool| {
            params["entry_start_minute"] = integer(1);
            params["entry_end_minute"] = integer(1440);
            params["max_daily_entries"] = integer(2);
            params["max_holding_bars"] = integer(holding);
            params["buy_offset_bps"] = integer(1);
            params["sell_offset_bps"] = integer(-2);
            params["conditions"]["exit"]["confirm_bars"] = json!(confirm);
            if enter_on_fall {
                params["conditions"]["entry"]["items"][0]["op"] = json!("LT");
                params["conditions"]["exit"]["items"][0]["op"] = json!("GT");
            }
        };
        match variant {
            "daily_loss_size_recovery"
            | "daily_drawdown_size_recovery"
            | "daily_loss_size_staged_recovery"
            | "daily_drawdown_size_staged_recovery"
            | "daily_size_retrigger"
            | "daily_size_recovery_mixed" => {
                // 持有期间允许日内权益反弹。两来源各自确认，退档只影响下一笔新开仓。
                let mixed = variant == "daily_size_recovery_mixed";
                let retrigger = variant == "daily_size_retrigger";
                let staged = variant.contains("_staged_");
                daily_size_orders(&mut params, if retrigger { 24 } else { 17 }, 30, true);
                let sources: &[&str] = if mixed {
                    &["loss", "drawdown"]
                } else if variant.starts_with("daily_loss_") {
                    &["loss"]
                } else {
                    &["drawdown"]
                };
                for &source in sources {
                    params[format!("daily_{source}_trigger_bps")] = integer(1);
                    params[format!("daily_{source}_size_bps")] =
                        integer(if staged { 7500 } else { 5000 });
                    params[format!("daily_{source}_restore_bps")] = integer(0);
                    params[format!("daily_{source}_restore_confirm_bars")] =
                        integer(if mixed && source == "drawdown" { 3 } else { 2 });
                    if staged {
                        params[format!("second_daily_{source}_trigger_bps")] =
                            integer(if market == "BINANCE_SPOT" { 2 } else { 4 });
                        params[format!("second_daily_{source}_size_bps")] = integer(4000);
                        params[format!("second_daily_{source}_restore_bps")] = integer(1);
                    }
                }
                if mixed {
                    params["loss_size_after"] = integer(1);
                    params["loss_size_bps"] = integer(7500);
                    params["drawdown_trigger_bps"] = integer(1);
                    params["drawdown_size_bps"] = integer(6000);
                }
                params[key] = json!({"decimal":"0.01"});
            }
            "daily_loss_size"
            | "daily_drawdown_size"
            | "daily_loss_size_ladder"
            | "daily_drawdown_size_ladder"
            | "daily_size_restore"
            | "daily_size_mixed" => {
                let spot = market == "BINANCE_SPOT";
                let from_high = variant.starts_with("daily_drawdown_");
                daily_size_orders(&mut params, if from_high { 10 } else { 2 }, 10, !from_high);
                if !from_high {
                    params["daily_loss_trigger_bps"] = integer(1);
                    params["daily_loss_size_bps"] = integer(5000);
                } else {
                    params["daily_drawdown_trigger_bps"] = integer(if spot { 2 } else { 3 });
                    params["daily_drawdown_size_bps"] = integer(5000);
                }
                params[key] = match variant {
                    "daily_loss_size_ladder" => {
                        params["daily_loss_size_bps"] = integer(7500);
                        params["second_daily_loss_trigger_bps"] = integer(if spot { 2 } else { 3 });
                        params["second_daily_loss_size_bps"] = integer(4000);
                        json!({"notional":"600"})
                    }
                    "daily_drawdown_size_ladder" => {
                        params["daily_drawdown_size_bps"] = integer(7500);
                        params["second_daily_drawdown_trigger_bps"] =
                            integer(if spot { 3 } else { 4 });
                        params["second_daily_drawdown_size_bps"] = integer(4000);
                        json!({"decimal":if spot {"0.02"} else {"0.01"}})
                    }
                    "daily_size_restore" => json!({"equity_bps":"4000"}),
                    "daily_size_mixed" => {
                        params["daily_drawdown_trigger_bps"] = integer(1);
                        params["daily_drawdown_size_bps"] = integer(5000);
                        params["loss_size_after"] = integer(1);
                        params["loss_size_bps"] = integer(7500);
                        params["drawdown_trigger_bps"] = integer(1);
                        params["drawdown_size_bps"] = integer(6000);
                        params["stop_loss_bps"] = integer(5);
                        params["max_position_bps"] = integer(4000);
                        json!({"risk_bps":"2"})
                    }
                    _ if from_high && spot => json!({"decimal":"0.02"}),
                    _ => json!({"decimal":"0.01"}),
                };
            }
            "daily_loss_reduce"
            | "daily_drawdown_reduce"
            | "daily_loss_reduce_ladder"
            | "daily_drawdown_reduce_ladder"
            | "daily_reduce_exit"
            | "daily_reduce_mixed"
            | "daily_loss_exit"
            | "daily_drawdown_exit"
            | "daily_risk_exit"
            | "daily_exit_recovery" => {
                params[key] = json!({"decimal":"0.01"});
                params["buy_offset_bps"] = integer(1);
                params["sell_offset_bps"] = integer(-2);
                params["conditions"]["exit"]["confirm_bars"] = json!(10);
                let spot = market == "BINANCE_SPOT";
                let loss = matches!(
                    variant,
                    "daily_loss_reduce" | "daily_loss_reduce_ladder" | "daily_reduce_exit"
                );
                let mixed = variant == "daily_reduce_mixed";
                let intraday = mixed
                    || matches!(
                        variant,
                        "daily_drawdown_reduce" | "daily_drawdown_reduce_ladder"
                    );
                if !loss && !intraday {
                    params["max_daily_entries"] = integer(2);
                }
                if loss || matches!(variant, "daily_loss_exit" | "daily_risk_exit") {
                    params["conditions"]["entry"]["items"][0]["op"] = json!("LT");
                    params["conditions"]["exit"]["items"][0]["op"] = json!("GT");
                }
                if loss {
                    params["daily_loss_reduce_bps"] = integer(1);
                    params["daily_loss_reduce_close_bps"] = integer(3000);
                    if variant == "daily_loss_reduce_ladder" {
                        params["second_daily_loss_reduce_bps"] = integer(if spot { 2 } else { 3 });
                        params["second_daily_loss_reduce_close_bps"] = integer(6000);
                    }
                }
                if matches!(
                    variant,
                    "daily_loss_exit" | "daily_risk_exit" | "daily_reduce_exit"
                ) {
                    params["max_daily_loss_bps"] =
                        integer(if loss { if spot { 2 } else { 4 } } else { 1 });
                    params["exit_on_daily_loss"] = integer(1);
                }
                if intraday {
                    if spot {
                        params[key] = json!({"decimal":"0.02"});
                    }
                    // 永续先计入入场手续费，混合模板留出止盈后跨两档的空间。
                    let (first, second) = match (spot, mixed) {
                        (true, true) => (1, 2),
                        (false, true) => (3, 4),
                        (true, false) => (2, 4),
                        (false, false) => (3, 5),
                    };
                    params["daily_drawdown_reduce_bps"] = integer(first);
                    params["daily_drawdown_reduce_close_bps"] = integer(3000);
                    if variant == "daily_drawdown_reduce_ladder" || mixed {
                        params["second_daily_drawdown_reduce_bps"] = integer(second);
                        params["second_daily_drawdown_reduce_close_bps"] = integer(6000);
                    }
                    if mixed {
                        params["partial_take_profit_bps"] = integer(8);
                        params["partial_close_bps"] = integer(if spot { 2000 } else { 1000 });
                        params["drawdown_trigger_bps"] = integer(1);
                        params["drawdown_size_bps"] = integer(8000);
                        params["drawdown_reduce_bps"] = integer(second);
                        params["drawdown_reduce_close_bps"] = integer(4000);
                        params["daily_loss_reduce_bps"] = integer(first);
                        params["daily_loss_reduce_close_bps"] = integer(3000);
                    }
                } else if !loss && variant != "daily_loss_exit" {
                    let threshold = if market == "BINANCE_USDM" && variant != "daily_risk_exit" {
                        3
                    } else {
                        1
                    };
                    params["max_daily_drawdown_bps"] = integer(threshold);
                    params["exit_on_daily_drawdown"] = integer(1);
                }
                if variant == "daily_exit_recovery" {
                    params["entry_start_minute"] = integer(1);
                    params["entry_end_minute"] = integer(1440);
                    params["drawdown_cooldown_bars"] = integer(3);
                    params["drawdown_reentry_size_bps"] = integer(6000);
                }
            }
            "drawdown_reduce"
            | "drawdown_exit"
            | "drawdown_reduce_exit"
            | "drawdown_exit_recovery"
            | "drawdown_reduce_ladder"
            | "drawdown_reduce_jump"
            | "drawdown_reduce_ladder_exit"
            | "drawdown_reduce_mixed" => {
                let spot = market == "BINANCE_SPOT";
                let ladder = match variant {
                    "drawdown_reduce_jump" => Some((1, 2)),
                    "drawdown_reduce_mixed" => Some(if spot { (2, 3) } else { (3, 5) }),
                    "drawdown_reduce_ladder" | "drawdown_reduce_ladder_exit" => {
                        Some((3, if spot { 4 } else { 6 }))
                    }
                    _ => None,
                };
                params[key] =
                    json!({"decimal": if spot && ladder.is_some() {"0.02"} else {"0.01"}});
                params["buy_offset_bps"] = integer(1);
                params["conditions"]["exit"]["confirm_bars"] = json!(10);
                params["drawdown_size_bps"] = integer(8000);
                if let Some((first, second)) = ladder {
                    params["drawdown_reduce_bps"] = integer(first);
                    params["drawdown_reduce_close_bps"] = integer(3000);
                    params["second_drawdown_reduce_bps"] = integer(second);
                    params["second_drawdown_reduce_close_bps"] = integer(6000);
                    if spot {
                        params["sell_offset_bps"] = integer(-2);
                    }
                } else if matches!(variant, "drawdown_reduce" | "drawdown_reduce_exit") {
                    params["drawdown_reduce_bps"] = integer(2);
                    params["drawdown_reduce_close_bps"] = integer(5000);
                }
                if matches!(variant, "drawdown_reduce" | "drawdown_reduce_mixed") {
                    params["partial_take_profit_bps"] = integer(8);
                    params["partial_close_bps"] = integer(2000);
                } else if variant == "drawdown_reduce_ladder_exit" {
                    params["drawdown_exit_bps"] = integer(if spot { 5 } else { 8 });
                } else if ladder.is_none() {
                    params["drawdown_exit_bps"] = integer(if variant == "drawdown_reduce_exit" {
                        5
                    } else {
                        3
                    });
                    if variant == "drawdown_exit_recovery" {
                        params["drawdown_cooldown_bars"] = integer(3);
                        params["rearm_after_drawdown"] = integer(1);
                        params["drawdown_reentry_size_bps"] = integer(6000);
                    }
                }
            }
            "drawdown_size" | "drawdown_ladder" | "drawdown_restore" => {
                params["conditions"]["entry"]["items"][0]["op"] = json!("LT");
                params["conditions"]["exit"]["items"][0]["op"] = json!("GT");
                params["stop_loss_bps"] = integer(5);
                if variant == "drawdown_size" {
                    params[key] = json!({"decimal":"0.01"});
                } else if variant == "drawdown_ladder" {
                    params[key] = json!({"notional":"600"});
                    params["drawdown_size_bps"] = integer(7500);
                    params["second_drawdown_trigger_bps"] = integer(2);
                    params["second_drawdown_size_bps"] = integer(4000);
                    params["sell_offset_bps"] = integer(-20);
                } else {
                    params[key] = json!({"equity_bps":"4000"});
                    params["drawdown_trigger_bps"] = integer(2);
                    params["drawdown_size_bps"] = integer(7500);
                    params["drawdown_restore_bps"] = integer(1);
                    params["drawdown_restore_confirm_bars"] = integer(2);
                    params["conditions"]["exit"]["confirm_bars"] = json!(10);
                    params["take_profit_bps"] = integer(25);
                }
            }
            "size_after_stop" | "size_win_restore" => {
                params["conditions"]["entry"]["items"][0]["op"] = json!("LT");
                params["conditions"]["exit"]["items"][0]["op"] = json!("GT");
                params["stop_loss_bps"] = integer(5);
                if variant == "size_after_stop" {
                    params[key] = json!({"decimal":"0.003"});
                    params["stop_size_bps"] = integer(5000);
                } else {
                    params[key] = json!({"equity_bps":"2000"});
                    params["conditions"]["exit"]["confirm_bars"] = json!(10);
                    params["take_profit_bps"] = integer(25);
                    params["staged_size_restore"] = integer(1);
                }
            }
            "size_loss_ladder" => {
                params["max_holding_bars"] = integer(1);
                params["sell_offset_bps"] = integer(-20);
            }
            "size_reentry_risk" | "drawdown_loss_risk" => {
                if drawdown {
                    params["drawdown_size_bps"] = integer(4000);
                }
                params["conditions"]["entry"]["items"][0]["op"] = json!("LT");
                params["conditions"]["exit"]["items"][0]["op"] = json!("GT");
                params[key] = json!({"risk_bps":"1"});
                params["max_position_bps"] = integer(2000);
                params["stop_loss_bps"] = integer(5);
                params["stop_size_bps"] = integer(5000);
                params["recovery_r_milli"] = integer(500);
                params["recovery_confirm_bars"] = integer(2);
                params["max_consecutive_losses"] = integer(2);
                params["loss_cooldown_bars"] = integer(6);
                params["second_loss_size_bps"] = integer(2000);
            }
            "reentry_cooldown" => {
                params["stop_loss_bps"] = integer(6);
                params["take_profit_bps"] = integer(9);
                params["stop_cooldown_bars"] = integer(10);
                params["take_profit_cooldown_bars"] = integer(3);
            }
            "reentry_confirm" => {
                params["conditions"]["entry"]["confirm_bars"] = json!(2);
                params["max_holding_bars"] = integer(1);
                params["rearm_after_time"] = integer(1);
                params["fresh_reentry_confirm"] = integer(1);
            }
            "reentry_recovery" => {
                params["conditions"]["entry"]["items"][0]["op"] = json!("LT");
                params["conditions"]["exit"]["items"][0]["op"] = json!("GT");
                params["stop_loss_bps"] = integer(5);
                params["recovery_r_milli"] = integer(500);
                params["recovery_confirm_bars"] = integer(2);
            }
            "reentry_pullback" => {
                params["stop_loss_bps"] = integer(6);
                params["take_profit_bps"] = integer(14);
                params["pullback_bps"] = integer(4);
                params["fresh_reentry_confirm"] = integer(1);
            }
            "risk_progress" | "risk_progress_staged" => {
                params["stop_loss_bps"] = integer(6);
                params["progress_check_bars"] = integer(2);
                if variant == "risk_progress" {
                    params["progress_min_r_milli"] = integer(3000);
                } else {
                    params["progress_min_r_milli"] = integer(1000);
                    params["second_progress_check_bars"] = integer(4);
                    params["second_progress_min_r_milli"] = integer(3000);
                }
            }
            "risk_stagnation" => {
                params["stop_loss_bps"] = integer(6);
                params["stagnation_trigger_r_milli"] = integer(2000);
                params["stagnation_bars"] = integer(2);
            }
            "risk_profit_lock" => {
                params["conditions"]["entry"]["confirm_bars"] = json!(3);
                params["stop_loss_bps"] = integer(3);
                params["profit_lock_trigger_r_milli"] = integer(2000);
                params["profit_lock_r_milli"] = integer(500);
            }
            "risk_trailing" | "risk_giveback" => {
                params["stop_loss_bps"] = integer(6);
                params["trailing_trigger_r_milli"] = integer(2000);
                if variant == "risk_trailing" {
                    params["trailing_stop_r_milli"] = integer(1000);
                } else {
                    params["trailing_giveback_bps"] = integer(4000);
                }
            }
            "risk_step_lock" | "risk_partial_timeout" => {
                params["stop_loss_bps"] = integer(6);
                params["partial_take_profit_r_milli"] = integer(2000);
                params["partial_close_bps"] = integer(3500);
                params["second_partial_take_profit_r_milli"] = integer(3000);
                params["second_partial_close_bps"] = integer(3500);
                if variant == "risk_step_lock" {
                    params["breakeven_trigger_r_milli"] = integer(1000);
                    params["profit_lock_after_partial"] = integer(1);
                    params["profit_lock_r_milli"] = integer(500);
                    params["second_profit_lock_after_partial"] = integer(2);
                    params["second_profit_lock_r_milli"] = integer(1500);
                } else {
                    params["partial_timeout_bars"] = integer(5);
                    params["second_partial_timeout_bars"] = integer(1);
                }
            }
            "fixed_risk_reward" => {
                params["stop_loss_bps"] = integer(5);
                params["take_profit_r_milli"] = integer(3000);
            }
            "atr_risk_reward" => {
                add("atr", "atr", Some(14));
                params["stop_atr_milli"] = integer(1000);
                params["take_profit_r_milli"] = integer(1500);
            }
            "risk_ladder" | "risk_staged" => {
                params["stop_loss_bps"] = integer(6);
                params["partial_take_profit_r_milli"] = integer(1000);
                params["partial_close_bps"] = integer(3500);
                params["second_partial_take_profit_r_milli"] = integer(2000);
                params["second_partial_close_bps"] = integer(3500);
                if variant == "risk_staged" {
                    params["breakeven_trigger_r_milli"] = integer(1000);
                    params["trailing_trigger_r_milli"] = integer(2000);
                    params["trailing_stop_bps"] = integer(5);
                    params["take_profit_r_milli"] = integer(4000);
                } else {
                    params["breakeven_after_partial"] = integer(1);
                    params["take_profit_r_milli"] = integer(2750);
                }
            }
            _ => {
                let staged = matches!(variant, "partial_ladder" | "partial_staged");
                params["partial_take_profit_bps"] = integer(5);
                params["partial_close_bps"] = integer(if staged { 3500 } else { 5000 });
                if staged {
                    params["second_partial_take_profit_bps"] = integer(12);
                    params["second_partial_close_bps"] = integer(3500);
                }
                params["breakeven_after_partial"] = integer(1);
                params["stop_loss_bps"] = integer(100);
                if matches!(variant, "partial_profit" | "partial_ladder") {
                    params["take_profit_bps"] = integer(15);
                } else {
                    params["trailing_stop_bps"] = integer(5);
                    params["trailing_after_partial"] = integer(if staged { 2 } else { 1 });
                }
            }
        }
    } else if matches!(variant, "ema_daily" | "macd_session") {
        params["max_daily_entries"] = integer(1);
        params["max_holding_bars"] = integer(30);
        if variant == "ema_daily" {
            params["max_daily_loss_bps"] = integer(300);
            params["max_daily_drawdown_bps"] = integer(500);
        } else {
            params["entry_start_minute"] = integer(1320);
            params["entry_end_minute"] = integer(120);
            params["max_consecutive_losses"] = integer(2);
            params["loss_cooldown_bars"] = integer(120);
        }
    } else if variant != id {
        params
            .as_object_mut()
            .ok_or(Error::Corrupt)?
            .remove("stop_loss_bps");
        if variant == "macd_protected" {
            params[key] = json!({"equity_bps":"2000"});
            params["stop_loss_bps"] = integer(120);
            params["breakeven_trigger_bps"] = integer(15);
            params["breakeven_offset_bps"] = integer(3);
            params["trailing_trigger_bps"] = integer(40);
        } else {
            add("atr", "atr", Some(14));
            params["stop_atr_milli"] = integer(3000);
            if variant == "reentry_atr" {
                params[key] = json!({"decimal":"0.003"});
            } else {
                params[key] = json!({"risk_bps":"10"});
                params["max_position_bps"] = integer(2000);
            }
            if variant == "breakout_risk" {
                params
                    .as_object_mut()
                    .ok_or(Error::Corrupt)?
                    .remove("trailing_stop_bps");
                params["trailing_atr_milli"] = integer(2000);
                params["trailing_trigger_bps"] = integer(15);
            }
        }
    }
    Ok(
        json!({"template_id":variant,"title":title,"target":target,"strategy_parameters":params,
        "factors":factors,"requires_saved_blend":id=="blend"}),
    )
}

pub(crate) fn reference_source(asset: &str) -> Result<&'static str> {
    use crate::factor_build::{PRICE_ASSETS, VOLUME_ASSETS, bbands, donchian, macd};
    match asset {
        "ema" => Ok(PRICE_ASSETS[0].1),
        "roc" => Ok(PRICE_ASSETS[1].1),
        "atr" => Ok(VOLUME_ASSETS[0].1),
        _ => macd::MEMBERS
            .into_iter()
            .chain(bbands::MEMBERS)
            .chain(donchian::MEMBERS)
            .find(|(file, _)| file.strip_suffix(".json") == Some(asset))
            .map(|(_, source)| source)
            .ok_or(Error::Corrupt),
    }
}

fn parameters(hint: &Value) -> Value {
    hint["period"]
        .as_u64()
        .map_or_else(|| json!({}), |n| json!({"period":n}))
}

/// 发布名称可以由作者选择。使用已核准的原件按模板周期复建计算图，核对精度和滚动内核。
pub(super) fn verify_hint(
    hint: &Value,
    name: &str,
    actual: &FactorExpr,
    effective: &str,
) -> Result<()> {
    let asset = text(&hint["asset"])?;
    if asset == "$close" {
        return minute::validate_close(actual, effective);
    }
    if name != asset {
        return Err(Error::Conflict);
    }
    let expected = crate::admission::bind_frozen_asset(
        &json!({"name":asset,"source":reference_source(asset)?,"parameters":parameters(hint)}),
    )?;
    let expr = expected.expr();
    if expr.canonical() != actual.canonical()
        || expr.instructions() != actual.instructions()
        || expr.minimum_observations() != actual.minimum_observations()
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// 从模板填入参数。调用方绑定本人原始命令，不能用模板名称查找最新发布。
pub(crate) fn plan(body: &Value) -> Result<(Value, Value)> {
    text(&body["template_id"])?;
    let catalog = catalog(body)?;
    let item = &catalog["items"][0];
    let mut target = item["target"].clone();
    target["market"] = json!(if target["market"] == "BINANCE_SPOT" {
        "SPOT"
    } else {
        "USDM"
    });
    let mut factors = body["factors"].clone();
    for (alias, hint) in item["factors"].as_object().ok_or(Error::Corrupt)? {
        let source = factors.get_mut(alias).ok_or(Error::Invalid)?;
        exact_fields(
            source,
            &[
                "factor_confirmation_command_id",
                "factor_publication_command_id",
            ],
        )?;
        source["parameters"] = parameters(hint);
    }
    let plan = json!({"target":target,"strategy_parameters":item["strategy_parameters"],"factors":factors,"blend":body["blend"]});
    validate_strategy_plan(&plan)?;
    Ok((plan, item["factors"].clone()))
}

pub(crate) fn catalog(body: &Value) -> Result<Value> {
    let market = text(&body["market"])?;
    let instrument = text(&body["instrument_id"])?;
    let mut items = Vec::new();
    for (id, title) in CATALOG {
        if body["template_id"].is_null() || body["template_id"] == id {
            items.push(describe(market, instrument, id, title)?);
        }
    }
    if items.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(json!({"items":items}))
}

#[cfg(test)]
pub(crate) fn sample(spot: bool, id: &str) -> (Value, BTreeMap<String, StrategyParameter>) {
    let (market, instrument) = if spot {
        ("BINANCE_SPOT", "BTCUSDT.BINANCE")
    } else {
        ("BINANCE_USDM", crate::integration::USDM_INSTRUMENT)
    };
    let mut item = catalog(&json!({"market":market,"instrument_id":instrument,"template_id":id}))
        .unwrap()["items"][0]
        .take();
    item["target"]["market"] = json!(if spot { "SPOT" } else { "USDM" });
    // 仅回测夹具延长冷却，以便逐笔核对两轮入场和退出。
    if item["strategy_parameters"]
        .get("max_daily_entries")
        .is_none()
    {
        item["strategy_parameters"]["cooldown_bars"] = json!({"integer":"2160"});
    }
    let rules = strategy_requirements(&item["target"]).unwrap();
    let params =
        super::product::parse_trade_parameters(&item, &rules, text(&rules["entry_point"]).unwrap())
            .unwrap();
    (item["factors"].take(), params)
}

#[cfg(test)]
#[test]
fn template_compares_bound_instructions_and_period_not_just_name() {
    use crate::factor_build::preview_parameters;
    use crate::factor_confirmation::PublishedFactor;
    for item in catalog(
        &json!({"market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE","template_id":null}),
    )
    .unwrap()["items"]
        .as_array()
        .unwrap()
    {
        for hint in item["factors"].as_object().unwrap().values() {
            let asset = hint["asset"].as_str().unwrap();
            if asset == "$close" {
                continue;
            }
            let publication =
                PublishedFactor::test_publication(asset, reference_source(asset).unwrap());
            let preview =
                preview_parameters(&publication, &parse_parameters(&parameters(hint)).unwrap())
                    .unwrap();
            verify_hint(hint, asset, &preview.expression, &preview.effective.payload).unwrap();
            assert!(
                verify_hint(hint, asset, &FactorExpr::compile("$close").unwrap(), "{}").is_err()
            );
        }
    }
    let hint = json!({"asset":"ema","period":5});
    for (asset, period) in [("roc", 5), ("ema", 6)] {
        let publication =
            PublishedFactor::test_publication(asset, reference_source(asset).unwrap());
        let preview = preview_parameters(
            &publication,
            &parse_parameters(&json!({"period":period})).unwrap(),
        )
        .unwrap();
        assert!(
            verify_hint(
                &hint,
                "ema",
                &preview.expression,
                &preview.effective.payload
            )
            .is_err()
        );
    }
}

#[cfg(test)]
#[test]
fn catalog_materializes_only_explicit_complete_bindings_for_each_market() {
    for (market, instrument) in [
        ("BINANCE_SPOT", "BTCUSDT.BINANCE"),
        ("BINANCE_USDM", crate::integration::USDM_INSTRUMENT),
    ] {
        let query = json!({"market":market,"instrument_id":instrument});
        let list = catalog(&query).unwrap();
        let items = list["items"].as_array().unwrap();
        assert_eq!(items.len(), CATALOG.len());
        for item in items {
            let mut body = query.clone();
            body["template_id"] = item["template_id"].clone();
            body["factors"] = json!({});
            body["blend"] = Value::Null;
            assert!(plan(&body).is_err());
            if item["requires_saved_blend"] == true {
                body["blend"] =
                    json!({"blend_id":"private.blend.trend","revision_fingerprint":"b".repeat(64)});
            }
            for key in item["factors"].as_object().unwrap().keys() {
                body["factors"][key] = json!({"factor_confirmation_command_id":"58396456-f91c-4f27-93a8-fe19a36c659a","factor_publication_command_id":"27571d59-290f-41c1-ad0f-f9944b553e21"});
            }
            let (record, _) = plan(&body).unwrap();
            assert_eq!(
                record["target"]["entry_point"],
                item["target"]["entry_point"]
            );
            if item["template_id"] == "average" {
                assert_eq!(record["factors"]["fast"]["parameters"]["period"], 5);
            }
            body["factors"]["unrelated"] = json!({});
            assert!(plan(&body).is_err());
        }
        let mut bad = query;
        bad["template_id"] = json!("unavailable");
        assert!(catalog(&bad).is_err());
    }
}
