//! Exact preparation and Research admission over the existing finite-job authorities.

use std::{collections::BTreeMap, path::PathBuf};

use onlyalpha_calculation::factor_expr::FactorExpr;
use onlyalpha_domain::base::OnlyDomainModel;
use onlyalpha_json::{Value, json};
use onlyalpha_runtime::research::time_series::{Sampling, Study};

use super::{
    AdmissionError as Error, AdmissionService, AuthenticatedSubject, CommandId, RunCommandKind,
};
use crate::{
    factor_build::{
        BuildError, FactorBuildService, FactorParameter, PreparedBuild, ReadyFactorBinding,
        executable_fingerprint,
    },
    factor_confirmation::{FactorConfirmationError, PublishedFactor, load_confirmed_publication},
    market_source::{recheck_sealed_source, verify_sealed_source},
    research_dataset::{DatasetError, DatasetStore, DatasetWindow, MaterializedDataset},
    research_novelty::{Error as NoveltyError, NoveltyAuthority, NoveltySubject},
    runtime_generation::{
        AuthoringGeneration, Error as GenerationError, RuntimeGenerations, RuntimeInputHold,
    },
    storage::{
        AuthoritySession, AuthorityTransaction, ClickHouseSettings, OriginalPreparation,
        admission_receipt, canonical, consume_research_reservation, finish_research_preparation,
        insert_receipt, preparation_identity_taken, prepare_original, read_preparation,
        read_preparation_record, read_ready_factor, research_run_id, stamp,
    },
};

type Result<T> = std::result::Result<T, Error>;
mod execution;
mod preparation;
pub(crate) use execution::Execution;
use preparation::reserve_inputs;

struct Reopened {
    hold: RuntimeInputHold,
    published: PublishedFactor,
    dataset: MaterializedDataset,
    expression: FactorExpr,
}
const CREATE: &str = "CREATE_RESEARCH_RUN";
const KIND: RunCommandKind = RunCommandKind::Research;
const BAR_NS: i64 = 60_000_000_000;

/// Decode only the parameters chosen before authorization. Intervals, metrics and
/// family size are derived by the Runtime from the approved observation window.
pub(crate) fn study_for(input: &Value) -> Result<Study> {
    let sampling = &input["sampling"];
    super::exact_fields(
        sampling,
        &[
            "expected_block_length",
            "replicates",
            "confidence_bps",
            "seed",
        ],
    )?;
    let count = |value: &Value| {
        value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Error::Invalid)
    };
    let encoded = sampling["seed"].as_str().ok_or(Error::Invalid)?;
    if encoded.len() != 64
        || !encoded
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::Invalid);
    }
    let mut seed = [0; 32];
    for (byte, pair) in seed.iter_mut().zip(encoded.as_bytes().chunks_exact(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).map_err(|_| Error::Invalid)?, 16)
            .map_err(|_| Error::Invalid)?;
    }
    Study::new(
        input["observations_start_ns"]
            .as_i64()
            .ok_or(Error::Invalid)?,
        input["observations_end_ns"]
            .as_i64()
            .ok_or(Error::Invalid)?,
        BAR_NS,
        count(&input["forecast_bars"])?,
        Sampling {
            expected_block_length: count(&sampling["expected_block_length"])?,
            replicates: count(&sampling["replicates"])?,
            confidence_bps: u16::try_from(count(&sampling["confidence_bps"])?)
                .map_err(|_| Error::Invalid)?,
            seed,
        },
    )
    .map_err(|_| Error::Invalid)
}

pub(crate) struct ResearchRequest {
    command: CommandId,
    preparation: CommandId,
    confirmation: CommandId,
    publication: CommandId,
    parameters: BTreeMap<String, FactorParameter>,
    input: Value,
}

impl ResearchRequest {
    pub(crate) fn from_record(record: &Value) -> Result<Self> {
        const KEYS: &[&str] = &[
            "command_id",
            "preparation_command_id",
            "factor_confirmation_command_id",
            "factor_publication_command_id",
            "source_revision_fingerprint",
            "source_scope",
            "observations_start_ns",
            "observations_end_ns",
            "forecast_bars",
            "sampling",
            "parameters",
            "runtime_generation_fingerprint",
        ];
        if record
            .as_object()
            .is_none_or(|object| object.len() != KEYS.len())
            || KEYS.iter().any(|key| record.get(*key).is_none())
        {
            return Err(Error::Invalid);
        }
        let command = CommandId::parse(text(&record["command_id"])?)?;
        let preparation = CommandId::parse(text(&record["preparation_command_id"])?)?;
        if command == preparation {
            return Err(Error::Invalid);
        }
        pin(&record["source_revision_fingerprint"])?;
        pin(&record["runtime_generation_fingerprint"])?;
        let mut input = record.clone();
        input
            .as_object_mut()
            .ok_or(Error::Invalid)?
            .remove("command_id");
        input["research_command_id"] = json!(command.as_str());
        let request = Self {
            command,
            preparation,
            confirmation: CommandId::parse(text(&record["factor_confirmation_command_id"])?)?,
            publication: CommandId::parse(text(&record["factor_publication_command_id"])?)?,
            parameters: super::operator::parse_parameters(&record["parameters"])?,
            input,
        };
        request.window(0)?;
        study_for(&request.input)?;
        Ok(request)
    }

