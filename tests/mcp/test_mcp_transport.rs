use super::*;
#[path = "../support/mcp.rs"]
mod client;
use client::Agent;

const OBSERVE: &str = "mcp-onlyalpha-read-only-test-bearer";
const OPERATE: &str = "mcp-onlyalpha-operator-test-bearer";
const HTTP: &str = "mcp-onlyalpha-http-only-test-bearer";
const PROPOSER: &str = concat!(
    "oa-proposal-v1.5664c190-de01-4d32-9dbc-8fdf78c81260.",
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
);

async fn endpoint() -> Endpoint {
    let config = json!([
        {"subject":"reader","access":"observe","token_sha256":sha256_hex(OBSERVE.as_bytes()),"mcp":true},
        {"subject":"writer","access":"operate","token_sha256":sha256_hex(OPERATE.as_bytes()),"mcp":true},
        {"subject":"writer","access":"operate","token_sha256":sha256_hex(HTTP.as_bytes())},
        {"subject":"reader","access":"factor_proposer","token_sha256":sha256_hex(PROPOSER.as_bytes()),"mcp":true},
        {"subject":"reader","access":"factor_build","token_sha256":sha256_hex(super::tests::BUILD.as_bytes()),"mcp":true},
        {"subject":"reader","access":"strategy_author","token_sha256":sha256_hex(super::tests::STRATEGY.as_bytes()),"mcp":true},
    ]);
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = Endpoint::listen(
        socket,
        grants(&config.to_string()).unwrap(),
        BTreeMap::new(),
    )
    .unwrap();
    assert!(TcpListener::bind(host.address).await.is_err());
    host
}

const OBSERVE_TOOLS: &[&str] = &[
    "discover_runtime",
    "list_research_blends",
    "list_market_data",
    "read_market_bars",
    "list_factors",
    "list_strategies",
    "inspect_factor",
    "inspect_strategy",
    "preflight_research",
    "preflight_backtest",
    "compare_strategy_research",
    "compare_strategy_blend",
    "validate_factor",
    "research_preparation",
    "observe_novelty",
    "research_receipt",
    "research_run",
    "research_member",
    "research_analysis",
    "research_correlations",
    "research_decay",
    "research_blend",
    "observe_research_blend",
    "inspect_research_blend",
    "research_blend_history",
    "compare_research",
    "research_history",
    "read_preparation",
    "backtest_receipt",
    "backtest_run",
    "statistics",
    "backtest_details",
    "backtest_trades",
    "backtest_curve",
    "backtest_signals",
    "compare_backtests",
    "backtest_history",
    "backtest_analysis",
    "backtest_comparison",
    "backtest_positions",
    "backtest_daily",
    "backtest_research",
];

async fn check_runtime_discovery(host: &mut Endpoint, read: &Agent) {
    use super::tests::reply_once;
    let name = "discover_runtime";
    for (query, code) in [
        (json!({"purpose":"RESEARCH","subject":"writer"}), "INVALID"),
        (
            json!({"purpose":"BACKTEST","market":"BINANCE_SPOT"}),
            "INVALID",
        ),
        (
            json!({"purpose":"BACKTEST","market":"BINANCE_USDM",
            "profile":"BTC_SPOT_MINUTE_BACKTEST_V1"}),
            "CAPABILITY_NOT_READY",
        ),
    ] {
        assert_eq!(read.result(name, &query, true).await, json!({"code":code}));
    }
    assert!(host.calls.is_empty());
    for query in [
        json!({"purpose":"RESEARCH"}),
        json!({"purpose":"BACKTEST","market":"BINANCE_SPOT","profile":"BTC_SPOT_NEXT_OPEN_BACKTEST_V1"}),
        json!({"purpose":"BACKTEST","market":"BINANCE_SPOT","profile":"BTC_SPOT_MINUTE_BACKTEST_V1"}),
        json!({"purpose":"BACKTEST","market":"BINANCE_USDM","profile":"BTC_USDM_MINUTE_BACKTEST_V1"}),
    ] {
        let pin = (query["purpose"] == "BACKTEST").then(|| "e".repeat(64));
        let expected = json!({"runtime_generation_fingerprint":"d".repeat(64),
            "release_manifest_fingerprint":pin});
        let (answer, ()) = tokio::join!(
            read.result(name, &query, false),
            reply_once(host, name, false, &query, &expected)
        );
        assert_eq!(answer, expected);
    }
}

