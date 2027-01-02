// Binance 现货 2026-12-03 至 05 的官方分钟柱，使用受控的零手续费和整单限价模型。
#[test]
fn official_three_day_threshold_spot() {
    check_positive_signals_spot(
        crate::worker::minute::calculation::official_history::bind_threshold,
    );
}

#[test]
fn official_three_day_price_signals_spot() {
    check_positive_signals_spot(
        crate::worker::minute::calculation::official_history::bind_price_signals,
    );
}

#[test]
fn official_three_day_volume_signals_spot() {
    check_positive_signals_spot(
        crate::worker::minute::calculation::official_history::bind_volume_signals,
    );
}

#[test]
fn official_three_day_bar_signals_spot() {
    check_positive_signals_spot(
        crate::worker::minute::calculation::official_history::bind_bar_signals,
    );
}

#[test]
fn official_three_day_reverse_spot() {
    check_signal_orders_spot(
        crate::worker::minute::calculation::official_history::bind_reverse,
        57,
        Some((62, "SELL")),
    );
}

#[test]
fn official_three_day_bands_spot() {
    check_signal_orders_spot(
        crate::worker::minute::calculation::official_history::bind_bands,
        50,
        Some((51, "SELL")),
    );
}

#[test]
fn official_three_day_cross_spot() {
    check_signal_orders_spot(
        crate::worker::minute::calculation::official_history::bind_cross,
        20,
        Some((50, "SELL")),
    );
}

#[test]
fn official_three_day_macd_spot() {
    check_signal_orders_spot(
        crate::worker::minute::calculation::official_history::bind_macd,
        35,
        None,
    );
}

#[test]
fn official_three_day_insufficient_spot() {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    official_history::bind_timed_insufficient(&mut request);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_weighted_orders(events, true, &[], None);
    })
    .unwrap();
    assert_eq!(
        result["economic_result"]["final_account"]["cash"],
        "120.00000000"
    );
    crate::publication::check_signal_page(&result, &submitted, false, 3);
}

#[test]
fn official_three_day_partial_terminal_spot() {
    check_managed_spot("partial_take_profit_bps");
}
#[test]
fn official_three_day_window_cancel_spot() {
    check_managed_spot("entry_end_minute");
}
#[test]
fn official_three_day_timeout_spot() {
    check_managed_spot("max_pending_bars");
}
#[test]
fn official_three_day_cancel_entry_spot() {
    check_managed_spot("cancel_on_reverse");
}
#[test]
fn official_three_day_holding_spot() {
    check_managed_spot("max_holding_bars");
}
#[test]
fn official_three_day_stop_spot() {
    check_managed_spot("stop_loss_bps");
}
#[test]
fn official_three_day_profit_spot() {
    check_managed_spot("take_profit_bps");
}

fn check_managed_spot(condition: &str) {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    official_history::bind_managed(&mut request, condition);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_managed(events, true, condition)
    })
    .unwrap();
    crate::publication::check_signal_page(&result, &submitted, false, 3);
    let account = &result["economic_result"]["final_account"];
    assert_eq!(account["reserved"], "0.00000000");
    assert_eq!(
        account["cash"],
        if condition == "partial_take_profit_bps" {
            "2371.25000000"
        } else if matches!(condition, "max_holding_bars" | "stop_loss_bps") {
            "2497.55000000"
        } else {
            "2500.25000000"
        }
    );
}

#[test]
fn official_three_day_timed_expiry_spot() {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    official_history::bind_timed_relative(&mut request);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_weighted_orders(events, true, &[], Some((1, "BUY")));
    })
    .unwrap();
    assert_eq!(
        result["economic_result"]["final_account"]["reserved"],
        "0.00000000"
    );
    crate::publication::check_signal_page(&result, &submitted, false, 3);
}

#[test]
fn official_three_day_rule_block_spot() {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    use onlyalpha_broker::digest;
    let (mut request, mut dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    // 受控模拟的 175 USDT 单笔上限，前 61 次开仓条件成立但价格超限，直到第 322 根才可下单。
    request["model"]["source_rules"]["maximum_notional"] = json!("175");
    dataset["source_rules"] = request["model"]["source_rules"].clone();
    request["source"] = onlyalpha_runtime::trading::backtest::Source::new(
        &digest(&dataset["selection"]),
        dataset["bars_fingerprint"].as_str().unwrap(),
        &digest(&dataset),
        request["bar_revision"].as_str().unwrap(),
        0,
        4320,
    )
    .unwrap()
    .record();
    official_history::bind_relative(&mut request);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_weighted_orders(
            events,
            true,
            &[(322, 323, "BUY", "58288.22")],
            None,
        );
    })
    .unwrap();
    crate::publication::check_signal_page(&result, &submitted, false, 3);
}