    pub(crate) fn command_id(&self) -> &CommandId {
        &self.command
    }

    pub(super) fn preparation_id(&self) -> &CommandId {
        &self.preparation
    }

    fn window(&self, warmup: usize) -> Result<DatasetWindow> {
        let start = self.input["observations_start_ns"]
            .as_i64()
            .ok_or(Error::Invalid)?;
        let end = self.input["observations_end_ns"]
            .as_i64()
            .ok_or(Error::Invalid)?;
        let forecast = self.input["forecast_bars"].as_u64().ok_or(Error::Invalid)?;
        if start <= 0
            || start % BAR_NS != 0
            || end % BAR_NS != 0
            || end
                .checked_sub(start)
                .is_none_or(|width| !(4 * BAR_NS..=1_440 * BAR_NS).contains(&width))
            || !(1..=i64::div_euclid(end - start, BAR_NS) as u64 / 2 - 1).contains(&forecast)
        {
            return Err(Error::Invalid);
        }
        Ok(DatasetWindow {
            observations_start_ns: start,
            observations_end_ns: end,
            warmup_rows: warmup,
            forecast_bars: forecast as usize,
        })
    }

    pub(super) fn generation(&self) -> Result<&str> {
        pin(&self.input["runtime_generation_fingerprint"])
    }

    fn fingerprint(&self, subject: &AuthenticatedSubject) -> Result<String> {
        digest(&json!({
            "contract":"ONLYALPHA_NATIVE_RESEARCH_RUN_COMMAND_V2", "owner":subject.id(), "input":self.input,
        }))
    }
}

impl AdmissionService {
    pub(crate) async fn resolve_novelty(
        &self,
        subject: &AuthenticatedSubject,
        request: &ResearchRequest,
    ) -> Result<NoveltySubject> {
        self.resolve(subject, request, true).await
    }

    pub(crate) async fn resolve_observed_novelty(
        &self,
        subject: &AuthenticatedSubject,
        request: &ResearchRequest,
    ) -> Result<NoveltySubject> {
        self.resolve(subject, request, false).await
    }

    async fn resolve(
        &self,
        subject: &AuthenticatedSubject,
        request: &ResearchRequest,
        loaded: bool,
    ) -> Result<NoveltySubject> {
        crate::runtime_generation::diagnostic::request(
            self.settings.semantic_store(),
            subject.id(),
            RunCommandKind::Research,
            request.preparation.as_str(),
            &request.command,
        )?;
        let _memory = reserve_inputs()?;
        let root = semantic_root()?;
        let mut reader = AuthoritySession::connect(&self.settings).await?;
        let original = reader
            .control_snapshot(async |tx| request.original(tx, subject).await)
            .await?;
        let frozen = &original.outputs;
        self.verify_frozen(&mut reader, subject, request, &root, frozen, loaded)
            .await?;
        reader
            .control_snapshot(async |tx| {
                let current = request.original(tx, subject).await?;
                if current.accepted != original.accepted || current.outputs != *frozen {
                    return Err(Error::Conflict);
                }
                novelty_subject_for_run_spec(&frozen["specification"])
            })
            .await
    }

