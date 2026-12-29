//! 同一 writer 只串行裁决持久状态。原件装配和子进程监督在事务之外完成。
use super::*;
use crate::worker::UnconfirmedValidation;
use onlyalpha_runtime::trading::backtest::Source;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;

enum ValidationSlot {
    Running(Option<oneshot::Sender<()>>),
    Unconfirmed(UnconfirmedValidation),
}

#[derive(Default)]
pub(in crate::admission) struct Supervisors(Mutex<BTreeMap<String, ValidationSlot>>);

impl Supervisors {
    fn register(&self, id: &str) -> Result<oneshot::Receiver<()>> {
        let mut live = self.0.lock().map_err(|_| Error::Unavailable)?;
        if live.contains_key(id)
            || live.len() >= 2
            || live
                .values()
                .any(|slot| matches!(slot, ValidationSlot::Unconfirmed(_)))
        {
            return Err(Error::Unavailable);
        }
        let (stop, rx) = oneshot::channel();
        live.insert(id.to_owned(), ValidationSlot::Running(Some(stop)));
        Ok(rx)
    }
    pub(super) fn stop(&self, id: &str) -> Result<()> {
        let mut live = self.0.lock().map_err(|_| Error::Unavailable)?;
        if let Some(ValidationSlot::Running(stop)) = live.get_mut(id)
            && let Some(stop) = stop.take()
        {
            let _ = stop.send(());
        }
        Ok(())
    }

    fn finished(&self, id: &str, unresolved: Option<UnconfirmedValidation>) -> Result<()> {
        let mut live = self.0.lock().map_err(|_| Error::Unavailable)?;
        if let Some(pending) = unresolved {
            live.insert(id.to_owned(), ValidationSlot::Unconfirmed(pending));
        } else {
            live.remove(id);
        }
        Ok(())
    }

    pub(in crate::admission) async fn drain(&self) -> Result<()> {
        let remaining = std::mem::take(&mut *self.0.lock().map_err(|_| Error::Unavailable)?);
        if remaining.is_empty() {
            return Ok(());
        }
        for slot in remaining.into_values() {
            if let ValidationSlot::Unconfirmed(UnconfirmedValidation::Draining(handle)) = slot {
                // Join every unresolved task, even if a previous one failed.
                let _ = handle.await;
            }
        }
        Err(Error::OutcomeUnknown)
    }
}

pub(super) struct Identity<'a> {
    pub subject: &'a AuthenticatedSubject,
    pub preparation: CommandId,
    pub future: CommandId,
}

impl Identity<'_> {
    pub(super) async fn locked(
        &self,
        authority: &AuthorityTransaction<'_, '_>,
    ) -> Result<OriginalPreparation> {
        let tx = authority.sql();
        lock_subject_preparation(
            authority,
            self.subject,
            &self.preparation,
            &self.future,
            true,
        )
        .await?;
        tx.query_opt(
            "SELECT revision FROM public.research_preparation WHERE command_id=$1::text::uuid
            AND owner=$2 AND preparation_kind='BACKTEST_PREPARATION' FOR UPDATE",
            &[&self.preparation.as_str(), &self.subject.id()],
        )
        .await
        .map_err(db)?
        .ok_or(Error::Denied)?;
        let row = read_preparation_record(
            tx,
            self.subject,
            authority.semantic_store(),
            &self.future,
            KIND,
        )
        .await?;
        if row.id != self.preparation.as_str() {
            return Err(Error::Conflict);
        }
        if crate::runtime_generation::diagnostic::ENABLED {
            let generation = pin(&row.accepted["input"]["expected_active_generation"])?;
            crate::storage::attempt::check_scope(authority, generation).await?;
        }
        Ok(row)
    }
    pub(super) async fn lock(
        &self,
        authority: &AuthorityTransaction<'_, '_>,
    ) -> Result<OriginalPreparation> {
        authority
            .lock_commands([&self.preparation, &self.future])
            .await?;
        self.locked(authority).await
    }
}

