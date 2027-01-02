//! 已留存的 BTCUSDT 日档与月档。行情和结算来自官方原件，观察时钟、费率模型和策略参数受控。
//! 仅供离线回测测试，不提供来源授权、安装或签发。
use super::{TIMING, Value, json, sha256_hex};
use crate::memory::{MemoryCharge, MemoryError, MemoryManager, MemoryReservation};
use onlyalpha_data_source_binance::{
    reference_capture::read_json,
    spot_archive::{OfficialSpotDayPins, SpotMinuteArchive},
    spot_normalize,
    usdm_archive::{
        OfficialUsdmDayPins, OfficialUsdmMonthPins, UsdmArchiveKind, UsdmMinuteArchive,
    },
    usdm_funding_replay::OfficialFundingHistory,
};
use onlyalpha_domain::{
    base::OnlyDomainModel, funding::FundingTiming, instrument::OnlyInstrument, market::OnlyBar,
    time::OnlyTimestamp,
};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/test-data/crypto-backtest");
const DECEMBER: i64 = 1_796_083_200_000;
const DAY_MS: i64 = 86_400_000;
pub(crate) const VERSION: &str = "official-minute-usdm-2026-12-01-v1";

// 受控三因子策略。刻意将 close 绑定到五期均线，证明该别名不会覆盖成交柱收盘价。
pub(crate) fn bind_weighted(request: &mut Value) {
    use onlyalpha_calculation::factor_expr::FactorExpr;
    let mut records = json!({});
    for (name, expr) in [
        ("close", "Mean($close, 5)"),
        ("fast", "$close"),
        ("slow", "Mean($close, 20)"),
    ] {
        let expression = FactorExpr::compile(expr).unwrap();
        records[name] =
            json!({"expression": expression.canonical(), "revision": sha256_hex(expr.as_bytes())});
    }
    bind_components(request, records, &[("close", 3), ("fast", 2), ("slow", -5)]);
}

// 明确使用已发布资产的五期参数，三日内组合保持正值，首次完整信号只开仓一次。
pub(crate) fn bind_bar_signals(request: &mut Value) {
    use crate::factor_build::{BAR_ASSETS, FactorParameter, PreparedBuild};
    use crate::factor_confirmation::PublishedFactor;
    let mut records = json!({});
    for (name, source) in BAR_ASSETS {
        let mut params = std::collections::BTreeMap::new();
        let mut overrides = json!({});
        if name == "midprice" {
            params.insert("period".into(), FactorParameter::Integer(6));
            overrides["period"] = json!(6);
        }
        let published = PublishedFactor::test_publication(name, source);
        let plan = PreparedBuild::new(
            request["artifact"].as_str().unwrap(),
            &published,
            source,
            &params,
        )
        .unwrap();
        plan.certify().unwrap();
        records[name] = json!({"asset":{"name":name,"source":source,"parameters":overrides},
            "revision":published.revision_fingerprint(),"expression":plan.expression().canonical()});
    }
    bind_components(
        request,
        records,
        &[("bop", 2), ("trange", 2), ("midprice", 6)],
    );
}

pub(crate) fn bind_volume_signals(request: &mut Value) {
    use super::StrategyParameter::{Decimal, Integer};
    use crate::factor_build::{FactorParameter, PreparedBuild, VOLUME_ASSETS};
    use crate::factor_confirmation::PublishedFactor;
    let mut records = json!({});
    for (name, source) in VOLUME_ASSETS {
        let mut params = std::collections::BTreeMap::new();
        let mut overrides = json!({});
        if name == "atr" {
            params.insert("period".into(), FactorParameter::Integer(5));
            overrides["period"] = json!(5);
        }
        let published = PublishedFactor::test_publication(name, source);
        let plan = PreparedBuild::new(
            request["artifact"].as_str().unwrap(),
            &published,
            source,
            &params,
        )
        .unwrap();
        plan.certify().unwrap();
        records[name] = json!({"asset":{"name":name,"source":source,"parameters":overrides},
            "revision":published.revision_fingerprint(),"expression":plan.expression().canonical()});
    }
    // 三日两市累计成交量的绝对值都小于一千万，交易只在 ATR 完成预热时触发一次。
    let entry = if request["profile"] == super::SPOT {
        crate::admission::SPOT_BLEND_ENTRY
    } else {
        crate::admission::USDM_BLEND_ENTRY
    };
    bind_strategy(
        request,
        entry,
        records,
        [
            ("weight_q18_ad".into(), Integer(300_000_000_000_000_000)),
            ("weight_q18_atr".into(), Integer(400_000_000_000_000_000)),
            ("weight_q18_obv".into(), Integer(300_000_000_000_000_000)),
            ("signal_direction".into(), Integer(1)),
            (
                "open_threshold".into(),
                Decimal("-10000000".parse().unwrap()),
            ),
            (
                "close_threshold".into(),
                Decimal("-20000000".parse().unwrap()),
            ),
        ],
    );
}

pub(crate) fn bind_price_signals(request: &mut Value) {
    use crate::factor_build::{FactorParameter, PRICE_ASSETS, PreparedBuild};
    use crate::factor_confirmation::PublishedFactor;
    let mut records = json!({});
    let params =
        std::collections::BTreeMap::from([("period".to_string(), FactorParameter::Integer(5))]);
    for (name, source, _) in PRICE_ASSETS {
        let published = PublishedFactor::test_publication(name, source);
        let plan = PreparedBuild::new(
            request["artifact"].as_str().unwrap(),
            &published,
            source,
            &params,
        )
        .unwrap();
        plan.certify().unwrap();
        records[name] = json!({
            "asset":{"name":name,"source":source,"parameters":{"period":5}},
            "revision":published.revision_fingerprint(), "expression":plan.expression().canonical()
        });
    }
    bind_components(
        request,
        records,
        &[("ema", 4), ("roc", 2), ("mom", 2), ("close_deviation", 2)],
    );
}

// 第六根才有完整均值，两个市场均从下一根撮合。
pub(crate) fn bind_relative(request: &mut Value) {
    relative_signal(request, false)
}

pub(crate) fn bind_rejected_usdm(request: &mut Value) {
    relative_signal(request, true)
}

fn relative_signal(request: &mut Value, reject: bool) {
    use super::StrategyParameter::{Decimal, Integer};
    let entry = if request["profile"] == super::SPOT {
        crate::admission::SPOT_THRESHOLD_ENTRY
    } else {
        crate::admission::USDM_THRESHOLD_ENTRY
    };
    let expr = onlyalpha_calculation::factor_expr::FactorExpr::compile("Mean($close, 6)").unwrap();
    let records = json!({"signal":{"expression":expr.canonical(),"revision":sha256_hex(expr.canonical().as_bytes())}});
    bind_strategy(
        request,
        entry,
        records,
        [
            (
                "open_threshold".into(),
                Decimal((if reject { "59500" } else { "59100" }).parse().unwrap()),
            ),
            ("close_threshold".into(), Decimal("59450".parse().unwrap())),
            (
                "signal_direction".into(),
                Integer(if reject { 1 } else { -1 }),
            ),
            (
                "buy_offset_bps".into(),
                Integer(if reject { -9600 } else { 20 }),
            ),
            ("sell_offset_bps".into(), Integer(-20)),
        ],
    );
}

pub(crate) fn bind_managed(request: &mut Value, condition: &str) {
    let start = request["start_ns"].as_i64().unwrap();
    let end = request["end_ns"].as_i64().unwrap();
    let params = &mut request["definition"]["params"];
    params["open_at_ns"] = json!({"integer":start+super::MINUTE});
    params["close_at_ns"] = json!({"integer":start+8*super::MINUTE});
    params[condition] = json!({"integer":if condition=="cancel_on_reverse" {1}else{2}});
    if condition == "entry_end_minute" {
        params["entry_start_minute"] = json!({"integer":0});
    }
    if matches!(
        condition,
        "max_holding_bars" | "stop_loss_bps" | "take_profit_bps" | "partial_take_profit_bps"
    ) {
        if condition == "take_profit_bps" {
            params["buy_limit"] = json!({"decimal":"59000"});
            params["max_pending_bars"] = json!({"integer":1});
        }
        if condition == "partial_take_profit_bps" {
            // 受控定时策略。倒数第二根只出现一次平仓信号，最后一根撤单确认。
            params["open_at_ns"] = json!({"integer":end-9*super::MINUTE});
            params["close_at_ns"] = json!({"integer":end-super::MINUTE});
            params["buy_limit"] = json!({"decimal":"43000"});
            params["sell_limit"] = json!({"decimal":"44500"});
            params["partial_close_bps"] = json!({"integer":5000});
        } else {
            params["stop_loss_bps"] =
                json!({"integer":if condition=="stop_loss_bps"{100}else{500}});
            params["take_profit_bps"] =
                json!({"integer":if condition=="take_profit_bps"{5}else{500}});
            params["sell_limit"] = json!({"decimal":"59000"});
        }
        request["model"] = super::run_model(
            request["profile"].as_str().unwrap(),
            &request["model"]["source_rules"],
            &request["definition"],
            Some(&request["model"]["initial_cash"]),
            start,
            request["end_ns"].as_i64().unwrap(),
        )
        .unwrap();
    } else {
        timed_offsets(request, -5000);
    }
}
pub(crate) fn check_managed(events: &[&Value], spot: bool, condition: &str) {
    if condition == "partial_take_profit_bps" {
        let at = |minute: i64| (DECEMBER + 2 * DAY_MS) * 1_000_000 + minute * super::MINUTE;
        let orders: Vec<_> = events.iter().filter(|e| e["op"] == "ADMIT").collect();
        assert_eq!(orders.len(), 3);
        for (order, minute) in orders.iter().zip([4311, 4312, 4320]) {
            assert_eq!(order["time"], at(minute));
        }
        let cancels: Vec<_> = events.iter().filter(|e| e["op"] == "CANCEL").collect();
        assert_eq!(cancels.len(), 1);
        assert_eq!(cancels[0]["time"], at(4319));
        assert_eq!(
            cancels[0]["payload"]["order"],
            orders[1]["payload"]["order"]
        );
        assert_eq!(cancels[0]["payload"]["reason"], "partial-exit-cancel");
        assert_eq!(events.iter().filter(|e| e["op"] == "FILL").count(), 1);
        return;
    }
    if condition == "stop_loss_bps" {
        check_weighted_orders(
            events,
            spot,
            &[
                (1, 2, "BUY", "59900.00"),
                (2, if spot { 3 } else { 4 }, "SELL", "59000.00"),
            ],
            None,
        );
        return;
    }
    if condition == "take_profit_bps" {
        check_weighted_orders(
            events,
            spot,
            &[(1, 2, "BUY", "59000.00"), (4, 5, "SELL", "59000.00")],
            None,
        );
        assert!(!events.iter().any(|e| e["op"] == "CANCEL"));
        return;
    }
    if condition == "max_holding_bars" {
        check_weighted_orders(
            events,
            spot,
            &[(1, 2, "BUY", "59900.00"), (4, 5, "SELL", "59000.00")],
            None,
        );
        return;
    }
    let at = |n: i64| (DECEMBER + 2 * DAY_MS) * 1_000_000 + n * super::MINUTE;
    let (minute, expected) = if condition == "max_pending_bars" {
        (3, "pending-timeout")
    } else if condition == "entry_end_minute" {
        (2, "risk-entry-cancel")
    } else {
        (8, "reverse-entry")
    };
    let rows = events
        .iter()
        .copied()
        .filter(|e| {
            matches!(
                e["op"].as_str(),
                Some("ADMIT" | "CANCEL" | "FILL" | "TERMINAL")
            )
        })
        .collect::<Vec<_>>();
    let [open, cancel, terminal] = rows.as_slice() else {
        panic!("expected single cancelled entry, got {} events", rows.len())
    };
    assert_eq!(open["op"], "ADMIT");
    assert_eq!(open["time"], at(1));
    assert_eq!(cancel["op"], "CANCEL");
    assert_eq!(cancel["time"], at(minute));
    assert_eq!(cancel["payload"]["reason"], expected);
    assert_eq!(terminal["op"], "TERMINAL");
    assert_eq!(terminal["payload"]["order"], open["payload"]["order"]);
    assert_eq!(cancel["payload"]["order"], open["payload"]["order"]);
    let status = if spot {
        &terminal["payload"]["outcome"]
    } else {
        &terminal["payload"]["broker"]["record"]["kind"]
    };
    assert_eq!(status, "CANCELLED");
}

