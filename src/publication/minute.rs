//! 冷读只复核留存的事实、账户和独立基准。原件身份来自获胜 Run 的冻结绑定。
use super::*;
use crate::worker::minute::{
    binding_with_references as execution_binding, calculation, retained_with_references,
};
use bigdecimal::{BigDecimal, RoundingMode};

fn amount(raw: &Value) -> Result<BigDecimal> {
    let s = text(raw)?;
    ensure(s.len() <= 128 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'-' | b'.')))?;
    let n = s.parse::<BigDecimal>().map_err(|_| Error::Integrity)?;
    ensure(n.with_scale_round(8, RoundingMode::HalfEven) == n)?;
    Ok(n)
}
fn fixed(value: BigDecimal) -> String {
    value.with_scale(8).to_plain_string()
}

fn statistics(result: &Value, facts: &Value, benchmark: &Value, binding: &Value) -> Result<Value> {
    let rows = usize::try_from(
        binding["result_plan"]["members"][1]["rows"]
            .as_u64()
            .ok_or(Error::Integrity)?,
    )
    .map_err(|_| Error::Integrity)?;
    let mut stats = spot::statistics(result, rows)?;
    let mut cycles = 0_u64;
    for allocation in array(&result["final_allocations"])? {
        // 与 Execution 的已核验净仓簿相同，尚未平仓的末轮不计入闭仓周期。
        let book = &allocation["snapshot"];
        let closed = book["cycle"]
            .as_u64()
            .and_then(|n| n.checked_sub(u64::from(book["status"] == "OPEN")))
            .ok_or(Error::Integrity)?;
        cycles = cycles.checked_add(closed).ok_or(Error::Integrity)?;
    }
    stats["closed_cycles"] = json!(cycles.to_string());
    stats["profile"] = binding["profile"].clone();
    stats["market"] = binding["market"].clone();
    let perpetual = binding["market"] == "BINANCE_USDM";
    if perpetual {
        let flows = facts["funding"]
            .as_object()
            .filter(|v| rows % 480 == 0 && v.len() == rows / 480)
            .ok_or(Error::Integrity)?;
        let mut net = BigDecimal::from(0);
        for (id, flow) in flows {
            ensure(flow["cashflow"]["source_fact"] == id.as_str())?;
            net += amount(&flow["cashflow"]["amount"])?;
        }
        let mut peak = None;
        for row in array(&result["account_equity_timeline"])? {
            let n = amount(&row["snapshot"]["occupied_margin"])?;
            peak = Some(peak.map_or_else(|| n.clone(), |prev: BigDecimal| prev.max(n.clone())));
        }
        stats["funding"] = json!(fixed(net));
        stats["margin"] = json!(fixed(amount(&result["final_account"]["occupied_margin"])?));
        stats["maintenance_required"] = json!(fixed(amount(
            &result["final_account"]["maintenance_required"]
        )?));
        stats["peak_margin"] = json!(fixed(peak.ok_or(Error::Integrity)?));
    } else {
        stats["funding"] = json!("NOT_APPLICABLE");
        stats["margin"] = json!("NOT_APPLICABLE");
    }
    ensure(
        benchmark["kind"] == "ANALYTICAL_ESTIMATE" && benchmark["currency"] == stats["currency"],
    )?;
    let mut summary = json!({});
    for key in [
        "kind",
        "quantity",
        "entry_price",
        "initial_cash",
        "opening_fee",
        "final_cash",
        "final_equity",
        "valuation_kind",
        "valuation_price",
    ] {
        summary[key] = json!(text(&benchmark[key])?);
    }
    summary["funding"] = if perpetual {
        json!(fixed(amount(&benchmark["funding"]["net"])?))
    } else {
        json!("NOT_APPLICABLE")
    };
    stats["benchmark"] = summary;
    Ok(stats)
}