pub(super) fn response(row: &OriginalPreparation) -> Value {
    json!({"preparation_command_id":row.id,"state":row.state,"outputs":row.outputs,
        "preparation_fingerprint":row.outputs["preparation_fingerprint"]})
}

pub(super) async fn transition(
    tx: &Transaction<'_>,
    row: &mut OriginalPreparation,
    state: &str,
    phase: &str,
    outputs: Value,
) -> Result<()> {
    let detail = if state == "CANCELLED" {
        canonical(&outputs["cancellation"])?.0
    } else {
        "null".to_owned()
    };
    let mark = match phase {
        "WORK_BOUND" => "/* BACKTEST_WORK_BOUND */ ",
        "CANCELLATION" => "/* BACKTEST_CANCEL */ ",
        "OWNER_DRAINED" => "/* BACKTEST_DRAINED */ ",
        _ => "",
    };
    let sql = format!(
        "{mark}UPDATE public.research_preparation SET revision=revision+1,state=$1,
        phase=$2,outputs_payload=$3,detail_payload=$4 WHERE command_id=$5::text::uuid
        AND revision=$6 AND state=$7 AND phase=$8 AND owner=$9"
    );
    let count = tx
        .execute(
            &sql,
            &[
                &state,
                &phase,
                &canonical(&outputs)?.0,
                &detail,
                &row.id,
                &row.revision,
                &row.state,
                &row.phase,
                &text(&row.accepted["owner"])?,
            ],
        )
        .await
        .map_err(db)?;
    if count != 1 {
        return Err(Error::Conflict);
    }
    row.revision = row.revision.checked_add(1).ok_or(Error::Corrupt)?;
    row.state = state.into();
    row.phase = phase.into();
    row.outputs = outputs;
    Ok(())
}

async fn block_validation(
    tx: &Transaction<'_>,
    row: &mut OriginalPreparation,
    diagnostic: &Value,
    reason: String,
) -> Result<()> {
    let mut outputs = row.outputs.clone();
    outputs["validation_failure"] = json!({"process":diagnostic,"reason":reason});
    transition(tx, row, "BLOCKED", "VALIDATION_FAILED", outputs).await
}

pub(super) fn selection(input: &Value, body: &Value) -> Result<Value> {
    let mut source = input["source"].clone();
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
        for key in [
            "market_data_revision_fingerprint",
            "bar_semantic",
            "start_ns",
            "end_ns",
        ] {
            source[key] = body[key].clone();
        }
    } else {
        exact_fields(body, &["preparation_command_id", "input"])?;
    }
    check_selection(input, &source)?;
    Ok(source)
}

pub(super) fn check_selection(input: &Value, source: &Value) -> Result<()> {
    let mut expected = input["source"].clone();
    if input["schema_version"] == 2 {
        expected["kind"] = "RECORDED_REVISION".into();
        for field in [
            "market_data_revision_fingerprint",
            "bar_semantic",
            "start_ns",
            "end_ns",
        ] {
            expected[field] = source[field].clone();
        }
    }
    if *source != expected {
        return Err(Error::Invalid);
    }
    let (start, end) = sample_window(source)?;
    if input["schema_version"] != 4
        && (source["kind"] != "RECORDED_REVISION" || end - start > 1440 * MINUTE_NS)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) const MINUTE_NS: i64 = 60_000_000_000;

pub(super) fn sample_window(source: &Value) -> Result<(i64, i64)> {
    let start = source["start_ns"].as_i64().ok_or(Error::Invalid)?;
    let end = source["end_ns"].as_i64().ok_or(Error::Invalid)?;
    let semantic = onlyalpha_domain::market::OnlyBarSemantic::fixed_duration(1.into(), None)
        .map_err(|_| Error::Invalid)?;
    if source["kind"] == "RECORDED_RANGE" {
        crate::market_source::recorded_parts(source)?;
    } else if source["kind"] == "RECORDED_REVISION" {
        pin(&source["market_data_revision_fingerprint"])?;
    } else {
        return Err(Error::Invalid);
    }
    if (!crate::market_source::spot_pair(text(&source["instrument_id"])?)
        && source["instrument_id"] != crate::integration::USDM_INSTRUMENT)
        || source["bar_semantic"] != semantic.to_record()
        || start.rem_euclid(MINUTE_NS) != 0
        || end.rem_euclid(MINUTE_NS) != 0
        || !matches!(end.checked_sub(start),Some(n) if n>0)
    {
        return Err(Error::Invalid);
    }
    Ok((start, end))
}