async fn check_build_tools(host: &mut Endpoint, read: &Agent, write: &Agent) {
    use super::tests::{BUILD, build_example, reply_once};
    let requester = Agent::connect(host.address, BUILD).await;
    let tools = requester.0.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 2);
    for (name, lookup) in [
        ("factor_build_status", true),
        ("request_factor_build", false),
    ] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        assert_eq!(
            tool.annotations.as_ref().unwrap().read_only_hint,
            Some(lookup)
        );
        let (wire, record, reply) = build_example(lookup);
        for caller in [read, write] {
            assert_eq!(
                caller.result(name, &wire, true).await,
                json!({"code":"DENIED"})
            );
        }
        let mut bad = wire.clone();
        bad["factor"]["parameters"]["period"]["integer"] = json!("05");
        assert_eq!(
            requester.result(name, &bad, true).await,
            json!({"code":"INVALID"})
        );
        assert!(host.calls.is_empty());
        let (out, ()) = tokio::join!(
            requester.result(name, &wire, false),
            reply_once(host, name, false, &record, &reply)
        );
        assert_eq!(out, reply);
    }
    assert_eq!(
        requester.result("admit_research", &json!({}), true).await,
        json!({"code":"DENIED"})
    );
}

async fn check_proposal_tools(host: &mut Endpoint, read: &Agent, write: &Agent) {
    use super::tests::{factor_examples, reply_once};
    let proposer = Agent::connect(host.address, PROPOSER).await;
    let tools = proposer.0.list_all_tools().await.unwrap();
    let examples = factor_examples();
    let operations = [
        "read_factor_bases",
        "stage_factor_proposal",
        "observe_factor_proposal",
    ];
    assert_eq!(tools.len(), operations.len());
    for name in operations {
        let (_, _, query, reply) = examples.iter().find(|(_, op, _, _)| *op == name).unwrap();
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        assert_eq!(
            tool.annotations.as_ref().unwrap().read_only_hint,
            Some(name != "stage_factor_proposal")
        );
        assert_eq!(tool.input_schema["additionalProperties"], false);
        let required = tool.input_schema["required"].as_array().unwrap();
        assert_eq!(required.len(), query.as_object().unwrap().len());
        assert!(
            required
                .iter()
                .all(|field| query.get(field.as_str().unwrap()).is_some())
        );
        for caller in [read, write] {
            assert_eq!(
                caller.result(name, query, true).await,
                json!({"code":"DENIED"})
            );
        }
        let mut invalid = query.clone();
        invalid["credential"] = json!("不得从正文指定凭据");
        assert_eq!(
            proposer.result(name, &invalid, true).await,
            json!({"code":"INVALID"})
        );
        assert!(host.calls.is_empty());
        // 提案范围不包含通用 operate，即使登记新提案也保持该边界。
        let (answer, ()) = tokio::join!(
            proposer.result(name, query, false),
            reply_once(host, name, false, query, reply)
        );
        assert_eq!(answer, *reply);
    }
    for name in [
        "discover_runtime",
        "list_research_blends",
        "read_market_bars",
        "admit_backtest",
    ] {
        assert_eq!(
            proposer.result(name, &json!({}), true).await,
            json!({"code":"DENIED"})
        );
    }
    for name in [
        "grant_factor_proposals",
        "confirm_factor_proposal",
        "publish_factor",
    ] {
        assert!(
            proposer
                .0
                .call_tool(rmcp::model::CallToolRequestParams::new(name))
                .await
                .is_err()
        );
    }
    assert!(host.calls.is_empty());
    proposer.close().await;
}

