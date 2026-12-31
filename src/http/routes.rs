use super::{
    dto::*,
    service::{Access, Transport},
    *,
};
use axum::{
    Extension, Router,
    extract::{Path, Request, State, rejection::PathRejection},
    http::Method,
    middleware::Next,
};
use std::{collections::BTreeMap, time::Duration};
use utoipa::openapi::{
    OpenApi,
    security::{Http, HttpAuthScheme, SecurityScheme},
};
use utoipa_axum::{router::OpenApiRouter, routes};

type Reply = Result<Payload, Fault>;
type Params = Result<Path<BTreeMap<String, String>>, PathRejection>;

// 认证在读取正文之前完成。拒绝重复凭据、URL 参数、编码层和隐式 HEAD。
pub(super) async fn authenticate(
    State(transport): State<Transport>,
    mut req: Request,
    next: Next,
) -> Result<Response, Fault> {
    let mut headers = req.headers().get_all(header::AUTHORIZATION).iter();
    let raw = headers
        .next()
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| token(s))
        .ok_or(Fault::UNAUTHORIZED)?;
    if headers.next().is_some() {
        return Err(Fault::UNAUTHORIZED);
    }
    let grant = transport.authorize(raw)?;
    if req.uri().query().is_some() {
        return Err(Fault::INVALID);
    }
    if req.headers().contains_key(header::CONTENT_ENCODING) {
        return Err(Fault::MEDIA);
    }
    if req.method() != Method::GET && req.method() != Method::POST {
        return Err(Fault(405, "METHOD_NOT_ALLOWED"));
    }
    req.extensions_mut().insert(grant);
    Ok(next.run(req).await)
}

pub(super) async fn raw(request: Request, limit: usize) -> Result<Bytes, Fault> {
    tokio::time::timeout(
        Duration::from_secs(5),
        axum::body::to_bytes(request.into_body(), limit),
    )
    .await
    .map_err(|_| Fault(408, "REQUEST_TIMEOUT"))?
    .map_err(|_| {
        if limit == 0 {
            Fault::INVALID
        } else {
            Fault::LARGE
        }
    })
}
pub(super) fn media(req: &Request) -> Result<(), Fault> {
    let mut types = req.headers().get_all(header::CONTENT_TYPE).iter();
    let media = types
        .next()
        .and_then(|h| h.to_str().ok())
        .ok_or(Fault::MEDIA)?;
    if types.next().is_some()
        || ![
            "application/json",
            "application/json; charset=utf-8",
            "application/json;charset=utf-8",
        ]
        .iter()
        .any(|s| s.eq_ignore_ascii_case(media))
    {
        return Err(Fault::MEDIA);
    }
    Ok(())
}
pub(super) fn input<T: Input>(v: &Value) -> Result<Value, Fault> {
    if v.get("market")
        .and_then(Value::as_str)
        .is_some_and(|v| !matches!(v, "BINANCE_SPOT" | "BINANCE_USDM"))
    {
        return Err(Fault::UNSUPPORTED);
    }
    decode::<T>(v)?.record()
}
async fn command<T: Input>(
    transport: Transport,
    grant: Access,
    req: Request,
    op: &'static str,
) -> Reply {
    grant.check(op)?;
    media(&req)?;
    let _permit = transport.read_slot()?;
    let bytes = raw(req, MAX_INPUT).await?;
    let record = tokio::task::spawn_blocking(move || {
        let _permit = _permit;
        let v = parse_record(&bytes, MAX_INPUT).map_err(|_| Fault::INVALID)?;
        input::<T>(&v)
    })
    .await
    .map_err(|_| Fault::UNAVAILABLE)??;
    transport.invoke(grant, op, record).await
}
async fn query(
    transport: Transport,
    grant: Access,
    req: Request,
    params: Params,
    kind: &str,
    op: &'static str,
) -> Reply {
    grant.check(op)?;
    let _permit = transport.read_slot()?;
    raw(req, 0).await?;
    drop(_permit);
    let Path(fields) = params.map_err(|_| Fault::INVALID)?;
    transport
        .invoke(grant, op, query_record(kind, fields)?)
        .await
}
pub(super) fn query_record(kind: &str, fields: BTreeMap<String, String>) -> Result<Value, Fault> {
    let mut body = if kind.is_empty() {
        json!({})
    } else {
        json!({"kind":kind})
    };
    for (name, raw) in fields {
        let key = match name.as_str() {
            "command_id" | "run_id" | "preparation_command_id" => {
                validate_id(&raw)?;
                name.as_str()
            }
            "fingerprint" => {
                validate_pin(&raw)?;
                "publication_fingerprint"
            }
            "key"
                if [
                    "research_report",
                    "statistics",
                    "calculation_values",
                    "causal_evidence",
                ]
                .contains(&raw.as_str()) =>
            {
                "key"
            }
            _ => return Err(Fault::INVALID),
        };
        body[key] = Value::String(raw);
    }
    Ok(body)
}

