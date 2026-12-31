//! 与控制调度器共享写权。连接断开仅丢弃答复，不撤销或重放已分派的操作。
use super::{dto::*, *};
use crate::{
    admission::authoring::Actor,
    admission::{
        AdmissionError, AuthenticatedSubject, admission_error,
        application::{Application, Operation},
    },
    factor_confirmation::ProposalKey,
    publication,
    storage::{ControlWriter, sha256_hex},
};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    task::{JoinHandle, JoinSet},
};

type ResultBody = Result<Payload, Fault>;
type Reply = oneshot::Sender<ResultBody>;

#[derive(Clone)]
pub(super) struct Access {
    index: usize,
    subject: AuthenticatedSubject,
    scope: Scope,
    key: Option<ProposalKey>,
    pub(super) mcp: bool,
}
impl Access {
    fn actor(&self) -> Result<Option<Actor<'_>>, Fault> {
        Ok(match self.scope {
            Scope::FactorOwner => Some(Actor::Owner),
            Scope::FactorBuild => Some(Actor::BuildRequester),
            Scope::StrategyAuthor => Some(Actor::StrategyAuthor),
            Scope::FactorProposer => Some(Actor::Proposer(self.key.as_ref().ok_or(Fault::DENIED)?)),
            Scope::Observe | Scope::Operate => None,
        })
    }
    fn writable(&self) -> bool {
        matches!(self.scope, Scope::Operate)
    }
    pub(super) fn check(&self, op: &str) -> Result<Operation, Fault> {
        match self.actor()? {
            Some(actor) => actor.check(op),
            None => Operation::parse(op, self.writable()),
        }
        .map_err(|_| Fault::DENIED)
    }
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Scope {
    Observe,
    Operate,
    FactorOwner,
    FactorProposer,
    FactorBuild,
    StrategyAuthor,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    subject: String,
    access: Scope,
    token_sha256: String,
    #[serde(default)]
    research_sources: Vec<String>,
    #[serde(default)]
    mcp: bool,
}

fn grants(raw: &str) -> Result<BTreeMap<String, Access>, Fault> {
    let v = parse_record(raw.as_bytes(), 64 << 10).map_err(|_| Fault::INVALID)?;
    if !v
        .as_array()
        .is_some_and(|rows| rows.iter().all(Value::is_object))
    {
        return Err(Fault::INVALID);
    }
    let credentials = Vec::<Credential>::deserialize(&v).map_err(|_| Fault::INVALID)?;
    if !(1..=32).contains(&credentials.len()) {
        return Err(Fault::INVALID);
    }
    let mut grants = BTreeMap::new();
    for (index, c) in credentials.into_iter().enumerate() {
        let mut pins = std::collections::BTreeSet::new();
        for pin in c.research_sources {
            validate_pin(&pin)?;
            if !pins.insert(pin) {
                return Err(Fault::INVALID);
            }
        }
        validate_pin(&c.token_sha256)?;
        if (matches!(c.access, Scope::FactorOwner) && c.mcp)
            || (matches!(
                c.access,
                Scope::FactorOwner | Scope::FactorProposer | Scope::FactorBuild
            ) && !pins.is_empty())
        {
            return Err(Fault::INVALID);
        }
        let subject = AuthenticatedSubject::from_authenticated_identity(&c.subject)
            .map_err(|_| Fault::INVALID)?;
        if grants
            .insert(
                c.token_sha256,
                Access {
                    index,
                    mcp: c.mcp,
                    subject: subject.with_research_sources(pins),
                    scope: c.access,
                    key: None,
                },
            )
            .is_some()
        {
            return Err(Fault::INVALID);
        }
    }
    Ok(grants)
}

#[derive(Clone)]
pub(super) struct Transport {
    grants: Arc<BTreeMap<String, Access>>,
    input: Arc<Semaphore>,
    calls: mpsc::Sender<Call>,
}
struct Call {
    access: Access,
    op: &'static str,
    body: Value,
    reply: Reply,
}

