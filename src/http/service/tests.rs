use super::*;
use crate::http::routes;
use reqwest::{Client, StatusCode};
use std::collections::BTreeSet;

const READ: &str = "observe-only-protocol-test-credential";
const WRITE: &str = "operate-only-protocol-test-credential";
const ID: &str = "cba193dd-caf1-4132-b358-fe19a36c659a";
const PREP: &str = "27571d59-290f-41c1-ad0f-f9944b553e21";

fn config() -> Value {
    json!([
        {"subject":"reader","token_sha256":sha256_hex(READ.as_bytes()),"access":"observe"},
        {"subject":"writer","token_sha256":sha256_hex(WRITE.as_bytes()),"access":"operate"}
    ])
}

// HTTP 与 MCP 共用同一组受控协议输入。独立列出应用应收到的精确数值和有序来源。
fn parameter_example(public: bool) -> Value {
    if public {
        json!({"period":{"integer":"5"},"weight":{"decimal":"1.0000000000000001"}})
    } else {
        json!({"period":5,"weight":"1.0000000000000001"})
    }
}

pub(super) fn market_bar_examples() -> [(Value, Value); 2] {
    // 受控传输样本。研究首屏与现货短段末屏分别覆盖最小、最大请求页长。
    let research = json!({"purpose":"RESEARCH","revision_fingerprint":"a".repeat(64),
        "limit":1,"cursor":null});
    let backtest = json!({"purpose":"BACKTEST","revision_fingerprint":"b".repeat(64),
        "limit":128,"cursor":format!("128.{}", "c".repeat(64))});
    let page = |query: &Value, offset: i64, total: &str, next: Option<String>| {
        let open = 1_796_083_200_000_000_000_i64 + offset * 60_000_000_000;
        json!({"purpose":query["purpose"],"revision_fingerprint":query["revision_fingerprint"],
            "instrument_id":"BTCUSDT.BINANCE","offset":offset.to_string(),"total":total,
            "next_cursor":next,"items":[{"fact_id":format!("bar-{offset}"),
                "open_ns":open.to_string(),"close_ns":(open+60_000_000_000).to_string(),
                "open":"90000.01000000","high":"90001.00000000","low":"89998.90000000",
                "close":"90000.02000000","volume":"0.000000000000000001"}]})
    };
    let first = page(&research, 0, "1440", Some(format!("1.{}", "d".repeat(64))));
    let last = page(&backtest, 128, "129", None);
    [(research, first), (backtest, last)]
}

pub(super) fn invalid_market_bar_queries(query: &Value) -> Vec<Value> {
    let mut invalid = Vec::new();
    for key in query.as_object().unwrap().keys() {
        let mut body = query.clone();
        body.as_object_mut().unwrap().remove(key);
        invalid.push(body);
    }
    for (key, value) in [
        ("owner", json!("writer")),
        ("purpose", json!("LIVE")),
        ("revision_fingerprint", json!("A".repeat(64))),
        ("revision_fingerprint", json!("a".repeat(63))),
        ("limit", json!(0)),
        ("limit", json!(129)),
        ("cursor", json!(format!("0.{}", "a".repeat(64)))),
        ("cursor", json!(format!("01.{}", "a".repeat(64)))),
        ("cursor", json!(format!("1.{}", "A".repeat(64)))),
        ("cursor", json!(format!("1.{}", "a".repeat(63)))),
    ] {
        let mut body = query.clone();
        body[key] = value;
        invalid.push(body);
    }
    invalid
}

pub(super) fn inspection_example() -> (Value, Value, Value) {
    let wire = json!({
        "factor_id":"private.factor.weighted","factor_revision_fingerprint":"f".repeat(64),
        "parameters":parameter_example(true)
    });
    let mut record = wire.clone();
    record["parameters"] = parameter_example(false);
    let effective = record["parameters"].to_string();
    let reply = json!({
        "factor":{"factor_id":wire["factor_id"],"factor_revision_fingerprint":wire["factor_revision_fingerprint"],
            "asset_name":"weighted","factor_confirmation_command_id":ID,"factor_publication_command_id":PREP,
            "source_sha256":"c".repeat(64)},
        "parent_revision_fingerprint":null,
        "parameter_declarations_json":json!({
            "period":{"type":"integer","default":30,"minimum":1,"maximum":100000},
            "weight":{"type":"decimal","default":"1","minimum":"0","maximum":"2"}
        }).to_string(),
        "effective_parameters_json":effective,"parameters_fingerprint":sha256_hex(effective.as_bytes()),
        "graph_fingerprint":"e".repeat(64),"warmup_rows":4,"certification_supported":false
    });
    (wire, record, reply)
}

pub(super) fn invalid_inspections(wire: &Value) -> impl Iterator<Item = Value> + '_ {
    [
        ("owner", json!("writer")),
        ("factor_revision_fingerprint", json!("F".repeat(64))),
        ("parameters", json!({"period":5})),
        ("parameters", json!({"period":{"integer":"05"}})),
        ("parameters", json!({"weight":{"decimal":1}})),
    ]
    .into_iter()
    .map(move |(key, value)| {
        let mut invalid = wire.clone();
        invalid[key] = value;
        invalid
    })
}

pub(super) fn strategy_examples() -> [(&'static str, &'static str, Value, Value); 2] {
    let strategy = json!({"strategy_id":"private.strategy.moving_average",
        "strategy_revision_fingerprint":"a".repeat(64)});
    let binding = |alias: &str, period: u32| {
        let parameters = json!({"period":period}).to_string();
        json!({"alias":alias,"factor_id":format!("private.factor.agent_{}", "f".repeat(64)),
            "factor_revision_fingerprint":"b".repeat(64),"effective_parameters_json":parameters,
            "parameters_fingerprint":sha256_hex(parameters.as_bytes()),
            "graph_fingerprint":sha256_hex(alias.as_bytes()),
            "expression_sha256":sha256_hex(format!("sma-{period}").as_bytes()),"warmup_rows":period-1})
    };
    let mut inspection = strategy.clone();
    inspection["parent_revision_fingerprint"] = Value::Null;
    inspection["entry_point"] = json!("moving_average_strategy");
    inspection["definition_fingerprint"] = json!("c".repeat(64));
    inspection["factors"] = json!([binding("fast", 5), binding("slow", 20)]);
    let mut comparison = strategy.clone();
    // 请求顺序与定义相反。受控回包中同一因子版本只匹配其中一组参数。
    comparison["research"] = json!([
        {"alias":"slow","run_id":ID,"publication_fingerprint":"d".repeat(64)},
        {"alias":"fast","run_id":PREP,"publication_fingerprint":"e".repeat(64)}
    ]);
    let mut result = strategy.clone();
    result["all_matched"] = json!(false);
    result["comparisons"] = json!([
        {"alias":"fast","run_id":PREP,"publication_fingerprint":"e".repeat(64),
            "same_factor":true,"same_parameters":true,"same_graph":true},
        {"alias":"slow","run_id":ID,"publication_fingerprint":"d".repeat(64),
            "same_factor":true,"same_parameters":false,"same_graph":false}
    ]);
    [
        (
            "strategies/inspect",
            "inspect_strategy",
            strategy,
            inspection,
        ),
        (
            "strategies/compare-research",
            "compare_strategy_research",
            comparison,
            result,
        ),
    ]
}

pub(super) fn invalid_strategy_queries(wire: &Value) -> Vec<Value> {
    let mut invalid = Vec::new();
    for (key, value) in [
        ("owner", json!("writer")),
        ("strategy_id", json!("private.strategy.bad..name")),
        ("strategy_revision_fingerprint", json!("A".repeat(64))),
    ] {
        let mut body = wire.clone();
        body[key] = value;
        invalid.push(body);
    }
    invalid_research_references(wire, &mut invalid);
    invalid
}

fn invalid_research_references(wire: &Value, invalid: &mut Vec<Value>) {
    if let Some(pins) = wire.get("research") {
        let too_many=(0..9).map(|i|json!({"alias":format!("f{i}"),"run_id":format!("1c1dd957-907f-4a3d-b0f3-8798c2d9a1e{i}"),"publication_fingerprint":"f".repeat(64)})).collect::<Vec<_>>();
        // 单个自定义别名可以是完整条件策略。缺少成员由读取冻结版本后的 check_aliases 拒绝。
        for entries in [
            json!([]),
            json!([{"alias":"1bad","run_id":ID,"publication_fingerprint":"a".repeat(64)}]),
            json!(too_many),
        ] {
            let mut body = wire.clone();
            body["research"] = entries;
            invalid.push(body);
        }
        for (key, value) in [
            ("alias", pins[0]["alias"].clone()),
            ("alias", json!("bad.alias")),
            ("run_id", json!("invalid")),
            ("publication_fingerprint", json!("D".repeat(64))),
            ("owner", json!("writer")),
        ] {
            let mut body = wire.clone();
            body["research"][1][key] = value;
            invalid.push(body);
        }
    }
}