// 由 Utoipa 读取，运行时由 Fault 映射同一组错误。
#[allow(dead_code)]
#[derive(utoipa::IntoResponses)]
enum Errors {
    #[response(status = 400, description = "Invalid request or non-empty GET body")]
    Invalid(Failure),
    #[response(status = 401, description = "Missing or invalid Bearer credential")]
    Unauthorized(Failure),
    #[response(
        status = 403,
        description = "Access denied or ownership not established"
    )]
    Denied(Failure),
    #[response(status = 408, description = "Body read timed out")]
    Timeout(Failure),
    #[response(
        status = 409,
        description = "Command conflict, damaged record or mismatched publication"
    )]
    Conflict(Failure),
    #[response(status = 413, description = "Body exceeds 1 MiB")]
    Large(Failure),
    #[response(
        status = 415,
        description = "Expected uncompressed UTF-8 application/json"
    )]
    Media(Failure),
    #[response(status = 422, description = "Capability unavailable for this request")]
    Unsupported(Failure),
    #[response(
        status = 503,
        description = "Unavailable or outcome unknown. Observe the original command."
    )]
    Unavailable(Failure),
}

macro_rules! post {
    ($name:ident,$path:literal,$input:ident,$output:ident,$op:literal) => {
        pub(super) mod $name {
            use super::*;
            pub(in crate::http) const CONTRACT: mcp::Contract =
                mcp::Contract::post(stringify!($name), $op, stringify!($input), input::<$input>);
        }
        #[utoipa::path(post,path=$path,request_body=$input,
                            responses((status=200,body=$output),Errors),security(("bearer"=[])))]
        async fn $name(
            State(t): State<Transport>,
            Extension(a): Extension<Access>,
            r: Request,
        ) -> Reply {
            command::<$input>(t, a, r, $name::CONTRACT.op).await
        }
    };
}
macro_rules! get {
    ($name:ident,$path:literal,$output:ident,$op:literal,$kind:literal,$($param:literal),+)=>{
        pub(super) mod $name {
            use super::*;
            pub(in crate::http) const CONTRACT: mcp::Contract =
                mcp::Contract::get(stringify!($name), $op, $kind, &[$($param),+]);
        }
        #[utoipa::path(get,path=$path, params($(($param=String,Path)),+),
            responses((status=200,body=$output),Errors),security(("bearer"=[])))]
        async fn $name(State(t):State<Transport>,Extension(a):Extension<Access>,p:Params,r:Request)->Reply{
            query(t,a,r,p,$kind,$name::CONTRACT.op).await
        }
    }
}