pub(super) struct Material {
    pub input: Value,
    pub objects: [Vec<u8>; 4],
    pub evidence: Value,
    _history: Option<crate::memory::MemoryReservation>,
}

/// A V2 selection acquires a recorded axis, but its original request still
/// requires the exact live Integration at each new authorization.
pub(super) async fn authorize_selection(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    input: &Value,
    source: &Value,
) -> Result<()> {
    check_selection(input, source)?;
    if input["schema_version"] == 2 {
        authorize_backtest_source(authority, subject, &input["source"]).await?;
    }
    check_backtest_source_access(authority, subject, source).await
}

impl Material {
    pub(super) async fn authorize(
        &self,
        tx: &AuthorityTransaction<'_, '_>,
        subject: &AuthenticatedSubject,
        input: &Value,
        source: &Value,
    ) -> Result<()> {
        authorize_selection(tx, subject, input, source).await?;
        if input["market"] == "BINANCE_USDM" {
            crate::market_source::references::recheck(
                tx,
                subject,
                source,
                &self.evidence["dataset"]["reference_seals"],
                true,
            )
            .await?;
        }
        require_issued(tx, &self.input["release"]).await?;
        Ok(())
    }

    /// No signed facts are inferred from the market query. Retain a digest of
    /// every fact and the complete sealed catalog as part of the validation.
    pub(super) async fn reopen(
        service: &AdmissionService,
        subject: &AuthenticatedSubject,
        row: &OriginalPreparation,
    ) -> Result<Self> {
        let mut memory = crate::worker::history_memory()?;
        let mut material = Self::reopen_reserved(service, subject, row, &mut memory).await?;
        material._history = Some(memory);
        Ok(material)
    }