#[test]
fn official_three_day_band_return_spot() {
    check_condition_spot("band_return")
}
#[test]
fn official_three_day_channel_spot() {
    check_condition_spot("channel")
}
#[test]
fn official_three_day_daily_loss_spot() {
    check_condition_spot("max_daily_loss_bps")
}
#[test]
fn official_three_day_daily_drawdown_spot() {
    check_condition_spot("max_daily_drawdown_bps")
}
#[test]
fn official_three_day_cooldown_spot() {
    check_condition_spot("cooldown")
}
#[test]
fn official_three_day_cross_trail_spot() {
    check_condition_spot("cross_trail")
}
#[test]
fn official_three_day_ema_risk_spot() {
    check_compound_spot("ema_risk")
}
#[test]
fn official_three_day_macd_protected_spot() {
    check_compound_spot("macd_protected")
}
#[test]
fn official_three_day_reentry_atr_spot() {
    check_compound_spot("reentry_atr")
}
#[test]
fn official_three_day_breakout_risk_spot() {
    check_compound_spot("breakout_risk")
}
#[test]
fn official_three_day_ema_trend_spot() {
    check_compound_spot("ema_trend")
}
#[test]
fn official_three_day_macd_trend_spot() {
    check_compound_spot("macd_trend")
}
#[test]
fn official_three_day_reentry_spot() {
    check_compound_spot("reentry")
}
#[test]
fn official_three_day_breakout_spot() {
    check_compound_spot("breakout")
}
#[test]
fn official_three_day_ema_daily_spot() {
    check_compound_spot("ema_daily")
}
#[test]
fn official_three_day_macd_session_spot() {
    check_compound_spot("macd_session")
}
#[test]
fn official_three_day_fixed_risk_reward_spot() {
    check_compound_spot("fixed_risk_reward")
}
#[test]
fn official_three_day_atr_risk_reward_spot() {
    check_compound_spot("atr_risk_reward")
}
#[test]
fn official_three_day_risk_ladder_spot() {
    check_compound_spot("risk_ladder")
}
#[test]
fn official_three_day_risk_staged_spot() {
    check_compound_spot("risk_staged")
}
#[test]
fn official_three_day_risk_profit_lock_spot() {
    check_compound_spot("risk_profit_lock")
}
#[test]
fn official_three_day_risk_trailing_spot() {
    check_compound_spot("risk_trailing")
}
#[test]
fn official_three_day_risk_step_lock_spot() {
    check_compound_spot("risk_step_lock")
}
#[test]
fn official_three_day_risk_giveback_spot() {
    check_compound_spot("risk_giveback")
}
#[test]
fn official_three_day_risk_progress_spot() {
    check_compound_spot("risk_progress")
}
#[test]
fn official_three_day_risk_progress_staged_spot() {
    check_compound_spot("risk_progress_staged")
}
#[test]
fn official_three_day_risk_stagnation_spot() {
    check_compound_spot("risk_stagnation")
}
#[test]
fn official_three_day_risk_partial_timeout_spot() {
    check_compound_spot("risk_partial_timeout")
}
#[test]
fn official_three_day_reentry_cooldown_spot() {
    check_compound_spot("reentry_cooldown")
}
#[test]
fn official_three_day_reentry_confirm_spot() {
    check_compound_spot("reentry_confirm")
}
#[test]
fn official_three_day_reentry_recovery_spot() {
    check_compound_spot("reentry_recovery")
}
#[test]
fn official_three_day_reentry_pullback_spot() {
    check_compound_spot("reentry_pullback")
}
#[test]
fn official_three_day_size_after_stop_spot() {
    check_compound_spot("size_after_stop")
}
#[test]
fn official_three_day_size_loss_ladder_spot() {
    check_compound_spot("size_loss_ladder")
}
#[test]
fn official_three_day_size_win_restore_spot() {
    check_compound_spot("size_win_restore")
}
#[test]
fn official_three_day_size_reentry_risk_spot() {
    check_compound_spot("size_reentry_risk")
}
#[test]
fn official_three_day_drawdown_size_spot() {
    check_compound_spot("drawdown_size")
}
#[test]
fn official_three_day_drawdown_ladder_spot() {
    check_compound_spot("drawdown_ladder")
}
#[test]
fn official_three_day_drawdown_restore_spot() {
    check_compound_spot("drawdown_restore")
}
#[test]
fn official_three_day_drawdown_loss_risk_spot() {
    check_compound_spot("drawdown_loss_risk")
}
#[test]
fn official_three_day_drawdown_pause_spot() {
    check_compound_spot("drawdown_pause")
}
#[test]
fn official_three_day_drawdown_probe_spot() {
    check_compound_spot("drawdown_probe")
}
#[test]
fn official_three_day_drawdown_probe_retry_spot() {
    check_compound_spot("drawdown_probe_retry")
}
#[test]
fn official_three_day_drawdown_recovery_spot() {
    check_compound_spot("drawdown_recovery")
}
#[test]
fn official_three_day_drawdown_reduce_spot() {
    check_compound_spot("drawdown_reduce")
}
#[test]
fn official_three_day_drawdown_exit_spot() {
    check_compound_spot("drawdown_exit")
}
#[test]
fn official_three_day_drawdown_reduce_exit_spot() {
    check_compound_spot("drawdown_reduce_exit")
}
#[test]
fn official_three_day_drawdown_reduce_ladder_spot() {
    check_compound_spot("drawdown_reduce_ladder")
}
#[test]
fn official_three_day_drawdown_reduce_jump_spot() {
    check_compound_spot("drawdown_reduce_jump")
}
#[test]
fn official_three_day_drawdown_reduce_ladder_exit_spot() {
    check_compound_spot("drawdown_reduce_ladder_exit")
}
#[test]
fn official_three_day_drawdown_reduce_mixed_spot() {
    check_compound_spot("drawdown_reduce_mixed")
}
#[test]
fn official_three_day_daily_loss_exit_spot() {
    check_compound_spot("daily_loss_exit")
}
#[test]
fn official_three_day_daily_loss_size_spot() {
    check_compound_spot("daily_loss_size")
}
#[test]
fn official_three_day_daily_loss_size_recovery_spot() {
    check_compound_spot("daily_loss_size_recovery")
}
#[test]
fn official_three_day_daily_drawdown_size_recovery_spot() {
    check_compound_spot("daily_drawdown_size_recovery")
}
#[test]
fn official_three_day_daily_loss_size_staged_recovery_spot() {
    check_compound_spot("daily_loss_size_staged_recovery")
}
#[test]
fn official_three_day_daily_drawdown_size_staged_recovery_spot() {
    check_compound_spot("daily_drawdown_size_staged_recovery")
}
#[test]
fn official_three_day_daily_size_retrigger_spot() {
    check_compound_spot("daily_size_retrigger")
}
#[test]
fn official_three_day_daily_size_recovery_mixed_spot() {
    check_compound_spot("daily_size_recovery_mixed")
}
#[test]
fn official_three_day_daily_drawdown_size_spot() {
    check_compound_spot("daily_drawdown_size")
}
#[test]
fn official_three_day_daily_loss_size_ladder_spot() {
    check_compound_spot("daily_loss_size_ladder")
}
#[test]
fn official_three_day_daily_drawdown_size_ladder_spot() {
    check_compound_spot("daily_drawdown_size_ladder")
}
#[test]
fn official_three_day_daily_size_restore_spot() {
    check_compound_spot("daily_size_restore")
}
#[test]
fn official_three_day_daily_size_mixed_spot() {
    check_compound_spot("daily_size_mixed")
}
#[test]
fn official_three_day_daily_loss_reduce_spot() {
    check_compound_spot("daily_loss_reduce")
}
#[test]
fn official_three_day_daily_drawdown_reduce_spot() {
    check_compound_spot("daily_drawdown_reduce")
}
#[test]
fn official_three_day_daily_loss_reduce_ladder_spot() {
    check_compound_spot("daily_loss_reduce_ladder")
}
#[test]
fn official_three_day_daily_drawdown_reduce_ladder_spot() {
    check_compound_spot("daily_drawdown_reduce_ladder")
}
#[test]
fn official_three_day_daily_reduce_exit_spot() {
    check_compound_spot("daily_reduce_exit")
}
#[test]
fn official_three_day_daily_reduce_mixed_spot() {
    check_compound_spot("daily_reduce_mixed")
}
#[test]
fn official_three_day_daily_drawdown_exit_spot() {
    check_compound_spot("daily_drawdown_exit")
}
#[test]
fn official_three_day_daily_risk_exit_spot() {
    check_compound_spot("daily_risk_exit")
}
#[test]
fn official_three_day_daily_exit_recovery_spot() {
    check_compound_spot("daily_exit_recovery")
}
#[test]
fn official_three_day_drawdown_exit_recovery_spot() {
    check_compound_spot("drawdown_exit_recovery")
}
#[test]
fn official_three_day_partial_profit_spot() {
    check_compound_spot("partial_profit")
}
#[test]
fn official_three_day_partial_trailing_spot() {
    check_compound_spot("partial_trailing")
}
#[test]
fn official_three_day_partial_cancel_spot() {
    check_compound_spot("partial_cancel")
}
#[test]
fn official_three_day_partial_ladder_spot() {
    check_compound_spot("partial_ladder")
}
#[test]
fn official_three_day_partial_staged_spot() {
    check_compound_spot("partial_staged")
}
#[test]
fn official_three_day_partial_jump_spot() {
    check_compound_spot("partial_jump")
}
#[test]
fn official_three_day_partial_second_cancel_spot() {
    check_compound_spot("partial_second_cancel")
}
fn check_compound_spot(example: &str) {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    official_history::bind_compound(&mut request, example);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    let check = official_history::compound_check(example, true);
    calculation::validate_verified(metadata, &result, replay, check)
        .unwrap();
    crate::publication::check_signal_page(&result, &submitted, false, 3);
    if matches!(example, "daily_loss_size" | "daily_loss_size_staged_recovery") {
        check_daily_size_replay(&submitted, &result, example == "daily_loss_size_staged_recovery");
    }
}