impl Transport {
    pub(super) fn authorize(&self, raw: &str) -> Result<Access, Fault> {
        let mut access = self
            .grants
            .get(&sha256_hex(raw.as_bytes()))
            .cloned()
            .ok_or(Fault::UNAUTHORIZED)?;
        // 提案凭据专属受众。仅保留校验所需身份和摘要，原令牌不进入业务报文。
        if matches!(access.scope, Scope::FactorProposer) {
            access.key = Some(ProposalKey::parse(raw).map_err(|_| Fault::UNAUTHORIZED)?);
        } else if raw.starts_with("oa-proposal-v1.") {
            return Err(Fault::UNAUTHORIZED);
        }
        Ok(access)
    }
    pub(super) fn read_slot(&self) -> Result<OwnedSemaphorePermit, Fault> {
        self.input
            .clone()
            .try_acquire_owned()
            .map_err(|_| Fault::UNAVAILABLE)
    }
    pub(super) async fn invoke(&self, access: Access, op: &'static str, body: Value) -> ResultBody {
        let (reply, result) = oneshot::channel();
        self.calls
            .try_send(Call {
                access,
                op,
                body,
                reply,
            })
            .map_err(|_| Fault::UNAVAILABLE)?;
        result.await.map_err(|_| Fault::UNKNOWN)?
    }
}

pub(crate) struct CancelCall {
    pub(crate) subject: AuthenticatedSubject,
    pub(crate) command: CommandId,
    pub(crate) kind: crate::admission::RunCommandKind,
    reply: Reply,
}
impl CancelCall {
    pub(crate) fn answer(self, answer: Result<(), AdmissionError>) {
        let _ = self.reply.send(match answer {
            Ok(()) => payload(
                json!(Cancelled {
                    command_id: self.command.as_str().into(),
                    cancellation_recorded: true
                }),
                None,
            ),
            Err(e) => Err(Fault::from_error(admission_error(e))),
        });
    }
}

pub(crate) enum Progress {
    Cancel(CancelCall),
    Rescan,
    Done,
}
pub(crate) struct Endpoint {
    pub(crate) address: SocketAddr,
    applications: BTreeMap<usize, Arc<Application>>,
    calls: mpsc::Receiver<Call>,
    requests: JoinSet<(bool, bool)>,
    cancelling: bool,
    listener: JoinHandle<std::io::Result<()>>,
    stop: oneshot::Sender<()>,
}

impl Endpoint {
    pub(crate) async fn open(writer: Arc<ControlWriter>) -> Result<Self, String> {
        let address =
            std::env::var("ONLYALPHA_HTTP_LISTEN").unwrap_or_else(|_| "127.0.0.1:0".into());
        let address = local(&address).ok_or("HTTP 只允许回环 IP 和端口。")?;
        let raw = std::env::var("ONLYALPHA_HTTP_GRANTS").map_err(|_| "缺少 HTTP 主体授权。")?;
        let grants = grants(&raw).map_err(|_| "HTTP 主体授权无效。")?;
        let mut applications = BTreeMap::new();
        let reports = publication::report_manager();
        // 写权、策略验证监督器和报告预算均属于宿主，不能按主体或令牌放大。
        let service = Arc::new(
            crate::admission::AdmissionService::from_env_with_writer(writer)
                .map_err(|e| e.to_string())?,
        );
        for grant in grants.values() {
            let app = Application::shared(&grant.subject, service.clone(), reports.clone())
                .map_err(|e| e.to_string())?;
            applications.insert(grant.index, Arc::new(app));
        }
        let socket = TcpListener::bind(address)
            .await
            .map_err(|e| e.to_string())?;
        Self::listen(socket, grants, applications).map_err(|e| e.to_string())
    }

    fn listen(
        socket: TcpListener,
        grants: BTreeMap<String, Access>,
        applications: BTreeMap<usize, Arc<Application>>,
    ) -> std::io::Result<Self> {
        let address = socket.local_addr()?;
        let (tx, calls) = mpsc::channel(10);
        let transport = Transport {
            grants: Arc::new(grants),
            calls: tx,
            input: Arc::new(Semaphore::new(8)),
        };
        let (mut router, spec) = routes::router();
        if transport.grants.values().any(|g| g.mcp) {
            router = mcp::mount(router, transport.clone(), address, &spec)?;
        }
        let router = router
            .layer(axum::middleware::from_fn_with_state(
                transport.clone(),
                routes::authenticate,
            ))
            .with_state(transport);
        let (stop, shutdown) = oneshot::channel();
        let listener = tokio::spawn(async move {
            axum::serve(socket, router)
                .with_graceful_shutdown(async {
                    let _ = shutdown.await;
                })
                .await
        });
        Ok(Self {
            address,
            applications,
            calls,
            requests: JoinSet::new(),
            cancelling: false,
            listener,
            stop,
        })
    }
    pub(crate) fn pending(&self) -> bool {
        !self.requests.is_empty()
    }