#[tokio::test]
async fn negotiates_and_filters_the_actual_catalog() {
    use super::tests::{
        inspection_example, invalid_inspections, invalid_market_bar_queries,
        invalid_report_queries, invalid_research, invalid_strategy_queries, market_bar_examples,
        reply_once, report_examples, research_example, strategy_examples,
    };
    let mut host = endpoint().await;
    let read = Agent::connect(host.address, OBSERVE).await;
    let mut names = OBSERVE_TOOLS.to_vec();
    let catalog = read.0.list_all_tools().await.unwrap();
    let keys = |tools: &[rmcp::model::Tool]| {
        let mut keys: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
        keys.sort();
        keys
    };
    names.sort();
    assert_eq!(keys(&catalog), names);
    let statistics = catalog.iter().find(|t| t.name == "statistics").unwrap();
    let description = statistics.description.as_deref().unwrap();
    assert!(description.contains("现货") && description.contains("线性永续"));
    for (name, term) in [
        ("backtest_signals", "浮动 R"),
        ("backtest_analysis", "成交 R"),
        ("compare_backtests", "浮动 R"),
    ] {
        let tool = catalog.iter().find(|t| t.name == name).unwrap();
        assert!(tool.description.as_deref().unwrap().contains(term));
        assert!(tool.description.as_deref().unwrap().contains("浮盈回吐"));
        assert!(tool.description.as_deref().unwrap().contains("时间退出"));
        if name != "backtest_analysis" {
            assert!(tool.description.as_deref().unwrap().contains("再入场"));
        }
    }
    check_runtime_discovery(&mut host, &read).await;
    assert_eq!(
        read.result("admit_research", &json!({}), true).await["code"],
        "DENIED"
    );
    let cursor = format!("{}.{}", "a".repeat(64), "b".repeat(64));
    let [(_, save_op, save, revision), observe, inspect, history] = super::tests::blend_examples();
    let read_tool = |name: &str, query: &Value| {
        let tool = catalog.iter().find(|t| t.name == name).unwrap();
        assert_eq!(
            tool.annotations.as_ref().unwrap().read_only_hint,
            Some(true)
        );
        let required = tool.input_schema["required"].as_array().unwrap();
        let fields = query.as_object().unwrap();
        assert_eq!(required.len(), fields.len());
        for key in fields.keys() {
            assert!(required.iter().any(|v| v == key.as_str()), "{name}.{key}");
        }
        tool
    };
    for (name, query) in [
        (
            "list_market_data",
            json!({"purpose":"BACKTEST","limit":32,"cursor":null}),
        ),
        ("list_factors", json!({"limit":1,"cursor":null})),
        ("list_strategies", json!({"limit":1,"cursor":cursor})),
        ("list_research_blends", json!({"limit":1,"cursor":null})),
    ] {
        read_tool(name, &query);
        for (key, value) in [
            ("owner", json!("writer")),
            ("limit", json!(33)),
            ("cursor", json!(cursor.to_uppercase())),
            ("purpose", json!("LIVE")),
        ] {
            let mut invalid = query.clone();
            invalid[key] = value;
            assert_eq!(
                read.result(name, &invalid, true).await,
                json!({"code":"INVALID"}),
                "{name}.{key}"
            );
        }
        assert!(host.calls.is_empty());
        let page = if name == "list_research_blends" {
            json!({"items":[revision],"next_cursor":null})
        } else {
            json!({"items":[],"next_cursor":null})
        };
        let (answer, ()) = tokio::join!(
            read.result(name, &query, false),
            reply_once(&mut host, name, false, &query, &page)
        );
        assert_eq!(answer, page);
    }
    let bars = "read_market_bars";
    let [(first, first_page), (last, last_page)] = market_bar_examples();
    let schema = &read_tool(bars, &first).input_schema;
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["limit"]["minimum"], 1);
    assert_eq!(schema["properties"]["limit"]["maximum"], 128);
    for invalid in invalid_market_bar_queries(&first) {
        assert_eq!(
            read.result(bars, &invalid, true).await,
            json!({"code":"INVALID"})
        );
    }
    assert!(host.calls.is_empty());
    let (answer, ()) = tokio::join!(
        read.result(bars, &first, false),
        reply_once(&mut host, bars, false, &first, &first_page)
    );
    assert_eq!(answer, first_page);
    let (wire, record, reply) = inspection_example();
    read_tool("inspect_factor", &wire);
    for invalid in invalid_inspections(&wire) {
        assert_eq!(
            read.result("inspect_factor", &invalid, true).await,
            json!({"code":"INVALID"})
        );
    }
    assert!(host.calls.is_empty());
    let (answer, ()) = tokio::join!(
        read.result("inspect_factor", &wire, false),
        reply_once(&mut host, "inspect_factor", false, &record, &reply)
    );
    assert_eq!(answer, reply);
    assert_eq!(read.result(save_op, &save, true).await["code"], "DENIED");
    for (_, name, query, reply) in strategy_examples()
        .into_iter()
        .chain(report_examples())
        .chain([observe, inspect, history])
    {
        let tool = read_tool(name, &query);
        if matches!(name, "compare_strategy_research" | "backtest_research") {
            let research = &tool.input_schema["properties"]["research"];
            assert_eq!(research["minItems"], 1);
            assert_eq!(research["maxItems"], 8);
            assert_eq!(research["items"]["additionalProperties"], false);
            let required = research["items"]["required"].as_array().unwrap();
            assert_eq!(required.len(), 3);
            for key in ["alias", "run_id", "publication_fingerprint"] {
                assert!(required.iter().any(|field| field == key));
            }
        }
        let properties = &tool.input_schema["properties"];
        if matches!(name, "research_blend" | "compare_strategy_blend") {
            let components = &properties["components"];
            assert_eq!(components["minItems"], 2);
            assert_eq!(components["maxItems"], 8);
            let member = &components["items"];
            assert_eq!(member["additionalProperties"], false);
            let required = member["required"].as_array().unwrap();
            assert_eq!(required.len(), 4);
            for key in ["alias", "run_id", "publication_fingerprint", "weight"] {
                assert!(required.iter().any(|field| field == key));
                assert_eq!(member["properties"][key]["type"], "string");
            }
            assert_eq!(
                member["properties"]["weight"]["pattern"],
                "^-?0[.][0-9]{0,17}[1-9]$"
            );
            if name == "compare_strategy_blend" {
                assert_eq!(
                    properties["configuration_fingerprint"]["pattern"],
                    "^[0-9a-f]{64}$"
                );
            }
        }
        if matches!(name, "backtest_history" | "research_history") {
            assert_eq!(properties["limit"]["minimum"], 1);
            assert_eq!(properties["limit"]["maximum"], 32);
            assert_eq!(
                properties["cursor"]["pattern"],
                "^[0-9a-f]{64}[.][0-9a-f]{64}$"
            );
            if name == "backtest_history" {
                assert!(!properties["market"].to_string().contains("$ref"));
            } else {
                assert!(properties.get("factor_id").is_some());
                assert!(properties.get("factor_revision_fingerprint").is_some());
                assert!(properties.get("instrument_id").is_some());
                assert!(properties.get("market").is_none());
            }
        }
        if matches!(
            name,
            "backtest_trades"
                | "backtest_curve"
                | "backtest_signals"
                | "backtest_analysis"
                | "backtest_comparison"
                | "backtest_positions"
                | "backtest_daily"
                | "backtest_research"
        ) {
            assert_eq!(properties["limit"]["minimum"], 1);
            assert_eq!(properties["limit"]["maximum"], 128);
            assert_eq!(
                properties["cursor"]["pattern"],
                "^[1-9][0-9]*[.][0-9a-f]{64}$"
            );
        }
        if name == "backtest_signals" {
            assert_eq!(
                properties["filter"]["enum"],
                json!([
                    "ALL",
                    "OPEN",
                    "CLOSE",
                    "FILLED",
                    "UNFILLED",
                    "NO_ORDER",
                    "CANCELLED",
                    "EXPIRED",
                    "REJECTED",
                    "PENDING_TIMEOUT",
                    "REVERSE_ENTRY",
                    "TAKE_PROFIT",
                    "STOP_LOSS",
                    "TRAILING_STOP",
                    "BREAKEVEN_STOP",
                    "PROFIT_LOCK",
                    "PROFIT_GIVEBACK",
                    "PROGRESS_TIMEOUT",
                    "PROFIT_STAGNATION",
                    "PARTIAL_TIMEOUT",
                    "REENTRY_BLOCKED",
                    "REENTRY_RELEASED",
                    "DAILY_LOSS_SIZE",
                    "DAILY_DRAWDOWN_SIZE",
                    "DAILY_SIZE_JUMP",
                    "DAILY_SIZE_ACTIVE",
                    "DAILY_SIZE_RESTORED",
                    "DAILY_SIZE_CONFIRMING",
                    "DAILY_LOSS_SIZE_RECOVERED",
                    "DAILY_DRAWDOWN_SIZE_RECOVERED",
                    "DAILY_SIZE_RETRIGGERED",
                    "SIZE_REDUCED",
                    "SIZE_RESTORED",
                    "SIZE_BELOW_MINIMUM",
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
                    "DAILY_LOSS_REDUCE",
                    "DAILY_DRAWDOWN_REDUCE",
                    "SECOND_DAILY_REDUCE",
                    "DAILY_REDUCE_JUMP",
                    "DAILY_REDUCE_BELOW_MINIMUM",
                    "DAILY_LOSS_EXIT",
                    "DAILY_DRAWDOWN_EXIT",
                    "DRAWDOWN_BELOW_MINIMUM",
                    "COOLDOWN",
                    "MAX_HOLDING",
                    "SIGNAL_EXIT",
                    "ENTRY_RISK",
                    "ENTRY_BLOCKED",
                    "ENTRY_RESUMED",
                    "PARTIAL_TAKE_PROFIT",
                    "SECOND_PARTIAL_TAKE_PROFIT",
                    "PARTIAL_EXIT_CANCEL"
                ])
            );
        }
        if matches!(name, "compare_backtests" | "compare_research") {
            for side in ["left", "right"] {
                assert_eq!(properties[side]["additionalProperties"], false);
                let required = properties[side]["required"].as_array().unwrap();
                assert_eq!(required.len(), 2);
                for key in ["run_id", "publication_fingerprint"] {
                    assert!(required.iter().any(|field| field == key));
                }
            }
        }
        if matches!(
            name,
            "backtest_comparison" | "research_correlations" | "research_decay"
        ) {
            let runs = &properties["runs"];
            assert_eq!(runs["minItems"], 2);
            assert_eq!(runs["maxItems"], 8);
            assert_eq!(runs["items"]["additionalProperties"], false);
            let required = runs["items"]["required"].as_array().unwrap();
            assert_eq!(required.len(), 2);
            for key in ["run_id", "publication_fingerprint"] {
                assert!(required.iter().any(|field| field == key));
            }
        }
        let invalid = if matches!(name, "inspect_strategy" | "compare_strategy_research") {
            invalid_strategy_queries(&query)
        } else {
            invalid_report_queries(&query)
        };
        for invalid in invalid {
            assert_eq!(
                read.result(name, &invalid, true).await,
                json!({"code":"INVALID"})
            );
        }
        assert!(host.calls.is_empty());
        let (answer, ()) = tokio::join!(
            read.result(name, &query, false),
            reply_once(&mut host, name, false, &query, &reply)
        );
        assert_eq!(answer, reply);
    }
    for (_, op, input, expected, output) in super::tests::preflight_examples() {
        let (answer, ()) = tokio::join!(
            read.result(op, &input, false),
            reply_once(&mut host, op, false, &expected, &output)
        );
        assert_eq!(answer, output);
    }
    let (wire, record, reply) = research_example();
    assert_eq!(
        read.result("prepare_research", &wire, true).await["code"],
        "DENIED"
    );
    let write = Agent::connect(host.address, OPERATE).await;
    check_proposal_tools(&mut host, &read, &write).await;
    check_build_tools(&mut host, &read, &write).await;
    let author = Agent::connect(host.address, super::tests::STRATEGY).await;
    let tools = author.0.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 14);
    for (_, op, wire, record, reply) in super::tests::author_examples() {
        let tool = tools.iter().find(|t| t.name == op).unwrap();
        if op == "save_strategy_draft" {
            let size = &tool.input_schema["properties"]["plan"]["properties"]["strategy_parameters"]
                ["additionalProperties"]["oneOf"];
            assert_eq!(size[1]["required"], json!(["notional"]));
            assert_eq!(size[2]["required"], json!(["equity_bps"]));
            assert_eq!(size[3]["required"], json!(["risk_bps"]));
            let groups = &size[4]["properties"];
            for key in ["entry", "exit"] {
                assert_eq!(groups[key]["required"].as_array().unwrap().len(), 2);
                let child = &groups[key]["properties"]["items"]["items"]["oneOf"][1];
                let left = &child["properties"]["items"]["items"]["properties"]["left"];
                assert_eq!(left["oneOf"][0]["properties"]["factor"]["type"], "string");
            }
            assert!(
                groups["exit"]["properties"]
                    .get("rearm_after_close")
                    .is_none()
            );
        }
        let readonly = !matches!(op, "save_strategy_draft" | "publish_strategy_revision");
        assert_eq!(
            tool.annotations.as_ref().unwrap().read_only_hint,
            Some(readonly)
        );
        assert_eq!(
            write.result(op, &wire, true).await,
            json!({"code":"DENIED"})
        );
        let (actual, ()) = tokio::join!(
            author.result(op, &wire, false),
            reply_once(&mut host, op, false, &record, &reply)
        );
        assert_eq!(actual, reply);
    }
    let (answer, ()) = tokio::join!(
        write.result(bars, &last, false),
        reply_once(&mut host, bars, true, &last, &last_page)
    );
    assert_eq!(answer, last_page);
    read.close().await;
    names.extend([
        "save_research_blend",
        "prepare_research",
        "issue_novelty",
        "admit_research",
        "prepare_backtest",
        "advance_backtest",
        "admit_backtest",
    ]);
    names.sort();
    let catalog = write.0.list_all_tools().await.unwrap();
    assert_eq!(keys(&catalog), names);
    for tool in &catalog {
        if matches!(
            tool.name.as_ref(),
            "prepare_research" | "issue_novelty" | "observe_novelty" | "admit_research"
        ) {
            let required = tool.input_schema["required"].as_array().unwrap();
            assert_eq!(required.len(), wire.as_object().unwrap().len());
            for name in wire.as_object().unwrap().keys() {
                assert!(
                    required.iter().any(|v| v == name.as_str()),
                    "{}.{name}",
                    tool.name
                );
            }
            let props = &tool.input_schema["properties"];
            assert!(props.get("source_scope").is_none());
            assert!(props.get("source_revision_fingerprint").is_none());
            assert_eq!(props["sources"]["minItems"], 1);
            let item = &props["sources"]["items"];
            assert_eq!(item["additionalProperties"], false);
            assert_eq!(
                item["properties"]["source_revision_fingerprint"]["type"],
                "string"
            );
            assert_eq!(
                item["properties"]["source_scope"]["properties"]["start_ns"]["type"],
                "string"
            );
        }
        if tool.name == "prepare_backtest" {
            let properties = &tool.input_schema["properties"];
            assert_eq!(properties["initial_cash"]["type"], "string");
            let sources = properties["source"]["oneOf"].as_array().unwrap();
            assert!(sources.iter().any(
                |s| s["properties"]["parts"]["items"]["properties"]["end_ns"]["type"] == "string"
            ));
        }
        assert_eq!(tool.input_schema["type"], "object");
        if tool.name == "discover_runtime" {
            assert_eq!(
                tool.annotations.as_ref().unwrap().read_only_hint,
                Some(true)
            );
            let variants = tool.input_schema["oneOf"].as_array().unwrap();
            assert_eq!(variants.len(), 2);
            for purpose in ["RESEARCH", "BACKTEST"] {
                let variant = variants
                    .iter()
                    .find(|v| v["properties"]["purpose"]["enum"] == json!([purpose]))
                    .unwrap();
                assert_eq!(variant["type"], "object");
                assert_eq!(variant["additionalProperties"], false);
                let required = variant["required"].as_array().unwrap();
                assert!(required.iter().any(|f| f == "purpose"));
                if purpose == "BACKTEST" {
                    assert!(required.iter().any(|f| f == "market"));
                    assert!(required.iter().any(|f| f == "profile"));
                } else {
                    assert_eq!(variant["properties"].as_object().unwrap().len(), 1);
                }
            }
        } else {
            assert_eq!(tool.input_schema["additionalProperties"], false);
        }
        assert!(
            !json!(tool.input_schema.as_ref())
                .to_string()
                .contains("$ref")
        );
    }
    let tool = catalog.iter().find(|t| t.name == save_op).unwrap();
    assert_eq!(
        tool.annotations.as_ref().unwrap().read_only_hint,
        Some(false)
    );
    for bad in invalid_report_queries(&save) {
        assert_eq!(
            write.result(save_op, &bad, true).await,
            json!({"code":"INVALID"})
        );
    }
    assert!(host.calls.is_empty());
    let (answer, ()) = tokio::join!(
        write.result(save_op, &save, false),
        reply_once(&mut host, save_op, true, &save, &revision)
    );
    assert_eq!(answer, revision);
    for invalid in invalid_research(&wire) {
        assert_eq!(
            write.result("prepare_research", &invalid, true).await,
            json!({"code":"INVALID"})
        );
    }
    assert!(host.calls.is_empty());
    let (answer, ()) = tokio::join!(
        write.result("prepare_research", &wire, false),
        reply_once(&mut host, "prepare_research", true, &record, &reply)
    );
    assert_eq!(answer, reply);
    for (name, body, code) in [
        (
            "admit_backtest",
            json!({"market":"USD_M"}),
            "CAPABILITY_NOT_READY",
        ),
        ("admit_research", json!({"subject":"other"}), "INVALID"),
        (
            "statistics",
            json!({"run_id":"x","fingerprint":"invalid"}),
            "INVALID",
        ),
    ] {
        assert_eq!(write.result(name, &body, true).await["code"], code);
    }
    assert!(
        write
            .0
            .call_tool(rmcp::model::CallToolRequestParams::new("deploy"))
            .await
            .is_err()
    );
    assert!(host.calls.try_recv().is_err());
    write.close().await;
    host.close().await.unwrap();
}