post!(
    grant_factor_proposals,
    "/v1/factors/grants",
    FactorGrantRequest,
    FactorGrantReceipt,
    "grant_factor_proposals"
);
post!(
    revoke_factor_grant,
    "/v1/factors/grants/revoke",
    FactorRevocation,
    FactorRevocationReceipt,
    "revoke_factor_grant"
);
post!(
    observe_factor_grant,
    "/v1/factors/grants/lookup",
    FactorGrantLookup,
    FactorGrantState,
    "observe_factor_grant"
);
post!(
    stage_factor_proposal,
    "/v1/factors/proposals",
    StageProposal,
    ProposalReceipt,
    "stage_factor_proposal"
);
post!(
    observe_factor_proposal,
    "/v1/factors/proposals/lookup",
    FactorCommand,
    ProposalReceipt,
    "observe_factor_proposal"
);
post!(
    read_factor_bases,
    "/v1/factors/proposals/bases",
    EditSession,
    FactorEditBases,
    "read_factor_bases"
);
post!(
    review_factor_proposal,
    "/v1/factors/proposals/review",
    FactorCommand,
    FactorProposalReview,
    "review_factor_proposal"
);
post!(
    confirm_factor_proposal,
    "/v1/factors/confirmations",
    ConfirmProposal,
    FactorConfirmation,
    "confirm_factor_proposal"
);
post!(
    observe_factor_confirmation,
    "/v1/factors/confirmations/lookup",
    FactorCommand,
    FactorConfirmation,
    "observe_factor_confirmation"
);
post!(
    publish_factor,
    "/v1/factors/publications",
    PublishFactor,
    FactorPublication,
    "publish_factor"
);
post!(
    observe_factor_publication,
    "/v1/factors/publications/lookup",
    FactorPublicationLookup,
    FactorPublication,
    "observe_factor_publication"
);
post!(
    discover_runtime,
    "/v1/catalog/runtime",
    RuntimeQuery,
    RuntimeIdentity,
    "discover_runtime"
);
post!(
    list_research_blends,
    "/v1/catalog/blends",
    DirectoryQuery,
    ResearchBlendHistory,
    "list_research_blends"
);
post!(
    read_market_bars,
    "/v1/market-data/bars",
    MarketBarsQuery,
    MarketBarsPage,
    "read_market_bars"
);
post!(
    list_market_data,
    "/v1/catalog/market-data",
    MarketDirectoryQuery,
    MarketDirectory,
    "list_market_data"
);
post!(
    list_factors,
    "/v1/catalog/factors",
    DirectoryQuery,
    FactorDirectory,
    "list_factors"
);
post!(
    list_strategies,
    "/v1/catalog/strategies",
    DirectoryQuery,
    StrategyDirectory,
    "list_strategies"
);
post!(
    list_strategy_templates,
    "/v1/strategies/templates",
    StrategyTemplatesQuery,
    StrategyTemplates,
    "list_strategy_templates"
);
post!(
    strategy_from_template,
    "/v1/strategies/from-template",
    StrategyFromTemplate,
    StrategyPlan,
    "strategy_from_template"
);
post!(
    describe_strategy,
    "/v1/strategies/describe",
    StrategyTarget,
    StrategyRequirements,
    "describe_strategy"
);
post!(
    preview_strategy,
    "/v1/strategies/preview",
    StrategyPlan,
    StrategyPreview,
    "preview_strategy"
);
post!(
    save_strategy_draft,
    "/v1/strategies/drafts",
    SaveStrategyDraft,
    StrategySaved,
    "save_strategy_draft"
);
post!(
    list_strategy_drafts,
    "/v1/strategies/drafts/list",
    DirectoryQuery,
    StrategyDraftDirectory,
    "list_strategy_drafts"
);
post!(
    current_strategy_draft,
    "/v1/strategies/drafts/current",
    CurrentStrategyDraft,
    StrategyEdit,
    "current_strategy_draft"
);
post!(
    strategy_from_research,
    "/v1/strategies/from-research",
    StrategyFromResearch,
    StrategyPlan,
    "strategy_from_research"
);
post!(
    strategy_revision_history,
    "/v1/strategies/publications/history",
    StrategyHistoryQuery,
    StrategyHistory,
    "strategy_revision_history"
);
post!(
    copy_strategy_revision,
    "/v1/strategies/publications/copy",
    InspectStrategy,
    StrategyPlan,
    "copy_strategy_revision"
);
post!(
    compare_strategy_revisions,
    "/v1/strategies/publications/compare",
    StrategyRevisionPair,
    StrategyRevisionDiff,
    "compare_strategy_revisions"
);
post!(
    observe_strategy_draft,
    "/v1/strategies/drafts/lookup",
    StrategyDraftLookup,
    StrategyDraftStatus,
    "observe_strategy_draft"
);
post!(
    publish_strategy_revision,
    "/v1/strategies/publications",
    PublishStrategy,
    StrategyPublished,
    "publish_strategy_revision"
);
post!(
    observe_strategy_revision,
    "/v1/strategies/publications/lookup",
    PublishStrategy,
    StrategyPublished,
    "observe_strategy_revision"
);
post!(
    inspect_strategy,
    "/v1/strategies/inspect",
    InspectStrategy,
    StrategyInspection,
    "inspect_strategy"
);
post!(
    compare_strategy_research,
    "/v1/strategies/compare-research",
    CompareStrategyResearch,
    StrategyResearchComparison,
    "compare_strategy_research"
);
post!(
    compare_strategy_blend,
    "/v1/strategies/compare-blend",
    CompareStrategyBlend,
    StrategyBlendComparison,
    "compare_strategy_blend"
);
post!(
    inspect_factor,
    "/v1/factors/inspect",
    InspectFactor,
    FactorInspection,
    "inspect_factor"
);
post!(
    request_factor_build,
    "/v1/factors/builds",
    FactorBuildRequest,
    FactorBuildStatus,
    "request_factor_build"
);
post!(
    factor_build_status,
    "/v1/factors/builds/lookup",
    FactorBuildLookup,
    FactorBuildStatus,
    "factor_build_status"
);
post!(
    validate_factor,
    "/v1/factors/validate",
    Factor,
    Certificate,
    "observe_factor_ready"
);
post!(
    preflight_research,
    "/v1/research/preflight",
    Research,
    ResearchPreflight,
    "preflight_research"
);
post!(
    preflight_backtest,
    "/v1/backtests/preflight",
    Manual,
    BacktestPreflight,
    "preflight_backtest"
);
post!(
    prepare_research,
    "/v1/research/preparations",
    Research,
    ResearchPrepared,
    "prepare_research"
);
get!(
    research_preparation,
    "/v1/research/preparations/{preparation_command_id}",
    ResearchPreparation,
    "observe_research_preparation",
    "",
    "preparation_command_id"
);
post!(
    issue_novelty,
    "/v1/research/novelty",
    Research,
    Novelty,
    "issue_research_novelty"
);
post!(
    observe_novelty,
    "/v1/research/novelty/lookup",
    Research,
    Novelty,
    "observe_research_novelty"
);
post!(
    admit_research,
    "/v1/research",
    Research,
    Receipt,
    "admit_research"
);
post!(
    cancel_research,
    "/v1/research/cancellations",
    Cancel,
    Cancelled,
    "cancel_research"
);
get!(
    research_receipt,
    "/v1/research/submissions/{command_id}",
    Observation,
    "observe_run",
    "RESEARCH",
    "command_id"
);
get!(
    research_run,
    "/v1/research/{run_id}",
    Run,
    "read_run",
    "RESEARCH",
    "run_id"
);
get!(
    research_member,
    "/v1/research/{run_id}/publications/{fingerprint}/{key}",
    Report,
    "read_member",
    "RESEARCH",
    "run_id",
    "fingerprint",
    "key"
);
post!(
    research_analysis,
    "/v1/research/analysis",
    StudyPublication,
    ResearchAnalysis,
    "research_analysis"
);
post!(
    research_correlations,
    "/v1/research/correlations",
    ResearchCorrelationsQuery,
    ResearchCorrelations,
    "research_correlations"
);
post!(
    research_decay,
    "/v1/research/decay",
    ResearchDecayQuery,
    ResearchDecay,
    "research_decay"
);
post!(
    research_blend,
    "/v1/research/blend",
    ResearchBlendQuery,
    ResearchBlend,
    "research_blend"
);
post!(
    save_research_blend,
    "/v1/research/blends/save",
    SaveResearchBlend,
    ResearchBlendRevision,
    "save_research_blend"
);
post!(
    observe_research_blend,
    "/v1/research/blends/observe",
    ObserveResearchBlend,
    ResearchBlendRevision,
    "observe_research_blend"
);
post!(
    inspect_research_blend,
    "/v1/research/blends/inspect",
    InspectResearchBlend,
    ResearchBlendRevision,
    "inspect_research_blend"
);
post!(
    research_blend_history,
    "/v1/research/blends/history",
    ResearchBlendHistoryQuery,
    ResearchBlendHistory,
    "research_blend_history"
);
post!(
    compare_research,
    "/v1/research/compare",
    CompareResearch,
    ResearchComparison,
    "compare_research"
);
post!(
    research_history,
    "/v1/research/history",
    ResearchHistoryQuery,
    ResearchHistory,
    "research_history"
);
post!(
    prepare_backtest,
    "/v1/backtests/preparations",
    Manual,
    Preparation,
    "prepare_backtest"
);
post!(
    advance_backtest,
    "/v1/backtests/preparations/advance",
    Manual,
    Preparation,
    "advance_backtest_preparation"
);
post!(
    read_preparation,
    "/v1/backtests/preparations/lookup",
    Manual,
    Preparation,
    "read_backtest_preparation"
);
post!(
    cancel_preparation,
    "/v1/backtests/preparations/cancellations",
    CancelPreparation,
    Preparation,
    "cancel_backtest_preparation"
);
post!(
    admit_backtest,
    "/v1/backtests",
    Confirmation,
    Receipt,
    "admit_backtest"
);
post!(
    cancel_backtest,
    "/v1/backtests/cancellations",
    Cancel,
    Cancelled,
    "cancel_backtest"
);
get!(
    backtest_receipt,
    "/v1/backtests/submissions/{command_id}",
    Observation,
    "observe_run",
    "BACKTEST",
    "command_id"
);
get!(
    backtest_run,
    "/v1/backtests/{run_id}",
    Run,
    "read_run",
    "BACKTEST",
    "run_id"
);
get!(
    statistics,
    "/v1/backtests/{run_id}/publications/{fingerprint}/statistics",
    Statistics,
    "read_statistics",
    "BACKTEST",
    "run_id",
    "fingerprint"
);
post!(
    backtest_details,
    "/v1/backtests/details",
    BacktestPublication,
    BacktestDetails,
    "backtest_details"
);
post!(
    backtest_trades,
    "/v1/backtests/trades",
    BacktestTradesQuery,
    BacktestTrades,
    "backtest_trades"
);
post!(
    backtest_signals,
    "/v1/backtests/signals",
    BacktestSignalsQuery,
    BacktestSignals,
    "backtest_signals"
);
post!(
    backtest_curve,
    "/v1/backtests/curve",
    BacktestCurveQuery,
    BacktestCurve,
    "backtest_curve"
);
post!(
    compare_backtests,
    "/v1/backtests/compare",
    CompareBacktests,
    BacktestComparison,
    "compare_backtests"
);
post!(
    backtest_history,
    "/v1/backtests/history",
    BacktestHistoryQuery,
    BacktestHistory,
    "backtest_history"
);
post!(
    backtest_analysis,
    "/v1/backtests/analysis",
    BacktestAnalysisQuery,
    BacktestAnalysis,
    "backtest_analysis"
);
post!(
    backtest_comparison,
    "/v1/backtests/comparison",
    BacktestComparisonQuery,
    BacktestComparisonPage,
    "backtest_comparison"
);
post!(
    backtest_positions,
    "/v1/backtests/positions",
    BacktestPositionsQuery,
    BacktestPositions,
    "backtest_positions"
);
post!(
    backtest_daily,
    "/v1/backtests/daily",
    BacktestDailyQuery,
    BacktestDaily,
    "backtest_daily"
);
post!(
    backtest_research,
    "/v1/backtests/research",
    BacktestResearchQuery,
    BacktestResearch,
    "backtest_research"
);