    pub(super) async fn reopen_reserved(
        service: &AdmissionService,
        subject: &AuthenticatedSubject,
        row: &OriginalPreparation,
        memory: &mut crate::memory::MemoryReservation,
    ) -> Result<Self> {
        let input = &row.accepted["input"];
        let source = &row.outputs["source"];
        check_selection(input, source)?;
        let mut session = AuthoritySession::connect(&service.settings).await?;
        let (strategy, selection) = session
            .observe(async |authority| {
                let strategy =
                    strategy::manual_strategy(authority.sql(), subject, &input["origin"]).await?;
                let selected =
                    crate::market_source::select_recorded_bars(authority, subject, source).await?;
                Ok::<_, Error>((strategy, selected))
            })
            .await?;
        let recorded = selection
            .read_for_market(
                memory,
                (input["market"] == "BINANCE_SPOT").then_some(service.settings.semantic_store()),
                input["schema_version"] == 4,
            )
            .await?;
        let runtime =
            RuntimeGenerations::open(&semantic_root()?, service.settings.semantic_store())?;
        let fingerprint = pin(&input["release_manifest_fingerprint"])?;
        let strategy_evidence = strategy.evidence();
        let callback = &strategy_evidence["native"];
        let originals = if input["schema_version"] == 4 {
            RuntimeGenerations::minute_originals
        } else {
            RuntimeGenerations::spot_originals
        };
        let (release, objects) = originals(
            &runtime,
            fingerprint,
            pin(&input["expected_active_generation"])?,
            callback,
        )?;
        ensure(release["profile"] == input["profile"])?;
        session
            .observe(async |authority| {
                check_backtest_source_access(authority, subject, source).await?;
                if input["schema_version"] == 2 {
                    let publication = crate::integration::observe_active_publication(
                        authority,
                        &command(&source["integration_id"])?,
                        pin(&source["integration_revision_fingerprint"])?,
                    )
                    .await?;
                    crate::integration::verify_installed(authority.semantic_store(), &publication)?;
                }
                require_issued(authority, &release).await?;
                Ok::<_, Error>(())
            })
            .await?;
        let start = source["start_ns"].as_i64().ok_or(Error::Invalid)?;
        let end = source["end_ns"].as_i64().ok_or(Error::Invalid)?;
        let dynamic = if input["schema_version"] == 4 {
            Some(
                crate::worker::minute::calculation::run_model(
                    text(&input["profile"])?,
                    &recorded.simulation,
                    &strategy.definition(),
                    input.get("initial_cash"),
                    start,
                    end,
                )
                .map_err(|_| Error::Invalid)?,
            )
        } else {
            None
        };
        let (checked, validation) = runtime.validate_backtest_bars(
            fingerprint,
            text(&source["instrument_id"])?,
            1,
            start..end,
            &recorded.bars,
            dynamic.as_ref(),
        )?;
        ensure(checked == release && recorded.fact_ids.len() == recorded.bars.len())?;
        use onlyalpha_domain::execution_history::record_digest;
        let count = recorded.bars.len();
        use crate::market_source::RecordedInput;
        let (bars, bars_fingerprint) = match recorded.bars {
            RecordedInput::Minute { pages, .. } => {
                (pages, pin(&validation["bars_sha256"])?.to_owned())
            }
            RecordedInput::Flat(raw) => {
                let bars = Value::Array(raw.into_iter().map(|bar| bar.to_record()).collect());
                let fingerprint = record_digest(&bars);
                (bars, fingerprint)
            }
        };
        let mut dataset = json!({"contract":"ONLYALPHA_MANUAL_DATASET_V1","schema_version":1,
            "selection":source,"acquisition_id":recorded.evidence["acquisition_id"],
            "catalog_fingerprint":record_digest(&recorded.evidence),"axis_fingerprint":record_digest(&Value::Array(recorded.fact_ids.into_iter().map(Value::String).collect())),
            "bar_count":count,"bars_fingerprint":bars_fingerprint});
        if let Some(parts) = recorded.evidence["parts"].as_array() {
            dataset
                .as_object_mut()
                .ok_or(Error::Corrupt)?
                .remove("acquisition_id");
            dataset["acquisition_ids"] = json!(
                parts
                    .iter()
                    .map(|p| p["acquisition_id"].clone())
                    .collect::<Vec<_>>()
            );
        }
        let references = if input["market"] == "BINANCE_USDM" {
            let data = crate::market_source::references::load_range(
                subject,
                &service.settings,
                &service.writer,
                source,
                memory,
                &bars,
            )
            .await?;
            dataset["reference_seals"] = data.seals;
            data.pages
        } else {
            json!({})
        };
        if input["schema_version"] == 4 {
            dataset["contract"] = json!("ONLYALPHA_MANUAL_MINUTE_DATASET_V1");
            dataset["market"] = input["market"].clone();
            dataset["profile"] = input["profile"].clone();
            dataset["source_rules"] = recorded.simulation;
        }
        let replay = Source::new(
            &digest(source)?,
            pin(&dataset["bars_fingerprint"])?,
            &digest(&dataset)?,
            &crate::market_source::replay_revision(source)?,
            0,
            count as u64,
        )
        .map_err(|_| Error::Corrupt)?;
        let mut request = json!({"release":release,"runtime_work_id":row.accepted["runtime_work_id"],
            "generation":input["expected_active_generation"],"strategy_revision":input["origin"]["strategy_revision_fingerprint"],
            "definition":strategy.definition(),"factors":strategy.factors(),"source":replay.record(),
            "start_ns":start,"end_ns":end,"validation":validation});
        request["bars"] = bars;
        if input["schema_version"] == 4 {
            let data_version = if source["kind"] == "RECORDED_RANGE" {
                json!(crate::market_source::replay_revision(source)?)
            } else {
                recorded.evidence["catalog"]["revision"]["scope"]["data_version"].clone()
            };
            request["minute"] = json!({"dataset":dataset,
                "data_version":data_version,"model":dynamic});
            request["minute"]["references"] = references;
        }
        let image = pin(&callback["executable_sha256"])?.to_owned();
        let (request, objects) = tokio::task::spawn_blocking(move || {
            request["binding"] =
                spot::prepare(&request, objects.clone(), &image).map_err(|e| match e {
                    crate::runtime_generation::Error::Limit => Error::InputBudgetExceeded,
                    other => Error::from(other),
                })?;
            Ok::<_, Error>((request, objects))
        })
        .await
        .map_err(|_| Error::Unavailable)??;
        let evidence = json!({"contract":"ONLYALPHA_MANUAL_INPUT_V1","schema_version":1,"dataset":dataset,
            "input_fingerprint":record_digest(&request),"strategy":strategy_evidence,"release_manifest_fingerprint":fingerprint,
            "rule_validation":validation,"execution_binding_fingerprint":digest(&request["binding"])?,
            "simulation_fingerprint":release["simulation_sha256"],"market_fingerprint":release["execution_market_sha256"]});
        Ok(Self {
            input: request,
            _history: None,
            objects,
            evidence,
        })
    }
}

