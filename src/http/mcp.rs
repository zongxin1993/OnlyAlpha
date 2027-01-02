//! 复用 v1 的凭据、参数和调度。每次请求独立鉴权，RPC 的生存期不拥有 Run。
use super::{
    service::{Access, Transport},
    *,
};
use crate::admission::application::Operation;
use axum::{
    Extension, Router,
    extract::{Request, State},
    http::{Method, request::Parts},
    middleware::Next,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
        Tool, ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

type Name = &'static str;
enum Input {
    Body(Name, fn(&Value) -> Result<Value, Fault>),
    Path(Name, &'static [Name]),
}
pub(super) struct Contract {
    name: Name,
    pub(super) op: Name,
    input: Input,
}
impl Contract {
    pub(super) const fn post(
        name: Name,
        op: Name,
        schema: Name,
        decode: fn(&Value) -> Result<Value, Fault>,
    ) -> Self {
        Self {
            name,
            op,
            input: Input::Body(schema, decode),
        }
    }
    pub(super) const fn get(name: Name, op: Name, kind: Name, keys: &'static [Name]) -> Self {
        Self {
            name,
            op,
            input: Input::Path(kind, keys),
        }
    }
    fn record(&self, args: &Value) -> Result<Value, Fault> {
        match self.input {
            Input::Body(_, decode) => decode(args),
            Input::Path(kind, keys) => {
                let fields = super::decode::<BTreeMap<String, String>>(args)?;
                if fields.len() != keys.len() || !keys.iter().all(|k| fields.contains_key(*k)) {
                    return Err(Fault::INVALID);
                }
                routes::query_record(kind, fields)
            }
        }
    }
    fn tool(&self, description: Name, schemas: &Value) -> Option<Tool> {
        let mut schema = match self.input {
            Input::Body(key, _) => schemas.get(key)?.clone(),
            Input::Path(_, keys) => {
                let properties: BTreeMap<_, _> = keys
                    .iter()
                    .map(|k| (*k, json!({"type":"string"})))
                    .collect();
                json!({"type":"object","properties":properties,"required":keys,"additionalProperties":false})
            }
        };
        // SaveStrategyDraft 的两层条件组展开到操作数 oneOf 的 type 叶共 32 层。
        inline(&mut schema, schemas, 32)?;
        // MCP 工具入参需要根对象类型。带标签的枚举仍逐个分支限制字段。
        if schema.get("oneOf").is_some() {
            schema["type"] = json!("object");
        }
        let Value::Object(schema) = schema else {
            return None;
        };
        Some(
            Tool::new(self.name, description, schema).with_annotations(
                ToolAnnotations::new()
                    .read_only(
                        Operation::parse(self.op, false).is_ok()
                            || matches!(
                                self.op,
                                "observe_factor_proposal"
                                    | "read_factor_bases"
                                    | "factor_build_status"
                                    | "list_strategy_templates"
                                    | "strategy_from_template"
                                    | "describe_strategy"
                                    | "preview_strategy"
                                    | "list_strategy_drafts"
                                    | "strategy_from_research"
                                    | "strategy_revision_history"
                                    | "current_strategy_draft"
                                    | "copy_strategy_revision"
                                    | "compare_strategy_revisions"
                                    | "observe_strategy_draft"
                                    | "observe_strategy_revision"
                            ),
                    )
                    .open_world(false),
            ),
        )
    }
}

// MCP 的输入 schema 必须能脱离 OpenAPI 文档独立解析。只展开工程内的非递归类型。
fn inline(schema: &mut Value, schemas: &Value, depth: u8) -> Option<()> {
    let depth = depth.checked_sub(1)?;
    if let Some(reference) = schema.get("$ref") {
        let key = reference.as_str()?.strip_prefix("#/components/schemas/")?;
        *schema = schemas.get(key)?.clone();
        return inline(schema, schemas, depth);
    }
    match schema {
        Value::Object(map) => {
            for v in map.values_mut() {
                inline(v, schemas, depth)?
            }
        }
        Value::Array(array) => {
            for v in array {
                inline(v, schemas, depth)?
            }
        }
        _ => (),
    }
    Some(())
}

// 必须显式登记。增加 HTTP 路由不会自动向 Agent 开放。
fn catalog(schemas: &Value) -> Option<Vec<(Contract, Tool)>> {
    use routes::*;
    [
        (stage_factor_proposal::CONTRACT,"仅限提案服务凭据。按原模型事件登记一份因子提案，不确认、不发布。结果未知时按原命令查回。"),
        (observe_factor_proposal::CONTRACT,"按登记命令查询当前授权下提交的原提案指纹。"),
        (read_factor_bases::CONTRACT,"读取本服务与会话的因子编辑基线。创建或修改前保留全部四项基线。"),
        (read_market_bars::CONTRACT,"按目录用途和单段修订查看已封存的 K 线。按开盘时间升序返回 UTC 纳秒、精确价量与事实 ID。首次 cursor 传 null，每页 1 至 128 根。"),
        (discover_runtime::CONTRACT,"核对当前激活且可用的研究代际或回测代际与已签发清单。此查询不授予行情或执行权限。"),
        (list_research_blends::CONTRACT,"按组合 ID 分页查看本人当前可见的各组合最新修订。首次 cursor 传 null。"),
        (
            inspect_factor::CONTRACT,
            "查询本人已发布的精确因子版本及参数声明，预检有效参数、图指纹、预热行数及认证用例覆盖。传空 parameters 可查默认值。另用 validate_factor 核实 READY。",
        ),
        (
            list_market_data::CONTRACT,
            "按 RESEARCH 或 BACKTEST 用途分页列出当前获准的已封存行情。首次 cursor 传 null。",
        ),
        (
            list_factors::CONTRACT,
            "分页列出本人已发布的因子修订及原命令 ID。首次 cursor 传 null，使用前另行校验证书。",
        ),
        (
            list_strategies::CONTRACT,
            "分页列出本人已发布的策略修订、入口和绑定因子。首次 cursor 传 null。",
        ),
        (list_strategy_templates::CONTRACT,"按市场和标的查模板。可指定模板 ID 读取默认参数和所需因子。"),
        (strategy_from_template::CONTRACT,"用本人明确指定的因子或组合发布生成可编辑计划。仅预检，不保存或启动回测。"),
        (describe_strategy::CONTRACT, "按分钟回测入口、市场和标的查询必需的参数及因子别名。"),
        (preview_strategy::CONTRACT, "按本人因子或已保存的组合修订试装分钟策略，复核 READY、参数和预热，只返回绑定摘要，不写入。"),
        (save_strategy_draft::CONTRACT, "凭预检指纹和原发布、草稿双指纹保存本人分钟策略。首次两个预期指纹均传 null。"),
        (list_strategy_drafts::CONTRACT, "按当前授权分页列出本人保存的分钟策略草稿及发布状态。"),
        (current_strategy_draft::CONTRACT, "按策略 ID 取回当前保存命令、双指纹和可重新预检的计划。"),
        (strategy_from_research::CONTRACT, "从本人已发布的研究生成单因子、双均线、独立开平或条件策略的可编辑计划。只读，不保存或发布。"),
        (strategy_revision_history::CONTRACT, "按策略 ID 沿发布父链从新到旧列出版本、定义和可编辑状态。"),
        (copy_strategy_revision::CONTRACT, "从本人指定发布版本复制编辑计划，重新预检后另行保存。"),
        (compare_strategy_revisions::CONTRACT, "比较本人同一策略的两个指定版本，核对目标、参数、因子和组合，逐项列出条件路径和开仓规模变化。"),
        (observe_strategy_draft::CONTRACT, "按策略 ID 和原保存命令核对当前状态及冻结参数，不交付内部草稿或源码。"),
        (publish_strategy_revision::CONTRACT, "按原保存命令与草稿指纹发布不可变的回测策略修订，不启动交易。"),
        (observe_strategy_revision::CONTRACT, "使用原发布请求查回结果，结果未知时不得改用新命令重发。"),
        (
            inspect_strategy::CONTRACT,
            "查询本人已发布的精确策略版本和每个因子别名绑定的有效参数、图指纹及预热行数。",
        ),
        (
            compare_strategy_research::CONTRACT,
            "按策略的每个因子别名传入研究 Run 和固定发布指纹，核对因子版本、有效参数和计算图是否一致。",
        ),
        (
            compare_strategy_blend::CONTRACT,
            "传入本人已发布的策略版本、research_blend 的配置指纹及原成员清单，核对策略绑定和权重。仅返回差异或匹配的衔接信息，回测仍须独立准入。",
        ),
        (validate_factor::CONTRACT, "校验已确认因子的参数及证书。"),
        (factor_build_status::CONTRACT, "按本人发布的修订及参数只读查询构建状态。首次查询工件指纹传 null，查回原申请时填写原指纹。未观察到记录不代表申请失败。"),
        (request_factor_build::CONTRACT, "按指定工件申请构建本人已发布的因子和精确参数。答复丢失时用原请求调用 factor_build_status，不自动重发。"),
        (
            preflight_research::CONTRACT,
            "按完整准备请求只读核对因子 READY、行情封印、运行版本和观察窗，返回预热及分段行数。不创建准备或作业。",
        ),
        (
            preflight_backtest::CONTRACT,
            "只读核对策略版本、来源授权、市场、分钟范围和运行版本。正式准备仍需验证行情原件和回测执行。",
        ),
        (
            prepare_research::CONTRACT,
            "按冻结的行情来源和观察窗准备研究数据集。",
        ),
        (research_preparation::CONTRACT, "按原准备命令查询研究准备。"),
        (issue_novelty::CONTRACT, "为同一次研究意图记录新颖性判定。"),
        (observe_novelty::CONTRACT, "查询原研究意图的新颖性判定。"),
        (
            admit_research::CONTRACT,
            "提交已准备的研究。失联后先用 research_receipt 查原命令。",
        ),
        (
            research_receipt::CONTRACT,
            "查询原研究提交回执。未决时保留原命令身份。",
        ),
        (research_run::CONTRACT, "按 Run 查询研究状态与发布指纹。"),
        (
            research_member::CONTRACT,
            "按固定发布读取 research_report、statistics、calculation_values 或 causal_evidence。",
        ),
        (
            research_analysis::CONTRACT,
            "查询本人固定研究发布的五档远期收益、相邻分钟信号自相关和跨档比例。样本外沿用开发段边界。",
        ),
        (
            research_correlations::CONTRACT,
            "逐对核对本人 2 至 8 个不同研究 Run 的信号相关性，分开发段和样本外段返回 Pearson、Spearman、配对数及不可比原因。",
        ),
        (
            research_decay::CONTRACT,
            "传入本人 2 至 8 份不同预测周期的固定研究发布。相同因子、参数、信号、行情与分段下，按周期查看远期收益、五档收益及相关系数相对最短周期的变化。",
        ),
        (
            research_blend::CONTRACT,
            "对照本人 2 至 8 份固定研究发布及其加权组合。各成员的别名和 Run 分别唯一，权重用非零十进制文本，绝对值之和为 1。返回分段分析和配置指纹。",
        ),
        (save_research_blend::CONTRACT,"按组合父修订和原配置指纹保存本人组合的不可变版本。回执未知时凭原命令查回。"),
        (observe_research_blend::CONTRACT,"凭原保存命令 ID 核对组合修订，不重新保存。"),
        (inspect_research_blend::CONTRACT,"查看本人组合的指定修订及权重和成员发布。"),
        (research_blend_history::CONTRACT,"按组合 ID 倒序查看本人组合的修订历史。首次 cursor 传 null。"),
        (
            compare_research::CONTRACT,
            "对照本人两份固定研究发布的版本、有效参数、计算图及分段结果。不可比时保留差异原因。",
        ),
        (
            research_history::CONTRACT,
            "按因子、修订、标的、状态与观察窗口筛选本人获授权的研究历史。首次 cursor 传 null，续页保留原条件和页长。",
        ),
        (
            prepare_backtest::CONTRACT,
            "为 Binance 现货或线性永续回测创建准备。",
        ),
        (advance_backtest::CONTRACT, "推进已有回测准备。"),
        (read_preparation::CONTRACT, "按原意图读取回测准备。"),
        (
            admit_backtest::CONTRACT,
            "确认固定准备并提交回测。失联后先用 backtest_receipt 查原命令。",
        ),
        (
            backtest_receipt::CONTRACT,
            "查询原回测提交回执。未决时保留原命令身份。",
        ),
        (backtest_run::CONTRACT, "按 Run 查询回测状态与发布指纹。"),
        (
            statistics::CONTRACT,
            "按固定发布读取现货或线性永续回测统计。",
        ),
        (
            backtest_details::CONTRACT,
            "按 Run 和发布指纹查回测统计、执行模型、策略修订、参数及绑定因子。",
        ),
        (
            backtest_trades::CONTRACT,
            "按固定发布分页读取回测成交和分币种费用。首次 cursor 传 null，后续传原 next_cursor。",
        ),
        (
            backtest_signals::CONTRACT,
            "逐柱查看条件确认、仓位成本、退出线、初始风险距离、浮动 R、最大有利及不利变动、锁盈档位、浮盈回吐、时间退出进度、再入场价格条件和冷却余量、连亏档位、权益高点、回撤减仓逐档目标、达标时间与各档实际成交量、回撤清仓、日亏损与日内回撤开仓缩量的触线依据、跳档、实际限制、日内恢复确认、逐档退回、再次触发和换日恢复、日亏损和日内回撤逐档减仓与清仓的首次触线权益、目标余仓、实际成交和跨日状态、跨日回撤暂停、试探次数和已闭仓试探净盈亏、开仓调整前后的数量与预算、限价及未成交原因。可按开平方向、成交状态、退出原因、冷却、降仓、二档减仓、跳档触线、恢复和不足最小交易量筛选，全窗口汇总不随筛选变化。",
        ),
        (
            backtest_curve::CONTRACT,
            "按固定发布分页读取收盘净值、高水位和回撤。首次 cursor 传 null，后续传原 next_cursor。",
        ),
        (
            compare_backtests::CONTRACT,
            "比较固定发布的条件路径、开仓规模和因子绑定。相同输入提供首次条件、信号、持仓、浮动 R、锁盈线、浮盈回吐、时间退出、再入场等待、回撤控制、深度回撤暂停与试探、逐档回撤减仓和清仓、日内开仓缩量、日内减仓与清仓、仓位调整、分档退出及闭仓差异和右侧减左侧的结果差额。",
        ),
        (
            backtest_history::CONTRACT,
            "查询本人的回测历史，可按策略、版本、市场、状态及样本窗口筛选。未使用的条件和首次 cursor 显式传 null。",
        ),
        (
            backtest_analysis::CONTRACT,
            "分析闭仓周期、胜率、盈亏与未平仓头寸。分钟回测逐轮关联信号、成交、锁盈激活时间、浮盈回吐、时间退出与资金费。触发 R 和成交 R 按价格计算，整轮净收益倍数包含费用和资金费。首次 cursor 传 null，后续传原 next_cursor。",
        ),
        (
            backtest_comparison::CONTRACT,
            "对比 2 至 8 个不同 Run 的资金曲线和收盘风险。按请求顺序对齐收盘时间，未覆盖时刻为 null。首次 cursor 传 null。",
        ),
        (
            backtest_positions::CONTRACT,
            "分页读取每笔成交前后的持仓、变动量、所属周期及分钟回测的来源信号。首次 cursor 传 null。",
        ),
        (
            backtest_daily::CONTRACT,
            "按固定回测发布查看完整窗口及 UTC 逐日收益、持有基准和超额收益，保留不完整日与不可用项。首次 cursor 传 null。",
        ),
        (
            backtest_research::CONTRACT,
            "按因子别名传入研究发布，与固定回测核对绑定和样本，分页查看因子值、策略决策及关联成交。首次 cursor 传 null。",
        ),
    ]
    .into_iter()
    .map(|(contract, description)| {
        let tool = contract.tool(description, schemas)?;
        Some((contract, tool))
    })
    .collect()
}

#[derive(Clone)]
struct Handler {
    transport: Transport,
    tools: Arc<Vec<(Contract, Tool)>>,
}
type Delivery = Arc<OnceLock<MemoryReservation>>;
fn extension<T: Send + Sync + 'static>(ctx: &RequestContext<RoleServer>) -> Result<&T, ErrorData> {
    ctx.extensions
        .get::<Parts>()
        .and_then(|p| p.extensions.get::<T>())
        .ok_or_else(|| ErrorData::internal_error("Missing request context", None))
}
impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2025_06_18)
            .with_server_info(Implementation::new("OnlyAlpha", env!("CARGO_PKG_VERSION")))
    }
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Owned(vec![ProtocolVersion::V_2025_06_18])
    }
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if request.is_some_and(|r| r.cursor.is_some()) {
            return Err(ErrorData::invalid_params("Unknown cursor", None));
        }
        let access = extension::<Access>(&context)?;
        Ok(ListToolsResult::with_all_items(
            self.tools
                .iter()
                .filter(|(c, _)| access.check(c.op).is_ok())
                .map(|(_, tool)| tool.clone())
                .collect(),
        ))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let access = extension::<Access>(&context)?;
        let delivery = extension::<Delivery>(&context)?;
        let (c, _) = self
            .tools
            .iter()
            .find(|(c, _)| c.name == request.name)
            .ok_or_else(|| ErrorData::invalid_params("Unknown tool", None))?;
        let args = Value::Object(request.arguments.unwrap_or_default());
        let result = async {
            access.check(c.op)?;
            let record = c.record(&args)?;
            self.transport.invoke(access.clone(), c.op, record).await
        }
        .await;
        Ok(match result {
            Ok(Payload(bytes, _)) if !fits_text(&bytes) => {
                CallToolResult::error(vec![ContentBlock::text(
                    json!({"code":"BUDGET_EXCEEDED"}).to_string(),
                )])
            }
            Ok(Payload(bytes, hold)) => {
                if let Some(hold) = hold {
                    delivery
                        .set(hold)
                        .map_err(|_| ErrorData::internal_error("Duplicate reply", None))?;
                }
                let text = String::from_utf8(bytes)
                    .map_err(|_| ErrorData::internal_error("Invalid reply", None))?;
                CallToolResult::success(vec![ContentBlock::text(text)])
            }
            Err(error) => {
                let mut body = json!({"code":error.1});
                if error.1 == Fault::UNKNOWN.1 && args.get("command_id").is_some() {
                    body["command_id"] = args["command_id"].clone();
                }
                CallToolResult::error(vec![ContentBlock::text(body.to_string())])
            }
        }
        .into())
    }
}