pub(super) fn router() -> (Router<Transport>, OpenApi) {
    let (router, mut spec) = OpenApiRouter::new()
        .routes(routes!(grant_factor_proposals))
        .routes(routes!(revoke_factor_grant))
        .routes(routes!(observe_factor_grant))
        .routes(routes!(stage_factor_proposal))
        .routes(routes!(observe_factor_proposal))
        .routes(routes!(read_factor_bases))
        .routes(routes!(review_factor_proposal))
        .routes(routes!(confirm_factor_proposal))
        .routes(routes!(observe_factor_confirmation))
        .routes(routes!(publish_factor))
        .routes(routes!(observe_factor_publication))
        .routes(routes!(discover_runtime))
        .routes(routes!(list_research_blends))
        .routes(routes!(list_market_data))
        .routes(routes!(read_market_bars))
        .routes(routes!(inspect_factor))
        .routes(routes!(list_factors))
        .routes(routes!(list_strategies))
        .routes(routes!(inspect_strategy))
        .routes(routes!(list_strategy_templates))
        .routes(routes!(strategy_from_template))
        .routes(routes!(describe_strategy))
        .routes(routes!(preview_strategy))
        .routes(routes!(save_strategy_draft))
        .routes(routes!(list_strategy_drafts))
        .routes(routes!(current_strategy_draft))
        .routes(routes!(strategy_from_research))
        .routes(routes!(strategy_revision_history))
        .routes(routes!(copy_strategy_revision))
        .routes(routes!(compare_strategy_revisions))
        .routes(routes!(observe_strategy_draft))
        .routes(routes!(publish_strategy_revision))
        .routes(routes!(observe_strategy_revision))
        .routes(routes!(compare_strategy_research))
        .routes(routes!(compare_strategy_blend))
        .routes(routes!(validate_factor))
        .routes(routes!(request_factor_build))
        .routes(routes!(factor_build_status))
        .routes(routes!(preflight_research))
        .routes(routes!(preflight_backtest))
        .routes(routes!(prepare_research))
        .routes(routes!(research_preparation))
        .routes(routes!(issue_novelty))
        .routes(routes!(observe_novelty))
        .routes(routes!(admit_research))
        .routes(routes!(cancel_research))
        .routes(routes!(research_receipt))
        .routes(routes!(research_run))
        .routes(routes!(research_member))
        .routes(routes!(research_analysis))
        .routes(routes!(research_correlations))
        .routes(routes!(research_decay))
        .routes(routes!(research_blend))
        .routes(routes!(save_research_blend))
        .routes(routes!(observe_research_blend))
        .routes(routes!(inspect_research_blend))
        .routes(routes!(research_blend_history))
        .routes(routes!(compare_research))
        .routes(routes!(research_history))
        .routes(routes!(prepare_backtest))
        .routes(routes!(advance_backtest))
        .routes(routes!(read_preparation))
        .routes(routes!(cancel_preparation))
        .routes(routes!(admit_backtest))
        .routes(routes!(cancel_backtest))
        .routes(routes!(backtest_receipt))
        .routes(routes!(backtest_run))
        .routes(routes!(statistics))
        .routes(routes!(backtest_details))
        .routes(routes!(backtest_trades))
        .routes(routes!(backtest_curve))
        .routes(routes!(backtest_signals))
        .routes(routes!(compare_backtests))
        .routes(routes!(backtest_history))
        .routes(routes!(backtest_analysis))
        .routes(routes!(backtest_comparison))
        .routes(routes!(backtest_positions))
        .routes(routes!(backtest_daily))
        .routes(routes!(backtest_research))
        .split_for_parts();
    // IntoResponses 引用错误体，显式注册共享 DTO 使每个引用均能在文档内解析。
    spec.components
        .get_or_insert_with(Default::default)
        .schemas
        .insert(
            "Failure".into(),
            <Failure as utoipa::PartialSchema>::schema(),
        );
    spec.info = utoipa::openapi::Info::new("OnlyAlpha", "1.0.0");
    // 原字段保持显式 null。分钟扩展按模型提供，旧下一开盘请求和报告无需补字段。
    use utoipa::openapi::{
        RefOr::T,
        schema::{AdditionalProperties, OneOf, Schema},
    };
    for (name, schema) in &mut spec.components.as_mut().unwrap().schemas {
        match schema {
            T(Schema::Object(object)) if name == "RecordedSource" => {
                // 从同一 DTO 导出两种互斥的完整来源，与 recorded_parts 的精确字段一致。
                let mut choice = OneOf::new();
                for range in [false, true] {
                    let mut source = object.clone();
                    source.properties.retain(|key, _| match key.as_str() {
                        "parts" => range,
                        "integration_id"
                        | "integration_revision_fingerprint"
                        | "market_data_revision_fingerprint" => !range,
                        _ => true,
                    });
                    if let Some(T(Schema::Array(parts))) = source.properties.get_mut("parts") {
                        parts.min_items = Some(2);
                    }
                    source.required = source.properties.keys().cloned().collect();
                    choice.items.push(T(Schema::Object(source)));
                }
                *schema = T(Schema::OneOf(choice));
            }
            T(Schema::Object(object)) if !object.properties.is_empty() => {
                let optional: &[&str] = match name.as_str() {
                    "StrategyInspection" => &["blend"],
                    "BacktestSignalsQuery" => &["filter"],
                    "ConditionGroup" => &["confirm_bars", "on_change", "rearm_after_close"],
                    "ExitConditionGroup" => &["confirm_bars", "on_change"],
                    "StrategyRequirements" => &["optional_parameters"],
                    "Manual" => &["profile", "initial_cash"],
                    "Confirmation" => &["profile"],
                    "Statistics" => &[
                        "profile",
                        "closed_cycles",
                        "benchmark",
                        "maintenance_required",
                        "peak_margin",
                    ],
                    _ => &[],
                };
                object.required = object
                    .properties
                    .keys()
                    .filter(|key| !optional.contains(&key.as_str()))
                    .cloned()
                    .collect();
            }
            T(Schema::OneOf(choice)) => {
                for variant in &mut choice.items {
                    if let T(Schema::Object(object)) = variant {
                        object.additional_properties =
                            Some(Box::new(AdditionalProperties::FreeForm(false)));
                    }
                }
            }
            _ => (),
        }
    }
    spec.components
        .get_or_insert_with(Default::default)
        .add_security_scheme(
            "bearer",
            SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
        );
    (
        router
            .fallback(|| async { Fault(404, "NOT_FOUND") })
            .method_not_allowed_fallback(|| async { Fault(405, "METHOD_NOT_ALLOWED") }),
        spec,
    )
}