#[tokio::test]
async fn rejects_invalid_envelopes_before_dispatch() {
    let mut host = endpoint().await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let url = format!("http://{}/mcp", host.address);
    let request = || {
        http.post(&url)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .header("MCP-Protocol-Version", "2025-06-18")
    };
    let raw = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#;
    let post = || request().bearer_auth(OPERATE);
    let base = || {
        http.post(&url)
            .bearer_auth(OPERATE)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
    };
    assert_eq!(
        http.get(&url)
            .bearer_auth(OBSERVE)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    let response = post().body(raw).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("Mcp-Session-Id").is_none());
    assert_eq!(response.headers()["cache-control"], "no-store");
    for (req, status) in [
        (request(), 401),
        (base(), 400),
        (base().header("MCP-Protocol-Version", "2025-11-25"), 400),
        (
            post()
                .header("Mcp-Session-Id", "x")
                .header("Mcp-Session-Id", "x"),
            400,
        ),
        (request().bearer_auth(HTTP), 403),
        (post().bearer_auth(OBSERVE), 401),
        (post().header("Host", "not-local.invalid"), 403),
        (post().header("Host", "127.0.0.1"), 403),
        (post().header("Origin", "https://example.invalid"), 403),
        (post().header("MCP-Protocol-Version", "2025-06-18"), 400),
        (post().header("Mcp-Session-Id", "stale"), 404),
        (post().header("content-type", "application/json"), 415),
    ] {
        assert_eq!(
            req.body(raw).send().await.unwrap().status().as_u16(),
            status
        );
    }
    for body in [
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"research_run","arguments":{"run_id":"1","run\u005fid":"2"}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","method":"tools/call"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"admit_research","arguments":{},"subject":"other"}}"#,
        r#"{"jsonrpc":"2.0","id":1.5,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","subject":"writer","params":{"name":"research_run","arguments":{"run_id":"874f935a-008c-46a5-a5e7-de45fbd2b8c4"}}}"#,
        "[]",
        "null",
        "{}{}",
    ] {
        assert_eq!(
            post().body(body).send().await.unwrap().status().as_u16(),
            400
        );
    }
    assert_eq!(
        post()
            .body(vec![b' '; MAX_INPUT + 1])
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        413
    );
    assert!(host.calls.try_recv().is_err());
    let client = Agent::connect(host.address, OBSERVE).await;
    assert_eq!(
        client.0.list_all_tools().await.unwrap().len(),
        OBSERVE_TOOLS.len()
    );
    client.close().await;
    host.close().await.unwrap();
}