pub(crate) fn bind_timed_relative(request: &mut Value) {
    timed_offsets(request, -5000)
}

pub(crate) fn bind_timed_insufficient(request: &mut Value) {
    if request["profile"] == super::SPOT {
        request["model"]["initial_cash"] = json!("120.00000000");
        timed_offsets(request, 1000)
    } else {
        // 信号收盘 45239.4，买入限价 4962762.1。0.002 BTC 单次计费只需
        // 997.5151821 USDT，按两笔可能成交预留需 1002.4779442，余额 1000。
        timed_offsets(request, 1_087_000)
    }
}

fn timed_offsets(request: &mut Value, buy: i64) {
    let definition = &mut request["definition"];
    let params = definition["params"].as_object_mut().unwrap();
    params.remove("buy_limit");
    params.remove("sell_limit");
    params.insert("buy_offset_bps".into(), json!({"integer":buy}));
    params.insert("sell_offset_bps".into(), json!({"integer":0}));
    request["model"] = super::run_model(
        request["profile"].as_str().unwrap(),
        &request["model"]["source_rules"],
        &request["definition"],
        Some(&request["model"]["initial_cash"]),
        request["start_ns"].as_i64().unwrap(),
        request["end_ns"].as_i64().unwrap(),
    )
    .unwrap();
}

pub(crate) fn bind_dual(request: &mut Value) {
    use super::StrategyParameter::{Decimal, Integer};
    use crate::factor_build::{PreparedBuild, macd};
    use crate::factor_confirmation::PublishedFactor;
    let spot = request["profile"] == super::SPOT;
    let mut factors = json!({});
    for (alias, name) in [
        ("entry_signal", "macd_gold_cross"),
        ("exit_signal", "macd_dead_cross"),
    ] {
        let (_, source) = macd::MEMBERS
            .iter()
            .find(|(file, _)| file.strip_suffix(".json") == Some(name))
            .unwrap();
        let published = PublishedFactor::test_publication(name, source);
        let plan = PreparedBuild::new(
            request["artifact"].as_str().unwrap(),
            &published,
            source,
            &Default::default(),
        )
        .unwrap();
        plan.certify().unwrap();
        factors[alias] = json!({"asset":{"name":name,"source":source,"parameters":{}},"revision":published.revision_fingerprint(),"expression":plan.expression().canonical()});
    }
    let entry = if spot {
        crate::admission::SPOT_DUAL_ENTRY
    } else {
        crate::admission::USDM_DUAL_ENTRY
    };
    bind_strategy(
        request,
        entry,
        factors,
        [
            ("entry_direction".into(), Integer(1)),
            ("exit_direction".into(), Integer(1)),
            ("open_threshold".into(), Decimal("0.5".parse().unwrap())),
            ("close_threshold".into(), Decimal("0.5".parse().unwrap())),
            (
                "sell_limit".into(),
                Decimal((if spot { "59635" } else { "59614" }).parse().unwrap()),
            ),
        ],
    );
}

pub(crate) fn check_dual(events: &[&Value], spot: bool) {
    // 首对金叉、死叉在第 63、70 根。第二次金叉与现货首笔平仓成交同柱。
    let (sell, price, pending) = if spot {
        (124, "59635.00", 127)
    } else {
        (123, "59614.00", 126)
    };
    check_weighted_orders(
        events,
        spot,
        &[
            (63, 64, "BUY", "59900.00"),
            (70, sell, "SELL", price),
            (124, 125, "BUY", "59900.00"),
        ],
        Some((pending, "SELL")),
    );
}

pub(crate) fn bind_macd(request: &mut Value) {
    use super::StrategyParameter::{Decimal, Integer};
    use crate::{
        factor_build::{PreparedBuild, macd},
        factor_confirmation::PublishedFactor,
    };
    let mut records = json!({});
    let mut parameters = vec![
        ("open_threshold".into(), Decimal("-100000".parse().unwrap())),
        (
            "close_threshold".into(),
            Decimal("-200000".parse().unwrap()),
        ),
        ("signal_direction".into(), Integer(1)),
    ];
    for (file, source) in macd::MEMBERS {
        let name = file.strip_suffix(".json").unwrap();
        let published = PublishedFactor::test_publication(name, source);
        let plan = PreparedBuild::new(
            request["artifact"].as_str().unwrap(),
            &published,
            source,
            &Default::default(),
        )
        .unwrap();
        plan.certify().unwrap();
        records[name] = json!({"asset":{"name":name,"source":source,"parameters":{}},
            "revision":published.revision_fingerprint(),"expression":plan.expression().canonical()});
        parameters.push((
            format!("weight_q18_{name}"),
            Integer(200_000_000_000_000_000),
        ));
    }
    let entry = if request["profile"] == super::SPOT {
        crate::admission::SPOT_BLEND_ENTRY
    } else {
        crate::admission::USDM_BLEND_ENTRY
    };
    bind_strategy(request, entry, records, parameters);
}

pub(crate) fn bind_threshold(request: &mut Value) {
    use super::StrategyParameter::Decimal;
    use crate::admission::{SPOT_THRESHOLD_ENTRY, USDM_THRESHOLD_ENTRY};
    let entry = if request["profile"] == super::SPOT {
        SPOT_THRESHOLD_ENTRY
    } else {
        USDM_THRESHOLD_ENTRY
    };
    let expr = onlyalpha_calculation::factor_expr::FactorExpr::compile("Mean($close, 6)").unwrap();
    let records = json!({"signal":{"expression":expr.canonical(),"revision":sha256_hex(expr.canonical().as_bytes())}});
    bind_strategy(
        request,
        entry,
        records,
        [
            (
                "open_threshold".to_owned(),
                Decimal("50000".parse().unwrap()),
            ),
            (
                "close_threshold".to_owned(),
                Decimal("1000".parse().unwrap()),
            ),
        ],
    );
}

pub(crate) fn bind_cross(request: &mut Value) {
    use crate::admission::{MOVING_AVERAGE_ENTRY, USDM_MEAN_ENTRY};
    use crate::factor_build::{FactorParameter, PreparedBuild};
    use crate::factor_confirmation::PublishedFactor;
    let entry = if request["profile"] == super::SPOT {
        MOVING_AVERAGE_ENTRY
    } else {
        USDM_MEAN_ENTRY
    };
    let mut records = json!({});
    for (alias, name, source, n) in [
        (
            "fast",
            "ema",
            include_str!("../../../../examples/tb-lib/indicator/ema.json"),
            5,
        ),
        (
            "slow",
            "sma",
            include_str!("../../../../examples/tb-lib/indicator/sma.json"),
            20,
        ),
    ] {
        let published = PublishedFactor::test_publication(name, source);
        let plan = PreparedBuild::new(
            request["artifact"].as_str().unwrap(),
            &published,
            source,
            &std::collections::BTreeMap::from([("period".to_owned(), FactorParameter::Integer(n))]),
        )
        .unwrap();
        plan.certify().unwrap();
        records[alias] = json!({"asset":{"name":name,"source":source,"parameters":{"period":n}},
            "revision":published.revision_fingerprint(),"expression":plan.expression().canonical()});
    }
    bind_strategy(
        request,
        entry,
        records,
        [(
            "sell_limit".to_owned(),
            super::StrategyParameter::Decimal("70000".parse().unwrap()),
        )],
    );
}

