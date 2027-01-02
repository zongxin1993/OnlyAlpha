// 用产品客户端核对协议边界，不在这里模拟正式受理与发布。
use onlyalpha_json::{Value, compact_bytes, json, parse_record};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

const ID: &str = "34686ecf-57df-4735-9c63-78c061831fc5";
const PREP: &str = "b39246b7-c6cd-4d66-a987-ae8484a6c8a4";
const RUN: &str = "da7855d6-40e4-4562-9d23-bf169c621801";
const TOKEN: &str = "a-valid-local-only-test-token-for-protocol";

fn binary() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"));
    c.env_clear();
    c
}

fn export() -> Vec<u8> {
    let out = binary().arg("openapi").output().unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    assert!(out.stderr.is_empty());
    out.stdout
}

#[test]
fn exported_contract_is_canonical_and_contains_only_public_operations() {
    let bytes = export();
    assert_eq!(export(), bytes);
    assert_eq!(
        bytes.as_slice(),
        include_bytes!("../../contracts/http/openapi.json")
    );
    assert_eq!(
        binary()
            .args(["openapi", "unused"])
            .status()
            .unwrap()
            .code(),
        Some(2)
    );
    let doc = parse_record(&bytes, 2 << 20).unwrap();
    assert_eq!(bytes, format!("{doc:#}\n").as_bytes());
    assert!(doc["openapi"].as_str().unwrap().starts_with("3.1."));
    assert_eq!(
        doc["components"]["securitySchemes"]["bearer"]["scheme"],
        "bearer"
    );
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        doc["info"],
        onlyalpha_json::json!({"title":"OnlyAlpha","version":"1.0.0"})
    );
    assert!(
        schemas["Run"]["required"]
            .as_array()
            .unwrap()
            .contains(&Value::from("attempt_id"))
    );
    for key in ["Parameter","ConditionOperand", "Observation"] {
        for choice in schemas[key]["oneOf"].as_array().unwrap() {
            assert_eq!(choice["additionalProperties"], false);
        }
    }
    let paths = doc["paths"].as_object().unwrap();
    assert_eq!(paths.len(), 79);
    for (path, item) in paths {
        // 正式入口统一核对下方的权限、请求体和错误响应。
        assert!(path.starts_with("/v1/"));
        assert!(!path.contains("operator") && !path.contains("deploy"));
        for (method, operation) in item.as_object().unwrap() {
            assert!(matches!(method.as_str(), "get" | "post"));
            assert!(operation["security"][0]["bearer"].is_array());
            for status in [
                "200", "400", "401", "403", "408", "409", "413", "415", "422", "503",
            ] {
                assert!(
                    operation["responses"][status]["content"]["application/json"]["schema"]
                        .is_object(),
                    "{path} {status}"
                );
            }
            assert_eq!(operation["requestBody"].is_object(), method == "post");
        }
    }
    for path in [
        "/v1/factors/validate",
        "/v1/research",
        "/v1/research/preparations/{preparation_command_id}",
        "/v1/backtests",
        "/v1/backtests/submissions/{command_id}",
        "/v1/backtests/{run_id}",
        "/v1/backtests/{run_id}/publications/{fingerprint}/statistics",
    ] {
        assert!(paths.contains_key(path), "{path}");
    }
    for (path, operation, input, output) in [
        ("/v1/strategies/templates","list_strategy_templates","StrategyTemplatesQuery","StrategyTemplates"),
        ("/v1/strategies/from-template","strategy_from_template","StrategyFromTemplate","StrategyPlan"),
        ("/v1/strategies/describe", "describe_strategy", "StrategyTarget", "StrategyRequirements"),
        ("/v1/strategies/preview", "preview_strategy", "StrategyPlan", "StrategyPreview"),
        ("/v1/strategies/drafts", "save_strategy_draft", "SaveStrategyDraft", "StrategySaved"),
        ("/v1/strategies/from-research", "strategy_from_research", "StrategyFromResearch", "StrategyPlan"),
        ("/v1/strategies/publications/history", "strategy_revision_history", "StrategyHistoryQuery", "StrategyHistory"),
        ("/v1/strategies/drafts/list", "list_strategy_drafts", "DirectoryQuery", "StrategyDraftDirectory"),
        ("/v1/strategies/drafts/current", "current_strategy_draft", "CurrentStrategyDraft", "StrategyEdit"),
        ("/v1/strategies/publications/copy", "copy_strategy_revision", "InspectStrategy", "StrategyPlan"),
        ("/v1/strategies/publications/compare", "compare_strategy_revisions", "StrategyRevisionPair", "StrategyRevisionDiff"),
        ("/v1/strategies/drafts/lookup", "observe_strategy_draft", "StrategyDraftLookup", "StrategyDraftStatus"),
        ("/v1/strategies/publications", "publish_strategy_revision", "PublishStrategy", "StrategyPublished"),
        ("/v1/strategies/publications/lookup", "observe_strategy_revision", "PublishStrategy", "StrategyPublished"),
        ("/v1/factors/builds", "request_factor_build", "FactorBuildRequest", "FactorBuildStatus"),
        ("/v1/factors/builds/lookup", "factor_build_status", "FactorBuildLookup", "FactorBuildStatus"),
        (
            "/v1/market-data/bars",
            "read_market_bars",
            "MarketBarsQuery",
            "MarketBarsPage",
        ),
        (
            "/v1/factors/grants",
            "grant_factor_proposals",
            "FactorGrantRequest",
            "FactorGrantReceipt",
        ),
        (
            "/v1/factors/grants/revoke",
            "revoke_factor_grant",
            "FactorRevocation",
            "FactorRevocationReceipt",
        ),
        (
            "/v1/factors/grants/lookup",
            "observe_factor_grant",
            "FactorGrantLookup",
            "FactorGrantState",
        ),
        (
            "/v1/factors/proposals",
            "stage_factor_proposal",
            "StageProposal",
            "ProposalReceipt",
        ),
        (
            "/v1/factors/proposals/lookup",
            "observe_factor_proposal",
            "FactorCommand",
            "ProposalReceipt",
        ),
        (
            "/v1/factors/proposals/bases",
            "read_factor_bases",
            "EditSession",
            "FactorEditBases",
        ),
        (
            "/v1/factors/proposals/review",
            "review_factor_proposal",
            "FactorCommand",
            "FactorProposalReview",
        ),
        (
            "/v1/factors/confirmations",
            "confirm_factor_proposal",
            "ConfirmProposal",
            "FactorConfirmation",
        ),
        (
            "/v1/factors/confirmations/lookup",
            "observe_factor_confirmation",
            "FactorCommand",
            "FactorConfirmation",
        ),
        (
            "/v1/factors/publications",
            "publish_factor",
            "PublishFactor",
            "FactorPublication",
        ),
        (
            "/v1/factors/publications/lookup",
            "observe_factor_publication",
            "FactorPublicationLookup",
            "FactorPublication",
        ),
        (
            "/v1/catalog/runtime",
            "discover_runtime",
            "RuntimeQuery",
            "RuntimeIdentity",
        ),
        (
            "/v1/catalog/blends",
            "list_research_blends",
            "DirectoryQuery",
            "ResearchBlendHistory",
        ),
        (
            "/v1/catalog/market-data",
            "list_market_data",
            "MarketDirectoryQuery",
            "MarketDirectory",
        ),
        (
            "/v1/catalog/factors",
            "list_factors",
            "DirectoryQuery",
            "FactorDirectory",
        ),
        (
            "/v1/catalog/strategies",
            "list_strategies",
            "DirectoryQuery",
            "StrategyDirectory",
        ),
        (
            "/v1/factors/inspect",
            "inspect_factor",
            "InspectFactor",
            "FactorInspection",
        ),
        (
            "/v1/strategies/inspect",
            "inspect_strategy",
            "InspectStrategy",
            "StrategyInspection",
        ),
        (
            "/v1/strategies/compare-research",
            "compare_strategy_research",
            "CompareStrategyResearch",
            "StrategyResearchComparison",
        ),
        (
            "/v1/strategies/compare-blend",
            "compare_strategy_blend",
            "CompareStrategyBlend",
            "StrategyBlendComparison",
        ),
        (
            "/v1/research/preflight","preflight_research","Research","ResearchPreflight",
        ),
        (
            "/v1/backtests/preflight","preflight_backtest","Manual","BacktestPreflight",
        ),
        (
            "/v1/research/preparations",
            "prepare_research",
            "Research",
            "ResearchPrepared",
        ),
        (
            "/v1/research/novelty",
            "issue_novelty",
            "Research",
            "Novelty",
        ),
        (
            "/v1/research/novelty/lookup",
            "observe_novelty",
            "Research",
            "Novelty",
        ),
        ("/v1/research", "admit_research", "Research", "Receipt"),
        (
            "/v1/research/analysis",
            "research_analysis",
            "StudyPublication",
            "ResearchAnalysis",
        ),
        (
            "/v1/research/correlations",
            "research_correlations",
            "ResearchCorrelationsQuery",
            "ResearchCorrelations",
        ),
        (
            "/v1/research/decay",
            "research_decay",
            "ResearchDecayQuery",
            "ResearchDecay",
        ),
        (
            "/v1/research/blend",
            "research_blend",
            "ResearchBlendQuery",
            "ResearchBlend",
        ),
        (
            "/v1/research/blends/save",
            "save_research_blend",
            "SaveResearchBlend",
            "ResearchBlendRevision",
        ),
        (
            "/v1/research/blends/observe",
            "observe_research_blend",
            "ObserveResearchBlend",
            "ResearchBlendRevision",
        ),
        (
            "/v1/research/blends/inspect",
            "inspect_research_blend",
            "InspectResearchBlend",
            "ResearchBlendRevision",
        ),
        (
            "/v1/research/blends/history",
            "research_blend_history",
            "ResearchBlendHistoryQuery",
            "ResearchBlendHistory",
        ),
        (
            "/v1/research/compare",
            "compare_research",
            "CompareResearch",
            "ResearchComparison",
        ),
        (
            "/v1/research/history",
            "research_history",
            "ResearchHistoryQuery",
            "ResearchHistory",
        ),
        (
            "/v1/backtests/details",
            "backtest_details",
            "BacktestPublication",
            "BacktestDetails",
        ),
        (
            "/v1/backtests/trades",
            "backtest_trades",
            "BacktestTradesQuery",
            "BacktestTrades",
        ),
        (
            "/v1/backtests/signals",
            "backtest_signals",
            "BacktestSignalsQuery",
            "BacktestSignals",
        ),
        (
            "/v1/backtests/curve",
            "backtest_curve",
            "BacktestCurveQuery",
            "BacktestCurve",
        ),
        (
            "/v1/backtests/compare",
            "compare_backtests",
            "CompareBacktests",
            "BacktestComparison",
        ),
        (
            "/v1/backtests/history",
            "backtest_history",
            "BacktestHistoryQuery",
            "BacktestHistory",
        ),
        (
            "/v1/backtests/analysis",
            "backtest_analysis",
            "BacktestAnalysisQuery",
            "BacktestAnalysis",
        ),
        (
            "/v1/backtests/comparison",
            "backtest_comparison",
            "BacktestComparisonQuery",
            "BacktestComparisonPage",
        ),
        (
            "/v1/backtests/positions",
            "backtest_positions",
            "BacktestPositionsQuery",
            "BacktestPositions",
        ),
        (
            "/v1/backtests/daily",
            "backtest_daily",
            "BacktestDailyQuery",
            "BacktestDaily",
        ),
        (
            "/v1/backtests/research",
            "backtest_research",
            "BacktestResearchQuery",
            "BacktestResearch",
        ),
    ] {
        let post = &paths[path]["post"];
        assert_eq!(post["operationId"], operation);
        assert_eq!(post["requestBody"]["required"], true);
        assert_eq!(
            post["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{input}")
        );
        assert_eq!(
            post["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{output}")
        );
    }
    let fields = |name: &str, expected: &[&str]| {
        let schema = &schemas[name];
        let required = schema["required"].as_array().unwrap();
        assert_eq!(schema["additionalProperties"], false, "{name}");
        assert_eq!(
            schema["properties"].as_object().unwrap().len(),
            expected.len() + match name {
                "StrategyInspection" | "BacktestSignalsQuery" => 1,
                "ConditionGroup" => 3,
                "ExitConditionGroup" => 2,
                _ => 0,
            },
            "{name}"
        );
        assert_eq!(required.len(), expected.len(), "{name}");
        for &field in expected {
            assert!(schema["properties"][field].is_object(), "{name}.{field}");
            assert!(required.iter().any(|v| v == field), "{name}.{field}");
        }
    };
    fields("DirectoryQuery", &["limit", "cursor"]);
    fields("MarketDirectoryQuery", &["limit", "cursor", "purpose"]);
    fields(
        "MarketBarsQuery",
        &["purpose", "revision_fingerprint", "limit", "cursor"],
    );
    fields(
        "MarketBarsPage",
        &[
            "purpose",
            "revision_fingerprint",
            "instrument_id",
            "offset",
            "total",
            "next_cursor",
            "items",
        ],
    );
    fields(
        "MarketBar",
        &[
            "fact_id", "open_ns", "close_ns", "open", "high", "low", "close", "volume",
        ],
    );
    assert_eq!(
        schemas["MarketDirectoryQuery"]["properties"]["purpose"]["$ref"],
        "#/components/schemas/MarketPurpose"
    );
    let choices = schemas["MarketPurpose"]["enum"].as_array().unwrap();
    assert_eq!(choices.len(), 2);
    for purpose in ["RESEARCH", "BACKTEST"] {
        assert!(choices.iter().any(|v| v == purpose));
    }
    for name in ["MarketDirectory", "FactorDirectory", "StrategyDirectory"] {
        fields(name, &["items", "next_cursor"]);
    }
    fields(
        "InspectFactor",
        &["factor_id", "factor_revision_fingerprint", "parameters"],
    );
    fields(
        "FactorInspection",
        &[
            "factor",
            "parent_revision_fingerprint",
            "parameter_declarations_json",
            "effective_parameters_json",
            "parameters_fingerprint",
            "graph_fingerprint",
            "warmup_rows",
            "certification_supported",
        ],
    );
    assert_eq!(
        schemas["FactorInspection"]["properties"]["factor"]["$ref"],
        "#/components/schemas/FactorDirectoryItem"
    );
    fields(
        "InspectStrategy",
        &["strategy_id", "strategy_revision_fingerprint"],
    );
    fields(
        "StrategyInspection",
        &[
            "strategy_id",
            "strategy_revision_fingerprint",
            "parent_revision_fingerprint",
            "entry_point",
            "definition_fingerprint",
            "factors",
        ],
    );
    fields(
        "StrategyFactorBinding",
        &[
            "alias",
            "factor_id",
            "factor_revision_fingerprint",
            "effective_parameters_json",
            "parameters_fingerprint",
            "graph_fingerprint",
            "expression_sha256",
            "warmup_rows",
        ],
    );
    fields(
        "CompareStrategyResearch",
        &["strategy_id", "strategy_revision_fingerprint", "research"],
    );
    fields(
        "ResearchPublication",
        &["alias", "run_id", "publication_fingerprint"],
    );
    fields("StudyPublication", &["run_id", "publication_fingerprint"]);
    fields("ResearchCorrelationsQuery", &["runs"]);
    fields("ResearchDecayQuery", &["runs"]);
    assert_eq!(
        schemas["StrategyInspection"]["properties"]["blend"]["$ref"],
        "#/components/schemas/StrategyBlendBinding"
    );
    fields(
        "StrategyBlendBinding",
        &[
            "blend_id",
            "blend_revision_fingerprint",
            "configuration_fingerprint",
            "weights",
        ],
    );
    fields(
        "SaveResearchBlend",
        &[
            "command_id",
            "blend_id",
            "expected_revision_fingerprint",
            "components",
            "configuration_fingerprint",
        ],
    );
    fields("ObserveResearchBlend", &["command_id"]);
    fields(
        "InspectResearchBlend",
        &["blend_id", "revision_fingerprint"],
    );
    fields(
        "ResearchBlendHistoryQuery",
        &["blend_id", "limit", "cursor"],
    );
    fields("ResearchBlendHistory", &["items", "next_cursor"]);
    fields(
        "ResearchBlendRevision",
        &[
            "command_id",
            "blend_id",
            "revision_fingerprint",
            "parent_revision_fingerprint",
            "configuration_fingerprint",
            "components",
            "market",
            "instrument_id",
        ],
    );
    fields("SavedBlendComponent", &["alias", "weight", "publication"]);
    fields("ResearchBlendQuery", &["components"]);
    fields(
        "CompareStrategyBlend",
        &[
            "strategy_id",
            "strategy_revision_fingerprint",
            "configuration_fingerprint",
            "components",
        ],
    );
    fields(
        "BlendComponent",
        &["alias", "weight", "run_id", "publication_fingerprint"],
    );
    let component = &schemas["BlendComponent"]["properties"];
    assert_eq!(
        component["alias"]["pattern"],
        "^[a-zA-Z_][a-zA-Z0-9_]{0,31}$"
    );
    assert_eq!(component["weight"]["type"], "string");
    assert_eq!(component["weight"]["pattern"], "^-?0[.][0-9]{0,17}[1-9]$");
    fields(
        "ResearchBlend",
        &[
            "method",
            "configuration_fingerprint",
            "combination",
            "components",
        ],
    );
    fields("BlendSeries", &["boundaries", "samples"]);
    fields(
        "BlendComponentAnalysis",
        &["alias", "weight", "publication", "analysis"],
    );
    fields(
        "StrategyBlendComparison",
        &[
            "configuration_fingerprint",
            "strategy_id",
            "strategy_revision_fingerprint",
            "entry_point",
            "all_matched",
            "differences",
            "comparisons",
            "handoff",
        ],
    );
    fields(
        "BlendHandoff",
        &["strategy_id", "strategy_revision_fingerprint", "research"],
    );
    fields("CompareResearch", &["left", "right"]);
    fields(
        "StudyInfo",
        &[
            "run_id",
            "publication_fingerprint",
            "factor_id",
            "factor_revision_fingerprint",
            "parameters_fingerprint",
            "graph_fingerprint",
            "instrument_id",
            "start_ns",
            "end_ns",
            "warmup_rows",
            "horizon_bars",
        ],
    );
    fields(
        "ResearchAnalysis",
        &["method", "publication", "boundaries", "samples"],
    );
    let mut sample_fields = vec![
        "role",
        "start_ns",
        "end_ns",
        "signal_count",
        "missing_signals",
        "boundary_exclusions",
        "missing_targets",
        "adjacent_pairs",
        "transitions",
        "autocorrelation",
        "transition_rate",
        "spread",
        "buckets",
    ];
    fields("SignalSample", &sample_fields);
    sample_fields.extend(["complete_pairs", "mean_return", "pearson", "spearman"]);
    fields("BlendSample", &sample_fields);
    fields(
        "SignalBucket",
        &["level", "signal_count", "complete_pairs", "mean_return"],
    );
    fields("PointView", &["status", "decimal_value"]);
    fields("ResearchCorrelations", &["method", "publications", "pairs"]);
    fields(
        "StudyCorrelationPair",
        &[
            "left_run_id",
            "right_run_id",
            "input_differences",
            "samples",
        ],
    );
    fields(
        "StudyCorrelationSample",
        &[
            "role",
            "start_ns",
            "end_ns",
            "common_rows",
            "complete_pairs",
            "pearson",
            "spearman",
        ],
    );
    fields("ResearchDecay", &["method", "baseline_run_id", "horizons"]);
    fields(
        "ResearchComparison",
        &[
            "method",
            "left",
            "right",
            "left_effective_parameters_json",
            "right_effective_parameters_json",
            "changed_parameters",
            "definition_differences",
            "input_differences",
            "comparable",
        ],
    );
    fields(
        "StudyOutcome",
        &[
            "publication",
            "confidence_bps",
            "expected_block_length",
            "replicates",
            "boundaries",
            "samples",
        ],
    );
    fields(
        "OutcomeSample",
        &[
            "role",
            "start_ns",
            "end_ns",
            "complete_pairs",
            "boundary_exclusions",
            "mean_return",
            "spread",
            "buckets",
            "pearson",
            "spearman",
            "change",
        ],
    );
    fields(
        "OutcomeChange",
        &["pearson", "spearman", "mean_return", "spread"],
    );
    fields("StudyEstimate", &["point", "interval"]);
    fields(
        "StudyInterval",
        &["status", "lower", "upper", "undefined_replicates"],
    );
    for (name, field, target) in [
        ("CompareResearch", "left", "StudyPublication"),
        ("CompareResearch", "right", "StudyPublication"),
        ("ResearchComparison", "left", "StudyOutcome"),
        ("ResearchComparison", "right", "StudyOutcome"),
        ("StudyOutcome", "publication", "StudyInfo"),
        ("OutcomeSample", "pearson", "StudyEstimate"),
        ("OutcomeSample", "spearman", "StudyEstimate"),
        ("StudyEstimate", "point", "PointView"),
        ("StudyEstimate", "interval", "StudyInterval"),
    ] {
        assert_eq!(
            schemas[name]["properties"][field]["$ref"],
            format!("#/components/schemas/{target}")
        );
    }
    for name in ["ResearchAnalysis", "StudyOutcome", "BlendSeries"] {
        let boundaries = &schemas[name]["properties"]["boundaries"];
        assert_eq!(boundaries["items"]["type"], "string");
        assert_eq!(boundaries["maxItems"], 4);
    }
    for (name, field, min, max) in [
        ("ResearchAnalysis", "samples", 2, 2),
        ("SignalSample", "buckets", 5, 5),
        ("BlendSeries", "samples", 2, 2),
        ("BlendSample", "buckets", 5, 5),
        ("ResearchCorrelations", "pairs", 1, 28),
        ("StudyOutcome", "samples", 2, 2),
        ("OutcomeSample", "buckets", 5, 5),
    ] {
        let items = &schemas[name]["properties"][field];
        assert_eq!(items["minItems"], min);
        assert_eq!(items["maxItems"], max);
    }
    fields(
        "StrategyResearchComparison",
        &[
            "strategy_id",
            "strategy_revision_fingerprint",
            "all_matched",
            "comparisons",
        ],
    );
    fields(
        "StrategyFactorComparison",
        &[
            "alias",
            "run_id",
            "publication_fingerprint",
            "same_factor",
            "same_parameters",
            "same_graph",
        ],
    );
    for (name, key, item) in [
        ("StrategyInspection", "factors", "StrategyFactorBinding"),
        ("CompareStrategyResearch", "research", "ResearchPublication"),
        (
            "StrategyResearchComparison",
            "comparisons",
            "StrategyFactorComparison",
        ),
    ] {
        let array = &schemas[name]["properties"][key];
        assert_eq!(array["type"], "array");
        assert_eq!(
            array["items"]["$ref"],
            format!("#/components/schemas/{item}")
        );
    }
    let research = &schemas["CompareStrategyResearch"]["properties"]["research"];
    assert_eq!(research["minItems"], 1);
    assert_eq!(research["maxItems"], 8);
    fields(
        "Research",
        &[
            "command_id",
            "preparation_command_id",
            "factor_confirmation_command_id",
            "factor_publication_command_id",
            "parameters",
            "sources",
            "observations_start_ns",
            "observations_end_ns",
            "forecast_bars",
            "sampling",
            "runtime_generation_fingerprint",
        ],
    );
    fields(
        "ResearchSource",
        &["source_revision_fingerprint", "source_scope"],
    );
    let sources = &schemas["Research"]["properties"]["sources"];
    assert_eq!(sources["type"], "array");
    assert_eq!(sources["minItems"], 1);
    assert_eq!(
        sources["items"]["$ref"],
        "#/components/schemas/ResearchSource"
    );
    assert_eq!(
        schemas["ResearchSource"]["properties"]["source_scope"]["$ref"],
        "#/components/schemas/SourceScope"
    );
    for name in ["InspectFactor", "Research"] {
        assert_eq!(
            schemas[name]["properties"]["parameters"],
            schemas["Factor"]["properties"]["parameters"]
        );
    }
    fields(
        "BacktestPublication",
        &["run_id", "publication_fingerprint"],
    );
    fields("CompareBacktests", &["left", "right"]);
    fields(
        "BacktestDetails",
        &[
            "statistics",
            "profile",
            "runtime_generation_fingerprint",
            "strategy",
            "strategy_parameters",
        ],
    );
    let detail = &schemas["BacktestDetails"]["properties"];
    assert_eq!(
        detail["statistics"]["$ref"],
        "#/components/schemas/Statistics"
    );
    assert_eq!(
        detail["strategy"]["$ref"],
        "#/components/schemas/StrategyInspection"
    );
    let mut expected = schemas["Factor"]["properties"]["parameters"].clone();
    assert_eq!(expected["additionalProperties"]["$ref"], "#/components/schemas/Parameter");
    expected["additionalProperties"]["$ref"] = json!("#/components/schemas/TradeParameter");
    assert_eq!(detail["strategy_parameters"], expected);
    let choices = schemas["TradeParameter"]["oneOf"].as_array().unwrap();
    assert_eq!(choices.len(), 5);
    assert_eq!(choices[0]["$ref"], "#/components/schemas/Parameter");
    for (index, key) in [(1,"notional"),(2,"equity_bps"),(3,"risk_bps")] {
        assert_eq!(choices[index]["required"],json!([key]));
        assert_eq!(choices[index]["additionalProperties"],false);
    }
    assert_eq!(choices[4]["additionalProperties"], false);
    assert_eq!(choices[4]["required"], json!(["entry", "exit"]));
    for (group, name) in [("entry","ConditionGroup"),("exit","ExitConditionGroup")] {
        assert_eq!(choices[4]["properties"][group]["$ref"], format!("#/components/schemas/{name}"));
        fields(name, &["mode","items"]);
    }
    for side in ["left", "right"] {
        assert_eq!(
            schemas["CompareBacktests"]["properties"][side]["$ref"],
            "#/components/schemas/BacktestPublication"
        );
        assert_eq!(
            schemas["BacktestComparison"]["properties"][side]["$ref"],
            "#/components/schemas/BacktestDetails"
        );
    }
    for (query, page, row) in [
        ("BacktestTradesQuery", "BacktestTrades", "BacktestTrade"),
        ("BacktestCurveQuery", "BacktestCurve", "BacktestCurvePoint"),
        ("BacktestSignalsQuery","BacktestSignals","BacktestSignalRow"),
    ] {
        fields(
            query,
            &["run_id", "publication_fingerprint", "limit", "cursor"],
        );
        let props = &schemas[query]["properties"];
        assert_eq!(props["limit"]["minimum"], 1);
        assert_eq!(props["limit"]["maximum"], 128);
        assert_eq!(props["cursor"]["pattern"], "^[1-9][0-9]*[.][0-9a-f]{64}$");
        assert_eq!(props["cursor"]["type"], json!(["string", "null"]));
        let mut keys = vec![
            "run_id", "publication_fingerprint", "attempt_id", "market", "instrument_id",
            "currency", "total", "offset", "next_cursor", "items",
        ];
        if page == "BacktestSignals" {
            keys.push("summary");
            assert_eq!(props["filter"]["$ref"], "#/components/schemas/SignalFilter");
            assert_eq!(schemas["SignalFilter"]["enum"], json!([
                    "ALL", "OPEN", "CLOSE", "FILLED", "UNFILLED", "NO_ORDER",
                    "CANCELLED", "EXPIRED", "REJECTED", "PENDING_TIMEOUT", "REVERSE_ENTRY",
                    "TAKE_PROFIT", "STOP_LOSS", "TRAILING_STOP","BREAKEVEN_STOP","PROFIT_LOCK","PROFIT_GIVEBACK","PROGRESS_TIMEOUT","PROFIT_STAGNATION","PARTIAL_TIMEOUT","REENTRY_BLOCKED","REENTRY_RELEASED","DAILY_LOSS_SIZE","DAILY_DRAWDOWN_SIZE","DAILY_SIZE_JUMP","DAILY_SIZE_ACTIVE","DAILY_SIZE_RESTORED","DAILY_SIZE_CONFIRMING","DAILY_LOSS_SIZE_RECOVERED","DAILY_DRAWDOWN_SIZE_RECOVERED","DAILY_SIZE_RETRIGGERED","SIZE_REDUCED","SIZE_RESTORED","SIZE_BELOW_MINIMUM","DRAWDOWN_REDUCED","DRAWDOWN_RESTORED","DRAWDOWN_ACTIVE","EQUITY_NEW_HIGH","DRAWDOWN_PAUSED","DRAWDOWN_PROBE","DRAWDOWN_REPAUSED","DRAWDOWN_RESUMED","DRAWDOWN_REDUCE","SECOND_DRAWDOWN_REDUCE","DRAWDOWN_REDUCE_JUMP","DRAWDOWN_EXIT","DAILY_LOSS_REDUCE","DAILY_DRAWDOWN_REDUCE","SECOND_DAILY_REDUCE","DAILY_REDUCE_JUMP","DAILY_REDUCE_BELOW_MINIMUM","DAILY_LOSS_EXIT","DAILY_DRAWDOWN_EXIT","DRAWDOWN_BELOW_MINIMUM","COOLDOWN","MAX_HOLDING", "SIGNAL_EXIT",
                    "ENTRY_RISK","ENTRY_BLOCKED","ENTRY_RESUMED","PARTIAL_TAKE_PROFIT","SECOND_PARTIAL_TAKE_PROFIT","PARTIAL_EXIT_CANCEL"
                ]));
            fields("SignalSummary", &[
                "bar_count", "trigger_count", "no_order_count", "open_count", "close_count",
                "order_count", "filled_count", "expired_count", "fill_rate", "expiry_rate",
                "unfilled_reasons",
            ]);
        }
        fields(page, &keys);
        let props = &schemas[page]["properties"];
        assert_eq!(
            props["items"]["items"]["$ref"],
            format!("#/components/schemas/{row}")
        );
        for field in ["total", "offset"] {
            assert_eq!(props[field]["type"], "string");
        }
    }
    fields(
        "BacktestTrade",
        &[
            "sequence",
            "transaction",
            "trade_id",
            "order_id",
            "side",
            "quantity",
            "price",
            "liquidity_side",
            "event_ns",
            "applied_ns",
            "fees",
        ],
    );
    fields(
        "BacktestCurvePoint",
        &[
            "timestamp_ns",
            "account_sequence",
            "execution_prefix",
            "nav",
            "high_water_mark",
            "drawdown",
        ],
    );
    fields(
        "BacktestComparison",
        &[
            "left",
            "right",
            "same_inputs",
            "input_differences",
            "same_strategy_revision",
            "changed_strategy_parameters",
            "configuration_changes",
            "changed_factor_bindings",
            "first_divergence","left_risk","right_risk",
            "differences",
        ],
    );
    fields(
        "BacktestDifferences",
        &[
            "final_equity",
            "net_pnl",
            "maximum_drawdown",
            "trade_count",
            "fees",
            "funding",
        ],
    );
    fields(
        "BacktestHistoryQuery",
        &[
            "strategy_id",
            "strategy_revision_fingerprint",
            "market",
            "state",
            "start_ns",
            "end_ns",
            "limit",
            "cursor",
        ],
    );
    fields(
        "ResearchHistoryQuery",
        &[
            "factor_id",
            "factor_revision_fingerprint",
            "instrument_id",
            "state",
            "start_ns",
            "end_ns",
            "limit",
            "cursor",
        ],
    );
    fields("ResearchHistory", &["items", "next_cursor"]);
    fields(
        "ResearchHistoryItem",
        &[
            "run",
            "factor_id",
            "factor_revision_fingerprint",
            "parameters_fingerprint",
            "instrument_id",
            "start_ns",
            "end_ns",
            "horizon_bars",
            "queued_at",
        ],
    );
    for name in ["ResearchHistoryQuery", "BacktestHistoryQuery"] {
        let filters = &schemas[name]["properties"];
        assert_eq!(filters["limit"]["minimum"], 1);
        assert_eq!(filters["limit"]["maximum"], 32);
        assert_eq!(
            filters["cursor"]["pattern"],
            "^[0-9a-f]{64}[.][0-9a-f]{64}$"
        );
        assert_eq!(
            filters["state"]["pattern"],
            "^(QUEUED|RUNNING|CANCEL_REQUESTED|COMPLETED|FAILED|CANCELLED)$"
        );
    }
    let filters = &schemas["BacktestHistoryQuery"]["properties"];
    assert_eq!(
        schemas["ResearchHistoryItem"]["properties"]["run"]["$ref"],
        "#/components/schemas/Run"
    );
    fields("BacktestHistory", &["items", "next_cursor"]);
    fields(
        "BacktestHistoryItem",
        &[
            "run",
            "strategy_id",
            "strategy_revision_fingerprint",
            "market",
            "profile",
            "instrument_id",
            "start_ns",
            "end_ns",
            "queued_at",
        ],
    );
    assert_eq!(
        schemas["BacktestHistoryItem"]["properties"]["run"]["$ref"],
        "#/components/schemas/Run"
    );
    for name in [
        "BacktestAnalysisQuery",
        "BacktestPositionsQuery",
        "BacktestDailyQuery",
    ] {
        fields(
            name,
            &["run_id", "publication_fingerprint", "limit", "cursor"],
        );
    }
    fields(
        "BacktestAnalysis",
        &[
            "statistics",
            "offset",
            "next_cursor",
            "closed_count",
            "winning",
            "losing",
            "break_even",
            "win_rate",
            "profit_factor",
            "payoff_ratio",
            "expectancy",
            "gross_pnl",
            "net_pnl",
            "fees",
            "open_position",
            "items",
        ],
    );
    fields(
        "BacktestCycle",
        &[
            "cycle",
            "opened_ns",
            "closed_ns",
            "holding_ns",
            "quantity",
            "gross_pnl",
            "fees",
            "net_pnl",
            "fill_count",
            "attribution",
        ],
    );
    fields("BacktestOpenPosition", &["opened_ns", "quantity", "fees","detail"]);
    assert_eq!(
        schemas["BacktestAnalysis"]["properties"]["statistics"]["$ref"],
        "#/components/schemas/Statistics"
    );
    fields("BacktestComparisonQuery", &["runs", "limit", "cursor"]);
    fields(
        "BacktestComparisonPage",
        &[
            "same_inputs",
            "series",
            "offset",
            "total",
            "next_cursor",
            "items",
        ],
    );
    fields(
        "BacktestSeries",
        &[
            "details",
            "input_differences",
            "total_return",
            "lowest_close_nav",
            "worst_close_drawdown",
            "underwater_closes",
            "longest_underwater_closes",
        ],
    );
    fields("BacktestComparisonRow", &["timestamp_ns", "points"]);
    assert_eq!(
        schemas["BacktestSeries"]["properties"]["details"]["$ref"],
        "#/components/schemas/BacktestDetails"
    );
    fields(
        "BacktestPositions",
        &["statistics", "offset", "total", "next_cursor", "items"],
    );
    fields(
        "BacktestPositionChange",
        &[
            "trade",
            "before_quantity",
            "source_signal",
            "after_quantity",
            "change",
            "cycle",
        ],
    );
    fields(
        "BacktestDaily",
        &[
            "statistics",
            "benchmark_kind",
            "summary",
            "offset",
            "total",
            "next_cursor",
            "items",
        ],
    );
    fields(
        "BacktestPeriod",
        &[
            "start_ns",
            "end_ns",
            "bar_count",
            "partial_day",
            "initial_equity",
            "final_equity",
            "net_pnl",
            "return_rate",
            "benchmark_initial_equity",
            "benchmark_final_equity",
            "benchmark_return",
            "excess_return",
        ],
    );
    fields(
        "BacktestResearchQuery",
        &[
            "run_id",
            "publication_fingerprint",
            "research",
            "limit",
            "cursor",
        ],
    );
    fields(
        "BacktestResearch",
        &[
            "details",
            "all_matched",
            "comparisons",
            "offset",
            "total",
            "next_cursor",
            "items",
        ],
    );
    fields(
        "BacktestResearchComparison",
        &[
            "alias",
            "run_id",
            "publication_fingerprint",
            "instrument_id",
            "start_ns",
            "end_ns",
            "warmup_rows",
            "horizon_bars",
            "same_factor",
            "same_parameters",
            "same_graph",
            "same_instrument",
            "same_window",
            "same_sources",
            "samples",
        ],
    );
    fields(
        "BacktestResearchSample",
        &[
            "role",
            "start_ns",
            "end_ns",
            "complete_pairs",
            "pearson_status",
            "pearson",
            "spearman_status",
            "spearman",
        ],
    );
    fields("OrderLifecycle", &[
        "submitted_ns", "accepted_ns", "first_eligible_close_ns", "waiting_bars",
        "cancel_requested_ns", "terminal_ns", "terminal_reason", "cycle", "exit_reason",
    ]);
    fields("ConditionClause",&["left","op","right"]);
    assert!(schemas["ExitConditionGroup"]["properties"].get("rearm_after_close").is_none());
    for optional in ["confirm_bars","on_change","rearm_after_close"] {
        assert!(schemas["ConditionGroup"]["properties"][optional].is_object());
    }
    fields("ConditionEvidence",&["entry","exit","waiting_for_reset","no_signal_reason"]);
    fields("GroupEvidence",&["mode","matched","items","confirmed_bars","required_bars","triggered"]);
    fields("PartialExitState",&["initial_quantity","reduced_quantity","stages"]);
    fields("PartialExitStage",&["stage","trigger_price","cumulative_close_bps","filled_ns"]);
    fields("RiskProgress", &["initial_risk_distance","current_r","max_favorable_r","max_adverse_r","giveback_r","giveback_rate"]);
    fields("ProfitLockState", &["stage","stop","first_activated_ns","second_activated_ns"]);
    fields("TradeLeg", &["signal","trade","amount","time_trigger_ns","trigger_price","trigger_r","fill_r"]);
    fields("ProgressCheck", &["stage","check_bars","min_r_milli","reached_ns","remaining_bars"]);
    fields("StagnationState", &["bars","trigger_r_milli","after_partial","started_ns","elapsed_bars","remaining_bars"]);
    fields("PartialDeadline", &["stage","bars","started_ns","remaining_bars"]);
    fields("TimeExitState", &["held_bars","max_holding_remaining","last_high_ns","progress","stagnation","partial","due_reason"]);
    fields("RoundRisk", &["time_exit","profit_lock","risk_progress","entry_atr","risk_budget","planned_stop","planned_risk","initial_stop","effective_stop","breakeven_stop","trailing_stop","breakeven_activated_ns","trailing_activated_ns","risk_multiple","excess_loss"]);
    fields("ReentryState",&["exit_reason","exit_ns","exit_price","cooldown_bars","cooldown_remaining","rearm","fresh_confirm","recovery_price","pullback_price","required_bars","confirmed_bars","price_confirmed_ns","blocked_reason","released_ns"]);
    fields("DailySizeHit",&["stage","trigger_ns","basis_equity","trigger_equity","threshold_bps","size_bps","jumped","binding","retriggered","restore_bps","required_bars","confirmed_bars"]);
    fields("DailySizeRecovery",&["from_stage","to_stage","trigger_ns","basis_equity","equity","restore_bps","confirmed_bars"]);
    fields("DailySize",&["loss","drawdown","loss_recovery","drawdown_recovery","restored"]);
    fields("SizeControl",&["daily","loss_stage","consecutive_losses","exit_reason","exit_bps","loss_bps","effective_bps","source","restored","restored_ns","reduced","below_minimum","minimum_reason","original_budget","adjusted_budget","original_quantity","adjusted_quantity"]);
    fields("DrawdownControl",&["high_water_mark","high_ns","new_high","underwater_bars","drawdown","stage","size_bps","restore_bps","confirmed_bars","required_bars","reduced","restored","reduced_ns","restored_ns","pause","position"]);
    fields("DrawdownReductionStep",&["stage","trigger_ns","target_quantity","reached_ns","filled_ns","filled_quantity"]);
    fields("DrawdownPosition",&["stage","jumped","stages","reduce_trigger_ns","exit_trigger_ns","basis_quantity","target_quantity","reached_ns","filled_ns","filled_quantity"]);
    fields("DrawdownPause",&["phase","paused_ns","pause_equity","remaining_bars","probe_count","probe_size_bps","probe_binding","probe_opened_ns","probe_closed_ns","probe_pnl","repaused_ns","resumed_ns"]);
    fields("PositionManagement",&["size_control","drawdown_control","reentry","time_exit","profit_lock","risk_progress","partial_exit","entry_control","equity","close","position_quantity","average_cost","held_bars","peak_close","stop_loss","take_profit","trailing_stop","cooldown_remaining","target_notional","entry_atr","breakeven_stop","effective_stop","risk_budget","max_position_bps","planned_stop","planned_risk"]);
    fields("DailyExit",&["reason","trigger_ns","trigger_equity","basis_equity","threshold_bps","pending_buy","carried"]);
    fields("DailyReductionStep",&["reason","stage","trigger_ns","basis_equity","trigger_equity","threshold_bps","cumulative_close_bps","target_quantity","jumped","carried","reached_ns","filled_ns","filled_quantity"]);
    fields("DailyReduction",&["basis_quantity","pending_buy","stages"]);
    fields("EntryControl", &["daily_reduction","daily_exit","daily_entries","day_open_equity","day_high_equity","consecutive_losses","loss_cooldown_remaining",
        "active_rules","started_rules","ended_rules","paused_since_ns","resumed","blocked","cancel_requested"]);
    fields("EntryControlTotals", &["pauses","paused_bars","resumptions","blocked_entries","cancel_requests"]);
    fields("StrategyRisk", &["overall","max_consecutive_losses","by_exit","entry_control","partial_exit_count"]);
    fields("ConfigurationChanges",&["conditions","management","size_changed","left_size","right_size"]);
    fields("CycleAttribution",&["risk","entry","partial_exits","exit","max_float_pnl","min_float_pnl","funding","pnl_after_funding","return_rate"]);
    fields("OpenRoundDetail",&["entry","partial_exits","average_cost","last_close","floating_pnl","held_bars","risk"]);
    assert_eq!(schemas["ConditionOp"]["enum"],json!(["GT","GE","LT","LE","CROSS_ABOVE","CROSS_BELOW"]));
    assert_eq!(schemas["ConditionMode"]["enum"],json!(["ALL","ANY"]));
    fields("BacktestDivergence", &[
        "entry_control_ns","daily_exit_ns","daily_reduction_ns","daily_size_ns","partial_exit_ns","risk_progress_ns","time_exit_ns","reentry_ns","size_control_ns","drawdown_control_ns","drawdown_pause_ns","drawdown_probe_ns","drawdown_position_ns","sizing_ns","protection_ns","condition_ns","condition","position","cycle","signal","signal_ns", "order_ns", "terminal_ns", "trade_ns", "position_ns", "fee_ns", "nav_ns",
    ]);
    fields(
        "BacktestSignalRow",&["conditions","management","lifecycle","timestamp_ns","factors","reason","target_quantity","action","order_id","order_status","order_quantity","limit_price","wait_ns","unfilled_reason","trades"]);
    fields(
        "BacktestSignal",
        &[
            "timestamp_ns",
            "reason",
            "target_quantity",
            "action",
            "order_id",
            "order_status",
            "trades",
            "factors",
        ],
    );
    fields(
        "BacktestFactorPoint",
        &["alias", "backtest_value", "research_value", "same_value"],
    );
    for (name, field, item) in [
        ("ResearchAnalysis", "publication", "StudyInfo"),
        ("SignalSample", "autocorrelation", "PointView"),
        ("ResearchBlend", "combination", "BlendSeries"),
        ("BlendComponentAnalysis", "publication", "StudyInfo"),
        ("BlendComponentAnalysis", "analysis", "BlendSeries"),
        ("BlendSample", "autocorrelation", "PointView"),
        ("BlendSample", "pearson", "PointView"),
        ("BlendSample", "spearman", "PointView"),
        ("StudyCorrelationSample", "pearson", "PointView"),
        ("StudyCorrelationSample", "spearman", "PointView"),
        ("BacktestPositions", "statistics", "Statistics"),
        ("BacktestPositionChange", "trade", "BacktestTrade"),
        ("BacktestDaily", "statistics", "Statistics"),
        ("BacktestDaily", "summary", "BacktestPeriod"),
        ("BacktestResearch", "details", "BacktestDetails"),
    ] {
        assert_eq!(
            schemas[name]["properties"][field]["$ref"],
            format!("#/components/schemas/{item}")
        );
    }
    let research = &schemas["BacktestResearchQuery"]["properties"]["research"];
    assert_eq!(research["minItems"], 1);
    assert_eq!(research["maxItems"], 8);
    assert_eq!(
        schemas["BacktestFactorPoint"]["properties"]["same_value"]["type"],
        json!(["boolean", "null"])
    );
    for query in [
        "BacktestAnalysisQuery",
        "BacktestComparisonQuery",
        "BacktestPositionsQuery",
        "BacktestDailyQuery",
        "BacktestResearchQuery",
    ] {
        let properties = &schemas[query]["properties"];
        assert_eq!(properties["limit"]["minimum"], 1);
        assert_eq!(properties["limit"]["maximum"], 128);
        assert_eq!(
            properties["cursor"]["pattern"],
            "^[1-9][0-9]*[.][0-9a-f]{64}$"
        );
        assert_eq!(properties["cursor"]["type"], json!(["string", "null"]));
    }
    for (name, field, item) in [
        ("ResearchAnalysis", "samples", "SignalSample"),
        ("SignalSample", "buckets", "SignalBucket"),
        ("BlendSample", "buckets", "SignalBucket"),
        ("BlendSeries", "samples", "BlendSample"),
        ("ResearchBlend", "components", "BlendComponentAnalysis"),
        ("ResearchBlendQuery", "components", "BlendComponent"),
        ("CompareStrategyBlend", "components", "BlendComponent"),
        (
            "StrategyBlendComparison",
            "comparisons",
            "StrategyFactorComparison",
        ),
        ("BlendHandoff", "research", "ResearchPublication"),
        ("ResearchCorrelationsQuery", "runs", "StudyPublication"),
        ("ResearchCorrelations", "publications", "StudyInfo"),
        ("ResearchCorrelations", "pairs", "StudyCorrelationPair"),
        ("StudyCorrelationPair", "samples", "StudyCorrelationSample"),
        ("ResearchDecayQuery", "runs", "StudyPublication"),
        ("ResearchDecay", "horizons", "StudyOutcome"),
        ("StudyOutcome", "samples", "OutcomeSample"),
        ("OutcomeSample", "buckets", "SignalBucket"),
        ("ResearchHistory", "items", "ResearchHistoryItem"),
        ("BacktestHistory", "items", "BacktestHistoryItem"),
        ("BacktestAnalysis", "items", "BacktestCycle"),
        ("BacktestComparisonQuery", "runs", "BacktestPublication"),
        ("BacktestComparisonPage", "series", "BacktestSeries"),
        ("BacktestComparisonPage", "items", "BacktestComparisonRow"),
        ("BacktestPositions", "items", "BacktestPositionChange"),
        ("BacktestDaily", "items", "BacktestPeriod"),
        ("BacktestResearchQuery", "research", "ResearchPublication"),
        (
            "BacktestResearch",
            "comparisons",
            "BacktestResearchComparison",
        ),
        ("BacktestResearch", "items", "BacktestSignal"),
        (
            "BacktestResearchComparison",
            "samples",
            "BacktestResearchSample",
        ),
        ("BacktestSignal", "trades", "BacktestTrade"),
        ("BacktestSignal", "factors", "BacktestFactorPoint"),
    ] {
        assert_eq!(
            schemas[name]["properties"][field]["items"]["$ref"],
            format!("#/components/schemas/{item}")
        );
    }
    for (name, field) in [
        ("ResearchCorrelationsQuery", "runs"),
        ("ResearchCorrelations", "publications"),
        ("ResearchDecayQuery", "runs"),
        ("ResearchDecay", "horizons"),
        ("ResearchBlendQuery", "components"),
        ("SaveResearchBlend", "components"),
        ("ResearchBlendRevision", "components"),
        ("CompareStrategyBlend", "components"),
        ("ResearchBlend", "components"),
        ("BacktestComparisonQuery", "runs"),
        ("BacktestComparisonPage", "series"),
        ("BacktestComparisonRow", "points"),
    ] {
        let members = &schemas[name]["properties"][field];
        assert_eq!(members["minItems"], 2);
        assert_eq!(members["maxItems"], 8);
    }
    for (nullable, name) in [
        (&filters["market"], "Market"),
        (
            &schemas["StrategyBlendComparison"]["properties"]["handoff"],
            "BlendHandoff",
        ),
        (
            &schemas["OutcomeSample"]["properties"]["change"],
            "OutcomeChange",
        ),
        (
            &schemas["BacktestAnalysis"]["properties"]["open_position"],
            "BacktestOpenPosition",
        ),
        (
            &schemas["BacktestComparisonRow"]["properties"]["points"]["items"],
            "BacktestCurvePoint",
        ),
    ] {
        let choices = nullable["oneOf"].as_array().unwrap();
        assert_eq!(choices.len(), 2);
        let expected = format!("#/components/schemas/{name}");
        assert!(choices.iter().any(|c| c["$ref"] == expected));
        assert!(choices.iter().any(|c| c["type"] == "null"));
    }
    for (name, field) in [
        ("SignalBucket", "mean_return"),
        ("PointView", "decimal_value"),
        ("SignalSample", "transition_rate"),
        ("SignalSample", "spread"),
        ("BlendSample", "mean_return"),
        ("BlendSample", "transition_rate"),
        ("BlendSample", "spread"),
        ("StudyCorrelationSample", "start_ns"),
        ("StudyCorrelationSample", "end_ns"),
        ("StudyInterval", "lower"),
        ("StudyInterval", "upper"),
        ("StudyInterval", "undefined_replicates"),
        ("OutcomeChange", "pearson"),
        ("OutcomeChange", "spearman"),
        ("OutcomeChange", "mean_return"),
        ("OutcomeChange", "spread"),
        ("OutcomeSample", "mean_return"),
        ("OutcomeSample", "spread"),
        ("ResearchHistoryQuery", "factor_id"),
        ("ResearchHistoryQuery", "factor_revision_fingerprint"),
        ("ResearchHistoryQuery", "instrument_id"),
        ("ResearchHistoryQuery", "state"),
        ("ResearchHistoryQuery", "start_ns"),
        ("ResearchHistoryQuery", "end_ns"),
        ("ResearchHistoryQuery", "cursor"),
        ("BacktestCurvePoint", "drawdown"),
        ("BacktestDifferences", "funding"),
        ("BacktestHistoryQuery", "strategy_id"),
        ("BacktestHistoryQuery", "strategy_revision_fingerprint"),
        ("BacktestHistoryQuery", "state"),
        ("BacktestHistoryQuery", "start_ns"),
        ("BacktestHistoryQuery", "end_ns"),
        ("BacktestHistoryQuery", "cursor"),
        ("BacktestAnalysis", "win_rate"),
        ("BacktestAnalysis", "profit_factor"),
        ("BacktestAnalysis", "payoff_ratio"),
        ("BacktestAnalysis", "expectancy"),
        ("BacktestSeries", "total_return"),
        ("BacktestSeries", "worst_close_drawdown"),
        ("BacktestPeriod", "return_rate"),
        ("BacktestPeriod", "benchmark_initial_equity"),
        ("BacktestPeriod", "benchmark_final_equity"),
        ("BacktestPeriod", "benchmark_return"),
        ("BacktestPeriod", "excess_return"),
        ("BacktestResearchSample", "pearson"),
        ("BacktestResearchSample", "spearman"),
        ("BacktestSignal", "target_quantity"),
        ("BacktestSignal", "action"),
        ("BacktestSignal", "order_id"),
        ("BacktestSignal", "order_status"),
        ("BacktestFactorPoint", "backtest_value"),
        ("BacktestFactorPoint", "research_value"),
    ] {
        assert_eq!(
            schemas[name]["properties"][field]["type"],
            json!(["string", "null"])
        );
    }
    for name in ["BacktestTrade", "BacktestDifferences"] {
        assert_eq!(
            schemas[name]["properties"]["fees"],
            schemas["Statistics"]["properties"]["fees"]
        );
    }
}