    pub(crate) async fn admit_research(
        &self,
        subject: &AuthenticatedSubject,
        request: &ResearchRequest,
    ) -> Result<Value> {
        crate::runtime_generation::diagnostic::request(
            self.settings.semantic_store(),
            subject.id(),
            RunCommandKind::Research,
            request.preparation.as_str(),
            &request.command,
        )?;
        let root = semantic_root()?;
        let fingerprint = request.fingerprint(subject)?;
        let _memory = reserve_inputs()?;
        // 重复受理仍属于写命令。只在原写会话内切换 job_reader 复核回执，
        // 子角色失败必须撤销该会话。已受理时不要求旧映像重新执行。
        let (original, receipt) = self
            .with_writer(async |session| {
                session
                    .observe(async |tx| {
                        tx.lock_commands([&request.command, &request.preparation])
                            .await?;
                        let original = request.original(tx, subject).await?;
                        if original.outputs.is_null() {
                            return Err(Error::MissingEvidence);
                        }
                        let receipt = admission_receipt(
                            tx,
                            subject,
                            &request.command,
                            KIND,
                            &original.accepted,
                            &original.outputs,
                            Some(&fingerprint),
                        )
                        .await?;
                        Ok((original, receipt))
                    })
                    .await
            })
            .await?;
        if let Some(receipt) = receipt {
            return Ok(receipt);
        }
        let frozen = &original.outputs;
        let image = pin(&frozen["specification"]["execution_binding"]["artifact_sha256"])?;
        if executable_fingerprint()? != image {
            return Err(Error::Conflict);
        }
        let mut reader = AuthoritySession::connect(&self.settings).await?;
        let reopened = self
            .verify_frozen(&mut reader, subject, request, &root, frozen, true)
            .await?
            .ok_or(Error::MissingEvidence)?;
        let run_id = reopened.hold.work_id().clone();
        let published = reopened.published;
        drop((reopened.hold, reopened.dataset, reopened.expression));
        let generation = request.generation()?;
        let proof = RuntimeGenerations::open(&root, self.settings.semantic_store())?
            .verify_execution(
                KIND,
                &run_id,
                subject.id(),
                generation,
                &frozen["runtime_work_binding"],
            )?;
        let run = run_id.as_str();
        let evaluation = novelty_subject_for_run_spec(&frozen["specification"])?;
        let (specification, spec_fp) = canonical(&frozen["specification"])?;
        let binding = frozen_binding(subject, self.settings.semantic_store(), run, frozen)?;
        let (binding_body, binding_fp) = canonical(&binding)?;
        if binding_body.len() > crate::storage::attempt::BINDING_LIMIT {
            return Err(Error::InputBudgetExceeded);
        }
        let mut prepared = frozen.clone();
        prepared["frozen_binding"] = binding;
        self.with_writer(async |session| {
            let (receipt, _held) = session.durable(async |authority| {
                request.lock(authority, subject).await?;
                let tx = authority.sql();
                let current = request.original(authority, subject).await?;
                if current.accepted != original.accepted || current.outputs != *frozen {
                    return Err(Error::Conflict);
                }
                let document = &current.accepted;
                if let Some(receipt) = admission_receipt(authority, subject, &request.command,
                    KIND, document, frozen, Some(&fingerprint)).await? {
                    return Ok((receipt, None));
                }
                request.check_pending(authority).await?;
                let sealed = &frozen["dataset_manifest"]["provenance"][0]["source_metadata"]["sealed_input"];
                request.recheck(authority, subject, &published, &sealed["evidence"], &sealed["segments"]).await?;
                let novelty = NoveltyAuthority::open(&root, self.settings.semantic_store())?;
                let action = novelty.authorize_action(authority, &request.command, &evaluation).await?;
                // 原主题与来源前沿先加锁，最后只核实代际原件未变化并持锁至提交。
                proof.verify_identity(KIND, &run_id, subject.id(), generation, &current.outputs["runtime_work_binding"])?;
                let runtime = proof.hold()?;
                let parent = action.parent_record(&fingerprint, run)?;
                let admission = pin(&parent["admission_fingerprint"])?;
                let (at, _) = stamp(tx).await?;
                if crate::runtime_generation::diagnostic::ENABLED {
                    let ordered: bool = tx
                        .query_one(
                            "SELECT NOT EXISTS (
                                SELECT FROM public.research_run
                                WHERE state IN ('QUEUED','RUNNING','CANCEL_REQUESTED')
                                  AND (queued_at,run_id) >= ($1::text::timestamptz,$2::text::uuid)
                            )",
                            &[&at, &run],
                        )
                        .await
                        .map_err(|_| Error::Unavailable)?
                        .get(0);
                    if !ordered {
                        return Err(Error::Conflict);
                    }
                }
                let auth = json!({
                    "schema_version":1,"contract":"ONLYALPHA_FACTOR_RESEARCH_AUTHORIZATION_V1",
                    "actor_id":subject.id(),"command_id":request.command.as_str(),"command_fingerprint":fingerprint,
                    "semantic_store_id":self.settings.semantic_store(), "run_id":run,
                    "factor_id":frozen["authoring"]["factor"]["factor_id"],
                    "factor_proposal_fingerprint":frozen["authoring"]["factor"]["proposal_fingerprint"],
                    "factor_confirmation_command_id":request.confirmation.as_str(),
                    "factor_revision_fingerprint":frozen["authoring"]["factor"]["revision_fingerprint"],
                    "specification_fingerprint":spec_fp, "novelty_admission_fingerprint":admission,
                    "request":request.input,"prepared_inputs":prepared, "accepted_at":at,
                });
                let (auth_body, auth_fp) = canonical(&auth)?;
                consume_research_reservation(
                    tx, subject, &request.preparation, &request.command, &fingerprint,
                ).await?;
                tx.execute(
                    "INSERT INTO public.research_run(run_id,revision,state,specification_schema_version,
                        specification_fingerprint,specification_payload,admission_resolution_fingerprint,
                        queued_at,calculation_execution_evidence_fingerprints,origin_kind)
                     VALUES ($1::text::uuid,0,'QUEUED',6,$2,$3,$4,$5::text::timestamptz,ARRAY[]::text[],'GENERAL')",
                    &[&run, &spec_fp, &specification, &admission, &at],
                ).await.map_err(db_write)?;
                action.persist(authority, &fingerprint, run).await?;
                tx.execute(
                    "INSERT INTO public.research_factor_study_authorization(run_id,command_id,fingerprint,payload)
                     VALUES ($1::text::uuid,$2::text::uuid,$3,$4)",
                    &[&run, &request.command.as_str(), &auth_fp, &auth_body],
                ).await.map_err(db_write)?;
                authority.job_publisher(async |tx| {
                    tx.execute(
                        "INSERT INTO public.job_frozen_binding(job_kind,run_id,namespace_id,owner_id,
                            specification_fingerprint,admission_fingerprint,binding_fingerprint,payload)
                         VALUES ('RESEARCH',$1::text::uuid,$2::text::uuid,$3,$4,$5,$6,$7)",
                        &[&run,&self.settings.semantic_store(),&subject.id(),&spec_fp,&admission,&binding_fp,&binding_body],
                    ).await.map_err(db_write)?;
                    Ok::<_, Error>(())
                }).await?;
                insert_receipt(tx, &request.command, CREATE, &fingerprint, "RESEARCH_RUN", run, &at).await?;
                let receipt = admission_receipt(authority, subject, &request.command, KIND,
                    document, frozen, Some(&fingerprint)).await?.ok_or(Error::MissingEvidence)?;
                // Returning guards through durable() retains the source and work
                // barriers through the COMMIT result, including unknown outcomes.
                Ok((receipt, Some((runtime, action))))
            }).await?;
            Ok(receipt)
        }).await
    }

    async fn verify_frozen(
        &self,
        reader: &mut AuthoritySession,
        subject: &AuthenticatedSubject,
        request: &ResearchRequest,
        root: &std::path::Path,
        frozen: &Value,
        loaded: bool,
    ) -> Result<Option<Reopened>> {
        if frozen.is_null() {
            return Err(Error::MissingEvidence);
        }
        let materialization = text(&frozen["materialization_id"])?;
        let window = request.window(
            usize::try_from(frozen["warmup_rows"].as_u64().ok_or(Error::Corrupt)?)
                .map_err(|_| Error::Corrupt)?,
        )?;
        window.validate_scope(&request.input["source_scope"])?;
        let source = request.source(reader).await?;
        let dataset = DatasetStore::open(root)?
            .load_exact(materialization, window, &source)
            .await;
        drop(source);
        let rebuilt = verified_dataset(dataset, frozen)?;
        let run = CommandId::parse(&research_run_id(&request.command))?;
        let runtime = RuntimeGenerations::open(root, self.settings.semantic_store())?;
        let observed = runtime.observe_work(
            RunCommandKind::Research,
            subject,
            &run,
            request.generation()?,
        )?;
        if observed["binding"] != frozen["runtime_work_binding"]
            || observed["binding"]["actor"] != subject.id()
        {
            return Err(Error::Corrupt);
        }
        if !loaded {
            return Ok(None);
        }
        let published = reader
            .control_snapshot(async |tx| {
                load_confirmed_publication(
                    tx.sql(),
                    subject,
                    &request.confirmation,
                    &request.publication,
                )
                .await
            })
            .await?;
        let build = PreparedBuild::new(
            executable_fingerprint()?,
            &published,
            published.source_text(),
            &request.parameters,
        )?;
        let ready = read_ready_factor(&self.settings, &build).await?;
        let expr = build.expression();
        if request.window(expr.minimum_observations().saturating_sub(1))? != window {
            return Err(Error::Corrupt);
        }
        let hold = runtime.hold_work(
            RunCommandKind::Research,
            subject,
            &run,
            request.generation()?,
        )?;
        let exact = hold.authoring_generation(subject, &published, &ready)?;
        if prepared(
            &published,
            &ready,
            &exact,
            expr,
            &rebuilt,
            window,
            &observed["binding"],
            &study_for(&request.input)?,
        )? != *frozen
        {
            return Err(Error::Corrupt);
        }
        Ok(Some(Reopened {
            hold,
            published,
            dataset: rebuilt,
            expression: expr.clone(),
        }))
    }
}