#[cfg(test)]
pub(crate) fn check_signal_page(
    payload: &Value,
    input: &Value,
    perpetual: bool,
    days: usize,
) -> (Vec<Value>, [Member; 4], Value) {
    use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
    let (market, profile) = if perpetual {
        ("BINANCE_USDM", MINUTE_USDM_PROFILE)
    } else {
        ("BINANCE_SPOT", MINUTE_SPOT_PROFILE)
    };
    let count = days * 1440;
    let stats = statistics(
        &payload["economic_result"],
        &payload["execution_facts"],
        &payload["close_curve"]["benchmark"],
        &json!({"market":market,"profile":profile,"result_plan":{"members":[null,{"rows":count}]}}),
    )
    .unwrap();
    // 离线投影夹具保留原回调和行情页。未签发的外层关联不提供模拟身份。
    let members = BACKTEST.map(|key| Member {
        key: key.into(),
        descriptor: String::new(),
        content: if key == "causal_evidence" {
            compact_text(
                &json!({"axis":null,"binding":null,"join":null,"members":null,
                "body":{"contract":"ONLYALPHA_MINUTE_CAUSAL_V2","input":input,
                    "evidence":payload[key]}}),
            )
        } else {
            compact_text(&payload[key])
        },
    });
    let rows = signals::rows(&members, &stats, 0..count, signals::Projection::Detail).unwrap();
    assert_eq!(rows.len(), count);
    let cut = count - 1440;
    let preview = signals::rows(
        &members,
        &stats,
        cut - 1..cut + 1,
        signals::Projection::Detail,
    )
    .unwrap();
    assert_eq!(preview, rows[cut - 1..cut + 1]);
    let joint = signals::rows(
        &members,
        &stats,
        cut - 1..cut + 1,
        signals::Projection::Joint,
    )
    .unwrap();
    assert_eq!(joint.len(), preview.len());
    for (row, mut detailed) in joint.iter().zip(preview) {
        detailed["conditions"] = Value::Null;
        detailed["management"] = Value::Null;
        detailed["lifecycle"] = Value::Null;
        assert_eq!(row, &detailed);
    }
    let fills = rows
        .iter()
        .flat_map(|r| array(&r["trades"]).unwrap())
        .count();
    assert_eq!(stats["trade_count"], fills.to_string());
    let verified_stats = || {
        let mut verified = stats.clone();
        verified["publication_fingerprint"] = json!(hash(&payload["economic_result"]));
        verified["instrument_id"] = json!(if perpetual {
            crate::integration::USDM_INSTRUMENT
        } else {
            "BTCUSDT.BINANCE"
        });
        verified["start_ns"] = json!(
            (rows[0]["timestamp_ns"]
                .as_str()
                .unwrap()
                .parse::<i64>()
                .unwrap()
                - 60_000_000_000)
                .to_string()
        );
        verified["end_ns"] = rows.last().unwrap()["timestamp_ns"].clone();
        verified
    };
    let params = &input["definition"]["params"];
    if params.get("daily_loss_trigger_bps").is_some()
        || params.get("daily_drawdown_trigger_bps").is_some()
    {
        check_daily_sizes(&rows, &members, &verified_stats(), params, perpetual);
    } else if params.get("daily_loss_reduce_bps").is_some()
        || params.get("daily_drawdown_reduce_bps").is_some()
    {
        check_daily_reductions(&rows, &members, &verified_stats(), params, perpetual);
    } else if params["exit_on_daily_loss"]["integer"] == 1
        || params["exit_on_daily_drawdown"]["integer"] == 1
    {
        check_daily_exits(&rows, &members, &verified_stats(), params);
    } else if params.get("second_drawdown_reduce_bps").is_some() {
        check_drawdown_ladder(&rows, &members, &verified_stats(), params, perpetual);
    } else if params.get("drawdown_reduce_bps").is_some()
        || params.get("drawdown_exit_bps").is_some()
    {
        check_drawdown_position(&rows, &members, &verified_stats(), params, perpetual);
    } else if params.get("drawdown_trigger_bps").is_some() {
        check_drawdown_control(
            &rows,
            &members,
            &verified_stats(),
            params,
            perpetual,
            &payload["economic_result"]["account_equity_timeline"],
        );
    } else if params.get("stop_size_bps").is_some() || params.get("loss_size_bps").is_some() {
        check_size_control(&rows, &members, &verified_stats(), params, perpetual);
    } else if [
        "stop_cooldown_bars",
        "rearm_after_time",
        "recovery_r_milli",
        "pullback_bps",
    ]
    .iter()
    .any(|k| params.get(*k).is_some())
    {
        check_reentry(&rows, &members, &verified_stats(), params, perpetual);
    } else if [
        "progress_check_bars",
        "stagnation_bars",
        "partial_timeout_bars",
    ]
    .iter()
    .any(|k| params.get(*k).is_some())
    {
        check_time_exit(&rows, &members, &verified_stats(), params, perpetual);
    } else if [
        "profit_lock_r_milli",
        "trailing_stop_r_milli",
        "trailing_giveback_bps",
    ]
    .iter()
    .any(|key| params.get(*key).is_some())
    {
        check_profit_protection(&rows, &members, &verified_stats(), params, perpetual);
    } else if input["definition"]["params"]
        .get("partial_close_bps")
        .is_some()
    {
        check_partial_exit(
            &rows,
            &members,
            &verified_stats(),
            &input["definition"]["params"],
            perpetual,
        );
    } else if input["definition"]["params"]
        .get("take_profit_r_milli")
        .is_some()
    {
        check_risk_reward(
            &rows,
            &members,
            &verified_stats(),
            input["definition"]["params"]
                .get("stop_atr_milli")
                .is_some(),
        );
    } else if input["definition"]["params"]
        .get("max_daily_entries")
        .is_some()
    {
        check_entry_control(
            &rows,
            &members,
            &verified_stats(),
            &input["definition"]["params"],
        );
    } else if input["definition"]["params"]["max_daily_loss_bps"]["integer"] == 1
        || input["definition"]["params"]["max_daily_drawdown_bps"]["integer"] == 1
    {
        // 单独使用一条权益限制。第一笔买入后触线，允许卖出，空仓后持续拦截到日界。
        let reason = if input["definition"]["params"]
            .get("max_daily_loss_bps")
            .is_some()
        {
            "daily-loss-limit"
        } else {
            "daily-drawdown-limit"
        };
        assert_eq!(rows[0]["action"], "BUY");
        assert_eq!(rows[1]["action"], "SELL");
        assert_eq!(
            rows[1]["management"]["entry_control"]["started_rules"],
            json!([reason])
        );
        for r in &rows[if perpetual { 3 } else { 2 }..1439] {
            assert_eq!(r["reason"], reason);
            assert_eq!(r["management"]["entry_control"]["blocked"], true);
            assert!(r["order_id"].is_null());
        }
        let midnight = &rows[1439];
        let control = &midnight["management"]["entry_control"];
        assert_eq!(control["blocked"], false);
        for key in ["day_open_equity", "day_high_equity"] {
            assert_eq!(
                amount(&control[key]).unwrap(),
                amount(&midnight["management"]["equity"]).unwrap()
            );
        }
        assert_eq!(midnight["management"]["entry_control"]["resumed"], true);
        assert_eq!(
            midnight["management"]["entry_control"]["ended_rules"],
            json!([reason])
        );
        assert_eq!(midnight["action"], "BUY");
        if perpetual {
            assert_eq!(midnight["order_status"], "REJECTED");
            assert_eq!(
                midnight["unfilled_reason"],
                "MEMORY_PERPETUAL_FUNDING_UNRESOLVED"
            );
            assert!(
                midnight["order_id"].is_null() && array(&midnight["trades"]).unwrap().is_empty()
            );
            assert_eq!(rows[1440]["action"], "BUY");
            assert!(rows[1440]["order_id"].is_string());
        } else {
            assert!(midnight["order_id"].is_string());
        }
    } else if input["definition"]["params"]
        .get("entry_end_minute")
        .is_some()
    {
        // 00:01 提交未成交买单，00:02 时段结束，原单只撤一次。每日 00:00 重新允许开仓。
        assert_eq!(fills, 0);
        assert_eq!(rows[0]["lifecycle"]["terminal_reason"], "risk-entry-cancel");
        assert_eq!(
            rows[0]["lifecycle"]["cancel_requested_ns"],
            rows[1]["timestamp_ns"]
        );
        assert_eq!(
            rows[1]["management"]["entry_control"]["cancel_requested"],
            true
        );
        assert!(
            rows.iter()
                .all(|r| r["management"]["entry_control"]["daily_entries"] == "0")
        );
        let trace = Trace::read(&members, &verified_stats(), &report_manager()).unwrap();
        assert_eq!(
            trace.risk["entry_control"],
            json!({"pauses":"3","paused_bars":"4314",
            "resumptions":"3","blocked_entries":"0","cancel_requests":"1"})
        );
        for (offset, indices) in [(0, [1, 1439, 1441]), (3, [2879, 2881, 4319])] {
            let events =
                signals::report(test_projection(), &members, &stats, "ENTRY_RISK", offset, 3)
                    .unwrap();
            assert_eq!(events["total"], "6");
            for (event, index) in array(&events["items"]).unwrap().iter().zip(indices) {
                assert_eq!(event, &rows[index]);
            }
            assert_eq!(array(&events["items"]).unwrap().len(), 3);
        }
    } else if input["definition"]["params"]["cooldown_bars"]["integer"] == 2160 {
        assert_eq!(fills, 4);
        let executed = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r["order_status"] == "FILLED")
            .collect::<Vec<_>>();
        let first = if perpetual { "1000" } else { "2500.25" };
        let step = if perpetual { "0.001" } else { "0.00001" };
        let decimal = |s: &str| s.parse::<BigDecimal>().unwrap();
        for (i, (index, r)) in executed.iter().enumerate() {
            let trade = &r["trades"][0];
            assert_eq!(trade["applied_ns"], rows[index + 1]["timestamp_ns"]);
            assert_eq!(
                amount(&trade["price"]).unwrap(),
                amount(&r["limit_price"]).unwrap()
            );
            assert_eq!(r["lifecycle"]["cycle"], (1 + i / 2).to_string());
            crate::http::assert_signal_row(r);
            let params = &input["definition"]["params"];
            if i % 2 == 1 && params["conditions"]["exit"]["items"][0]["op"] == "CROSS_BELOW" {
                // 原版 EMA 只能因下穿退出。变体仅在收盘确实触及冻结 ATR 止损时例外。
                let stopped = params.get("stop_atr_milli").is_some() && {
                    let buy = executed[i - 1].1;
                    let stop = amount(&buy["trades"][0]["price"]).unwrap()
                        - analysis::decimal(&buy["factors"]["atr"]).unwrap() * BigDecimal::from(3);
                    analysis::decimal(&r["management"]["close"]).unwrap() <= stop
                };
                if stopped {
                    assert_eq!(r["reason"], "stop-loss");
                } else {
                    assert_eq!(r["reason"], "condition-close");
                    let clause = &r["conditions"]["exit"]["items"][0];
                    assert_eq!(clause["matched"], true);
                    let read = |field: &str| {
                        clause[field]
                            .as_str()
                            .unwrap()
                            .parse::<BigDecimal>()
                            .unwrap()
                    };
                    assert!(
                        read("previous_left") >= read("previous_right")
                            && read("left_value") < read("right_value")
                    );
                }
            }
            if i % 2 == 0 {
                assert_eq!(r["conditions"]["entry"]["triggered"], true);
                let size = &input["definition"]["params"][if perpetual {
                    "quantity"
                } else {
                    "target_quantity"
                }];
                let equity = if i == 0 {
                    decimal(first)
                } else {
                    amount(&r["management"]["equity"]).unwrap()
                };
                let budget = if size.get("notional").is_some() {
                    decimal("200")
                } else {
                    &equity * decimal("0.2")
                };
                let price = amount(&r["limit_price"]).unwrap();
                let qty = amount(&trade["quantity"]).unwrap();
                let management = &r["management"];
                if let Some(n) = size["risk_bps"].as_i64() {
                    let risk = &equity * BigDecimal::from(n) * decimal("0.0001");
                    let gap =
                        analysis::decimal(&r["factors"]["atr"]).unwrap() * BigDecimal::from(3);
                    let next = &qty + decimal(step);
                    assert_eq!(analysis::decimal(&management["risk_budget"]).unwrap(), risk);
                    assert_eq!(
                        analysis::decimal(&management["planned_risk"]).unwrap(),
                        &qty * &gap
                    );
                    assert!(&qty * &gap <= risk && &qty * &price <= budget);
                    assert!(&next * &gap > risk || &next * &price > budget);
                } else if size.get("decimal").is_some() {
                    assert_eq!(qty, decimal("0.003"));
                } else {
                    assert!(&qty * &price <= budget && (qty + decimal(step)) * &price > budget);
                }
                if input["definition"]["params"]
                    .get("stop_atr_milli")
                    .is_some()
                {
                    let atr = analysis::decimal(&r["factors"]["atr"]).unwrap();
                    assert_eq!(analysis::decimal(&management["entry_atr"]).unwrap(), atr);
                    let stop = price - atr * BigDecimal::from(3);
                    assert_eq!(
                        analysis::decimal(&management["planned_stop"]).unwrap(),
                        stop
                    );
                    assert_eq!(
                        analysis::decimal(&rows[index + 1]["management"]["stop_loss"]).unwrap(),
                        stop
                    );
                }
            } else {
                match r["reason"].as_str().unwrap() {
                    "condition-close" => assert_eq!(r["conditions"]["exit"]["matched"], true),
                    "trailing-stop" => assert!(
                        params.get("trailing_stop_bps").is_some()
                            || params.get("trailing_atr_milli").is_some()
                    ),
                    "stop-loss" => assert!(
                        params.get("stop_loss_bps").is_some()
                            || params.get("stop_atr_milli").is_some()
                    ),
                    "breakeven-stop" => assert!(params.get("breakeven_trigger_bps").is_some()),
                    why => panic!("unexpected exit {why}"),
                }
                assert_eq!(
                    trade["quantity"],
                    executed[i - 1].1["trades"][0]["quantity"]
                );
            }
        }
        assert!(executed[2].0 > executed[1].0 + 2160);
        let verified = verified_stats();
        let page = analysis::analyze(test_projection(), &members, &verified, 0, 2).unwrap();
        if input["definition"]["params"]
            .get("stop_atr_milli")
            .is_some()
            || input["definition"]["params"]
                .get("breakeven_trigger_bps")
                .is_some()
        {
            let trace = Trace::read(&members, &verified, &report_manager()).unwrap();
            let total = &trace.risk["overall"];
            assert_eq!(total["risk_count"], "2");
            assert_eq!(total["closed_count"], "2");
            assert_eq!(
                amount(&total["pnl_after_funding"]).unwrap(),
                array(&page["items"])
                    .unwrap()
                    .iter()
                    .map(|i| amount(&i["attribution"]["pnl_after_funding"]).unwrap())
                    .sum::<BigDecimal>()
            );
            assert!(trace.compare(&trace).unwrap()["protection_ns"].is_null());
        }
        let changes =
            analysis::position_report(test_projection(), &members, &verified, 1, 2).unwrap();
        let mut funding = BigDecimal::from(0);
        for (i, pair) in executed.as_chunks::<2>().0.iter().enumerate() {
            let cycle = &page["items"][i];
            let detail = &cycle["attribution"];
            let risk = &detail["risk"];
            let opening = &pair[0].1["management"];
            assert_eq!(risk["planned_risk"], opening["planned_risk"]);
            assert_eq!(risk["entry_atr"], opening["entry_atr"]);
            if let Some(s) = opening["planned_risk"].as_str() {
                let planned = decimal(s);
                let actual = amount(&detail["pnl_after_funding"]).unwrap();
                let multiple = (&actual / &planned).with_scale_round(12, RoundingMode::HalfEven);
                assert_eq!(risk["risk_multiple"], multiple.to_plain_string());
                assert_eq!(
                    analysis::decimal(&risk["excess_loss"]).unwrap(),
                    (-actual - planned).max(BigDecimal::from(0))
                );
                assert_eq!(risk["initial_stop"], opening["planned_stop"]);
            } else {
                assert!(risk["risk_multiple"].is_null());
            }
            let holding = &rows[pair[0].0 + 1..=pair[1].0];
            for (level, at) in [
                ("breakeven_stop", "breakeven_activated_ns"),
                ("trailing_stop", "trailing_activated_ns"),
            ] {
                let activation = holding
                    .iter()
                    .find(|row| !row["management"][level].is_null());
                assert_eq!(
                    risk[at],
                    activation.map_or(Value::Null, |r| r["timestamp_ns"].clone())
                );
            }
            assert_eq!(
                risk["effective_stop"],
                pair[1].1["management"]["effective_stop"]
            );
            for (leg, (_, signal)) in ["entry", "exit"].iter().zip(pair) {
                assert_eq!(detail[*leg]["signal"]["conditions"], signal["conditions"]);
                assert_eq!(detail[*leg]["trade"], signal["trades"][0]);
                assert_eq!(
                    amount(&detail[*leg]["amount"]).unwrap(),
                    amount(&signal["limit_price"]).unwrap()
                        * amount(&signal["order_quantity"]).unwrap()
                );
            }
            let flow = if perpetual {
                amount(&detail["funding"]).unwrap()
            } else {
                assert!(detail["funding"].is_null());
                BigDecimal::from(0)
            };
            assert_eq!(
                amount(&detail["pnl_after_funding"]).unwrap(),
                amount(&cycle["net_pnl"]).unwrap() + &flow
            );
            funding += flow;
            assert_eq!(
                changes["items"][i]["source_signal"]["signal_ns"],
                executed[i + 1].1["timestamp_ns"]
            );
            let start = pair[0].0 + 1;
            let end = pair[1].0;
            let quantity = amount(&pair[0].1["trades"][0]["quantity"]).unwrap();
            let price = amount(&pair[0].1["trades"][0]["price"]).unwrap();
            let mut high = BigDecimal::from(0);
            let mut low = BigDecimal::from(0);
            for signal in &rows[start..=end] {
                let change = (amount(&signal["management"]["close"]).unwrap() - &price) * &quantity;
                high = high.max(change.clone());
                low = low.min(change);
            }
            assert_eq!(amount(&detail["max_float_pnl"]).unwrap(), high);
            assert_eq!(amount(&detail["min_float_pnl"]).unwrap(), low);
        }
        if perpetual {
            assert_eq!(funding, amount(&stats["funding"]).unwrap());
        }
    } else if input["definition"]["params"]["cooldown_bars"]["integer"] == 4300 {
        let flat = if perpetual { 3 } else { 2 };
        assert_eq!(fills, 3);
        assert!(
            rows[flat..flat + 4300]
                .iter()
                .all(|r| r["reason"] == "cooldown" && r["conditions"]["entry"]["matched"] == true)
        );
        assert_eq!(rows[flat + 4300]["action"], "BUY");
        assert_eq!(rows[flat + 4301]["order_status"], "EXPIRED");
        assert_eq!(
            signals::report(test_projection(), &members, &stats, "COOLDOWN", 0, 1).unwrap()["total"],
            "4300"
        );
    } else if input["definition"]["params"].get("conditions").is_some() {
        crate::admission::check_price_rows(&rows, perpetual);
        assert_eq!(fills, 2);
        let buy = rows.iter().position(|r| r["action"] == "BUY").unwrap();
        let sell = rows.iter().position(|r| r["action"] == "SELL").unwrap();
        assert!(buy < sell);
        assert_eq!(rows[buy]["reason"], "condition-open");
        assert_eq!(rows[0]["conditions"]["no_signal_reason"], "INPUT_NOT_READY");
        assert_eq!(rows[buy]["conditions"]["entry"]["matched"], true);
        assert_eq!(
            rows[buy]["conditions"]["entry"]["items"][0]["left_value"],
            rows[buy]["factors"]["price"]
        );
        assert_eq!(rows[sell + 1]["conditions"]["no_signal_reason"], "COOLDOWN");
        for pos in [0, buy, sell, sell + 1] {
            crate::http::assert_signal_row(&rows[pos]);
        }
        assert_eq!(
            signals::rows(&members, &stats, buy..buy + 1, signals::Projection::Detail).unwrap()[0],
            rows[buy]
        );
        if input["factors"].get("donchian_upper").is_some() {
            assert_eq!(
                rows[buy]["conditions"]["entry"]["items"][0]["right_value"],
                rows[buy - 1]["factors"]["donchian_upper"]
            );
        }
        let trailing = input["definition"]["params"]
            .get("trailing_stop_bps")
            .is_some();
        assert_eq!(
            rows[sell]["reason"],
            if trailing {
                "trailing-stop"
            } else {
                "condition-close"
            }
        );
        if trailing {
            assert_eq!(
                rows[buy]["conditions"]["entry"]["items"][0]["previous_left"],
                rows[buy - 1]["factors"]["price"]
            );
            assert_eq!(
                signals::report(test_projection(), &members, &stats, "TRAILING_STOP", 0, 1)
                    .unwrap()["items"][0],
                rows[sell]
            );
        } else {
            assert_eq!(rows[sell]["conditions"]["exit"]["matched"], true);
        }
        assert!(
            rows[sell + 1..]
                .iter()
                .all(|r| r["reason"] == "cooldown" && r["action"].is_null())
        );
    } else if input["factors"].get("bbands_upper").is_some() {
        assert_eq!(fills, 1);
        assert!(
            rows[..19]
                .iter()
                .all(|r| r["factors"]["bbands_lower"].is_null())
        );
        let expected = if perpetual {
            ["59241.228218608223", "59206.895", "59172.561781391777"]
        } else {
            ["59266.50009709004", "59231.79", "59197.07990290996"]
        };
        for (key, value) in ["bbands_upper", "bbands_middle", "bbands_lower"]
            .into_iter()
            .zip(expected)
        {
            assert_eq!(
                spot::decimal(&rows[49]["factors"][key]).unwrap(),
                spot::decimal(&json!(value)).unwrap(),
                "{key}"
            );
        }
        assert_eq!(rows[49]["action"], "BUY");
        assert_eq!(rows[50]["order_status"], "EXPIRED");
        assert_eq!(rows[50]["lifecycle"]["waiting_bars"], "4269");
    } else if input["definition"]["params"]
        .get("take_profit_bps")
        .is_some()
        && input["definition"]["params"]
            .get("max_holding_bars")
            .is_none()
    {
        let (filter, idx) = if input["definition"]["params"]["take_profit_bps"]["integer"] == 5 {
            ("TAKE_PROFIT", 3)
        } else {
            ("STOP_LOSS", 1)
        };
        let page = signals::report(test_projection(), &members, &stats, filter, 0, 1).unwrap();
        assert_eq!(page["items"][0], rows[idx]);
        assert_eq!(page["summary"]["filled_count"], "2");
        assert_eq!(page["total"], "1");
    } else if input["definition"]["params"]
        .get("max_holding_bars")
        .is_some()
    {
        let page =
            signals::report(test_projection(), &members, &stats, "MAX_HOLDING", 0, 1).unwrap();
        assert_eq!(page["total"], "1");
        assert_eq!(page["items"][0], rows[3]);
        assert_eq!(rows[3]["lifecycle"]["cycle"], "1");
        assert_eq!(rows[3]["lifecycle"]["exit_reason"], "max-holding");
        assert_eq!(
            rows[3]["lifecycle"]["first_eligible_close_ns"],
            rows[4]["timestamp_ns"]
        );
    } else if input["definition"]["params"]
        .get("cancel_on_reverse")
        .is_some()
        || input["definition"]["params"]
            .get("max_pending_bars")
            .is_some()
    {
        let (filter, n) = if input["definition"]["params"]
            .get("cancel_on_reverse")
            .is_some()
        {
            ("REVERSE_ENTRY", 7)
        } else {
            ("PENDING_TIMEOUT", 2)
        };
        let page = signals::report(test_projection(), &members, &stats, filter, 0, 1).unwrap();
        assert_eq!(page["items"][0], rows[0]);
        assert_eq!(page["summary"]["expired_count"], "0");
        assert_eq!(
            rows[0]["lifecycle"]["cancel_requested_ns"],
            rows[n]["timestamp_ns"]
        );
        assert_eq!(rows[0]["lifecycle"]["waiting_bars"], n.to_string());
        assert!(rows[0]["lifecycle"]["cycle"].is_null());
    } else if matches!(
        input["definition"]["params"]["buy_offset_bps"]["integer"].as_i64(),
        Some(1000 | 1_087_000)
    ) {
        let report =
            signals::report(test_projection(), &members, &stats, "UNFILLED", 0, 1).unwrap();
        assert_eq!(report["total"], "1");
        let row = &report["items"][0];
        assert_eq!(*row, rows[if perpetual { 2874 } else { 0 }]);
        assert_eq!(row["order_status"], "REJECTED");
        assert_eq!(row["unfilled_reason"], "EXECUTION_RISK_DENIED");
        if perpetual {
            assert_eq!(row["order_quantity"], "0.002");
            assert_eq!(row["limit_price"], "4962762.1");
        }
        assert!(row["order_id"].is_null() && row["wait_ns"].is_null());
        assert_eq!(report["summary"]["order_count"], "0");
        assert!(report["summary"]["fill_rate"].is_null());
        assert_eq!(fills, 0);
    } else if input["definition"]["params"]["buy_offset_bps"]["integer"] == -5000 {
        let page = signals::report(test_projection(), &members, &stats, "UNFILLED", 0, 1).unwrap();
        assert_eq!(page["total"], "1");
        assert_eq!(page["items"][0], rows[if perpetual { 2874 } else { 0 }]);
        assert_eq!(
            page["summary"]["unfilled_reasons"],
            json!({"LIMIT_EXPIRED":"1"})
        );
        assert_eq!(page["summary"]["expiry_rate"], "1");
        assert!(page["items"][0]["wait_ns"].is_null());
        assert_eq!(fills, 0);
    } else if input["definition"]["params"]["buy_offset_bps"]["integer"] == -9600 {
        let page = signals::report(test_projection(), &members, &stats, "UNFILLED", 0, 1).unwrap();
        assert_eq!(page["total"], "24");
        assert_eq!(page["items"][0], rows[105]);
        assert_eq!(
            page["summary"]["unfilled_reasons"],
            json!({"EXECUTION_MARKET_LIMIT_RULES":"24"})
        );
        assert_eq!(page["summary"]["order_count"], "0");
        assert!(page["summary"]["fill_rate"].is_null());
        assert_eq!(rows[105]["action"], "BUY");
        assert_eq!(rows[105]["order_status"], "REJECTED");
        assert!(rows[105]["order_id"].is_null() && rows[105]["wait_ns"].is_null());
        assert_eq!(
            amount(&rows[105]["limit_price"]).unwrap(),
            "2382.40".parse::<BigDecimal>().unwrap()
        );
        assert_eq!(fills, 0);
    } else if input["minute"]["model"]["policy"]["maximum_notional"] == "175" {
        let page = signals::report(test_projection(), &members, &stats, "UNFILLED", 0, 1).unwrap();
        assert_eq!(page["total"], "61");
        assert_eq!(page["items"][0], rows[5]);
        assert_eq!(
            page["summary"]["unfilled_reasons"],
            json!({"SPOT_LIMIT_RULES":"61"})
        );
        assert_eq!(page["summary"]["order_count"], "1");
        assert!(rows[5]["order_id"].is_null());
        assert_eq!(rows[321]["order_status"], "FILLED");
        assert_eq!(fills, 1);
    } else if input["definition"]["params"]
        .get("buy_offset_bps")
        .is_some()
    {
        assert_eq!(fills, 3);
        let opens = signals::report(test_projection(), &members, &stats, "OPEN", 0, 1).unwrap();
        let next = signals::report(test_projection(), &members, &stats, "OPEN", 1, 1).unwrap();
        let closes = signals::report(test_projection(), &members, &stats, "CLOSE", 0, 1).unwrap();
        assert_eq!(opens["total"], "2");
        assert_eq!(closes["total"], "1");
        assert_eq!(opens["items"][0], rows[5]);
        assert_eq!(next["items"][0], rows[if perpetual { 264 } else { 275 }]);
        assert_eq!(closes["items"][0], rows[if perpetual { 102 } else { 101 }]);
        for page in [&opens, &next, &closes] {
            let row = &page["items"][0];
            assert_eq!(row["wait_ns"], "60000000000");
            assert_eq!(
                amount(&row["order_quantity"]).unwrap(),
                amount(&row["trades"][0]["quantity"]).unwrap()
            );
            assert_eq!(
                amount(&row["limit_price"]).unwrap(),
                amount(&row["trades"][0]["price"]).unwrap()
            );
            assert_eq!(
                page["summary"],
                json!({"bar_count":"4320","open_count":"2","close_count":"1",
                "trigger_count":"3","order_count":"3","filled_count":"3","expired_count":"0","no_order_count":"4317",
                "fill_rate":"1","expiry_rate":"0","unfilled_reasons":{}})
            );
        }
    } else if input["factors"].get("entry_signal").is_some() {
        assert_eq!(fills, 3);
        assert!(
            rows[..34]
                .iter()
                .all(|row| row["factors"]["entry_signal"].is_null()
                    && row["factors"]["exit_signal"].is_null())
        );
        for (bar, alias, action) in [
            (63, "entry_signal", "BUY"),
            (70, "exit_signal", "SELL"),
            (124, "entry_signal", "BUY"),
            (if perpetual { 126 } else { 127 }, "exit_signal", "SELL"),
        ] {
            assert_eq!(rows[bar - 1]["factors"][alias], "1");
            assert_eq!(rows[bar - 1]["action"], action);
        }
        let page = signals::report(test_projection(), &members, &stats, "UNFILLED", 0, 1).unwrap();
        assert_eq!(page["total"], "1");
        assert_eq!(page["items"][0]["order_status"], "EXPIRED");
        assert_eq!(page["summary"]["fill_rate"], "0.75");
    } else if input["factors"].get("macd_bar").is_some() {
        assert_eq!(fills, 1);
        assert!(
            rows[..33]
                .iter()
                .all(|r| r["factors"]["macd_dif"].is_null())
        );
        let first = &rows[33]["factors"];
        assert!(first["macd_gold_cross"].is_null() && first["macd_dead_cross"].is_null());
        // 首个慢线种子取前 26 根均值，快线同时取末 12 根。随后用 9 个 DIF 的均值独立核算 DEA。
        let (dif, dea, bar) = if perpetual {
            ("47.855511588527", "47.559401480589", "0.296110107938")
        } else {
            ("45.982731035148", "46.034265402513", "-0.051534367366")
        };
        for (name, value) in [("macd_dif", dif), ("macd_dea", dea), ("macd_bar", bar)] {
            assert_eq!(first[name], value);
        }
        assert_eq!(rows[34]["action"], "BUY");
        assert_eq!(
            rows[34]["trades"][0]["applied_ns"],
            rows[35]["timestamp_ns"]
        );
        crate::admission::check_price_rows(&rows, perpetual);
        for pair in rows[33..].windows(2) {
            let before = text(&pair[0]["factors"]["macd_bar"])
                .unwrap()
                .parse::<BigDecimal>()
                .unwrap();
            let curr = &pair[1]["factors"];
            let after = text(&curr["macd_bar"])
                .unwrap()
                .parse::<BigDecimal>()
                .unwrap();
            let zero = BigDecimal::from(0);
            assert_eq!(
                curr["macd_gold_cross"],
                if before <= zero && after > zero {
                    "1"
                } else {
                    "0"
                }
            );
            assert_eq!(
                curr["macd_dead_cross"],
                if before >= zero && after < zero {
                    "1"
                } else {
                    "0"
                }
            );
        }
    } else if input["definition"]["params"]["signal_direction"]["integer"] == -1 {
        // 用整数分按 3:2:-5 加权独立核算。首次越过 -2，随后反向越过 2。
        let (buy, sell) = if perpetual { (50, 51) } else { (57, 62) };
        assert_eq!(rows[buy - 1]["action"], "BUY");
        assert_eq!(
            rows[buy - 1]["trades"][0]["applied_ns"],
            rows[buy]["timestamp_ns"]
        );
        assert_eq!(rows[sell - 1]["action"], "SELL");
        assert_eq!(rows[sell - 1]["order_status"], "EXPIRED");
        assert_eq!(fills, 1);
    } else if input["factors"]["fast"]["asset"]["name"] == "ema" {
        // 独立核算。前五根按分求均值，此后快线每根取 (前值×2+收盘价)/3，慢线用最近二十根之和。
        assert_eq!(
            rows[19]["factors"]["fast"],
            if perpetual {
                "59065.967128082996"
            } else {
                "59094.043933432421"
            }
        );
        assert_eq!(
            rows[19]["factors"]["slow"],
            if perpetual { "59040.93" } else { "59070.501" }
        );
        assert_eq!(rows[19]["action"], "BUY");
        assert_eq!(
            rows[19]["trades"][0]["applied_ns"],
            rows[20]["timestamp_ns"]
        );
        assert_eq!(rows[49]["action"], "SELL");
        assert_eq!(rows[49]["order_status"], "EXPIRED");
        assert_eq!(fills, 1);
    } else if input["factors"].get("signal").is_some() {
        assert_eq!(fills, 1);
        assert!(rows[..5].iter().all(|r| r["factors"]["signal"].is_null()));
        assert_eq!(rows[5]["action"], "BUY");
        assert_eq!(rows[5]["trades"][0]["applied_ns"], rows[6]["timestamp_ns"]);
        assert!(rows[5..].iter().all(|r| r["factors"]["signal"].is_string()));
    } else if ["ema", "bop", "atr"]
        .iter()
        .any(|key| input["factors"].get(*key).is_some())
    {
        assert_eq!(days, 3);
        assert_eq!(fills, 1);
        assert_eq!(rows[5]["action"], "BUY");
        assert_eq!(rows[5]["trades"][0]["applied_ns"], rows[6]["timestamp_ns"]);
        crate::admission::check_price_rows(&rows, perpetual);
    } else if input["factors"].as_object().is_some_and(|m| m.len() == 3) {
        assert_eq!(days, 3);
        assert_eq!(fills, 3);
        assert!(rows[..4].iter().all(|r| r["factors"]["close"].is_null()));
        assert!(rows[..19].iter().all(|r| r["factors"]["slow"].is_null()));
        assert!(rows.iter().all(|r| r["factors"]["fast"].is_string()));
        let orders = rows
            .iter()
            .filter(|r| !r["order_id"].is_null())
            .collect::<Vec<_>>();
        assert_eq!(orders.len(), 4);
        assert_eq!(orders[0]["action"], "BUY");
        assert_eq!(orders[1]["action"], "SELL");
        assert_eq!(orders[2]["action"], "BUY");
        assert_eq!(orders[3]["action"], "SELL");
        assert_eq!(orders[3]["order_status"], "EXPIRED");
        assert_eq!(orders[3]["trades"], json!([]));
    } else if perpetual {
        // 12 月 5 日零点前后五分钟发单，分别在下一柱成交。
        for (index, action, price) in [(cut - 6, "BUY", "45200.00"), (cut + 4, "SELL", "45100.00")]
        {
            let signal = &rows[index];
            assert_eq!(signal["action"], action);
            assert_eq!(signal["order_status"], "FILLED");
            assert_eq!(signal["trades"][0]["price"], price);
            assert_eq!(
                signal["trades"][0]["applied_ns"],
                rows[index + 1]["timestamp_ns"]
            );
        }
        if days == 3 {
            assert_eq!(
                amount(&rows[0]["factors"]["close"]).unwrap(),
                amount(&json!("58920.10")).unwrap()
            );
        }
    } else {
        // 12 月 3 日官方首五、二十根收盘价按整数分相加。最后一个卖单到期未成交。
        assert_eq!(days, 3);
        assert!(rows[..4].iter().all(|r| r["factors"]["fast"].is_null()));
        assert!(rows[..19].iter().all(|r| r["factors"]["slow"].is_null()));
        assert_eq!(rows[4]["factors"]["fast"], "59031.982");
        assert_eq!(rows[19]["factors"]["slow"], "59070.501");
        assert_eq!(rows[309]["action"], "BUY");
        assert_eq!(rows[309]["trades"][0]["price"], "59900.00");
        assert_eq!(rows[314]["action"], "SELL");
        assert_eq!(rows[314]["order_status"], "EXPIRED");
        assert_eq!(rows[314]["trades"], json!([]));
        assert_eq!(
            rows[2879]["factors"],
            json!({"fast":"45329.324","slow":"45471.6005"})
        );
        assert_eq!(
            rows[2880]["factors"],
            json!({"fast":"45445.108","slow":"45480.067"})
        );
    }
    (rows, members, stats)
}