    pub(crate) async fn next(&mut self, draining: bool) -> Result<Progress, String> {
        tokio::select! {
            biased;
            Some(r)=self.requests.join_next()=>{
                let (rescan,cancel)=r.map_err(|_|"HTTP 业务调用异常结束，须查询原命令。")?;
                if cancel{self.cancelling=false;}
                Ok(if rescan{Progress::Rescan}else{Progress::Done})
            }
            call=self.calls.recv()=>{
                let call=call.ok_or("HTTP 监听器已关闭。")?;
                if draining{
                    let _=call.reply.send(Err(Fault::UNAVAILABLE));
                    return Ok(Progress::Done);
                }
                Ok(self.dispatch(call))
            }
        }
    }

    fn dispatch(&mut self, call: Call) -> Progress {
        let failure = match call.access.check(call.op) {
            Err(e) => e,
            Ok(Operation::Cancel) => {
                if let Ok(command) = crate::admission::cancellation_command(&call.body) {
                    use crate::admission::RunCommandKind::*;
                    let kind = if call.op == "cancel_research" {
                        Research
                    } else {
                        Backtest
                    };
                    return Progress::Cancel(CancelCall {
                        subject: call.access.subject,
                        command,
                        kind,
                        reply: call.reply,
                    });
                }
                Fault::INVALID
            }
            Ok(operation) => {
                let cancel = operation == Operation::CancelPreparation;
                let ordinary = self.requests.len() - usize::from(self.cancelling);
                if ((cancel && !self.cancelling) || (!cancel && ordinary < 8))
                    && let Some(app) = self.applications.get(&call.access.index).cloned()
                {
                    self.cancelling |= cancel;
                    self.requests.spawn_blocking(move || {
                        let result =
                            tokio::runtime::Handle::current().block_on(execute(&app, &call));
                        let rescan = matches!(call.op, "admit_research" | "admit_backtest");
                        let _ = call.reply.send(result);
                        (rescan, cancel)
                    });
                    return Progress::Done;
                }
                Fault::UNAVAILABLE
            }
        };
        let _ = call.reply.send(Err(failure));
        Progress::Done
    }
    pub(crate) async fn close(mut self) -> Result<(), String> {
        self.calls.close();
        let _ = self.stop.send(());
        while let Ok(call) = self.calls.try_recv() {
            let _ = call.reply.send(Err(Fault::UNAVAILABLE));
        }
        let mut ok = true;
        while let Some(result) = self.requests.join_next().await {
            ok &= result.is_ok();
        }
        if let Some(app) = self.applications.values().next() {
            ok &= app.close().await.is_ok();
        }
        if !matches!(
            tokio::time::timeout(Duration::from_secs(5), &mut self.listener).await,
            Ok(Ok(Ok(())))
        ) {
            self.listener.abort();
            ok = false;
        }
        ok.then_some(())
            .ok_or_else(|| "HTTP 服务未完整排空，须按原命令查询。".into())
    }
}

fn payload(v: Value, hold: Option<MemoryReservation>) -> ResultBody {
    let limit = if hold.is_some() {
        publication::report_frame()
    } else {
        MAX_INPUT
    };
    Ok(Payload(
        encode_record(&v, limit).map_err(|e| match e {
            onlyalpha_json::JsonError::ResourceLimit if hold.is_some() => {
                Fault(503, "BUDGET_EXCEEDED")
            }
            _ => Fault::INTEGRITY,
        })?,
        hold,
    ))
}
fn field(v: &Value, key: &str) -> Result<String, Fault> {
    v[key].as_str().map(String::from).ok_or(Fault::INTEGRITY)
}
fn receipt(v: &Value) -> Result<Receipt, Fault> {
    Ok(Receipt {
        command_id: field(v, "command_id")?,
        run_id: field(v, "run_id")?,
        accepted_at: field(v, "accepted_at")?,
        specification_fingerprint: field(v, "specification_fingerprint")?,
    })
}