// 以相同的真实收盘价测试三种规则，订单流与预先独立核算的柱序逐笔比较。
pub(crate) fn bind_condition(request: &mut Value, example: &str) {
    use super::StrategyParameter::{Conditions, Decimal, Integer};
    use crate::{
        factor_build::{PreparedBuild, bbands, donchian},
        factor_confirmation::PublishedFactor,
    };
    let mut records = json!({"price":{"expression":"$close","revision":sha256_hex(b"$close")}});
    let repeated = matches!(
        example,
        "cooldown" | "max_daily_loss_bps" | "max_daily_drawdown_bps"
    );
    let alias = if repeated {
        records = json!({"close":{"expression":"$close","revision":sha256_hex(b"$close")}});
        "close"
    } else {
        "price"
    };
    let clause = |op: &str, right: Value| json!({"left":{"factor":alias},"op":op,"right":right});
    let (members, entry, exit) = match example {
        "cooldown" | "max_daily_loss_bps" | "max_daily_drawdown_bps" => (
            bbands::MEMBERS,
            clause("GE", json!({"decimal":"1"})),
            clause("GT", json!({"decimal":"1"})),
        ),
        "channel" => (
            donchian::MEMBERS,
            clause("GT", json!({"previous":"donchian_upper"})),
            clause("LT", json!({"previous":"donchian_lower"})),
        ),
        "band_return" => (
            bbands::MEMBERS,
            clause("LT", json!({"factor":"bbands_lower"})),
            clause("GE", json!({"factor":"bbands_middle"})),
        ),
        "cross_trail" => (
            bbands::MEMBERS,
            clause("CROSS_ABOVE", json!({"factor":"bbands_middle"})),
            clause("LE", json!({"decimal":"0"})),
        ),
        _ => unreachable!(),
    };
    let rules = onlyalpha_strategy::conditions::Conditions::from_record(&json!({
        "entry":{"mode":"ALL","items":[entry,clause("GT",json!({"decimal":"0"}))]},
        "exit":{"mode":"ANY","items":[exit,clause("GT",json!({"decimal":"100000"}))]}
    }))
    .unwrap();
    for (file, source) in members {
        let name = file.strip_suffix(".json").unwrap();
        if !rules.aliases().contains(&name) {
            continue;
        }
        let published = PublishedFactor::test_publication(name, source);
        let build = PreparedBuild::new(
            request["artifact"].as_str().unwrap(),
            &published,
            source,
            &Default::default(),
        )
        .unwrap();
        build.certify().unwrap();
        records[name] = json!({"asset":{"name":name,"source":source,"parameters":{}},"revision":published.revision_fingerprint(),"expression":build.expression().canonical()});
    }
    let callback = if request["profile"] == super::SPOT {
        crate::admission::SPOT_CONDITIONAL_ENTRY
    } else {
        crate::admission::USDM_CONDITIONAL_ENTRY
    };
    let mut params = vec![
        ("conditions".into(), Conditions(rules)),
        ("buy_limit".into(), Decimal("59900".parse().unwrap())),
        ("sell_limit".into(), Decimal("59000".parse().unwrap())),
    ];
    if matches!(example, "max_daily_loss_bps" | "max_daily_drawdown_bps") {
        params.push((example.into(), Integer(1)));
    } else {
        params.push((
            "cooldown_bars".into(),
            Integer(if example == "cooldown" { 4300 } else { 4320 }),
        ));
    }
    if example == "cross_trail" {
        params.push(("trailing_stop_bps".into(), Integer(20)))
    }
    bind_strategy(request, callback, records, params);
}

// 两轮完整交易。使用手续费、相对限价受控的同一官方分钟窗口，分别触发不同退出路径。
pub(crate) fn bind_compound(request: &mut Value, example: &str) {
    use crate::factor_build::{FactorParameter, PreparedBuild};
    use crate::factor_confirmation::PublishedFactor;
    let spot = request["profile"] == super::SPOT;
    let mut records = json!({"price":{"expression":"$close","revision":sha256_hex(b"$close")}});
    let mut add = |alias: &str, name: &str, source: &str, period: Option<u64>| {
        let published = PublishedFactor::test_publication(name, source);
        let params = period
            .into_iter()
            .map(|p| ("period".to_owned(), FactorParameter::Integer(p)))
            .collect();
        let build = PreparedBuild::new(
            request["artifact"].as_str().unwrap(),
            &published,
            source,
            &params,
        )
        .unwrap();
        build.certify().unwrap();
        records[alias] = json!({"asset":{"name":name,"source":source,"parameters":period.map_or_else(||json!({}),|p|json!({"period":p}))},"revision":published.revision_fingerprint(),"expression":build.expression().canonical()});
    };
    let (hints, mut extra) = crate::admission::templates::sample(
        spot,
        match example {
            "partial_cancel" => "partial_profit",
            "partial_jump" => "partial_staged",
            "partial_second_cancel" => "partial_ladder",
            _ => example,
        },
    );
    // 同一组官方收盘，分别覆盖跳档、首档挂单冲突和第二档挂单冲突。
    let override_value = match example {
        "partial_cancel" => Some(("sell_offset_bps", 10)),
        "partial_second_cancel" => Some(("sell_offset_bps", 4)),
        "partial_jump" => Some(("second_partial_take_profit_bps", 9)),
        _ => None,
    };
    if let Some((name, value)) = override_value {
        extra.insert(name.into(), super::StrategyParameter::Integer(value));
    }
    for (alias, hint) in hints.as_object().unwrap() {
        let asset = hint["asset"].as_str().unwrap();
        if asset == "$close" {
            continue;
        }
        let source = crate::admission::templates::reference_source(asset).unwrap();
        add(alias, asset, source, hint["period"].as_u64());
    }
    bind_strategy(
        request,
        if spot {
            crate::admission::SPOT_CONDITIONAL_ENTRY
        } else {
            crate::admission::USDM_CONDITIONAL_ENTRY
        },
        records,
        extra,
    )
}

pub(crate) fn compound_check(name: &str, spot: bool) -> fn(&[&Value]) {
    match name {
        "risk_step_lock" | "risk_partial_timeout" => check_two_reductions,
        "reentry_recovery" if spot => |events| check_recovery(events, true),
        "reentry_recovery" => |events| check_recovery(events, false),
        "reentry_cooldown" | "reentry_confirm" | "reentry_pullback" => check_reentry,
        "daily_loss_size"
        | "daily_drawdown_size"
        | "daily_loss_size_ladder"
        | "daily_drawdown_size_ladder"
        | "daily_size_restore"
        | "daily_size_mixed"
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
        | "drawdown_recovery" => check_sized_rounds,
        "daily_loss_size_recovery"
        | "daily_drawdown_size_recovery"
        | "daily_loss_size_staged_recovery"
        | "daily_drawdown_size_staged_recovery"
        | "daily_size_retrigger"
        | "daily_size_recovery_mixed"
        | "drawdown_reduce"
        | "drawdown_exit"
        | "drawdown_reduce_exit"
        | "drawdown_exit_recovery"
        | "drawdown_reduce_ladder"
        | "drawdown_reduce_jump"
        | "drawdown_reduce_ladder_exit"
        | "drawdown_reduce_mixed"
        | "daily_loss_reduce"
        | "daily_drawdown_reduce"
        | "daily_loss_reduce_ladder"
        | "daily_drawdown_reduce_ladder"
        | "daily_reduce_exit"
        | "daily_reduce_mixed"
        | "daily_loss_exit"
        | "daily_drawdown_exit"
        | "daily_risk_exit"
        | "daily_exit_recovery" => check_equity_sales,
        "risk_ladder" | "risk_staged" => check_partial,
        v if v.starts_with("partial_") => check_partial,
        "ema_daily"
        | "macd_session"
        | "fixed_risk_reward"
        | "atr_risk_reward"
        | "risk_profit_lock"
        | "risk_trailing"
        | "risk_giveback"
        | "risk_progress"
        | "risk_progress_staged"
        | "risk_stagnation" => check_daily,
        _ => check_compound,
    }
}

fn check_two_reductions(events: &[&Value]) {
    let start = (DECEMBER + 2 * DAY_MS) * 1_000_000;
    let mut orders = events.iter().filter(|e| e["op"] == "ADMIT");
    let mut fills = events.iter().filter(|e| e["op"] == "FILL");
    let mut position = bigdecimal::BigDecimal::from(0);
    // 两市场同一段原始分钟行情，首轮在 2R、3R 各减一次，随后锁盈或到期退出。
    for minute in [2, 5, 8, 10] {
        let order = orders.next().unwrap();
        let fill = fills.next().unwrap();
        assert_eq!(order["time"], start + minute * super::MINUTE);
        assert_eq!(fill["payload"]["order"], order["payload"]["order"]);
        let request = &order["payload"]["request"];
        let amount = request["quantity"]["value"]
            .as_str()
            .unwrap()
            .parse::<bigdecimal::BigDecimal>()
            .unwrap();
        if minute == 2 {
            assert_eq!(request["side"], "BUY");
            position = amount;
        } else {
            assert_eq!(request["side"], "SELL");
            assert!(amount > 0 && amount <= position);
            position -= amount;
        }
    }
    assert_eq!(position, bigdecimal::BigDecimal::from(0));
}

pub(crate) fn check_compound(events: &[&Value]) {
    check_rounds(events, 2);
}