// 受控协议样例。两次研究在同一模拟时间轴上各有两个样本段，第二段信号恒定。
fn study_examples() -> [(&'static str, &'static str, Value, Value); 7] {
    let a = json!({"run_id":ID,"publication_fingerprint":"a".repeat(64)});
    let b = json!({"run_id":PREP,"publication_fingerprint":"b".repeat(64)});
    let start = "1796083260000000000";
    let split = "1796083860000000000";
    let end = "1796084460000000000";
    let info = |r: &Value, pin: &str| {
        json!({
            "run_id":r["run_id"],"publication_fingerprint":r["publication_fingerprint"],
            "factor_id":"private.factor.signal","factor_revision_fingerprint":"f".repeat(64),
            "parameters_fingerprint":pin.repeat(64),"graph_fingerprint":pin.repeat(64),
            "instrument_id":"BTCUSDT.BINANCE","start_ns":"1796083200000000000",
            "end_ns":"1796084400000000000","warmup_rows":"0","horizon_bars":"1"
        })
    };
    let left = info(&a, "c");
    let right = info(&b, "d");
    let valid = json!({"status":"VALID","decimal_value":"1"});
    let constant = json!({"status":"ZERO_VARIANCE_BOTH","decimal_value":null});
    let development = json!({"role":"DEVELOPMENT","start_ns":start,"end_ns":split,
        "signal_count":"10","missing_signals":"0","boundary_exclusions":"1","missing_targets":"0",
        "adjacent_pairs":"9","transitions":"4","transition_rate":"0.444444444444",
        "autocorrelation":{"status":"VALID","decimal_value":"0.928571428571"},
        "spread":"0.04","buckets":[
            {"level":"1","signal_count":"2","complete_pairs":"2","mean_return":"-0.02"},
            {"level":"2","signal_count":"2","complete_pairs":"2","mean_return":"-0.01"},
            {"level":"3","signal_count":"2","complete_pairs":"2","mean_return":"0"},
            {"level":"4","signal_count":"2","complete_pairs":"2","mean_return":"0.01"},
            {"level":"5","signal_count":"2","complete_pairs":"1","mean_return":"0.02"}]});
    let mut oos = development.clone();
    oos["role"] = json!("OUT_OF_SAMPLE");
    oos["start_ns"] = json!(split);
    oos["end_ns"] = json!(end);
    oos["transitions"] = json!("0");
    oos["transition_rate"] = json!("0");
    oos["autocorrelation"] = constant.clone();
    oos["spread"] = Value::Null;
    for bucket in oos["buckets"].as_array_mut().unwrap() {
        let (n, pairs, mean) = if bucket["level"] == "3" {
            ("10", "9", json!("0.000000000001"))
        } else {
            ("0", "0", Value::Null)
        };
        bucket["signal_count"] = json!(n);
        bucket["complete_pairs"] = json!(pairs);
        bucket["mean_return"] = mean;
    }
    let analysis = json!({"method":"TIME_SERIES_SIGNAL_ANALYSIS_V1","publication":left,
        "boundaries":["1","2","3","4"],"samples":[development,oos]});
    let correlations = json!({"method":"TIME_SERIES_FACTOR_CORRELATIONS_V1","publications":[left,right],
        "pairs":[{"left_run_id":ID,"right_run_id":PREP,"input_differences":[],"samples":[
            {"role":"DEVELOPMENT","start_ns":start,"end_ns":split,"common_rows":"10",
                "complete_pairs":"10","pearson":valid,"spearman":valid},
            {"role":"OUT_OF_SAMPLE","start_ns":split,"end_ns":end,"common_rows":"10",
                "complete_pairs":"10","pearson":constant,"spearman":constant}]}]});
    // 同一信号的两个预测周期。末端只有信号的行数随周期变化。
    let outcome = |publication: &Value, horizon: u32, with_change: bool| {
        let mut info = publication.clone();
        info["horizon_bars"] = json!(horizon.to_string());
        let sample = |s: &Value| {
            let dev = s["role"] == "DEVELOPMENT";
            let point = if dev { &valid } else { &constant };
            let estimate = json!({"point":point,"interval":{"status":if dev{"INSUFFICIENT_BLOCKS"}else{"POINT_UNAVAILABLE"},
                "lower":null,"upper":null,"undefined_replicates":null}});
            let mut buckets = s["buckets"].clone();
            let mut spread = s["spread"].clone();
            if horizon == 2 {
                let last = &mut buckets[if dev { 4 } else { 2 }];
                last["complete_pairs"] = json!(if dev { "0" } else { "8" });
                if dev {
                    last["mean_return"] = Value::Null;
                    spread = Value::Null;
                }
            }
            let mean = if !dev {
                "0.000000000001"
            } else if horizon == 1 {
                "-0.002222222222"
            } else {
                "-0.005"
            };
            let delta = dev.then_some("0");
            let change = with_change.then(|| {
                json!({"pearson":delta,"spearman":delta,
                "mean_return":if dev && horizon==2 {"-0.002777777778"}else{"0"},
                "spread":(dev && horizon==1).then_some("0")})
            });
            json!({"role":s["role"],"start_ns":s["start_ns"],"end_ns":s["end_ns"],
                "complete_pairs":(10-horizon).to_string(),"boundary_exclusions":horizon.to_string(),
                "mean_return":mean,"spread":spread,"buckets":buckets,"pearson":estimate,"spearman":estimate,
                "change":change})
        };
        json!({"publication":info,"confidence_bps":"9500","expected_block_length":"5","replicates":"400",
            "boundaries":analysis["boundaries"],"samples":[sample(&development),sample(&oos)]})
    };
    let base = outcome(&left, 1, false);
    let mut series = json!({"boundaries":analysis["boundaries"],"samples":analysis["samples"]});
    for (index, sample) in series["samples"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        let stats = &base["samples"][index];
        sample["complete_pairs"] = stats["complete_pairs"].clone();
        sample["mean_return"] = stats["mean_return"].clone();
        sample["pearson"] = stats["pearson"]["point"].clone();
        sample["spearman"] = stats["spearman"]["point"].clone();
    }
    let configuration = "c".repeat(64);
    let research = json!([
        {"alias":"fast","run_id":ID,"publication_fingerprint":a["publication_fingerprint"]},
        {"alias":"slow","run_id":PREP,"publication_fingerprint":b["publication_fingerprint"]}
    ]);
    let mut components = research.clone();
    components[0]["weight"] = json!("0.5");
    components[1]["weight"] = json!("-0.5");
    let blend = json!({"method":"TIME_SERIES_FACTOR_BLEND_V1","configuration_fingerprint":configuration,
    "combination":series,"components":[
        {"alias":"fast","weight":"0.5","publication":left,"analysis":series},
        {"alias":"slow","weight":"-0.5","publication":right,"analysis":series}
    ]});
    let [(_, _, strategy, inspection), _] = strategy_examples();
    let mut compare_blend = strategy.clone();
    compare_blend["configuration_fingerprint"] = json!(configuration);
    compare_blend["components"] = components.clone();
    let mut handoff = strategy.clone();
    handoff["research"] = research.clone();
    let mut matches = research;
    for row in matches.as_array_mut().unwrap() {
        for field in ["same_factor", "same_parameters", "same_graph"] {
            row[field] = json!(true);
        }
    }
    let mut matched = strategy;
    matched["configuration_fingerprint"] = json!(configuration);
    matched["entry_point"] = inspection["entry_point"].clone();
    matched["all_matched"] = json!(true);
    matched["comparisons"] = matches;
    matched["differences"] = json!([]);
    matched["handoff"] = handoff;
    let third = json!({"run_id":"63d46eec-1ba6-4a19-af3f-3459a812d8e4","publication_fingerprint":"e".repeat(64)});
    let longer = info(&third, "c");
    let decay = json!({"method":"TIME_SERIES_HORIZON_DECAY_V1","baseline_run_id":ID,
        "horizons":[base,outcome(&longer,2,true)]});
    let comparison = json!({"method":"TIME_SERIES_RESEARCH_COMPARISON_V1","left":base,"right":outcome(&right,1,true),
        "left_effective_parameters_json":r#"{"scale":1}"#,"right_effective_parameters_json":r#"{"scale":2}"#,
        "changed_parameters":["scale"],"definition_differences":["parameters_fingerprint","graph_fingerprint"],
        "input_differences":[],"comparable":true});
    let filters = json!({"factor_id":left["factor_id"],"factor_revision_fingerprint":left["factor_revision_fingerprint"],
        "instrument_id":left["instrument_id"],"state":"COMPLETED","start_ns":start,"end_ns":end,"limit":1,"cursor":null});
    let history = json!({"items":[{
        "run":{"kind":"RESEARCH","run_id":ID,"revision":"2","state":"COMPLETED","terminal":true,
            "cancel_requested":false,"attempt_id":PREP,"attempt_number":"1","attempt_state":"SUCCEEDED",
            "publication_fingerprint":a["publication_fingerprint"]},
        "factor_id":left["factor_id"],"factor_revision_fingerprint":left["factor_revision_fingerprint"],
        "parameters_fingerprint":left["parameters_fingerprint"],"instrument_id":left["instrument_id"],
        "start_ns":start,"end_ns":end,"horizon_bars":"1","queued_at":"2026-12-07T01:02:03.123456Z"
    }],"next_cursor":null});
    [
        (
            "research/analysis",
            "research_analysis",
            a.clone(),
            analysis,
        ),
        (
            "research/correlations",
            "research_correlations",
            json!({"runs":[a,b]}),
            correlations,
        ),
        (
            "research/decay",
            "research_decay",
            json!({"runs":[third,a]}),
            decay,
        ),
        (
            "research/compare",
            "compare_research",
            json!({"left":a,"right":b}),
            comparison,
        ),
        ("research/history", "research_history", filters, history),
        (
            "research/blend",
            "research_blend",
            json!({"components":components}),
            blend,
        ),
        (
            "strategies/compare-blend",
            "compare_strategy_blend",
            compare_blend,
            matched,
        ),
    ]
}

// 回环端只检验协议身份、精确文本和显式空值。正式经济结果由发布端核验。
pub(super) fn report_examples() -> [(&'static str, &'static str, Value, Value); 18] {
    let pin = "a".repeat(64);
    let cursor = format!("1.{}", "b".repeat(64));
    let publication = json!({"run_id":ID,"publication_fingerprint":pin});
    let [(_, _, _, strategy), _] = strategy_examples();
    let mut statistics = json!({"schema_version":1,"run_id":ID,"attempt_id":PREP,"publication_fingerprint":pin,
            "specification_fingerprint":"c".repeat(64),"strategy_revision_fingerprint":strategy["strategy_revision_fingerprint"],
            "market_data_revision_fingerprint":"e".repeat(64),"release_manifest_fingerprint":"f".repeat(64),
            "market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE","profile":"BTC_SPOT_MINUTE_BACKTEST_V1",
            "start_ns":"1796083200000000000","end_ns":"1796169600000000000","bar_count":"1440","currency":"USDT",
            "trade_count":"1","initial_cash":"1000.00000000","initial_equity":"1000.00000000",
            "final_cash":"820.30000000","final_equity":"1000.00000000","net_pnl":"0.00000000",
            "maximum_drawdown":"0.00000000","fees":{"USDT":"0.00000000"},"funding":"NOT_APPLICABLE",
            "margin":"NOT_APPLICABLE","closed_cycles":"0"});
    statistics["benchmark"] = json!({"kind":"ANALYTICAL_ESTIMATE",
                "quantity":"0.00200","entry_price":"59900.00","initial_cash":"1000.00000000",
                "opening_fee":"0.00000000","funding":"NOT_APPLICABLE","valuation_kind":"CLOSE",
                "valuation_price":"59900.00","final_cash":"880.20000000","final_equity":"1000.00000000"});
    let details = json!({
        "profile":"BTC_SPOT_MINUTE_BACKTEST_V1","runtime_generation_fingerprint":"d".repeat(64),
        "strategy":strategy,"strategy_parameters":{"target_quantity":{"decimal":"0.003"},
            "buy_limit":{"decimal":"59900"},"sell_limit":{"decimal":"59000"}},
        "statistics":statistics
    });
    let page = json!({"run_id":ID,"publication_fingerprint":pin,"attempt_id":PREP,
        "market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE","currency":"USDT"});
    let mut trades = page.clone();
    trades["total"] = json!("1");
    trades["offset"] = json!("0");
    trades["next_cursor"] = Value::Null;
    trades["items"] = json!([{"sequence":"1","transaction":"25","trade_id":"T1","order_id":"O1",
        "side":"BUY","quantity":"0.00300","price":"59900.00","liquidity_side":"MAKER",
        "event_ns":"1796085000000000000","applied_ns":"1796085000000000001","fees":{"USDT":"0.00000000"}}]);
    let mut signals = page.clone();
    signals["total"] = json!("1440");
    signals["offset"] = json!("0");
    signals["next_cursor"] = json!(format!("1.{}", "c".repeat(64)));
    signals["summary"] = json!({"bar_count":"1440","trigger_count":"0","no_order_count":"1440",
        "open_count":"0","close_count":"0","order_count":"0","filled_count":"0","expired_count":"0",
        "fill_rate":null,"expiry_rate":null,"unfilled_reasons":{}});
    signals["items"] = json!([{"conditions":null,"management":null,"lifecycle":null,"order_quantity":null,"limit_price":null,"wait_ns":null,"timestamp_ns":"1796083260000000000","factors":{"fast":null,"slow":null},
        "target_quantity":null,"action":null,"reason":"预热","order_id":null,"order_status":null,"unfilled_reason":"NO_ORDER","trades":[]}]);
    let mut curve = page;
    curve["total"] = json!("1440");
    curve["offset"] = json!("1");
    curve["next_cursor"] = json!(format!("2.{}", "c".repeat(64)));
    curve["items"] = json!([{"timestamp_ns":"1796083320000000000","account_sequence":"2",
        "execution_prefix":"2","nav":"1000.00000000","high_water_mark":"1000.00000000","drawdown":null}]);
    let compare = json!({"left":publication,"right":publication});
    let comparison = json!({"left":details,"right":details,"same_inputs":true,"input_differences":[],
        "configuration_changes":{"management":[],"conditions":[],"size_changed":false,"left_size":{"decimal":"0.003"},"right_size":{"decimal":"0.003"}},
        "left_risk":null,"right_risk":null,"first_divergence":{"entry_control_ns":null,"daily_exit_ns":null,"daily_reduction_ns":null,"daily_size_ns":null,"partial_exit_ns":null,"risk_progress_ns":null,"time_exit_ns":null,"reentry_ns":null,"size_control_ns":null,"drawdown_control_ns":null,"drawdown_pause_ns":null,"drawdown_probe_ns":null,"drawdown_position_ns":null,"sizing_ns":null,"protection_ns":null,"condition":null,"condition_ns":null,"position":null,"cycle":null,"signal":null,"signal_ns":null,"order_ns":null,"terminal_ns":null,"trade_ns":null,"position_ns":null,"fee_ns":null,"nav_ns":null},"same_strategy_revision":true,"changed_strategy_parameters":[],"changed_factor_bindings":[],
        "differences":{"final_equity":"0.00000000","net_pnl":"0.00000000","maximum_drawdown":"0.00000000",
            "trade_count":"0","fees":{"USDT":"0.00000000"},"funding":null}});
    let filters = json!({"strategy_id":null,"strategy_revision_fingerprint":null,"market":null,
        "state":null,"start_ns":null,"end_ns":null,"limit":32,"cursor":null});
    let history = json!({"items":[{
        "run":{"kind":"BACKTEST","run_id":ID,"revision":"2","state":"COMPLETED","terminal":true,
            "cancel_requested":false,"attempt_id":PREP,"attempt_number":"1","attempt_state":"SUCCEEDED",
            "publication_fingerprint":pin},
        "strategy_id":strategy["strategy_id"],"strategy_revision_fingerprint":strategy["strategy_revision_fingerprint"],
        "market":statistics["market"],"profile":statistics["profile"],"instrument_id":statistics["instrument_id"],
        "start_ns":statistics["start_ns"],"end_ns":statistics["end_ns"],"queued_at":"2026-12-07T01:02:03.123456Z"
    }],"next_cursor":null});
    let analysis = json!({"statistics":statistics,"offset":"0","next_cursor":null,"closed_count":"0",
        "winning":"0","losing":"0","break_even":"0","win_rate":null,"profit_factor":null,"payoff_ratio":null,
        "expectancy":null,"gross_pnl":"0.00000000","net_pnl":"0.00000000","fees":"0.00000000",
        "open_position":{"detail":null,"opened_ns":"1796085000000000001","quantity":"0.00300","fees":"0.00000000"},"items":[]});
    let other = json!({"run_id":"1c1dd957-907f-4a3d-b0f3-8798c2d9a1ed","publication_fingerprint":"9".repeat(64)});
    let group = json!({"runs":[publication,other],"limit":1,"cursor":null});
    let first = json!({"details":details,"input_differences":[],"total_return":"0.00000000",
        "lowest_close_nav":"1000.00000000","worst_close_drawdown":null,"underwater_closes":"0",
        "longest_underwater_closes":"0"});
    let mut second = first.clone();
    second["input_differences"] = json!(["start_ns", "bar_count", "dataset"]);
    let second_stats = &mut second["details"]["statistics"];
    second_stats["run_id"] = other["run_id"].clone();
    second_stats["publication_fingerprint"] = other["publication_fingerprint"].clone();
    second_stats["attempt_id"] = json!("c8a5a9fe-eaff-4c88-9e76-987cccd38b26");
    second_stats["start_ns"] = json!("1796083320000000000");
    second_stats["bar_count"] = json!("1438");
    let mut point = curve["items"][0].clone();
    point["timestamp_ns"] = json!("1796083260000000000");
    let aligned = json!({"same_inputs":false,"series":[first,second],"offset":"0","total":"1440",
        "next_cursor":cursor,"items":[{"timestamp_ns":point["timestamp_ns"],"points":[point,null]}]});
    let paged = json!({"run_id":ID,"publication_fingerprint":pin,"limit":1,"cursor":null});
    let positions = json!({"offset":"0","total":"1","next_cursor":null,"statistics":statistics,
        "items":[{"trade":trades["items"][0],"source_signal":null,"before_quantity":"0","after_quantity":"0.00300",
            "change":"0.003","cycle":"1"}]});
    let period = json!({"start_ns":statistics["start_ns"],"end_ns":statistics["end_ns"],
        "bar_count":statistics["bar_count"],"partial_day":false,"initial_equity":statistics["initial_equity"],
        "final_equity":statistics["final_equity"],"net_pnl":statistics["net_pnl"],"return_rate":"0.00000000",
        "benchmark_initial_equity":statistics["benchmark"]["initial_cash"],
        "benchmark_final_equity":statistics["benchmark"]["final_equity"],
        "benchmark_return":"0.00000000","excess_return":"0.00000000"});
    let daily = json!({"statistics":statistics,"offset":"0","total":"1","next_cursor":null,
        "benchmark_kind":statistics["benchmark"]["kind"],"summary":period,"items":[period]});
    let mut joint = paged.clone();
    let pins = [
        json!({"alias":"fast","run_id":PREP,"publication_fingerprint":"e".repeat(64)}),
        json!({"alias":"slow","run_id":"34686ecf-57df-4735-9c63-78c061831fc5","publication_fingerprint":"d".repeat(64)}),
    ];
    joint["research"] = json!([pins[1], pins[0]]);
    let comparisons = pins.iter().map(|p| {
        let matched = p["alias"] == "fast";
        json!({"alias":p["alias"],"run_id":p["run_id"],"publication_fingerprint":p["publication_fingerprint"],
            "instrument_id":statistics["instrument_id"],"start_ns":statistics["start_ns"],"end_ns":statistics["end_ns"],
            "warmup_rows":"4","horizon_bars":"1","same_factor":true,"same_parameters":matched,
            "same_graph":matched,"same_instrument":true,"same_window":true,"same_sources":true,
            "samples":[{"role":"DEVELOPMENT","start_ns":statistics["start_ns"],"end_ns":"1796126400000000000",
                "complete_pairs":"715","pearson_status":"VALID","pearson":"-0.000000000001",
                "spearman_status":"VALID","spearman":"0.015"},
                {"role":"OUT_OF_SAMPLE","start_ns":"1796126400000000000","end_ns":statistics["end_ns"],
                "complete_pairs":"719","pearson_status":"ZERO_VARIANCE_TARGET","pearson":null,
                "spearman_status":"ZERO_VARIANCE_TARGET","spearman":null}]})
    }).collect::<Vec<_>>();
    let signal = json!({"timestamp_ns":"1796085000000000000","reason":"TARGET","action":"BUY",
        "target_quantity":"0.00300","order_id":"O1","order_status":"FILLED","trades":trades["items"],
        "factors":[{"alias":"fast","backtest_value":"59900.00000000001","research_value":"59900.00000000001",
            "same_value":true},{"alias":"slow","backtest_value":"59000","research_value":null,"same_value":null}]});
    let research = json!({"details":details,"all_matched":false,"comparisons":comparisons,"offset":"0",
        "total":"1440","next_cursor":cursor,"items":[signal]});
    let [
        signal_analysis,
        correlations,
        decay,
        study_comparison,
        study_history,
        blend,
        strategy_blend,
    ] = study_examples();
    [
        (
            "backtests/details",
            "backtest_details",
            publication,
            details,
        ),
        (
            "backtests/trades",
            "backtest_trades",
            json!({"run_id":ID,"publication_fingerprint":pin,"limit":128,"cursor":null}),
            trades,
        ),
        (
            "backtests/curve",
            "backtest_curve",
            json!({"run_id":ID,"publication_fingerprint":pin,"limit":1,"cursor":cursor}),
            curve,
        ),
        (
            "backtests/signals",
            "backtest_signals",
            json!({"run_id":ID,"publication_fingerprint":pin,"limit":1,"cursor":null}),
            signals,
        ),
        (
            "backtests/compare",
            "compare_backtests",
            compare,
            comparison,
        ),
        ("backtests/history", "backtest_history", filters, history),
        (
            "backtests/analysis",
            "backtest_analysis",
            json!({"run_id":ID,"publication_fingerprint":pin,"limit":128,"cursor":null}),
            analysis,
        ),
        (
            "backtests/comparison",
            "backtest_comparison",
            group,
            aligned,
        ),
        (
            "backtests/positions",
            "backtest_positions",
            paged.clone(),
            positions,
        ),
        ("backtests/daily", "backtest_daily", paged, daily),
        ("backtests/research", "backtest_research", joint, research),
        signal_analysis,
        correlations,
        decay,
        study_comparison,
        study_history,
        blend,
        strategy_blend,
    ]
}