// 原 Run 快照的序号是整数。单条查询和历史页共用同一种公开表示。
fn encode_run_numbers(run: &mut Value) -> Result<(), Fault> {
    for key in ["revision", "attempt_number"] {
        if let Some(value) = run.get_mut(key).filter(|v| !v.is_null()) {
            *value = value.as_i64().ok_or(Fault::INTEGRITY)?.to_string().into();
        }
    }
    Ok(())
}

fn history<T: serde::de::DeserializeOwned + serde::Serialize>(
    mut value: Value,
) -> Result<T, Fault> {
    let items = value
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .ok_or(Fault::INTEGRITY)?;
    for item in items {
        encode_run_numbers(item.get_mut("run").ok_or(Fault::INTEGRITY)?)?;
    }
    decode(&value).map_err(|_| Fault::INTEGRITY)
}

async fn execute(app: &Application, call: &Call) -> ResultBody {
    let actor = call.access.actor()?;
    let (mut v, hold) = match actor {
        Some(actor) => app.author(actor, call.op, &call.body).await,
        None => {
            app.execute(call.op, &call.body, call.access.writable())
                .await
        }
    }
    .map_err(|e| {
        if matches!(call.op, "request_factor_build" | "factor_build_status")
            && e["code"] == "UNSUPPORTED_CERTIFICATION"
        {
            return Fault(422, "UNSUPPORTED_CERTIFICATION");
        }
        if matches!(
            call.op,
            "read_factor_bases"
                | "preflight_research"
                | "preflight_backtest"
                | "preview_strategy"
                | "save_strategy_draft"
                | "publish_strategy_revision"
                | "list_strategy_drafts"
                | "strategy_from_research"
                | "strategy_from_template"
                | "strategy_revision_history"
                | "current_strategy_draft"
                | "copy_strategy_revision"
                | "compare_strategy_revisions"
                | "observe_strategy_draft"
                | "observe_strategy_revision"
                | "observe_factor_proposal"
                | "review_factor_proposal"
                | "observe_factor_grant"
                | "discover_runtime"
                | "read_market_bars"
                | "list_research_blends"
                | "read_run"
                | "read_member"
                | "research_analysis"
                | "research_correlations"
                | "research_decay"
                | "research_blend"
                | "inspect_research_blend"
                | "save_research_blend"
                | "observe_research_blend"
                | "research_blend_history"
                | "compare_strategy_blend"
                | "compare_research"
                | "research_history"
                | "read_statistics"
                | "backtest_details"
                | "backtest_trades"
                | "backtest_signals"
                | "backtest_curve"
                | "compare_backtests"
                | "backtest_history"
                | "backtest_analysis"
                | "backtest_comparison"
                | "backtest_positions"
                | "backtest_daily"
                | "backtest_research"
        ) && e["code"] == "MISSING_EVIDENCE"
        {
            Fault(409, "MISSING_EVIDENCE")
        } else {
            Fault::from_error(e)
        }
    })?;
    if matches!(call.op, "prepare_backtest" | "advance_backtest_preparation") {
        // 重放相同准备时返回当前受权状态，不能退回首次受理状态。
        (v, _) = app
            .execute("read_backtest_preparation", &call.body, false)
            .await
            .map_err(Fault::from_error)?;
    }
    let accepted = match call.op {
        "admit_backtest" | "admit_research" => Some(&v),
        "observe_run" if v["state"] == "ACCEPTED" => Some(&v["receipt"]),
        "cancel_backtest_preparation" if v.get("run_id").is_some() => Some(&v),
        "prepare_backtest"
        | "read_backtest_preparation"
        | "advance_backtest_preparation"
        | "cancel_backtest_preparation" => v["outputs"].get("confirmation"),
        _ => None,
    };
    if let Some(original) = accepted {
        let kind = if call.op == "admit_research" || call.body["kind"] == "RESEARCH" {
            "RESEARCH"
        } else {
            "BACKTEST"
        };
        // 原回执只证明曾经受理。交付前按原 Run 再查主体及当前 Source 权限。
        let query = json!({"kind":kind,"run_id":original["run_id"]});
        app.execute("read_run", &query, false)
            .await
            .map_err(Fault::from_error)?;
    }
    let result = match call.op {
        "grant_factor_proposals" => {
            json!(decode::<FactorGrantReceipt>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "revoke_factor_grant" => {
            json!(decode::<FactorRevocationReceipt>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "observe_factor_grant" => {
            json!(decode::<FactorGrantState>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "stage_factor_proposal" | "observe_factor_proposal" => {
            json!(decode::<ProposalReceipt>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "read_factor_bases" => json!(decode::<FactorEditBases>(&v).map_err(|_| Fault::INTEGRITY)?),
        "review_factor_proposal" => {
            json!(decode::<FactorProposalReview>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "confirm_factor_proposal" | "observe_factor_confirmation" => {
            json!(decode::<FactorConfirmation>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "publish_factor" | "observe_factor_publication" => {
            json!(decode::<FactorPublication>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "discover_runtime" => json!(decode::<RuntimeIdentity>(&v).map_err(|_| Fault::INTEGRITY)?),
        "inspect_factor" => json!(decode::<FactorInspection>(&v).map_err(|_| Fault::INTEGRITY)?),
        "inspect_strategy" => {
            json!(decode::<StrategyInspection>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "compare_strategy_research" => {
            json!(decode::<StrategyResearchComparison>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "compare_strategy_blend" => {
            json!(decode::<StrategyBlendComparison>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "read_market_bars" => json!(decode::<MarketBarsPage>(&v).map_err(|_| Fault::INTEGRITY)?),
        "list_market_data" => json!(decode::<MarketDirectory>(&v).map_err(|_| Fault::INTEGRITY)?),
        "list_factors" => json!(decode::<FactorDirectory>(&v).map_err(|_| Fault::INTEGRITY)?),
        "list_strategies" => json!(decode::<StrategyDirectory>(&v).map_err(|_| Fault::INTEGRITY)?),
        "describe_strategy" => {
            json!(decode::<StrategyRequirements>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "preview_strategy" => json!(decode::<StrategyPreview>(&v).map_err(|_| Fault::INTEGRITY)?),
        "save_strategy_draft" => json!(decode::<StrategySaved>(&v).map_err(|_| Fault::INTEGRITY)?),
        "list_strategy_drafts" => {
            json!(decode::<StrategyDraftDirectory>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "current_strategy_draft" => {
            json!(decode::<StrategyEdit>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "list_strategy_templates" => {
            json!(decode::<StrategyTemplates>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "strategy_from_template" | "strategy_from_research" => {
            json!(decode::<StrategyPlan>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "strategy_revision_history" => {
            json!(decode::<StrategyHistory>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "copy_strategy_revision" => {
            json!(decode::<StrategyPlan>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "compare_strategy_revisions" => {
            json!(decode::<StrategyRevisionDiff>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "observe_strategy_draft" => {
            json!(decode::<StrategyDraftStatus>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "publish_strategy_revision" | "observe_strategy_revision" => {
            json!(decode::<StrategyPublished>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "request_factor_build" | "factor_build_status" => {
            json!(decode::<FactorBuildStatus>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "observe_factor_ready" => json!(Certificate::deserialize(v).map_err(|_| Fault::INTEGRITY)?),
        "issue_research_novelty" | "observe_research_novelty" => {
            json!(Novelty::deserialize(v).map_err(|_| Fault::INTEGRITY)?)
        }
        "preflight_research" => {
            json!(decode::<ResearchPreflight>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "preflight_backtest" => {
            json!(decode::<BacktestPreflight>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "prepare_research" => json!(ResearchPrepared {
            dataset_snapshot_fingerprint: field(
                &v["specification"],
                "dataset_snapshot_fingerprint"
            )?,
            dataset_axis_fingerprint: field(&v, "dataset_axis_fingerprint")?
        }),
        "observe_research_preparation" => json!(ResearchPreparation {
            preparation_command_id: field(&v, "preparation_command_id")?,
            command_id: field(&v, "command_id")?,
            state: field(&v, "state")?,
            phase: field(&v, "phase")?,
            revision: v["revision"].as_i64().ok_or(Fault::INTEGRITY)?.to_string(),
            accepted_at: field(&v, "accepted_at")?,
            accepted_fingerprint: field(&v, "accepted_fingerprint")?,
            dataset_snapshot_fingerprint:
                v["outputs"]["specification"]["dataset_snapshot_fingerprint"]
                    .as_str()
                    .map(String::from),
        }),
        "prepare_backtest"
        | "advance_backtest_preparation"
        | "read_backtest_preparation"
        | "cancel_backtest_preparation" => {
            let run_id = accepted
                .map(|original| field(original, "run_id"))
                .transpose()?;
            json!(Preparation {
                preparation_command_id: field(&v, "preparation_command_id")?,
                state: if run_id.is_some() {
                    "RUN_ACCEPTED".into()
                } else {
                    field(&v, "state")?
                },
                run_id,
                preparation_fingerprint: v["preparation_fingerprint"].as_str().map(String::from)
            })
        }
        "admit_research" | "admit_backtest" => json!(receipt(&v)?),
        "observe_run" => json!(match v["state"].as_str() {
            Some("ACCEPTED") => Observation::Accepted {
                receipt: receipt(&v["receipt"])?
            },
            Some("NOT_ACCEPTED") => Observation::NotAccepted {
                observed_at_unix_ms: v["observed_at_unix_ms"]
                    .as_i64()
                    .ok_or(Fault::INTEGRITY)?
                    .to_string()
            },
            Some("UNRESOLVED") => Observation::Unresolved,
            _ => return Err(Fault::INTEGRITY),
        }),
        "read_run" => {
            encode_run_numbers(&mut v)?;
            json!(Run::deserialize(v).map_err(|_| Fault::INTEGRITY)?)
        }
        "read_member" => {
            // 移动已复核的正文，避免复制整份报告。
            v.as_object_mut()
                .ok_or(Fault::INTEGRITY)?
                .remove("descriptor");
            v
        }
        "research_analysis" => json!(decode::<ResearchAnalysis>(&v).map_err(|_| Fault::INTEGRITY)?),
        "research_correlations" => {
            json!(decode::<ResearchCorrelations>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "research_decay" => json!(decode::<ResearchDecay>(&v).map_err(|_| Fault::INTEGRITY)?),
        "research_blend" => json!(decode::<ResearchBlend>(&v).map_err(|_| Fault::INTEGRITY)?),
        "compare_research" => {
            json!(decode::<ResearchComparison>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "research_history" => json!(history::<ResearchHistory>(v)?),
        "save_research_blend" | "observe_research_blend" | "inspect_research_blend" => {
            json!(decode::<ResearchBlendRevision>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "research_blend_history" | "list_research_blends" => {
            json!(decode::<ResearchBlendHistory>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "read_statistics" => json!(Statistics::deserialize(v).map_err(|_| Fault::INTEGRITY)?),
        "backtest_details" => json!(decode::<BacktestDetails>(&v).map_err(|_| Fault::INTEGRITY)?),
        "backtest_trades" => json!(decode::<BacktestTrades>(&v).map_err(|_| Fault::INTEGRITY)?),
        "backtest_signals" => json!(decode::<BacktestSignals>(&v).map_err(|_| Fault::INTEGRITY)?),
        "backtest_curve" => json!(decode::<BacktestCurve>(&v).map_err(|_| Fault::INTEGRITY)?),
        "compare_backtests" => {
            json!(decode::<BacktestComparison>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "backtest_history" => json!(history::<BacktestHistory>(v)?),
        "backtest_analysis" => json!(decode::<BacktestAnalysis>(&v).map_err(|_| Fault::INTEGRITY)?),
        "backtest_comparison" => {
            json!(decode::<BacktestComparisonPage>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "backtest_positions" => {
            json!(decode::<BacktestPositions>(&v).map_err(|_| Fault::INTEGRITY)?)
        }
        "backtest_daily" => json!(decode::<BacktestDaily>(&v).map_err(|_| Fault::INTEGRITY)?),
        "backtest_research" => json!(decode::<BacktestResearch>(&v).map_err(|_| Fault::INTEGRITY)?),
        _ => return Err(Fault::DENIED),
    };
    payload(result, hold)
}

#[cfg(test)]
#[path = "../../tests/mcp/test_mcp_transport.rs"]
mod mcp_tests;
#[cfg(test)]
mod tests;