fn read_request(stream: &mut TcpStream) -> (String, Value) {
    stream
        .set_read_timeout(Some(Duration::from_secs(6)))
        .unwrap();
    let mut buf = Vec::new();
    while !buf.ends_with(b"\r\n\r\n") {
        assert!(buf.len() < 8192);
        let mut b = [0];
        stream.read_exact(&mut b).unwrap();
        buf.push(b[0]);
    }
    let header = String::from_utf8(buf).unwrap();
    let headers = header.to_lowercase();
    assert!(headers.contains(&format!("authorization: bearer {TOKEN}")));
    let n = headers
        .lines()
        .find_map(|s| s.strip_prefix("content-length: "))
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(0);
    let mut raw = vec![0; n];
    stream.read_exact(&mut raw).unwrap();
    (
        header.lines().next().unwrap().to_owned(),
        if n == 0 {
            Value::Null
        } else {
            parse_record(&raw, 4096).unwrap()
        },
    )
}

fn process(listener: &TcpListener, args: &[&str]) -> Command {
    let mut cmd = binary();
    cmd.env(
        "ONLYALPHA_API_URL",
        format!("http://{}", listener.local_addr().unwrap()),
    )
    .env("ONLYALPHA_API_TOKEN", TOKEN)
    .arg("backtest")
    .args(args);
    cmd
}