fn scope(row: &OriginalPreparation, validation_id: &str, fingerprint: &str) -> Result<Value> {
    Ok(
        json!({"namespace":row.accepted["semantic_store_id"],"preparation_command_id":row.id,
        "revision":3,"validation_id":validation_id,"run":row.accepted["runtime_work_id"],
        "generation":row.accepted["input"]["expected_active_generation"],
        "binding":digest(&row.outputs["runtime_work_binding"])?,"input_fingerprint":fingerprint}),
    )
}

pub(super) fn verify_scope(row: &OriginalPreparation) -> Result<()> {
    let owner = &row.outputs["producer"];
    let operations = &row.outputs["operations"];
    let keys = [
        "freeze_command_id",
        "qualification_command_id",
        "promotion_command_id",
    ];
    exact_fields(operations, &keys)?;
    let mut ids = std::collections::BTreeSet::from([
        row.id.as_str(),
        text(&row.accepted["input"]["backtest_command_id"])?,
        text(&owner["validation_id"])?,
    ]);
    ensure(ids.len() == 3)?;
    for key in keys {
        let value = text(&operations[key])?;
        CommandId::parse(value)?;
        ensure(ids.insert(value))?;
    }
    ensure(
        scope(
            row,
            command(&owner["validation_id"])?.as_str(),
            pin(&owner["input_fingerprint"])?,
        )? == *owner,
    )?;
    let binding = &row.outputs["runtime_work_binding"];
    ensure(
        binding["reason"] == "backtest"
            && binding["work_id"] == row.accepted["runtime_work_id"]
            && binding["generation_fingerprint"]
                == row.accepted["input"]["expected_active_generation"]
            && binding["actor"] == row.accepted["owner"],
    )
}