// 受理和 Worker 都必须先取得已确认且匹配原冻结记录的 Dataset。
fn verified_dataset(
    reopened: std::result::Result<MaterializedDataset, DatasetError>,
    frozen: &Value,
) -> Result<MaterializedDataset> {
    let dataset = reopened?;
    if dataset.manifest() != &frozen["dataset_manifest"]
        || dataset.lineage() != &frozen["dataset_lineage"]
        || dataset.snapshot_fingerprint() != frozen["specification"]["dataset_snapshot_fingerprint"]
    {
        return Err(Error::Corrupt);
    }
    Ok(dataset)
}

pub(super) fn request_matches(request: &ResearchRequest, id: &str, document: &Value) -> Result<()> {
    if id != request.preparation.as_str() || document["input"] != request.input {
        Err(Error::Conflict)
    } else if document["command_id"] != id
        || document["factor_confirmation"]["confirmation_command_id"]
            != request.confirmation.as_str()
        || document["factor_confirmation"]["publication_command_id"] != request.publication.as_str()
        || document["study"] != study_for(&request.input)?.to_record()
    {
        Err(Error::Corrupt)
    } else {
        Ok(())
    }
}

fn prepared(
    factor: &PublishedFactor,
    ready: &ReadyFactorBinding,
    authoring: &AuthoringGeneration,
    expression: &FactorExpr,
    dataset: &MaterializedDataset,
    window: DatasetWindow,
    work_binding: &Value,
    study: &Study,
) -> Result<Value> {
    let observations = (window.observations_end_ns - window.observations_start_ns) / BAR_NS;
    if dataset.bars().len().checked_sub(window.warmup_rows) != Some(observations as usize) {
        return Err(Error::Invalid);
    }
    let record = authoring.record();
    let execution = &record["execution_binding"];
    let graph = expression.fingerprint();
    let label = study.target().map_err(|_| Error::Invalid)?;
    let study = study.to_record();
    let label = json!({
        "contract":"CLOSE_FORWARD_RETURN_V1","canonical":label.canonical(),
        "fingerprint":label.fingerprint(),"horizon_bars":window.forecast_bars,
    });
    let specification = json!({
        "schema_version":6, "kind":"TIME_SERIES_FACTOR_RESEARCH",
        "candidate":{"expression":expression.canonical(),"graph_fingerprint":graph,"output_name":"value"},
        "revision":record["factor"], "study":study, "target_expression":label,
        "dataset_snapshot_fingerprint":dataset.snapshot_fingerprint(),
        "authoring_generation_fingerprint":authoring.fingerprint(),
        "runtime_generation_fingerprint":execution["runtime_generation_fingerprint"],
        "catalog_generation_fingerprint":record["catalog_generation_fingerprint"],
        "algorithm_artifact_fingerprint":ready.primitive_artifact(),
        "execution_binding":execution,
    });
    if factor.factor_id() != specification["revision"]["factor_id"] {
        return Err(Error::Corrupt);
    }
    let axis = market_axis(dataset)?;
    Ok(json!({
        "schema_version":2, "contract":"ONLYALPHA_RESEARCH_PREPARED_INPUTS_V2",
        "authoring":record,"authoring_generation_fingerprint":authoring.fingerprint(),
        "runtime_work_binding":work_binding,"specification":specification,
        "dataset_manifest":dataset.manifest(),"dataset_lineage":dataset.lineage(),
        "materialization_id":dataset.materialization_id(),"warmup_rows":window.warmup_rows,
        "eligible_labels":dataset.eligible_labels(), "dataset_axis_fingerprint":digest(&axis)?,
    }))
}