fn unsuccessful(out: Output, code: &str) -> String {
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let diagnostic = String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        diagnostic.split_whitespace().next(),
        Some(code),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains(ID) && !diagnostic.contains(TOKEN),
        "{diagnostic}"
    );
    diagnostic
}

#[tokio::test]
async fn client_rejects_unrelated_receipts_and_inconsistent_terminal_snapshots() {
    let one_reply = |flag: &str, target: &str, body: Value, code: &str| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut cmd = process(&listener, &[flag, ID]);
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (line, request) = read_request(&mut stream);
            assert_eq!(request, Value::Null);
            let text = body.to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",text.len()).unwrap();
            line
        });
        let out = cmd.output().unwrap();
        assert_eq!(
            server.join().unwrap(),
            format!("GET /v1/backtests/{target} HTTP/1.1")
        );
        unsuccessful(out, code);
    };
    one_reply(
        "--lookup-submission-id",
        &format!("submissions/{ID}"),
        json!({"state":"ACCEPTED","receipt":{"command_id":ID,"run_id":PREP,"specification_fingerprint":"a".repeat(64),"accepted_at":"2026-12-25T00:00:00.000000Z"}}),
        "MISMATCH",
    );
    check_backtest_snapshots(|body, code| one_reply("--run-id", ID, body, code));
    one_reply(
        "--run-id",
        ID,
        json!([
            "BACKTEST",
            ID,
            "2",
            "COMPLETED",
            true,
            false,
            PREP,
            "1",
            "SUCCEEDED",
            "a".repeat(64)
        ]),
        "UNAVAILABLE",
    );
    confirmation_statistics().await;
}