impl AdmissionService {
    pub(crate) async fn backtest_operation(
        &self,
        subject: &AuthenticatedSubject,
        operation: &str,
        body: &Value,
    ) -> Result<Value> {
        let preparation = command(&body["preparation_command_id"])?;
        let input = &body["input"];
        let future = match operation {
            "admit_backtest" | "cancel_backtest_preparation" => command(&body["command_id"])?,
            _ => validate_input(input, &preparation)?,
        };
        if future == preparation {
            return Err(Error::Invalid);
        }
        crate::runtime_generation::diagnostic::request(
            self.settings.semantic_store(),
            subject.id(),
            KIND,
            preparation.as_str(),
            &future,
        )?;
        let id = Identity {
            subject,
            preparation,
            future,
        };
        match operation {
            "advance_backtest_preparation" => {
                self.advance(&id, input, selection(input, body)?).await
            }
            "read_backtest_preparation" => {
                exact_fields(body, &["preparation_command_id", "input"])?;
                let mut session = AuthoritySession::connect(&self.settings).await?;
                let result = session
                    .control_snapshot(async |a| {
                        let row = read_backtest_preparation_by_id(
                            a.sql(),
                            subject,
                            a.semantic_store(),
                            &id.preparation,
                            input,
                        )
                        .await?;
                        if row.accepted["input"] != *input {
                            return Err(Error::Conflict);
                        }
                        if row.outputs.get("preparation_fingerprint").is_some() {
                            manual::verify_ready(a.sql(), &row, &policy(a.semantic_store())?)
                                .await?;
                        }
                        if row.outputs.get("cancel_request").is_some() {
                            confirm::verify_cancel(a.sql(), &row).await?;
                        }
                        if row.outputs.get("confirmation").is_some() {
                            admission_receipt(
                                a,
                                subject,
                                &id.future,
                                KIND,
                                &row.accepted,
                                &row.outputs,
                                None,
                            )
                            .await?
                            .ok_or(Error::MissingEvidence)?;
                        }
                        Ok::<_, Error>(response(&row))
                    })
                    .await?;
                if subject.requires_source_check() {
                    session
                        .observe(async |a| {
                            check_backtest_source_access(a, subject, &input["source"]).await
                        })
                        .await?;
                }
                Ok(result)
            }
            "admit_backtest" => {
                let mut fields = vec![
                    "preparation_command_id",
                    "command_id",
                    "preparation_fingerprint",
                ];
                let choice = if body.get("market").is_some() {
                    fields.extend(["market", "profile"]);
                    (text(&body["market"])?, text(&body["profile"])?)
                } else {
                    ("BINANCE_SPOT", "BTC_SPOT_NEXT_OPEN_BACKTEST_V1")
                };
                exact_fields(body, &fields)?;
                self.confirm_manual(&id, pin(&body["preparation_fingerprint"])?, choice)
                    .await
            }
            "cancel_backtest_preparation" => {
                exact_fields(
                    body,
                    &[
                        "preparation_command_id",
                        "command_id",
                        "cancellation_command_id",
                    ],
                )?;
                self.cancel_manual(&id, command(&body["cancellation_command_id"])?)
                    .await
            }
            _ => Err(Error::Invalid),
        }
    }