pub(crate) fn check_partial(events: &[&Value]) {
    let start = (DECEMBER + 2 * DAY_MS) * 1_000_000;
    let mut orders = events.iter().filter(|row| row["op"] == "ADMIT");
    let first = orders.next().unwrap();
    let partial = orders.next().unwrap();
    let last = orders.next().unwrap();
    assert_eq!(first["time"], start + 2 * super::MINUTE);
    assert_eq!(partial["time"], start + 4 * super::MINUTE);
    let qty = |e: &Value| {
        e["payload"]["request"]["quantity"]["value"]
            .as_str()
            .unwrap()
            .parse::<bigdecimal::BigDecimal>()
            .unwrap()
    };
    assert_eq!(first["payload"]["request"]["side"], "BUY");
    for e in [partial, last] {
        assert_eq!(e["payload"]["request"]["side"], "SELL");
    }
    let cancelled = events
        .iter()
        .any(|e| e["op"] == "CANCEL" && e["payload"]["order"] == partial["payload"]["order"]);
    if cancelled {
        assert_eq!(last["time"], start + 7 * super::MINUTE);
        assert_eq!(qty(last), qty(first));
    } else if qty(partial) + qty(last) < qty(first) {
        let exit = orders.next().unwrap();
        assert_eq!(last["time"], start + 5 * super::MINUTE);
        assert_eq!(exit["payload"]["request"]["side"], "SELL");
        if events
            .iter()
            .any(|e| e["op"] == "CANCEL" && e["payload"]["order"] == last["payload"]["order"])
        {
            assert_eq!(exit["time"], start + 7 * super::MINUTE);
            assert_eq!(qty(partial) + qty(exit), qty(first));
        } else {
            assert_eq!(qty(partial) + qty(last) + qty(exit), qty(first));
        }
    } else {
        assert_eq!(qty(partial) + qty(last), qty(first));
    }
    assert!(qty(partial) > 0 && qty(partial) < qty(first));
}

fn check_recovery(events: &[&Value], spot: bool) {
    // 两市 12 月 5 日最后一根均收跌。收盘跨 UTC 日界，日限重置后再受理一笔买单。
    // 没有下一根可撮合，前六轮须全部成交，末单须以相同订单号到期。
    let last = events.iter().rposition(|e| e["op"] == "ADMIT").unwrap();
    let (rounds, pending) = events.split_at(last);
    assert_eq!(rounds.iter().filter(|e| e["op"] == "FILL").count(), 12);
    assert!(rounds.iter().all(|e| e["op"] != "TERMINAL"));
    check_reentry(rounds);
    check_weighted_orders(pending, spot, &[], Some((4320, "BUY")));
}

fn check_equity_sales(events: &[&Value]) {
    // 成交载荷只有量价。用成交对应的已受理委托取方向，未成交单不改变实仓。
    let quantity = |record: &Value| {
        record["quantity"]["value"]
            .as_str()
            .unwrap()
            .parse::<bigdecimal::BigDecimal>()
            .unwrap()
    };
    let mut admitted = std::collections::BTreeMap::new();
    let mut held = bigdecimal::BigDecimal::from(0);
    let mut fills = 0;
    for e in events {
        let payload = &e["payload"];
        if e["op"] == "ADMIT" {
            assert!(
                admitted
                    .insert(payload["order"].as_str().unwrap(), &payload["request"])
                    .is_none()
            );
        } else if e["op"] == "FILL" {
            let order = admitted.remove(payload["order"].as_str().unwrap()).unwrap();
            let record = if e["broker_record"].is_object() {
                &e["broker_record"]
            } else {
                &payload["broker"]["record"]
            };
            // 成交按标的精度记录，委托按规范十进制记录，数值必须精确相同。
            let qty = quantity(&record["payload"]["fill"]);
            assert_eq!(qty, quantity(order));
            assert!(qty > 0);
            if order["side"] == "BUY" {
                assert_eq!(held, 0);
                held = qty;
            } else {
                assert_eq!(order["side"], "SELL");
                assert!(qty <= held);
                held -= qty;
            }
            fills += 1;
        }
    }
    assert!(fills >= 2);
}

fn check_sized_rounds(events: &[&Value]) {
    check_reentry(events);
    let mut buys = events
        .iter()
        .filter(|e| e["op"] == "ADMIT" && e["payload"]["request"]["side"] == "BUY")
        .map(|e| {
            e["payload"]["request"]["quantity"]["value"]
                .as_str()
                .unwrap()
                .parse::<bigdecimal::BigDecimal>()
                .unwrap()
        });
    let first = buys.next().unwrap();
    let second = buys.next().unwrap();
    assert!(second > 0 && second < first, "{first} -> {second}");
}

fn check_reentry(events: &[&Value]) {
    let fills = events
        .iter()
        .filter(|e| e["op"] == "FILL")
        .collect::<Vec<_>>();
    // 首日发生两轮完整成交。复核第一轮清仓和第二轮开仓的可见回报次序。
    assert!(fills.len() >= 4);
    assert!(fills[1]["time"].as_i64().unwrap() < fills[2]["time"].as_i64().unwrap());
    assert_eq!(
        fills[0]["time"]
            .as_i64()
            .unwrap()
            .div_euclid(1440 * super::MINUTE),
        fills[2]["time"]
            .as_i64()
            .unwrap()
            .div_euclid(1440 * super::MINUTE)
    );
    check_rounds(events, fills.len() / 2);
}

pub(crate) fn check_daily(events: &[&Value]) {
    // 逐日核对实际的买入成交，不能把下单、撤单或平仓当成开仓。
    let buys = events
        .iter()
        .filter(|e| e["op"] == "FILL")
        .step_by(2)
        .map(|e| e["time"].as_i64().unwrap().div_euclid(1440 * super::MINUTE))
        .collect::<Vec<_>>();
    assert!(
        buys.len() >= 2 && buys.windows(2).all(|w| w[0] < w[1]),
        "{buys:?}"
    );
    check_rounds(events, buys.len());
}

fn check_rounds(events: &[&Value], rounds: usize) {
    let submitted = events
        .iter()
        .filter(|e| e["op"] == "ADMIT")
        .collect::<Vec<_>>();
    let filled = events
        .iter()
        .filter(|e| e["op"] == "FILL")
        .collect::<Vec<_>>();
    assert_eq!((submitted.len(), filled.len()), (2 * rounds, 2 * rounds));
    for (i, (order, fill)) in submitted.iter().zip(filled).enumerate() {
        assert_eq!(fill["payload"]["order"], order["payload"]["order"]);
        assert_eq!(
            order["payload"]["request"]["side"],
            if i % 2 == 0 { "BUY" } else { "SELL" }
        );
        if i % 2 == 1 {
            assert_eq!(
                order["payload"]["request"]["quantity"],
                submitted[i - 1]["payload"]["request"]["quantity"]
            )
        }
    }
}

pub(crate) fn check_condition(events: &[&Value], spot: bool, example: &str) {
    if matches!(example, "max_daily_loss_bps" | "max_daily_drawdown_bps") {
        let first = events
            .iter()
            .copied()
            .filter(|e| e["op"] == "FILL")
            .take(2)
            .collect::<Vec<_>>();
        assert_eq!(first.len(), 2);
        assert_eq!(
            first[0]["time"]
                .as_i64()
                .unwrap()
                .rem_euclid(1440 * super::MINUTE),
            2 * super::MINUTE
        );
        assert_eq!(
            first[1]["time"].as_i64().unwrap() - first[0]["time"].as_i64().unwrap(),
            if spot {
                super::MINUTE
            } else {
                2 * super::MINUTE
            }
        );
        return;
    }
    if example == "cooldown" {
        let flat = if spot { 3 } else { 4 };
        check_weighted_orders(
            events,
            spot,
            &[
                (1, 2, "BUY", "59900.00"),
                (2, flat, "SELL", "59000.00"),
                (flat + 4300, flat + 4301, "BUY", "59900.00"),
            ],
            Some((flat + 4301, "SELL")),
        );
        return;
    }
    let (buy, sell) = match (example, spot) {
        ("band_return", true) => (137, 162),
        ("band_return", false) => (57, 59),
        ("channel", true) => (21, 75),
        ("channel", false) => (21, 57),
        ("cross_trail", _) => (40, 72),
        _ => unreachable!(),
    };
    check_weighted_orders(
        events,
        spot,
        &[
            (buy, buy + 1, "BUY", "59900.00"),
            (sell, sell + 1, "SELL", "59000.00"),
        ],
        None,
    );
}

// 收盘价减去中轨再加一倍标准差，按绝对权重和为 1 缩放一半。
pub(crate) fn bind_bands(request: &mut Value) {
    use super::StrategyParameter::{Decimal, Integer};
    use crate::{
        factor_build::{PreparedBuild, bbands},
        factor_confirmation::PublishedFactor,
    };
    let mut records = json!({"price":{"expression":"$close","revision":sha256_hex(b"$close")}});
    for (file, source) in bbands::MEMBERS {
        let name = file.strip_suffix(".json").unwrap();
        let published = PublishedFactor::test_publication(name, source);
        let build = PreparedBuild::new(
            request["artifact"].as_str().unwrap(),
            &published,
            source,
            &Default::default(),
        )
        .unwrap();
        build.certify().unwrap();
        records[name] = json!({"asset":{"name":name,"source":source,"parameters":{}},"revision":published.revision_fingerprint(),"expression":build.expression().canonical()});
    }
    let entry = if request["profile"] == super::SPOT {
        crate::admission::SPOT_BLEND_ENTRY
    } else {
        crate::admission::USDM_BLEND_ENTRY
    };
    bind_strategy(
        request,
        entry,
        records,
        [
            ("weight_q18_price".into(), Integer(500_000_000_000_000_000)),
            (
                "weight_q18_bbands_upper".into(),
                Integer(-50_000_000_000_000_000),
            ),
            (
                "weight_q18_bbands_middle".into(),
                Integer(-150_000_000_000_000_000),
            ),
            (
                "weight_q18_bbands_lower".into(),
                Integer(-300_000_000_000_000_000),
            ),
            ("sell_limit".into(), Decimal("70000".parse().unwrap())),
            ("signal_direction".into(), Integer(-1)),
            ("open_threshold".into(), Decimal("-0.1".parse().unwrap())),
            ("close_threshold".into(), Decimal("0.1".parse().unwrap())),
        ],
    );
}