fn market_axis(dataset: &MaterializedDataset) -> Result<Value> {
    dataset
        .bars()
        .iter()
        .map(|bar| {
            let time = |value: &onlyalpha_domain::time::OnlyUtcDateTime| {
                i64::try_from(value.timestamp().total_nanoseconds()).map_err(|_| Error::Corrupt)
            };
            Ok(json!([
                bar.instrument_id().to_string(),
                time(bar.bar_start())?,
                time(bar.bar_end())?,
                time(bar.ts_event())?,
                bar.to_record()["revision"]
            ]))
        })
        .collect::<Result<Vec<_>>>()
        .map(Value::Array)
}

pub(crate) fn novelty_subject_for_run_spec(specification: &Value) -> Result<NoveltySubject> {
    if specification["schema_version"] != 6
        || specification["kind"] != "TIME_SERIES_FACTOR_RESEARCH"
    {
        return Err(Error::Corrupt);
    }
    let spec = digest(specification)?;
    let graph = pin(&specification["candidate"]["graph_fingerprint"])?;
    let node = digest(&json!([
        "ONLYALPHA_NATIVE_FACTOR_EXPRESSION_OUTPUT_V1",
        graph,
        "value"
    ]))?;
    let snapshot = pin(&specification["dataset_snapshot_fingerprint"])?;
    let samples = specification["study"]["samples"]
        .as_array()
        .ok_or(Error::Corrupt)?;
    let mut statistics = samples.iter().map(|sample| digest(&json!({
        "contract":"ONLYALPHA_TIME_SERIES_STATISTICS_INTENT_V1", "specification_fingerprint":spec,
        "dataset_snapshot_fingerprint":snapshot,"feature_node_fingerprint":node,"feature_output_name":"value",
        "target":specification["target_expression"],
        "sample":sample,
    }))).collect::<Result<Vec<_>>>()?;
    statistics.sort_unstable();
    let result_plan = digest(&json!({
        "schema_version":5,"family":"TIME_SERIES_FACTOR_RESEARCH", "specification_fingerprint":spec,
        "graph_fingerprint":graph,"dataset_snapshot_fingerprint":snapshot,"statistics_fingerprints":statistics,
    }))?;
    Ok(NoveltySubject::from_frozen_evaluation(json!({
        "schema_version":1,"graph_fingerprint":graph,"candidate_node_fingerprint":node,"output_name":"value",
        "candidate_fingerprint":digest(&json!({"schema_version":1,"specification_fingerprint":spec,
                "candidate_calculation_id":specification["revision"]["factor_id"],"assignment":{}}))?,
        "dataset_snapshot_fingerprint":snapshot,"specification_fingerprint":spec,
        "result_plan_fingerprint":result_plan,"statistics_fingerprints":statistics,
        "catalog_generation_fingerprint":specification["catalog_generation_fingerprint"],
        "runtime_generation_fingerprint":specification["runtime_generation_fingerprint"],
        "authoring_generation_fingerprint":specification["authoring_generation_fingerprint"],
    }))?)
}