fn check_daily_size_replay(submitted: &Value, result: &Value, recovered: bool) {
    use crate::worker::minute::{calculation,retained};
    use onlyalpha_domain::execution_history::{decode_page_body,encode_page_body};
    // 分别伪造未缩量、恢复后仍按首档下单。重算页摘要后仍须拒绝与复演不符的记录。
    let page=&result["causal_evidence"]["observations"][0];
    let original=onlyalpha_json::parse_record(&decode_page_body(&page["body"],1<<20).unwrap(),1<<20).unwrap();
    let mut buys = original.as_array().unwrap().iter().enumerate().filter(|(_,row)|row["intent"]["side"]=="BUY");
    let (_,first)=buys.next().unwrap();
    let (index,second)=buys.next().unwrap();
    assert_eq!(first["intent"]["quantity"] == second["intent"]["quantity"], recovered);
    for (scope,field,code) in [
        ("account","total_equity","MINUTE_RETAINED_ACCOUNT"),
        ("decision","target_quantity","MINUTE_RETAINED_DECISION"),
        ("intent","quantity","MINUTE_RETAINED_INTENT"),
    ] {
        let mut altered=result.clone();
        let mut rows=original.clone();
        let wrong = if recovered && scope != "account" { json!("0.0075") } else { first[scope][field].clone() };
        assert_ne!(rows[index][scope][field], wrong);
        rows[index][scope][field] = wrong;
        let raw=onlyalpha_json::compact_text(&rows);
        let page=&mut altered["causal_evidence"]["observations"][0];
        page["sha256"]=json!(sha256_hex(raw.as_bytes()));
        page["body"]=encode_page_body(raw.as_bytes());
        let (metadata,replay)=retained(submitted).unwrap();
        assert_eq!(calculation::validate_verified(metadata,&altered,replay,|_|()).unwrap_err(),code);
    }
}