// 与 rmcp 客户端的缺省 JSON 接收上限一致。请求 ID 最多占一份输入，另留协议字段空间。
const MAX_RESPONSE: usize = 16 << 20;
const TEXT_BUDGET: usize = MAX_RESPONSE - MAX_INPUT - 4096;

fn fits_text(bytes: &[u8]) -> bool {
    // 已编码的单行 JSON 只需再次转义引号和反斜线。
    bytes.len() <= TEXT_BUDGET
        && bytes.len() + bytes.iter().filter(|&&b| matches!(b, b'"' | b'\\')).count() <= TEXT_BUDGET
}

const VERSION: &str = "mcp-protocol-version";
const SESSION: &str = "mcp-session-id";

fn envelope(v: &Value, version: Option<&header::HeaderValue>) -> Result<(), Fault> {
    let method = v["method"].as_str().ok_or(Fault::INVALID)?;
    if v.as_object()
        .ok_or(Fault::INVALID)?
        .keys()
        .any(|k| !matches!(k.as_str(), "jsonrpc" | "id" | "method" | "params"))
        || v["jsonrpc"] != "2.0"
        || v.get("id")
            .is_some_and(|id| !id.is_string() && !id.is_i64())
        || v["params"]["_meta"]
            .get("io.modelcontextprotocol/protocolVersion")
            .is_some()
        || method == "server/discover"
        || (method != "initialize" && version.is_none())
        || version.is_some_and(|h| h != ProtocolVersion::V_2025_06_18.as_str())
    {
        return Err(Fault::INVALID);
    }
    if method == "tools/call" {
        let params = v["params"].as_object().ok_or(Fault::INVALID)?;
        if v.get("id").is_none()
            || params
                .keys()
                .any(|k| !matches!(k.as_str(), "name" | "arguments" | "_meta"))
            || params
                .get("arguments")
                .is_some_and(|args| !args.is_object())
        {
            return Err(Fault::INVALID);
        }
    }
    Ok(())
}