// Dataset 保留的是市场目录核验后的 Revision 投影，Seal 和血缘保留原字段名。
pub(crate) fn research_source_revision<'a>(
    manifest: &'a Value,
    lineage: &Value,
) -> Result<&'a str> {
    let [source] = manifest["provenance"]
        .as_array()
        .ok_or(Error::Corrupt)?
        .as_slice()
    else {
        return Err(Error::Corrupt);
    };
    let [binding] = lineage["market_data_revision_bindings"]
        .as_array()
        .ok_or(Error::Corrupt)?
        .as_slice()
    else {
        return Err(Error::Corrupt);
    };
    let evidence = &source["source_metadata"]["sealed_input"]["evidence"];
    let revision = &evidence["revision"];
    let fingerprint = pin(&revision["fingerprint"]).map_err(|_| Error::Corrupt)?;
    let id = &revision["revision_id"];
    if *id != format!("market-data-revision:{fingerprint}")
        || [&evidence["seal"], binding].iter().any(|record| {
            record["revision_id"] != *id || record["revision_fingerprint"] != fingerprint
        })
    {
        return Err(Error::Corrupt);
    }
    Ok(fingerprint)
}

pub(crate) fn frozen_binding(
    subject: &AuthenticatedSubject,
    namespace: &str,
    run: &str,
    frozen: &Value,
) -> Result<Value> {
    let spec = &frozen["specification"];
    let ready = &frozen["authoring"]["ready"];
    let manifest = &frozen["dataset_manifest"];
    let source_revision = research_source_revision(manifest, &frozen["dataset_lineage"])?;
    let sealed = &manifest["provenance"][0]["source_metadata"]["sealed_input"];
    let scope = &sealed["scope"];
    let seal = text(&sealed["evidence"]["seal"]["seal_id"])?
        .strip_prefix("seal:")
        .ok_or(Error::Corrupt)?;
    let segments = sealed["segments"]
        .as_array()
        .ok_or(Error::Corrupt)?
        .iter()
        .map(|segment| digest(&json!([segment["segment_id"], segment["content_hash"]])))
        .collect::<Result<Vec<_>>>()?;
    let rows = manifest["row_count"].as_u64().ok_or(Error::Corrupt)?;
    let warmup = frozen["warmup_rows"].as_u64().ok_or(Error::Corrupt)?;
    let members = [
        ("CALCULATION_VALUES", frozen["dataset_axis_fingerprint"].clone(), rows),
        ("CAUSAL_EVIDENCE", Value::Null, 1),
        ("RESEARCH_REPORT", Value::Null, 1),
        ("STATISTICS", json!(digest(&spec["study"]["samples"])?), spec["study"]["samples"].as_array().ok_or(Error::Corrupt)?.len() as u64),
    ].into_iter().map(|(role, axis, count)| {
        let schema = super::member_schema(role)?;
        Ok(json!({"key":role.to_ascii_lowercase(),"kind":role,"schema":schema,"axis":axis,"rows":count}))
    }).collect::<Result<Vec<_>>>()?;
    Ok(json!({
        "schema_version":1,"kind":"RESEARCH","scope":{"namespace":namespace,"owner":subject.id(),"run_id":run},
        "specification_fingerprint":digest(spec)?,"authoring_generation":frozen["authoring"],
        "runtime_generation":spec["runtime_generation_fingerprint"],"runtime_work_binding":frozen["runtime_work_binding"],
        "factor_bindings":[{
            "revision":spec["revision"]["revision_fingerprint"],"expression":spec["candidate"]["expression"],
            "expression_fingerprint":spec["candidate"]["graph_fingerprint"],
            "program":ready["program_fingerprint"],"parameters":ready["parameters_fingerprint"],
            "certificate":ready["certificate_fingerprint"],"numeric_policy":onlyalpha_operators::registry::NUMERIC_POLICY,
        }],
        "target_expressions":[spec["target_expression"]],
        "kernel_artifact":spec["algorithm_artifact_fingerprint"],
        "execution_configuration":digest(&spec["study"])?,
        "market":{"dataset_snapshot":spec["dataset_snapshot_fingerprint"],
            "source_revision":source_revision,
            "bar_semantic":digest(&manifest["definition"]["bar_semantic"])?,
            "instruments":manifest["definition"]["instruments"],
            "start_ns":scope["start_ns"],"end_ns":scope["end_ns"],
            "versions":[digest(&scope["data_version"]) ?],"seals":[seal],"segments":segments,
            "rows":rows,"sample_rows":rows.checked_sub(warmup).filter(|rows| *rows > 0).ok_or(Error::Corrupt)?,
            "axis":frozen["dataset_axis_fingerprint"],"content":manifest["content_fingerprint"],
            "manifest":frozen["dataset_manifest"],"lineage":frozen["dataset_lineage"],
            "materialization_id":frozen["materialization_id"],"warmup_rows":warmup},
        "result_plan":{"kind":"RESEARCH","members":members},
    }))
}