fn check_backtest_snapshots(check: impl Fn(Value, &str)) {
    let queued = json!({"state":"QUEUED","run_id":ID,"kind":"BACKTEST","revision":"0",
        "terminal":false,"cancel_requested":false,"attempt_number":null,"attempt_id":null,
        "attempt_state":null,"publication_fingerprint":null});
    check(queued.clone(), "QUEUED");
    let mut cancelled = queued.clone();
    cancelled["state"] = json!("CANCELLED");
    cancelled["revision"] = json!("1");
    cancelled["terminal"] = json!(true);
    check(cancelled.clone(), "CANCELLED");

    let snapshot = |state: &str, revision: &str, number: &str, attempt: &str, terminal, cancel| {
        json!({"state":state,"run_id":ID,"kind":"BACKTEST","revision":revision,
            "terminal":terminal,"cancel_requested":cancel,"attempt_number":number,
            "attempt_id":PREP,"attempt_state":attempt,"publication_fingerprint":null})
    };
    // 最新尝试可能已结束，Run 仍在等待接管或取消收尾。
    let running = snapshot("RUNNING", "1", "1", "ACTIVE", false, false);
    let pending = snapshot("CANCEL_REQUESTED", "2", "1", "ACTIVE", false, true);
    let stopped = snapshot("CANCELLED", "4", "2", "CANCELLED", true, true);
    let failed = snapshot("FAILED", "2", "1", "FAILED", true, false);
    for valid in [
        running.clone(),
        snapshot("RUNNING", "2", "2", "FAILED", false, false),
        snapshot("RUNNING", "1", "1", "EXPIRED", false, false),
        pending.clone(),
        snapshot("CANCEL_REQUESTED", "3", "2", "FAILED", false, true),
        snapshot("CANCEL_REQUESTED", "2", "1", "EXPIRED", false, true),
        stopped.clone(),
        snapshot("CANCELLED", "3", "1", "FAILED", true, true),
        snapshot("CANCELLED", "5", "3", "EXPIRED", true, true),
        failed.clone(),
        snapshot("FAILED", "4", "3", "EXPIRED", true, false),
    ] {
        check(valid.clone(), valid["state"].as_str().unwrap());
    }
    let mut completed = snapshot("COMPLETED", "4", "3", "SUCCEEDED", true, false);
    check(completed.clone(), "MISSING_EVIDENCE");
    let pin = json!("a".repeat(64));
    completed["publication_fingerprint"] = pin.clone();
    for (original, key, value) in [
        (&queued, "attempt_id", json!(PREP)),
        (&cancelled, "cancel_requested", json!(true)),
        (&running, "attempt_id", Value::Null),
        (
            &running,
            "attempt_id",
            json!("b39246b7-c6cd-5d66-a987-ae8484a6c8a4"),
        ),
        (
            &running,
            "attempt_id",
            json!("b39246b7-c6cd-4d66-d987-ae8484a6c8a4"),
        ),
        (&running, "attempt_state", Value::Null),
        (&running, "attempt_number", Value::Null),
        (&running, "attempt_number", json!("01")),
        (&running, "revision", json!("2")),
        (&running, "revision", json!("+1")),
        (&running, "attempt_state", json!("SUCCEEDED")),
        (&pending, "cancel_requested", json!(false)),
        (&stopped, "cancel_requested", json!(false)),
        (&stopped, "attempt_state", json!("ACTIVE")),
        (&stopped, "publication_fingerprint", pin.clone()),
        (&failed, "publication_fingerprint", pin),
        (&failed, "attempt_state", json!("EXPIRED")),
        (&failed, "attempt_state", json!("SUCCEEDED")),
        (&failed, "terminal", json!(false)),
        (&failed, "revision", json!("3")),
        (&completed, "attempt_state", json!("FAILED")),
        (&completed, "cancel_requested", json!(true)),
    ] {
        let mut invalid = original.clone();
        invalid[key] = value;
        check(invalid, "MISMATCH");
    }
    check(
        snapshot("RUNNING", "0", "0", "ACTIVE", false, false),
        "MISMATCH",
    );
    check(
        snapshot("FAILED", "5", "4", "FAILED", true, false),
        "MISMATCH",
    );
}