fn check_condition_spot(example: &str) {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    official_history::bind_condition(&mut request, example);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_condition(events, true, example)
    })
    .unwrap();
    if matches!(example, "max_daily_loss_bps" | "max_daily_drawdown_bps") {
        crate::publication::check_signal_page(&result, &submitted, false, 3);
        return;
    }
    let account = &result["economic_result"]["final_account"];
    // 2500.25 + (59000 - 59900) × 0.003，现货受控费率为零。
    assert_eq!(
        account["cash"],
        if example == "cooldown" {
            "2317.85000000"
        } else {
            "2497.55000000"
        }
    );
    assert_eq!(account["reserved"], "0.00000000");
    crate::publication::check_signal_page(&result, &submitted, false, 3);
}

#[test]
fn official_three_day_dual_spot() {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    official_history::bind_dual(&mut request);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_dual(events, true)
    })
    .unwrap();
    let account = &result["economic_result"]["final_account"];
    assert_eq!(account["cash"], "2319.75500000");
    assert_eq!(account["reserved"], "0.00000000");
    assert_eq!(account["asset_balances"]["BTC"]["available"], "0.00300000");
    crate::publication::check_signal_page(&result, &submitted, false, 3);
}

#[test]
fn official_three_day_relative_spot() {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    official_history::bind_relative(&mut request);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        // 三次信号的收盘价依次为 59114.99、59555.66、59008.82。买价向下，卖价向上取到分。
        official_history::check_weighted_orders(
            events,
            true,
            &[
                (6, 7, "BUY", "59233.21"),
                (102, 103, "SELL", "59436.55"),
                (276, 277, "BUY", "59126.83"),
            ],
            None,
        );
    })
    .unwrap();
    let account = &result["economic_result"]["final_account"];
    assert_eq!(account["cash"], "2323.47953000");
    assert_eq!(account["reserved"], "0.00000000");
    assert_eq!(account["asset_balances"]["BTC"]["available"], "0.00300000");
    crate::publication::check_signal_page(&result, &submitted, false, 3);
}