pub(crate) fn semantic_root() -> Result<PathBuf> {
    std::env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or(Error::MissingEvidence)
}

fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(Error::Invalid)
}

fn pin(value: &Value) -> Result<&str> {
    let value = text(value)?;
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(value)
    } else {
        Err(Error::Invalid)
    }
}

fn digest(value: &Value) -> Result<String> {
    canonical(value).map(|(_, digest)| digest)
}

fn db_write(error: tokio_postgres::Error) -> Error {
    if error.as_db_error().is_some() {
        Error::Corrupt
    } else {
        Error::Unavailable
    }
}

impl From<FactorConfirmationError> for Error {
    fn from(error: FactorConfirmationError) -> Self {
        use FactorConfirmationError as Factor;
        match error {
            Factor::Invalid => Self::Invalid,
            Factor::Denied | Factor::GrantExhausted => Self::Denied,
            Factor::Conflict => Self::Conflict,
            Factor::MissingEvidence => Self::MissingEvidence,
            Factor::Corrupt => Self::Corrupt,
            Factor::OutcomeUnknown => Self::OutcomeUnknown,
            Factor::Configuration(_)
            | Factor::Unavailable
            | Factor::WriterAlreadyHeld
            | Factor::WriterClosed => Self::Unavailable,
        }
    }
}

impl From<BuildError> for Error {
    fn from(error: BuildError) -> Self {
        match error {
            BuildError::InvalidParameters => Self::Invalid,
            BuildError::Denied => Self::Denied,
            BuildError::Corrupt => Self::Corrupt,
            BuildError::MissingPublicationEvidence
            | BuildError::NotReady
            | BuildError::UnsupportedCertification => Self::MissingEvidence,
            BuildError::CertificationFailed => Self::Conflict,
            BuildError::Unavailable => Self::Unavailable,
            BuildError::OutcomeUnknown => Self::OutcomeUnknown,
        }
    }
}

impl From<DatasetError> for Error {
    fn from(error: DatasetError) -> Self {
        match error {
            DatasetError::Missing => Self::MissingEvidence,
            DatasetError::Busy | DatasetError::Unavailable => Self::Unavailable,
            DatasetError::OutcomeUnknown { .. } => Self::OutcomeUnknown,
            DatasetError::BudgetExceeded => Self::InputBudgetExceeded,
            DatasetError::Corrupt => Self::Corrupt,
            DatasetError::Invalid | DatasetError::UnsupportedConstruction => Self::Invalid,
            DatasetError::SourceMismatch => Self::Conflict,
        }
    }
}