#[tokio::test]
async fn lost_reply_keeps_original_command_without_resubmission() {
    let mut host = endpoint().await;
    let client = Agent::connect(host.address, OPERATE).await;
    let command = "874f935a-008c-46a5-a5e7-de45fbd2b8c4";
    let input = json!({"market":"BINANCE_SPOT","command_id":command,
        "preparation_command_id":"c1848405-eb76-4773-af5f-1dfed2a6047d","preparation_fingerprint":"a".repeat(64)});
    let lost = async {
        let call = tokio::time::timeout(Duration::from_secs(5), host.calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.op, "admit_backtest");
        assert_eq!(call.body["command_id"], command);
        drop(call);
    };
    let (answer, ()) = tokio::join!(client.result("admit_backtest", &input, true), lost);
    assert_eq!(
        answer,
        json!({"code":"OUTCOME_UNKNOWN","command_id":command})
    );
    assert!(host.calls.try_recv().is_err());
    client.close().await;
    host.close().await.unwrap();
}

#[tokio::test]
async fn disconnect_during_rpc_abandons_only_the_reply() {
    use tokio::{io::AsyncWriteExt, net::TcpStream, time::timeout};
    let mut host = endpoint().await;
    let address = host.address;
    let command = "0d4aedc9-1181-48fc-b81c-c38f1b0effa0";
    let frame=json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{
        "name":"admit_backtest","arguments":{"market":"BINANCE_SPOT","command_id":command,
        "preparation_command_id":"c1848405-eb76-4773-af5f-1dfed2a6047d","preparation_fingerprint":"b".repeat(64)}}}).to_string();
    let mut wire = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {OPERATE}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nMCP-Protocol-Version: 2025-06-18\r\nAccept: application/json, text/event-stream\r\n\r\n{frame}",
        frame.len()
    );
    wire.write_all(request.as_bytes()).await.unwrap();
    // 以收到应用调用为屏障，在宿主给出任何响应之前取消 RPC 并关闭客户端。
    let wait = Duration::from_secs(5);
    let mut call = timeout(wait, host.calls.recv()).await.unwrap().unwrap();
    let notification =
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":9}}"#;
    let result = reqwest::Client::builder()
        .no_proxy()
        .timeout(wait)
        .build()
        .unwrap()
        .post(format!("http://{address}/mcp"))
        .bearer_auth(OPERATE)
        .header("Content-Type", "application/json")
        .header("MCP-Protocol-Version", "2025-06-18")
        .header("Accept", "application/json, text/event-stream")
        .body(notification)
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), 202);
    drop(wire);
    timeout(wait, call.reply.closed()).await.unwrap();
    assert_eq!(call.op, "admit_backtest");
    assert_eq!(call.body["command_id"], command);
    assert!(host.calls.try_recv().is_err());
    drop(call);
    host.close().await.unwrap();
}