pub(super) fn blend_examples() -> [(&'static str, &'static str, Value, Value); 4] {
    let (_, _, query, mut report) = study_examples()
        .into_iter()
        .find(|(_, op, _, _)| *op == "research_blend")
        .unwrap();
    for entry in report["components"].as_array_mut().unwrap() {
        entry.as_object_mut().unwrap().remove("analysis");
    }
    let id = "private.blend.test";
    let cmd = "34686ecf-57df-4735-9c63-78c061831fc5";
    let save = json!({"command_id":cmd,"blend_id":id,"expected_revision_fingerprint":null,
        "configuration_fingerprint":report["configuration_fingerprint"],"components":query["components"]});
    let revision = json!({"command_id":cmd,"blend_id":id,"revision_fingerprint":"d".repeat(64),
        "parent_revision_fingerprint":null,"configuration_fingerprint":report["configuration_fingerprint"],
        "market":"SPOT","instrument_id":report["components"][0]["publication"]["instrument_id"],"components":report["components"]});
    [
        (
            "research/blends/save",
            "save_research_blend",
            save,
            revision.clone(),
        ),
        (
            "research/blends/observe",
            "observe_research_blend",
            json!({"command_id":cmd}),
            revision.clone(),
        ),
        (
            "research/blends/inspect",
            "inspect_research_blend",
            json!({"blend_id":id,"revision_fingerprint":revision["revision_fingerprint"]}),
            revision.clone(),
        ),
        (
            "research/blends/history",
            "research_blend_history",
            json!({"blend_id":id,"limit":8,"cursor":null}),
            json!({"items":[revision],"next_cursor":null}),
        ),
    ]
}

pub(super) fn invalid_report_queries(wire: &Value) -> Vec<Value> {
    let mut invalid = Vec::new();
    for key in wire.as_object().unwrap().keys() {
        let mut missing = wire.clone();
        missing.as_object_mut().unwrap().remove(key);
        invalid.push(missing);
    }
    let mut extra = wire.clone();
    extra["owner"] = json!("writer");
    invalid.push(extra);
    if let Some(components) = wire.get("components") {
        for (key, value) in [
            ("owner", json!("writer")),
            ("run_id", json!("invalid")),
            ("run_id", components[0]["run_id"].clone()),
            ("publication_fingerprint", json!("A".repeat(64))),
            ("alias", components[0]["alias"].clone()),
            ("alias", json!("1slow")),
            ("alias", json!("a".repeat(33))),
            ("alias", json!("慢线")),
            ("weight", json!(1)),
            ("weight", json!("0")),
            ("weight", json!("+0.5")),
            ("weight", json!("-0.50")),
            ("weight", json!("5e-1")),
            ("weight", json!("0.5000000000000000001")),
            ("weight", json!("-0.499999999999999999")),
        ] {
            let mut body = wire.clone();
            body["components"][1][key] = value;
            invalid.push(body);
        }
        let mut too_many = blend_members(8, "0.1");
        too_many.push(json!({"alias":"last","weight":"0.2","run_id":ID,
            "publication_fingerprint":"a".repeat(64)}));
        for value in [json!([components[0]]), json!(too_many)] {
            let mut body = wire.clone();
            body["components"] = value;
            invalid.push(body);
        }
        if wire.get("strategy_id").is_some() {
            invalid.extend(invalid_strategy_queries(wire));
            let mut body = wire.clone();
            body["configuration_fingerprint"] = json!("A".repeat(64));
            invalid.push(body);
        }
        return invalid;
    }
    if wire.get("state").is_some() {
        let identity = if wire.get("factor_id").is_some() {
            [
                ("factor_id", json!("private.factor.bad..name")),
                ("factor_revision_fingerprint", json!("F".repeat(64))),
            ]
        } else {
            [
                ("strategy_id", json!("private.strategy.bad..name")),
                ("strategy_revision_fingerprint", json!("F".repeat(64))),
            ]
        };
        for (key, value) in [
            ("limit", json!(0)),
            ("limit", json!(33)),
            ("cursor", json!(format!("1.{}", "b".repeat(64)))),
            ("state", json!("SUCCEEDED")),
            ("start_ns", json!("01")),
            ("end_ns", json!(-1)),
        ]
        .into_iter()
        .chain(identity)
        {
            let mut body = wire.clone();
            body[key] = value;
            invalid.push(body);
        }
        let mut body = wire.clone();
        body["start_ns"] = json!("1");
        body["end_ns"] = json!("1");
        invalid.push(body);
        return invalid;
    }
    for (key, value) in [
        ("run_id", json!("invalid")),
        ("publication_fingerprint", json!("A".repeat(64))),
    ] {
        let mut body = wire.clone();
        if wire.get("left").is_some() {
            body["right"][key] = value;
        } else if wire.get("runs").is_some() {
            body["runs"][1][key] = value;
        } else {
            body[key] = value;
        }
        invalid.push(body);
    }
    if wire.get("left").is_some() {
        let mut body = wire.clone();
        body["left"]["owner"] = json!("writer");
        invalid.push(body);
    }
    if let Some(runs) = wire.get("runs") {
        let mut body = wire.clone();
        body["runs"][0]["owner"] = json!("writer");
        invalid.push(body);
        let mut duplicate = runs.clone();
        duplicate[1]["run_id"] = runs[0]["run_id"].clone();
        let too_many = (0..9)
            .map(|i| {
                json!({"run_id":format!("1c1dd957-907f-4a3d-b0f3-8798c2d9a1e{i}"),
            "publication_fingerprint":format!("{i:064x}")})
            })
            .collect::<Vec<_>>();
        for value in [json!([]), json!([runs[0]]), duplicate, json!(too_many)] {
            let mut body = wire.clone();
            body["runs"] = value;
            invalid.push(body);
        }
    }
    invalid_research_references(wire, &mut invalid);
    if wire.get("cursor").is_some() {
        for (key, value) in [
            ("limit", json!(0)),
            ("limit", json!(129)),
            ("cursor", json!(format!("0.{}", "b".repeat(64)))),
            ("cursor", json!(format!("01.{}", "b".repeat(64)))),
            ("cursor", json!(format!("1.{}", "B".repeat(64)))),
        ] {
            let mut body = wire.clone();
            body[key] = value;
            invalid.push(body);
        }
    }
    invalid
}

fn blend_members(count: usize, weight: &str) -> Vec<Value> {
    (0..count)
        .map(|i| {
            json!({
                "alias":format!("_Member{i}"),"weight":weight,
                "run_id":format!("1c1dd957-907f-4a3d-b0f3-8798c2d9a1e{i}"),
                "publication_fingerprint":format!("{i:064x}")
            })
        })
        .collect()
}

pub(super) fn preflight_examples() -> [(&'static str, &'static str, Value, Value, Value); 2] {
    use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBarSemantic};
    let (wire, record, _) = research_example();
    let research_reply = json!({"factor_revision_fingerprint":"a".repeat(64),"graph_fingerprint":"b".repeat(64),"source_count":2,
        "warmup_rows":4,"input_rows":1440,"observation_rows":1436,"development_rows":718,"out_of_sample_rows":718,"forecast_bars":1});
    let profile = crate::runtime_generation::MINUTE_SPOT_PROFILE;
    let start = 1_796_140_560_000_000_000i64;
    let end = start + 4320 * 60_000_000_000i64;
    let mut source = json!({"integration_id":ID,"integration_revision_fingerprint":"b".repeat(64),
        "market_data_revision_fingerprint":"d".repeat(64),"expected_type_id":"binance.spot.market_data",
        "source_id":"binance.spot.market_data.live","environment":"GLOBAL","instrument_id":"BTCUSDT.BINANCE",
        "start_ns":start.to_string(),"end_ns":end.to_string()});
    let backtest = json!({"command_id":ID,"preparation_command_id":PREP,"profile":profile,"market":"BINANCE_SPOT",
        "strategy_id":"private.strategy.mean","strategy_revision_fingerprint":"a".repeat(64),
        "expected_active_generation":"e".repeat(64),"release_manifest_fingerprint":"f".repeat(64),"source":source});
    source["start_ns"] = json!(start);
    source["end_ns"] = json!(end);
    source["kind"] = json!("RECORDED_REVISION");
    source["bar_semantic"] = OnlyBarSemantic::fixed_duration(1.into(), None)
        .unwrap()
        .to_record();
    let expected = json!({"preparation_command_id":PREP,"input":{"backtest_command_id":ID,"profile":profile,
        "schema_version":4,"market":"BINANCE_SPOT","initialize_fresh_runtime":false,
        "expected_active_generation":"e".repeat(64),"release_manifest_fingerprint":"f".repeat(64),"source":source,
        "origin":{"kind":"MANUAL_STRATEGY","strategy_id":"private.strategy.mean","strategy_revision_fingerprint":"a".repeat(64)}}});
    let reply = json!({"profile":profile,"instrument_id":"BTCUSDT.BINANCE","entry_point":"moving_average_strategy",
        "definition_fingerprint":"c".repeat(64),"bar_count":"4320","warmup_rows":19});
    [
        (
            "research/preflight",
            "preflight_research",
            wire,
            record,
            research_reply,
        ),
        (
            "backtests/preflight",
            "preflight_backtest",
            backtest,
            expected,
            reply,
        ),
    ]
}

