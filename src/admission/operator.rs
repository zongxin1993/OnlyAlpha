//! Authorized local operator adapter over the original Backend services.

use std::{collections::BTreeMap, env, path::PathBuf, sync::Arc};

use onlyalpha_json::{Value, json};

use crate::{
    factor_build::{
        BuildError, BuildState, FactorBuildService, FactorParameter, ReadyFactorBinding,
    },
    factor_confirmation::{FactorConfirmationError, FactorConfirmationService, PublishedFactor},
    research_novelty::{Decision, NoveltyAuthority},
    runtime_generation::{RuntimeGenerations, diagnostic},
    storage::{AuthoritySession, ControlWriter, PostgresSettings},
};

use super::{
    AdmissionError, AdmissionObservation, AdmissionService, AuthenticatedSubject,
    BacktestPreparationObservation, CommandId, ResearchRequest, RunCommandKind,
};

pub(crate) mod authoring;

pub struct OperatorRequest {
    pub id: String,
    pub op: String,
    pub body: Value,
}

impl OperatorRequest {
    pub const FRAME_LIMIT: usize = 1024 * 1024;
    pub fn decode(mut frame: Vec<u8>) -> Result<Self, &'static str> {
        const INVALID: &str = "Research operator 请求帧无效。";
        if frame.pop() != Some(b'\n') || frame.len() > Self::FRAME_LIMIT {
            return Err(INVALID);
        }
        let value = onlyalpha_json::parse_record(&frame, Self::FRAME_LIMIT).map_err(|_| INVALID)?;
        let id = value["request_id"].as_str().ok_or(INVALID)?;
        let op = value["op"].as_str().ok_or(INVALID)?;
        if value.as_object().is_none_or(|object| object.len() != 3)
            || value["body"].as_object().is_none()
            || !valid_token(id)
            || !valid_token(op)
        {
            return Err(INVALID);
        }
        Ok(Self {
            id: id.to_owned(),
            op: op.to_owned(),
            body: value["body"].clone(),
        })
    }
}