    async fn advance(&self, id: &Identity<'_>, input: &Value, source: Value) -> Result<Value> {
        let ns = self.settings.semantic_store();
        let runtime = RuntimeGenerations::open(&semantic_root()?, ns)?;
        let generation = pin(&input["expected_active_generation"])?;
        let work = CommandId::parse(&backtest_run_id(&id.future))?;
        let selected = self
            .with_writer(async |session| {
                session
                    .durable(async |a| {
                        let mut row = id.lock(a).await?;
                        if row.accepted["input"] != *input {
                            return Err(Error::Conflict);
                        }
                        if row.state == "ACCEPTED" {
                            let release = if input["schema_version"] == 4 {
                                let strategy = strategy::manual_strategy(
                                    a.sql(),
                                    id.subject,
                                    &input["origin"],
                                )
                                .await?;
                                runtime
                                    .minute_originals(
                                        pin(&input["release_manifest_fingerprint"])?,
                                        generation,
                                        &strategy.evidence()["native"],
                                    )?
                                    .0
                            } else {
                                runtime
                                    .spot_originals(
                                        pin(&input["release_manifest_fingerprint"])?,
                                        generation,
                                        &strategy::describe_callback()?,
                                    )?
                                    .0
                            };
                            ensure(release["profile"] == input["profile"])?;
                            require_issued(a, &release).await?;
                            authorize_backtest_source(a, id.subject, &input["source"]).await?;
                            check_backtest_source_access(a, id.subject, &source).await?;
                            transition(
                                a.sql(),
                                &mut row,
                                "RUNNING",
                                "INPUT_SELECTED",
                                json!({"source":source}),
                            )
                            .await?;
                        } else if row.outputs["source"] != source {
                            return Err(Error::Conflict);
                        }
                        if row.state == "READY" {
                            manual::verify_ready(a.sql(), &row, &policy(ns)?).await?;
                        }
                        Ok(row)
                    })
                    .await
            })
            .await?;
        if selected.state != "RUNNING"
            || !matches!(selected.phase.as_str(), "INPUT_SELECTED" | "WORK_BOUND")
        {
            return Ok(response(&selected));
        }
        let image = (selected.phase == "INPUT_SELECTED")
            .then(|| runtime.prepare_binding(KIND, id.subject, &work, generation))
            .transpose()?;
        let bound = self
            .with_writer(async |session| {
                session
                    .durable(async |a| {
                        let mut row = id.lock(a).await?;
                        if row.phase == "INPUT_SELECTED" && row.state == "RUNNING" {
                            ensure(row.revision == 1 && row.outputs == selected.outputs)?;
                            authorize_selection(a, id.subject, input, &source).await?;
                            let at = text(&row.accepted["accepted_at"])?
                                .parse()
                                .map_err(|_| Error::Corrupt)?;
                            let binding = runtime.bind_work(
                                image.as_ref().ok_or(Error::Corrupt)?,
                                KIND,
                                id.subject,
                                &work,
                                generation,
                                at,
                            )?;
                            let mut out = row.outputs.clone();
                            out["runtime_work_binding"] = binding;
                            transition(a.sql(), &mut row, "RUNNING", "WORK_BOUND", out).await?;
                        }
                        Ok(row)
                    })
                    .await
            })
            .await?;
        if bound.phase != "WORK_BOUND" || bound.state != "RUNNING" {
            return Ok(response(&bound));
        }
        let material = Material::reopen(self, id.subject, &bound).await?;
        let policy_record = policy(ns)?;
        let validation_id = crate::storage::attempt::new_worker()?;
        let owner = scope(
            &bound,
            &validation_id,
            pin(&material.evidence["input_fingerprint"])?,
        )?;
        let proof = Arc::new(runtime.verify_execution(
            KIND,
            &work,
            id.subject.id(),
            generation,
            &bound.outputs["runtime_work_binding"],
        )?);
        proof.require_backtest_execution(text(&input["profile"])?)?;
        let (registered, stop) = self
            .with_writer(async |session| {
                session
                    .durable(async |a| {
                        let mut row = id.lock(a).await?;
                        if row.revision != bound.revision
                            || row.state != "RUNNING"
                            || row.phase != "WORK_BOUND"
                        {
                            return Ok((row, None));
                        }
                        ensure(row.revision == 2 && row.outputs == bound.outputs)?;
                        material.authorize(a, id.subject, input, &source).await?;
                        let mut out = row.outputs.clone();
                        out["producer"] = owner.clone();
                        out["operations"] = json!({});
                        for name in [
                            "freeze_command_id",
                            "qualification_command_id",
                            "promotion_command_id",
                        ] {
                            out["operations"][name] = crate::storage::attempt::new_worker()?.into();
                        }
                        let rx = self.preparations.register(&validation_id)?;
                        transition(a.sql(), &mut row, "RUNNING", "VALIDATING", out).await?;
                        Ok((row, Some(rx)))
                    })
                    .await
            })
            .await
            .inspect_err(|_| {
                let _ = self.preparations.finished(&validation_id, None);
            })?;
        let Some(stop) = stop else {
            return Ok(response(&registered));
        };
        let validation = crate::worker::validate_preparation(
            owner,
            material.input,
            material.objects,
            proof,
            stop,
        )
        .await;
        let (result, diagnostic) = match validation {
            Ok(pair) => {
                self.preparations.finished(&validation_id, None)?;
                pair
            }
            Err(unconfirmed) => {
                self.preparations
                    .finished(&validation_id, Some(unconfirmed))?;
                return Err(Error::OutcomeUnknown);
            }
        };
        let out = &registered.outputs;
        // A different work item may have appended to the journal during validation.
        // Reopen outside the writer and defer errors until after cancellation/drain.
        // 保留验证退出证据直到原收尾事务完成。并发追加只能在此期间明确返回繁忙。
        let binding = crate::runtime_generation::WORK_BINDING.read().await;
        let verified = result.as_ref().ok().map(|_| {
            runtime.verify_execution(
                KIND,
                &work,
                id.subject.id(),
                generation,
                &out["runtime_work_binding"],
            )
        });
        let freeze = command(&out["operations"]["freeze_command_id"])?;
        let qualify = command(&out["operations"]["qualification_command_id"])?;
        let promote = command(&out["operations"]["promotion_command_id"])?;
        let finished = self.writer
            .finish_validation(&self.settings, async |session| {
                session
                    .durable(async |a| {
                        a.lock_commands([&id.preparation, &id.future, &freeze, &qualify, &promote])
                            .await?;
                        let mut row = id.locked(a).await?;
                        ensure(
                            row.outputs["producer"] == out["producer"]
                                && row.outputs["operations"] == out["operations"],
                        )?;
                        if row.state == "CANCEL_REQUESTED" {
                            ensure(row.revision == 4 && row.phase == "CANCELLATION")?;
                            if diagnostic.is_null() {
                                ensure(matches!(
                                    result,
                                    Err(crate::storage::attempt::Failure::Start)
                                ))?;
                                row.outputs["validation_failure"] =
                                    json!({"process":null,"reason":"Start"});
                            }
                            confirm::drain(a, &mut row, diagnostic.clone()).await?;
                            return Ok((row, None));
                        }
                        ensure(
                            row.state == "RUNNING"
                                && row.phase == "VALIDATING"
                                && row.revision == 3
                                && row.outputs == *out,
                        )?;
                        let Ok(result) = &result else {
                            let failure = result.as_ref().err().ok_or(Error::Corrupt)?;
                            block_validation(a.sql(), &mut row, &diagnostic, format!("{failure:?}")).await?;
                            return Ok((row, None));
                        };
                        // Publication also reopens the first grant. Keep command
                        // and preparation locks outside the savepoint so a
                        // refusal can retain the producer's exit atomically.
                        let tx = a.sql();
                        tx.batch_execute("SAVEPOINT validation_publication").await.map_err(db)?;
                        let publication = async {
                            let strategy =
                                strategy::manual_strategy(a.sql(), id.subject, &input["origin"])
                                    .await?;
                            ensure(
                                strategy.evidence() == material.evidence["strategy"]
                                    && policy(ns)? == policy_record,
                            )?;
                            let release = runtime.observe_backtest_release(pin(
                                &input["release_manifest_fingerprint"],
                            )?)?;
                            ensure(release["profile"]==input["profile"])?;
                            require_issued(a,&release).await?;
                            authorize_selection(a,id.subject,input,&source).await?;
                            if input["market"]=="BINANCE_USDM" {
                                crate::market_source::references::recheck(a,id.subject,&source,
                                    &material.evidence["dataset"]["reference_seals"],true).await?;
                            }
                            let proof = verified.ok_or(Error::MissingEvidence)??;
                            let hold = proof.hold()?;
                            manual::publish(
                                tx, &mut row, &strategy, &material.evidence, result,
                                &diagnostic, &policy_record,
                            ).await?;
                            Ok::<_, Error>(hold)
                        }.await;
                        match publication {
                            Ok(hold) => {
                                tx.batch_execute("RELEASE SAVEPOINT validation_publication").await.map_err(db)?;
                                Ok((row, Some(hold)))
                            }
                            Err(error @ (Error::Configuration(_) | Error::Unavailable | Error::OutcomeUnknown)) => Err(error),
                            Err(refusal) => {
                                tx.batch_execute("ROLLBACK TO SAVEPOINT validation_publication; RELEASE SAVEPOINT validation_publication").await.map_err(db)?;
                                // The local copy may already say READY.
                                row = read_preparation_record(tx, id.subject, ns, &id.future, KIND).await?;
                                ensure(row.id == registered.id && row.state == "RUNNING"
                                    && row.phase == "VALIDATING" && row.revision == registered.revision
                                    && row.accepted == registered.accepted && row.outputs == *out)?;
                                block_validation(tx, &mut row, &diagnostic, format!("{refusal:?}")).await?;
                                Ok((row, None))
                            }
                        }
                    })
                    .await
                    .map(|(row, _hold)| row)
            })
            .await?;
        drop(binding);
        if finished.state == "CANCELLED" {
            self.release_cancelled(id).await?;
        }
        Ok(response(&finished))
    }
}