#[tokio::test]
async fn bounded_response_accounts_for_escaped_text() {
    let mut host = endpoint().await;
    let client = Agent::connect(host.address, OBSERVE).await;
    let arguments = json!({"run_id":"874f935a-008c-46a5-a5e7-de45fbd2b8c4","fingerprint":"b".repeat(64),"key":"research_report"});
    let reply = async {
        let call = tokio::time::timeout(Duration::from_secs(5), host.calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.op, "read_member");
        let bytes = encode_record(&json!({"content":"\"".repeat(4<<20)}), 16 << 20).unwrap();
        assert!(bytes.len() < 16 << 20);
        assert!(call.reply.send(Ok(Payload(bytes, None))).is_ok());
    };
    let (answer, ()) = tokio::join!(client.result("research_member", &arguments, true), reply);
    assert_eq!(answer, json!({"code":"BUDGET_EXCEEDED"}));
    client.close().await;
    host.close().await.unwrap();
}

#[tokio::test]
async fn default_http_port_accepts_only_the_bound_authority() {
    let config = json!([{"subject":"reader","access":"observe","token_sha256":sha256_hex(OBSERVE.as_bytes()),"mcp":true}]);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    for (address, bare, other) in [
        ("127.0.0.1:80", "127.0.0.1", "127.0.0.2"),
        ("[::1]:80", "[::1]", "[::2]"),
    ] {
        // 真实回环连接使用系统分配的端口。给生产路由传入目标 authority，避免占用系统的 80 端口。
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", socket.local_addr().unwrap());
        let (calls, mut received) = mpsc::channel(1);
        let transport = Transport {
            grants: Arc::new(grants(&config.to_string()).unwrap()),
            input: Arc::new(Semaphore::new(8)),
            calls,
        };
        let (router, spec) = routes::router();
        let router = mcp::mount(router, transport.clone(), address.parse().unwrap(), &spec)
            .unwrap()
            .layer(axum::middleware::from_fn_with_state(
                transport.clone(),
                routes::authenticate,
            ))
            .with_state(transport);
        let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        let wrong = format!("{bare}:8080");
        for (host, status) in [
            (address, 200),
            (other, 403),
            (wrong.as_str(), 403),
            (bare, 200),
        ] {
            let reply = client
                .post(&url)
                .bearer_auth(OBSERVE)
                .header("Host", host)
                .header("Accept", "application/json, text/event-stream")
                .header("Content-Type", "application/json")
                .header("MCP-Protocol-Version", "2025-06-18")
                .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#)
                .send()
                .await
                .unwrap();
            assert_eq!(reply.status().as_u16(), status, "{address} Host={host}");
            if status == 200 {
                let v = parse_record(&reply.bytes().await.unwrap(), MAX_INPUT).unwrap();
                assert_eq!(
                    v["result"]["tools"].as_array().unwrap().len(),
                    OBSERVE_TOOLS.len()
                );
            }
        }
        assert!(received.try_recv().is_err());
        server.abort();
        let _ = server.await;
    }
}