#[cfg(test)]
fn check_daily_sizes(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
) {
    // 从正式收盘曲线逐柱核算，独立选择两个来源的最深档，检查未发单时的状态和换日首单。
    #[track_caller]
    fn n(v: &Value) -> BigDecimal {
        analysis::decimal(v).unwrap_or_else(|err| panic!("缺少有效的数值 {v:?} {err:?}"))
    }
    let q = |s: &str| s.parse::<BigDecimal>().unwrap();
    let value = |key: &str| params[key]["integer"].as_i64();
    let step = q(if perpetual { "0.001" } else { "0.00001" });
    let mixed = value("loss_size_after").is_some();
    let loss_ladder = value("second_daily_loss_trigger_bps").is_some();
    let high_ladder = value("second_daily_drawdown_trigger_bps").is_some();
    let restore = value("daily_loss_trigger_bps").is_some()
        && !mixed
        && !loss_ladder
        && params[if perpetual {
            "quantity"
        } else {
            "target_quantity"
        }]
        .get("equity_bps")
        .is_some();
    let mut open = q("0");
    let mut high = q("0");
    let mut peak = q("0");
    let mut account_limit = false;
    let mut before = None;
    let mut loss = false;
    #[derive(Default)]
    struct Track {
        // 按收盘曲线记录每档的触线下标、基准、跳档和再次触发，不借用策略状态机。
        levels: Vec<(usize, BigDecimal, bool, bool)>,
        peak_stage: usize,
        confirms: i64,
    }
    let recovery =
        value("daily_loss_restore_bps").is_some() || value("daily_drawdown_restore_bps").is_some();
    let mut tracks: [Track; 2] = Default::default();
    let mut previous = None;
    let mut recovered = [false; 2];
    let mut index = 0;
    let mut filtered = std::collections::BTreeMap::<_, std::collections::BTreeSet<usize>>::new();
    let mut buys = Vec::new();
    let mut deepest = 0;
    pages::visit_closes(
        content(members, "close_curve").unwrap(),
        true,
        rows.len(),
        0..rows.len(),
        |at, point| {
            let i = index;
            index += 1;
            let row = &rows[i];
            assert_eq!(row["timestamp_ns"], at.to_string());
            let equity = n(&point["nav"]);
            let m = &row["management"];
            let control = &m["entry_control"];
            let size = &m["size_control"];
            let daily = &size["daily"];
            assert_eq!(equity, n(&m["equity"]));
            let new_day = i == 0 || (i + 1) % 1440 == 0;
            let restored = new_day && tracks.iter().any(|t| !t.levels.is_empty());
            assert_eq!(daily["restored"], restored);
            if restored {
                filtered.entry("DAILY_SIZE_RESTORED").or_default().insert(i);
            }
            if new_day {
                open = equity.clone();
                high = equity.clone();
                tracks = Default::default();
            }
            if equity > high {
                high = equity.clone();
            }
            if equity > peak {
                peak = equity.clone();
            }
            assert_eq!(n(&control["day_open_equity"]), open);
            assert_eq!(n(&control["day_high_equity"]), high);
            if equity == peak {
                account_limit = false;
            } else if (&peak - &equity) * 10000_i64 >= peak {
                account_limit = true;
            }
            if i > 0 && rows[i - 1]["action"] == "SELL" {
                let start: BigDecimal = before.take().unwrap();
                if equity != start {
                    loss = equity < start;
                }
            }
            let mut bps = if mixed && account_limit {
                6000
            } else if mixed && loss {
                7500
            } else {
                10000
            };
            for (track, (key, base, filter, undo)) in tracks.iter_mut().zip([
                (
                    "loss",
                    &open,
                    "DAILY_LOSS_SIZE",
                    "DAILY_LOSS_SIZE_RECOVERED",
                ),
                (
                    "drawdown",
                    &high,
                    "DAILY_DRAWDOWN_SIZE",
                    "DAILY_DRAWDOWN_SIZE_RECOVERED",
                ),
            ]) {
                let param = |stage: usize, field: &str| {
                    let prefix = if stage == 2 { "second_" } else { "" };
                    value(&format!("{prefix}daily_{key}_{field}"))
                };
                let required = param(1, "restore_confirm_bars").unwrap_or(1);
                let prior = track.levels.len();
                let deficit = (base - &equity) * 10000_i64;
                let reached = (1..=2)
                    .rev()
                    .find(|&stage| {
                        param(stage, "trigger_bps").is_some_and(|line| deficit >= base * line)
                    })
                    .unwrap_or(0);
                let event = &daily[format!("{key}_recovery")];
                if reached > prior {
                    let again = track.peak_stage > prior;
                    for stage in prior + 1..=reached {
                        track
                            .levels
                            .push((i, base.clone(), stage > prior + 1, again));
                    }
                    track.peak_stage = reached.max(track.peak_stage);
                    track.confirms = 0;
                    filtered.entry(filter).or_default().insert(i);
                    if reached > prior + 1 {
                        filtered.entry("DAILY_SIZE_JUMP").or_default().insert(i);
                    }
                    if again {
                        filtered
                            .entry("DAILY_SIZE_RETRIGGERED")
                            .or_default()
                            .insert(i);
                    }
                } else if prior > 0
                    && let Some(line) = param(prior, "restore_bps")
                    && deficit <= base * line
                    && previous.as_ref().is_some_and(|v| &equity >= v)
                {
                    track.confirms += 1;
                    if track.confirms == required {
                        let (j, ..) = track.levels.pop().unwrap();
                        assert_eq!(event["from_stage"], prior);
                        assert_eq!(event["to_stage"], prior - 1);
                        assert_eq!(event["trigger_ns"], rows[j]["timestamp_ns"]);
                        assert_eq!(event["restore_bps"], line);
                        assert_eq!(n(&event["basis_equity"]), *base);
                        assert_eq!(n(&event["equity"]), equity);
                        assert_eq!(event["confirmed_bars"], required.to_string());
                        recovered[prior - 1] = true;
                        track.confirms = 0;
                        filtered.entry(undo).or_default().insert(i);
                        crate::http::assert_signal_row(row);
                    } else {
                        filtered
                            .entry("DAILY_SIZE_CONFIRMING")
                            .or_default()
                            .insert(i);
                    }
                } else {
                    track.confirms = 0;
                }
                let stage = track.levels.len();
                assert_eq!(event.is_object(), stage < prior);
                let hit = &daily[key];
                if let Some((j, basis, jumped, again)) = track.levels.last() {
                    deepest = deepest.max(stage);
                    let ratio = param(stage, "size_bps").unwrap();
                    let line = param(stage, "restore_bps");
                    assert_eq!(hit["stage"], stage);
                    assert_eq!(hit["trigger_ns"], rows[*j]["timestamp_ns"]);
                    assert_eq!(n(&hit["basis_equity"]), *basis);
                    assert_eq!(
                        n(&hit["trigger_equity"]),
                        n(&rows[*j]["management"]["equity"])
                    );
                    assert_eq!(hit["threshold_bps"], param(stage, "trigger_bps").unwrap());
                    assert_eq!(hit["size_bps"], ratio);
                    assert_eq!(hit["jumped"], *jumped);
                    assert_eq!(hit["retriggered"], *again);
                    assert_eq!(hit["restore_bps"], json!(line));
                    assert_eq!(
                        hit["required_bars"],
                        json!(line.map(|_| required.to_string()))
                    );
                    assert_eq!(hit["confirmed_bars"], track.confirms.to_string());
                    bps = bps.min(ratio);
                } else {
                    assert!(hit.is_null());
                }
            }
            previous = Some(equity.clone());
            assert_eq!(size["effective_bps"], bps, "bar {i}");
            let active = tracks.each_ref().map(|t| !t.levels.is_empty());
            if active.contains(&true) {
                filtered.entry("DAILY_SIZE_ACTIVE").or_default().insert(i);
            }
            let source = match active {
                [true, true] => Some("MULTIPLE"),
                [true, false] => Some("DAILY_LOSS"),
                [false, true] => Some("DAILY_DRAWDOWN"),
                _ if mixed && account_limit => Some("DRAWDOWN"),
                _ if mixed && loss => Some("LOSS"),
                _ => None,
            };
            assert_eq!(size["source"].as_str(), source, "bar {i}");
            for key in ["loss", "drawdown"] {
                let hit = &daily[key];
                if !hit.is_null() {
                    assert_eq!(hit["binding"], hit["size_bps"] == bps);
                }
            }
            if row["action"] == "BUY" {
                assert_eq!(
                    row["order_status"], "FILLED",
                    "bar {i} {:?}",
                    row["unfilled_reason"]
                );
                assert!(before.replace(equity.clone()).is_none());
                buys.push(bps);
                let price = n(&row["limit_price"]);
                let quantity = n(&row["order_quantity"]);
                let ratio = BigDecimal::from(bps) * q("0.0001");
                if !recovery && (mixed || loss_ladder || restore) {
                    let original = if mixed {
                        &equity * q("0.0002")
                    } else if restore {
                        &equity * q("0.4")
                    } else {
                        q("600")
                    };
                    let budget = &original * ratio;
                    assert_eq!(n(&size["original_budget"]), original);
                    assert_eq!(n(&size["adjusted_budget"]), budget);
                    let cost = if mixed { price * q("0.0005") } else { price };
                    assert!(&quantity * &cost <= budget && (&quantity + &step) * cost > budget);
                } else {
                    let amount =
                        if !recovery && value("daily_drawdown_trigger_bps").is_some() && !perpetual
                        {
                            "0.02"
                        } else {
                            "0.01"
                        };
                    let raw = q(amount) * ratio;
                    assert!(quantity <= raw && &quantity + &step > raw);
                }
                assert_eq!(quantity, n(&size["adjusted_quantity"]));
                assert_eq!(quantity, n(&row["trades"][0]["quantity"]));
                assert_eq!(row["trades"][0]["applied_ns"], rows[i + 1]["timestamp_ns"]);
                assert_eq!(size["reduced"], quantity < n(&size["original_quantity"]));
                crate::http::assert_signal_row(row);
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(index, 4320);
    assert_eq!(deepest, if loss_ladder || high_ladder { 2 } else { 1 });
    assert_eq!(buys.len(), 6);
    assert_eq!(buys[0], 10000);
    assert!(before.is_none());
    if recovery {
        assert_eq!(recovered, [true, loss_ladder || high_ladder], "{buys:?}");
        assert!(filtered.contains_key("DAILY_SIZE_CONFIRMING"));
        if value("daily_loss_restore_bps").is_some() {
            assert!(filtered.contains_key("DAILY_LOSS_SIZE_RECOVERED"));
        }
        if value("daily_drawdown_restore_bps").is_some() {
            assert!(filtered.contains_key("DAILY_DRAWDOWN_SIZE_RECOVERED"));
        }
        if value("max_holding_bars") == Some(24) {
            assert!(filtered.contains_key("DAILY_SIZE_RETRIGGERED"), "{buys:?}");
        } else if loss_ladder || value("daily_loss_restore_bps").is_some() && !mixed {
            assert_eq!(buys[1], 10000, "{buys:?}");
        }
    } else {
        assert!(buys[1] < 10000);
        assert!(filtered.contains_key("DAILY_SIZE_RESTORED"));
    }
    if !mixed {
        assert_eq!((buys[2], buys[4]), (10000, 10000));
    }
    for (filter, indices) in filtered {
        let page = signals::report(test_projection(), members, stats, filter, 0, 10).unwrap();
        assert_eq!(page["total"], indices.len().to_string(), "{filter}");
        for (j, i) in indices.into_iter().take(10).enumerate() {
            assert_eq!(page["items"][j], rows[i], "{filter}");
        }
    }
    let trace = Trace::read(members, stats, &report_manager()).unwrap();
    assert!(trace.compare(&trace).unwrap()["daily_size_ns"].is_null());
}

#[cfg(test)]
fn check_daily_reductions(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
) {
    let n = |v: &Value| analysis::decimal(v).unwrap();
    let mixed = params.get("partial_close_bps").is_some();
    let buy = rows.iter().find(|row| row["action"] == "BUY").unwrap();
    crate::http::assert_signal_row(buy);
    assert_eq!(buy["management"]["size_control"].is_object(), mixed);
    for row in rows.iter().filter(|r| r["action"] == "SELL") {
        crate::http::assert_signal_row(row);
    }
    let loss = !mixed && params.get("daily_loss_reduce_bps").is_some();
    let ladder = params.get("second_daily_loss_reduce_bps").is_some()
        || params.get("second_daily_drawdown_reduce_bps").is_some();
    let exit = params["exit_on_daily_loss"]["integer"] == 1;
    let first = if loss {
        "daily-loss-reduce"
    } else {
        "daily-drawdown-reduce"
    };
    let second = if loss {
        "daily-loss-reduce-2"
    } else {
        "daily-drawdown-reduce-2"
    };
    let mut expected = Vec::new();
    if mixed {
        expected.push("partial-take-profit");
    } else {
        expected.push(first);
    }
    if ladder {
        expected.push(second);
    }
    if exit {
        expected.push("daily-loss-exit");
    }
    let sales: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r["lifecycle"]["cycle"] == "1" && r["action"] == "SELL")
        .collect();
    let actual: Vec<_> = sales
        .iter()
        .map(|(_, r)| text(&r["reason"]).unwrap())
        .collect();
    assert_eq!(
        actual.get(..expected.len()),
        Some(expected.as_slice()),
        "首轮卖单 {actual:?}"
    );
    let mut open = n(&rows[0]["management"]["equity"]);
    let mut high = open.clone();
    let mut basis = None;
    let mut touched = std::collections::BTreeMap::new();
    let mut sold = 0;
    // 仅用已入账权益和交易步长重算触线及成交，不以策略上报的档位选择预期。
    for (i, r) in rows.iter().enumerate() {
        let m = &r["management"];
        let c = &m["entry_control"];
        let g = &c["daily_reduction"];
        let equity = n(&m["equity"]);
        let held = n(&m["position_quantity"]);
        if (i + 1) % 1440 == 0 {
            open = equity.clone();
            high = equity.clone();
        }
        high = high.max(equity.clone());
        assert_eq!(n(&c["day_open_equity"]), open);
        assert_eq!(n(&c["day_high_equity"]), high);
        if held == 0 {
            assert!(g.is_null());
            basis = None;
            touched.clear();
            continue;
        }
        let closing = exit
            && (&open - &equity) * 10000_i64
                >= &open * params["max_daily_loss_bps"]["integer"].as_i64().unwrap();
        if !closing {
            for (key, name, base) in [
                ("daily_loss", "daily-loss-reduce", &open),
                ("second_daily_loss", "daily-loss-reduce-2", &open),
                ("daily_drawdown", "daily-drawdown-reduce", &high),
                ("second_daily_drawdown", "daily-drawdown-reduce-2", &high),
            ] {
                let Some(line) = params[format!("{key}_reduce_bps")]["integer"].as_i64() else {
                    continue;
                };
                if (base - &equity) * 10000_i64 >= base * line {
                    let initial = basis.get_or_insert_with(|| held.clone());
                    let bps = params[format!("{key}_reduce_close_bps")]["integer"]
                        .as_i64()
                        .unwrap();
                    let scale = if perpetual { 3 } else { 5 };
                    let target =
                        &*initial - (&*initial * bps / BigDecimal::from(10000)).with_scale(scale);
                    touched
                        .entry(name)
                        .or_insert((i, base.clone(), line, bps, target));
                }
            }
        }
        let Some(initial) = &basis else {
            assert!(g.is_null());
            continue;
        };
        assert_eq!(n(&g["basis_quantity"]), *initial);
        let levels = array(&g["stages"]).unwrap();
        assert_eq!(levels.len(), touched.len());
        for level in levels {
            let name = text(&level["reason"]).unwrap();
            let (t, base, line, bps, target) = &touched[name];
            assert_eq!(level["trigger_ns"], rows[*t]["timestamp_ns"]);
            assert_eq!(n(&level["basis_equity"]), *base);
            assert_eq!(
                n(&level["trigger_equity"]),
                n(&rows[*t]["management"]["equity"])
            );
            assert_eq!(level["threshold_bps"], *line);
            assert_eq!(level["cumulative_close_bps"], *bps);
            assert_eq!(n(&level["target_quantity"]), *target);
            let reached = rows[*t..=i]
                .iter()
                .find(|row| n(&row["management"]["position_quantity"]) <= *target);
            assert_eq!(
                level["reached_ns"],
                reached.map_or(Value::Null, |row| row["timestamp_ns"].clone())
            );
            // 从原受理单和已可见成交推导归属。跳档或其他来源先达标的档位不得伪造卖量。
            if let Some(sale) = rows[*t..i]
                .iter()
                .find(|row| row["reason"] == name && row["order_status"] == "FILLED")
            {
                assert_eq!(level["filled_ns"], sale["trades"][0]["applied_ns"]);
                assert_eq!(n(&level["filled_quantity"]), n(&sale["order_quantity"]));
            } else {
                assert!(level["filled_ns"].is_null() && level["filled_quantity"].is_null());
            }
            if r["reason"] == name {
                assert_eq!(n(&r["order_quantity"]), &held - target);
                assert_eq!(r["trades"][0]["applied_ns"], rows[i + 1]["timestamp_ns"]);
                assert_eq!(n(&rows[i + 1]["management"]["position_quantity"]), *target);
                assert!(level["filled_ns"].is_null());
                sold += 1;
            }
        }
    }
    assert!(sold > 0);
    let filter = if loss {
        "DAILY_LOSS_REDUCE"
    } else {
        "DAILY_DRAWDOWN_REDUCE"
    };
    let page = signals::report(test_projection(), members, stats, filter, 0, 10).unwrap();
    let first_sale = sales[usize::from(mixed)].1;
    assert_eq!(&page["items"][0], first_sale);
    if ladder {
        let page = signals::report(
            test_projection(),
            members,
            stats,
            "SECOND_DAILY_REDUCE",
            0,
            10,
        )
        .unwrap();
        assert_eq!(&page["items"][0], sales[1].1);
    }
    if mixed {
        let page = signals::report(
            test_projection(),
            members,
            stats,
            "DAILY_REDUCE_JUMP",
            0,
            10,
        )
        .unwrap();
        assert_eq!(&page["items"][0], first_sale);
    }
    let trace = Trace::read(members, stats, &report_manager()).unwrap();
    assert!(trace.compare(&trace).unwrap()["daily_reduction_ns"].is_null());
    let details = analysis::analyze(test_projection(), members, stats, 0, 10).unwrap();
    let attribution = &array(&details["items"])
        .unwrap()
        .iter()
        .find(|item| item["cycle"] == "1")
        .unwrap()["attribution"];
    let partial = array(&attribution["partial_exits"]).unwrap();
    assert_eq!(partial.len(), expected.len() - usize::from(exit));
    for (leg, (_, row)) in partial.iter().zip(&sales) {
        assert_eq!(leg["trade"], row["trades"][0]);
        assert_eq!(leg["signal"]["reason"], row["reason"]);
    }
    if exit {
        assert_eq!(attribution["exit"]["signal"]["reason"], "daily-loss-exit");
    }
}

#[cfg(test)]
fn check_daily_exits(rows: &[Value], members: &[Member], stats: &Value, params: &Value) {
    let n = |v: &Value| analysis::decimal(v).unwrap();
    let loss = params["max_daily_loss_bps"]["integer"].as_i64();
    let drawdown = params["max_daily_drawdown_bps"]["integer"].as_i64();
    let mut first = None;
    let mut open = n(&rows[0]["management"]["equity"]);
    let mut high = open.clone();
    let mut stopped = false;
    // 仅用每根已入账权益按 UTC 日界重建两条线，不从策略的触发状态选取预期。
    for (i, row) in rows.iter().enumerate() {
        let state = &row["management"];
        let control = &state["entry_control"];
        let equity = n(&state["equity"]);
        let held = n(&state["position_quantity"]);
        if (i + 1) % 1440 == 0 {
            open = equity.clone();
            high = open.clone();
            stopped = false;
        }
        high = high.max(equity.clone());
        assert_eq!(n(&control["day_open_equity"]), open);
        assert_eq!(n(&control["day_high_equity"]), high);
        let hit = |base: &BigDecimal, limit: Option<i64>| {
            limit.is_some_and(|bps| (base - &equity) * 10000_i64 >= base * bps)
        };
        let due = if hit(&open, loss) {
            Some(("daily-loss-exit", &open, loss.unwrap()))
        } else if hit(&high, drawdown) {
            Some(("daily-drawdown-exit", &high, drawdown.unwrap()))
        } else {
            None
        };
        let trigger = &control["daily_exit"];
        if stopped {
            assert_ne!(row["action"], "BUY", "day lock at {i}");
        }
        if held > 0
            && let Some((reason, base, bps)) = due
        {
            assert_eq!(trigger["reason"], reason, "trigger at {i}");
            assert_eq!(n(&trigger["basis_equity"]), *base);
            assert_eq!(trigger["threshold_bps"], bps);
            assert_eq!(n(&trigger["trigger_equity"]), equity);
            assert_eq!(trigger["trigger_ns"], row["timestamp_ns"]);
            assert_eq!(row["reason"], reason);
            assert_eq!(row["action"], "SELL");
            assert_eq!(n(&row["order_quantity"]), held);
            assert_eq!(row["trades"][0]["applied_ns"], rows[i + 1]["timestamp_ns"]);
            assert_eq!(rows[i + 1]["management"]["position_quantity"], "0");
            first.get_or_insert(i);
        } else {
            assert!(trigger.is_null(), "unexpected daily exit at {i}: {trigger}");
        }
        stopped |= due.is_some();
    }
    let i = first.expect("expected a daily exit");
    let reason = if loss.is_some() {
        "daily-loss-exit"
    } else {
        "daily-drawdown-exit"
    };
    assert_eq!(rows[i]["reason"], reason);
    let filter = if loss.is_some() {
        "DAILY_LOSS_EXIT"
    } else {
        "DAILY_DRAWDOWN_EXIT"
    };
    let page = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
    assert_eq!(page["items"][0], rows[i]);
    let ordinary =
        signals::report(test_projection(), members, stats, "SIGNAL_EXIT", 0, 10).unwrap();
    assert!(
        array(&ordinary["items"])
            .unwrap()
            .iter()
            .all(|r| r["reason"] != reason)
    );
    let trace = Trace::read(members, stats, &report_manager()).unwrap();
    assert!(trace.compare(&trace).unwrap()["daily_exit_ns"].is_null());
    let details = analysis::analyze(test_projection(), members, stats, 0, 10).unwrap();
    let cycle = array(&details["items"])
        .unwrap()
        .iter()
        .find(|r| r["cycle"] == rows[i]["lifecycle"]["cycle"])
        .unwrap();
    assert_eq!(cycle["attribution"]["exit"]["signal"]["reason"], reason);
    assert_eq!(cycle["attribution"]["exit"]["trade"], rows[i]["trades"][0]);
    if params.get("drawdown_reentry_size_bps").is_some() {
        let flat = &rows[i + 1]["management"]["reentry"];
        assert_eq!(flat["exit_reason"], reason);
        assert_eq!(flat["cooldown_bars"], "3");
        assert_eq!(
            rows[1439]["management"]["entry_control"]["active_rules"],
            json!(["outside-entry-window"])
        );
        let next = rows[1440..].iter().find(|r| r["action"] == "BUY").unwrap();
        assert_eq!(next["management"]["size_control"]["effective_bps"], 6000);
        assert_eq!(
            n(&next["order_quantity"]),
            "0.006".parse::<BigDecimal>().unwrap()
        );
    }
}

#[cfg(test)]
fn check_drawdown_ladder(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
) {
    let n = |v: &Value| analysis::decimal(v).unwrap();
    let q = |v: &str| v.parse::<BigDecimal>().unwrap();
    let jump = params["drawdown_reduce_bps"]["integer"] == 1;
    let mixed = params.get("partial_close_bps").is_some();
    let exit = params.get("drawdown_exit_bps").is_some();
    // 按首轮真实持仓和交易步长独立核算。永续止盈后剩 8 手，30% 和 60% 分别累计卖 2 和 4 手。
    let (basis, first, second) = match (perpetual, mixed) {
        (true, true) => ("0.008", "0.006", "0.004"),
        (true, false) => ("0.01", "0.007", "0.004"),
        (false, true) => ("0.016", "0.0112", "0.0064"),
        (false, false) => ("0.02", "0.014", "0.008"),
    };
    let mut expected = Vec::new();
    if mixed {
        expected.push("partial-take-profit");
    }
    if !jump {
        expected.push("drawdown-reduce");
    }
    expected.push("drawdown-reduce-2");
    let sales: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r["action"] == "SELL" && r["lifecycle"]["cycle"] == "1")
        .collect();
    let actual: Vec<_> = sales
        .iter()
        .map(|(_, r)| text(&r["reason"]).unwrap())
        .collect();
    assert_eq!(
        actual.get(..expected.len()),
        Some(expected.as_slice()),
        "首轮卖单 {actual:?}"
    );
    if exit {
        assert_eq!(actual[expected.len()], "drawdown-exit");
    }
    let mut high = q("0");
    let mut touched = [None; 2];
    let mut legs = 0;
    for (i, r) in rows.iter().enumerate() {
        let m = &r["management"];
        let nav = n(&m["equity"]);
        high = high.max(nav.clone());
        let d = &m["drawdown_control"];
        assert_eq!(n(&d["high_water_mark"]), high);
        let g = &d["position"];
        if n(&m["position_quantity"]) == 0 {
            assert!(g.is_null());
            continue;
        }
        if r["action"] == "SELL" && r["order_status"] == "FILLED" {
            assert_eq!(r["trades"][0]["applied_ns"], rows[i + 1]["timestamp_ns"]);
            if n(&rows[i + 1]["management"]["position_quantity"]) > 0 {
                legs += 1;
            }
        }
        if i > sales[expected.len() - 1].0 + 1 {
            continue;
        }
        let drop = (&high - nav) * q("10000");
        for (idx, key) in ["drawdown_reduce_bps", "second_drawdown_reduce_bps"]
            .iter()
            .enumerate()
        {
            if drop >= &high * params[*key]["integer"].as_i64().unwrap() {
                touched[idx].get_or_insert(i);
            }
        }
        let count = touched.iter().flatten().count();
        if count == 0 {
            assert!(g.is_null());
            continue;
        }
        assert_eq!(g["stage"], count);
        assert_eq!(g["jumped"], jump);
        assert_eq!(n(&g["basis_quantity"]), q(basis));
        let levels = array(&g["stages"]).unwrap();
        assert_eq!(levels.len(), count);
        for (j, s) in levels.iter().enumerate() {
            let t = touched[j].unwrap();
            let target = q([first, second][j]);
            assert_eq!(s["stage"], j + 1);
            assert_eq!(s["trigger_ns"], rows[t]["timestamp_ns"]);
            assert_eq!(n(&s["target_quantity"]), target);
            if i == t {
                assert!(
                    s["reached_ns"].is_null()
                        && s["filled_ns"].is_null()
                        && s["filled_quantity"].is_null()
                );
            } else {
                assert_eq!(s["reached_ns"], rows[t + 1]["timestamp_ns"]);
                if jump && j == 0 {
                    assert!(s["filled_ns"].is_null() && s["filled_quantity"].is_null());
                } else {
                    assert_eq!(s["filled_ns"], s["reached_ns"]);
                    let sold = n(&rows[t]["management"]["position_quantity"]) - &target;
                    assert_eq!(n(&s["filled_quantity"]), sold);
                    assert_eq!(n(&rows[t]["order_quantity"]), sold);
                    assert_eq!(n(&rows[t + 1]["management"]["position_quantity"]), target);
                }
            }
        }
        for field in [
            "target_quantity",
            "filled_ns",
            "filled_quantity",
            "reached_ns",
        ] {
            assert_eq!(g[field], levels.last().unwrap()[field]);
        }
    }
    let [one, two] = touched.map(Option::unwrap);
    assert_eq!(one == two, jump);
    for (filter, i) in [
        ("DRAWDOWN_REDUCE", one),
        ("SECOND_DRAWDOWN_REDUCE", two),
        ("DRAWDOWN_REDUCE_JUMP", one),
    ] {
        if filter == "DRAWDOWN_REDUCE_JUMP" && !jump {
            continue;
        }
        let page = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
        assert_eq!(page["items"][0], rows[i]);
    }
    let trace = Trace::read(members, stats, &report_manager()).unwrap();
    assert_eq!(trace.risk["partial_exit_count"], legs.to_string());
    assert!(trace.compare(&trace).unwrap()["drawdown_position_ns"].is_null());
    let details = analysis::analyze(test_projection(), members, stats, 0, 10).unwrap();
    let attribution = &array(&details["items"])
        .unwrap()
        .iter()
        .find(|item| item["cycle"] == "1")
        .unwrap()["attribution"];
    let partial = array(&attribution["partial_exits"]).unwrap();
    assert_eq!(partial.len(), expected.len());
    for (leg, (_, row)) in partial.iter().zip(&sales) {
        assert_eq!(leg["trade"], row["trades"][0]);
        assert_eq!(leg["signal"]["reason"], row["reason"]);
    }
    if exit {
        let (_, row) = sales[expected.len()];
        assert_eq!(n(&row["order_quantity"]), q(second));
        assert_eq!(attribution["exit"]["trade"], row["trades"][0]);
    }
}

#[cfg(test)]
fn check_drawdown_position(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
) {
    let reduce = params.get("drawdown_reduce_bps").is_some();
    let exit = params.get("drawdown_exit_bps").is_some();
    let recovery = params.get("drawdown_pause_bps").is_some();
    let n = |v: &Value| analysis::decimal(v).unwrap();
    let q = |v: &str| v.parse::<BigDecimal>().unwrap();
    let step = q(if perpetual { "0.001" } else { "0.00001" });
    let mut peak = q("0");
    let mut first = [None; 2];
    let mut reduced = false;
    let mut legs = 0;
    // 四个模板均按可见总权益手工核算，整单成交在下一收盘才可见。
    for (i, r) in rows.iter().enumerate() {
        let m = &r["management"];
        let d = &m["drawdown_control"];
        let g = &d["position"];
        let nav = n(&m["equity"]);
        peak = peak.max(nav.clone());
        assert_eq!(n(&d["high_water_mark"]), peak);
        let drop = (&peak - nav) * q("10000");
        let held = n(&m["position_quantity"]);
        if held == 0 {
            assert!(g.is_null());
            reduced = false;
            continue;
        }
        let due = exit && drop >= &peak * q(if reduce { "5" } else { "3" });
        if due {
            assert_eq!(g["exit_trigger_ns"], r["timestamp_ns"], "exit {i}");
            assert_eq!(r["reason"], "drawdown-exit");
            assert_eq!(n(&r["order_quantity"]), held);
            first[1].get_or_insert(i);
        } else if reduce && !reduced && drop >= &peak * q("2") {
            assert_eq!(r["reason"], "drawdown-reduce", "reduce {i}");
            let sale = n(&r["order_quantity"]);
            assert!(sale > 0 && &sale * q("2") <= held && (&sale + &step) * q("2") > held);
            assert_eq!(g["reduce_trigger_ns"], r["timestamp_ns"]);
            assert_eq!(n(&g["basis_quantity"]), held);
            assert_eq!(n(&g["target_quantity"]), &held - &sale);
            assert!(g["filled_quantity"].is_null());
            let next = &rows[i + 1];
            let p = &next["management"]["drawdown_control"]["position"];
            assert_eq!(p["filled_ns"], next["timestamp_ns"]);
            assert_eq!(p["reached_ns"], next["timestamp_ns"]);
            assert_eq!(n(&p["filled_quantity"]), sale);
            assert_eq!(n(&next["management"]["position_quantity"]), held - sale);
            first[0].get_or_insert(i);
            reduced = true;
        } else {
            assert_ne!(r["reason"], "drawdown-reduce");
            assert_ne!(r["reason"], "drawdown-exit");
        }
        if r["action"] == "SELL" && r["order_status"] == "FILLED" {
            assert_eq!(r["trades"][0]["applied_ns"], rows[i + 1]["timestamp_ns"]);
            if rows[i + 1]["management"]["position_quantity"] != "0" {
                legs += 1;
            }
        }
    }
    assert_eq!(first.map(|i| i.is_some()), [reduce, exit]);
    for (filter, i) in ["DRAWDOWN_REDUCE", "DRAWDOWN_EXIT"].into_iter().zip(first) {
        if let Some(i) = i {
            let page = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
            assert_eq!(page["items"][0], rows[i]);
        }
    }
    let trace = Trace::read(members, stats, &report_manager()).unwrap();
    assert_eq!(trace.risk["partial_exit_count"], legs.to_string());
    assert!(trace.compare(&trace).unwrap()["drawdown_position_ns"].is_null());
    let details = analysis::analyze(test_projection(), members, stats, 0, 10).unwrap();
    // 首次回撤减仓与首次回撤清仓可能来自不同轮次，分别按受理单的周期核对成交。
    let attribution = |i: usize| {
        &array(&details["items"])
            .unwrap()
            .iter()
            .find(|item| item["cycle"] == rows[i]["lifecycle"]["cycle"])
            .unwrap()["attribution"]
    };
    if let Some(i) = first[0] {
        let sales = array(&attribution(i)["partial_exits"]).unwrap();
        if !exit && !perpetual {
            assert_eq!(sales[0]["signal"]["reason"], "partial-take-profit");
            assert_eq!(n(&rows[i]["management"]["position_quantity"]), q("0.008"));
        } else if !exit {
            // 永续首笔开仓费用已计入权益，2 基点回撤先于止盈。减仓不应授权止盈档。
            assert_eq!(sales[0]["signal"]["reason"], "drawdown-reduce");
            assert_eq!(n(&rows[i]["management"]["position_quantity"]), q("0.01"));
            assert!(rows[i + 1]["management"]["partial_exit"]["stages"][0]["filled_ns"].is_null());
        }
        let leg = sales
            .iter()
            .find(|leg| leg["trade"]["order_id"] == rows[i]["order_id"])
            .unwrap();
        assert_eq!(leg["signal"]["reason"], "drawdown-reduce");
        assert_eq!(leg["trade"], rows[i]["trades"][0]);
    }
    if let Some(i) = first[1] {
        assert_eq!(attribution(i)["exit"]["trade"], rows[i]["trades"][0]);
        if recovery {
            let flat = &rows[i + 1]["management"];
            assert_eq!(flat["reentry"]["exit_reason"], "drawdown-exit");
            assert_eq!(flat["reentry"]["cooldown_bars"], "3");
            assert_eq!(flat["drawdown_control"]["pause"]["phase"], "PAUSED");
            let next = rows[i + 1..]
                .iter()
                .position(|r| r["action"] == "BUY")
                .unwrap()
                + i
                + 1;
            assert!(next >= i + 4);
            assert_eq!(
                rows[next]["management"]["size_control"]["effective_bps"],
                5000
            );
            assert_eq!(n(&rows[next]["order_quantity"]), q("0.005"));
            assert_eq!(
                rows[next + 1]["management"]["drawdown_control"]["pause"]["probe_count"],
                "1"
            );
        }
    }
}

#[cfg(test)]
fn check_drawdown_control(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
    timeline: &Value,
) {
    // 直接按正式收盘曲线与模板约定核算，避免用回调自报的档位或权益验证自己。
    let q = |s: &str| s.parse::<BigDecimal>().unwrap();
    let n = |v: &Value| analysis::decimal(v).unwrap();
    let ladder = params.get("second_drawdown_trigger_bps").is_some();
    let restore = params.get("drawdown_restore_confirm_bars").is_some();
    let risk = params.get("loss_size_bps").is_some();
    let guarded = params.get("drawdown_pause_bps").is_some();
    let step = q(if perpetual { "0.001" } else { "0.00001" });
    // 账户曲线按事件更新，策略只看到逐分钟收盘。独立从账户原件和收盘 NAV 核算两条高水位。
    let mut events: Box<dyn Iterator<Item = Value> + '_> = if perpetual {
        Box::new(array(timeline).unwrap().iter().cloned())
    } else {
        let count = usize::try_from(timeline["count"].as_u64().unwrap()).unwrap();
        let pages =
            onlyalpha_domain::execution_history::economic_page_rows(timeline, count).unwrap();
        Box::new(pages.map(|v| v.unwrap()))
    };
    let rate = |nav: &BigDecimal, high: &BigDecimal| {
        ((nav - high) / high).with_scale_round(8, RoundingMode::HalfEven)
    };
    let mut account = Value::Null;
    let mut account_peak = q("0");
    let mut intrabar_high = false;
    let mut index = 0;
    let mut previous = q("0");
    let mut peak = q("0");
    let mut high_ns = String::new();
    let mut underwater = 0;
    let mut confirmed = 0;
    let mut stage = 0;
    let mut deepest = 0;
    let mut reduced_ns = None;
    let mut restored_ns = None;
    let mut smaller = 0;
    let mut equity_before = None;
    let mut losses: i64 = 0;
    let mut stopped = false;
    pages::visit_closes(
        content(members, "close_curve").unwrap(),
        true,
        rows.len(),
        0..rows.len(),
        |at, point| {
            let i = index;
            index += 1;
            let row = &rows[i];
            let m = &row["management"];
            let d = &m["drawdown_control"];
            let size = &m["size_control"];
            let equity = n(&point["nav"]);
            assert_eq!(equity, n(&m["equity"]));
            while account["account_sequence"] != point["account_sequence"] {
                account = events.next().unwrap();
                account_peak = account_peak.clone().max(n(&account["snapshot"]["equity"]));
            }
            assert_eq!(equity, n(&account["snapshot"]["equity"]));
            assert_eq!(n(&point["high_water_mark"]), account_peak);
            assert_eq!(n(&point["drawdown"]), rate(&equity, &account_peak));
            let high = equity > peak;
            if high {
                peak = equity.clone();
                high_ns = at.to_string();
            }
            assert!(account_peak >= peak);
            intrabar_high |= account_peak > peak;
            assert_eq!(n(&d["high_water_mark"]), peak);
            assert_eq!(d["high_ns"], high_ns);
            assert_eq!(d["new_high"], high && i > 0);
            assert_eq!(n(&d["drawdown"]), rate(&equity, &peak));
            let old = stage;
            let drop = (&peak - &equity) * q("10000");
            if drop == q("0") {
                underwater = 0;
                stage = 0;
                confirmed = 0;
            } else {
                underwater += 1;
                if ladder && drop >= &peak * q("2") {
                    stage = 2;
                } else if ladder && old == 2 {
                    if drop <= peak && equity >= previous {
                        stage = 1;
                    }
                } else if drop >= &peak * q(if restore { "2" } else { "1" }) {
                    stage = 1;
                    confirmed = 0;
                } else if restore && stage == 1 {
                    confirmed = if drop <= peak && equity >= previous {
                        confirmed + 1
                    } else {
                        0
                    };
                    if confirmed == 2 {
                        stage = 0;
                        confirmed = 0;
                    }
                }
            }
            previous = equity.clone();
            deepest = deepest.max(stage);
            if old < stage {
                reduced_ns = Some(at.to_string());
            }
            if old > stage {
                restored_ns = Some(at.to_string());
            }
            assert_eq!(d["stage"], stage, "bar {i}");
            assert_eq!(d["underwater_bars"], underwater.to_string());
            assert_eq!(d["confirmed_bars"], confirmed.to_string());
            assert_eq!(d["reduced"], stage > old);
            assert_eq!(d["restored"], stage < old);
            assert_eq!(d["reduced_ns"].as_str(), reduced_ns.as_deref());
            assert_eq!(d["restored_ns"].as_str(), restored_ns.as_deref());
            if i > 0 && rows[i - 1]["action"] == "SELL" {
                let initial = equity_before.take().unwrap();
                losses = if equity < initial { losses + 1 } else { 0 };
                stopped = rows[i - 1]["reason"] == "stop-loss";
            }
            if m["position_quantity"] != "0" {
                stopped = false;
            }
            let dd = match stage {
                0 => 10000_i64,
                2 => 4000,
                _ if ladder || restore => 7500,
                _ if risk => 4000,
                _ => 5000,
            };
            assert_eq!(d["size_bps"].as_i64(), (stage > 0).then_some(dd));
            let loss = if risk && losses >= 2 {
                2000
            } else if risk && losses == 1 {
                7500
            } else {
                10000
            };
            let exit = if risk && stopped { 5000 } else { 10000 };
            let probe = d["pause"]["probe_size_bps"].as_i64().unwrap_or(10000);
            let bps = dd.min(loss).min(exit).min(probe);
            assert_eq!(size["effective_bps"], bps, "bar {i}");
            if probe < dd.min(loss).min(exit) {
                assert_eq!(size["source"], "PROBE");
            } else if dd < loss.min(exit) {
                assert_eq!(size["source"], "DRAWDOWN");
            }
            if row["action"] == "BUY" {
                assert!(equity_before.replace(equity.clone()).is_none());
                let price = n(&row["limit_price"]);
                let qty = n(&row["order_quantity"]);
                assert_eq!(qty, n(&size["adjusted_quantity"]));
                assert_eq!(qty, n(&row["trades"][0]["quantity"]));
                assert_eq!(row["trades"][0]["applied_ns"], rows[i + 1]["timestamp_ns"]);
                let ratio = BigDecimal::from(bps) * q("0.0001");
                if ladder || risk || restore {
                    let budget = if risk {
                        &equity * q("0.0001")
                    } else if restore {
                        &equity * q("0.4")
                    } else {
                        q("600")
                    };
                    let adjusted = &budget * ratio;
                    assert_eq!(n(&size["original_budget"]), budget);
                    assert_eq!(n(&size["adjusted_budget"]), adjusted);
                    let basis = if risk { &price * q("0.0005") } else { price };
                    assert!(&qty * &basis <= adjusted && (&qty + &step) * basis > adjusted);
                } else {
                    let adjusted = q("0.01") * ratio;
                    if guarded {
                        assert!(qty <= adjusted && &qty + &step > adjusted);
                    } else {
                        assert_eq!(qty, adjusted);
                    }
                }
                if bps < 10000 {
                    assert!(qty < n(&size["original_quantity"]));
                    smaller += 1;
                }
                crate::http::assert_signal_row(row);
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(index, 4320);
    assert!(smaller > 0 && equity_before.is_none());
    assert_eq!(deepest, if ladder { 2 } else { 1 });
    if guarded {
        check_pause_cycles(rows, members, stats, ladder, risk, restore);
        return;
    }
    if perpetual && !ladder && !risk {
        assert!(intrabar_high, "固定量和权益模板应覆盖分钟内短暂的账户新高");
    }
    if restore {
        assert!(restored_ns.is_some());
    }
    for (filter, field) in [
        ("DRAWDOWN_REDUCED", "reduced"),
        ("DRAWDOWN_RESTORED", "restored"),
        ("DRAWDOWN_ACTIVE", "stage"),
        ("EQUITY_NEW_HIGH", "new_high"),
    ] {
        let expected = rows.iter().find(|r| {
            let v = &r["management"]["drawdown_control"][field];
            if field == "stage" {
                v.as_u64().unwrap() > 0
            } else {
                v == true
            }
        });
        let page = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
        assert_eq!(
            page["items"][0]["timestamp_ns"].as_str(),
            expected.and_then(|r| r["timestamp_ns"].as_str())
        );
    }
}

#[cfg(test)]
fn check_pause_cycles(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    ladder: bool,
    risk: bool,
    restore: bool,
) {
    // 按四份独立的演示计划、收盘 NAV 和实际成交时间核算。用释放柱下标验证倒计时。
    let (trigger, wait, resume, cap, limit, retry) = if ladder {
        (3, 6, 1, 3000, 2, 6)
    } else if risk {
        (2, 4, 1, 3500, 2, 12)
    } else if restore {
        (3, 4, 2, 5000, 3, 8)
    } else {
        (2, 12, 1, 2500, 1, 12)
    };
    let n = |v: &Value| analysis::decimal(v).unwrap();
    let mut peak = BigDecimal::from(0);
    let mut release = 0_usize;
    let mut phase = "";
    let mut count = 0;
    let mut first = [None; 4];
    let mut initial = None;
    let mut paused = None;
    let mut opened = None;
    let mut closed = None;
    let mut net = None;
    let mut repeated = None;
    let mut resumed = None;
    let time = |i: usize| rows[i]["timestamp_ns"].as_str().unwrap();
    for (i, row) in rows.iter().enumerate() {
        let m = &row["management"];
        let p = &m["drawdown_control"]["pause"];
        let nav = n(&m["equity"]);
        peak = peak.max(nav.clone());
        let drop = (&peak - &nav) * BigDecimal::from(10000);
        let recovered = drop <= &peak * BigDecimal::from(resume);
        let held = m["position_quantity"] != "0";
        if phase.is_empty() || phase == "RESUMED" {
            if drop >= &peak * BigDecimal::from(trigger) {
                release = i + wait;
                paused = Some(i);
                phase = "PAUSED";
                count = 0;
                (opened, closed, net, repeated, resumed) = (None, None, None, None, None);
                first[0].get_or_insert(i);
            }
        } else if phase == "PAUSED" {
            if i >= release && recovered {
                phase = "RESUMED";
            } else if i >= release && !held {
                phase = "PROBE";
                count = 0;
            }
        } else if rows[i - 1]["action"] == "BUY" {
            assert!(held && count < limit);
            first[1].get_or_insert(i);
            opened = Some(i);
            count += 1;
            initial = Some(n(&rows[i - 1]["management"]["equity"]));
        } else if rows[i - 1]["action"] == "SELL" {
            assert!(!held);
            assert_eq!(rows[i - 1]["trades"][0]["applied_ns"], time(i));
            let pnl = &nav - initial.take().unwrap();
            closed = Some(i);
            if pnl > 0 && recovered {
                phase = "RESUMED";
            } else if pnl < 0 || count == limit {
                phase = "PAUSED";
                release = i + retry;
                paused = Some(i);
                repeated = Some(i);
                first[2].get_or_insert(i);
            } else if pnl > 0 {
                phase = "RECOVERING";
            }
            net = Some(pnl);
        }
        let Some(start) = paused else {
            assert!(p.is_null());
            continue;
        };
        if phase == "RESUMED" {
            resumed.get_or_insert(i);
            first[3].get_or_insert(i);
        }
        let probing = matches!(phase, "PROBE" | "RECOVERING");
        let blocked = phase == "PAUSED";
        if blocked {
            assert_ne!(row["action"], "BUY");
        }
        assert_eq!(
            m["entry_control"]["active_rules"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r == "drawdown-pause"),
            blocked
        );
        assert_eq!(p["phase"], phase, "bar {i}");
        assert_eq!(p["paused_ns"], time(start));
        assert_eq!(
            n(&p["pause_equity"]),
            n(&rows[start]["management"]["equity"])
        );
        assert_eq!(p["remaining_bars"], release.saturating_sub(i).to_string());
        assert_eq!(p["probe_count"], count.to_string());
        assert_eq!(p["probe_size_bps"].as_i64(), probing.then_some(cap));
        assert_eq!(
            p["probe_binding"],
            probing && m["size_control"]["effective_bps"] == cap
        );
        assert_eq!(p["probe_opened_ns"].as_str(), opened.map(time));
        assert_eq!(p["probe_closed_ns"].as_str(), closed.map(time));
        assert_eq!(p["repaused_ns"].as_str(), repeated.map(time));
        assert_eq!(p["resumed_ns"].as_str(), resumed.map(time));
        assert_eq!(p["probe_pnl"].as_str().map(|_| n(&p["probe_pnl"])), net);
    }
    assert!(
        first[0].is_some() && first[1].is_some(),
        "pause/probe {first:?}"
    );
    if risk {
        assert!(first[2].is_some(), "repause {first:?}");
    }
    if restore {
        assert!(first[3].is_some(), "resume {first:?}");
    }
    for (filter, expected) in [
        "DRAWDOWN_PAUSED",
        "DRAWDOWN_PROBE",
        "DRAWDOWN_REPAUSED",
        "DRAWDOWN_RESUMED",
    ]
    .into_iter()
    .zip(first)
    {
        let page = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
        assert_eq!(
            page["items"][0]["timestamp_ns"].as_str(),
            expected.map(time)
        );
    }
}

#[cfg(test)]
fn check_size_control(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
) {
    // 独立用两次空仓权益、成交时刻和冻结步长核对每一轮，不从报告读取拟采用的比例。
    let q = |s: &str| s.parse::<BigDecimal>().unwrap();
    let amount = |v: &Value| analysis::decimal(v).unwrap();
    let step = q(if perpetual { "0.001" } else { "0.00001" });
    let risk = params.get("recovery_r_milli").is_some();
    let stop = params.get("stop_size_bps").is_some() && !risk;
    let restore = params.get("staged_size_restore").is_some();
    let mut restored_ns = None;
    let mut rounds = 0;
    let mut stage: i64 = 0;
    let mut losses = 0;
    let mut exit = None;
    let mut before = None;
    let mut first_reduced = None;
    let mut first_restore = None;
    let mut first_minimum = None;
    for (i, row) in rows.iter().enumerate() {
        let m = &row["management"];
        let state = &m["size_control"];
        let mut restored = false;
        if i > 0 && rows[i - 1]["action"] == "SELL" {
            let sale = &rows[i - 1];
            assert_eq!(sale["trades"][0]["applied_ns"], row["timestamp_ns"]);
            let cash = amount(&m["equity"]);
            let initial = before.take().unwrap();
            exit = sale["reason"].as_str();
            let prev = stage;
            if cash < initial {
                losses += 1;
                if !stop {
                    stage = stage.max(losses.min(2));
                }
            } else {
                losses = 0;
                if cash > initial {
                    stage = if restore { (stage - 1).max(0) } else { 0 };
                }
            }
            restored = stage < prev;
        }
        assert_eq!(state["loss_stage"], stage, "bar {i}");
        assert_eq!(state["consecutive_losses"], losses.to_string());
        assert_eq!(state["restored"], restored);
        if restored {
            first_restore.get_or_insert(i);
            restored_ns = row["timestamp_ns"].as_str();
        }
        assert_eq!(state["restored_ns"].as_str(), restored_ns);
        assert_eq!(
            state["exit_reason"].as_str(),
            if amount(&m["position_quantity"]) == 0 {
                exit
            } else {
                None
            }
        );
        if row["reason"] == "size-reduced-below-minimum" {
            assert!(perpetual && risk && stage == 2);
            assert_eq!(state["effective_bps"], 2000);
            assert_eq!(state["minimum_reason"], "BELOW_STEP");
            assert_eq!(amount(&state["adjusted_quantity"]), q("0"));
            assert!(
                row["action"].is_null() && row["order_id"].is_null() && row["trades"] == json!([])
            );
            assert_eq!(row["conditions"]["no_signal_reason"], "SIZE_BELOW_MINIMUM");
            first_minimum.get_or_insert(i);
        }
        if row["action"] != "BUY" {
            continue;
        }
        assert!(before.is_none());
        let equity = amount(&m["equity"]);
        before = Some(equity.clone());
        let loss_bps = match stage {
            0 => 10000,
            1 => 7500,
            _ if risk => 2000,
            _ => 4000,
        };
        let exit_bps = if (stop || risk) && exit == Some("stop-loss") {
            5000
        } else {
            10000
        };
        let bps: i64 = loss_bps.min(exit_bps);
        assert_eq!(state["effective_bps"], bps, "bar {i}");
        let ratio = BigDecimal::from(bps) * q("0.0001");
        let price = amount(&row["limit_price"]);
        let quantity = amount(&row["trades"][0]["quantity"]);
        assert_eq!(quantity, amount(&row["order_quantity"]));
        assert_eq!(quantity, amount(&state["adjusted_quantity"]));
        assert_eq!(row["trades"][0]["applied_ns"], rows[i + 1]["timestamp_ns"]);
        let original = amount(&state["original_quantity"]);
        if bps < 10000 {
            assert!(quantity < original);
            first_reduced.get_or_insert(i);
        }
        if stop {
            assert_eq!(original, q("0.003"));
            assert_eq!(
                quantity,
                if bps == 10000 {
                    q("0.003")
                } else if perpetual {
                    q("0.001")
                } else {
                    q("0.0015")
                }
            );
        } else {
            let budget = if risk {
                &equity * q("0.0001")
            } else if restore {
                &equity * q("0.2")
            } else {
                q("200")
            };
            let adjusted = &budget * ratio;
            assert_eq!(amount(&state["original_budget"]), budget);
            assert_eq!(amount(&state["adjusted_budget"]), adjusted);
            let basis = if risk {
                assert_eq!(amount(&m["risk_budget"]), adjusted);
                assert!(&quantity * &price <= &equity * q("0.2"));
                &price * q("0.0005")
            } else {
                assert_eq!(amount(&m["target_notional"]), adjusted);
                price
            };
            assert!(&quantity * &basis <= adjusted && (&quantity + &step) * &basis > adjusted);
        }
        crate::http::assert_signal_row(row);
        rounds += 1;
    }
    assert!(rounds >= 2 && before.is_none());
    if stop || restore {
        assert_eq!(rows[8]["reason"], "stop-loss");
        assert_eq!(first_reduced, Some(13));
        assert!(rows.iter().all(|r| r["management"]["reentry"].is_null()));
    } else if risk {
        assert_eq!(rows[8]["reason"], "stop-loss");
        assert_eq!(
            rows[19]["management"]["reentry"]["released_ns"],
            rows[19]["timestamp_ns"]
        );
        assert_eq!(first_reduced, Some(if perpetual { 27 } else { 24 }));
        assert_eq!(first_minimum.is_some(), perpetual);
    } else {
        assert!(rows.iter().any(|r|r["action"]=="BUY" && r["management"]["size_control"]["loss_stage"]==2));
    }
    if restore {
        assert_eq!(first_restore, Some(27));
    }
    assert!(first_reduced.is_some());
    for (filter, index) in [
        ("SIZE_REDUCED", first_reduced),
        ("SIZE_RESTORED", first_restore),
        ("SIZE_BELOW_MINIMUM", first_minimum),
    ] {
        let Some(i) = index else { continue };
        let page = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
        assert_eq!(page["items"][0]["timestamp_ns"], rows[i]["timestamp_ns"]);
    }
}

#[cfg(test)]
fn check_reentry(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
) {
    use analysis::decimal as amount;
    // 两份官方 12 月 3 日起始分钟序列，逐根核对首轮意图、实际成交、解禁与下一次开仓。
    let recovery = params.get("recovery_r_milli").is_some();
    let pullback = params.get("pullback_bps").is_some();
    let confirm = params.get("rearm_after_time").is_some();
    let (buy, sell, release, next, cause) = if recovery {
        (6, 8, 19, if perpetual { 27 } else { 24 }, "stop-loss")
    } else if pullback {
        (1, 4, 9, if perpetual { 11 } else { 10 }, "take-profit")
    } else if confirm {
        (2, 4, 7, if perpetual { 12 } else { 11 }, "max-holding")
    } else {
        (1, 3, 7, 7, "take-profit")
    };
    let state = |i: usize| &rows[i]["management"]["reentry"];
    let flat = sell + 1;
    assert_eq!(rows[buy]["action"], "BUY");
    assert_eq!(rows[sell]["reason"], cause);
    assert!(state(sell).is_null());
    let sale = &rows[sell]["trades"][0];
    assert_eq!(sale["applied_ns"], rows[flat]["timestamp_ns"]);
    assert_eq!(state(flat)["exit_reason"], cause);
    assert_eq!(state(flat)["exit_ns"], sale["applied_ns"]);
    let price = amount(&sale["price"]).unwrap();
    assert_eq!(amount(&state(flat)["exit_price"]).unwrap(), price);
    assert_eq!(
        state(flat)["cooldown_remaining"],
        if !recovery && !pullback && !confirm {
            "2"
        } else {
            "1"
        }
    );
    for i in flat..release {
        assert!(state(i)["released_ns"].is_null() && !state(i)["blocked_reason"].is_null());
    }
    if recovery || pullback {
        let q = |v: &str| v.parse::<BigDecimal>().unwrap();
        let (key, line) = if recovery {
            let initial = amount(&rows[buy]["trades"][0]["price"]).unwrap();
            ("recovery_price", price + initial * q("0.0005") * q("0.5"))
        } else {
            ("pullback_price", price * q("0.9996"))
        };
        assert_eq!(amount(&state(flat)[key]).unwrap(), line);
        assert_eq!(
            rows[flat + 2]["conditions"]["no_signal_reason"],
            if recovery {
                "REENTRY_RECOVERY"
            } else {
                "REENTRY_PULLBACK"
            }
        );
        assert_eq!(
            state(release)["price_confirmed_ns"],
            rows[release]["timestamp_ns"]
        );
        let mut streak = 0;
        for row in &rows[flat..=release] {
            let close = amount(&row["management"]["close"]).unwrap();
            let hit = if recovery {
                close >= line
            } else {
                close <= line
            };
            streak = if hit { streak + 1 } else { 0 };
            assert_eq!(
                row["management"]["reentry"]["confirmed_bars"],
                streak.to_string()
            );
        }
    }
    if confirm {
        assert_eq!(rows[flat]["conditions"]["waiting_for_reset"], true);
        assert_eq!(rows[flat + 1]["conditions"]["waiting_for_reset"], false);
        assert_eq!(rows[next]["conditions"]["entry"]["confirmed_bars"], 2);
    }
    assert_eq!(state(release)["released_ns"], rows[release]["timestamp_ns"]);
    assert!(rows[flat..next].iter().all(|r| r["order_id"].is_null()));
    assert_eq!(rows[next]["action"], "BUY");
    assert_eq!(rows[next]["order_status"], "FILLED");
    let applied = &rows[next]["trades"][0]["applied_ns"];
    let entered = rows
        .iter()
        .position(|r| r["timestamp_ns"] == *applied)
        .unwrap();
    assert!(entered > next && entered < 1440 && state(entered).is_null());
    assert_eq!(
        rows[entered]["management"]["entry_control"]["daily_entries"],
        "2"
    );
    crate::http::assert_signal_row(&rows[flat]);
    let page = signals::rows(
        members,
        stats,
        flat..release + 1,
        signals::Projection::Detail,
    )
    .unwrap();
    assert_eq!(page, rows[flat..=release]);
    for (filter, i) in [("REENTRY_BLOCKED", flat), ("REENTRY_RELEASED", release)] {
        let page = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
        assert_eq!(page["items"][0]["timestamp_ns"], rows[i]["timestamp_ns"]);
    }
}

#[cfg(test)]
fn check_time_exit(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
) {
    use analysis::decimal as amount;
    // 12 月 3 日官方分钟柱。第 2 根发单，第 3 根成交可见，收盘依次在第 4、5、8 根达到 1、2、3R。
    let time = |i: usize| &rows[i]["management"]["time_exit"];
    let q = |v: &str| v.parse::<BigDecimal>().unwrap();
    let cost = amount(&rows[1]["trades"][0]["price"]).unwrap();
    let gap = &cost * q("0.0006");
    assert_eq!(rows[1]["action"], "BUY");
    assert!(time(1).is_null());
    assert_eq!(time(2)["held_bars"], 0);
    for (multiple, at) in [(1, 3), (2, 4), (3, 7)] {
        let price = &cost + &gap * BigDecimal::from(multiple);
        assert!(
            rows[2..at]
                .iter()
                .all(|r| amount(&r["management"]["close"]).unwrap() < price)
        );
        assert!(amount(&rows[at]["management"]["close"]).unwrap() >= price);
    }
    let partial = params.get("partial_timeout_bars").is_some();
    let (exit, reason, filter) = if partial {
        assert_eq!(rows[4]["reason"], "partial-take-profit");
        assert!(time(4)["partial"][0]["started_ns"].is_null());
        assert_eq!(time(5)["partial"][0]["started_ns"], rows[5]["timestamp_ns"]);
        assert_eq!(rows[7]["reason"], "partial-take-profit-2");
        assert!(time(7)["partial"][1]["remaining_bars"].is_null());
        assert_eq!(time(8)["partial"][1]["started_ns"], rows[8]["timestamp_ns"]);
        assert_eq!(time(9)["partial"][0]["remaining_bars"], "1");
        assert_eq!(time(9)["partial"][1]["remaining_bars"], "0");
        assert_eq!(
            amount(&rows[9]["order_quantity"]).unwrap(),
            q(if perpetual { "0.001" } else { "0.00102" })
        );
        (9, "partial-timeout", "PARTIAL_TIMEOUT")
    } else if params.get("stagnation_bars").is_some() {
        assert!(time(3)["stagnation"]["started_ns"].is_null());
        assert_eq!(time(4)["stagnation"]["started_ns"], rows[4]["timestamp_ns"]);
        assert_eq!(time(6)["stagnation"]["elapsed_bars"], "1");
        assert_eq!(time(7)["stagnation"]["elapsed_bars"], "0");
        assert_eq!(time(9)["last_high_ns"], rows[7]["timestamp_ns"]);
        assert_eq!(time(9)["stagnation"]["elapsed_bars"], "2");
        (9, "profit-stagnation", "PROFIT_STAGNATION")
    } else if params.get("second_progress_check_bars").is_some() {
        assert_eq!(
            time(6)["progress"][0]["reached_ns"],
            rows[3]["timestamp_ns"]
        );
        assert!(time(6)["progress"][0]["remaining_bars"].is_null());
        assert_eq!(time(6)["progress"][1]["remaining_bars"], "0");
        assert!(time(6)["progress"][1]["reached_ns"].is_null());
        (6, "progress-timeout", "PROGRESS_TIMEOUT")
    } else {
        assert_eq!(time(3)["progress"][0]["remaining_bars"], "1");
        assert_eq!(time(4)["progress"][0]["remaining_bars"], "0");
        assert!(time(4)["progress"][0]["reached_ns"].is_null());
        (4, "progress-timeout", "PROGRESS_TIMEOUT")
    };
    assert!(time(exit - 1)["due_reason"].is_null());
    assert_eq!(time(exit)["due_reason"], reason);
    assert_eq!(time(exit)["max_holding_remaining"], (32 - exit).to_string());
    let sale = &rows[exit];
    assert_eq!(sale["reason"], reason);
    assert_eq!(
        sale["trades"][0]["applied_ns"],
        rows[exit + 1]["timestamp_ns"]
    );
    assert!(time(exit + 1).is_null());
    crate::http::assert_signal_row(sale);
    let page = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
    assert_eq!(page["items"][0]["timestamp_ns"], sale["timestamp_ns"]);
    let report = analysis::analyze(test_projection(), members, stats, 0, 1).unwrap();
    let legs = &report["items"][0]["attribution"];
    assert_eq!(legs["risk"]["time_exit"], *time(exit));
    assert_eq!(legs["exit"]["time_trigger_ns"], sale["timestamp_ns"]);
    assert_eq!(
        legs["partial_exits"].as_array().unwrap().len(),
        if partial { 2 } else { 0 }
    );
    assert!(legs["exit"]["trigger_price"].is_null() && legs["exit"]["trigger_r"].is_null());
    let round = |n: BigDecimal| n.with_scale_round(12, RoundingMode::HalfEven);
    let fill = amount(&sale["trades"][0]["price"]).unwrap();
    assert_eq!(
        amount(&legs["exit"]["fill_r"]).unwrap(),
        round((fill - cost) / &gap)
    );
    let risk = gap * amount(&rows[1]["trades"][0]["quantity"]).unwrap();
    assert_eq!(
        amount(&legs["risk"]["risk_multiple"]).unwrap(),
        round(amount(&legs["pnl_after_funding"]).unwrap() / risk)
    );
}

#[cfg(test)]
fn check_profit_protection(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
) {
    use analysis::decimal as amount;
    let q = |s: &str| s.parse::<BigDecimal>().unwrap();
    let staged = params.get("second_profit_lock_r_milli").is_some();
    let fixed = params.get("profit_lock_trigger_r_milli").is_some();
    let ratio = params.get("trailing_giveback_bps").is_some();
    let entry = if fixed { 3 } else { 1 };
    let exit = if staged { 9 } else { 8 };
    let buy = &rows[entry];
    assert_eq!(buy["action"], "BUY");
    let cost = amount(&buy["trades"][0]["price"]).unwrap();
    let gap = &cost * if fixed { q("0.0003") } else { q("0.0006") };
    let sale = &rows[exit];
    let state = &sale["management"];
    let peak = amount(&rows[7]["management"]["close"]).unwrap();
    let close = amount(&state["close"]).unwrap();
    let high = &peak - &cost;
    let lost = &peak - close.max(cost.clone());
    let progress = &state["risk_progress"];
    let round = |value: BigDecimal| value.with_scale_round(12, RoundingMode::HalfEven);
    assert_eq!(amount(&progress["initial_risk_distance"]).unwrap(), gap);
    assert_eq!(
        amount(&progress["giveback_r"]).unwrap(),
        round(&lost / &gap)
    );
    assert_eq!(
        amount(&progress["giveback_rate"]).unwrap(),
        round(&lost / &high)
    );
    assert_eq!(rows[7]["management"]["risk_progress"]["giveback_r"], "0");
    let (reason, filter, line) = if fixed || staged {
        let lock = &state["profit_lock"];
        assert_eq!(rows[4]["management"]["profit_lock"], Value::Null);
        assert_eq!(lock["first_activated_ns"], rows[5]["timestamp_ns"]);
        assert_eq!(rows[5]["management"]["profit_lock"]["stage"], 1);
        assert_eq!(
            amount(&rows[5]["management"]["profit_lock"]["stop"]).unwrap(),
            &cost + &gap * q("0.5")
        );
        if staged {
            assert_eq!(rows[4]["reason"], "partial-take-profit");
            assert_eq!(rows[7]["reason"], "partial-take-profit-2");
            assert_eq!(rows[7]["management"]["profit_lock"]["stage"], 1);
            assert_eq!(lock["stage"], 2);
            assert_eq!(lock["second_activated_ns"], rows[8]["timestamp_ns"]);
            assert_eq!(amount(&state["breakeven_stop"]).unwrap(), cost);
            assert_eq!(
                amount(&sale["order_quantity"]).unwrap(),
                q(if perpetual { "0.001" } else { "0.00102" })
            );
        } else {
            assert!(lock["second_activated_ns"].is_null());
        }
        let line = &cost + &gap * if staged { q("1.5") } else { q("0.5") };
        assert_eq!(amount(&lock["stop"]).unwrap(), line);
        ("profit-lock", "PROFIT_LOCK", line)
    } else {
        assert!(rows[3]["management"]["trailing_stop"].is_null());
        assert!(rows[4]["management"]["trailing_stop"].is_string());
        if ratio {
            (
                "profit-giveback",
                "PROFIT_GIVEBACK",
                &peak - &high * q("0.4"),
            )
        } else {
            ("trailing-stop", "TRAILING_STOP", &peak - &gap)
        }
    };
    assert_eq!(sale["reason"], reason);
    assert_eq!(amount(&state["effective_stop"]).unwrap(), line);
    assert_eq!(
        sale["trades"][0]["applied_ns"],
        rows[exit + 1]["timestamp_ns"]
    );
    assert!(rows[exit + 1]["management"]["profit_lock"].is_null());
    assert!(rows[exit + 1]["management"]["risk_progress"].is_null());
    crate::http::assert_signal_row(sale);
    let page = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
    assert_eq!(page["items"][0]["timestamp_ns"], sale["timestamp_ns"]);
    let report = analysis::analyze(test_projection(), members, stats, 0, 1).unwrap();
    let legs = &report["items"][0]["attribution"];
    assert_eq!(legs["risk"]["profit_lock"], state["profit_lock"]);
    assert_eq!(legs["risk"]["risk_progress"], *progress);
    assert_eq!(
        legs["partial_exits"].as_array().unwrap().len(),
        if staged { 2 } else { 0 }
    );
    assert_eq!(amount(&legs["exit"]["trigger_price"]).unwrap(), line);
    assert_eq!(
        amount(&legs["exit"]["trigger_r"]).unwrap(),
        round((&line - &cost) / &gap)
    );
    assert_eq!(
        amount(&legs["exit"]["fill_r"]).unwrap(),
        round((amount(&sale["trades"][0]["price"]).unwrap() - &cost) / &gap)
    );
    let net = amount(&legs["pnl_after_funding"]).unwrap();
    let risk = &gap * amount(&buy["trades"][0]["quantity"]).unwrap();
    assert_eq!(
        amount(&legs["risk"]["risk_multiple"]).unwrap(),
        round(net / risk)
    );
}

#[cfg(test)]
fn check_risk_reward(rows: &[Value], members: &[Member], stats: &Value, atr: bool) {
    use analysis::decimal as amount;
    let q = |s: &str| s.parse::<BigDecimal>().unwrap();
    let (entry, exit, multiple) = if atr { (15, 20, "1.5") } else { (1, 5, "3") };
    let buy = &rows[entry];
    let sale = &rows[exit];
    assert_eq!(buy["action"], "BUY");
    assert!(buy["management"]["risk_progress"].is_null());
    let cost = amount(&buy["trades"][0]["price"]).unwrap();
    let gap = if atr {
        assert!(rows[..14].iter().all(|row| row["factors"]["atr"].is_null()));
        assert_ne!(buy["factors"]["atr"], sale["factors"]["atr"]);
        amount(&buy["factors"]["atr"]).unwrap()
    } else {
        &cost * q("0.0005")
    };
    let target = &cost + &gap * q(multiple);
    let mut high = q("0");
    let mut low = q("0");
    for (i, row) in rows.iter().enumerate().take(exit + 1).skip(entry + 1) {
        let state = &row["management"];
        let progress = &state["risk_progress"];
        assert_eq!(amount(&progress["initial_risk_distance"]).unwrap(), gap);
        assert_eq!(amount(&state["take_profit"]).unwrap(), target);
        assert_eq!(amount(&state["stop_loss"]).unwrap(), &cost - &gap);
        let close = amount(&state["close"]).unwrap();
        assert_eq!(close >= target, i == exit);
        let current = ((close - &cost) / &gap).with_scale_round(12, RoundingMode::HalfEven);
        high = high.max(current.clone());
        low = low.min(current.clone());
        for (key, expected) in [
            ("current_r", &current),
            ("max_favorable_r", &high),
            ("max_adverse_r", &low),
        ] {
            assert_eq!(&amount(&progress[key]).unwrap(), expected);
        }
    }
    assert_eq!(sale["reason"], "take-profit");
    assert_eq!(sale["trades"][0]["quantity"], buy["trades"][0]["quantity"]);
    assert_eq!(
        sale["trades"][0]["applied_ns"],
        rows[exit + 1]["timestamp_ns"]
    );
    assert!(rows[exit + 1]["management"]["risk_progress"].is_null());
    crate::http::assert_signal_row(sale);
    let report = analysis::analyze(test_projection(), members, stats, 0, 1).unwrap();
    let legs = &report["items"][0]["attribution"];
    assert_eq!(
        legs["risk"]["risk_progress"],
        sale["management"]["risk_progress"]
    );
    assert_eq!(legs["exit"]["trigger_r"], multiple);
    assert_eq!(amount(&legs["exit"]["trigger_price"]).unwrap(), target);
    let realized = (amount(&sale["trades"][0]["price"]).unwrap() - &cost) / &gap;
    assert_eq!(
        amount(&legs["exit"]["fill_r"]).unwrap(),
        realized.with_scale_round(12, RoundingMode::HalfEven)
    );
    let net = amount(&legs["pnl_after_funding"]).unwrap();
    let risk = &gap * amount(&buy["trades"][0]["quantity"]).unwrap();
    assert_eq!(
        amount(&legs["risk"]["risk_multiple"]).unwrap(),
        (net / risk).with_scale_round(12, RoundingMode::HalfEven)
    );
}

#[cfg(test)]
fn check_partial_exit(
    rows: &[Value],
    members: &[Member],
    stats: &Value,
    params: &Value,
    perpetual: bool,
) {
    let trace = Trace::read(members, stats, &report_manager()).unwrap();
    let details = analysis::analyze(test_projection(), members, stats, 0, 10).unwrap();
    assert_eq!(
        trace.risk["overall"]["closed_count"],
        stats["closed_cycles"]
    );
    assert!(trace.compare(&trace).unwrap()["partial_exit_ns"].is_null());
    if params.get("close_at_ns").is_some() {
        let original = if perpetual { "0.002" } else { "0.003" };
        let first = &rows[4311];
        assert_eq!(first["reason"], "partial-take-profit");
        assert_eq!(first["order_status"], "CANCELLED");
        assert_eq!(rows[4318]["reason"], "partial-exit-cancel");
        let last = &rows[4319];
        assert_eq!(last["reason"], "signal-exit");
        assert_eq!(last["order_status"], "EXPIRED");
        assert_eq!(
            amount(&last["order_quantity"]).unwrap(),
            original.parse::<BigDecimal>().unwrap()
        );
        assert_eq!(details["open_position"]["quantity"], original);
        assert_eq!(
            details["open_position"]["detail"]["partial_exits"],
            json!([])
        );
        assert_eq!(trace.risk["partial_exit_count"], "0");
        return;
    }
    let first = &rows[3];
    let q = |s: &str| s.parse::<BigDecimal>().unwrap();
    let risk_ladder = params.get("second_partial_take_profit_r_milli").is_some();
    let staged = params.get("second_partial_take_profit_bps").is_some() || risk_ladder;
    let by_price = params.get("breakeven_trigger_r_milli").is_some();
    let jump = params["second_partial_take_profit_bps"]["integer"] == 9;
    let cancel_second = params["sell_offset_bps"]["integer"] == 4;
    // 独立按冻结手数核算。第二档基于初仓的 70%，不是第一档余量的 35%。
    let (initial, sell, rest) = match (perpetual, staged, jump) {
        (true, _, true) => ("0.003", "0.002", "0.001"),
        (true, _, false) => ("0.003", "0.001", "0.002"),
        (false, _, true) => ("0.00338", "0.00236", "0.00102"),
        (false, true, false) => ("0.00338", "0.00118", "0.00220"),
        (false, false, false) => ("0.00338", "0.00169", "0.00169"),
    };
    assert_eq!(
        first["reason"],
        if jump {
            "partial-take-profit-2"
        } else {
            "partial-take-profit"
        }
    );
    assert_eq!(amount(&first["order_quantity"]).unwrap(), q(sell));
    assert_eq!(
        amount(&first["management"]["position_quantity"]).unwrap(),
        q(initial)
    );
    let breakeven = &first["management"]["breakeven_stop"];
    if by_price {
        assert_eq!(
            amount(breakeven).unwrap(),
            amount(&first["management"]["average_cost"]).unwrap()
        );
    } else {
        assert!(breakeven.is_null());
    }
    assert!(first["management"]["trailing_stop"].is_null());
    if !perpetual {
        assert_eq!(amount(&first["target_quantity"]).unwrap(), q(rest));
    }
    crate::http::assert_signal_row(first);
    let page = signals::report(
        test_projection(),
        members,
        stats,
        "PARTIAL_TAKE_PROFIT",
        0,
        1,
    )
    .unwrap();
    assert_eq!(page["items"][0], *first);
    if params["sell_offset_bps"]["integer"] == 10 {
        assert_eq!(first["lifecycle"]["terminal_reason"], "partial-exit-cancel");
        assert_eq!(first["order_status"], "CANCELLED");
        assert_eq!(rows[4]["reason"], "partial-pending");
        assert_eq!(rows[5]["reason"], "partial-exit-cancel");
        assert_eq!(rows[6]["reason"], "take-profit");
        assert_eq!(amount(&rows[6]["order_quantity"]).unwrap(), q(initial));
        assert!(rows[6]["management"]["partial_exit"]["stages"][0]["filled_ns"].is_null());
        let cancel = signals::report(
            test_projection(),
            members,
            stats,
            "PARTIAL_EXIT_CANCEL",
            0,
            1,
        )
        .unwrap();
        assert_eq!(cancel["items"][0], *first);
        return;
    }
    let trailing = params.get("trailing_after_partial").is_some() || by_price;
    let state = &rows[4]["management"];
    let stages = &state["partial_exit"]["stages"];
    assert_eq!(array(stages).unwrap().len(), if staged { 2 } else { 1 });
    assert_eq!(stages[0]["filled_ns"], rows[4]["timestamp_ns"]);
    assert_eq!(
        amount(&state["partial_exit"]["reduced_quantity"]).unwrap(),
        q(sell)
    );
    assert_eq!(amount(&state["position_quantity"]).unwrap(), q(rest));
    assert_eq!(state["entry_control"]["daily_entries"], "1");
    assert_eq!(state["held_bars"], 2);
    assert_eq!(state["cooldown_remaining"], "0");
    assert_eq!(
        amount(&state["breakeven_stop"]).unwrap(),
        amount(&state["average_cost"]).unwrap()
    );
    // 两档由同一笔成交完成时，保本和第二档的移动保护在同一根收盘可见。
    let trailing_at = if staged && !jump && !by_price { 5 } else { 4 };
    assert_eq!(
        state["trailing_stop"].is_string(),
        trailing && trailing_at == 4
    );
    let mut trades = vec![(1, initial), (3, sell)];
    let mut tail = rest;
    if staged {
        let second = &rows[if jump { 3 } else { 4 }];
        assert_eq!(second["reason"], "partial-take-profit-2");
        assert_eq!(stages[1]["cumulative_close_bps"], "7000");
        let page = signals::report(
            test_projection(),
            members,
            stats,
            "SECOND_PARTIAL_TAKE_PROFIT",
            0,
            1,
        )
        .unwrap();
        assert_eq!(page["items"][0], *second);
        let next = &rows[5]["management"];
        if jump {
            assert_eq!(stages[1]["filled_ns"], rows[4]["timestamp_ns"]);
        } else {
            assert!(stages[1]["filled_ns"].is_null());
            assert_eq!(amount(&second["order_quantity"]).unwrap(), q(sell));
            if cancel_second {
                assert_eq!(second["order_status"], "CANCELLED");
                assert_eq!(rows[5]["reason"], "partial-exit-cancel");
                assert!(rows[6]["management"]["partial_exit"]["stages"][1]["filled_ns"].is_null());
                assert_eq!(
                    second["lifecycle"]["terminal_reason"],
                    "partial-exit-cancel"
                );
            } else {
                trades.push((4, sell));
                tail = if perpetual { "0.001" } else { "0.00102" };
                assert_eq!(
                    next["partial_exit"]["stages"][1]["filled_ns"],
                    rows[5]["timestamp_ns"]
                );
                assert_eq!(amount(&next["position_quantity"]).unwrap(), q(tail));
                assert_eq!(next["trailing_stop"].is_string(), trailing);
                assert_eq!(next["held_bars"], 3);
                assert_eq!(next["entry_control"]["daily_entries"], "1");
                assert_eq!(next["cooldown_remaining"], "0");
            }
        }
    }
    let at = if trailing {
        8
    } else if cancel_second {
        6
    } else {
        5
    };
    let final_exit = &rows[at];
    assert_eq!(
        final_exit["reason"],
        if trailing {
            "trailing-stop"
        } else {
            "take-profit"
        }
    );
    assert_eq!(amount(&final_exit["order_quantity"]).unwrap(), q(tail));
    assert_eq!(rows[at + 1]["reason"], "cooldown");
    let cycle = &details["items"][0];
    assert_eq!(cycle["fill_count"], (trades.len() + 1).to_string());
    let legs = &cycle["attribution"];
    let partials = array(&legs["partial_exits"]).unwrap();
    assert_eq!(partials.len(), trades.len() - 1);
    for (leg, (i, _)) in partials.iter().zip(&trades[1..]) {
        assert_eq!(leg["trade"], rows[*i]["trades"][0]);
        assert_eq!(leg["signal"]["reason"], rows[*i]["reason"]);
    }
    assert_eq!(legs["exit"]["trade"], final_exit["trades"][0]);
    if risk_ladder {
        use analysis::decimal as amount;
        let cost = amount(&legs["entry"]["trade"]["price"]).unwrap();
        let distance = &cost * q("0.0006");
        for (index, r) in ["1", "2"].iter().enumerate() {
            let leg = &partials[index];
            assert_eq!(leg["trigger_r"], *r);
            assert_eq!(leg["trigger_price"], stages[index]["trigger_price"]);
            assert_eq!(
                amount(&leg["trigger_price"]).unwrap(),
                &cost + &distance * q(r)
            );
            assert_eq!(
                amount(&leg["fill_r"]).unwrap(),
                ((amount(&leg["trade"]["price"]).unwrap() - &cost) / &distance)
                    .with_scale_round(12, RoundingMode::HalfEven)
            );
        }
        let progress = &legs["risk"]["risk_progress"];
        assert_eq!(
            amount(&progress["initial_risk_distance"]).unwrap(),
            distance
        );
        assert_eq!(progress, &final_exit["management"]["risk_progress"]);
        if !trailing {
            assert_eq!(legs["exit"]["trigger_r"], "2.75");
        }
    }
    assert_eq!(
        legs["risk"]["breakeven_activated_ns"],
        rows[if by_price { 3 } else { 4 }]["timestamp_ns"]
    );
    let value = |i: usize| amount(&rows[i]["trades"][0]["price"]).unwrap();
    if trailing {
        assert_eq!(
            legs["risk"]["trailing_activated_ns"],
            rows[trailing_at]["timestamp_ns"]
        );
    }
    trades.push((at, tail));
    let mut gross = q("0");
    let mut fees = q("0");
    for (i, size) in trades {
        assert_eq!(amount(&rows[i]["trades"][0]["quantity"]).unwrap(), q(size));
        gross += value(i) * if i == 1 { -q(size) } else { q(size) };
        let charged = &rows[i]["trades"][0]["fees"];
        if perpetual {
            let fee =
                (value(i) * q(size) * q("0.0005")).with_scale_round(8, RoundingMode::HalfEven);
            assert_eq!(amount(&charged["USDT"]).unwrap(), fee);
            fees += fee;
        } else {
            assert_eq!(charged, &json!({}));
        }
    }
    assert_eq!(amount(&cycle["gross_pnl"]).unwrap(), gross);
    assert_eq!(amount(&cycle["fees"]).unwrap(), fees);
    assert_eq!(amount(&legs["pnl_after_funding"]).unwrap(), gross - fees);
    let fills = rows
        .iter()
        .filter(|r| {
            matches!(
                r["reason"].as_str(),
                Some("partial-take-profit" | "partial-take-profit-2")
            ) && r["order_status"] == "FILLED"
        })
        .count();
    assert_eq!(trace.risk["partial_exit_count"], fills.to_string());
    let partial = analysis::position_report(test_projection(), members, stats, 1, 1).unwrap();
    assert_eq!(partial["items"][0]["cycle"], "1");
    assert_eq!(
        amount(&partial["items"][0]["after_quantity"]).unwrap(),
        q(rest)
    );
}

#[cfg(test)]
fn check_entry_control(rows: &[Value], members: &[Member], stats: &Value, params: &Value) {
    let trace = Trace::read(members, stats, &report_manager()).unwrap();
    let details = analysis::analyze(test_projection(), members, stats, 0, 10).unwrap();
    let closed = array(&details["items"]).unwrap();
    let session = params.get("entry_start_minute").is_some();
    let mut streak = 0;
    let mut exits = 0;
    let mut daily = 0;
    let mut blocked = 0;
    let mut resumes = 0;
    let mut paused = false;
    let mut release = 0;
    let mut day_open = amount(&stats["initial_equity"]).unwrap();
    let mut peak = day_open.clone();
    for (i, row) in rows.iter().enumerate() {
        let state = &row["management"];
        let control = &state["entry_control"];
        let minute = (i + 1) % 1440;
        let equity = amount(&state["equity"]).unwrap();
        if minute == 0 {
            daily = 0;
            day_open = equity.clone();
            peak = equity.clone();
        }
        peak = peak.max(equity);
        assert_eq!(amount(&control["day_open_equity"]).unwrap(), day_open);
        assert_eq!(amount(&control["day_high_equity"]).unwrap(), peak);
        if i > 0 {
            let prev = &rows[i - 1];
            if prev["order_status"] == "FILLED" {
                assert_eq!(prev["trades"][0]["applied_ns"], row["timestamp_ns"]);
                if prev["action"] == "BUY" {
                    daily += 1;
                    assert_eq!(daily, 1);
                } else {
                    let net = amount(&closed[exits]["attribution"]["pnl_after_funding"]).unwrap();
                    streak = if net < 0 { streak + 1 } else { 0 };
                    if session && streak >= 2 {
                        release = i + 120;
                    }
                    exits += 1;
                }
            }
        }
        assert_eq!(control["daily_entries"], daily.to_string());
        assert_eq!(control["consecutive_losses"], streak.to_string());
        assert_eq!(
            control["loss_cooldown_remaining"],
            release.saturating_sub(i).to_string()
        );
        let outside = session && (120..1320).contains(&minute);
        let active = daily == 1 || outside || i < release;
        assert_eq!(control["paused_since_ns"].is_string(), active);
        assert_eq!(control["resumed"], paused && !active);
        resumes += usize::from(paused && !active);
        paused = active;
        if row["action"] == "BUY" {
            assert!(!active);
        }
        if control["blocked"] == true {
            assert!(active && row["action"].is_null() && row["order_id"].is_null());
            assert_eq!(row["conditions"]["entry"]["triggered"], true);
            assert_eq!(row["conditions"]["no_signal_reason"], "ENTRY_BLOCKED");
            if blocked == 0 {
                crate::http::assert_signal_row(row);
            }
            blocked += 1;
        }
    }
    assert!(blocked > 0 && resumes > 0);
    assert_eq!(exits, closed.len());
    let totals = &trace.risk["entry_control"];
    assert_eq!(totals["blocked_entries"], blocked.to_string());
    assert_eq!(totals["resumptions"], resumes.to_string());
    assert!(trace.compare(&trace).unwrap()["entry_control_ns"].is_null());
    for (filter, total) in [("ENTRY_BLOCKED", blocked), ("ENTRY_RESUMED", resumes)] {
        let report = signals::report(test_projection(), members, stats, filter, 0, 1).unwrap();
        assert_eq!(report["total"], total.to_string());
    }
}

#[cfg(test)]
fn check_daily(members: &[Member], stats: &Value, days: usize, size: &str, change: &str) {
    let first = daily::report(members, stats, 0, 1).unwrap();
    let tail = daily::report(members, stats, 1, days).unwrap();
    assert_eq!(first["summary"], tail["summary"]);
    assert_eq!(first["total"], days.to_string());
    let summary = &first["summary"];
    assert_eq!(summary["return_rate"], change);
    assert_eq!(summary["net_pnl"], stats["net_pnl"]);
    assert_eq!(
        summary["benchmark_final_equity"],
        stats["benchmark"]["final_equity"]
    );
    assert_eq!(summary["partial_day"], false);
    assert_eq!(array(&first["items"]).unwrap().len(), 1);
    assert_eq!(array(&tail["items"]).unwrap().len(), days - 1);
    if days != 3 {
        return;
    }
    // 12 月 3 至 5 日。现货首开 58934.83，日末 52853.16、45500、43078.71；
    // 第一天七次往返和末笔买入后保持仓位。永续首开 58900.20，日末 MARK
    // 52828.6、45464.4、43072.4。开仓费 0.05890020，逐槽取八位后累计
    // 资金费 -0.00077392、-0.01737290、-0.02216988。
    let (nav, held, excess) = match size {
        "0.002" => (
            ["1000.00000000", "1000.48360000", "999.70851423"],
            ["987.79712588", "973.05212690", "968.26332992"],
            "0.03144518",
        ),
        "0.003" => (
            ["2460.20948000", "2438.15000000", "2430.88613000"],
            ["2482.00499000", "2459.94551000", "2452.68164000"],
            "-0.00871733",
        ),
        "0.004" => (
            ["2446.86264000", "2417.45000000", "2407.76484000"],
            ["2475.92332000", "2446.51068000", "2436.82552000"],
            "-0.01162310",
        ),
        _ => unreachable!(),
    };
    assert_eq!(summary["excess_return"], excess);
    let mut before = &stats["initial_equity"];
    let mut baseline = before;
    let mut start = &stats["start_ns"];
    for (index, day) in array(&first["items"])
        .unwrap()
        .iter()
        .chain(array(&tail["items"]).unwrap())
        .enumerate()
    {
        assert_eq!(day["start_ns"], *start);
        assert_eq!(day["partial_day"], false);
        assert_eq!(day["bar_count"], "1440");
        assert_eq!(day["initial_equity"], *before);
        assert_eq!(day["benchmark_initial_equity"], *baseline);
        assert_eq!(day["final_equity"], nav[index]);
        assert_eq!(day["benchmark_final_equity"], held[index]);
        assert_eq!(
            amount(&day["return_rate"]).unwrap() - amount(&day["benchmark_return"]).unwrap(),
            amount(&day["excess_return"]).unwrap()
        );
        before = &day["final_equity"];
        baseline = &day["benchmark_final_equity"];
        start = &day["end_ns"];
    }
    assert_eq!(*start, stats["end_ns"]);
}

#[cfg(test)]
pub(crate) fn check_minute_report(
    payload: &Value,
    input: &Value,
    perpetual: bool,
    days: usize,
    size: &str,
) -> (CurveRisk, Trace) {
    // 期初分别为 1000 和 2500.25。手算 (期末权益 - 期初权益) / 期初权益，半偶至八位。
    let (equity, quantity, change) = match (perpetual, size) {
        (true, "0.002") => ("999.70851423", "0.002", "-0.00029149"),
        (false, "0.003") => ("2430.88613000", "0.00300", "-0.02774277"),
        (false, "0.004") => ("2407.76484000", "0.00400", "-0.03699036"),
        _ => panic!("未登记这个样本的成交与权益预期"),
    };
    let (prices, n) = if perpetual {
        (["45200.00", "45100.00"], 2)
    } else {
        (["59900.00", "59000.00"], 15)
    };
    let count = days * 1440;
    let (signals, members, mut stats) = check_signal_page(payload, input, perpetual, days);
    assert_eq!(stats["final_equity"], equity);
    assert_eq!(stats["trade_count"], n.to_string());
    assert_eq!(
        stats["funding"],
        if perpetual {
            "-0.00118577"
        } else {
            "NOT_APPLICABLE"
        }
    );
    // 分别跨过日界和物理页。两天间不能多交付一次期初，也不能漏掉午夜收盘。
    let start = 1_796_515_200_000_000_000_i64 - count as i64 * 60_000_000_000;
    let midnights = (1..days).map(|day| day * 1440 - 1..day * 1440 + 1);
    for range in [0..1, 127..130, count - 1..count]
        .into_iter()
        .chain(midnights)
    {
        let points = pages::rows(&members, &stats, false, range.clone()).unwrap();
        assert_eq!(points.len(), range.len());
        for (i, point) in range.zip(points) {
            assert_eq!(
                point["timestamp_ns"],
                (start + (i as i64 + 1) * 60_000_000_000).to_string()
            );
            if i + 1 == count {
                assert_eq!(
                    amount(&point["nav"]).unwrap(),
                    amount(&stats["final_equity"]).unwrap()
                );
            }
        }
    }
    // 仅在离线样本中以经济原件摘要标识输入，未向数据库签发发布。
    stats["publication_fingerprint"] = json!(hash(&payload["economic_result"]));
    stats["instrument_id"] = json!(if perpetual {
        crate::integration::USDM_INSTRUMENT
    } else {
        "BTCUSDT.BINANCE"
    });
    stats["start_ns"] = json!(start.to_string());
    stats["end_ns"] = json!("1796515200000000000");
    check_daily(&members, &stats, days, size, change);
    let mut linked = signals.iter().flat_map(|r| array(&r["trades"]).unwrap());
    let mut fees = BigDecimal::from(0);
    for range in [0..1, 1..n] {
        let fills = pages::rows(&members, &stats, true, range.clone()).unwrap();
        assert_eq!(fills.len(), range.len());
        let positions =
            analysis::positions(&members, &stats, range.start, range.len(), false).unwrap();
        assert_eq!(positions["total"], stats["trade_count"]);
        let changes = array(&positions["items"]).unwrap();
        assert_eq!(changes.len(), range.len());
        for ((i, fill), position) in range.zip(fills).zip(changes) {
            assert_eq!(linked.next(), Some(&fill));
            assert_eq!(position["trade"], fill);
            assert_eq!(position["cycle"], (i / 2 + 1).to_string());
            assert_eq!(position["before_quantity"], ["0", size][i % 2]);
            assert_eq!(position["after_quantity"], [size, "0"][i % 2]);
            assert_eq!(
                position["change"],
                if i % 2 == 0 {
                    size.to_string()
                } else {
                    format!("-{size}")
                }
            );
            assert_eq!(fill["quantity"], quantity);
            assert_eq!(fill["price"], prices[i % 2]);
            assert_eq!(fill["side"], ["BUY", "SELL"][i % 2]);
            if perpetual {
                fees += amount(&fill["fees"]["USDT"]).unwrap();
            } else {
                assert_eq!(fill["fees"], json!({}));
            }
        }
    }
    assert!(linked.next().is_none());
    assert_eq!(fees, amount(&stats["fees"]["USDT"]).unwrap());
    let cycles = analysis::analyze(test_projection(), &members, &stats, 0, 4).unwrap();
    assert_eq!(cycles["closed_count"], stats["closed_cycles"]);
    assert_eq!(cycles["losing"], cycles["closed_count"]);
    assert_eq!(cycles["win_rate"], "0");
    assert!(cycles["payoff_ratio"].is_null());
    assert_eq!(cycles["fees"], stats["fees"]["USDT"]);
    if perpetual {
        assert!(cycles["open_position"].is_null());
        assert_eq!(cycles["items"][0]["gross_pnl"], "-0.20000000");
        assert_eq!(cycles["net_pnl"], "-0.29030000");
        let detail = &cycles["items"][0]["attribution"];
        assert_eq!(detail["entry"]["amount"], "90.40000000");
        assert_eq!(detail["funding"], "-0.00118577");
        assert_eq!(detail["pnl_after_funding"], "-0.29148577");
        assert_eq!(detail["return_rate"], "-0.003224400111");
        assert_eq!(
            amount(&cycles["net_pnl"]).unwrap() + amount(&stats["funding"]).unwrap(),
            amount(&stats["final_equity"]).unwrap() - amount(&stats["initial_equity"]).unwrap()
        );
    } else {
        let last = analysis::analyze(test_projection(), &members, &stats, 4, 4).unwrap();
        assert_eq!(cycles["open_position"]["quantity"], size);
        assert_eq!(cycles["items"].as_array().unwrap().len(), 4);
        assert_eq!(last["items"].as_array().unwrap().len(), 3);
        assert_eq!(last["items"][2]["cycle"], "7");
        assert_eq!(last["net_pnl"], cycles["net_pnl"]);
        assert_eq!(
            amount(&cycles["net_pnl"]).unwrap(),
            amount(&json!(size)).unwrap() * -6300
        );
    }
    let first = curve::scan(&members, &stats, 0, 128).unwrap();
    assert_eq!(first.summary["total_return"], change);
    let remaining = (count - 1) % 128 + 1;
    let tail = curve::scan(&members, &stats, first.last - remaining, 128).unwrap();
    assert_eq!(first.points.len(), 128);
    assert_eq!(tail.points.len(), remaining);
    assert_eq!(first.summary, tail.summary);
    assert_eq!(
        amount(&tail.points.last().unwrap().1["nav"]).unwrap(),
        amount(&stats["final_equity"]).unwrap()
    );
    (
        first,
        Trace::read(&members, &stats, &report_manager()).unwrap(),
    )
}

fn axis_digest(rows: impl Iterator<Item = Result<Value>>) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"[");
    for (i, row) in rows.enumerate() {
        if i > 0 {
            hash.update(b",");
        }
        hash.update(onlyalpha_json::compact_bytes(&row?));
    }
    hash.update(b"]");
    Ok(hash.finalize().iter().map(|v| format!("{v:02x}")).collect())
}

// 仅使用本次 inspect 从成员原文重新计算并核对过的摘要。
// parse 仍逐件确认规范编码，复演仍核对完整经济内容。
fn determinism(links: &Value) -> Result<String> {
    Ok(hash(&json!([
        "ONLYALPHA_MINUTE_DETERMINISM_V1",
        text(&links["execution_facts"])?,
        text(&links["close_curve"])?,
        text(&links["economic_result"])?,
    ])))
}

fn market_reservation(
    binding: &Value,
    body: &str,
) -> Result<Option<crate::memory::MemoryReservation>> {
    // 原报告由查询预算持有，仅为其中的成交柱和三路参考行情预留解码空间。
    if binding["profile"] == crate::runtime_generation::MINUTE_USDM_PROFILE {
        let cause = fields(body, 3)?;
        let input = fields(required(&cause, "input")?, 13)?;
        // 缺少参考原件时保持与 inspect 的 pointer_mut 检查相同的完整性错误。
        let minute = record_fields(required(&input, "minute")?, 4).map_err(|_| Error::Integrity)?;
        let bytes = required(&input, "bars")?
            .len()
            .checked_add(minute.get("references").ok_or(Error::Integrity)?.len())
            .ok_or(Error::BudgetExceeded)?;
        let count = binding["result_plan"]["members"][1]["rows"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Error::Integrity)?;
        Ok(Some(
            crate::worker::minute::market_memory::before_decode(bytes, count)
                .map_err(|_| Error::BudgetExceeded)?,
        ))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
#[test]
fn cold_market_reservation_only_counts_the_four_sources() {
    // 受控原文仅验证拆分和额度转换。完整成员校验仍由 inspect 执行。
    let mut binding = json!({"profile":crate::runtime_generation::MINUTE_USDM_PROFILE,
        "result_plan":{"members":[null,{"rows":1440}]}});
    let mut body = json!({"contract":"ONLYALPHA_MINUTE_CAUSAL_V2","evidence":{"observations":["unrelated"]},
        "input":{"release":{},"runtime_work_id":null,"generation":null,"strategy_revision":null,
        "definition":null,"factors":null,"source":null,"start_ns":0,"end_ns":86400000000000_i64,
        "bars":[],"validation":null,"binding":null,"minute":{"dataset":null,
        "data_version":null,"model":null,"references":{}}}});
    let raw = compact_text(&body);
    let mut held = market_reservation(&binding, &raw).unwrap().unwrap();
    // 12 个 BAR 页、23 个参考页，另计数组与压缩页字段。两个空容器合计 4 字节。
    let slots = 36 * 9 * size_of::<(String, Value)>();
    held.grow_candidate(held.capacity() - slots - 4).unwrap();
    assert!(held.grow_candidate(1).is_err());
    body["input"]["minute"]
        .as_object_mut()
        .unwrap()
        .remove("references");
    assert!(matches!(
        market_reservation(&binding, &compact_text(&body)),
        Err(Error::Integrity)
    ));
    binding["result_plan"]["members"][1]["rows"] = json!(usize::MAX);
    assert!(matches!(
        market_reservation(&binding, &raw),
        Err(Error::BudgetExceeded)
    ));
    binding["profile"] = json!(crate::runtime_generation::MINUTE_SPOT_PROFILE);
    assert!(market_reservation(&binding, &raw).unwrap().is_none());
}

pub(super) fn inspect(
    binding: &Value,
    members: &[Member],
    body: &str,
    links: &Value,
) -> Result<Checked> {
    let pending = market_reservation(binding, body)?;
    let mut cause = parse(body)?;
    let mut input = cause["input"].take();
    ensure(cause["contract"] == "ONLYALPHA_MINUTE_CAUSAL_V2")?;
    ensure(binding["input_fingerprint"] == hash(&input))?;
    let references = input
        .pointer_mut("/minute/references")
        .ok_or(Error::Integrity)?
        .take();
    let (mut calc, replay) =
        retained_with_references(&input, &references, pending).map_err(|e| match e {
            crate::runtime_generation::Error::Limit => Error::BudgetExceeded,
            _ => Error::Integrity,
        })?;
    let strategy_definition = hash(&input["definition"]);
    ensure(
        cause.as_object().is_some_and(|v| v.len() == 3)
            && input["binding"] == execution_binding(&calc, &input, &references)
            && binding["scope"]["run_id"] == calc["run_id"]
            && binding["runtime_generation"] == calc["generation"]
            && binding["profile"] == calc["profile"]
            && binding["market"] == calc["model"]["market"]
            && binding["strategy_fingerprint"] == strategy_definition
            && binding["release_manifest_fingerprint"]
                == input["release"]["release_manifest_fingerprint"],
    )?;
    calc["references"] = references;
    let mut payload = json!({});
    payload["causal_evidence"] = cause["evidence"].take();
    for key in ["execution_facts", "economic_result", "close_curve"] {
        payload[key] = parse(content(members, key)?)?;
    }
    // 确定性身份绑定实际发布原文。仅展开执行输入一次，权益原件按页消费。
    let mut start = calc["start_ns"].as_i64().ok_or(Error::Integrity)?;
    let end_ns = calc["end_ns"].as_i64().ok_or(Error::Integrity)?;
    let (event_count, event_axis) =
        calculation::validate_verified(calc, &payload, replay, |events| {
            let result = &payload["economic_result"];
            if result["scope"]["schema_version"] == 3 {
                let axis = onlyalpha_domain::execution_history::economic_page_rows(
                    &result["facts"],
                    events.len(),
                )
                .map_err(|_| Error::Integrity)
                .and_then(|rows| {
                    axis_digest(rows.enumerate().map(|(i, fact)| {
                        let row = fact.map_err(|_| Error::Integrity)?;
                        let event = &row["input"];
                        Ok(json!([i + 1, text(&event["op"])?, hash(event)]))
                    }))
                });
                return (events.len(), axis);
            }
            (
                events.len(),
                axis_digest(
                    events
                        .iter()
                        .enumerate()
                        .map(|(i, event)| Ok(json!([i + 1, text(&event["op"])?, hash(event)]))),
                ),
            )
        })
        .map_err(|_| Error::Mismatch)?;
    drop(input);
    let plan = &binding["result_plan"]["members"];
    let curve = &payload["close_curve"];
    let count = plan[1]["rows"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or(Error::Integrity)?;
    let mut interval = |point: &Value| {
        let end = start.checked_add(60_000_000_000).ok_or(Error::Integrity)?;
        ensure(point["timestamp_ns"] == end)?;
        let row = json!([start.to_string(), end.to_string()]);
        start = end;
        Ok(row)
    };
    let axis = if binding["market"] == "BINANCE_USDM" {
        let rows = onlyalpha_domain::execution_history::economic_page_rows(&curve["rows"], count)
            .map_err(|_| Error::Integrity)?;
        axis_digest(rows.map(|point| interval(&point.map_err(|_| Error::Integrity)?)))?
    } else {
        let rows = array(&curve["rows"])?;
        ensure(rows.len() == count)?;
        axis_digest(rows.iter().map(interval))?
    };
    ensure(plan[1]["axis"] == axis && end_ns == start)?;
    let facts = &payload["execution_facts"];
    ensure(event_count > 0)?;
    let mut desc = plan[3].clone();
    desc["rows"] = json!(event_count);
    desc["axis"] = Value::String(event_axis?);
    let evidence = sha256_hex(content(members, "causal_evidence")?.as_bytes());
    let determinism = determinism(links)?;
    let statistics = statistics(
        &payload["economic_result"],
        facts,
        &curve["benchmark"],
        binding,
    )?;
    Ok(Checked {
        ids: References::Backtest {
            evidence,
            determinism,
            strategy_definition,
        },
        facts: Some(desc),
        statistics: Some(statistics),
    })
}

#[cfg(test)]
#[test]
fn member_bytes_preserve_the_original_minute_determinism_digest() {
    let bodies = [
        ("execution_facts", json!({"op":"入账","cash":"100.00"})),
        (
            "close_curve",
            json!({"rows":[{"timestamp_ns":60_000_000_000_i64}]}),
        ),
        ("economic_result", json!({"events":[true,null,"\\\""]})),
    ];
    let members = bodies
        .iter()
        .map(|(key, body)| Member {
            key: key.to_string(),
            content: compact_text(body),
            descriptor: String::new(),
        })
        .collect::<Vec<_>>();
    let expected = hash(&json!([
        "ONLYALPHA_MINUTE_DETERMINISM_V1",
        hash(&bodies[0].1),
        hash(&bodies[1].1),
        hash(&bodies[2].1)
    ]));
    assert_eq!(determinism(&member_links(&members)).unwrap(), expected);
    assert!(determinism(&member_links(&members[1..])).is_err());
    assert!(parse(&format!(" {}", members[0].content)).is_err());
}