// 报告预算保留到协议编码完毕且传输层释放最后一个字节引用。
struct Frame {
    bytes: Bytes,
    _delivery: Delivery,
}
impl AsRef<[u8]> for Frame {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Clone)]
struct Gate {
    transport: Transport,
    slots: Arc<tokio::sync::Semaphore>,
    default_port: Option<(header::HeaderValue, header::HeaderValue)>,
}

async fn guard(
    State(gate): State<Gate>,
    Extension(grant): Extension<Access>,
    req: Request,
    next: Next,
) -> Result<Response, Fault> {
    if !grant.mcp {
        return Err(Fault::DENIED);
    }
    if req.method() != Method::POST {
        return Err(Fault(405, "METHOD_NOT_ALLOWED"));
    }
    let headers = req.headers();
    if [VERSION, SESSION, "host"]
        .iter()
        .any(|h| headers.get_all(*h).iter().count() > 1)
    {
        return Err(Fault::INVALID);
    }
    if headers.contains_key(SESSION) {
        return Err(Fault(404, "SESSION_EXPIRED"));
    }
    routes::media(&req)?;
    let slot = gate
        .slots
        .try_acquire_owned()
        .map_err(|_| Fault::UNAVAILABLE)?;
    let permit = gate.transport.read_slot()?;
    let (mut parts, body) = req.into_parts();
    parts.headers.remove(header::AUTHORIZATION);
    // HTTP 客户端可省略默认端口。仅补全当前监听地址，避免 rmcp 的无端口规则放行任意端口。
    if let Some((bare, full)) = gate.default_port
        && let Some(host) = parts.headers.get_mut(header::HOST)
        && *host == bare
    {
        *host = full;
    }
    let bytes = routes::raw(Request::new(body), MAX_INPUT).await?;
    // rmcp 内部也会 spawn 任务并同步编解码。隔离整条调用，避免大报文占用控制心跳线程。
    // 断开只结束本次协议等待。调用已入宿主队列后，写入与恢复均由宿主负责。
    let (_connected, closed) = tokio::sync::oneshot::channel::<()>();
    tokio::task::spawn_blocking(move || {
        let _permits = (slot, permit);
        let record = parse_record(&bytes, MAX_INPUT).map_err(|_| Fault::INVALID)?;
        envelope(&record, parts.headers.get(VERSION))?;
        drop(record);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|_| Fault::UNAVAILABLE)?;
        runtime.block_on(async {
            tokio::select! {
                biased;
                _=closed=>Err(Fault::UNAVAILABLE),
                result=respond(parts,bytes,next)=>result,
            }
        })
    })
    .await
    .map_err(|_| Fault::UNKNOWN)?
}