fn check_positive_signals_spot(bind: fn(&mut Value)) {
    check_signal_orders_spot(bind, 6, None);
}

fn check_signal_orders_spot(bind: fn(&mut Value), buy: i64, last: Option<(i64, &str)>) {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    bind(&mut request);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_weighted_orders(
            events,
            true,
            &[(buy, buy + 1, "BUY", "59900.00")],
            last,
        );
    })
    .unwrap();
    let account = &result["economic_result"]["final_account"];
    // 2500.25 - 59900 × 0.003，期末无挂单。
    assert_eq!(account["cash"], "2320.55000000");
    assert_eq!(account["reserved"], "0.00000000");
    assert_eq!(account["asset_balances"]["BTC"]["available"], "0.00300000");
    crate::publication::check_signal_page(&result, &submitted, false, 3);
}

#[test]
fn official_three_day_weighted_spot() {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };

    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    official_history::bind_weighted(&mut request);
    // 查询出来的四项字段须与三日真实回放独立构造的冻结定义一致。
    let (_, binding) = callback_query(&json!({
        "entry_point":SPOT_BLEND_ENTRY,"market":"SPOT","instrument_id":"BTCUSDT.BINANCE"
    }))
    .unwrap();
    let definition = &request["definition"];
    assert_eq!(
        binding.unwrap(),
        json!({
            "universe_sha256":definition["universe_sha256"],
            "bar_semantic_sha256":definition["bar_semantic_sha256"],
            "calendar_version":definition["calendar_version"],
            "visibility_policy_sha256":definition["visibility_policy_sha256"]
        })
    );
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_weighted_events(events, true);
    })
    .unwrap();

    // 2500.25 + (59600 - 59900) × 0.003 - 59900 × 0.003，最后一笔卖单到期释放 BTC。
    let account = &result["economic_result"]["final_account"];
    assert_eq!(account["cash"], "2319.65000000");
    assert_eq!(account["reserved"], "0.00000000");
    assert_eq!(account["asset_balances"]["BTC"]["available"], "0.00300000");
    let (rows, _, stats) = crate::publication::check_signal_page(&result, &submitted, false, 3);
    assert_eq!(stats["trade_count"], "3");
    assert_eq!(stats["final_equity"], "2448.88613000");
    assert_eq!(
        rows[19]["factors"],
        json!({"close":"59088.296","fast":"59125.04","slow":"59070.501"})
    );

    // 仍是总绝对权重 1 的合法组合，但已换绑，不能用原冻结模型复核。
    let params = &mut request["definition"]["params"];
    params["weight_q18_close"]["integer"] = json!(200_000_000_000_000_000_i64);
    params["weight_q18_fast"]["integer"] = json!(300_000_000_000_000_000_i64);
    assert_eq!(
        calculation::validate_result(&request, &result).unwrap_err(),
        "MINUTE_MODEL"
    );
}