fn valid_token(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub struct AdmissionOperator {
    subject: AuthenticatedSubject,
    settings: PostgresSettings,
    root: PathBuf,
    write_ready: Result<(), AdmissionError>,
    service: Arc<AdmissionService>,
    factors: FactorConfirmationService,
}

impl AdmissionOperator {
    pub fn from_env() -> Result<Self, AdmissionError> {
        let identity =
            env::var("ONLYALPHA_OPERATOR_SUBJECT_ID").map_err(|_| AdmissionError::Denied)?;
        Self::with_writer(
            AuthenticatedSubject::from_authenticated_identity(&identity)?,
            Arc::new(ControlWriter::default()),
        )
    }

    pub(crate) fn with_writer(
        subject: AuthenticatedSubject,
        writer: Arc<ControlWriter>,
    ) -> Result<Self, AdmissionError> {
        Self::with_service(
            subject,
            Arc::new(AdmissionService::from_env_with_writer(writer)?),
        )
    }

    pub(super) fn with_service(
        subject: AuthenticatedSubject,
        service: Arc<AdmissionService>,
    ) -> Result<Self, AdmissionError> {
        let writer = service.writer.clone();
        let root = env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT")
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
            .ok_or(AdmissionError::Invalid)?;
        let settings = PostgresSettings::from_env().map_err(AdmissionError::Configuration)?;
        let write_ready = RuntimeGenerations::open(&root, settings.semantic_store())
            .and_then(|runtime| runtime.verify_current_image())
            .map_err(AdmissionError::from);
        Ok(Self {
            subject,
            settings,
            root,
            write_ready,
            service,
            factors: FactorConfirmationService::from_env_with_writer(writer)
                .map_err(|_| AdmissionError::Unavailable)?,
        })
    }

    pub async fn close(&self) -> Result<(), AdmissionError> {
        self.service.close().await
    }

    pub(super) async fn blend_revision(
        &self,
        op: &str,
        body: &Value,
        manager: &crate::memory::MemoryManager,
    ) -> Result<Value, Value> {
        if op == "save_research_blend" {
            self.write_ready.map_err(admission_error)?;
            diagnostic::business(self.settings.semantic_store(), self.subject.id())
                .map_err(|error| admission_error(error.into()))?;
        }
        Box::pin(super::blend::execute(
            &self.service,
            &self.subject,
            op,
            body,
            manager,
        ))
        .await
    }

    pub(super) async fn published_report(
        &self,
        op: &str,
        body: &Value,
        manager: &crate::memory::MemoryManager,
    ) -> Result<Value, Value> {
        super::report::read(&self.settings, &self.subject, op, body, manager).await
    }

    pub(super) async fn compare_strategy_research(
        &self,
        body: &Value,
        manager: &crate::memory::MemoryManager,
    ) -> Result<Value, Value> {
        super::strategy_view::compare(&self.settings, &self.subject, body, manager).await
    }

    pub async fn dispatch(&self, operation: &str, body: &Value) -> Result<Value, Value> {
        // 分支包含采集、受理和回测验证。把最大的分支状态留在一次分配中，
        // 避免每层调用方的 Future 都内嵌整份状态，轮询和取消仍在原任务中。
        Box::pin(self.dispatch_inner(operation, body)).await
    }

    async fn dispatch_inner(&self, operation: &str, body: &Value) -> Result<Value, Value> {
        if matches!(
            operation,
            "issue_research_novelty"
                | "seal_references"
                | "prepare_research"
                | "admit_research"
                | "cancel_research"
                | "cancel_backtest"
                | "advance_backtest_preparation"
                | "cancel_backtest_preparation"
                | "admit_backtest"
                | "release_research"
                | "save_private_strategy_draft"
                | "publish_private_strategy_revision"
                | "describe_private_strategy_callback"
                | "build_factor"
        ) || diagnostic::ENABLED
            && matches!(
                operation,
                "prepare_backtest"
                    | "register_data_source"
                    | "publish_data_source"
                    | "disable_data_source"
                    | "import_frozen_bars"
                    | "query_history"
            )
        {
            self.write_ready.map_err(admission_error)?;
            diagnostic::business(self.settings.semantic_store(), self.subject.id())
                .map_err(|error| admission_error(error.into()))?;
        }
        match operation {
            "read_market_bars" => {
                crate::market_source::bars::read(&self.settings, &self.subject, body)
                    .await
                    .map_err(admission_error)
            }
            "preflight_research" | "preflight_backtest" => {
                if !self.subject.requires_source_check() {
                    return Err(admission_error(AdmissionError::Denied));
                }
                diagnostic::business(self.settings.semantic_store(), self.subject.id())
                    .map_err(|error| admission_error(error.into()))?;
                if operation == "preflight_research" {
                    let request = ResearchRequest::from_record(body).map_err(admission_error)?;
                    self.service
                        .preflight_research(&self.subject, &request)
                        .await
                        .map_err(admission_error)
                } else {
                    self.service
                        .preflight_backtest(&self.subject, body)
                        .await
                        .map_err(admission_error)
                }
            }
            "discover_runtime" => {
                if !self.subject.requires_source_check() {
                    return Err(admission_error(AdmissionError::Denied));
                }
                diagnostic::business(self.settings.semantic_store(), self.subject.id())
                    .map_err(|error| admission_error(error.into()))?;
                let profile = match body["purpose"].as_str() {
                    Some("RESEARCH") => None,
                    Some("BACKTEST") => {
                        Some(super::backtest::text(&body["profile"]).map_err(admission_error)?)
                    }
                    _ => return Err(admission_error(AdmissionError::Invalid)),
                };
                crate::runtime_generation::discover(&self.settings, profile)
                    .await
                    .map_err(|error| admission_error(error.into()))
            }
            "list_market_data" | "list_factors" | "list_strategies" => {
                super::directory::list(&self.settings, &self.subject, operation, body)
                    .await
                    .map_err(admission_error)
            }
            "inspect_factor" => super::catalog::inspect_factor(&self.settings, &self.subject, body)
                .await
                .map_err(admission_error),
            "inspect_strategy" => {
                super::strategy_view::inspect(&self.settings, &self.subject, body)
                    .await
                    .map_err(admission_error)
            }
            "register_data_source" | "publish_data_source" | "disable_data_source" => {
                let kind = match operation {
                    "register_data_source" => "CREATE_INTEGRATION",
                    "publish_data_source" => "PUBLISH_INTEGRATION_REVISION",
                    _ => "SET_INTEGRATION_LIFECYCLE",
                };
                self.service
                    .configure_source(&self.subject, kind, body)
                    .await
                    .map_err(admission_error)
            }
            "observe_data_source" => self
                .service
                .observe_source_publication(&self.subject, body)
                .await
                .map_err(admission_error),
            "import_frozen_bars" => crate::market_source::import_frozen_bars(
                &self.subject,
                &self.settings,
                &self.service.writer,
                body,
                None,
            )
            .await
            .map_err(|error| admission_error(error.into())),
            "query_history" => crate::market_source::query_history(
                &self.subject,
                &self.settings,
                &self.service.writer,
                body,
                None,
            )
            .await
            .map_err(|error| admission_error(error.into())),
            "observe_history_acquisition" => {
                exact_fields(body, &["request", "acquisition_id"]).map_err(admission_error)?;
                let id = body["acquisition_id"]
                    .as_str()
                    .ok_or_else(|| admission_error(AdmissionError::Invalid))?;
                crate::market_source::query_history(
                    &self.subject,
                    &self.settings,
                    &self.service.writer,
                    &body["request"],
                    Some(id),
                )
                .await
                .map_err(|error| admission_error(error.into()))
            }
            "observe_frozen_acquisition" => {
                exact_fields(body, &["request", "acquisition_id"]).map_err(admission_error)?;
                let id = body["acquisition_id"]
                    .as_str()
                    .ok_or_else(|| admission_error(AdmissionError::Invalid))?;
                crate::market_source::import_frozen_bars(
                    &self.subject,
                    &self.settings,
                    &self.service.writer,
                    &body["request"],
                    Some(id),
                )
                .await
                .map_err(|error| admission_error(error.into()))
            }
            "seal_references" | "read_references" => {
                let seal = operation == "seal_references";
                exact_fields(
                    body,
                    if seal {
                        &["source", "files"]
                    } else {
                        &["source"]
                    },
                )
                .map_err(admission_error)?;
                Box::pin(crate::market_source::references::acquire(
                    &self.subject,
                    &self.settings,
                    &self.service.writer,
                    &body["source"],
                    body.get("files"),
                ))
                .await
                .map_err(admission_error)
            }
            "list_recorded_revisions" => {
                let mut observer = AuthoritySession::connect(&self.settings)
                    .await
                    .map_err(|e| admission_error(e.into()))?;
                observer
                    .observe(async |tx| {
                        crate::market_source::list_recorded_revisions(tx, &self.subject, body).await
                    })
                    .await
                    .map_err(admission_error)
            }
            "read_recorded_bars" | "validate_backtest_input" => self
                .market_input(operation, body)
                .await
                .map_err(admission_error),
            "issue_research_novelty" | "observe_research_novelty" => {
                let request = ResearchRequest::from_record(body).map_err(admission_error)?;
                self.novelty(&request, operation == "issue_research_novelty")
                    .await
                    .map(decision_response)
                    .map_err(admission_error)
            }
            "prepare_research" | "admit_research" | "release_research" => {
                let request = ResearchRequest::from_record(body).map_err(admission_error)?;
                match operation {
                    "prepare_research" => {
                        self.service.prepare_research(&self.subject, &request).await
                    }
                    "admit_research" => self.service.admit_research(&self.subject, &request).await,
                    _ => self.service.release_research(&self.subject, &request).await,
                }
                .map_err(admission_error)
            }
            "cancel_research" | "cancel_backtest" => {
                let kind = if operation == "cancel_backtest" {
                    RunCommandKind::Backtest
                } else {
                    RunCommandKind::Research
                };
                let original = cancellation_command(body).map_err(admission_error)?;
                self.service
                    .with_writer(async |session| {
                        crate::storage::attempt::request_cancel(
                            session,
                            &self.subject,
                            &original,
                            kind,
                        )
                        .await?;
                        Ok(json!({"command_id":original.as_str(),"cancellation_recorded":true}))
                    })
                    .await
                    .map_err(admission_error)
            }
            "observe_research_preparation" => {
                exact_fields(body, &["preparation_command_id"]).map_err(admission_error)?;
                let preparation =
                    command(&body["preparation_command_id"]).map_err(admission_error)?;
                self.service
                    .observe_research_preparation(&self.subject, &preparation)
                    .await
                    .map_err(admission_error)
            }
            "observe_run" => self.observe_run(body).await.map_err(admission_error),
            "describe_private_strategy_callback" => {
                super::strategy::describe_for_operator(body).map_err(admission_error)
            }
            "observe_private_strategy_draft"
            | "save_private_strategy_draft"
            | "publish_private_strategy_revision"
            | "observe_private_strategy_revision" => self
                .service
                .strategy_operation(&self.subject, operation, body)
                .await
                .map_err(admission_error),
            "advance_backtest_preparation"
            | "read_backtest_preparation"
            | "admit_backtest"
            | "cancel_backtest_preparation" => self
                .service
                .backtest_operation(&self.subject, operation, body)
                .await
                .map_err(admission_error),
            "prepare_backtest" | "observe_backtest_preparation" => {
                exact_fields(body, &["preparation_command_id", "input"])
                    .map_err(admission_error)?;
                let preparation =
                    command(&body["preparation_command_id"]).map_err(admission_error)?;
                if operation == "prepare_backtest" {
                    self.service
                        .prepare_backtest(&self.subject, preparation, &body["input"])
                        .await
                        .map_err(admission_error)
                } else {
                    self.service
                        .observe_backtest_preparation(&self.subject, &preparation, &body["input"])
                        .await
                        .map(backtest_preparation_observation_response)
                        .map_err(admission_error)
                }
            }
            "build_factor" | "observe_factor_ready" => {
                self.factor(body, operation == "build_factor").await
            }
            _ => Err(admission_error(AdmissionError::Invalid)),
        }
    }

    async fn market_input(&self, operation: &str, body: &Value) -> Result<Value, AdmissionError> {
        let validate = operation == "validate_backtest_input";
        let input = &body["input"];
        let mut source = if validate {
            input["source"].clone()
        } else {
            body["source"].clone()
        };
        let original = if validate {
            let original = command(&body["preparation_command_id"])?;
            super::backtest::validate_input(input, &original)?;
            if input["schema_version"] == 2 {
                exact_fields(
                    body,
                    &[
                        "preparation_command_id",
                        "input",
                        "market_data_revision_fingerprint",
                        "bar_semantic",
                        "start_ns",
                        "end_ns",
                    ],
                )?;
                source["kind"] = "RECORDED_REVISION".into();
                for field in [
                    "market_data_revision_fingerprint",
                    "bar_semantic",
                    "start_ns",
                    "end_ns",
                ] {
                    source[field] = body[field].clone();
                }
            } else {
                exact_fields(body, &["preparation_command_id", "input"])?;
            }
            Some(original)
        } else {
            exact_fields(body, &["source"])?;
            crate::market_source::recorded_parts(&source)?;
            None
        };
        let mut observer = AuthoritySession::connect(&self.settings).await?;
        let selection = observer
            .observe(async |tx| {
                if let Some(command) = &original {
                    AdmissionService::read_accepted_backtest_input(
                        tx,
                        &self.subject,
                        command,
                        input,
                    )
                    .await?;
                }
                crate::market_source::select_recorded_bars(tx, &self.subject, &source).await
            })
            .await?;
        let mut memory = crate::worker::history_memory()?;
        let recorded = selection
            .read_for_market(
                &mut memory,
                (validate && input["market"] == "BINANCE_SPOT")
                    .then_some(self.settings.semantic_store()),
                validate && input["schema_version"] == 4,
            )
            .await?;
        observer
            .observe(async |tx| {
                crate::market_source::check_backtest_source_access(tx, &self.subject, &source).await
            })
            .await?;
        use crate::market_source::RecordedInput;
        use onlyalpha_domain::base::OnlyDomainModel;
        if !validate {
            let RecordedInput::Flat(bars) = recorded.bars else {
                return Err(AdmissionError::Corrupt);
            };
            return Ok(
                json!({"source":source,"evidence":recorded.evidence,"bar_fact_ids":recorded.fact_ids,
                "bars":bars.iter().map(OnlyDomainModel::to_record).collect::<Vec<_>>()}),
            );
        }
        let minutes = match &recorded.bars {
            RecordedInput::Minute { .. } => 1,
            RecordedInput::Flat(bars) => u16::try_from(
                bars.first()
                    .ok_or(AdmissionError::MissingEvidence)?
                    .bar_type()
                    .semantic()
                    .stride_minutes()
                    .map_err(|_| AdmissionError::Invalid)?,
            )
            .map_err(|_| AdmissionError::Invalid)?,
        };
        let runtime = RuntimeGenerations::open(&self.root, self.settings.semantic_store())?;
        let dynamic = if input["schema_version"] == 4 {
            let strategy = observer
                .observe(async |tx| {
                    super::strategy::manual_strategy(tx.sql(), &self.subject, &input["origin"])
                        .await
                })
                .await?;
            Some(
                crate::worker::minute::calculation::run_model(
                    input["profile"].as_str().ok_or(AdmissionError::Invalid)?,
                    &recorded.simulation,
                    &strategy.definition(),
                    input.get("initial_cash"),
                    source["start_ns"].as_i64().ok_or(AdmissionError::Invalid)?,
                    source["end_ns"].as_i64().ok_or(AdmissionError::Invalid)?,
                )
                .map_err(|_| AdmissionError::Invalid)?,
            )
        } else {
            None
        };
        let (release, result) = runtime.validate_backtest_bars(
            input["release_manifest_fingerprint"]
                .as_str()
                .ok_or(AdmissionError::Invalid)?,
            source["instrument_id"]
                .as_str()
                .ok_or(AdmissionError::Invalid)?,
            minutes,
            source["start_ns"].as_i64().ok_or(AdmissionError::Invalid)?
                ..source["end_ns"].as_i64().ok_or(AdmissionError::Invalid)?,
            &recorded.bars,
            dynamic.as_ref(),
        )?;
        observer
            .observe(async |tx| {
                crate::runtime_generation::require_issued(tx, &release)
                    .await
                    .map_err(AdmissionError::from)
            })
            .await?;
        if source["kind"] == "RECORDED_RANGE" {
            return Ok(
                json!({"release_manifest_fingerprint":input["release_manifest_fingerprint"],
                "source":source,"evidence":recorded.evidence,"bar_count":recorded.bars.len(),
                "bar_fact_ids":recorded.fact_ids,"rule_validation":result}),
            );
        }
        Ok(
            json!({"release_manifest_fingerprint":input["release_manifest_fingerprint"],
            "market_data_revision_fingerprint":source["market_data_revision_fingerprint"],
            "acquisition_id":recorded.evidence["acquisition_id"],"seal_id":recorded.evidence["catalog"]["seal"]["seal_id"],
            "segment_ids":recorded.evidence["segments"].as_array().ok_or(AdmissionError::Corrupt)?.iter().map(|s|s["segment_id"].clone()).collect::<Vec<_>>(),
            "bar_count":recorded.bars.len(),"bar_fact_ids":recorded.fact_ids,"rule_validation":result}),
        )
    }

    async fn novelty(
        &self,
        request: &ResearchRequest,
        issue: bool,
    ) -> Result<Decision, AdmissionError> {
        let command = request.command_id();
        let namespace = self.settings.semantic_store();
        if issue {
            let subject = self.service.resolve_novelty(&self.subject, request).await?;
            let owner = NoveltyAuthority::open_history(&self.root, namespace)?;
            self.service
                .with_writer(async |session| {
                    if diagnostic::ENABLED {
                        let generation = request.generation()?;
                        session
                            .observe(async |authority| {
                                crate::storage::attempt::check_scope(authority, generation).await
                            })
                            .await?;
                    }
                    Ok(owner.issue(session, command, &subject).await?)
                })
                .await
        } else {
            let subject = self
                .service
                .resolve_observed_novelty(&self.subject, request)
                .await?;
            let owner = NoveltyAuthority::open_history(&self.root, namespace)?;
            let mut observer = AuthoritySession::connect(&self.settings)
                .await
                .map_err(|_| AdmissionError::Unavailable)?;
            Ok(owner.observe(&mut observer, command, &subject).await?)
        }
    }

    async fn observe_run(&self, body: &Value) -> Result<Value, AdmissionError> {
        exact_fields(body, &["command_id", "kind"])?;
        let original = command(&body["command_id"])?;
        let kind = match body["kind"].as_str() {
            Some("RESEARCH") => RunCommandKind::Research,
            Some("BACKTEST") => RunCommandKind::Backtest,
            _ => return Err(AdmissionError::Invalid),
        };
        let result = self.service.observe(&self.subject, original, kind).await?;
        Ok(observation_response(result))
    }

    async fn published_factor(
        &self,
        body: &Value,
    ) -> Result<(PublishedFactor, BTreeMap<String, FactorParameter>), Value> {
        exact_fields(
            body,
            &[
                "factor_confirmation_command_id",
                "factor_publication_command_id",
                "parameters",
            ],
        )
        .map_err(admission_error)?;
        let confirmation =
            command(&body["factor_confirmation_command_id"]).map_err(admission_error)?;
        let publication =
            command(&body["factor_publication_command_id"]).map_err(admission_error)?;
        let parameters = parse_parameters(&body["parameters"]).map_err(admission_error)?;
        let confirmed = self
            .factors
            .observe_confirmation(&self.subject, &confirmation)
            .await
            .map_err(factor_confirmation_error)?;
        let published = self
            .factors
            .observe_publication(&self.subject, &publication, &confirmed)
            .await
            .map_err(factor_confirmation_error)?;
        Ok((published, parameters))
    }

    async fn factor(&self, body: &Value, build: bool) -> Result<Value, Value> {
        let (published, parameters) = self.published_factor(body).await?;
        let service = FactorBuildService::from_env().map_err(build_error)?;
        let ready = if build {
            service.build(&self.subject, &published, &parameters).await
        } else {
            service.ready(&self.subject, &published, &parameters).await
        }
        .map_err(build_error)?;
        Ok(certificate(&ready))
    }

    pub(super) async fn product_strategy(
        &self,
        op: &str,
        body: &Value,
        write: bool,
        manager: &crate::memory::MemoryManager,
    ) -> Result<Value, Value> {
        if !self.subject.requires_source_check() {
            return Err(admission_error(AdmissionError::Denied));
        }
        if write {
            self.write_ready.map_err(admission_error)?;
            diagnostic::business(self.settings.semantic_store(), self.subject.id())
                .map_err(|e| admission_error(e.into()))?;
        }
        Box::pin(super::strategy::author_strategy(
            &self.service,
            &self.subject,
            op,
            body,
            manager,
        ))
        .await
    }

    pub(super) async fn product_build(&self, body: &Value, submit: bool) -> Result<Value, Value> {
        if !self.subject.requires_source_check() {
            return Err(admission_error(AdmissionError::Denied));
        }
        exact_fields(
            body,
            &[
                "factor",
                "factor_revision_fingerprint",
                "builder_artifact_fingerprint",
            ],
        )
        .map_err(admission_error)?;
        let (published, parameters) = self.published_factor(&body["factor"]).await?;
        let artifact = crate::factor_build::executable_fingerprint().map_err(build_error)?;
        check_build_target(body, submit, published.revision_fingerprint(), artifact)
            .map_err(admission_error)?;
        let service = FactorBuildService::from_env().map_err(build_error)?;
        if submit {
            self.write_ready.map_err(admission_error)?;
            diagnostic::business(self.settings.semantic_store(), self.subject.id())
                .map_err(|error| admission_error(error.into()))?;
            match service.build(&self.subject, &published, &parameters).await {
                Ok(ready) => return Ok(build_report(BuildState::Ready, &ready)),
                // 只有独立读连接核对到已提交的失败原件后才交付 FAILED。
                Err(BuildError::CertificationFailed) => {}
                Err(error) => return Err(build_error(error)),
            }
        }
        let (state, plan) = service
            .observe(&self.subject, &published, &parameters)
            .await
            .map_err(build_error)?;
        if submit && state != BuildState::Failed {
            return Err(build_error(BuildError::Corrupt));
        }
        Ok(build_report(state, plan.binding()))
    }
}

fn check_build_target(
    body: &Value,
    submit: bool,
    revision: &str,
    artifact: &str,
) -> Result<(), AdmissionError> {
    let requested = &body["builder_artifact_fingerprint"];
    if body["factor_revision_fingerprint"] != revision
        || ((submit || !requested.is_null()) && requested != artifact)
    {
        return Err(AdmissionError::Conflict);
    }
    Ok(())
}

fn build_report(state: BuildState, binding: &ReadyFactorBinding) -> Value {
    let phase = match state {
        BuildState::NotObserved => "NOT_OBSERVED",
        BuildState::Building => "BUILDING",
        BuildState::Failed => "FAILED",
        BuildState::Ready => "READY",
    };
    json!({
        "state":phase, "factor_revision_fingerprint":binding.revision_fingerprint(),
        "builder_artifact_fingerprint":binding.builder_artifact(),
        "requested_parameters_fingerprint":binding.requested_parameters_fingerprint(),
        "parameters_fingerprint":binding.parameters_fingerprint(),
        "failure_code":(state == BuildState::Failed).then_some("FACTOR_CERTIFICATION_FAILED"),
        "certificate":(state == BuildState::Ready).then(|| certificate(binding))
    })
}

#[test]
fn factor_build_pins_original_input_and_only_releases_ready_evidence() {
    use crate::factor_build::PreparedBuild;
    let source = include_str!("../../examples/tb-lib/indicator/sma.json");
    let published = PublishedFactor::test_publication("sma", source);
    let revision = published.revision_fingerprint();
    let artifact = "a".repeat(64);
    let mut body =
        json!({"factor_revision_fingerprint":revision, "builder_artifact_fingerprint":null});
    assert!(check_build_target(&body, false, revision, &artifact).is_ok());
    assert!(check_build_target(&body, true, revision, &artifact).is_err());
    body["builder_artifact_fingerprint"] = json!(&artifact);
    for submit in [true, false] {
        assert!(check_build_target(&body, submit, revision, &artifact).is_ok());
        assert!(check_build_target(&body, submit, revision, &"b".repeat(64)).is_err());
        assert!(check_build_target(&body, submit, &"c".repeat(64), &artifact).is_err());
    }
    let plan = |n| {
        PreparedBuild::new(
            &artifact,
            &published,
            source,
            &BTreeMap::from([("period".into(), FactorParameter::Integer(n))]),
        )
        .unwrap()
    };
    let fast = plan(5);
    fast.certify().unwrap();
    for phase in [
        BuildState::NotObserved,
        BuildState::Building,
        BuildState::Failed,
    ] {
        let report = build_report(phase, fast.binding());
        assert!(report["certificate"].is_null());
        assert_eq!(
            report["failure_code"].is_string(),
            phase == BuildState::Failed
        );
    }
    let ready = build_report(BuildState::Ready, fast.binding());
    assert_eq!(ready["certificate"], certificate(fast.binding()));
    assert_eq!(ready, build_report(BuildState::Ready, plan(5).binding()));
    assert_ne!(
        ready["requested_parameters_fingerprint"],
        build_report(BuildState::Ready, plan(20).binding())["requested_parameters_fingerprint"]
    );
}

fn certificate(ready: &ReadyFactorBinding) -> Value {
    json!({
        "factor_id": ready.factor_id(),
        "factor_revision_fingerprint": ready.revision_fingerprint(),
        "source_sha256": ready.source_sha256(),
        "expression_sha256": ready.expression_sha256(),
        "program_fingerprint": ready.program_fingerprint(),
        "parameters_fingerprint": ready.parameters_fingerprint(),
        "certificate_fingerprint": ready.certificate_fingerprint(),
        "proof_fingerprint": ready.proof_fingerprint(),
        "requested_parameters_fingerprint": ready.requested_parameters_fingerprint(),
        "builder_artifact_fingerprint": ready.builder_artifact(),
        "interface_fingerprint": ready.interface_fingerprint(),
    })
}

fn observation_response(result: AdmissionObservation) -> Value {
    match result {
        AdmissionObservation::Accepted { receipt } => {
            json!({"state":"ACCEPTED","receipt":receipt})
        }
        AdmissionObservation::NotAccepted {
            observed_at_unix_ms,
        } => {
            json!({"state":"NOT_ACCEPTED","observed_at_unix_ms":observed_at_unix_ms})
        }
        AdmissionObservation::Unresolved => json!({"state":"UNRESOLVED"}),
    }
}

fn backtest_preparation_observation_response(result: BacktestPreparationObservation) -> Value {
    match result {
        BacktestPreparationObservation::Accepted { receipt } => {
            json!({"state":"ACCEPTED","receipt":receipt})
        }
        BacktestPreparationObservation::NoPreparationForSubject {
            observed_at_unix_ms,
        } => {
            json!({"state":"NO_PREPARATION_FOR_SUBJECT","observed_at_unix_ms":observed_at_unix_ms})
        }
        BacktestPreparationObservation::Unresolved => json!({"state":"UNRESOLVED"}),
    }
}

fn command(value: &Value) -> Result<CommandId, AdmissionError> {
    CommandId::parse(value.as_str().ok_or(AdmissionError::Invalid)?)
}

pub(crate) fn exact_fields(value: &Value, fields: &[&str]) -> Result<(), AdmissionError> {
    let record = value.as_object().ok_or(AdmissionError::Invalid)?;
    if record.len() != fields.len() || fields.iter().any(|field| !record.contains_key(*field)) {
        return Err(AdmissionError::Invalid);
    }
    Ok(())
}

pub(super) fn parse_parameters(
    value: &Value,
) -> Result<BTreeMap<String, FactorParameter>, AdmissionError> {
    let parameters = value.as_object().ok_or(AdmissionError::Invalid)?;
    if parameters.len() > 32 {
        return Err(AdmissionError::Invalid);
    }
    parameters
        .iter()
        .map(|(name, value)| {
            let parameter = if let Some(integer) = value.as_u64() {
                FactorParameter::Integer(integer)
            } else if let Some(decimal) = value.as_str().filter(|value| value.len() <= 128) {
                FactorParameter::Decimal(decimal.parse().map_err(|_| AdmissionError::Invalid)?)
            } else {
                return Err(AdmissionError::Invalid);
            };
            Ok((name.to_owned(), parameter))
        })
        .collect()
}

fn decision_response(decision: Decision) -> Value {
    json!({
        "decision_group_fingerprint": decision.group_fingerprint(),
        "decision_fingerprint": decision.decision_fingerprint(),
        "outcome": decision.outcome(),
    })
}

pub(crate) fn cancellation_command(body: &Value) -> Result<CommandId, AdmissionError> {
    exact_fields(body, &["command_id"])?;
    command(&body["command_id"])
}

pub(crate) fn admission_error(error: AdmissionError) -> Value {
    let code = match error {
        AdmissionError::Invalid => "INVALID",
        AdmissionError::Configuration(_) => "CONFIGURATION",
        AdmissionError::Denied => "DENIED",
        AdmissionError::MissingEvidence => "MISSING_EVIDENCE",
        AdmissionError::InputBudgetExceeded => "RESEARCH_INPUT_BINDING_BUDGET_EXCEEDED",
        AdmissionError::NoveltyExtensionMissing => "NOVELTY_EXTENSION_MISSING",
        AdmissionError::Corrupt => "CORRUPT",
        AdmissionError::Unavailable => "UNAVAILABLE",
        AdmissionError::Conflict => "CONFLICT",
        AdmissionError::OutcomeUnknown => "OUTCOME_UNKNOWN",
    };
    json!({"code":code,"message":error.to_string()})
}

fn factor_confirmation_error(error: FactorConfirmationError) -> Value {
    admission_error(error.into())
}

fn build_error(error: BuildError) -> Value {
    let code = match error {
        BuildError::Denied => "DENIED",
        BuildError::Unavailable => "UNAVAILABLE",
        BuildError::OutcomeUnknown => "OUTCOME_UNKNOWN",
        BuildError::Corrupt => "CORRUPT",
        BuildError::MissingPublicationEvidence => "MISSING_EVIDENCE",
        BuildError::NotReady => "NOT_READY",
        BuildError::InvalidParameters => "INVALID_PARAMETERS",
        BuildError::UnsupportedCertification => "UNSUPPORTED_CERTIFICATION",
        BuildError::CertificationFailed => "CERTIFICATION_FAILED",
    };
    json!({"code":code,"message":error.to_string()})
}