// 同一组冻结权重改为低于 -2 开多、高于 2 平多。卖出限价高于三日最高价。
pub(crate) fn bind_reverse(request: &mut Value) {
    use super::StrategyParameter::{Decimal, Integer};
    bind_weighted(request);
    let records = request["factors"].clone();
    let entry = if request["profile"] == super::SPOT {
        crate::admission::SPOT_BLEND_ENTRY
    } else {
        crate::admission::USDM_BLEND_ENTRY
    };
    bind_strategy(
        request,
        entry,
        records,
        [
            ("sell_limit".to_owned(), Decimal("70000".parse().unwrap())),
            ("signal_direction".to_owned(), Integer(-1)),
            ("open_threshold".to_owned(), Decimal("-2".parse().unwrap())),
            ("close_threshold".to_owned(), Decimal("2".parse().unwrap())),
        ],
    );
}

fn bind_components(request: &mut Value, records: Value, weights: &[(&str, i64)]) {
    use super::StrategyParameter;
    use crate::admission::{SPOT_BLEND_ENTRY, USDM_BLEND_ENTRY};
    let entry = if request["profile"] == super::SPOT {
        SPOT_BLEND_ENTRY
    } else {
        USDM_BLEND_ENTRY
    };
    bind_strategy(
        request,
        entry,
        records,
        weights.iter().map(|&(name, tenths)| {
            (
                format!("weight_q18_{name}"),
                StrategyParameter::Integer(tenths * 100_000_000_000_000_000),
            )
        }),
    );
}

fn bind_strategy(
    request: &mut Value,
    entry: &str,
    records: Value,
    parameters: impl IntoIterator<Item = (String, super::StrategyParameter)>,
) {
    use super::{FactorBinding, StrategyDefinition, StrategyParameter, StrategySchedule};
    let original = StrategyDefinition::from_record(&request["definition"]).unwrap();
    let mut params = original.params().clone();
    params.remove("open_at_ns");
    params.remove("close_at_ns");
    if request["profile"] == super::SPOT {
        params.insert(
            "sell_limit".into(),
            StrategyParameter::Decimal("59600".parse().unwrap()),
        );
    }
    params.extend(parameters);
    if params.contains_key("buy_offset_bps") {
        params.remove("buy_limit");
        params.remove("sell_limit");
    }
    let factors = crate::admission::minute_factors(entry, &records, 4320).unwrap();
    let manifest = super::registry_for_executable(super::executable_fingerprint().unwrap())
        .unwrap()
        .artifact_manifest(entry)
        .unwrap();
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        sha256_hex(&manifest),
        factors
            .iter()
            .map(|factor| {
                (
                    factor.expression.name().to_owned(),
                    FactorBinding {
                        revision: factor.revision.clone(),
                        expression_sha256: factor.expression_sha256(),
                    },
                )
            })
            .collect(),
        params,
        original.input().clone(),
    )
    .unwrap()
    .to_record();
    let model = super::run_model(
        request["profile"].as_str().unwrap(),
        &request["model"]["source_rules"],
        &definition,
        Some(&request["model"]["initial_cash"]),
        request["start_ns"].as_i64().unwrap(),
        request["end_ns"].as_i64().unwrap(),
    )
    .unwrap();
    assert_eq!(model["entry_point"], entry);
    assert!(model.get("open_at_ns").is_none() && model.get("close_at_ns").is_none());
    request["definition"] = definition;
    request["model"] = model;
    request["factors"] = records;
}

