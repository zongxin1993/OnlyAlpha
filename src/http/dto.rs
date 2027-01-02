//! HTTP v1 只接受公开字段。时间、序号和精确数值在传输层使用十进制文本。
use super::{Fault, MAX_INPUT, validate_id, validate_pin};
use onlyalpha_json::{Value, json, parse_record};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::ToSchema;

macro_rules! record {
    ($(#[$meta:meta])* $name:ident { $($(#[$field:meta])* $key:ident:$ty:ty),* $(,)? })=>{
        $(#[$meta])*
        #[derive(Serialize, Deserialize, ToSchema)]
        #[serde(deny_unknown_fields)]
        pub(super) struct $name { $($(#[$field])* pub $key:$ty,)* }
    };
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum Market {
    BinanceSpot,
    BinanceUsdm,
}

record!(Failure { code: String });
// 人工授权与提案服务分别认证。公开正文不接受调用者身份或明文凭据。
record!(FactorGrantRequest {
    command_id: String,
    grant_id: String,
    service_subject: String,
    credential_sha256: String,
    #[schema(minimum = 1, maximum = 100)]
    proposal_limit: u32,
    expires_at_unix_ms: String,
});
record!(FactorRevocation {
    command_id: String,
    grant_id: String
});
record!(FactorCommand { command_id: String });
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum GrantAction {
    Grant,
    Revoke,
}
record!(FactorGrantLookup {
    command_id: String,
    action: GrantAction
});
record!(FactorGrantReceipt {
    command_id: String,
    grant_id: String,
    grant_fingerprint: String
});
record!(FactorRevocationReceipt {
    command_id: String,
    grant_id: String
});
record!(FactorGrantState {
    command_id: String,
    grant_id: String,
    grant_fingerprint: String,
    revoked: bool
});
record!(EditSession { session_id: String });
record!(FactorEditBases {
    factor_id:String, expected_proposal_fingerprint:Option<String>,
    expected_revision_fingerprint:Option<String>,expected_draft_fingerprint:Option<String>,
    expected_display_fingerprint:Option<String>,
});
record!(ProposalOrigin {
    session_id: String,
    event_fingerprint: String,
    result_fingerprint: String,
    workflow_fingerprint: String,
    model_revision: String,
});
record!(FactorCandidate {
    asset_name: String,
    source_text: String,
    name: String,
    purpose: String,
    hypothesis: String,
});
record!(StageProposal {
    command_id:String,origin:ProposalOrigin,candidate:FactorCandidate,
    expected_proposal_fingerprint:Option<String>,expected_revision_fingerprint:Option<String>,
    expected_draft_fingerprint:Option<String>,expected_display_fingerprint:Option<String>,
});
record!(ProposalReceipt {
    command_id: String,
    proposal_fingerprint: String
});
record!(FactorProposalReview {
    command_id:String, proposal_fingerprint:String, service_subject:String,
    factor_id:String, origin:ProposalOrigin,candidate:FactorCandidate,source_sha256:String,
    canonical_expression:String,expression_fingerprint:String,allowed_inputs:Vec<String>,
    draft_fingerprint:String,bases:FactorEditBases,current_bases:FactorEditBases,
});
record!(ConfirmProposal {
    command_id: String,
    proposal_fingerprint: String
});
record!(FactorConfirmation {
    command_id: String,
    factor_id: String,
    proposal_fingerprint: String,
    draft_fingerprint: String,
    display_fingerprint: String
});
record!(PublishFactor {
    command_id: String,
    confirmation_command_id: String,
    factor_id: String,
    proposal_fingerprint: String,
    draft_fingerprint: String,
    display_fingerprint: String,
});
record!(FactorPublicationLookup {
    command_id: String,
    confirmation_command_id: String
});
record!(FactorPublication {
    command_id:String,confirmation_command_id:String,factor_id:String,proposal_fingerprint:String,
    revision_fingerprint:String,parent_revision_fingerprint:Option<String>,source_sha256:String,
});

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(
    tag = "purpose",
    rename_all = "SCREAMING_SNAKE_CASE",
    deny_unknown_fields
)]
pub(super) enum RuntimeQuery {
    Research {},
    Backtest { market: Market, profile: String },
}
record!(RuntimeIdentity {runtime_generation_fingerprint:String,release_manifest_fingerprint:Option<String>});

impl Input for RuntimeQuery {
    fn record(self) -> Result<Value, Fault> {
        if let Self::Backtest { market, profile } = &self {
            market.select(Some(profile))?;
        }
        Ok(json!(self))
    }
}
impl Input for EditSession {
    fn record(self) -> Result<Value, Fault> {
        validate_id(&self.session_id)?;
        Ok(json!(self))
    }
}
impl Input for StageProposal {
    fn record(self) -> Result<Value, Fault> {
        validate_id(&self.command_id)?;
        validate_id(&self.origin.session_id)?;
        for field in [
            &self.origin.event_fingerprint,
            &self.origin.result_fingerprint,
            &self.origin.workflow_fingerprint,
            &self.origin.model_revision,
        ] {
            validate_pin(field)?;
        }
        for field in [
            &self.expected_proposal_fingerprint,
            &self.expected_revision_fingerprint,
            &self.expected_draft_fingerprint,
            &self.expected_display_fingerprint,
        ]
        .into_iter()
        .flatten()
        {
            validate_pin(field)?;
        }
        Ok(json!(self))
    }
}

macro_rules! author_input {
    ($name:ident, [$($id:ident),*], [$($pin:ident),*]) => {
        impl Input for $name {
            fn record(self) -> Result<Value,Fault> {
                validate_id(&self.command_id)?;
                $(validate_id(&self.$id)?;)*
                $(validate_pin(&self.$pin)?;)*
                Ok(json!(self))
            }
        }
    }
}
author_input!(FactorCommand, [], []);
impl Input for FactorGrantRequest {
    fn record(self) -> Result<Value, Fault> {
        validate_id(&self.command_id)?;
        validate_id(&self.grant_id)?;
        validate_pin(&self.credential_sha256)?;
        if !(1..=100).contains(&self.proposal_limit) {
            return Err(Fault::INVALID);
        }
        Ok(json!(self))
    }
}
author_input!(FactorGrantLookup, [], []);
author_input!(FactorRevocation, [grant_id], []);
author_input!(ConfirmProposal, [], [proposal_fingerprint]);
author_input!(
    PublishFactor,
    [confirmation_command_id],
    [proposal_fingerprint, draft_fingerprint, display_fingerprint]
);
author_input!(FactorPublicationLookup, [confirmation_command_id], []);

record!(DirectoryQuery {
    #[schema(minimum = 1, maximum = 32)]
    limit: u32,
    /// 首次传 null。后续原样传回同一目录、主体和页大小的 next_cursor。
    #[schema(pattern = "^[0-9a-f]{64}[.][0-9a-f]{64}$")]
    cursor: Option<String>,
});

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum MarketPurpose {
    Research,
    Backtest,
}
record!(MarketBarsQuery {
    purpose: MarketPurpose,
    /// 研究取 source_revision_fingerprint，回测取 source.market_data_revision_fingerprint。
    revision_fingerprint:String,
    #[schema(minimum=1,maximum=128)]
    limit:u32,
    /// 首次显式传 null，后续原样使用上一页返回的游标。
    #[schema(pattern="^[1-9][0-9]*[.][0-9a-f]{64}$")]
    cursor:Option<String>,
});
impl Input for MarketBarsQuery {
    fn record(self) -> Result<Value, Fault> {
        validate_pin(&self.revision_fingerprint)?;
        let body = json!(self);
        crate::admission::offset_page_arguments(&body).map_err(|_| Fault::INVALID)?;
        Ok(body)
    }
}
record!(MarketBar {
    fact_id: String,
    open_ns: String,
    close_ns: String,
    open: String,
    high: String,
    low: String,
    close: String,
    volume: String,
});
record!(MarketBarsPage {
    purpose:MarketPurpose,revision_fingerprint:String,instrument_id:String,
    offset:String,total:String,next_cursor:Option<String>,items:Vec<MarketBar>,
});

record!(MarketDirectoryQuery {
    purpose: MarketPurpose,
    #[schema(minimum = 1, maximum = 32)]
    limit: u32,
    /// 游标同时固定行情用途。变更用途需从 null 开始。
    #[schema(pattern = "^[0-9a-f]{64}[.][0-9a-f]{64}$")]
    cursor: Option<String>,
});

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(
    tag = "purpose",
    rename_all = "SCREAMING_SNAKE_CASE",
    deny_unknown_fields
)]
pub(super) enum MarketDirectoryItem {
    Research {
        source_revision_fingerprint: String,
        source_scope: SourceScope,
    },
    Backtest {
        market: Market,
        source: RecordedSource,
    },
}
record!(MarketDirectory {
    items: Vec<MarketDirectoryItem>,
    next_cursor: Option<String>,
});
record!(FactorDirectoryItem {
    factor_id: String,
    asset_name: String,
    factor_revision_fingerprint: String,
    factor_confirmation_command_id: String,
    factor_publication_command_id: String,
    source_sha256: String,
});
record!(FactorDirectory {
    items: Vec<FactorDirectoryItem>,
    next_cursor: Option<String>,
});
record!(StrategyFactor {
    alias: String,
    factor_id: String,
    factor_revision_fingerprint: String,
});
record!(StrategyDirectoryItem {
    strategy_id: String,
    strategy_revision_fingerprint: String,
    entry_point: String,
    factor_revisions: Vec<StrategyFactor>,
});
record!(StrategyDirectory {
    items: Vec<StrategyDirectoryItem>,
    next_cursor: Option<String>,
});
record!(InspectStrategy {
    strategy_id: String,
    strategy_revision_fingerprint: String,
});
record!(StrategyTemplatesQuery {market:Market,instrument_id:String,template_id:Option<String>});
record!(TemplateFactor {asset:String, period:Option<u32>});
record!(StrategyTemplate {
    template_id:String,title:String,target:StrategyTarget,strategy_parameters:BTreeMap<String,TradeParameter>,
    factors:BTreeMap<String,TemplateFactor>,requires_saved_blend:bool
});
record!(StrategyTemplates {items:Vec<StrategyTemplate>});
record!(TemplateBinding {
    factor_confirmation_command_id: String,
    factor_publication_command_id: String
});
record!(StrategyFromTemplate {
    market:Market,instrument_id:String,template_id:String,factors:BTreeMap<String,TemplateBinding>,
    blend:Option<InspectResearchBlend>
});
record!(StrategyTarget {
    entry_point: String,
    market: Market,
    instrument_id: String,
});
record!(StrategyRequirements {
    entry_point:String, required_parameters:BTreeMap<String,String>,
    factor_aliases:Vec<String>, requires_saved_blend:bool,
    /// 两个相对价格参数同时替代 buy_limit 与 sell_limit，单位为有符号基点。
    relative_limit_parameters:BTreeMap<String,String>,
    /// 分钟订单和持仓管理参数可独立指定。单因子可选方向，组合的开平阈值及方向须整组给出。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    optional_parameters:Option<BTreeMap<String,String>>,
});
record!(StrategyPlan {
    target:StrategyTarget,
    /// 数量、限价、信号阈值用 decimal，开平仓纳秒、方向和订单管理参数用 integer。条件策略用 conditions 分别指定 entry 和 exit。权重从组合原版本取得。
    strategy_parameters:BTreeMap<String,TradeParameter>,
    /// 双均线给 fast 和 slow，独立开平给 entry_signal 和 exit_signal，定时策略给 close，单因子给 signal，条件策略绑定规则引用的全部别名，组合传空对象。
    factors:BTreeMap<String,Factor>,
    blend:Option<InspectResearchBlend>,
});
record!(StrategyPreview {
    preview_fingerprint:String, definition_fingerprint:String, warmup_rows:u32,
    factors:Vec<StrategyFactorBinding>, strategy_parameters:BTreeMap<String,TradeParameter>,
});
record!(SaveStrategyDraft {
    command_id:String, strategy_id:String,
    expected_revision_fingerprint:Option<String>, expected_draft_fingerprint:Option<String>,
    preview_fingerprint:String, plan:StrategyPlan,
});
record!(StrategySaved {
    strategy_id: String,
    draft_fingerprint: String
});
record!(StrategyDraftDirectory { items:Vec<StrategyDraftStatus>, next_cursor:Option<String> });
record!(CurrentStrategyDraft {
    strategy_id: String
});
record!(StrategyEdit {
    status: StrategyDraftStatus,
    plan: StrategyPlan
});
record!(StrategyHistoryQuery {
    strategy_id:String,
    #[schema(minimum=1,maximum=32)]
    limit:u32,
    cursor:Option<String>,
});
record!(StrategyHistoryEntry{
    strategy_id:String, strategy_revision_fingerprint:String, parent_revision_fingerprint:Option<String>,
    entry_point:String, definition_fingerprint:String,editable:bool,blend:Option<InspectResearchBlend>,
});
record!(StrategyHistory{items:Vec<StrategyHistoryEntry>,next_cursor:Option<String>});
record!(StrategyRevisionPair {
    strategy_id: String,
    left_revision_fingerprint: String,
    right_revision_fingerprint: String
});
record!(RuleChange {path:String,left:Option<String>,right:Option<String>});
record!(ConfigurationChanges {
    conditions:Vec<RuleChange>,management:Vec<RuleChange>,size_changed:bool,left_size:Option<TradeParameter>,right_size:Option<TradeParameter>,
});
record!(StrategyRevisionDiff { configuration_changes:ConfigurationChanges,target_changed:bool, blend_changed:bool, changed_parameters:Vec<String>,changed_factors:Vec<String>,left:StrategyPlan,right:StrategyPlan });
record!(StrategyDraftLookup {
    strategy_id: String,
    command_id: String
});
record!(StrategyDraftStatus {
    strategy_id:String, command_id:String, draft_fingerprint:String,
    current_revision_fingerprint:Option<String>, current_draft_fingerprint:String,
    is_current_draft:bool, is_unpublished_current_draft:bool,
    entry_point:String, definition_fingerprint:String, strategy_parameters:BTreeMap<String,TradeParameter>,
    factor_revisions:Vec<StrategyFactor>, blend:Option<InspectResearchBlend>,
});
record!(PublishStrategy {
    command_id: String,
    strategy_id: String,
    save_command_id: String,
    draft_fingerprint: String,
});
record!(StrategyPublished {
    strategy_id: String,
    strategy_revision_fingerprint: String,
    definition_fingerprint: String,
});
record!(StrategyFactorBinding {
    alias: String,
    factor_id: String,
    factor_revision_fingerprint: String,
    /// 策略发布时绑定的有效参数，保留精确数值的 JSON 文本。
    effective_parameters_json: String,
    parameters_fingerprint: String,
    graph_fingerprint: String,
    expression_sha256: String,
    warmup_rows: u32,
});
record!(StrategyBlendBinding {
    blend_id:String,
    blend_revision_fingerprint:String,
    configuration_fingerprint:String,
    weights:BTreeMap<String,String>,
});
record!(StrategyInspection {
    /// 仅组合策略返回冻结的配置修订和按别名排列的精确权重。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    blend:Option<StrategyBlendBinding>,
    strategy_id: String,
    strategy_revision_fingerprint: String,
    parent_revision_fingerprint: Option<String>,
    entry_point: String,
    definition_fingerprint: String,
    factors: Vec<StrategyFactorBinding>,
});
record!(ResearchPublication {
    alias: String,
    run_id: String,
    publication_fingerprint: String,
});
record!(StrategyFromResearch {
    target:StrategyTarget,
    strategy_parameters:BTreeMap<String,TradeParameter>,
    research:Vec<ResearchPublication>,
});
record!(CompareStrategyResearch {
    strategy_id: String,
    strategy_revision_fingerprint: String,
    /// 每个绑定别名恰好提供一次，顺序不限。
    #[schema(min_items = 1, max_items = 8)]
    research: Vec<ResearchPublication>,
});
record!(StrategyFactorComparison {
    alias: String,
    run_id: String,
    publication_fingerprint: String,
    same_factor: bool,
    same_parameters: bool,
    same_graph: bool,
});
record!(StrategyResearchComparison {
    strategy_id: String,
    strategy_revision_fingerprint: String,
    all_matched: bool,
    comparisons: Vec<StrategyFactorComparison>,
});
record!(CompareStrategyBlend {
    strategy_id: String,
    strategy_revision_fingerprint: String,
    /// research_blend 返回的原配置指纹。
    #[schema(pattern = "^[0-9a-f]{64}$")]
    configuration_fingerprint: String,
    /// 使用原组合的别名、固定发布和权重。
    #[schema(min_items = 2, max_items = 8)]
    components: Vec<BlendComponent>,
});
record!(BlendHandoff {
    strategy_id: String,
    strategy_revision_fingerprint: String,
    research: Vec<ResearchPublication>,
});
record!(StrategyBlendComparison {
    configuration_fingerprint: String,
    strategy_id: String,
    strategy_revision_fingerprint: String,
    entry_point: String,
    all_matched: bool,
    differences: Vec<String>,
    comparisons: Vec<StrategyFactorComparison>,
    /// 仅匹配时返回。回测仍需独立准备与准入。
    handoff: Option<BlendHandoff>,
});
record!(Factor {
    factor_confirmation_command_id:String, factor_publication_command_id:String,
    parameters:BTreeMap<String, Parameter>,
});
record!(FactorBuildRequest {
    factor: Factor,
    factor_revision_fingerprint: String,
    /// 从构建查询取得的工件指纹，升级后不得沿用原请求在新环境发起构建。
    builder_artifact_fingerprint: String,
});
record!(FactorBuildLookup {
    factor: Factor,
    factor_revision_fingerprint: String,
    /// 首次发现传 null，查回原操作时传原工件指纹。
    builder_artifact_fingerprint: Option<String>,
});
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum BuildPhase {
    NotObserved,
    Building,
    Ready,
    Failed,
}
record!(FactorBuildStatus {
    state: BuildPhase,
    factor_revision_fingerprint: String,
    builder_artifact_fingerprint: String,
    requested_parameters_fingerprint: String,
    parameters_fingerprint: String,
    failure_code: Option<String>,
    certificate: Option<Certificate>,
});
record!(InspectFactor {
    factor_id:String, factor_revision_fingerprint:String, parameters:BTreeMap<String,Parameter>,
});
record!(FactorInspection {
    factor:FactorDirectoryItem,
    parent_revision_fingerprint:Option<String>,
    /// 声明中的参数类型、默认值及范围，保留精确数值的 JSON 文本。
    parameter_declarations_json:String,
    /// 按原声明应用本次覆盖后的有效参数，不代表 READY 认证。
    effective_parameters_json:String,
    parameters_fingerprint:String, graph_fingerprint:String, warmup_rows:u32,
    /// 当前构建规则能否为此参数绑定选择数值认证用例。仍须单独验证 READY。
    certification_supported:bool,
});
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Parameter {
    Integer(String),
    Decimal(String),
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum TradeParameter {
    Number(Parameter),
    Notional {
        notional: String,
    },
    EquityBps {
        equity_bps: String,
    },
    RiskBps {
        risk_bps: String,
    },
    Conditions {
        entry: ConditionGroup,
        exit: ExitConditionGroup,
    },
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ConditionOperand {
    Factor(String),
    Previous(String),
    Decimal(String),
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum ConditionOp {
    Gt,
    Ge,
    Lt,
    Le,
    CrossAbove,
    CrossBelow,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum ConditionMode {
    All,
    Any,
}
record!(ConditionClause {
    left: ConditionOperand,
    op: ConditionOp,
    right: ConditionOperand
});
record!(ConditionSubgroup {mode:ConditionMode,items:Vec<ConditionClause>});
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum ConditionItem {
    Clause(ConditionClause),
    Subgroup(ConditionSubgroup),
}
record!(ExitConditionGroup {
    mode:ConditionMode,items:Vec<ConditionItem>,
    #[serde(skip_serializing_if="Option::is_none")]
    #[schema(nullable=false,minimum=1)]
    confirm_bars:Option<u32>,
    #[serde(skip_serializing_if="Option::is_none")]
    #[schema(nullable=false)]
    on_change:Option<bool>,
});
record!(ConditionGroup {
    mode:ConditionMode,items:Vec<ConditionItem>,
    #[serde(skip_serializing_if="Option::is_none")]
    #[schema(nullable=false,minimum=1)]
    confirm_bars:Option<u32>,
    #[serde(skip_serializing_if="Option::is_none")]
    #[schema(nullable=false)]
    on_change:Option<bool>,
    #[serde(skip_serializing_if="Option::is_none")]
    #[schema(nullable=false)]
    rearm_after_close:Option<bool>,
});
record!(Certificate {
    factor_id: String,
    factor_revision_fingerprint: String,
    source_sha256: String,
    /// 策略定义的输入绑定摘要。参数化资产包含来源和有效参数的身份。
    expression_sha256: String,
    program_fingerprint: String,
    parameters_fingerprint: String,
    certificate_fingerprint: String,
    proof_fingerprint: String,
    requested_parameters_fingerprint: String,
    builder_artifact_fingerprint: String,
    interface_fingerprint: String,
});
record!(Sampling {
    expected_block_length: u32,
    replicates: u32,
    confidence_bps: u32,
    seed: String,
});
record!(SourceScope {
    source_id: String,
    market: String,
    instrument_id: String,
    data_version: String,
    bar_type: String,
    /// UTC 纳秒。Bar 开盘时间包含起点，事件时间不含起点。
    start_ns: String,
    /// UTC 纳秒。Bar 开盘时间不含终点，事件时间包含终点。
    end_ns: String,
    /// 冻结的原始构造身份，取自该行情修订的规范 JSON 文本。
    bar_construction_json: String,
});
record!(ResearchSource {
    source_revision_fingerprint: String,
    source_scope: SourceScope,
});
record!(Research {
    command_id:String,preparation_command_id:String,
    factor_confirmation_command_id:String,factor_publication_command_id:String,
    parameters:BTreeMap<String,Parameter>,
    /// 按 UTC 顺序提供相邻的原修订。单段也要传数组。
    #[schema(min_items = 1)]
    sources:Vec<ResearchSource>,
    /// 观察窗 UTC 纳秒，包含起点。
    observations_start_ns:String,
    /// 观察窗 UTC 纳秒，不含终点。
    observations_end_ns:String,
    forecast_bars:u32,sampling:Sampling,runtime_generation_fingerprint:String,
});
record!(ResearchPreflight {
    factor_revision_fingerprint: String,
    graph_fingerprint: String,
    source_count: u32,
    warmup_rows: u32,
    input_rows: u32,
    observation_rows: u32,
    development_rows: u32,
    out_of_sample_rows: u32,
    forecast_bars: u32,
});
record!(BacktestPreflight {
    profile: String,
    instrument_id: String,
    entry_point: String,
    definition_fingerprint: String,
    bar_count: String,
    warmup_rows: u32,
});
record!(ResearchPrepared {
    dataset_snapshot_fingerprint: String,
    dataset_axis_fingerprint: String,
});
record!(ResearchPreparation {
    preparation_command_id:String,command_id:String,state:String,phase:String,
    revision:String,accepted_at:String,accepted_fingerprint:String,
    dataset_snapshot_fingerprint:Option<String>,
});
record!(StudyPublication {
    run_id: String,
    publication_fingerprint: String,
});
record!(StudyInfo {
    run_id: String,
    publication_fingerprint: String,
    factor_id: String,
    factor_revision_fingerprint: String,
    parameters_fingerprint: String,
    graph_fingerprint: String,
    instrument_id: String,
    start_ns: String,
    end_ns: String,
    warmup_rows: String,
    horizon_bars: String,
});
record!(PointView {
    status: String,
    /// 样本不足或方差为零时保留状态，数值为 null。
    decimal_value: Option<String>,
});
record!(SignalBucket {
    level: String,
    signal_count: String,
    complete_pairs: String,
    mean_return: Option<String>,
});
// 两类报告共用分层与稳定性字段，均保持扁平对象并拒绝未声明的字段。
macro_rules! signal_sample {
    ($name:ident { $($extra:tt)* }) => {
        record!($name {
            role: String,
            start_ns: String,
            end_ns: String,
            signal_count: String,
            missing_signals: String,
            boundary_exclusions: String,
            missing_targets: String,
            adjacent_pairs: String,
            transitions: String,
            autocorrelation: PointView,
            transition_rate: Option<String>,
            /// 最高档平均远期收益减最低档平均远期收益。
            spread: Option<String>,
            #[schema(min_items = 5, max_items = 5)]
            buckets: Vec<SignalBucket>,
            $($extra)*
        });
    };
}
signal_sample!(SignalSample {});
signal_sample!(BlendSample {
    complete_pairs: String,
    mean_return: Option<String>,
    pearson: PointView,
    spearman: PointView,
});
record!(ResearchAnalysis {
    method: String,
    publication: StudyInfo,
    /// 仅用开发样本确定四个边界，允许重复。开发段没有有效信号时返回空数组。
    #[schema(max_items = 4)]
    boundaries: Vec<String>,
    #[schema(min_items = 2, max_items = 2)]
    samples: Vec<SignalSample>,
});
record!(BlendComponent {
    #[schema(pattern = "^[a-zA-Z_][a-zA-Z0-9_]{0,31}$")]
    alias: String,
    run_id: String,
    publication_fingerprint: String,
    /// 非零十进制文本，最多 18 位小数，无加号或末尾零。
    #[schema(pattern = "^-?0[.][0-9]{0,17}[1-9]$")]
    weight: String,
});
record!(ResearchBlendQuery {
    /// 别名和 Run 各自唯一，权重绝对值之和必须为 1。
    #[schema(min_items = 2, max_items = 8)]
    components: Vec<BlendComponent>,
});
record!(SaveResearchBlend {
    command_id:String,
    blend_id:String,
    /// 首次保存传 null，后续指定当前头版指纹。
    expected_revision_fingerprint:Option<String>,
    configuration_fingerprint:String,
    #[schema(min_items = 2, max_items = 8)]
    components: Vec<BlendComponent>,
});
record!(ObserveResearchBlend { command_id: String });
record!(InspectResearchBlend {
    blend_id: String,
    revision_fingerprint: String
});
record!(ResearchBlendHistoryQuery {
    blend_id:String,
    #[schema(minimum = 1, maximum = 32)]
    limit:u32,
    #[schema(pattern = "^[0-9a-f]{64}[.][0-9a-f]{64}$")]
    cursor:Option<String>,
});
record!(SavedBlendComponent {
    alias: String,
    weight: String,
    publication: StudyInfo
});
record!(ResearchBlendRevision {
    command_id:String,
    blend_id:String,
    revision_fingerprint:String,
    parent_revision_fingerprint:Option<String>,
    configuration_fingerprint:String,
    market:String,
    instrument_id:String,
    #[schema(min_items = 2, max_items = 8)]
    components:Vec<SavedBlendComponent>,
});
record!(ResearchBlendHistory {items:Vec<ResearchBlendRevision>, next_cursor:Option<String>});
record!(BlendSeries {
    #[schema(max_items = 4)]
    boundaries: Vec<String>,
    #[schema(min_items = 2, max_items = 2)]
    samples: Vec<BlendSample>,
});
record!(BlendComponentAnalysis {
    alias: String,
    weight: String,
    publication: StudyInfo,
    analysis: BlendSeries,
});
record!(ResearchBlend {
    method: String,
    configuration_fingerprint: String,
    combination: BlendSeries,
    #[schema(min_items = 2, max_items = 8)]
    components: Vec<BlendComponentAnalysis>,
});
macro_rules! study_group_query {
    ($name:ident) => {
        record!($name {
            /// 每个 Run 只出现一次，按原发布核对有效信号。
            #[schema(min_items = 2, max_items = 8)]
            runs: Vec<StudyPublication>,
        });
    };
}
study_group_query!(ResearchCorrelationsQuery);
study_group_query!(ResearchDecayQuery);
record!(StudyCorrelationSample {
    role: String,
    start_ns: Option<String>,
    end_ns: Option<String>,
    common_rows: String,
    complete_pairs: String,
    pearson: PointView,
    spearman: PointView,
});
record!(StudyCorrelationPair {
    left_run_id: String,
    right_run_id: String,
    input_differences: Vec<String>,
    /// 标的、窗口或行情修订不同，保留差异原因，样本列表为空。
    samples: Vec<StudyCorrelationSample>,
});
record!(ResearchCorrelations {
    method: String,
    #[schema(min_items = 2, max_items = 8)]
    publications: Vec<StudyInfo>,
    #[schema(min_items = 1, max_items = 28)]
    pairs: Vec<StudyCorrelationPair>,
});
record!(StudyInterval {
    /// 原发布的置信区间状态。未给出区间时保留具体原因。
    status: String,
    lower: Option<String>,
    upper: Option<String>,
    undefined_replicates: Option<String>,
});
record!(StudyEstimate {
    point: PointView,
    interval: StudyInterval,
});
record!(OutcomeChange {
    pearson: Option<String>,
    spearman: Option<String>,
    mean_return: Option<String>,
    spread: Option<String>,
});
record!(OutcomeSample {
    role: String,
    start_ns: String,
    end_ns: String,
    complete_pairs: String,
    boundary_exclusions: String,
    mean_return: Option<String>,
    spread: Option<String>,
    #[schema(min_items = 5, max_items = 5)]
    buckets: Vec<SignalBucket>,
    pearson: StudyEstimate,
    spearman: StudyEstimate,
    /// 同一分段相对基准的变化。基准自身和不可比的结果为 null。
    change: Option<OutcomeChange>,
});
record!(StudyOutcome {
    publication: StudyInfo,
    confidence_bps: String,
    expected_block_length: String,
    replicates: String,
    #[schema(max_items = 4)]
    boundaries: Vec<String>,
    #[schema(min_items = 2, max_items = 2)]
    samples: Vec<OutcomeSample>,
});
record!(ResearchDecay {
    method: String,
    /// 最短预测周期对应的 Run。
    baseline_run_id: String,
    /// 按预测周期升序排列。每个区间仅适用于原研究的预注册比较族。
    #[schema(min_items = 2, max_items = 8)]
    horizons: Vec<StudyOutcome>,
});
record!(CompareResearch {
    left: StudyPublication,
    right: StudyPublication,
});
record!(ResearchComparison {
    method: String,
    left: StudyOutcome,
    right: StudyOutcome,
    left_effective_parameters_json: String,
    right_effective_parameters_json: String,
    changed_parameters: Vec<String>,
    definition_differences: Vec<String>,
    input_differences: Vec<String>,
    comparable: bool,
});
record!(ResearchHistoryQuery {
    factor_id: Option<String>,
    factor_revision_fingerprint: Option<String>,
    instrument_id: Option<String>,
    #[schema(pattern = "^(QUEUED|RUNNING|CANCEL_REQUESTED|COMPLETED|FAILED|CANCELLED)$")]
    state: Option<String>,
    /// 按去除预热后的观察段与查询窗口相交筛选。起点包含，终点不包含，单位为 UTC 纳秒。
    start_ns: Option<String>,
    end_ns: Option<String>,
    #[schema(minimum = 1, maximum = 32)]
    limit: u32,
    /// 首次传 null，后续沿用原过滤条件及页长。
    #[schema(pattern = "^[0-9a-f]{64}[.][0-9a-f]{64}$")]
    cursor: Option<String>,
});
record!(ResearchHistoryItem {
    run: Run,
    factor_id: String,
    factor_revision_fingerprint: String,
    parameters_fingerprint: String,
    instrument_id: String,
    start_ns: String,
    end_ns: String,
    horizon_bars: String,
    /// UTC 入队时间，采用 RFC 3339 格式。
    queued_at: String,
});
record!(ResearchHistory {
    items: Vec<ResearchHistoryItem>,
    next_cursor: Option<String>,
});
record!(Novelty {
    decision_group_fingerprint: String,
    decision_fingerprint: String,
    outcome: String,
});
record!(RevisionCut {
    integration_id: String,
    integration_revision_fingerprint: String,
    market_data_revision_fingerprint: String,
    start_ns: String,
    end_ns: String,
});
record!(RecordedSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    integration_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    integration_revision_fingerprint: Option<String>,
    expected_type_id: String,
    source_id: String,
    environment: String,
    instrument_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    market_data_revision_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    parts:Option<Vec<RevisionCut>>,
    /// UTC 纳秒，包含起点。
    start_ns: String,
    /// UTC 纳秒，不含终点。
    end_ns: String,
});
record!(Manual {
    preparation_command_id: String,
    command_id: String,
    market: Market,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    profile: Option<String>,
    strategy_id: String,
    strategy_revision_fingerprint: String,
    source: RecordedSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    initial_cash:Option<String>,
    release_manifest_fingerprint: String,
    expected_active_generation: String,
});
record!(Preparation {
    preparation_command_id:String,state:String,preparation_fingerprint:Option<String>,
    run_id:Option<String>,
});
record!(Confirmation {
    market: Market,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    profile: Option<String>,
    preparation_command_id: String,
    command_id: String,
    preparation_fingerprint: String,
});
record!(CancelPreparation {
    preparation_command_id: String,
    command_id: String,
    cancellation_command_id: String,
});
record!(Cancel { command_id: String });
record!(Cancelled {
    command_id: String,
    cancellation_recorded: bool
});
record!(Receipt {
    command_id: String,
    run_id: String,
    specification_fingerprint: String,
    accepted_at: String,
});
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(
    tag = "state",
    rename_all = "SCREAMING_SNAKE_CASE",
    deny_unknown_fields
)]
pub(super) enum Observation {
    Accepted { receipt: Receipt },
    NotAccepted { observed_at_unix_ms: String },
    Unresolved,
}
record!(Run {
    kind:String,run_id:String,revision:String,state:String,terminal:bool,cancel_requested:bool,
    attempt_id:Option<String>,attempt_number:Option<String>,attempt_state:Option<String>,
    publication_fingerprint:Option<String>,
});
record!(Report {
    run_id: String,
    kind: String,
    publication_fingerprint: String,
    attempt_id: String,
    key: String,
    /// 该固定发布的已核验 JSON 原文字节，按 UTF-8 字符串交付。
    content: String,
});
record!(Statistics {
    schema_version:u32,run_id:String,attempt_id:String,publication_fingerprint:String,
    specification_fingerprint:String,strategy_revision_fingerprint:String,
    market_data_revision_fingerprint:String,release_manifest_fingerprint:String,
    market:Market,instrument_id:String,start_ns:String,end_ns:String,bar_count:String,
    currency:String,trade_count:String,initial_cash:String,final_cash:String,
    initial_equity:String,final_equity:String,net_pnl:String,maximum_drawdown:String,
    fees:BTreeMap<String,String>,funding:String,margin:String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    profile:Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    closed_cycles:Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    peak_margin:Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    maintenance_required:Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    benchmark:Option<BTreeMap<String,String>>,
});
record!(BacktestPublication {
    run_id: String,
    publication_fingerprint: String,
});
record!(BacktestDetails {
    statistics: Statistics,
    profile: String,
    runtime_generation_fingerprint: String,
    strategy: StrategyInspection,
    strategy_parameters: BTreeMap<String,TradeParameter>,
});
record!(BacktestTrade {
    sequence: String,
    transaction: String,
    trade_id: String,
    order_id: String,
    side: String,
    quantity: String,
    price: String,
    liquidity_side: String,
    event_ns: String,
    applied_ns: String,
    fees: BTreeMap<String, String>,
});
record!(BacktestCurvePoint {
    timestamp_ns: String,
    account_sequence: String,
    execution_prefix: String,
    nav: String,
    high_water_mark: String,
    drawdown: Option<String>,
});
macro_rules! report_page_query {
    ($query:ident) => {
        record!($query {
            run_id: String,
            publication_fingerprint: String,
            #[schema(minimum = 1, maximum = 128)]
            limit: u32,
            /// 首次显式传 null。后续原样传回该发布、查询和页长对应的 next_cursor。
            #[schema(pattern = "^[1-9][0-9]*[.][0-9a-f]{64}$")]
            cursor: Option<String>,
        });
    };
}
macro_rules! report_page {
    ($query:ident, $page:ident, $row:ident) => {
        report_page_query!($query);
        record!($page {
            run_id: String,
            publication_fingerprint: String,
            attempt_id: String,
            market: Market,
            instrument_id: String,
            currency: String,
            total: String,
            offset: String,
            next_cursor: Option<String>,
            items: Vec<$row>,
        });
    };
}
report_page!(BacktestTradesQuery, BacktestTrades, BacktestTrade);
report_page!(BacktestCurveQuery, BacktestCurve, BacktestCurvePoint);
record!(OrderLifecycle{
    submitted_ns:String,accepted_ns:String,
    /// 信号之后第一根可参与撮合的完整分钟柱的收盘时间。窗口内无机会时为空。
    first_eligible_close_ns:Option<String>,waiting_bars:String,
    cancel_requested_ns:Option<String>,terminal_ns:String,terminal_reason:String,
    /// 已开仓或对应减仓的持仓周期，未成交的开仓不分配编号。
    cycle:Option<String>,exit_reason:Option<String>,
});
record!(ClauseEvidence {
    clause:ConditionClause,left_value:Option<String>,right_value:Option<String>,
    previous_left:Option<String>,previous_right:Option<String>,matched:Option<bool>,
});
record!(SubgroupEvidence {mode:ConditionMode,matched:Option<bool>,items:Vec<ClauseEvidence>});
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum ItemEvidence {
    Clause(ClauseEvidence),
    Subgroup(SubgroupEvidence),
}
record!(GroupEvidence {mode:ConditionMode,matched:Option<bool>,items:Vec<ItemEvidence>,confirmed_bars:u32,required_bars:u32,triggered:Option<bool>});
record!(ConditionEvidence {entry:GroupEvidence,exit:GroupEvidence,waiting_for_reset:bool,no_signal_reason:Option<String>});
record!(DailyExit {
    reason: String,
    trigger_ns: String,
    trigger_equity: String,
    basis_equity: String,
    threshold_bps: i64,
    pending_buy: bool,
    carried: bool,
});
record!(DailyReductionStep {
    reason:String, stage:u64, trigger_ns:String, basis_equity:String, trigger_equity:String,
    threshold_bps:i64, cumulative_close_bps:i64, target_quantity:Option<String>,
    jumped:bool, carried:bool, reached_ns:Option<String>, filled_ns:Option<String>, filled_quantity:Option<String>,
});
record!(DailyReduction {
    basis_quantity:Option<String>,pending_buy:bool,stages:Vec<DailyReductionStep>,
});
record!(EntryControl{
    daily_reduction:Option<DailyReduction>,
    daily_exit:Option<DailyExit>,
    daily_entries:String,day_open_equity:String,day_high_equity:String,
    consecutive_losses:String,loss_cooldown_remaining:String,
    active_rules:Vec<String>,started_rules:Vec<String>,ended_rules:Vec<String>,
    paused_since_ns:Option<String>,resumed:bool,blocked:bool,cancel_requested:bool,
});
record!(PartialExitStage {
    stage:u64,trigger_price:String,cumulative_close_bps:String,filled_ns:Option<String>,
});
record!(PartialExitState {
    initial_quantity:String,reduced_quantity:String,stages:Vec<PartialExitStage>,
});
record!(RiskProgress {
    initial_risk_distance: String,
    current_r: String,
    max_favorable_r: String,
    max_adverse_r: String,
    giveback_r: String,
    giveback_rate: Option<String>,
});
record!(ProfitLockState {
    stage: u8,
    stop: String,
    first_activated_ns: Option<String>,
    second_activated_ns: Option<String>,
});
record!(ProgressCheck {
    stage:u8,check_bars:String,min_r_milli:String,reached_ns:Option<String>,remaining_bars:Option<String>,
});
record!(StagnationState {
    bars:String,trigger_r_milli:Option<String>,after_partial:Option<u8>,
    started_ns:Option<String>,elapsed_bars:Option<String>,remaining_bars:Option<String>,
});
record!(PartialDeadline {
    stage:u8,bars:String,started_ns:Option<String>,remaining_bars:Option<String>,
});
record!(TimeExitState {
    held_bars:u64,max_holding_remaining:Option<String>,last_high_ns:Option<String>,
    progress:Vec<ProgressCheck>,stagnation:Option<StagnationState>,partial:Vec<PartialDeadline>,due_reason:Option<String>,
});
record!(ReentryState {
    exit_reason:String,exit_ns:String,exit_price:String,cooldown_bars:String,cooldown_remaining:String,
    rearm:bool,fresh_confirm:bool,recovery_price:Option<String>,pullback_price:Option<String>,
    required_bars:String,confirmed_bars:String,price_confirmed_ns:Option<String>,
    blocked_reason:Option<String>,released_ns:Option<String>,
});
record!(DailySizeHit {
    stage: u64,
    trigger_ns: String,
    basis_equity: String,
    trigger_equity: String,
    threshold_bps: i64,
    size_bps: i64,
    jumped: bool,
    binding: bool,
    retriggered: bool,
    restore_bps: Option<i64>,
    required_bars: Option<String>,
    confirmed_bars: String,
});
record!(DailySizeRecovery {
    from_stage: u64,
    to_stage: u64,
    trigger_ns: String,
    basis_equity: String,
    equity: String,
    restore_bps: i64,
    confirmed_bars: String,
});
record!(DailySize {
    loss_recovery:Option<DailySizeRecovery>,drawdown_recovery:Option<DailySizeRecovery>,
    loss:Option<DailySizeHit>,drawdown:Option<DailySizeHit>,restored:bool,
});
record!(SizeControl {
    daily:Option<DailySize>,
    loss_stage:u64,consecutive_losses:String,exit_reason:Option<String>,
    exit_bps:Option<i64>,loss_bps:Option<i64>,effective_bps:i64,source:Option<String>,
    restored:bool,restored_ns:Option<String>,reduced:bool,below_minimum:bool,minimum_reason:Option<String>,
    original_budget:Option<String>,adjusted_budget:Option<String>,
    original_quantity:Option<String>,adjusted_quantity:Option<String>,
});
record!(DrawdownPause {
    phase:String, paused_ns:String, pause_equity:String, remaining_bars:String,
    probe_count:String, probe_size_bps:Option<i64>, probe_binding:bool,
    probe_opened_ns:Option<String>, probe_closed_ns:Option<String>, probe_pnl:Option<String>,
    repaused_ns:Option<String>, resumed_ns:Option<String>,
});
record!(DrawdownReductionStep {
    stage:u64, trigger_ns:String, target_quantity:Option<String>, reached_ns:Option<String>,
    filled_ns:Option<String>, filled_quantity:Option<String>,
});
record!(DrawdownPosition {
    stage:Option<u64>, jumped:bool, stages:Vec<DrawdownReductionStep>,
    reduce_trigger_ns:Option<String>, exit_trigger_ns:Option<String>,
    basis_quantity:Option<String>, target_quantity:Option<String>, reached_ns:Option<String>,
    filled_ns:Option<String>, filled_quantity:Option<String>,
});
record!(DrawdownControl {
    high_water_mark:String, high_ns:String, new_high:bool, underwater_bars:String,
    drawdown:String, stage:u64, size_bps:Option<i64>, restore_bps:Option<i64>,
    confirmed_bars:String, required_bars:String, reduced:bool, restored:bool,
    reduced_ns:Option<String>, restored_ns:Option<String>,
    pause:Option<DrawdownPause>,
    position:Option<DrawdownPosition>,
});
record!(PositionManagement{
    size_control:Option<SizeControl>,
    drawdown_control:Option<DrawdownControl>,
    reentry:Option<ReentryState>,
    time_exit:Option<TimeExitState>,
    profit_lock:Option<ProfitLockState>,
    risk_progress:Option<RiskProgress>,
    partial_exit:Option<PartialExitState>,
    entry_control:Option<EntryControl>,
    equity:String,close:String,position_quantity:String,average_cost:Option<String>,held_bars:Option<u64>,
    peak_close:Option<String>,stop_loss:Option<String>,take_profit:Option<String>,trailing_stop:Option<String>,
    cooldown_remaining:String,target_notional:Option<String>,
    entry_atr:Option<String>,breakeven_stop:Option<String>,effective_stop:Option<String>,risk_budget:Option<String>,
    max_position_bps:Option<String>,planned_stop:Option<String>,planned_risk:Option<String>,
});
record!(BacktestSignalRow {
    management:Option<PositionManagement>,
    conditions:Option<ConditionEvidence>,
    /// 仅已受理的分钟限价单有值。
    lifecycle:Option<OrderLifecycle>,
    timestamp_ns:String,
    factors:BTreeMap<String,Option<String>>,
    reason:String,
    target_quantity:Option<String>,
    action:Option<String>,
    order_id:Option<String>,
    order_status:Option<String>,
    /// 下单或待撮合的原数量。没有方向时为空。
    order_quantity:Option<String>,
    /// 仅限价单有值。
    limit_price:Option<String>,
    /// 从信号收盘至实际成交入账的纳秒数。未成交时为空。
    wait_ns:Option<String>,
    /// 成交时为空。无委托时结合策略 reason 读取，其余取已核对的委托终态。
    unfilled_reason:Option<String>,
    trades:Vec<BacktestTrade>,
});
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum SignalFilter {
    All,
    Open,
    Close,
    Filled,
    Unfilled,
    NoOrder,
    Cancelled,
    Expired,
    Rejected,
    PendingTimeout,
    ReverseEntry,
    TakeProfit,
    StopLoss,
    TrailingStop,
    BreakevenStop,
    ProfitLock,
    ProfitGiveback,
    ProgressTimeout,
    ProfitStagnation,
    PartialTimeout,
    ReentryBlocked,
    ReentryReleased,
    DailyLossSize,
    DailyDrawdownSize,
    DailySizeJump,
    DailySizeActive,
    DailySizeRestored,
    DailySizeConfirming,
    DailyLossSizeRecovered,
    DailyDrawdownSizeRecovered,
    DailySizeRetriggered,
    SizeReduced,
    SizeRestored,
    SizeBelowMinimum,
    DrawdownReduced,
    DrawdownRestored,
    DrawdownActive,
    EquityNewHigh,
    DrawdownPaused,
    DrawdownProbe,
    DrawdownRepaused,
    DrawdownResumed,
    DrawdownReduce,
    SecondDrawdownReduce,
    DrawdownReduceJump,
    DrawdownExit,
    DailyLossReduce,
    DailyDrawdownReduce,
    SecondDailyReduce,
    DailyReduceJump,
    DailyReduceBelowMinimum,
    DailyLossExit,
    DailyDrawdownExit,
    DrawdownBelowMinimum,
    Cooldown,
    MaxHolding,
    SignalExit,
    EntryRisk,
    EntryBlocked,
    EntryResumed,
    PartialTakeProfit,
    SecondPartialTakeProfit,
    PartialExitCancel,
}
record!(BacktestSignalsQuery{
    run_id:String,publication_fingerprint:String,
    #[schema(minimum=1,maximum=128)]
    limit:u32,
    #[schema(pattern="^[1-9][0-9]*[.][0-9a-f]{64}$")]
    cursor:Option<String>,
    /// 缺省 ALL。OPEN 和 CLOSE 按方向筛选，UNFILLED 只含已触发但未成交的信号。
    #[serde(skip_serializing_if="Option::is_none")]
    #[schema(nullable=false)]
    filter:Option<SignalFilter>,
});
record!(SignalSummary{
    bar_count:String, trigger_count:String, no_order_count:String,
    open_count:String, close_count:String, order_count:String, filled_count:String, expired_count:String,
    /// 两项比率均以实际委托数为分母，没有委托时为空。
    fill_rate:Option<String>, expiry_rate:Option<String>,
    unfilled_reasons:BTreeMap<String,String>,
});
record!(BacktestSignals{
    run_id:String,publication_fingerprint:String,attempt_id:String,market:Market,instrument_id:String,currency:String,
    total:String,offset:String,next_cursor:Option<String>,items:Vec<BacktestSignalRow>,
    /// 发布全窗口的汇总，筛选条件只改变 total 和分页结果。
    summary:SignalSummary,
});
record!(CompareBacktests {
    left: BacktestPublication,
    right: BacktestPublication,
});
record!(BacktestDifferences {
    final_equity: String,
    net_pnl: String,
    maximum_drawdown: String,
    trade_count: String,
    fees: BTreeMap<String, String>,
    funding: Option<String>,
});
record!(SignalDecision{
    factors:BTreeMap<String,Option<String>>,reason:String,target_quantity:Option<String>,action:Option<String>,
    order_quantity:Option<String>,limit_price:Option<String>,conditions:Option<ConditionEvidence>,
});
record!(SignalDifference {
    left: SignalDecision,
    right: SignalDecision
});
record!(ConditionDifference{left:Option<ConditionEvidence>,right:Option<ConditionEvidence>});
record!(PositionDifference {
    applied_ns: String,
    left: String,
    right: String
});
record!(RoundSummary {
    opened_ns: String,
    closed_ns: String,
    quantity: String,
    fees: String,
    net_pnl: String,
    fill_count: String
});
record!(RoundDifference{cycle:String,left:Option<RoundSummary>,right:Option<RoundSummary>});
record!(BacktestDivergence{
    entry_control_ns:Option<String>,daily_exit_ns:Option<String>,daily_reduction_ns:Option<String>,daily_size_ns:Option<String>,partial_exit_ns:Option<String>,risk_progress_ns:Option<String>,
    sizing_ns:Option<String>,protection_ns:Option<String>,time_exit_ns:Option<String>,
    reentry_ns:Option<String>,
    size_control_ns:Option<String>,
    drawdown_control_ns:Option<String>,
    drawdown_pause_ns:Option<String>,
    drawdown_probe_ns:Option<String>,
    drawdown_position_ns:Option<String>,
    condition_ns:Option<String>,condition:Option<ConditionDifference>,
    position:Option<PositionDifference>,cycle:Option<RoundDifference>,
    signal:Option<SignalDifference>,
    signal_ns:Option<String>,order_ns:Option<String>,terminal_ns:Option<String>,trade_ns:Option<String>,position_ns:Option<String>,fee_ns:Option<String>,nav_ns:Option<String>,
});
record!(RiskOutcomes{
    closed_count:String,loss_count:String,risk_count:String,pnl_after_funding:String,average_r:Option<String>,worst_loss:String,excess_loss:Option<String>,
});
record!(ExitRisk {
    reason: String,
    outcomes: RiskOutcomes
});
record!(EntryControlTotals {
    pauses: String,
    paused_bars: String,
    resumptions: String,
    blocked_entries: String,
    cancel_requests: String,
});
record!(StrategyRisk{overall:RiskOutcomes,max_consecutive_losses:String,by_exit:Vec<ExitRisk>,entry_control:EntryControlTotals,partial_exit_count:String});
record!(BacktestComparison {
    left_risk:Option<StrategyRisk>,right_risk:Option<StrategyRisk>,
    configuration_changes:ConfigurationChanges,
    /// 同输入时按原始事件时间分别给出首个差异。各项相同则该项为空。
    first_divergence:Option<BacktestDivergence>,
    left: BacktestDetails,
    right: BacktestDetails,
    same_inputs: bool,
    input_differences: Vec<String>,
    same_strategy_revision: bool,
    changed_strategy_parameters: Vec<String>,
    changed_factor_bindings: Vec<String>,
    /// 仅同输入时提供，按右侧减左侧计算。
    differences: Option<BacktestDifferences>,
});
record!(BacktestHistoryQuery {
    strategy_id: Option<String>,
    strategy_revision_fingerprint: Option<String>,
    market: Option<Market>,
    #[schema(pattern = "^(QUEUED|RUNNING|CANCEL_REQUESTED|COMPLETED|FAILED|CANCELLED)$")]
    state: Option<String>,
    /// 按回测样本与查询窗口相交筛选。起点包含，终点不包含，单位为 UTC 纳秒。
    start_ns: Option<String>,
    end_ns: Option<String>,
    #[schema(minimum = 1, maximum = 32)]
    limit: u32,
    /// 首次传 null，后续沿用原过滤条件及页长。
    #[schema(pattern = "^[0-9a-f]{64}[.][0-9a-f]{64}$")]
    cursor: Option<String>,
});
record!(BacktestHistoryItem {
    run: Run,
    strategy_id: String,
    strategy_revision_fingerprint: String,
    market: Market,
    profile: String,
    instrument_id: String,
    start_ns: String,
    end_ns: String,
    /// UTC 入队时间，采用 RFC 3339 格式。
    queued_at: String,
});
record!(BacktestHistory {
    items: Vec<BacktestHistoryItem>,
    next_cursor: Option<String>,
});
report_page_query!(BacktestAnalysisQuery);
record!(RoundRisk{
    time_exit:Option<TimeExitState>,
    profit_lock:Option<ProfitLockState>,
    risk_progress:Option<RiskProgress>,
    entry_atr:Option<String>,risk_budget:Option<String>,planned_stop:Option<String>,planned_risk:Option<String>,
    initial_stop:Option<String>,effective_stop:Option<String>,breakeven_stop:Option<String>,trailing_stop:Option<String>,
    breakeven_activated_ns:Option<String>,trailing_activated_ns:Option<String>,risk_multiple:Option<String>,excess_loss:Option<String>,
});
record!(OpenRoundDetail{entry:TradeLeg,partial_exits:Vec<TradeLeg>,average_cost:String,last_close:Option<String>,floating_pnl:Option<String>,held_bars:Option<u64>,risk:RoundRisk});
record!(BacktestOpenPosition {
    detail:Option<OpenRoundDetail>,
    opened_ns: String,
    quantity: String,
    fees: String,
});
record!(TradeSignal{signal_ns:String,reason:String,conditions:Option<ConditionEvidence>});
record!(TradeLeg {
    signal: TradeSignal,
    trade: BacktestTrade,
    time_trigger_ns: Option<String>,
    trigger_price: Option<String>,
    trigger_r: Option<String>,
    fill_r: Option<String>,
    amount: String
});
record!(CycleAttribution{
    risk:RoundRisk,
    entry:TradeLeg,partial_exits:Vec<TradeLeg>,exit:TradeLeg,max_float_pnl:String,min_float_pnl:String,
    funding:Option<String>,pnl_after_funding:String,return_rate:String,
});
record!(BacktestCycle {
    attribution:Option<CycleAttribution>,
    cycle: String,
    opened_ns: String,
    closed_ns: String,
    holding_ns: String,
    quantity: String,
    gross_pnl: String,
    fees: String,
    net_pnl: String,
    fill_count: String,
});
record!(BacktestAnalysis {
    statistics: Statistics,
    offset: String,
    next_cursor: Option<String>,
    closed_count: String,
    winning: String,
    losing: String,
    break_even: String,
    win_rate: Option<String>,
    profit_factor: Option<String>,
    payoff_ratio: Option<String>,
    expectancy: Option<String>,
    gross_pnl: String,
    net_pnl: String,
    fees: String,
    open_position: Option<BacktestOpenPosition>,
    items: Vec<BacktestCycle>,
});
record!(BacktestComparisonQuery {
    /// 每个 Run 只出现一次。第一项作为输入差异的对照基准。
    #[schema(min_items = 2, max_items = 8)]
    runs: Vec<BacktestPublication>,
    #[schema(minimum = 1, maximum = 128)]
    limit: u32,
    /// 首次传 null。续页须保留发布引用、顺序及页长。
    #[schema(pattern = "^[1-9][0-9]*[.][0-9a-f]{64}$")]
    cursor: Option<String>,
});
record!(BacktestSeries {
    details: BacktestDetails,
    input_differences: Vec<String>,
    total_return: Option<String>,
    lowest_close_nav: String,
    worst_close_drawdown: Option<String>,
    underwater_closes: String,
    longest_underwater_closes: String,
});
record!(BacktestComparisonRow {
    timestamp_ns: String,
    /// 按请求顺序排列。该 Run 未覆盖本时刻时保留 null。
    #[schema(min_items = 2, max_items = 8)]
    points: Vec<Option<BacktestCurvePoint>>,
});
record!(BacktestComparisonPage {
    same_inputs: bool,
    /// 按请求顺序返回各 Run 全窗口的详情和收盘风险指标。
    #[schema(min_items = 2, max_items = 8)]
    series: Vec<BacktestSeries>,
    offset: String,
    total: String,
    next_cursor: Option<String>,
    items: Vec<BacktestComparisonRow>,
});
report_page_query!(BacktestPositionsQuery);
record!(BacktestPositionChange {
    source_signal:Option<TradeSignal>,
    trade: BacktestTrade,
    before_quantity: String,
    after_quantity: String,
    change: String,
    cycle: String,
});
record!(BacktestPositions {
    statistics: Statistics,
    offset: String,
    total: String,
    next_cursor: Option<String>,
    items: Vec<BacktestPositionChange>,
});
report_page_query!(BacktestDailyQuery);
record!(BacktestPeriod {
    start_ns: String,
    end_ns: String,
    bar_count: String,
    partial_day: bool,
    initial_equity: String,
    final_equity: String,
    net_pnl: String,
    return_rate: Option<String>,
    benchmark_initial_equity: Option<String>,
    benchmark_final_equity: Option<String>,
    benchmark_return: Option<String>,
    excess_return: Option<String>,
});
record!(BacktestDaily {
    statistics: Statistics,
    benchmark_kind: String,
    /// 固定发布的完整样本，翻页不改变汇总。
    summary: BacktestPeriod,
    offset: String,
    total: String,
    next_cursor: Option<String>,
    items: Vec<BacktestPeriod>,
});
record!(BacktestResearchQuery {
    run_id: String,
    publication_fingerprint: String,
    /// 每个策略因子别名恰好对应一个固定研究发布。
    #[schema(min_items = 1, max_items = 8)]
    research: Vec<ResearchPublication>,
    #[schema(minimum = 1, maximum = 128)]
    limit: u32,
    /// 首次显式传 null，续页沿用同一组回测与研究发布及页长。
    #[schema(pattern = "^[1-9][0-9]*[.][0-9a-f]{64}$")]
    cursor: Option<String>,
});
record!(BacktestResearchSample {
    role: String,
    start_ns: String,
    end_ns: String,
    complete_pairs: String,
    pearson_status: String,
    pearson: Option<String>,
    spearman_status: String,
    spearman: Option<String>,
});
record!(BacktestResearchComparison {
    alias: String,
    run_id: String,
    publication_fingerprint: String,
    instrument_id: String,
    start_ns: String,
    end_ns: String,
    warmup_rows: String,
    horizon_bars: String,
    same_factor: bool,
    same_parameters: bool,
    same_graph: bool,
    same_instrument: bool,
    same_window: bool,
    same_sources: bool,
    samples: Vec<BacktestResearchSample>,
});
record!(BacktestFactorPoint {
    alias: String,
    backtest_value: Option<String>,
    research_value: Option<String>,
    same_value: Option<bool>,
});
record!(BacktestSignal {
    timestamp_ns: String,
    reason: String,
    target_quantity: Option<String>,
    action: Option<String>,
    order_id: Option<String>,
    order_status: Option<String>,
    trades: Vec<BacktestTrade>,
    factors: Vec<BacktestFactorPoint>,
});
record!(BacktestResearch {
    details: BacktestDetails,
    all_matched: bool,
    comparisons: Vec<BacktestResearchComparison>,
    offset: String,
    total: String,
    next_cursor: Option<String>,
    items: Vec<BacktestSignal>,
});

pub(super) fn canonical_i64(raw: &str) -> Result<i64, Fault> {
    raw.parse::<i64>()
        .ok()
        .filter(|n| n.to_string() == raw)
        .ok_or(Fault::INVALID)
}

fn parameters(p: BTreeMap<String, Parameter>) -> Result<Value, Fault> {
    let mut out = json!({});
    for (name, value) in p {
        out[&name] = match value {
            Parameter::Integer(text) => json!(
                text.parse::<u64>()
                    .ok()
                    .filter(|n| n.to_string() == text)
                    .ok_or(Fault::INVALID)?
            ),
            Parameter::Decimal(text) => Value::String(text),
        };
    }
    Ok(out)
}

pub(super) trait Input: serde::de::DeserializeOwned + Serialize {
    fn record(self) -> Result<Value, Fault>;
}
macro_rules! report_input {
    ($query:ident, $op:literal) => {
        report_input!($query, $op, validate_report_query);
    };
    ($query:ident, $op:literal, $validate:ident) => {
        impl Input for $query {
            fn record(self) -> Result<Value, Fault> {
                let body = json!(self);
                crate::admission::$validate($op, &body).map_err(|_| Fault::INVALID)?;
                Ok(body)
            }
        }
    };
}
report_input!(StudyPublication, "research_analysis");
report_input!(ResearchCorrelationsQuery, "research_correlations");
report_input!(ResearchDecayQuery, "research_decay");
report_input!(ResearchBlendQuery, "research_blend");
report_input!(
    SaveResearchBlend,
    "save_research_blend",
    validate_blend_query
);
report_input!(
    ObserveResearchBlend,
    "observe_research_blend",
    validate_blend_query
);
report_input!(
    InspectResearchBlend,
    "inspect_research_blend",
    validate_blend_query
);
report_input!(
    ResearchBlendHistoryQuery,
    "research_blend_history",
    validate_blend_query
);
report_input!(CompareStrategyBlend, "compare_strategy_blend");
report_input!(CompareResearch, "compare_research");
report_input!(ResearchHistoryQuery, "research_history");
report_input!(BacktestPublication, "backtest_details");
report_input!(BacktestTradesQuery, "backtest_trades");
report_input!(BacktestCurveQuery, "backtest_curve");
report_input!(BacktestSignalsQuery, "backtest_signals");
report_input!(CompareBacktests, "compare_backtests");
report_input!(BacktestHistoryQuery, "backtest_history");
report_input!(BacktestAnalysisQuery, "backtest_analysis");
report_input!(BacktestComparisonQuery, "backtest_comparison");
report_input!(BacktestPositionsQuery, "backtest_positions");
report_input!(BacktestDailyQuery, "backtest_daily");
report_input!(BacktestResearchQuery, "backtest_research");
impl Input for DirectoryQuery {
    fn record(self) -> Result<Value, Fault> {
        crate::admission::directory::page_arguments(self.limit, self.cursor.as_deref())
            .map_err(|_| Fault::INVALID)?;
        Ok(json!(self))
    }
}
impl Input for MarketDirectoryQuery {
    fn record(self) -> Result<Value, Fault> {
        crate::admission::directory::page_arguments(self.limit, self.cursor.as_deref())
            .map_err(|_| Fault::INVALID)?;
        Ok(json!(self))
    }
}
fn strategy_query(body: Value, compare: bool) -> Result<Value, Fault> {
    crate::admission::validate_strategy_query(&body, compare).map_err(|_| Fault::INVALID)?;
    Ok(body)
}
impl Input for InspectStrategy {
    fn record(self) -> Result<Value, Fault> {
        strategy_query(json!(self), false)
    }
}
impl Input for CompareStrategyResearch {
    fn record(self) -> Result<Value, Fault> {
        strategy_query(json!(self), true)
    }
}
impl Input for Factor {
    fn record(self) -> Result<Value, Fault> {
        validate_id(&self.factor_confirmation_command_id)?;
        validate_id(&self.factor_publication_command_id)?;
        Ok(
            json!({"factor_confirmation_command_id":self.factor_confirmation_command_id,
            "factor_publication_command_id":self.factor_publication_command_id,
            "parameters":parameters(self.parameters)?}),
        )
    }
}
fn strategy_identity(id: &str, command: &str) -> Result<(), Fault> {
    crate::admission::strategy_id(&json!(id)).map_err(|_| Fault::INVALID)?;
    validate_id(command)
}
impl Input for StrategyTemplatesQuery {
    fn record(self) -> Result<Value, Fault> {
        let body = json!(self);
        crate::admission::templates::catalog(&body).map_err(|_| Fault::INVALID)?;
        Ok(body)
    }
}
impl Input for StrategyFromTemplate {
    fn record(self) -> Result<Value, Fault> {
        for binding in self.factors.values() {
            validate_id(&binding.factor_confirmation_command_id)?;
            validate_id(&binding.factor_publication_command_id)?;
        }
        let body = json!(self);
        crate::admission::templates::plan(&body).map_err(|_| Fault::INVALID)?;
        Ok(body)
    }
}
impl Input for StrategyTarget {
    fn record(self) -> Result<Value, Fault> {
        let market = match self.market {
            Market::BinanceSpot => "SPOT",
            Market::BinanceUsdm => "USDM",
        };
        let v = json!({"entry_point":self.entry_point,"market":market,"instrument_id":self.instrument_id});
        crate::admission::strategy_requirements(&v).map_err(|_| Fault::INVALID)?;
        Ok(v)
    }
}
impl Input for StrategyFromResearch {
    fn record(self) -> Result<Value, Fault> {
        let record = json!({"target":self.target.record()?,"strategy_parameters":self.strategy_parameters,"research":self.research});
        crate::admission::validate_research_strategy(&record).map_err(|_| Fault::INVALID)?;
        Ok(record)
    }
}
impl Input for StrategyPlan {
    fn record(self) -> Result<Value, Fault> {
        let target = self.target.record()?;
        let mut factors = json!({});
        for (alias, source) in self.factors {
            factors[alias] = source.record()?;
        }
        let blend = self.blend.map(Input::record).transpose()?;
        let record = json!({"target":target,"strategy_parameters":self.strategy_parameters,"factors":factors,"blend":blend});
        crate::admission::validate_strategy_plan(&record).map_err(|_| Fault::INVALID)?;
        Ok(record)
    }
}
impl Input for SaveStrategyDraft {
    fn record(self) -> Result<Value, Fault> {
        strategy_identity(&self.strategy_id, &self.command_id)?;
        validate_pin(&self.preview_fingerprint)?;
        for pin in [
            &self.expected_revision_fingerprint,
            &self.expected_draft_fingerprint,
        ]
        .into_iter()
        .flatten()
        {
            validate_pin(pin)?;
        }
        if self.expected_revision_fingerprint.is_some() && self.expected_draft_fingerprint.is_none()
        {
            return Err(Fault::INVALID);
        }
        let mut record = json!(self);
        record["plan"] = self.plan.record()?;
        Ok(record)
    }
}
impl Input for CurrentStrategyDraft {
    fn record(self) -> Result<Value, Fault> {
        crate::admission::strategy_id(&json!(self.strategy_id)).map_err(|_| Fault::INVALID)?;
        Ok(json!(self))
    }
}
impl Input for StrategyHistoryQuery {
    fn record(self) -> Result<Value, Fault> {
        crate::admission::strategy_id(&json!(self.strategy_id)).map_err(|_| Fault::INVALID)?;
        crate::admission::directory::page_arguments(self.limit, self.cursor.as_deref())
            .map_err(|_| Fault::INVALID)?;
        Ok(json!(self))
    }
}
impl Input for StrategyRevisionPair {
    fn record(self) -> Result<Value, Fault> {
        crate::admission::strategy_id(&json!(self.strategy_id)).map_err(|_| Fault::INVALID)?;
        validate_pin(&self.left_revision_fingerprint)?;
        validate_pin(&self.right_revision_fingerprint)?;
        Ok(json!(self))
    }
}
impl Input for StrategyDraftLookup {
    fn record(self) -> Result<Value, Fault> {
        strategy_identity(&self.strategy_id, &self.command_id)?;
        Ok(json!(self))
    }
}
impl Input for PublishStrategy {
    fn record(self) -> Result<Value, Fault> {
        strategy_identity(&self.strategy_id, &self.command_id)?;
        validate_id(&self.save_command_id)?;
        validate_pin(&self.draft_fingerprint)?;
        if self.save_command_id == self.command_id {
            return Err(Fault::INVALID);
        }
        Ok(json!(self))
    }
}
impl Input for FactorBuildRequest {
    fn record(self) -> Result<Value, Fault> {
        FactorBuildLookup {
            factor: self.factor,
            factor_revision_fingerprint: self.factor_revision_fingerprint,
            builder_artifact_fingerprint: Some(self.builder_artifact_fingerprint),
        }
        .record()
    }
}
impl Input for FactorBuildLookup {
    fn record(self) -> Result<Value, Fault> {
        validate_pin(&self.factor_revision_fingerprint)?;
        if let Some(artifact) = &self.builder_artifact_fingerprint {
            validate_pin(artifact)?;
        }
        Ok(json!({"factor":self.factor.record()?,
            "factor_revision_fingerprint":self.factor_revision_fingerprint,
            "builder_artifact_fingerprint":self.builder_artifact_fingerprint}))
    }
}
impl Input for InspectFactor {
    fn record(self) -> Result<Value, Fault> {
        validate_pin(&self.factor_revision_fingerprint)?;
        if self.factor_id.is_empty() || self.factor_id.trim() != self.factor_id {
            return Err(Fault::INVALID);
        }
        Ok(
            json!({"factor_id":self.factor_id, "factor_revision_fingerprint":self.factor_revision_fingerprint,
            "parameters":parameters(self.parameters)?}),
        )
    }
}
impl Input for ResearchSource {
    fn record(self) -> Result<Value, Fault> {
        validate_pin(&self.source_revision_fingerprint)?;
        let scope = &self.source_scope;
        let raw = scope.bar_construction_json.as_bytes();
        let construction = parse_record(raw, MAX_INPUT).map_err(|_| Fault::INVALID)?;
        if !construction.is_object() || !onlyalpha_json::compact_matches(&construction, raw) {
            return Err(Fault::INVALID);
        }
        Ok(
            json!({"source_revision_fingerprint":self.source_revision_fingerprint,
            "source_scope":{"source_id":scope.source_id,"market":scope.market,
            "instrument_id":scope.instrument_id,"data_version":scope.data_version,"data_kind":"BAR",
            "start_ns":canonical_i64(&scope.start_ns)?,"end_ns":canonical_i64(&scope.end_ns)?,"first_sequence":null,
            "last_sequence":null,"bar_type":scope.bar_type,"bar_construction":construction}}),
        )
    }
}
impl Input for Research {
    fn record(self) -> Result<Value, Fault> {
        validate_id(&self.command_id)?;
        validate_id(&self.preparation_command_id)?;
        validate_pin(&self.runtime_generation_fingerprint)?;
        if self.sources.is_empty() {
            return Err(Fault::INVALID);
        }
        let mut body = json!(self);
        body["observations_start_ns"] = canonical_i64(&self.observations_start_ns)?.into();
        body["observations_end_ns"] = canonical_i64(&self.observations_end_ns)?.into();
        body["sources"] = Value::Array(
            self.sources
                .into_iter()
                .map(Input::record)
                .collect::<Result<_, _>>()?,
        );
        body["parameters"] = parameters(self.parameters)?;
        Ok(body)
    }
}
impl Market {
    fn select(
        &self,
        profile: Option<&str>,
    ) -> Result<(&'static str, &'static str, &'static str), Fault> {
        use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
        match (self, profile) {
            (Self::BinanceSpot, None | Some("BTC_SPOT_NEXT_OPEN_BACKTEST_V1")) => Ok((
                "BINANCE_SPOT",
                "BTC_SPOT_NEXT_OPEN_BACKTEST_V1",
                "BTCUSDT.BINANCE",
            )),
            (Self::BinanceSpot, Some(MINUTE_SPOT_PROFILE)) => {
                Ok(("BINANCE_SPOT", MINUTE_SPOT_PROFILE, "BTCUSDT.BINANCE"))
            }
            (Self::BinanceUsdm, Some(MINUTE_USDM_PROFILE)) => {
                Ok(("BINANCE_USDM", MINUTE_USDM_PROFILE, "BTCUSDT-PERP.BINANCE"))
            }
            _ => Err(Fault::UNSUPPORTED),
        }
    }
}
impl Input for Manual {
    fn record(self) -> Result<Value, Fault> {
        use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBarSemantic};
        validate_id(&self.command_id)?;
        validate_id(&self.preparation_command_id)?;
        let (market, profile, instrument) = self.market.select(self.profile.as_deref())?;
        let minute = profile != "BTC_SPOT_NEXT_OPEN_BACKTEST_V1";
        if (if minute && market == "BINANCE_SPOT" {
            !crate::market_source::spot_pair(&self.source.instrument_id)
        } else {
            self.source.instrument_id != instrument
        }) || (!minute && (self.initial_cash.is_some() || self.source.parts.is_some()))
        {
            return Err(Fault::UNSUPPORTED);
        }
        let mut source = json!(self.source);
        if let Some(parts) = self.source.parts {
            source["kind"] = json!("RECORDED_RANGE");
            for (i, part) in parts.iter().enumerate() {
                source["parts"][i]["start_ns"] = json!(canonical_i64(&part.start_ns)?);
                source["parts"][i]["end_ns"] = json!(canonical_i64(&part.end_ns)?);
            }
        } else {
            source["kind"] = "RECORDED_REVISION".into();
        }
        source["bar_semantic"] = OnlyBarSemantic::fixed_duration(1.into(), None)
            .map_err(|_| Fault::INTEGRITY)?
            .to_record();
        source["start_ns"] = canonical_i64(&self.source.start_ns)?.into();
        source["end_ns"] = canonical_i64(&self.source.end_ns)?.into();
        crate::market_source::recorded_parts(&source).map_err(|_| Fault::INVALID)?;
        let mut body = json!({"preparation_command_id":self.preparation_command_id,
            "input":{"schema_version":3,"profile":profile,
            "origin":{"kind":"MANUAL_STRATEGY","strategy_id":self.strategy_id,
                "strategy_revision_fingerprint":self.strategy_revision_fingerprint},
            "source":source,"release_manifest_fingerprint":self.release_manifest_fingerprint,
            "expected_active_generation":self.expected_active_generation,"initialize_fresh_runtime":false,
            "backtest_command_id":self.command_id}});
        if profile != "BTC_SPOT_NEXT_OPEN_BACKTEST_V1" {
            body["input"]["schema_version"] = 4.into();
            body["input"]["market"] = market.into();
            if let Some(cash) = self.initial_cash {
                body["input"]["initial_cash"] = json!(cash);
            }
        }
        Ok(body)
    }
}
impl Input for Confirmation {
    fn record(self) -> Result<Value, Fault> {
        validate_id(&self.command_id)?;
        validate_id(&self.preparation_command_id)?;
        validate_pin(&self.preparation_fingerprint)?;
        let (market, profile, _) = self.market.select(self.profile.as_deref())?;
        Ok(
            json!({"market":market,"profile":profile,"command_id":self.command_id,"preparation_command_id":self.preparation_command_id,
            "preparation_fingerprint":self.preparation_fingerprint}),
        )
    }
}
impl Input for CancelPreparation {
    fn record(self) -> Result<Value, Fault> {
        validate_id(&self.command_id)?;
        validate_id(&self.preparation_command_id)?;
        validate_id(&self.cancellation_command_id)?;
        Ok(json!(self))
    }
}

impl Input for Cancel {
    fn record(self) -> Result<Value, Fault> {
        validate_id(&self.command_id)?;
        Ok(json!(self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authorized_directory_rejects_hidden_fields_and_preserves_market_pins() {
        use crate::http::decode;
        let pin = "a".repeat(64);
        let id = "f68216f3-2ef6-4dfd-b6ec-a2c29c82dc68";
        let research = json!({"purpose":"RESEARCH","source_revision_fingerprint":pin,
            "source_scope":{"instrument_id":"BTCUSDT.BINANCE","source_id":"example","market":"SPOT",
            "data_version":"simulated","bar_type":"fixed","start_ns":"1796083200000000000",
            "end_ns":"1796169600000000000","bar_construction_json":"{}"}});
        let recorded = json!({"purpose":"BACKTEST","market":"BINANCE_USDM","source":{
            "integration_id":id,"integration_revision_fingerprint":pin,"market_data_revision_fingerprint":pin,
            "expected_type_id":crate::integration::USDM_CONTRACT_TYPE,"source_id":crate::integration::USDM_CONTRACT_TYPE,
            "environment":"GLOBAL","instrument_id":"BTCUSDT-PERP.BINANCE","start_ns":"1796083200000000000",
            "end_ns":"1796169600000000000"}});
        for (item, field) in [(research, "source_scope"), (recorded, "source")] {
            let mut page = json!({"items":[item],"next_cursor":null});
            assert!(decode::<MarketDirectory>(&page).is_ok());
            page["items"][0][field]["installation"] = json!({});
            assert!(decode::<MarketDirectory>(&page).is_err());
        }
        let mut factors = json!({"items":[{"factor_id":"private.factor.mean","asset_name":"mean",
            "factor_confirmation_command_id":id,"factor_publication_command_id":id,
            "factor_revision_fingerprint":pin,"source_sha256":pin}],"next_cursor":null});
        assert!(decode::<FactorDirectory>(&factors).is_ok());
        factors["items"][0]["source_text"] = json!("private");
        assert!(decode::<FactorDirectory>(&factors).is_err());
        let mut strategies = json!({"items":[{"strategy_id":"private.strategy.average",
            "strategy_revision_fingerprint":pin,"entry_point":"moving_average_strategy",
            "factor_revisions":[{"alias":"fast","factor_id":"private.factor.mean",
            "factor_revision_fingerprint":pin}]}],"next_cursor":null});
        assert!(decode::<StrategyDirectory>(&strategies).is_ok());
        strategies["items"][0]["factor_revisions"][0]["parameters"] = json!({});
        assert!(decode::<StrategyDirectory>(&strategies).is_err());
    }

    #[test]
    fn manual_history_request_keeps_exact_cuts_and_rejects_mixed_pins() {
        let id = "f68216f3-2ef6-4dfd-b6ec-a2c29c82dc68";
        let part = |revision: &str, start: &str, end: &str| {
            json!({"integration_id":id,"integration_revision_fingerprint":"a".repeat(64),
            "market_data_revision_fingerprint":revision.repeat(64),"start_ns":start,"end_ns":end})
        };
        let mut body = json!({"preparation_command_id":id,"command_id":"36b89a0d-7d17-4255-8b20-a314b41a3db4",
            "market":"BINANCE_SPOT","profile":crate::runtime_generation::MINUTE_SPOT_PROFILE,"initial_cash":"2048.25",
            "strategy_id":"private.strategy.moving_average","strategy_revision_fingerprint":"b".repeat(64),
            "release_manifest_fingerprint":"c".repeat(64),"expected_active_generation":"d".repeat(64),
            "source":{"instrument_id":"ETHUSDT.BINANCE","source_id":"binance.spot.market_data.live","environment":"GLOBAL",
                "expected_type_id":"binance.spot.market_data","start_ns":"0","end_ns":"172800000000000",
                "parts":[part("e","0","86400000000000"),part("f","86400000000000","172800000000000")]}});
        let convert = |v: &Value| Manual::deserialize(v).unwrap().record();
        let record = convert(&body).unwrap();
        assert_eq!(record["input"]["source"]["kind"], "RECORDED_RANGE");
        assert_eq!(
            record["input"]["source"]["parts"][1]["start_ns"],
            86_400_000_000_000_i64
        );
        assert_eq!(record["input"]["initial_cash"], "2048.25");
        let prep = crate::admission::CommandId::parse(id).unwrap();
        let command = crate::admission::validate_backtest_input(&record["input"], &prep).unwrap();
        assert_eq!(command.as_str(), body["command_id"].as_str().unwrap());
        assert_eq!(
            record["input"]["origin"]["strategy_revision_fingerprint"],
            body["strategy_revision_fingerprint"]
        );
        // 模拟同源的两个短修订。最短三根的限制仅在组装后生效。
        let mut brief = body.clone();
        brief["source"]["end_ns"] = json!("180000000000");
        brief["source"]["parts"] = json!([
            part("e", "0", "60000000000"),
            part("f", "60000000000", "180000000000")
        ]);
        assert!(
            crate::admission::validate_backtest_input(&convert(&brief).unwrap()["input"], &prep)
                .is_ok()
        );
        let mut single = brief["source"]["parts"][0].clone();
        for field in [
            "instrument_id",
            "source_id",
            "environment",
            "expected_type_id",
        ] {
            single[field] = brief["source"][field].clone();
        }
        brief["source"] = single;
        assert!(
            crate::admission::validate_backtest_input(&convert(&brief).unwrap()["input"], &prep)
                .is_err()
        );
        let mut replaced = body.clone();
        replaced["parameters"] = json!({"period":9});
        assert!(Manual::deserialize(&replaced).is_err());
        body["source"]["integration_id"] = json!(id);
        assert!(convert(&body).is_err());
    }
}