pub(super) fn research_example() -> (Value, Value, Value) {
    let start = 1_796_083_200_000_000_000_i64;
    let minute = 60_000_000_000_i64;
    let source = |pin: &str, offset: i64, public: bool| {
        let left = start + offset * minute;
        let right = left + 720 * minute;
        let mut scope = json!({"source_id":"example","market":"SPOT","instrument_id":"BTCUSDT.BINANCE",
            "data_version":"simulated","bar_type":"fixed"});
        if public {
            scope["start_ns"] = json!(left.to_string());
            scope["end_ns"] = json!(right.to_string());
            scope["bar_construction_json"] = json!(r#"{"minutes":1}"#);
        } else {
            scope["start_ns"] = json!(left);
            scope["end_ns"] = json!(right);
            scope["bar_construction"] = json!({"minutes":1});
            scope["data_kind"] = json!("BAR");
            scope["first_sequence"] = Value::Null;
            scope["last_sequence"] = Value::Null;
        }
        json!({"source_revision_fingerprint":pin.repeat(64),"source_scope":scope})
    };
    let research = |public: bool| {
        let ns = |offset: i64| {
            let value = start + offset * minute;
            if public {
                json!(value.to_string())
            } else {
                json!(value)
            }
        };
        json!({
            "command_id":"34686ecf-57df-4735-9c63-78c061831fc5","preparation_command_id":"b39246b7-c6cd-4d66-a987-ae8484a6c8a4",
            "factor_confirmation_command_id":ID,"factor_publication_command_id":PREP,
            "forecast_bars":1,"sampling":{"expected_block_length":5,"replicates":4096,"confidence_bps":9500,"seed":"0d".repeat(32)},
            "runtime_generation_fingerprint":"c".repeat(64),"parameters":parameter_example(public),
            "sources":[source("a",0,public),source("b",720,public)],
            "observations_start_ns":ns(5),"observations_end_ns":ns(1441)
        })
    };
    let reply = json!({"dataset_snapshot_fingerprint":"d".repeat(64),"dataset_axis_fingerprint":"e".repeat(64)});
    (research(true), research(false), reply)
}

pub(super) fn invalid_research(wire: &Value) -> [Value; 5] {
    let mut mixed = wire.clone();
    for field in ["source_revision_fingerprint", "source_scope"] {
        mixed[field] = wire["sources"][0][field].clone();
    }
    let mut old = mixed.clone();
    old.as_object_mut().unwrap().remove("sources");
    let mut empty = wire.clone();
    empty["sources"] = json!([]);
    let mut wrong_pin = wire.clone();
    wrong_pin["sources"][1]["source_revision_fingerprint"] = json!("B".repeat(64));
    let mut wrong_scope = wire.clone();
    wrong_scope["sources"][1]["source_scope"]["bar_construction_json"] = json!("[]");
    [old, mixed, empty, wrong_pin, wrong_scope]
}

pub(super) async fn reply_once(
    host: &mut Endpoint,
    op: &str,
    writable: bool,
    record: &Value,
    reply: &Value,
) {
    let call = tokio::time::timeout(Duration::from_secs(5), host.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        call.access.subject.id(),
        if writable { "writer" } else { "reader" }
    );
    assert_eq!(call.access.writable(), writable);
    assert_eq!(call.op, op);
    assert_eq!(&call.body, record);
    assert!(call.reply.send(payload(reply.clone(), None)).is_ok());
}

fn check_report_responses() {
    use crate::admission::application::report_response;
    let changes =
        json!({"path":"conditions.entry.items[1234].left.previous","left":"a","right":null});
    let page = json!({"configuration_changes":{"conditions":vec![changes;16000]}});
    let too_small = crate::memory::MemoryManager::new(MAX_INPUT).unwrap();
    assert!(
        matches!(report_response(&too_small,"compare_strategy_revisions",page.clone()),Err(v) if v["code"]=="BUDGET_EXCEEDED")
    );
    let manager = publication::report_manager();
    let (value, hold) = report_response(&manager, "compare_strategy_revisions", page).unwrap();
    let Payload(bytes, _hold) = payload(value, hold).unwrap();
    assert!(bytes.len() > MAX_INPUT);
    let [
        (_, _, save, revision),
        (_, _, observe, _),
        (_, _, inspect, _),
        (_, _, version_query, page),
    ] = blend_examples();
    assert!(routes::input::<SaveResearchBlend>(&save).is_ok());
    assert!(routes::input::<ObserveResearchBlend>(&observe).is_ok());
    assert!(routes::input::<InspectResearchBlend>(&inspect).is_ok());
    assert!(routes::input::<ResearchBlendHistoryQuery>(&version_query).is_ok());
    assert!(decode::<ResearchBlendRevision>(&revision).is_ok());
    assert!(decode::<ResearchBlendHistory>(&page).is_ok());
    let mut invalid = revision;
    invalid["components"][0]["source"] = json!("private");
    assert!(decode::<ResearchBlendRevision>(&invalid).is_err());
    let refs = blend_members(8, "0.125")
        .into_iter()
        .map(|mut item| {
            item.as_object_mut().unwrap().remove("weight");
            item
        })
        .collect::<Vec<_>>();
    let group = json!({"strategy_id":"private.strategy.mean","strategy_revision_fingerprint":"b".repeat(64),"research":refs});
    assert!(routes::input::<CompareStrategyResearch>(&group).is_ok());
    use crate::http::decode;
    let [
        (_, _, _, mut detail),
        (_, _, _, mut trades),
        (_, _, _, mut curve),
        (_, _, query, mut signals),
        (_, _, _, mut comparison),
        (_, _, _, history_page),
        (_, _, _, mut analysis),
        (_, _, _, mut aligned),
        (_, _, _, mut positions),
        (_, _, _, mut daily),
        (_, _, mut joint, mut research),
        (_, _, single, mut signal_analysis),
        (_, _, group, mut correlations),
        (_, _, decay_query, mut decay),
        (_, _, side_by_side, mut comparison_result),
        (_, _, filters, study_page),
        (_, _, mut blend_query, mut blend),
        (_, _, handoff_query, mut matched),
    ] = report_examples();
    assert_eq!(
        routes::input::<BacktestSignalsQuery>(&query).unwrap(),
        query
    );
    let mut filtered = query.clone();
    for filter in [
        "UNFILLED",
        "SECOND_PARTIAL_TAKE_PROFIT",
        "DRAWDOWN_REDUCED",
        "DRAWDOWN_RESTORED",
        "DRAWDOWN_ACTIVE",
        "EQUITY_NEW_HIGH",
        "DRAWDOWN_PAUSED",
        "DRAWDOWN_PROBE",
        "DRAWDOWN_REPAUSED",
        "DRAWDOWN_RESUMED",
        "DRAWDOWN_REDUCE",
        "SECOND_DRAWDOWN_REDUCE",
        "DRAWDOWN_REDUCE_JUMP",
        "DRAWDOWN_EXIT",
        "DAILY_LOSS_SIZE",
        "DAILY_DRAWDOWN_SIZE",
        "DAILY_SIZE_JUMP",
        "DAILY_SIZE_ACTIVE",
        "DAILY_SIZE_RESTORED",
        "DAILY_SIZE_CONFIRMING",
        "DAILY_LOSS_SIZE_RECOVERED",
        "DAILY_DRAWDOWN_SIZE_RECOVERED",
        "DAILY_SIZE_RETRIGGERED",
        "DAILY_LOSS_REDUCE",
        "DAILY_DRAWDOWN_REDUCE",
        "SECOND_DAILY_REDUCE",
        "DAILY_REDUCE_JUMP",
        "DAILY_REDUCE_BELOW_MINIMUM",
        "DAILY_LOSS_EXIT",
        "DAILY_DRAWDOWN_EXIT",
        "DRAWDOWN_BELOW_MINIMUM",
    ] {
        filtered["filter"] = json!(filter);
        assert_eq!(
            routes::input::<BacktestSignalsQuery>(&filtered).unwrap(),
            filtered
        );
    }
    filtered["filter"] = json!("SHORT");
    assert!(routes::input::<BacktestSignalsQuery>(&filtered).is_err());
    let old = json!({"initial_quantity":"3","reduced_quantity":"1","trigger_price":"101","filled_ns":"42"});
    assert!(decode::<PartialExitState>(&old).is_err());
    assert!(decode::<BacktestSignals>(&signals).is_ok());
    signals["items"][0]["factors"]["fast"] = json!(1.0);
    assert!(decode::<BacktestSignals>(&signals).is_err());
    assert_eq!(
        routes::input::<CompareStrategyBlend>(&handoff_query).unwrap(),
        handoff_query
    );
    assert_eq!(
        routes::input::<ResearchBlendQuery>(&blend_query).unwrap(),
        blend_query
    );
    blend_query["components"][0]["weight"] = json!("0.000000000000000001");
    blend_query["components"][1]["weight"] = json!("-0.999999999999999999");
    assert_eq!(
        routes::input::<ResearchBlendQuery>(&blend_query).unwrap(),
        blend_query
    );
    blend_query["components"] = json!(blend_members(8, "0.125"));
    assert_eq!(
        routes::input::<ResearchBlendQuery>(&blend_query).unwrap(),
        blend_query
    );
    assert!(decode::<ResearchBlend>(&blend).is_ok());
    let mut wrong = blend.clone();
    wrong["combination"]["samples"][0]["mean_return"] = json!(0);
    assert!(decode::<ResearchBlend>(&wrong).is_err());
    blend["components"][1]["publication"]["expression"] = json!("private");
    assert!(decode::<ResearchBlend>(&blend).is_err());
    assert!(decode::<StrategyBlendComparison>(&matched).is_ok());
    matched["handoff"]["research"][0]["source"] = json!("private");
    assert!(decode::<StrategyBlendComparison>(&matched).is_err());
    matched["all_matched"] = json!(false);
    matched["differences"] = json!(["weights"]);
    matched["handoff"] = Value::Null;
    assert!(decode::<StrategyBlendComparison>(&matched).is_ok());
    matched.as_object_mut().unwrap().remove("handoff");
    assert!(decode::<StrategyBlendComparison>(&matched).is_err());
    assert_eq!(
        routes::input::<ResearchDecayQuery>(&decay_query).unwrap(),
        decay_query
    );
    assert_eq!(
        routes::input::<CompareResearch>(&side_by_side).unwrap(),
        side_by_side
    );
    let mut duplicate = side_by_side.clone();
    duplicate["right"]["run_id"] = side_by_side["left"]["run_id"].clone();
    assert!(routes::input::<CompareResearch>(&duplicate).is_err());
    assert_eq!(
        routes::input::<ResearchHistoryQuery>(&filters).unwrap(),
        filters
    );
    assert!(decode::<ResearchDecay>(&decay).is_ok());
    decay["horizons"][1]["samples"][0]["pearson"]["interval"]
        .as_object_mut()
        .unwrap()
        .remove("lower");
    assert!(decode::<ResearchDecay>(&decay).is_err());
    assert!(decode::<ResearchComparison>(&comparison_result).is_ok());
    comparison_result["right"]["samples"][0]["change"]["mean_return"] = json!(0);
    assert!(decode::<ResearchComparison>(&comparison_result).is_err());
    let mut original = study_page.clone();
    original["items"][0]["run"]["revision"] = json!(2);
    original["items"][0]["run"]["attempt_number"] = json!(1);
    assert_eq!(
        json!(history::<ResearchHistory>(original.clone()).unwrap()),
        study_page
    );
    original["items"][0]["source"] = json!("private");
    assert!(history::<ResearchHistory>(original).is_err());
    assert_eq!(routes::input::<StudyPublication>(&single).unwrap(), single);
    assert_eq!(
        routes::input::<ResearchCorrelationsQuery>(&group).unwrap(),
        group
    );
    assert!(decode::<ResearchAnalysis>(&signal_analysis).is_ok());
    let mut invalid = signal_analysis.clone();
    invalid["samples"][0]["buckets"][0]["mean_return"] = json!(0);
    assert!(decode::<ResearchAnalysis>(&invalid).is_err());
    signal_analysis["samples"][1]["autocorrelation"]
        .as_object_mut()
        .unwrap()
        .remove("decimal_value");
    assert!(decode::<ResearchAnalysis>(&signal_analysis).is_err());
    assert!(decode::<ResearchCorrelations>(&correlations).is_ok());
    let mut incompatible = correlations.clone();
    incompatible["pairs"][0]["input_differences"] = json!(["sources"]);
    incompatible["pairs"][0]["samples"] = json!([]);
    assert!(decode::<ResearchCorrelations>(&incompatible).is_ok());
    correlations["publications"][0]["expression"] = json!("private");
    assert!(decode::<ResearchCorrelations>(&correlations).is_err());
    assert!(decode::<BacktestDetails>(&detail).is_ok());
    detail["strategy"]["factors"][0]["source_text"] = json!("private");
    assert!(decode::<BacktestDetails>(&detail).is_err());
    assert!(decode::<BacktestTrades>(&trades).is_ok());
    trades["items"][0]["event_ns"] = json!(1_796_085_000_000_000_000_i64);
    assert!(decode::<BacktestTrades>(&trades).is_err());
    trades["items"] = json!([]);
    trades["total"] = json!("0");
    assert!(decode::<BacktestTrades>(&trades).is_ok());
    assert!(decode::<BacktestCurve>(&curve).is_ok());
    curve["items"][0]
        .as_object_mut()
        .unwrap()
        .remove("drawdown");
    assert!(decode::<BacktestCurve>(&curve).is_err());
    assert!(decode::<BacktestComparison>(&comparison).is_ok());
    comparison["differences"]["fees"]["USDT"] = json!(0);
    assert!(decode::<BacktestComparison>(&comparison).is_err());
    comparison["same_inputs"] = json!(false);
    comparison["input_differences"] = json!(["initial_cash"]);
    comparison["differences"] = Value::Null;
    assert!(decode::<BacktestComparison>(&comparison).is_ok());
    comparison.as_object_mut().unwrap().remove("differences");
    assert!(decode::<BacktestComparison>(&comparison).is_err());
    let mut original = history_page.clone();
    original["items"][0]["run"]["revision"] = json!(2);
    original["items"][0]["run"]["attempt_number"] = json!(1);
    assert_eq!(
        json!(history::<BacktestHistory>(original.clone()).unwrap()),
        history_page
    );
    original["items"][0]["run"] = json!({"kind":"BACKTEST","run_id":ID,"revision":0,
        "state":"QUEUED","terminal":false,"cancel_requested":false,"attempt_id":null,
        "attempt_number":null,"attempt_state":null,"publication_fingerprint":null});
    let queued = json!(history::<BacktestHistory>(original.clone()).unwrap());
    assert_eq!(queued["items"][0]["run"]["revision"], "0");
    assert_eq!(
        queued["items"][0]["run"].get("attempt_number"),
        Some(&Value::Null)
    );
    original["items"][0]["run"]["owner"] = json!("writer");
    assert!(history::<BacktestHistory>(original).is_err());
    assert!(decode::<BacktestAnalysis>(&analysis).is_ok());
    analysis["open_position"]
        .as_object_mut()
        .unwrap()
        .remove("detail");
    assert!(decode::<BacktestAnalysis>(&analysis).is_err());
    analysis["open_position"] = Value::Null;
    analysis["items"] = json!([{"attribution":null,"cycle":"1","opened_ns":"100","closed_ns":"200","holding_ns":"100",
        "quantity":"0.001","gross_pnl":"1","fees":"0.002","net_pnl":"0.998","fill_count":"2"}]);
    assert!(decode::<BacktestAnalysis>(&analysis).is_ok());
    analysis["items"][0]["holding_ns"] = json!(100);
    assert!(decode::<BacktestAnalysis>(&analysis).is_err());
    assert!(decode::<BacktestComparisonPage>(&aligned).is_ok());
    aligned["items"][0]["points"][1] = json!({});
    assert!(decode::<BacktestComparisonPage>(&aligned).is_err());
    aligned["items"][0]["points"][1] = Value::Null;
    aligned["series"][0]
        .as_object_mut()
        .unwrap()
        .remove("worst_close_drawdown");
    assert!(decode::<BacktestComparisonPage>(&aligned).is_err());
    assert!(decode::<BacktestPositions>(&positions).is_ok());
    positions["items"][0]["before_quantity"] = json!(0);
    assert!(decode::<BacktestPositions>(&positions).is_err());
    assert!(decode::<BacktestDaily>(&daily).is_ok());
    daily["items"][0]["partial_day"] = json!(true);
    daily["items"][0]["excess_return"] = Value::Null;
    assert!(decode::<BacktestDaily>(&daily).is_ok());
    daily["items"][0]
        .as_object_mut()
        .unwrap()
        .remove("excess_return");
    assert!(decode::<BacktestDaily>(&daily).is_err());
    joint["research"] = json!([joint["research"][0]]);
    joint["research"][0]["alias"] = json!("close");
    assert_eq!(
        routes::input::<BacktestResearchQuery>(&joint).unwrap(),
        joint
    );
    assert!(decode::<BacktestResearch>(&research).is_ok());
    research["items"][0]["factors"][1]["same_value"] = json!("false");
    assert!(decode::<BacktestResearch>(&research).is_err());
    research["items"][0]["factors"][1]["same_value"] = Value::Null;
    research["comparisons"][0]["samples"][0]["raw"] = json!("private");
    assert!(decode::<BacktestResearch>(&research).is_err());
}

const OWNER: &str = "factor-owner-only-protocol-test-credential";
pub(super) const BUILD: &str = "factor-build-only-protocol-test-credential";
pub(super) const STRATEGY: &str = "strategy-author-only-protocol-test-credential";
const GRANT: &str = "a9620224-3fb2-4f83-9f4c-8f6f3ed2995e";

fn proposer_token() -> String {
    format!("oa-proposal-v1.{GRANT}.{}", "b".repeat(64))
}

fn factor_config() -> Value {
    let mut entries = config();
    entries.as_array_mut().unwrap().extend([
        json!({"subject":"owner", "access":"factor_owner", "token_sha256":sha256_hex(OWNER.as_bytes())}),
        json!({"subject":"assistant", "access":"factor_proposer", "token_sha256":sha256_hex(proposer_token().as_bytes())}),
        json!({"subject":"reader", "access":"factor_build", "token_sha256":sha256_hex(BUILD.as_bytes())}),
        json!({"subject":"reader", "access":"strategy_author", "token_sha256":sha256_hex(STRATEGY.as_bytes())}),
    ]);
    entries
}

// 模拟构建服务的交付状态。受控协议样本不代表已有真实构建记录。
pub(super) fn build_example(lookup: bool) -> (Value, Value, Value) {
    let mut wire = json!({
        "factor":{"factor_confirmation_command_id":ID,"factor_publication_command_id":PREP,
            "parameters":{"period":{"integer":"5"}}},
        "factor_revision_fingerprint":"a".repeat(64),
        "builder_artifact_fingerprint":"b".repeat(64)
    });
    if lookup {
        wire["builder_artifact_fingerprint"] = Value::Null;
    }
    let mut record = wire.clone();
    record["factor"]["parameters"] = json!({"period":5});
    let status = json!({
        "factor_revision_fingerprint":wire["factor_revision_fingerprint"],
        "builder_artifact_fingerprint":"b".repeat(64),
        "requested_parameters_fingerprint":"c".repeat(64),
        "parameters_fingerprint":"d".repeat(64),
        "state":if lookup { "NOT_OBSERVED" } else { "FAILED" },
        "certificate":null,
        "failure_code":(!lookup).then_some("FACTOR_CERTIFICATION_FAILED"),
    });
    (wire, record, status)
}

// 模拟正式应用层的原命令和回执，仅校验传输、授权及公开字段。
pub(super) fn factor_examples() -> Vec<(&'static str, &'static str, Value, Value)> {
    let stage = "9ebcd8bb-896c-4d25-accf-80631176bd83";
    let session = "25b7cbab-db82-4d1e-8b2d-3e175c4f65a1";
    let confirm = "3a86d5ad-ac87-48d8-a018-628f7f0452c8";
    let publish = "dc58ab63-85d4-44b1-aba9-1bf6551c5175";
    let factor = format!("private.factor.agent_{}", "c".repeat(64));
    let source = r#"{"factor_set":"onlyalpha.private","factor_set_version":"1","name":"price_close","description":"Closed price","expression":"$close"}"#;
    let origin = json!({"session_id":session,"event_fingerprint":"1".repeat(64),
        "result_fingerprint":"2".repeat(64),"workflow_fingerprint":"3".repeat(64),"model_revision":"4".repeat(64)});
    let candidate = json!({"name":"收盘价","purpose":"观察收盘价","hypothesis":"使用已闭合的收盘价",
        "asset_name":"price_close","source_text":source});
    let bases = json!({"factor_id":factor,"expected_proposal_fingerprint":null,
        "expected_revision_fingerprint":null,"expected_draft_fingerprint":null,"expected_display_fingerprint":null});
    let mut current = bases.clone();
    current["expected_proposal_fingerprint"] = json!("5".repeat(64));
    let proposal = json!({"command_id":stage,"proposal_fingerprint":"5".repeat(64)});
    let review = json!({"command_id":stage,"proposal_fingerprint":proposal["proposal_fingerprint"],
        "service_subject":"assistant","factor_id":factor,"origin":origin,"candidate":candidate,
        "source_sha256":sha256_hex(source.as_bytes()),"canonical_expression":"$close",
        "expression_fingerprint":"6".repeat(64),"allowed_inputs":["close"],
        "draft_fingerprint":"7".repeat(64),"bases":bases,"current_bases":current});
    let confirmation = json!({"command_id":confirm,"proposal_fingerprint":proposal["proposal_fingerprint"],
        "factor_id":factor,"draft_fingerprint":review["draft_fingerprint"],"display_fingerprint":"8".repeat(64)});
    let mut publication_request = confirmation.clone();
    publication_request["command_id"] = json!(publish);
    publication_request["confirmation_command_id"] = json!(confirm);
    let publication = json!({"command_id":publish,"confirmation_command_id":confirm,
        "factor_id":factor,"proposal_fingerprint":proposal["proposal_fingerprint"],
        "revision_fingerprint":"9".repeat(64),"parent_revision_fingerprint":null,"source_sha256":review["source_sha256"]});
    let grant = json!({"command_id":ID,"grant_id":GRANT,"grant_fingerprint":"a".repeat(64)});
    let revoke = json!({"command_id":PREP,"grant_id":GRANT});
    let mut state = grant.clone();
    state["revoked"] = json!(true);
    let mut revoked = state.clone();
    revoked["command_id"] = json!(PREP);
    vec![
        (
            "grants",
            "grant_factor_proposals",
            json!({"command_id":ID,"grant_id":GRANT,
            "service_subject":"assistant","credential_sha256":sha256_hex(proposer_token().as_bytes()),
            "proposal_limit":1,"expires_at_unix_ms":"1893456000000"}),
            grant,
        ),
        (
            "proposals/bases",
            "read_factor_bases",
            json!({"session_id":session}),
            bases,
        ),
        (
            "proposals",
            "stage_factor_proposal",
            json!({"command_id":stage,"origin":origin,"candidate":candidate,
            "expected_proposal_fingerprint":null,"expected_revision_fingerprint":null,
            "expected_draft_fingerprint":null,"expected_display_fingerprint":null}),
            proposal.clone(),
        ),
        (
            "proposals/lookup",
            "observe_factor_proposal",
            json!({"command_id":stage}),
            proposal.clone(),
        ),
        (
            "grants/revoke",
            "revoke_factor_grant",
            revoke.clone(),
            revoke,
        ),
        (
            "grants/lookup",
            "observe_factor_grant",
            json!({"command_id":ID,"action":"GRANT"}),
            state,
        ),
        (
            "grants/lookup",
            "observe_factor_grant",
            json!({"command_id":PREP,"action":"REVOKE"}),
            revoked,
        ),
        (
            "proposals/review",
            "review_factor_proposal",
            json!({"command_id":stage}),
            review,
        ),
        (
            "confirmations",
            "confirm_factor_proposal",
            json!({"command_id":confirm,
            "proposal_fingerprint":proposal["proposal_fingerprint"]}),
            confirmation.clone(),
        ),
        (
            "confirmations/lookup",
            "observe_factor_confirmation",
            json!({"command_id":confirm}),
            confirmation,
        ),
        (
            "publications",
            "publish_factor",
            publication_request,
            publication.clone(),
        ),
        (
            "publications/lookup",
            "observe_factor_publication",
            json!({"command_id":publish,"confirmation_command_id":confirm}),
            publication,
        ),
    ]
}

fn proposer_operation(op: &str) -> bool {
    matches!(
        op,
        "read_factor_bases" | "stage_factor_proposal" | "observe_factor_proposal"
    )
}

pub(super) fn author_examples() -> Vec<(&'static str, &'static str, Value, Value, Value)> {
    let target = json!({"market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE","entry_point":"moving_average_strategy"});
    let mut target_inner = target.clone();
    target_inner["market"] = json!("SPOT");
    let requirements = json!({"entry_point":"moving_average_strategy","requires_saved_blend":false,
        "factor_aliases":["fast","slow"],"relative_limit_parameters":{"buy_offset_bps":"integer","sell_offset_bps":"integer"},"required_parameters":{"target_quantity":"size","buy_limit":"decimal","sell_limit":"decimal"}});
    let source = |period: &str| json!({"factor_confirmation_command_id":ID,"factor_publication_command_id":PREP,"parameters":{"period":{"integer":period}}});
    let parameters = json!({"target_quantity":{"decimal":"0.003"},"buy_limit":{"decimal":"59900"},"sell_limit":{"decimal":"59600"}});
    let plan = json!({"target":target,"strategy_parameters":parameters,"factors":{"fast":source("5"),"slow":source("20")},"blend":null});
    let mut inner = plan.clone();
    inner["target"] = target_inner.clone();
    inner["factors"]["fast"]["parameters"]["period"] = json!(5);
    inner["factors"]["slow"]["parameters"]["period"] = json!(20);
    let id = "private.strategy.moving_average";
    let [(_, _, _, detail), _] = strategy_examples();
    let preview = json!({"preview_fingerprint":"f".repeat(64),"definition_fingerprint":detail["definition_fingerprint"],"warmup_rows":19,
        "factors":detail["factors"],"strategy_parameters":parameters});
    let save = json!({"strategy_id":id,"command_id":ID,"expected_revision_fingerprint":null,
        "expected_draft_fingerprint":null,"preview_fingerprint":preview["preview_fingerprint"],"plan":plan});
    let mut saved = save.clone();
    saved["plan"] = inner.clone();
    let receipt = json!({"strategy_id":id,"draft_fingerprint":"d".repeat(64)});
    let lookup = json!({"strategy_id":id,"command_id":ID});
    let status = json!({"strategy_id":id,"command_id":ID,"draft_fingerprint":receipt["draft_fingerprint"],
        "current_revision_fingerprint":null,"current_draft_fingerprint":receipt["draft_fingerprint"],
        "is_current_draft":true,"is_unpublished_current_draft":true,"entry_point":target["entry_point"],
        "definition_fingerprint":detail["definition_fingerprint"],"strategy_parameters":parameters,
        "factor_revisions":detail["factors"].as_array().unwrap().iter().map(|v|json!({"alias":v["alias"],"factor_id":v["factor_id"],"factor_revision_fingerprint":v["factor_revision_fingerprint"]})).collect::<Vec<_>>(),"blend":null});
    let publish = json!({"strategy_id":id,"command_id":PREP,"save_command_id":ID,"draft_fingerprint":receipt["draft_fingerprint"]});
    let result = json!({"strategy_id":id,"strategy_revision_fingerprint":"b".repeat(64),"definition_fingerprint":detail["definition_fingerprint"]});
    let page = json!({"limit":2,"cursor":null});
    let current = json!({"strategy_id":id});
    let copy = json!({"strategy_id":id,"strategy_revision_fingerprint":"b".repeat(64)});
    let pair = json!({"strategy_id":id,"left_revision_fingerprint":"b".repeat(64),"right_revision_fingerprint":"c".repeat(64)});
    let diff = json!({"left":plan,"right":plan,"target_changed":false,"blend_changed":false,"configuration_changes":{"management":[],"conditions":[],"size_changed":false,"left_size":{"decimal":"0.003"},"right_size":{"decimal":"0.003"}},"changed_factors":[],"changed_parameters":[]});
    let edit = json!({"plan":plan,"status":status});
    let directory = json!({"items":[status],"next_cursor":null});
    let refs = json!([{"alias":"fast","run_id":ID,"publication_fingerprint":"a".repeat(64)},{"alias":"slow","run_id":PREP,"publication_fingerprint":"b".repeat(64)}]);
    let from_wire = json!({"target":target,"strategy_parameters":parameters,"research":refs});
    let from_inner =
        json!({"target":target_inner,"strategy_parameters":parameters,"research":refs});
    let history = json!({"strategy_id":id,"limit":2,"cursor":null});
    let history_reply = json!({"items":[{"strategy_id":id,"strategy_revision_fingerprint":"b".repeat(64),"parent_revision_fingerprint":null,"entry_point":target["entry_point"],"definition_fingerprint":detail["definition_fingerprint"],"editable":true,"blend":null}],"next_cursor":null});
    let template = plan.clone();
    let mut conditional = plan.clone();
    conditional["target"]["entry_point"] = json!("conditional_spot_strategy");
    conditional["strategy_parameters"]["conditions"] = json!({
        "entry":{"mode":"ALL","items":[{"left":{"factor":"fast"},"op":"CROSS_ABOVE","right":{"factor":"slow"}}]},
        "exit":{"mode":"ANY","items":[{"left":{"factor":"fast"},"op":"LE","right":{"previous":"slow"}},
            {"left":{"factor":"slow"},"op":"LT","right":{"decimal":"0"}}]}});
    conditional["strategy_parameters"]["trailing_stop_bps"] = json!({"integer":"20"});
    conditional["strategy_parameters"]["cooldown_bars"] = json!({"integer":"2"});
    let mut conditional_inner = inner.clone();
    conditional_inner["target"]["entry_point"] = conditional["target"]["entry_point"].clone();
    conditional_inner["strategy_parameters"] = conditional["strategy_parameters"].clone();
    let mut conditional_preview = preview.clone();
    conditional_preview["strategy_parameters"] = conditional["strategy_parameters"].clone();
    conditional_preview["warmup_rows"] = json!(20);
    let mut study = from_wire.clone();
    study["target"] = conditional["target"].clone();
    study["strategy_parameters"] = conditional["strategy_parameters"].clone();
    let mut study_inner = study.clone();
    study_inner["target"] = conditional_inner["target"].clone();
    let mut draft = save.clone();
    draft["plan"] = conditional.clone();
    let list =
        json!({"market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE","template_id":"average"});
    let templates = json!({"items":[{"target":target,"template_id":"average","title":"双均线",
        "strategy_parameters":{"target_quantity":{"notional":"200"},"buy_offset_bps":{"integer":"35"},"sell_offset_bps":{"integer":"-35"}},
        "factors":{"fast":{"asset":"ema","period":5},"slow":{"asset":"ema","period":20}},"requires_saved_blend":false}]});
    let binding = json!({"factor_confirmation_command_id":ID,"factor_publication_command_id":PREP});
    let mut from_template = list.clone();
    from_template["factors"] = json!({"fast":binding,"slow":binding});
    from_template["blend"] = Value::Null;
    let mut derived = plan.clone();
    derived["strategy_parameters"] = templates["items"][0]["strategy_parameters"].clone();
    let mut draft_inner = draft.clone();
    draft_inner["plan"] = conditional_inner.clone();
    vec![
        (
            "strategies/describe",
            "describe_strategy",
            target,
            target_inner,
            requirements,
        ),
        (
            "strategies/preview",
            "preview_strategy",
            plan,
            inner,
            preview,
        ),
        (
            "strategies/templates",
            "list_strategy_templates",
            list.clone(),
            list,
            templates,
        ),
        (
            "strategies/from-template",
            "strategy_from_template",
            from_template.clone(),
            from_template,
            derived,
        ),
        (
            "strategies/drafts",
            "save_strategy_draft",
            save,
            saved,
            receipt.clone(),
        ),
        (
            "strategies/drafts/lookup",
            "observe_strategy_draft",
            lookup.clone(),
            lookup,
            status,
        ),
        (
            "strategies/publications",
            "publish_strategy_revision",
            publish.clone(),
            publish.clone(),
            result.clone(),
        ),
        (
            "strategies/publications/lookup",
            "observe_strategy_revision",
            publish.clone(),
            publish,
            result,
        ),
        (
            "strategies/from-research",
            "strategy_from_research",
            from_wire,
            from_inner,
            template.clone(),
        ),
        (
            "strategies/publications/history",
            "strategy_revision_history",
            history.clone(),
            history,
            history_reply,
        ),
        (
            "strategies/drafts/list",
            "list_strategy_drafts",
            page.clone(),
            page,
            directory,
        ),
        (
            "strategies/drafts/current",
            "current_strategy_draft",
            current.clone(),
            current,
            edit,
        ),
        (
            "strategies/publications/copy",
            "copy_strategy_revision",
            copy.clone(),
            copy,
            template,
        ),
        (
            "strategies/publications/compare",
            "compare_strategy_revisions",
            pair.clone(),
            pair,
            diff,
        ),
        (
            "strategies/preview",
            "preview_strategy",
            conditional.clone(),
            conditional_inner,
            conditional_preview,
        ),
        (
            "strategies/from-research",
            "strategy_from_research",
            study,
            study_inner,
            conditional,
        ),
        (
            "strategies/drafts",
            "save_strategy_draft",
            draft,
            draft_inner,
            receipt,
        ),
    ]
}

fn check_factor_roles() {
    fn check<T: serde::de::DeserializeOwned + serde::Serialize>(mut reply: Value) {
        assert!(decode::<T>(&reply).is_ok());
        reply["credential_sha256"] = json!("b".repeat(64));
        assert!(decode::<T>(&reply).is_err());
    }

    let transport = |entries: Value| Transport {
        grants: Arc::new(grants(&entries.to_string()).unwrap()),
        input: Arc::new(Semaphore::new(1)),
        calls: mpsc::channel(1).0,
    };
    for (index, key, value) in [
        (2, "mcp", json!(true)),
        (2, "research_sources", json!(["a".repeat(64)])),
        (3, "research_sources", json!(["a".repeat(64)])),
        (4, "research_sources", json!(["a".repeat(64)])),
    ] {
        let mut config = factor_config();
        config[index][key] = value;
        assert!(grants(&config.to_string()).is_err());
    }
    let proposer = proposer_token();
    let mut swapped = factor_config();
    swapped[2]["access"] = json!("factor_proposer");
    swapped[3]["access"] = json!("factor_owner");
    let wrong = transport(swapped);
    assert!(wrong.authorize(&proposer).is_err());
    assert!(wrong.authorize(OWNER).is_err());
    let original = transport(factor_config());
    let owner = original.authorize(OWNER).unwrap();
    let agent = original.authorize(&proposer).unwrap();
    let reader = original.authorize(READ).unwrap();
    let writer = original.authorize(WRITE).unwrap();
    let requester = original.authorize(BUILD).unwrap();
    let author = original.authorize(STRATEGY).unwrap();
    for (_, op, _, _, reply) in author_examples() {
        assert!(author.check(op).is_ok());
        for other in [&reader, &writer, &agent, &owner, &requester] {
            assert!(other.check(op).is_err());
        }
        match op {
            "describe_strategy" => check::<StrategyRequirements>(reply),
            "list_strategy_templates" => check::<StrategyTemplates>(reply),
            "strategy_from_template" => check::<StrategyPlan>(reply),
            "preview_strategy" => check::<StrategyPreview>(reply),
            "save_strategy_draft" => check::<StrategySaved>(reply),
            "list_strategy_drafts" => check::<StrategyDraftDirectory>(reply),
            "current_strategy_draft" => check::<StrategyEdit>(reply),
            "strategy_from_research" => check::<StrategyPlan>(reply),
            "strategy_revision_history" => check::<StrategyHistory>(reply),
            "copy_strategy_revision" => check::<StrategyPlan>(reply),
            "compare_strategy_revisions" => check::<StrategyRevisionDiff>(reply),
            "observe_strategy_draft" => check::<StrategyDraftStatus>(reply),
            _ => check::<StrategyPublished>(reply),
        }
    }
    for op in [
        "publish_factor",
        "request_factor_build",
        "admit_backtest",
        "save_private_strategy_draft",
    ] {
        assert!(author.check(op).is_err());
    }
    let mut invalid = author_examples()
        .into_iter()
        .find(|(_, op, wire, _, _)| {
            *op == "preview_strategy" && wire["strategy_parameters"].get("conditions").is_some()
        })
        .unwrap()
        .2;
    assert!(routes::input::<StrategyPlan>(&invalid).is_ok());
    invalid["strategy_parameters"]["conditions"]["entry"]["items"][0]["lookahead"] = json!(1);
    assert!(routes::input::<StrategyPlan>(&invalid).is_err());
    let mut invalid = author_examples()[1].2.clone();
    invalid["strategy_parameters"]["buy_limit"] = json!({"decimal":"-1"});
    assert!(routes::input::<StrategyPlan>(&invalid).is_err());
    for (op, action) in [
        ("factor_build_status", Operation::Observe),
        ("request_factor_build", Operation::Update),
    ] {
        assert_eq!(requester.check(op).unwrap(), action);
        for other in [&reader, &writer, &agent, &owner] {
            assert!(other.check(op).is_err());
        }
        assert!(Operation::parse(op, true).is_err());
    }
    for lookup in [false, true] {
        let (_, _, reply) = build_example(lookup);
        check::<FactorBuildStatus>(reply);
    }
    for denied in [
        "build_factor",
        "prepare_research",
        "admit_backtest",
        "inspect_factor",
        "read_market_bars",
    ] {
        assert!(owner.check(denied).is_err() && agent.check(denied).is_err());
        assert!(requester.check(denied).is_err());
    }
    for (_, op, _, reply) in factor_examples() {
        assert!(requester.check(op).is_err());
        assert!(
            reader.check(op).is_err() && writer.check(op).is_err(),
            "{op}"
        );
        assert_eq!(agent.check(op).is_ok(), proposer_operation(op), "{op}");
        assert_eq!(owner.check(op).is_ok(), !proposer_operation(op), "{op}");
        match op {
            "grant_factor_proposals" => check::<FactorGrantReceipt>(reply),
            "revoke_factor_grant" => check::<FactorRevocationReceipt>(reply),
            "observe_factor_grant" => check::<FactorGrantState>(reply),
            "read_factor_bases" => check::<FactorEditBases>(reply),
            "stage_factor_proposal" | "observe_factor_proposal" => check::<ProposalReceipt>(reply),
            "review_factor_proposal" => check::<FactorProposalReview>(reply),
            "confirm_factor_proposal" | "observe_factor_confirmation" => {
                check::<FactorConfirmation>(reply)
            }
            "publish_factor" | "observe_factor_publication" => check::<FactorPublication>(reply),
            _ => panic!("未覆盖的因子操作 {op}"),
        }
    }
}

#[test]
fn strict_grants_and_exact_protocol_values() {
    let mut query = json!({"market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE"});
    assert!(decode::<StrategyTemplatesQuery>(&query).is_err());
    query["template_id"] = Value::Null;
    let query = decode::<StrategyTemplatesQuery>(&query)
        .unwrap()
        .record()
        .unwrap();
    let listing = crate::admission::templates::catalog(&query).unwrap();
    let items = listing["items"].as_array().unwrap();
    assert_eq!(items.len(), 76);
    for (id, key, expected) in [
        ("risk_profit_lock", "profit_lock_r_milli", "500"),
        ("risk_trailing", "trailing_stop_r_milli", "1000"),
        ("risk_step_lock", "second_profit_lock_after_partial", "2"),
        ("risk_giveback", "trailing_giveback_bps", "4000"),
        ("risk_progress", "progress_min_r_milli", "3000"),
        ("risk_progress_staged", "second_progress_check_bars", "4"),
        ("risk_stagnation", "stagnation_bars", "2"),
        ("risk_partial_timeout", "second_partial_timeout_bars", "1"),
        ("reentry_cooldown", "stop_cooldown_bars", "10"),
        ("reentry_confirm", "rearm_after_time", "1"),
        ("reentry_recovery", "recovery_r_milli", "500"),
        ("reentry_pullback", "pullback_bps", "4"),
        ("size_after_stop", "stop_size_bps", "5000"),
        ("size_loss_ladder", "second_loss_size_bps", "4000"),
        ("size_win_restore", "staged_size_restore", "1"),
        ("size_reentry_risk", "stop_size_bps", "5000"),
        ("drawdown_size", "drawdown_size_bps", "5000"),
        ("drawdown_ladder", "second_drawdown_trigger_bps", "2"),
        ("drawdown_restore", "drawdown_restore_confirm_bars", "2"),
        ("drawdown_loss_risk", "drawdown_size_bps", "4000"),
        ("drawdown_pause", "drawdown_pause_bars", "12"),
        ("drawdown_probe", "drawdown_probe_size_bps", "3000"),
        ("drawdown_probe_retry", "drawdown_repause_bars", "12"),
        ("drawdown_recovery", "drawdown_probe_max_entries", "3"),
        ("drawdown_reduce", "drawdown_reduce_close_bps", "5000"),
        ("drawdown_exit", "drawdown_exit_bps", "3"),
        ("drawdown_reduce_exit", "drawdown_exit_bps", "5"),
        ("drawdown_exit_recovery", "drawdown_cooldown_bars", "3"),
        ("daily_loss_size", "daily_loss_size_bps", "5000"),
        ("daily_drawdown_size", "daily_drawdown_size_bps", "5000"),
        (
            "daily_loss_size_ladder",
            "second_daily_loss_size_bps",
            "4000",
        ),
        (
            "daily_drawdown_size_ladder",
            "second_daily_drawdown_size_bps",
            "4000",
        ),
        ("daily_size_restore", "daily_loss_trigger_bps", "1"),
        ("daily_size_mixed", "daily_drawdown_size_bps", "5000"),
        ("daily_loss_size_recovery", "daily_loss_restore_bps", "0"),
        (
            "daily_drawdown_size_recovery",
            "daily_drawdown_restore_bps",
            "0",
        ),
        (
            "daily_loss_size_staged_recovery",
            "second_daily_loss_restore_bps",
            "1",
        ),
        (
            "daily_drawdown_size_staged_recovery",
            "second_daily_drawdown_restore_bps",
            "1",
        ),
        (
            "daily_size_retrigger",
            "daily_drawdown_restore_confirm_bars",
            "2",
        ),
        (
            "daily_size_recovery_mixed",
            "daily_drawdown_restore_confirm_bars",
            "3",
        ),
        ("daily_loss_reduce", "daily_loss_reduce_bps", "1"),
        (
            "daily_drawdown_reduce",
            "daily_drawdown_reduce_close_bps",
            "3000",
        ),
        (
            "daily_loss_reduce_ladder",
            "second_daily_loss_reduce_close_bps",
            "6000",
        ),
        (
            "daily_drawdown_reduce_ladder",
            "second_daily_drawdown_reduce_close_bps",
            "6000",
        ),
        ("daily_reduce_exit", "exit_on_daily_loss", "1"),
        ("daily_reduce_mixed", "partial_take_profit_bps", "8"),
        ("daily_loss_exit", "exit_on_daily_loss", "1"),
        ("daily_drawdown_exit", "exit_on_daily_drawdown", "1"),
        ("daily_risk_exit", "max_daily_loss_bps", "1"),
        ("daily_exit_recovery", "drawdown_reentry_size_bps", "6000"),
        ("drawdown_reduce_ladder", "second_drawdown_reduce_bps", "4"),
        ("drawdown_reduce_jump", "drawdown_reduce_bps", "1"),
        ("drawdown_reduce_ladder_exit", "drawdown_exit_bps", "5"),
        (
            "drawdown_reduce_mixed",
            "second_drawdown_reduce_close_bps",
            "6000",
        ),
    ] {
        let template = items.iter().find(|item| item["template_id"] == id).unwrap();
        assert_eq!(template["strategy_parameters"][key]["integer"], expected);
    }
    for (id, take) in [
        ("fixed_risk_reward", "3000"),
        ("atr_risk_reward", "1500"),
        ("risk_ladder", "2750"),
        ("risk_staged", "4000"),
    ] {
        let template = items.iter().find(|item| item["template_id"] == id).unwrap();
        assert_eq!(
            template["strategy_parameters"]["take_profit_r_milli"]["integer"],
            take
        );
    }
    assert!(decode::<StrategyTemplates>(&listing).is_ok());
    check_factor_roles();
    check_report_responses();
    let filters = json!({"strategy_id":"private.strategy.moving_average","strategy_revision_fingerprint":"e".repeat(64),
        "market":"BINANCE_USDM","state":"CANCEL_REQUESTED","start_ns":"1796083200000000000",
        "end_ns":"1796169600000000000","limit":1,"cursor":format!("{}.{}", "a".repeat(64), "b".repeat(64))});
    assert_eq!(
        routes::input::<BacktestHistoryQuery>(&filters).unwrap(),
        filters
    );
    let mut duplicate = config();
    duplicate[1]["token_sha256"] = duplicate[0]["token_sha256"].clone();
    assert!(grants(&duplicate.to_string()).is_err());
    for raw in [r#"[]"#, r#"[{"subject":"a","subject":"b"}]"#] {
        assert!(grants(raw).is_err());
    }
    assert!(
        grants(&json!([["reader", "observe", sha256_hex(READ.as_bytes())]]).to_string()).is_err()
    );
    let mut scoped = config();
    scoped[0]["subject"] = "writer".into();
    scoped[0]["research_sources"] = json!(["a".repeat(64)]);
    let access = grants(&scoped.to_string()).unwrap();
    let pin = "a".repeat(64);
    assert!(
        access[&sha256_hex(READ.as_bytes())]
            .subject
            .allows_research(Some(&pin))
    );
    assert!(
        !access[&sha256_hex(WRITE.as_bytes())]
            .subject
            .allows_research(Some(&pin))
    );
    scoped[0]["research_sources"] = json!([pin, pin]);
    assert!(grants(&scoped.to_string()).is_err());
    for (field, value) in [
        ("access", "admin"),
        ("token_sha256", "x"),
        ("subject", ""),
        ("owner", "x"),
    ] {
        let mut v = config();
        v[0][field] = value.into();
        assert!(grants(&v.to_string()).is_err());
    }
    for denied in [
        "0.0.0.0:20",
        "[::]:80",
        "127.0.0.1:80/path",
        "localhost:80",
        "127.0.0.1:99@10.0.0.1:99",
    ] {
        assert!(local(denied).is_none());
    }
    assert!(local("[::1]:0").is_some());
    let input = json!({
        "factor_confirmation_command_id":ID,"factor_publication_command_id":PREP,
        "parameters":{"integer":{"integer":"9007199254740993"},"decimal":{"decimal":"1.0000000000000001"}}
    });
    let r = Factor::deserialize(&input).unwrap().record().unwrap();
    assert_eq!(r["parameters"]["integer"].as_u64(), Some(9007199254740993));
    assert_eq!(r["parameters"]["decimal"], "1.0000000000000001");
    let mut float = input;
    float["parameters"]["integer"] = json!(9007199254740993u64);
    assert!(Factor::deserialize(float).is_err());
    let (_, _, mut inspection) = inspection_example();
    assert!(crate::http::decode::<FactorInspection>(&inspection).is_ok());
    inspection
        .as_object_mut()
        .unwrap()
        .remove("certification_supported");
    assert!(crate::http::decode::<FactorInspection>(&inspection).is_err());
    inspection["certification_supported"] = json!(true);
    assert!(crate::http::decode::<FactorInspection>(&inspection).is_ok());
    inspection["factor"]["source_text"] = json!("$close");
    assert!(crate::http::decode::<FactorInspection>(&inspection).is_err());
    for (_, page) in market_bar_examples() {
        assert!(decode::<MarketBarsPage>(&page).is_ok());
        for (key, value) in [
            ("close_ns", json!(1_796_083_260_000_000_000_i64)),
            ("volume", json!(1)),
            ("evidence", json!({})),
        ] {
            let mut invalid = page.clone();
            invalid["items"][0][key] = value;
            assert!(decode::<MarketBarsPage>(&invalid).is_err());
        }
    }
    let [(_, _, _, mut details), (_, _, mut query, mut comparison)] = strategy_examples();
    assert!(crate::http::decode::<StrategyInspection>(&details).is_ok());
    details["factors"][0]["expression"] = json!("$close");
    assert!(crate::http::decode::<StrategyInspection>(&details).is_err());
    assert!(crate::http::decode::<StrategyResearchComparison>(&comparison).is_ok());
    comparison["comparisons"][0]["owner"] = json!("writer");
    assert!(crate::http::decode::<StrategyResearchComparison>(&comparison).is_err());
    query["strategy_id"] = json!("private.strategy.round_trip");
    query["research"].as_array_mut().unwrap().truncate(1);
    query["research"][0]["alias"] = json!("close");
    assert_eq!(
        routes::input::<CompareStrategyResearch>(&query).unwrap(),
        query
    );
    let (mut single, mut expected, _) = research_example();
    for body in [&mut single, &mut expected] {
        body["sources"].as_array_mut().unwrap().truncate(1);
    }
    single["observations_end_ns"] = json!("1796126460000000000");
    expected["observations_end_ns"] = json!(1_796_126_460_000_000_000_i64);
    assert_eq!(routes::input::<Research>(&single).unwrap(), expected);
    let (_, doc) = routes::router();
    let doc = parse_record(doc.to_json().unwrap().as_bytes(), 2 << 20).unwrap();
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    fn refs(v: &Value, names: &BTreeSet<&str>) {
        match v {
            Value::Object(m) => {
                if let Some(reference) = m.get("$ref").and_then(Value::as_str) {
                    assert!(
                        names.contains(reference.strip_prefix("#/components/schemas/").unwrap()),
                        "{reference}"
                    );
                }
                for member in m.values() {
                    refs(member, names)
                }
            }
            Value::Array(a) => {
                for member in a {
                    refs(member, names)
                }
            }
            _ => (),
        }
    }
    refs(&doc, &schemas.keys().map(String::as_str).collect());
    for (schema, key, ty) in [
        ("FactorInspection", "certification_supported", "boolean"),
        ("MarketBar", "close_ns", "string"),
        ("MarketBar", "volume", "string"),
        ("MarketBarsPage", "total", "string"),
    ] {
        assert_eq!(schemas[schema]["properties"][key]["type"], ty);
        assert!(
            schemas[schema]["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field == key)
        );
    }
    assert_eq!(
        schemas["Statistics"]["properties"]["final_equity"]["type"],
        "string"
    );
    let choices = schemas["RecordedSource"]["oneOf"].as_array().unwrap();
    assert_eq!(choices.len(), 2);
    for single in [true, false] {
        let choice = choices
            .iter()
            .find(|item| item["properties"].get("integration_id").is_some() == single)
            .unwrap();
        let required = choice["required"].as_array().unwrap();
        for field in [
            "integration_id",
            "integration_revision_fingerprint",
            "market_data_revision_fingerprint",
            "parts",
        ] {
            let expected = single != (field == "parts");
            assert_eq!(choice["properties"].get(field).is_some(), expected);
            assert_eq!(required.iter().any(|v| v == field), expected);
        }
        if !single {
            assert_eq!(choice["properties"]["parts"]["minItems"], 2);
        }
        assert_eq!(choice["additionalProperties"], false);
    }
    assert_eq!(schemas["Confirmation"]["additionalProperties"], false);
    assert_eq!(
        schemas["Certificate"]["properties"]["expression_sha256"]["type"],
        "string"
    );
    assert!(
        schemas["Certificate"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "expression_sha256")
    );
    for (name, field, ty) in [
        ("Confirmation", "profile", "string"),
        ("Manual", "profile", "string"),
        ("Manual", "initial_cash", "string"),
        ("Statistics", "profile", "string"),
        ("Statistics", "closed_cycles", "string"),
        ("Statistics", "peak_margin", "string"),
        ("Statistics", "maintenance_required", "string"),
        ("Statistics", "benchmark", "object"),
    ] {
        assert_eq!(
            schemas[name]["properties"][field]["type"], ty,
            "{name}.{field}"
        );
        assert!(
            !schemas[name]["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == field)
        );
    }
}

#[tokio::test]
async fn listens_once_and_rejects_invalid_wire_requests() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut host = Endpoint::listen(
        socket,
        grants(&factor_config().to_string()).unwrap(),
        BTreeMap::new(),
    )
    .unwrap();
    let base = format!("http://{}", host.address);
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let url = format!("{base}/v1/backtests");
    let post = || {
        client
            .post(&url)
            .bearer_auth(WRITE)
            .header("content-type", "application/json")
    };
    async fn reject(req: reqwest::RequestBuilder, expected: u16, code: &str) {
        let r = req.send().await.unwrap();
        assert_eq!(r.status().as_u16(), expected);
        assert_eq!(r.headers()["content-type"], "application/json");
        assert_eq!(
            parse_record(&r.bytes().await.unwrap(), 1024).unwrap(),
            json!({"code":code})
        );
    }
    reject(client.post(&url), 401, "UNAUTHENTICATED").await;
    assert!(TcpListener::bind(host.address).await.is_err());
    reject(
        post().header("authorization", format!("Bearer {READ}")),
        401,
        "UNAUTHENTICATED",
    )
    .await;
    reject(
        client.get(&url).bearer_auth(WRITE),
        405,
        "METHOD_NOT_ALLOWED",
    )
    .await;
    reject(
        client.get(format!("{base}/v0/backtests")).bearer_auth(READ),
        404,
        "NOT_FOUND",
    )
    .await;
    reject(client.post(&url).bearer_auth(READ), 403, "DENIED").await;
    reject(
        client.post(&url).bearer_auth(WRITE),
        415,
        "UNSUPPORTED_MEDIA_TYPE",
    )
    .await;
    reject(
        post().header("content-type", "text/plain"),
        415,
        "UNSUPPORTED_MEDIA_TYPE",
    )
    .await;
    reject(
        post().header("content-encoding", "gzip"),
        415,
        "UNSUPPORTED_MEDIA_TYPE",
    )
    .await;
    reject(
        post().body(vec![b' '; MAX_INPUT + 1]),
        413,
        "INPUT_TOO_LARGE",
    )
    .await;
    let body = json!({"command_id":ID,"market":"BINANCE_SPOT","preparation_command_id":PREP,"preparation_fingerprint":"b".repeat(64)});
    let prefix = body.to_string();
    for raw in [
        String::new(),
        "null".into(),
        "[]".into(),
        format!(r#"["BINANCE_SPOT","{PREP}","{ID}","{}"]"#, "b".repeat(64)),
        format!("{{\"subject\":\"other\",{}", &prefix[1..]),
        format!(r#"{{"\u0063ommand_id":"{ID}",{}"#, &prefix[1..]),
        format!(r#"{{"profile":null,{}"#, &prefix[1..]),
        format!("{body}null"),
    ] {
        reject(post().body(raw), 400, "INVALID").await;
    }
    reject(
        post().body(prefix.replace("BINANCE_SPOT", "BINANCE_USDM")),
        422,
        "CAPABILITY_NOT_READY",
    )
    .await;
    let run = format!("{url}/{ID}");
    reject(client.get(&run).bearer_auth(READ).body("x"), 400, "INVALID").await;
    reject(
        client
            .get(format!("{run}?subject=another"))
            .bearer_auth(READ),
        400,
        "INVALID",
    )
    .await;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut slow = tokio::net::TcpStream::connect(host.address).await.unwrap();
    slow.write_all(format!("POST /v1/backtests HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {WRITE}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{",host.address).as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(10), slow.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 408 "));
    assert!(response.ends_with(r#"{"code":"REQUEST_TIMEOUT"}"#));
    assert!(host.calls.is_empty());
    // 真实 TCP 请求穿过路由和部署认证后，检查送到应用边界的精确原身份。
    let (response, ()) = tokio::join!(post().body(prefix).send(), async {
        let call = tokio::time::timeout(Duration::from_secs(5), host.calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.access.subject.id(), "writer");
        assert_eq!(call.op, "admit_backtest");
        assert_eq!(call.body["command_id"], ID);
        assert_eq!(call.body["preparation_command_id"], PREP);
        assert_eq!(call.body.as_object().unwrap().len(), 5);
        assert_eq!(call.body["market"], "BINANCE_SPOT");
        assert_eq!(call.body["profile"], "BTC_SPOT_NEXT_OPEN_BACKTEST_V1");
        let _ = call.reply.send(Err(Fault::UNAVAILABLE));
    });
    assert_eq!(response.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
    let cursor = format!("{}.{}", "a".repeat(64), "b".repeat(64));
    let page = json!({"items":[],"next_cursor":null});
    for (path, op, query) in [
        (
            "market-data",
            "list_market_data",
            json!({"purpose":"RESEARCH","limit":1,"cursor":null}),
        ),
        (
            "factors",
            "list_factors",
            json!({"limit":32,"cursor":cursor}),
        ),
        (
            "blends",
            "list_research_blends",
            json!({"limit":1,"cursor":null}),
        ),
        (
            "strategies",
            "list_strategies",
            json!({"limit":1,"cursor":null}),
        ),
    ] {
        let request = |body: &Value| {
            client
                .post(format!("{base}/v1/catalog/{path}"))
                .bearer_auth(READ)
                .header("content-type", "application/json")
                .body(body.to_string())
        };
        for (key, value) in [
            ("owner", json!("writer")),
            ("limit", json!(0)),
            ("limit", json!(33)),
            ("cursor", json!("a".repeat(64))),
        ] {
            let mut invalid = query.clone();
            invalid[key] = value;
            reject(request(&invalid), 400, "INVALID").await;
        }
        for key in query.as_object().unwrap().keys() {
            let mut missing = query.clone();
            missing.as_object_mut().unwrap().remove(key);
            reject(request(&missing), 400, "INVALID").await;
        }
        assert!(host.calls.is_empty());
        let (response, ()) = tokio::join!(
            request(&query).send(),
            reply_once(&mut host, op, false, &query, &page)
        );
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(
            parse_record(&response.bytes().await.unwrap(), 1024).unwrap(),
            page
        );
    }
    let send = |path: &str, token: &str, body: &Value| {
        client
            .post(format!("{base}/v1/{path}"))
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body(body.to_string())
    };
    let (wire, _, _) = build_example(false);
    for other in [READ, WRITE, OWNER, &proposer_token()] {
        reject(send("factors/builds", other, &wire), 403, "DENIED").await;
    }
    for (key, value) in [
        ("builder_artifact_fingerprint", Value::Null),
        ("factor_revision_fingerprint", json!("F".repeat(64))),
        ("subject", json!("owner")),
    ] {
        let mut bad = wire.clone();
        bad[key] = value;
        reject(send("factors/builds", BUILD, &bad), 400, "INVALID").await;
    }
    let runtime = json!({"purpose":"RESEARCH"});
    let identity = json!({"runtime_generation_fingerprint":"d".repeat(64),
        "release_manifest_fingerprint":null});
    reject(send("catalog/runtime", OWNER, &runtime), 403, "DENIED").await;
    reject(
        send(
            "catalog/runtime",
            READ,
            &json!({"purpose":"RESEARCH","market":"BINANCE_SPOT"}),
        ),
        400,
        "INVALID",
    )
    .await;
    let (response, ()) = tokio::join!(
        send("catalog/runtime", READ, &runtime).send(),
        reply_once(&mut host, "discover_runtime", false, &runtime, &identity)
    );
    let response = response.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        parse_record(&response.bytes().await.unwrap(), 1024).unwrap(),
        identity
    );
    let proposer = proposer_token();
    let [(first, first_page), (last, last_page)] = market_bar_examples();
    let bars = "market-data/bars";
    for token in [OWNER, proposer.as_str()] {
        reject(send(bars, token, &first), 403, "DENIED").await;
    }
    for invalid in invalid_market_bar_queries(&first) {
        reject(send(bars, READ, &invalid), 400, "INVALID").await;
    }
    assert!(host.calls.is_empty());
    for (path, op, body, reply) in factor_examples() {
        let path = format!("factors/{path}");
        let (token, other, actor) = if proposer_operation(op) {
            (proposer.as_str(), OWNER, "assistant")
        } else {
            (OWNER, proposer.as_str(), "owner")
        };
        reject(send(&path, other, &body), 403, "DENIED").await;
        reject(send(&path, WRITE, &body), 403, "DENIED").await;
        let mut forged = body.clone();
        forged["owner"] = json!("owner");
        reject(send(&path, token, &forged), 400, "INVALID").await;
        if matches!(op, "stage_factor_proposal" | "grant_factor_proposals") {
            let mut raw = body.clone();
            raw["credential"] = json!("not-a-secret");
            reject(send(&path, token, &raw), 400, "INVALID").await;
        }
        if op == "grant_factor_proposals" {
            for limit in [0, 101] {
                let mut invalid = body.clone();
                invalid["proposal_limit"] = json!(limit);
                reject(send(&path, token, &invalid), 400, "INVALID").await;
            }
        }
        if matches!(op, "confirm_factor_proposal" | "publish_factor") {
            let mut invalid = body.clone();
            invalid["proposal_fingerprint"] = json!("A".repeat(64));
            reject(send(&path, token, &invalid), 400, "INVALID").await;
        }
        assert!(host.calls.is_empty());
        let (response, ()) = tokio::join!(send(&path, token, &body).send(), async {
            let call = tokio::time::timeout(Duration::from_secs(5), host.calls.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(call.op, op);
            assert_eq!(call.access.subject.id(), actor);
            assert_eq!(call.access.key.is_some(), proposer_operation(op));
            assert_eq!(call.body, body);
            assert!(call.reply.send(payload(reply.clone(), None)).is_ok());
        });
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(
            parse_record(&response.bytes().await.unwrap(), MAX_INPUT).unwrap(),
            reply
        );
    }
    let inspection = inspection_example();
    let research = research_example();
    let strategies = strategy_examples();
    for (path, _, wire, _) in &strategies {
        for invalid in invalid_strategy_queries(wire) {
            reject(send(path, READ, &invalid), 400, "INVALID").await;
        }
    }
    let [(path, op, save, reply), observe, inspect, history] = blend_examples();
    reject(send(path, READ, &save), 403, "DENIED").await;
    for bad in invalid_report_queries(&save) {
        reject(send(path, WRITE, &bad), 400, "INVALID").await;
    }
    let reports = report_examples()
        .into_iter()
        .chain([observe, inspect, history])
        .collect::<Vec<_>>();
    for (path, _, wire, _) in &reports {
        for invalid in invalid_report_queries(wire) {
            reject(send(path, READ, &invalid), 400, "INVALID").await;
        }
    }
    for invalid in invalid_inspections(&inspection.0) {
        reject(send("factors/inspect", READ, &invalid), 400, "INVALID").await;
    }
    for invalid in invalid_research(&research.0) {
        reject(
            send("research/preparations", WRITE, &invalid),
            400,
            "INVALID",
        )
        .await;
    }
    reject(
        send("research/preparations", READ, &research.0),
        403,
        "DENIED",
    )
    .await;
    assert!(host.calls.is_empty());
    for (path, op, token, (wire, record, reply)) in [
        (
            bars,
            "read_market_bars",
            READ,
            (first.clone(), first, first_page),
        ),
        (
            bars,
            "read_market_bars",
            WRITE,
            (last.clone(), last, last_page),
        ),
        (path, op, WRITE, (save.clone(), save, reply)),
        ("factors/inspect", "inspect_factor", READ, inspection),
        (
            "factors/builds",
            "request_factor_build",
            BUILD,
            build_example(false),
        ),
        (
            "factors/builds/lookup",
            "factor_build_status",
            BUILD,
            build_example(true),
        ),
        ("research/preparations", "prepare_research", WRITE, research),
    ]
    .into_iter()
    .chain(
        preflight_examples()
            .into_iter()
            .map(|(path, op, wire, record, reply)| (path, op, READ, (wire, record, reply))),
    )
    .chain(
        author_examples()
            .into_iter()
            .map(|(path, op, wire, record, reply)| (path, op, STRATEGY, (wire, record, reply))),
    )
    .chain(
        strategies
            .into_iter()
            .chain(reports)
            .map(|(path, op, wire, reply)| (path, op, READ, (wire.clone(), wire, reply))),
    ) {
        let (response, ()) = tokio::join!(
            send(path, token, &wire).send(),
            reply_once(&mut host, op, token == WRITE, &record, &reply)
        );
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(
            parse_record(
                &response.bytes().await.unwrap(),
                onlyalpha_json::compact_len(&reply)
            )
            .unwrap(),
            reply
        );
    }
    assert!(host.calls.is_empty());
    host.close().await.unwrap();
}