// 使用真实回调，空仓验证账户不接受订单。分页重开仍须与向量计算及中点恢复逐行一致。
pub(crate) fn check_weighted_window(request: &Value, replay: &dyn super::MinuteReplay) {
    let model = &request["model"];
    let (callback, factors) = crate::admission::minute_callback(
        model["entry_point"].as_str().unwrap(),
        request["artifact"].as_str().unwrap(),
        &request["definition"],
        &request["factors"],
        replay,
        &super::calendar(request["profile"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    let report = crate::worker::spot::validate_minute(
        replay,
        &callback,
        &factors,
        &model["initial_cash"].as_str().unwrap().parse().unwrap(),
        model,
    )
    .unwrap();
    if [
        "take_profit_r_milli",
        "profit_lock_r_milli",
        "trailing_stop_r_milli",
        "trailing_giveback_bps",
        "progress_check_bars",
        "stagnation_bars",
        "stop_size_bps",
        "loss_size_bps",
        "drawdown_size_bps",
        "daily_loss_size_bps",
        "daily_drawdown_size_bps",
        "daily_loss_reduce_bps",
        "daily_drawdown_reduce_bps",
        "exit_on_daily_loss",
        "exit_on_daily_drawdown",
        "stop_cooldown_bars",
        "fresh_reentry_confirm",
        "recovery_r_milli",
    ]
    .iter()
    .any(|k| request["definition"]["params"].get(*k).is_some())
    {
        // 动量只回看一根收盘。ATR 使用当前已闭合值，14 个真实波幅需 15 根成交柱。
        if request["definition"]["params"]
            .get("stop_atr_milli")
            .is_some()
        {
            assert_eq!(report["minimum_observations"], json!([15, 1]));
            assert_eq!(report["complete_rows"], 4306);
        } else {
            assert_eq!(report["minimum_observations"], json!([1]));
            assert_eq!(report["complete_rows"], 4319);
        }
    } else if request["definition"]["params"]
        .get("partial_close_bps")
        .is_some()
        && request["definition"]["params"].get("conditions").is_some()
    {
        assert_eq!(report["minimum_observations"], json!([1]));
        assert_eq!(report["complete_rows"], 4319);
    } else if request["definition"]["params"].get("open_at_ns").is_some()
        || (request["definition"]["params"].get("conditions").is_some()
            && request["factors"].get("close").is_some()
            && request["factors"].as_object().unwrap().len() == 1)
    {
        assert_eq!(report["minimum_observations"], json!([1]));
        assert_eq!(report["complete_rows"], 4320);
    } else if request["definition"]["params"]["cooldown_bars"]["integer"] == 2160
        || request["definition"]["params"]
            .get("max_daily_entries")
            .is_some()
    {
        let f = &request["factors"];
        let (mut minima, n) = if f.get("fast").is_some() {
            (json!([5, 1, 20, 60]), 60)
        } else if f.get("macd_gold_cross").is_some() {
            (json!([35, 35, 1, 60]), 60)
        } else if f.get("donchian_upper").is_some() {
            (json!([20, 20, 1, 60]), 60)
        } else {
            (json!([20, 20, 1]), 21)
        };
        if f.get("atr").is_some() {
            minima.as_array_mut().unwrap().insert(0, json!(15));
        }
        assert_eq!(report["minimum_observations"], minima);
        assert_eq!(report["complete_rows"], 4321 - n);
    } else if request["definition"]["params"].get("conditions").is_some() {
        let minima = if request["factors"].as_object().unwrap().len() == 2 {
            json!([20, 1])
        } else {
            json!([20, 20, 1])
        };
        assert_eq!(report["minimum_observations"], minima);
        assert_eq!(
            report["complete_rows"],
            if request["factors"].get("bbands_lower").is_some() {
                4301
            } else {
                4300
            }
        );
    } else if request["factors"].get("entry_signal").is_some() {
        assert_eq!(report["minimum_observations"], json!([35, 35]));
        assert_eq!(report["complete_rows"], 4286);
    } else if request["factors"].as_object().unwrap().len() == 2 {
        assert_eq!(report["minimum_observations"], json!([5, 20]));
        assert_eq!(report["complete_rows"], 4301);
    } else if request["factors"].get("bbands_upper").is_some() {
        assert_eq!(report["minimum_observations"], json!([20, 20, 20, 1]));
        assert_eq!(report["complete_rows"], 4301);
    } else if request["factors"].get("macd_bar").is_some() {
        assert_eq!(report["minimum_observations"], json!([34, 34, 35, 34, 35]));
        assert_eq!(report["complete_rows"], 4286);
    } else if request["factors"].get("signal").is_some() {
        assert_eq!(report["minimum_observations"], json!([6]));
        assert_eq!(report["complete_rows"], 4315);
    } else if request["factors"].get("atr").is_some() {
        assert_eq!(report["minimum_observations"], json!([1, 6, 1]));
        assert_eq!(report["complete_rows"], 4315);
    } else if request["factors"].get("bop").is_some() {
        assert_eq!(report["minimum_observations"], json!([1, 6, 2]));
        assert_eq!(report["complete_rows"], 4315);
    } else if request["factors"].get("ema").is_some() {
        assert_eq!(report["minimum_observations"], json!([5, 5, 6, 6]));
        assert_eq!(report["complete_rows"], 4315);
    } else {
        assert_eq!(report["minimum_observations"], json!([5, 1, 20]));
        assert_eq!(report["complete_rows"], 4301);
    }
    assert_eq!(report["callback_count"], 4320);
}

// 12 月 3 日 00:20 第一个有效信号为正，00:43 转负。两市场首次卖单都需等待多根柱，
// 成交当根回调即重新开多。第二笔卖单未触价，跨两个日界仍只挂一笔，排空时到期。
pub(crate) fn check_weighted_events(events: &[&Value], spot: bool) {
    let sell = if spot { 106_i64 } else { 123 };
    check_weighted_orders(
        events,
        spot,
        &[
            (20, 21, "BUY", "59900.00"),
            (43, sell, "SELL", "59600.00"),
            (sell, sell + 1, "BUY", "59900.00"),
        ],
        Some((133, "SELL")),
    );
}

pub(crate) fn check_weighted_orders(
    events: &[&Value],
    spot: bool,
    trades: &[(i64, i64, &str, &str)],
    last: Option<(i64, &str)>,
) {
    let start = (DECEMBER + 2 * DAY_MS) * 1_000_000;
    let at = |minute| start + minute * super::MINUTE;
    let mut admits = events.iter().filter(|row| row["op"] == "ADMIT");
    let mut fills = events.iter().filter(|row| row["op"] == "FILL");
    for &(decision, filled, side, price) in trades {
        let order = admits.next().unwrap();
        assert_eq!(order["time"], at(decision));
        let request = &order["payload"]["request"];
        assert_eq!(request["side"], side);
        let row = fills.next().unwrap();
        assert_eq!(row["payload"]["order"], order["payload"]["order"]);
        let broker = if spot {
            &row["broker_record"]
        } else {
            &row["payload"]["broker"]["record"]
        };
        let fill = &broker["payload"]["fill"];
        assert_eq!(fill["ts_event"]["unix_nanos"], at(filled));
        assert_eq!(fill["price"]["value"], price);
        assert_eq!(
            fill["quantity"]["value"],
            if spot { "0.00300" } else { "0.002" }
        );
    }
    assert!(fills.next().is_none());
    let mut terminals = events.iter().filter(|row| row["op"] == "TERMINAL");
    let Some(last) = last else {
        assert!(admits.next().is_none() && terminals.next().is_none());
        return;
    };
    let pending = admits.next().unwrap();
    assert_eq!(pending["time"], at(last.0));
    assert_eq!(pending["payload"]["request"]["side"], last.1);
    assert!(admits.next().is_none());
    let expired = terminals.next().unwrap();
    assert!(terminals.next().is_none());
    assert_eq!(expired["payload"]["order"], pending["payload"]["order"]);
    assert_eq!(expired["time"], at(4320) + if spot { 1 } else { 1000 });
    let status = if spot {
        &expired["payload"]["outcome"]
    } else {
        &expired["payload"]["broker"]["record"]["kind"]
    };
    assert_eq!(status, "EXPIRED");
}

// 仅给本组固定摘要的离线输入计逻辑字节，未计分配器、树节点空位和调用方另存的历史。
// 与插件的 official_day::verified_csv 一致。解压时同时保留 ZIP、校验文件和临时 CSV，
// 日档 open 还会复制 CSV。归档本身按成员上限和最长月份的分钟索引单独预留。
const MEMBER: usize = 16 << 20;
const CHECKSUM: usize = 4096;
const OPEN: MemoryCharge = MemoryCharge {
    workspace: MEMBER + 1,
    transfer: MEMBER + CHECKSUM,
    candidate: 0,
};
const ARCHIVE: usize = MEMBER
    + (31_usize * 1440).next_power_of_two() * size_of::<i64>()
    + 64
    + size_of::<UsdmMinuteArchive>();
// 清单 54,351 字节，最大资金费响应 94,968 字节。每个输入字节至多对应一个 JSON 节点。
const DOCUMENT: usize = 128 << 10;
const SLOT: usize = size_of::<(String, Value)>();
const PARSED: usize = DOCUMENT * (SLOT + 2);
const CATALOG: usize = 4 * PARSED;
// 固定模型每行最多按 128 个键值槽和 4 KiB 文本计，交付前再逐行核实。
// 同时覆盖规范页、成交柱转码时的类型对象及参考价配对复核时的副本。
pub(super) use super::super::market_memory::{BAR_WINDOW, ROW, slots_and_text};
const DAY: MemoryCharge = MemoryCharge {
    workspace: BAR_WINDOW + (2 * 1440 + 3) * ROW,
    transfer: (3 * 1440 + 3) * ROW,
    candidate: 0,
};

// 调用方先持有对应的预留。限制打开的同一文件，拒绝读取期间的截断和追加。
fn bounded(path: impl AsRef<Path>, limit: usize) -> Vec<u8> {
    let path = path.as_ref();
    let mut file = fs::File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let len = usize::try_from(file.metadata().unwrap().len()).unwrap();
    assert!(len <= limit);
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes).unwrap();
    assert_eq!(file.read(&mut [0]).unwrap(), 0);
    bytes
}

fn document(path: impl AsRef<Path>, pin: &str) -> Value {
    let bytes = bounded(path, DOCUMENT);
    assert_eq!(sha256_hex(&bytes), pin);
    let value = read_json(&bytes).unwrap();
    assert!(bytes.len() + slots_and_text(&value) <= PARSED);
    value
}

// 依次固定日档清单和含左右邻的资金费整页。六份响应的分页与游标由插件独立核对。
const PINS: [(&str, &str); 5] = [
    (
        "9573ac6768bd7b737a3023bb5d424348544a7431b72a5c6bc13f55519df2f7ce",
        "480fb0679d7953eba1593cc3368e7e4d945072ed5ef03eaef431f2b42db7eed5",
    ),
    (
        "fe27ddbee744d3505197fbef909ca52d089623b73a5c204673ac039a89bf3b4d",
        "0ccbbfb399f328608156c6b0d0dfa114234aa850cd6737de8889e4109a59c669",
    ),
    (
        "b6a9854b1b976f48cf48096c41f3aa69af583fd4eaaca8621aab318ebc1bf904",
        "1523351cc2ef3597643ef37a77d8bc15890d4423db7929fb6d7b7ea4f8f7d075",
    ),
    (
        "3e0e48e96f428a9897f1ceb91f1d454a016633302f0f10f9e3d7f283f08c885c",
        "6f3b6ed92fb8c021d95a8542b4d2699cefe3c6a6e0725577ae737ce2912776d4",
    ),
    (
        "b352d2db8affeb86ed66a5918b2d293fe1e56e79bf65b19fdf52943371e1b29d",
        "eeb8ea97680dd46122395c0417043384aafad61069cf663d3d11e3708e586baa",
    ),
];

struct Day {
    dir: PathBuf,
    manifest: Value,
    start: i64,
    end: i64,
    funding_sha: &'static str,
}

fn days() -> impl Iterator<Item = Day> {
    PINS.into_iter().enumerate().map(|(i, (pin, funding_sha))| {
        let date = format!("2026-12-{:02}", i + 1);
        let dir = Path::new(ROOT).join(format!("binance-{date}"));
        let path = if i == 0 {
            Path::new(ROOT).join("usdm-official-day-sources-2026-12-01.json")
        } else {
            dir.join("archives.json")
        };
        let manifest = document(path, pin);
        assert_eq!(manifest["utc_day"], date);
        let start = DECEMBER + i as i64 * DAY_MS;
        Day {
            dir,
            manifest,
            start,
            end: start + DAY_MS,
            funding_sha,
        }
    })
}

// 三日快测和扩窗共用 12 月 6 日零点这个右开边界。资金费重开时使用相同日档。
fn daily_tail(count: usize) -> impl Iterator<Item = Day> {
    days().skip(PINS.len().saturating_sub(count))
}

impl Day {
    fn archive(&self, role: &str) -> (Vec<u8>, Vec<u8>, &Value) {
        let dir = self.dir.join(role);
        (
            bounded(dir.join("official-zip.body"), MEMBER),
            bounded(dir.join("official-checksum.body"), CHECKSUM),
            &self.manifest["archives"][role],
        )
    }

    fn futures(
        &self,
        pool: &MemoryManager,
        kind: UsdmArchiveKind,
    ) -> Result<UsdmMinuteArchive, MemoryError> {
        let role = match kind {
            UsdmArchiveKind::Contract => "contract",
            UsdmArchiveKind::Mark => "mark",
            UsdmArchiveKind::Index => "index",
        };
        let _open = pool.try_reserve(OPEN)?;
        let (zip, checksum, pin) = self.archive(role);
        Ok(UsdmMinuteArchive::open_official_day(
            &zip,
            &checksum,
            &OfficialUsdmDayPins {
                zip_uri: pin["zip_uri"].as_str().unwrap(),
                archive_sha256: pin["zip_sha256"].as_str().unwrap(),
                checksum_sha256: pin["checksum_sha256"].as_str().unwrap(),
                member_sha256: pin["csv_sha256"].as_str().unwrap(),
            },
            self.start,
            kind,
        )
        .unwrap())
    }

    fn visit(
        &self,
        pool: &MemoryManager,
        instrument: &OnlyInstrument,
        consume: &mut impl FnMut(i64, Vec<Value>, Value),
    ) -> Result<(), MemoryError> {
        let _archives = pool.try_reserve(MemoryCharge::workspace(3 * ARCHIVE))?;
        let _page = pool.try_reserve(DAY)?;
        let mut funding = Vec::with_capacity(3);
        self.append_funding(instrument, &mut funding);
        consume_day(
            instrument,
            self.start,
            &self.futures(pool, UsdmArchiveKind::Contract)?,
            &self.futures(pool, UsdmArchiveKind::Mark)?,
            &self.futures(pool, UsdmArchiveKind::Index)?,
            funding,
            consume,
        );
        Ok(())
    }

    fn append_funding(&self, instrument: &OnlyInstrument, rows: &mut Vec<Value>) {
        let body = bounded(self.dir.join("funding/www-funding-rate.body"), DOCUMENT);
        assert_eq!(sha256_hex(&body), self.funding_sha);
        let history = OfficialFundingHistory::open(&body, self.funding_sha, "BTCUSDT").unwrap();
        let raw = read_json(&body).unwrap();
        let entries = raw.as_array().unwrap();
        assert_eq!(entries.len(), 5);
        // 左右邻仅对照原件，不得在相邻日重复结算。首笔可能晚于 UTC 零点。
        for (i, entry) in entries[1..4].iter().enumerate() {
            let slot = self.start + i as i64 * SLOT_MS;
            let exact = entry["fundingTime"].as_i64().unwrap();
            rows.push(funding_row(&history, instrument, slot, exact));
        }
    }
}

fn funding_row(
    history: &OfficialFundingHistory<'_>,
    instrument: &OnlyInstrument,
    slot: i64,
    exact: i64,
) -> Value {
    assert!((slot..slot + 60_000).contains(&exact));
    let ns = exact * 1_000_000;
    let timing = FundingTiming::from_record(&json!({
        "version":1, "kind":"CONTROLLED_REPLAY", "slot_ns":slot * 1_000_000,
        "exact_ns":ns, "observed_ns":ns, "cutoff_ns":ns,
        "rule_version":TIMING,"before":[],"after":[]
    }))
    .unwrap();

    history
        .controlled_source_row(instrument.specification().instrument_id(), VERSION, &timing)
        .unwrap()
}

const SPOT_EXCHANGE_SHA256: &str =
    "d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8";

fn spot_symbol() -> Value {
    let raw = fs::read(Path::new(ROOT).join("binance-2026-12-01/spot/exchangeInfo.json")).unwrap();
    assert_eq!(sha256_hex(&raw), SPOT_EXCHANGE_SHA256);
    let mut snapshot = read_json(&raw).unwrap();
    let symbol = snapshot["symbols"][0].take();
    assert_eq!(symbol["symbol"], "BTCUSDT");
    symbol
}

impl Day {
    fn spot(&self) -> SpotMinuteArchive {
        let (zip, checksum, pin) = self.archive("spot");
        SpotMinuteArchive::open_official_day(
            &zip,
            &checksum,
            &OfficialSpotDayPins {
                archive_sha256: pin["zip_sha256"].as_str().unwrap(),
                checksum_sha256: pin["checksum_sha256"].as_str().unwrap(),
                member_sha256: pin["csv_sha256"].as_str().unwrap(),
            },
            self.start,
        )
        .unwrap()
    }
}

pub(crate) fn spot() -> Vec<OnlyBar> {
    let instrument = spot_normalize::instrument(&spot_symbol()).unwrap();
    days()
        .flat_map(|day| {
            day.spot()
                .bars(&instrument, day.start, day.end)
                .unwrap()
                .into_bars()
        })
        .collect()
}

/// 只提供已按官方 ZIP、校验文件和 CSV 摘要重开的成交柱。研究不使用资金费或标记价。
pub(crate) fn research_days(perpetual: bool) -> Vec<Vec<OnlyBar>> {
    let instrument = if perpetual {
        usdm_instrument()
    } else {
        spot_normalize::instrument(&spot_symbol()).unwrap()
    };
    let memory = pool();
    days()
        .skip(2)
        .map(|day| {
            if perpetual {
                day.futures(&memory, UsdmArchiveKind::Contract)
                    .unwrap()
                    .bars(&instrument, day.start, day.end)
                    .unwrap()
            } else {
                day.spot()
                    .bars(&instrument, day.start, day.end)
                    .unwrap()
                    .into_bars()
            }
        })
        .collect()
}

fn usdm_instrument() -> OnlyInstrument {
    let record = document(
        Path::new(ROOT).join("usdm-instrument-v1.json"),
        "635595644baf34b88c85972eae5be1b8839dd56adaa39b8520e5c026db615e0e",
    );
    OnlyInstrument::from_record(&record).unwrap()
}

// 同一清单绑定 24 个月、两份补日、三个完整结算响应。末五日保留原日档及分页身份。
const MANIFEST: &str = "cea9c80b42f347f467b656c15bf91e2e64ebc6827a7f78f269a0bfd085c46284";
const SLOT_MS: i64 = 28_800_000;

/// 四路共享一个读取池，返回逻辑预留峰值。消费端同步返回后才构造次日规范行。
/// 消费端如继续持有收到的数据，须自行计入后续阶段。
pub(super) fn visit_days(
    root: Option<&Path>,
    count: usize,
    consume: impl FnMut(i64, Vec<Value>, Value),
) -> usize {
    let pool = pool();
    read(&pool, root, count, consume);
    let usage = pool.usage();
    assert_eq!(usage.reserved, MemoryCharge::default());
    usage.peak_bytes
}

pub(super) fn pool() -> MemoryManager {
    MemoryManager::new(super::super::market_memory::BUDGET).unwrap()
}

pub(super) fn read(
    pool: &MemoryManager,
    root: Option<&Path>,
    count: usize,
    mut consume: impl FnMut(i64, Vec<Value>, Value),
) {
    assert!(matches!(count, 3 | 5..=730));
    let catalog = Catalog::new(pool, root);
    let mut next = DECEMBER - (count as i64 - 5) * DAY_MS;
    let mut deliver = |day, bars, references| {
        assert_eq!(day, next);
        consume(day, bars, references);
        next += DAY_MS;
    };
    if root.is_some() {
        let mut contract = Prices::new(UsdmArchiveKind::Contract);
        let mut mark = Prices::new(UsdmArchiveKind::Mark);
        let mut index = Prices::new(UsdmArchiveKind::Index);
        catalog.prefix_funding(count, |day, funding| {
            let _page = pool.try_reserve(DAY).unwrap();
            consume_day(
                &catalog.instrument,
                day,
                contract.open(&catalog, day),
                mark.open(&catalog, day),
                index.open(&catalog, day),
                funding,
                &mut deliver,
            );
        });
    } else {
        assert!(matches!(count, 3 | 5));
    }
    for day in daily_tail(count) {
        day.visit(pool, &catalog.instrument, &mut deliver).unwrap();
    }
    assert_eq!(next, DECEMBER + 5 * DAY_MS);
}

#[test]
fn four_sources_share_one_day_budget_until_delivery() {
    let needed = CATALOG + 3 * ARCHIVE + DAY.total().unwrap() + OPEN.total().unwrap();
    let pool = MemoryManager::new(needed + 1).unwrap();
    let mut other = pool.try_reserve(MemoryCharge::workspace(2)).unwrap();
    {
        let _catalog = pool.try_reserve(MemoryCharge::workspace(CATALOG)).unwrap();
        let instrument = usdm_instrument();
        let day = days().next().unwrap();
        // 少一字节时不得交付不完整的一天，已经取得的临时预留也要归还。
        let before = pool.usage().reserved;
        assert_eq!(
            day.visit(&pool, &instrument, &mut |_, _, _| panic!("不应交付")),
            Err(MemoryError::CapacityUnavailable)
        );
        assert_eq!(pool.usage().reserved, before);
        for spare in [0, 1] {
            other.resize(MemoryCharge::workspace(1 - spare)).unwrap();
            let mut delivered = 0;
            day.visit(&pool, &instrument, &mut |at, bars, prices| {
                assert_eq!((at, bars.len()), (DECEMBER, 1440));
                assert_eq!(prices["FUNDING"].as_array().unwrap().len(), 3);
                assert_eq!(
                    pool.usage().available_bytes(),
                    OPEN.total().unwrap() + spare
                );
                delivered += 1;
            })
            .unwrap();
            assert_eq!(delivered, 1);
            assert_eq!(
                pool.usage().reserved,
                MemoryCharge::workspace(CATALOG + 1 - spare)
            );
        }
    }
    assert_eq!(pool.usage().peak_bytes, needed + 1);
    assert_eq!(pool.usage().reserved, MemoryCharge::default());
}

// 按键值槽及实际文本容量复核固定夹具的预留。数组计入未使用的槽位。

fn consume_day(
    instrument: &OnlyInstrument,
    day: i64,
    contract: &UsdmMinuteArchive,
    mark: &UsdmMinuteArchive,
    index: &UsdmMinuteArchive,
    funding: Vec<Value>,
    consume: &mut impl FnMut(i64, Vec<Value>, Value),
) {
    let end = day + DAY_MS;
    let bars = contract.bars(instrument, day, end).unwrap();
    assert_eq!(bars.len(), 1440);
    let bars: Vec<_> = bars
        .into_iter()
        .enumerate()
        .map(|(i, bar)| {
            let open = day + i as i64 * 60_000;
            assert_eq!(
                bar.bar_start().timestamp().total_nanoseconds(),
                i128::from(open) * 1_000_000
            );
            assert_eq!(
                bar.bar_end().timestamp().total_nanoseconds(),
                i128::from(open + 60_000) * 1_000_000
            );
            assert_eq!(bar.ts_init(), bar.bar_end());
            bar.to_record()
        })
        .collect();
    let mut references = json!({});
    for (role, archive) in [("MARK", mark), ("INDEX", index)] {
        let rows = archive
            .funding_sim_reference_rows(instrument, day, end, VERSION, 0)
            .unwrap();
        assert_eq!(rows.len(), 1440);
        references[role] = Value::Array(rows);
    }
    assert_eq!(funding.len(), 3);
    references["FUNDING"] = Value::Array(funding);
    for rows in [
        &bars,
        references["MARK"].as_array().unwrap(),
        references["INDEX"].as_array().unwrap(),
        references["FUNDING"].as_array().unwrap(),
    ] {
        assert!(rows.iter().all(|row| slots_and_text(row) <= ROW));
    }
    consume(day, bars, references)
}

// 日档和月档都从固定清单重开。共享清单与标的，不保留解码后的整窗。
pub(super) struct Catalog {
    pool: MemoryManager,
    root: Option<PathBuf>,
    manifest: Value,
    instrument: OnlyInstrument,
    _memory: MemoryReservation,
}

impl Catalog {
    pub(super) fn new(pool: &MemoryManager, root: Option<&Path>) -> Self {
        let _memory = pool
            .try_reserve(MemoryCharge::workspace(
                CATALOG + usize::from(root.is_some()) * PARSED,
            ))
            .unwrap();
        Self {
            pool: pool.clone(),
            root: root.map(Path::to_owned),
            manifest: root
                .map(|dir| document(dir.join("manifest.json"), MANIFEST))
                .unwrap_or(Value::Null),
            instrument: usdm_instrument(),
            _memory,
        }
    }

    pub(super) fn funding(&self, count: usize, mut consume: impl FnMut(i64, Vec<Value>)) {
        if self.root.is_some() {
            self.prefix_funding(count, &mut consume);
        }
        for day in daily_tail(count) {
            let _page = self
                .pool
                .try_reserve(MemoryCharge::workspace(3 * ROW))
                .unwrap();
            let mut rows = Vec::with_capacity(3);
            day.append_funding(&self.instrument, &mut rows);
            consume(day.start, rows);
        }
    }

    fn prefix_funding(&self, count: usize, mut consume: impl FnMut(i64, Vec<Value>)) {
        let root = self.root.as_ref().unwrap();
        let instrument = &self.instrument;
        let manifest = &self.manifest;
        // 三页持久解析对象、一页临时对照、三页原件、结算索引、15 个重叠槽与在途的三个槽。
        let _pages = self
            .pool
            .try_reserve(MemoryCharge::workspace(
                4 * PARSED + 3 * DOCUMENT + 2190 * size_of::<(usize, i64)>() + 18 * ROW,
            ))
            .unwrap();
        let start = DECEMBER - (count as i64 - 5) * DAY_MS;
        // 保留三份资金费原始响应、解析记录和时点索引。按当天实际毫秒生成结算记录。
        let pages = manifest["funding"].as_array().unwrap();
        assert_eq!(pages.len(), 3);
        let bodies: Vec<_> = pages
            .iter()
            .map(|page| {
                let bytes = bounded(
                    root.join(page["file"].as_str().unwrap())
                        .with_extension("body"),
                    DOCUMENT,
                );
                assert_eq!(sha256_hex(&bytes), page["body_sha256"]);
                bytes
            })
            .collect();
        let mut expected = DECEMBER - 725 * DAY_MS;
        let mut tail = Vec::new();
        let mut times = Vec::with_capacity((count - 5) * 3);
        let mut histories = Vec::new();
        let mut negative = 0;
        for (page, body) in pages.iter().zip(&bodies) {
            let history = OfficialFundingHistory::open(
                body,
                page["body_sha256"].as_str().unwrap(),
                "BTCUSDT",
            )
            .unwrap();
            let raw = read_json(body).unwrap();
            assert!(slots_and_text(&raw) <= PARSED);
            let entries = raw.as_array().unwrap();
            assert_eq!(entries.len() as u64, page["rows"]);
            for entry in entries {
                let exact = entry["fundingTime"].as_i64().unwrap();
                negative += usize::from(entry["fundingRate"].as_str().unwrap().starts_with('-'));
                assert!((expected..expected + 60_000).contains(&exact));
                if expected >= DECEMBER {
                    tail.push(entry.clone());
                } else if expected >= start {
                    times.push((histories.len(), exact));
                }
                expected += SLOT_MS;
            }
            histories.push(history);
        }
        assert_eq!(expected, DECEMBER + 5 * DAY_MS);
        assert_eq!(negative as u64, manifest["negative_funding_slots"]);
        let (groups, rest) = tail.as_chunks::<3>();
        assert!(rest.is_empty());
        assert_eq!(groups.len(), PINS.len());
        for (day, chunk) in days().zip(groups) {
            let rows = document(
                day.dir.join("funding/www-funding-rate.body"),
                day.funding_sha,
            );
            assert_eq!(&rows.as_array().unwrap()[1..4], chunk);
        }
        let mut times = times.into_iter();

        for day in (start..DECEMBER).step_by(DAY_MS as usize) {
            let funding = (0..3)
                .map(|i| {
                    let (page, exact) = times.next().unwrap();
                    funding_row(&histories[page], instrument, day + i * SLOT_MS, exact)
                })
                .collect();
            consume(day, funding);
        }
        assert!(times.next().is_none());
    }
}

struct Archive {
    from: i64,
    end: i64,
    data: UsdmMinuteArchive,
    _memory: MemoryReservation,
}

// 每个价格序列最多保留当前月。缺日补件与当月档并存，29 日之后继续使用原月档。
pub(super) struct Prices {
    kind: UsdmArchiveKind,
    month: Option<Archive>,
    daily: Option<Archive>,
}

impl Prices {
    pub(super) fn new(kind: UsdmArchiveKind) -> Self {
        Self {
            kind,
            month: None,
            daily: None,
        }
    }

    pub(super) fn bars(&mut self, catalog: &Catalog, day: i64) -> Vec<OnlyBar> {
        self.open(catalog, day)
            .bars(&catalog.instrument, day, day + DAY_MS)
            .unwrap()
    }

    pub(super) fn references(&mut self, catalog: &Catalog, day: i64) -> Vec<Value> {
        self.open(catalog, day)
            .funding_sim_reference_rows(&catalog.instrument, day, day + DAY_MS, VERSION, 0)
            .unwrap()
    }

    fn open(&mut self, catalog: &Catalog, day: i64) -> &UsdmMinuteArchive {
        self.daily = None;
        if self
            .month
            .as_ref()
            .is_some_and(|m| !(m.from..m.end).contains(&day))
        {
            self.month = None;
        }
        let pool = &catalog.pool;
        if day >= DECEMBER {
            let _memory = pool.try_reserve(MemoryCharge::workspace(ARCHIVE)).unwrap();
            let daily = days().nth(((day - DECEMBER) / DAY_MS) as usize).unwrap();
            assert_eq!(daily.start, day);
            let data = daily.futures(pool, self.kind).unwrap();
            return &self
                .daily
                .insert(Archive {
                    from: day,
                    end: day + DAY_MS,
                    data,
                    _memory,
                })
                .data;
        }
        let date = OnlyTimestamp::from_unix_millis(day.into())
            .to_datetime_exact()
            .unwrap()
            .date();
        let first = day - i64::from(date.day() - 1) * DAY_MS;
        let supplement = self.kind != UsdmArchiveKind::Contract
            && (date.year(), date.month(), date.day()) == (2026, 6, 29);
        let target = if supplement {
            &mut self.daily
        } else {
            &mut self.month
        };
        let kind = self.kind;
        &target
            .get_or_insert_with(|| {
                let _memory = pool.try_reserve(MemoryCharge::workspace(ARCHIVE)).unwrap();
                let period = if supplement {
                    "2026-06-29".to_owned()
                } else {
                    format!("{:04}-{:02}", date.year(), date.month())
                };
                let role = match kind {
                    UsdmArchiveKind::Contract => "contract",
                    UsdmArchiveKind::Mark => "mark",
                    UsdmArchiveKind::Index => "index",
                };
                let key = format!("{period}/{role}");
                let dir = catalog.root.as_ref().unwrap().join(&key);
                let pin = &catalog.manifest["archives"][&key];
                let _open = pool.try_reserve(OPEN).unwrap();
                let zip = bounded(dir.join("official-zip.body"), MEMBER);
                let checksum = bounded(dir.join("official-checksum.body"), CHECKSUM);
                let zip_uri = pin["archive"].as_str().unwrap();
                let archive_sha256 = pin["zip_sha256"].as_str().unwrap();
                let checksum_sha256 = pin["checksum_sha256"].as_str().unwrap();
                let member_sha256 = pin["csv_sha256"].as_str().unwrap();
                let data = if supplement {
                    UsdmMinuteArchive::open_official_day(
                        &zip,
                        &checksum,
                        &OfficialUsdmDayPins {
                            zip_uri,
                            archive_sha256,
                            checksum_sha256,
                            member_sha256,
                        },
                        day,
                        kind,
                    )
                } else {
                    UsdmMinuteArchive::open_official_month(
                        &zip,
                        &checksum,
                        &OfficialUsdmMonthPins {
                            zip_uri,
                            archive_sha256,
                            checksum_sha256,
                            member_sha256,
                        },
                        first,
                        kind,
                    )
                }
                .unwrap_or_else(|err| panic!("{key}: {err:?}"));
                Archive {
                    from: first,
                    end: first + i64::from(date.days_in_month()) * DAY_MS,
                    data,
                    _memory,
                }
            })
            .data
    }
}

// 只累计已经规范化的实际记录，逐日释放。不包含分配器、树节点空位及副本。
pub(super) fn value_bytes(value: &Value) -> usize {
    std::mem::size_of::<Value>()
        + match value {
            Value::Object(map) => map
                .iter()
                .map(|(key, v)| std::mem::size_of::<String>() + key.len() + value_bytes(v))
                .sum(),
            Value::Array(items) => items.iter().map(value_bytes).sum(),
            Value::String(s) => s.len(),
            _ => 0,
        }
}

pub(crate) fn verify_two_year_inputs(root: &Path) {
    use std::io::Write;
    let begin = std::time::Instant::now();
    let mut stats = std::collections::BTreeMap::<String, (usize, usize, usize)>::new();
    let mut next = DECEMBER - 725 * DAY_MS;
    let mut largest = 0;
    let peak = visit_days(Some(root), 730, |day, bars, refs| {
        assert_eq!(day, next);
        next += DAY_MS;
        // 与连续回测共用实际的分钟、可见时点和结算配对校验，日末即释放该片。
        super::curve::check_references(&refs, day * 1_000_000, next * 1_000_000, VERSION).unwrap();
        let mut size = 0;
        for role in ["CONTRACT", "MARK", "INDEX", "FUNDING"] {
            let values = if role == "CONTRACT" {
                &bars
            } else {
                refs[role].as_array().unwrap()
            };
            let (n, json_bytes, bytes) = stats.entry(role.to_owned()).or_default();
            *n += values.len();
            for row in values {
                *json_bytes += onlyalpha_json::compact_len(row);
                let row_bytes = value_bytes(row);
                *bytes += row_bytes;
                size += row_bytes;
            }
        }
        largest = largest.max(size);
    });
    assert_eq!(next, DECEMBER + 5 * DAY_MS);
    writeln!(
        std::io::stderr().lock(),
        "usdm_slices=730 largest_day_value_min_bytes={largest} loader_reserved_peak_bytes={peak}"
    )
    .unwrap();
    assert_eq!(stats.len(), 4);
    for (role, (n, json_bytes, bytes)) in stats {
        assert_eq!(n, if role == "FUNDING" { 2190 } else { 1_051_200 });
        writeln!(
            std::io::stderr().lock(),
            "usdm_inputs={role} rows={n} compact_bytes={json_bytes} value_min_bytes={bytes}"
        )
        .unwrap();
    }
    writeln!(
        std::io::stderr().lock(),
        "usdm_inputs_elapsed={:?}",
        begin.elapsed()
    )
    .unwrap();
}