impl From<GenerationError> for Error {
    fn from(error: GenerationError) -> Self {
        match error {
            GenerationError::UnauthorizedIssuer => Self::Denied,
            GenerationError::Invalid | GenerationError::Limit => Self::Invalid,
            GenerationError::Missing
            | GenerationError::NotReady
            | GenerationError::UnprovenBuild
            | GenerationError::RuleInstallation => Self::MissingEvidence,
            GenerationError::WrongImage
            | GenerationError::WorkBindingConflict
            | GenerationError::ActivationConflict
            | GenerationError::CommandConflict => Self::Conflict,
            GenerationError::Corrupt => Self::Corrupt,
            GenerationError::OutcomeUnknown => Self::OutcomeUnknown,
            GenerationError::Unavailable
            | GenerationError::Busy
            | GenerationError::RuleExecution => Self::Unavailable,
        }
    }
}

impl From<NoveltyError> for Error {
    fn from(error: NoveltyError) -> Self {
        match error {
            NoveltyError::Missing => Self::MissingEvidence,
            NoveltyError::MissingExtension => Self::NoveltyExtensionMissing,
            NoveltyError::Invalid => Self::Corrupt,
            NoveltyError::Unavailable => Self::Unavailable,
            NoveltyError::Conflict | NoveltyError::Stale => Self::Conflict,
            NoveltyError::OutcomeUnknown => Self::OutcomeUnknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market_source::SourceProofError;

    pub(super) fn example_request() -> ResearchRequest {
        ResearchRequest::from_record(&json!({
            "command_id":"38053ae0-d858-44a1-9ea5-724247d5d94f",
            "preparation_command_id":"bacdc6af-2409-42e3-84ea-413cd69ffbf6",
            "factor_confirmation_command_id":"9da4a88d-28d3-4ffd-a754-22305c34e183",
            "factor_publication_command_id":"b6ab3d16-62de-4599-a2e3-41ab7c6a2b98",
            "source_revision_fingerprint":"ab".repeat(32), "source_scope":{},
            "observations_start_ns":1_796_140_560_000_000_000_i64,
            "observations_end_ns":1_796_141_160_000_000_000_i64,
            "forecast_bars":1, "parameters":{},
            "sampling":{"expected_block_length":5,"replicates":4096,
                        "confidence_bps":9500,"seed":"a4".repeat(32)},
            "runtime_generation_fingerprint":"cd".repeat(32),
        }))
        .unwrap()
    }

    #[test]
    fn preparation_rejects_a_replaced_confirmation_even_with_the_same_input() {
        let request = example_request();
        let id = request.preparation.as_str();
        let mut accepted = json!({
            "command_id":id, "input":request.input, "study":study_for(&request.input).unwrap().to_record(),
            "factor_confirmation":{
                "confirmation_command_id":request.confirmation.as_str(),
                "publication_command_id":request.publication.as_str(),
            }
        });
        assert_eq!(request_matches(&request, id, &accepted), Ok(()));
        accepted["factor_confirmation"]["confirmation_command_id"] =
            json!(request.command.as_str());
        assert_eq!(
            request_matches(&request, id, &accepted),
            Err(Error::Corrupt)
        );
        accepted["factor_confirmation"]["confirmation_command_id"] =
            json!(request.confirmation.as_str());
        accepted["study"] = Value::Null;
        assert_eq!(
            request_matches(&request, id, &accepted),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn input_failures_keep_their_cause_at_admission() {
        // LEAN #10418：读取超限不能退化为空样本，也不能让调用方按身份冲突处置。
        let frozen = json!({"materialization_id":"original"});
        let code = |error| {
            let Err(failure) = verified_dataset(Err(error), &frozen) else {
                panic!("未确认的原件不得进入受理绑定");
            };
            crate::admission::admission_error(failure)["code"].clone()
        };
        for error in [
            DatasetError::from(SourceProofError::BudgetExceeded),
            DatasetError::BudgetExceeded,
        ] {
            assert_eq!(code(error), "RESEARCH_INPUT_BINDING_BUDGET_EXCEEDED");
        }
        assert_eq!(code(DatasetError::Corrupt), "CORRUPT");
        assert_eq!(code(DatasetError::Missing), "MISSING_EVIDENCE");
        assert_eq!(code(DatasetError::Busy), "UNAVAILABLE");
        let research = |error: SourceProofError| code(DatasetError::from(error));
        assert_eq!(research(SourceProofError::Unavailable), "UNAVAILABLE");
        assert_eq!(research(SourceProofError::InvalidRequest), "INVALID");
        assert_eq!(code(DatasetError::SourceMismatch), "CONFLICT");
        assert_eq!(
            code(DatasetError::OutcomeUnknown {
                materialization_id: "original".into(),
            }),
            "OUTCOME_UNKNOWN"
        );
    }
}