struct Confirmation {
    path: std::path::PathBuf,
    child: Option<Child>,
}

impl Drop for Confirmation {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            child.wait().expect("回收回测 CLI");
        }
        std::fs::remove_file(&self.path).expect("移除本例回测请求");
    }
}

// 只允许一次确认，回执之后的每次只读请求由用例逐一核对。None 保留最后一次在途查询。
async fn confirmed_client(
    (market, profile): (&str, &str),
    wait: Duration,
    mut query: impl FnMut(&str, Duration) -> Option<Value>,
) -> (Output, Duration) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let path = std::env::temp_dir().join(format!(
        "onlyalpha-model-{}-{}.json",
        std::process::id(),
        listener.local_addr().unwrap().port()
    ));
    let mut request = json!({"market":market,"profile":profile,
        "preparation_command_id":PREP,"preparation_fingerprint":"c".repeat(64)});
    let mut file = std::fs::File::create_new(&path).unwrap();
    let mut guard = Confirmation { path, child: None };
    file.write_all(&compact_bytes(&request)).unwrap();
    drop(file);
    guard.child = Some(
        process(&listener, &["--request"])
            .arg(&guard.path)
            .args(["--submission-id", ID])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    request["command_id"] = ID.into();
    listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    let mut check_exit = tokio::time::interval(Duration::from_millis(50));
    let mut receipt_at: Option<Instant> = None;
    let mut pending = None;
    let start = Instant::now();
    loop {
        tokio::select! {
            _ = check_exit.tick() => {
                // 保留原有十秒的启动和收尾预算，五分钟只计在回执后的等待中。
                let budget = if receipt_at.is_some() { wait } else { Duration::ZERO };
                assert!(start.elapsed() < budget + Duration::from_secs(10), "CLI 未按时退出");
                if guard.child.as_mut().unwrap().try_wait().unwrap().is_some() {
                    break;
                }
            }
            next = listener.accept() => {
                assert!(pending.is_none(), "在途查询期间客户端另发了请求");
                let mut stream = next.unwrap().0.into_std().unwrap();
                stream.set_nonblocking(false).unwrap();
                let (line, body) = read_request(&mut stream);
                let reply = if let Some(sent) = receipt_at {
                    assert_eq!(body, Value::Null);
                    let Some(reply) = query(&line, sent.elapsed()) else {
                        pending = Some(stream);
                        continue;
                    };
                    reply
                } else {
                    assert_eq!(line, "POST /v1/backtests HTTP/1.1");
                    assert_eq!(body, request);
                    receipt_at = Some(Instant::now());
                    json!({"command_id":ID,"run_id":RUN,"specification_fingerprint":"b".repeat(64),
                        "accepted_at":"2026-12-25T00:00:00.000000Z"})
                };
                let text = reply.to_string();
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",text.len()).unwrap();
            }
        }
    }
    let elapsed = receipt_at.expect("未发送确认请求").elapsed();
    let out = guard.child.take().unwrap().wait_with_output().unwrap();
    assert_eq!(
        listener.into_std().unwrap().accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    (out, elapsed)
}

#[tokio::test]
async fn client_reports_failed_run_without_resubmission() {
    let mut queried = false;
    let (out, _) = confirmed_client(SPOT_MINUTE, Duration::ZERO, |line, _| {
        assert_eq!(line, format!("GET /v1/backtests/{RUN} HTTP/1.1"));
        assert!(!queried, "失败终态后不应继续查询");
        queried = true;
        Some(
            json!({"state":"FAILED","run_id":RUN,"kind":"BACKTEST","revision":"2",
            "terminal":true,"cancel_requested":false,"attempt_number":"1","attempt_id":PREP,
            "attempt_state":"FAILED","publication_fingerprint":null}),
        )
    })
    .await;
    assert!(queried);
    assert!(unsuccessful(out, "FAILED").contains(RUN));
}

#[tokio::test]
async fn client_waits_for_publication_until_timeout_without_resubmission() {
    let wait = Duration::from_secs(300);
    let mut polls = 0;
    let mut held = false;
    let (out, elapsed) = confirmed_client(SPOT_MINUTE, wait, |line, elapsed| {
        assert_eq!(line, format!("GET /v1/backtests/{RUN} HTTP/1.1"));
        // 最后一分钟保留在途 GET，避免在截止瞬间写入已关闭的连接。
        // 剩余时间小于单次 HTTP 的 120 秒，只有整次等待的截止时刻会先到达。
        if elapsed >= wait - Duration::from_secs(60) {
            held = true;
            return None;
        }
        polls += 1;
        Some(
            json!({"state":"RUNNING","run_id":RUN,"kind":"BACKTEST","revision":"1",
            "terminal":false,"cancel_requested":false,"attempt_number":"1","attempt_id":PREP,
            "attempt_state":"ACTIVE","publication_fingerprint":null}),
        )
    })
    .await;
    assert!(polls >= 2 && held, "未持续轮询原 Run");
    assert!(elapsed >= wait, "CLI 提前结束等待 {elapsed:?}");
    assert!(unsuccessful(out, "TIMEOUT").contains(RUN));
}

const SPOT_MINUTE: (&str, &str) = ("BINANCE_SPOT", "BTC_SPOT_MINUTE_BACKTEST_V1");
const USDM_MINUTE: (&str, &str) = ("BINANCE_USDM", "BTC_USDM_MINUTE_BACKTEST_V1");

async fn check_statistics(model: (&str, &str), stats: &Value, accepted: bool) {
    let pin = stats["publication_fingerprint"].as_str().unwrap();
    let mut replies = [
        (
            format!("GET /v1/backtests/{RUN} HTTP/1.1"),
            json!({"state":"COMPLETED","run_id":RUN,"kind":"BACKTEST","revision":"2","terminal":true,"cancel_requested":false,
                "attempt_number":"1","attempt_id":PREP,"attempt_state":"SUCCEEDED","publication_fingerprint":pin}),
        ),
        (
            format!("GET /v1/backtests/{RUN}/publications/{pin}/statistics HTTP/1.1"),
            stats.clone(),
        ),
    ].into_iter();
    let (out, _) = confirmed_client(model, Duration::ZERO, |line, _| {
        let (expected, reply) = replies.next().expect("客户端多发了请求");
        assert_eq!(line, expected);
        Some(reply)
    })
    .await;
    assert_eq!(replies.len(), 0);
    if accepted {
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(out.stderr.is_empty());
        let mut expected = compact_bytes(stats);
        expected.push(b'\n');
        assert_eq!(out.stdout, expected);
    } else {
        assert!(unsuccessful(out, "MISMATCH").contains(RUN));
    }
}

// 只移动时间轴，保持窗口宽度与根数一致，验证各撮合模型自己的边界。
async fn check_windows(model: (&str, &str), stats: &Value, cases: &[(i64, i64, bool)]) {
    for &(start, count, accepted) in cases {
        let mut shifted = stats.clone();
        shifted["start_ns"] = json!(start.to_string());
        shifted["end_ns"] = json!((start + count * 60_000_000_000).to_string());
        shifted["bar_count"] = json!(count.to_string());
        check_statistics(model, &shifted, accepted).await;
    }
}

async fn confirmation_statistics() {
    const NEXT_OPEN: (&str, &str) = ("BINANCE_SPOT", "BTC_SPOT_NEXT_OPEN_BACKTEST_V1");
    const MIDNIGHT: i64 = 1_796_083_200_000_000_000;
    const MINUTE: i64 = 60_000_000_000;
    let mut spot = json!({"schema_version":1,"run_id":RUN,"attempt_id":PREP,"publication_fingerprint":"a".repeat(64),"specification_fingerprint":"b".repeat(64),
        "strategy_revision_fingerprint":"d".repeat(64),"market_data_revision_fingerprint":"e".repeat(64),
        "release_manifest_fingerprint":"f".repeat(64),"market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE",
        "start_ns":"1796083200000000000","end_ns":"1796169600000000000","bar_count":"1440","currency":"USDT",
        "trade_count":"0","initial_cash":"1000.00000000","initial_equity":"1000.00000000",
        "final_cash":"1000.00000000","final_equity":"1000.00000000","net_pnl":"0.00000000",
        "maximum_drawdown":"0.00000000","fees":{"USDT":"0.00000000"},"funding":"NOT_APPLICABLE","margin":"NOT_APPLICABLE"});
    // 即使 Run、Attempt、发布和规格都对得上，返回另一种撮合模型的统计也不能报成功。
    check_statistics(SPOT_MINUTE, &spot, false).await;
    check_statistics(NEXT_OPEN, &spot, true).await;
    for (field, prefix) in [("start_ns", "+"), ("end_ns", "0"), ("bar_count", "0")] {
        let mut invalid = spot.clone();
        invalid[field] = json!(format!("{prefix}{}", spot[field].as_str().unwrap()));
        check_statistics(NEXT_OPEN, &invalid, false).await;
    }
    check_windows(
        NEXT_OPEN,
        &spot,
        &[(MIDNIGHT + 1, 1440, false), (MIDNIGHT, 1441, false)],
    )
    .await;

    spot["closed_cycles"] = json!("0");
    spot["profile"] = json!(SPOT_MINUTE.1);
    spot["benchmark"] = json!({"kind":"ANALYTICAL_ESTIMATE","quantity":"0.00200","entry_price":"59612.77",
        "initial_cash":"1000.00000000","opening_fee":"0.00000000","funding":"NOT_APPLICABLE",
        "valuation_kind":"CLOSE","valuation_price":"59696.32",
        "final_cash":"880.77446000","final_equity":"1000.16710000"});
    check_statistics(SPOT_MINUTE, &spot, true).await;
    check_windows(
        SPOT_MINUTE,
        &spot,
        &[
            (MIDNIGHT - MINUTE, 3, true),
            (MIDNIGHT + MINUTE, 1441, true),
            (MIDNIGHT, 2, false),
            (-MINUTE, 3, false),
            (MIDNIGHT + 1, 3, false),
        ],
    )
    .await;

    let mut usdm = spot;
    usdm["market"] = json!(USDM_MINUTE.0);
    usdm["profile"] = json!(USDM_MINUTE.1);
    usdm["instrument_id"] = json!("BTCUSDT-PERP.BINANCE");
    for key in ["funding", "margin", "peak_margin", "maintenance_required"] {
        usdm[key] = json!("0.00000000");
    }
    usdm["benchmark"] = json!({"kind":"ANALYTICAL_ESTIMATE","quantity":"0.002","entry_price":"59586.8",
        "initial_cash":"1000.00000000","opening_fee":"0.05958680","funding":"-0.02240341",
        "valuation_kind":"MARK","valuation_price":"59672.90000000",
        "final_cash":"999.91800979","final_equity":"1000.09020979"});
    check_statistics(USDM_MINUTE, &usdm, true).await;
    check_windows(
        USDM_MINUTE,
        &usdm,
        &[
            (MIDNIGHT, 4320, true),
            (MIDNIGHT + MINUTE, 1440, false),
            (MIDNIGHT, 1439, false),
            (-1440 * MINUTE, 1440, false),
        ],
    )
    .await;
}

#[test]
fn client_does_not_redirect_or_replay_an_uncertain_confirmation() {
    let error = |status: &str, code: &str| {
        let body = json!({"code":code}).to_string();
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let redirect = "HTTP/1.1 307 Temporary Redirect\r\nLocation: /v1/backtests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let timeout = error("408 Request Timeout", "REQUEST_TIMEOUT");
    let unknown = "OUTCOME_UNKNOWN";
    for (market, profile, reply, expected) in [
        ("BINANCE_SPOT", None, "", unknown),
        ("BINANCE_SPOT", None, redirect, unknown),
        (
            "BINANCE_SPOT",
            None,
            &error("408 Request Timeout", "INVALID"),
            unknown,
        ),
        (
            "BINANCE_SPOT",
            None,
            &error("503 Service Unavailable", "REQUEST_TIMEOUT"),
            unknown,
        ),
        // 只有完整且与协议错误码匹配的 408，才能确定本次请求在分派前被拒绝。
        ("BINANCE_SPOT", None, &timeout[..timeout.len() - 1], unknown),
        ("BINANCE_SPOT", None, &timeout, "REQUEST_TIMEOUT"),
        (
            "BINANCE_SPOT",
            Some(json!("BTC_SPOT_MINUTE_BACKTEST_V1")),
            "",
            unknown,
        ),
        (
            "BINANCE_USDM",
            Some(json!("BTC_USDM_MINUTE_BACKTEST_V1")),
            "",
            unknown,
        ),
        ("BINANCE_SPOT", Some(Value::Null), "", "INVALID"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let path =
            std::env::temp_dir().join(format!("onlyalpha-confirm-{}.json", std::process::id()));
        let mut data = json!({"market":market,"preparation_command_id":PREP,
            "preparation_fingerprint":"a".repeat(64)});
        if let Some(value) = profile {
            data["profile"] = value;
        }
        std::fs::File::create_new(&path)
            .unwrap()
            .write_all(&compact_bytes(&data))
            .unwrap();
        let mut cmd = process(
            &listener,
            &["--request", path.to_str().unwrap(), "--submission-id", ID],
        );
        data["command_id"] = ID.into();
        let (out, attempts) = std::thread::scope(|s| {
            let handle = s.spawn(move || cmd.output().unwrap());
            listener.set_nonblocking(true).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut attempts = 0;
            while !handle.is_finished() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "client did not finish"
                );
                if let Ok((mut stream, _)) = listener.accept() {
                    attempts += 1;
                    stream.set_nonblocking(false).unwrap();
                    let (request, body) = read_request(&mut stream);
                    assert_eq!(request, "POST /v1/backtests HTTP/1.1");
                    assert_eq!(body, data);
                    stream.write_all(reply.as_bytes()).unwrap();
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            (handle.join().unwrap(), attempts)
        });
        std::fs::remove_file(path).unwrap();
        if expected == "INVALID" {
            assert_eq!(attempts, 0, "{out:?}");
            assert_eq!(out.status.code(), Some(2));
            assert!(out.stdout.is_empty());
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        } else {
            assert_eq!(attempts, 1, "{out:?}");
            unsuccessful(out, expected);
        }
    }
}