async fn respond(mut parts: Parts, bytes: Bytes, next: Next) -> Result<Response, Fault> {
    let delivery = Delivery::default();
    parts.extensions.insert(delivery.clone());
    let response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    let (mut head, body) = response.into_parts();
    head.headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    let bytes = axum::body::to_bytes(body, MAX_RESPONSE)
        .await
        .map_err(|_| Fault::INTEGRITY)?;
    Ok(Response::from_parts(
        head,
        Body::from(Bytes::from_owner(Frame {
            bytes,
            _delivery: delivery,
        })),
    ))
}

pub(super) fn mount(
    router: Router<Transport>,
    transport: Transport,
    address: SocketAddr,
    spec: &utoipa::openapi::OpenApi,
) -> std::io::Result<Router<Transport>> {
    let tools = spec
        .to_json()
        .ok()
        .and_then(|s| parse_record(s.as_bytes(), 2 << 20).ok())
        .and_then(|v| catalog(&v["components"]["schemas"]))
        .ok_or_else(|| std::io::Error::other("MCP 工具契约无效。"))?;
    let handler = Handler {
        transport: transport.clone(),
        tools: Arc::new(tools),
    };
    let authority = address.to_string();
    let default_port = if let Some(bare) = authority.strip_suffix(":80") {
        Some((
            header::HeaderValue::from_str(bare).map_err(std::io::Error::other)?,
            header::HeaderValue::from_str(&authority).map_err(std::io::Error::other)?,
        ))
    } else {
        None
    };
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .enforce_origin_validation()
            .with_allowed_hosts([authority])
            .with_max_request_body_bytes(MAX_INPUT),
    );
    // MCP 最多占用八个共用输入槽中的四个，保留 HTTP 查询和业务取消的入口。
    let gate = Gate {
        transport,
        slots: Arc::new(tokio::sync::Semaphore::new(4)),
        default_port,
    };
    let mcp = Router::<Transport>::new()
        .route_service("/mcp", service)
        .route_layer(axum::middleware::from_fn_with_state(gate, guard));
    Ok(router.merge(mcp))
}
