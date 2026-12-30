//! 消费唯一预约。回执、冻结绑定与 Run 都从同一 READY 和原未来命令推导。
use super::*;
use crate::admission::Execution;
use crate::storage::{
    attempt::{BINDING_LIMIT, Candidate},
    consume_backtest_reservation,
};
use preparation::{Identity, Material, response, transition};
mod cancel;
pub(super) use cancel::{drain, verify_cancel};

struct Reservation {
    fingerprint: String,
    specification: Value,
    admission: Value,
    binding: Value,
    confirmation: Value,
}

impl Reservation {
    fn confirmed(row: &OriginalPreparation, binding: &Value) -> Result<Self> {
        ensure(row.state == "READY" && row.phase == "CONFIRMED" && row.revision == 6)?;
        let expected = Self::new(&row.accepted, &row.outputs)?;
        ensure(
            *binding == expected.binding && row.outputs["confirmation"] == expected.confirmation,
        )?;
        Ok(expected)
    }

    fn new(a: &Value, o: &Value) -> Result<Self> {
        let future = command(&a["input"]["backtest_command_id"])?;
        let run = backtest_run_id(&future);
        let preparation = command(&a["command_id"])?;
        let ready = pin(&o["preparation_fingerprint"])?;
        let generation = pin(&a["input"]["expected_active_generation"])?;
        let owner = text(&a["owner"])?;
        let ns = text(&a["semantic_store_id"])?;
        ensure(
            a["runtime_work_id"] == run
                && o.get("cancel_request").is_none()
                && o.get("cancellation").is_none(),
        )?;
        let binding = &o["runtime_work_binding"];
        ensure(
            binding["work_id"] == run
                && binding["reason"] == "backtest"
                && binding["actor"] == owner
                && binding["generation_fingerprint"] == generation,
        )?;
        let fingerprint = digest(
            &json!({"schema_version":1,"contract":"ONLYALPHA_CREATE_MANUAL_BACKTEST_V1",
            "namespace":ns,"owner":owner,"command_id":future.as_str(),"run_id":run,
            "preparation_command_id":preparation.as_str(),"preparation_fingerprint":ready}),
        )?;
        let mut specification = json!({"schema_version":4,"contract":"ONLYALPHA_BACKTEST_SPECIFICATION_V4",
            "profile":a["input"]["profile"],"preparation_fingerprint":ready,
            "runtime_generation_fingerprint":generation,"release_manifest_fingerprint":a["input"]["release_manifest_fingerprint"],
            "strategy_revision":a["input"]["origin"]["strategy_revision_fingerprint"],
            "strategy_fingerprint":pin(&o["strategy_fingerprint"])?,"validation_fingerprint":pin(&o["validation_fingerprint"])?,
            "freeze_record_fingerprint":pin(&o["freeze_record_fingerprint"])?,"source":o["source"],
            "input_fingerprint":pin(&o["producer"]["input_fingerprint"])?});
        if a["input"]["schema_version"] == 4 {
            specification["market"] = a["input"]["market"].clone();
        }
        let spec = digest(&specification)?;
        let mut admission = json!({"schema_version":3,"contract":"ONLYALPHA_BACKTEST_ADMISSION_V3","namespace":ns,
            "owner":owner,"run_id":run,"command_id":future.as_str(),"preparation_command_id":preparation.as_str(),
            "preparation_fingerprint":ready,"specification_fingerprint":spec,"runtime_work_binding":binding,
            "grant_preparation_command_id":command(&o["grant_preparation_command_id"])?.as_str(),
            "qualification_command_id":command(&o["qualification_command_id"])?.as_str(),
            "qualification_decision_fingerprint":pin(&o["qualification_decision_fingerprint"])?,
            "promotion_fingerprint":pin(&o["promotion_fingerprint"])?});
        if a["input"]["schema_version"] == 4 {
            admission["market"] = specification["market"].clone();
            admission["profile"] = specification["profile"].clone();
        }
        let resolution = digest(&admission)?;
        preparation::check_selection(&a["input"], &o["source"])?;
        let plan = crate::admission::backtest_result_plan(&o["source"])?;
        let mut binding = json!({"schema_version":1,"contract":"ONLYALPHA_FROZEN_BACKTEST_V1","kind":"BACKTEST",
            "scope":{"namespace":ns,"owner":owner,"run_id":run},"command_id":future.as_str(),
            "preparation_command_id":preparation.as_str(),"preparation_fingerprint":ready,
            "specification_fingerprint":spec,"admission_fingerprint":resolution,
            "runtime_generation":generation,"runtime_work_binding":binding,
            "input_fingerprint":specification["input_fingerprint"],"result_plan":plan});
        if a["input"]["schema_version"] == 4 {
            binding["market"] = specification["market"].clone();
            binding["profile"] = specification["profile"].clone();
            binding["strategy_fingerprint"] = specification["strategy_fingerprint"].clone();
            binding["release_manifest_fingerprint"] =
                specification["release_manifest_fingerprint"].clone();
        }
        let (bytes, binding_fp) = canonical(&binding)?;
        if bytes.len() > BINDING_LIMIT {
            return Err(Error::Invalid);
        }
        let confirmation = json!({"schema_version":1,"contract":"ONLYALPHA_CONFIRMED_BACKTEST_V1",
            "command_id":future.as_str(),"command_fingerprint":fingerprint,"run_id":run,
            "preparation_command_id":preparation.as_str(),"preparation_fingerprint":ready,
            "specification_fingerprint":spec,"admission_fingerprint":resolution,"binding_fingerprint":binding_fp});
        Ok(Self {
            fingerprint,
            specification,
            admission,
            binding,
            confirmation,
        })
    }
    fn receipt(&self, at: &str) -> Value {
        let mut receipt = self.confirmation.clone();
        receipt["accepted_at"] = json!(at);
        receipt
    }
    async fn insert(
        &self,
        a: &AuthorityTransaction<'_, '_>,
        id: &Identity<'_>,
        ready: &str,
        at: &str,
    ) -> Result<()> {
        let tx = a.sql();
        let run = backtest_run_id(&id.future);
        let spec = digest(&self.specification)?;
        let resolution = digest(&self.admission)?;
        consume_backtest_reservation(
            tx,
            id.subject,
            &id.preparation,
            &id.future,
            ready,
            &self.fingerprint,
        )
        .await?;
        tx.execute("INSERT INTO public.backtest_run(run_id,revision,state,specification_schema_version,specification_fingerprint,
            specification_payload,admission_resolution_schema_version,admission_resolution_fingerprint,admission_resolution_payload,queued_at)
            VALUES ($1::text::uuid,0,'QUEUED',4,$2,$3::text::jsonb,3,$4,$5::text::jsonb,$6::text::timestamptz)",
            &[&run,&spec,&canonical(&self.specification)?.0,&resolution,&canonical(&self.admission)?.0,&at]).await.map_err(db)?;
        let (payload, fp) = canonical(&self.binding)?;
        a.job_publisher(async |publisher| {
            publisher
                .execute(
                    "INSERT INTO public.job_frozen_binding(job_kind,run_id,namespace_id,owner_id,
                specification_fingerprint,admission_fingerprint,binding_fingerprint,payload)
                VALUES ('BACKTEST',$1::text::uuid,$2::text::uuid,$3,$4,$5,$6,$7)",
                    &[
                        &run,
                        &a.semantic_store(),
                        &id.subject.id(),
                        &spec,
                        &resolution,
                        &fp,
                        &payload,
                    ],
                )
                .await
                .map_err(db)?;
            Ok::<_, Error>(())
        })
        .await?;
        insert_receipt(
            tx,
            &id.future,
            "CREATE_BACKTEST_RUN",
            &self.fingerprint,
            "BACKTEST_RUN",
            &run,
            at,
        )
        .await
    }
}

pub(super) fn expected_confirmation(row: &OriginalPreparation) -> Result<Value> {
    Ok(Reservation::new(&row.accepted, &row.outputs)?.confirmation)
}

// 结果已按 Run 和发布指纹完成四成员复核。再用原准备重建规格，取回被规格摘要
// 约束的策略修订与定义。下一开盘的冻结绑定和统计没有独立的 profile 字段。
fn report_specification(
    row: &OriginalPreparation,
    binding: &Value,
    stats: &Value,
) -> Result<Value> {
    if row.outputs.get("confirmation").is_none()
        || row.accepted["input"]["origin"]["kind"] != "MANUAL_STRATEGY"
    {
        return Err(Error::MissingEvidence);
    }
    let spec = Reservation::confirmed(row, binding)?.specification;
    let source = &spec["source"];
    let (start, end) = preparation::sample_window(source)?;
    let [start_ns, end_ns, bars] =
        [start, end, (end - start) / preparation::MINUTE_NS].map(|n| n.to_string());
    ensure(
        stats["schema_version"] == 1
            && stats["run_id"] == binding["scope"]["run_id"]
            && stats["specification_fingerprint"] == binding["specification_fingerprint"]
            && stats["strategy_revision_fingerprint"] == spec["strategy_revision"]
            && stats["release_manifest_fingerprint"] == spec["release_manifest_fingerprint"]
            && stats["market_data_revision_fingerprint"]
                == crate::market_source::replay_revision(source)?
            && stats["instrument_id"] == source["instrument_id"]
            && stats["start_ns"] == start_ns
            && stats["end_ns"] == end_ns
            && stats["bar_count"] == bars
            && stats.get("profile") == binding.get("profile")
            && if spec["profile"] == crate::runtime_generation::BACKTEST_PROFILE {
                stats["market"] == "BINANCE_SPOT"
            } else {
                stats["market"] == spec["market"]
            },
    )?;
    Ok(spec)
}

pub(in crate::admission) async fn report_strategy(
    settings: &crate::storage::PostgresSettings,
    subject: &AuthenticatedSubject,
    run: &CommandId,
    binding: &Value,
    stats: &Value,
) -> Result<(Value, crate::admission::strategy_view::View, Value)> {
    let namespace = settings.semantic_store();
    if !subject.requires_source_check()
        || binding["scope"]["owner"] != subject.id()
        || binding["scope"]["namespace"] != namespace
    {
        return Err(Error::Denied);
    }
    let future = command(&binding["command_id"]).map_err(|_| Error::Corrupt)?;
    ensure(binding["scope"]["run_id"] == run.as_str() && backtest_run_id(&future) == run.as_str())?;
    AuthoritySession::connect(settings)
        .await?
        .control_snapshot(async |authority| {
            let row =
                read_preparation_record(authority.sql(), subject, namespace, &future, KIND).await?;
            let spec = report_specification(&row, binding, stats)?;
            let origin = &row.accepted["input"]["origin"];
            let view = crate::admission::strategy_view::load(authority, subject, origin).await?;
            let detail = view.backtest_detail(origin, &spec)?;
            Ok((detail, view, spec["source"].clone()))
        })
        .await
}

/// Bounded authorization recheck under the actual Run lock. Dataset and WASM
/// re-execution belong outside the heartbeat session.
pub(crate) async fn verify_backtest_candidate(
    tx: &Transaction<'_>,
    run: &CommandId,
    binding: &Value,
) -> Result<Candidate> {
    let subject =
        AuthenticatedSubject::from_authenticated_identity(text(&binding["scope"]["owner"])?)?;
    let ns = text(&binding["scope"]["namespace"])?;
    let future = command(&binding["command_id"])?;
    if backtest_run_id(&future) != run.as_str() {
        return Err(Error::Corrupt);
    }
    let row = read_preparation_record(tx, &subject, ns, &future, KIND).await?;
    let expected = Reservation::confirmed(&row, binding)?;
    let r=tx.query_opt("SELECT r.revision FROM public.backtest_run r
        JOIN public.product_command_receipt c ON c.outcome_id=r.run_id::text AND c.outcome_kind='BACKTEST_RUN'
        JOIN public.product_command_admission a USING(command_id,command_kind,command_fingerprint)
        JOIN public.strategy_validation_publication v ON v.preparation_command_id=$8::text::uuid AND v.validation_version=1
        JOIN public.strategy_freeze_record f ON f.preparation_command_id=v.preparation_command_id
            AND f.strategy_validation_fingerprint=v.validation_fingerprint AND f.schema_version=5
        JOIN public.strategy_catalog s ON s.strategy_fingerprint=f.strategy_fingerprint AND s.semantic_namespace_id=$9::text::uuid
        JOIN public.strategy_promotion_record p ON p.strategy_fingerprint=s.strategy_fingerprint AND p.schema_version=3
        JOIN public.qualification_command_admission q ON q.decision_fingerprint=p.qualification_decision_fingerprint
            AND q.subject_strategy_fingerprint=s.strategy_fingerprint AND q.state='COMPLETED' AND q.schema_version=2
        WHERE r.run_id=$1::text::uuid AND c.command_id=$2::text::uuid AND c.command_kind='CREATE_BACKTEST_RUN'
          AND c.command_fingerprint=$3 AND c.schema_version=1 AND a.schema_version=1 AND r.queued_at=c.accepted_at
          AND r.specification_schema_version=4 AND r.admission_resolution_schema_version=3
          AND r.specification_fingerprint=$4 AND r.specification_payload=$5::text::jsonb
          AND r.admission_resolution_fingerprint=$6 AND r.admission_resolution_payload=$7::text::jsonb
          AND v.accepted_fingerprint=$10 AND v.validation_fingerprint=r.specification_payload->>'validation_fingerprint'
          AND v.validation_payload::jsonb->'material'->>'input_fingerprint'=r.specification_payload->>'input_fingerprint'
          AND f.freeze_record_fingerprint=r.specification_payload->>'freeze_record_fingerprint'
          AND f.actor=$11 AND s.strategy_fingerprint=r.specification_payload->>'strategy_fingerprint'
          AND p.promotion_record_fingerprint=r.admission_resolution_payload->>'promotion_fingerprint'
          AND p.decision='APPROVED' AND p.actor=f.actor AND p.previous_record_fingerprint IS NULL
          AND q.decision_fingerprint=r.admission_resolution_payload->>'qualification_decision_fingerprint'
          AND q.command_id::text=r.admission_resolution_payload->>'qualification_command_id'
          AND q.preparation_command_id::text=r.admission_resolution_payload->>'grant_preparation_command_id'",
        &[&run.as_str(),&future.as_str(),&expected.fingerprint,&digest(&expected.specification)?,
          &canonical(&expected.specification)?.0,&digest(&expected.admission)?,&canonical(&expected.admission)?.0,
          &row.id,&ns,&digest(&row.accepted)?,&subject.id()]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    let admission = digest(&expected.admission)?;
    Ok(Candidate {
        backtest_profile: Some(text(&row.accepted["input"]["profile"])?.to_owned()),
        minute_source: (row.accepted["input"]["schema_version"] == 4)
            .then(|| row.accepted["input"]["source"].clone()),
        kind: KIND,
        owner: subject.id().into(),
        command_id: future,
        run_id: run.clone(),
        generation: pin(&binding["runtime_generation"])?.to_owned(),
        original_binding: binding["runtime_work_binding"].clone(),
        specification_fingerprint: digest(&expected.specification)?,
        admission_fingerprint: admission.clone(),
        authorization_fingerprint: admission,
        binding_fingerprint: digest(binding)?,
        revision: r.get(0),
    })
}

pub(crate) async fn backtest_receipt(
    a: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    future: &CommandId,
    accepted: &Value,
    outputs: &Value,
    stored: &str,
    at: &str,
) -> Result<Value> {
    let reservation = Reservation::new(accepted, outputs)?;
    let run = CommandId::parse(&backtest_run_id(future))?;
    let candidate = verify_backtest_candidate(a.sql(), &run, &reservation.binding).await?;
    ensure(
        candidate.owner == subject.id()
            && candidate.command_id == *future
            && reservation.fingerprint == stored
            && outputs["confirmation"] == reservation.confirmation,
    )?;
    let (body, hash) = canonical(&reservation.binding)?;
    a.job_read(async |tx|{
        tx.query_opt("SELECT 1 FROM public.job_frozen_binding WHERE job_kind='BACKTEST' AND run_id=$1::text::uuid
            AND namespace_id=$2::text::uuid AND owner_id=$3 AND specification_fingerprint=$4
            AND admission_fingerprint=$5 AND binding_fingerprint=$6 AND payload=$7",
            &[&run.as_str(),&a.semantic_store(),&subject.id(),&candidate.specification_fingerprint,
              &candidate.admission_fingerprint,&hash,&body]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
        Ok::<_,Error>(())
    }).await?;
    Ok(reservation.receipt(at))
}

impl AdmissionService {
    pub(super) async fn confirm_manual(
        &self,
        id: &Identity<'_>,
        ready: &str,
        choice: (&str, &str),
    ) -> Result<Value> {
        let ns = self.settings.semantic_store();
        let mut session = AuthoritySession::connect(&self.settings).await?;
        let (original, prior) = session
            .control_snapshot(async |a| {
                let row =
                    read_preparation_record(a.sql(), id.subject, ns, &id.future, KIND).await?;
                let input = &row.accepted["input"];
                if input["profile"] != choice.1
                    || input["market"].as_str().unwrap_or("BINANCE_SPOT") != choice.0
                    || row.id != id.preparation.as_str()
                    || row.state != "READY"
                    || row.outputs["preparation_fingerprint"] != ready
                {
                    return Err(Error::Conflict);
                }
                let old = admission_receipt(
                    a,
                    id.subject,
                    &id.future,
                    KIND,
                    &row.accepted,
                    &row.outputs,
                    None,
                )
                .await?;
                Ok((row, old))
            })
            .await?;
        // 回执与原准备取自同一快照。授权锁可能等待撤权提交，随后须以新的
        // READ COMMITTED 语句读取最新决定，不能继续使用等待前的快照。
        let input = &original.accepted["input"];
        if input["schema_version"] == 4 {
            session
                .observe(async |a| {
                    check_backtest_source_access(a, id.subject, &input["source"]).await
                })
                .await?;
        }
        if let Some(receipt) = prior {
            return Ok(receipt);
        }
        let material = Material::reopen(self, id.subject, &original).await?;
        let runtime = RuntimeGenerations::open(&semantic_root()?, ns)?;
        let generation = pin(&original.accepted["input"]["expected_active_generation"])?;
        let work = CommandId::parse(&backtest_run_id(&id.future))?;
        self.with_writer(async |writer| {
            writer
                .durable(async |a| {
                    let mut row = id.lock(a).await?;
                    if row.state != "READY" || row.outputs["preparation_fingerprint"] != ready {
                        return Err(Error::Conflict);
                    }
                    if let Some(prior) = admission_receipt(
                        a,
                        id.subject,
                        &id.future,
                        KIND,
                        &row.accepted,
                        &row.outputs,
                        None,
                    )
                    .await?
                    {
                        let input = &row.accepted["input"];
                        if input["schema_version"] == 4 {
                            check_backtest_source_access(a, id.subject, &input["source"]).await?;
                        }
                        return Ok((prior, None));
                    }
                    ensure(row.accepted == original.accepted && row.outputs == original.outputs)?;
                    if crate::runtime_generation::diagnostic::ENABLED {
                        crate::storage::attempt::check_pending(
                            a,
                            generation,
                            crate::runtime_generation::diagnostic::QueueCheck::Enqueue {
                                command: &id.future,
                            },
                        )
                        .await?;
                    }
                    let validation = manual::verify_ready(a.sql(), &row, &policy(ns)?).await?;
                    ensure(
                        validation["material"] == manual::retained_material(&material.evidence)?,
                    )?;
                    material
                        .authorize(
                            a,
                            id.subject,
                            &row.accepted["input"],
                            &row.outputs["source"],
                        )
                        .await?;
                    let hold = runtime.hold_work(KIND, id.subject, &work, generation)?;
                    hold.require_backtest_execution(text(&row.accepted["input"]["profile"])?)?;
                    let exact = runtime.observe_work(KIND, id.subject, &work, generation)?;
                    ensure(
                        exact["binding"] == row.outputs["runtime_work_binding"]
                            && exact["release"].is_null(),
                    )?;
                    let request = Reservation::new(&row.accepted, &row.outputs)?;
                    let mut output = row.outputs.clone();
                    transition(a.sql(), &mut row, "RUNNING", "CONFIRMING", output.clone()).await?;
                    let at = stamp(a.sql()).await?.0;
                    request.insert(a, id, ready, &at).await?;
                    output["confirmation"] = request.confirmation.clone();
                    transition(a.sql(), &mut row, "READY", "CONFIRMED", output).await?;
                    let receipt = admission_receipt(
                        a,
                        id.subject,
                        &id.future,
                        KIND,
                        &row.accepted,
                        &row.outputs,
                        Some(&request.fingerprint),
                    )
                    .await?
                    .ok_or(Error::MissingEvidence)?;
                    hold.verify()?;
                    Ok((receipt, Some(hold)))
                })
                .await
                .map(|(receipt, _hold)| receipt)
        })
        .await
    }

    pub(crate) async fn reopen_backtest(
        &self,
        candidate: &Candidate,
        memory: &mut crate::memory::MemoryReservation,
    ) -> Result<Execution> {
        let subject = AuthenticatedSubject::from_authenticated_identity(&candidate.owner)?;
        let ns = self.settings.semantic_store();
        let mut session = AuthoritySession::connect(&self.settings).await?;
        let (row, record) = session
            .control_snapshot(async |a| {
                let row =
                    read_preparation_record(a.sql(), &subject, ns, &candidate.command_id, KIND)
                        .await?;
                let receipt = admission_receipt(
                    a,
                    &subject,
                    &candidate.command_id,
                    KIND,
                    &row.accepted,
                    &row.outputs,
                    None,
                )
                .await?
                .ok_or(Error::MissingEvidence)?;
                let record = manual::verify_ready(a.sql(), &row, &policy(ns)?).await?;
                ensure(
                    receipt["run_id"] == candidate.run_id.as_str()
                        && receipt["specification_fingerprint"]
                            == candidate.specification_fingerprint
                        && receipt["binding_fingerprint"] == candidate.binding_fingerprint
                        && receipt["admission_fingerprint"] == candidate.admission_fingerprint,
                )?;
                Ok::<_, Error>((row, record))
            })
            .await?;
        let material = Material::reopen_reserved(self, &subject, &row, memory).await?;
        ensure(
            manual::retained_material(&material.evidence)? == record["material"]
                && row.outputs["runtime_work_binding"] == candidate.original_binding,
        )?;
        let image = pin(&material.evidence["strategy"]["native"]["executable_sha256"])?;
        let verified = spot::validate(&material.input, material.objects.clone(), image)?;
        ensure(verified == record["result"])?;
        Ok(Execution {
            publication: Some(crate::publication::Inputs {
                binding: Reservation::new(&row.accepted, &row.outputs)?.binding,
                axis: Value::Null,
            }),
            input: material.input,
            objects: Some(material.objects),
            binding: candidate.binding_fingerprint.clone(),
            specification: candidate.specification_fingerprint.clone(),
            admission: candidate.admission_fingerprint.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> (Value, Value) {
        let generation = "a".repeat(64);
        let future = "2a389e21-7332-479a-816e-3d193958101f";
        let run = backtest_run_id(&CommandId::parse(future).unwrap());
        let source = json!({
            "kind":"RECORDED_REVISION", "instrument_id":"BTCUSDT.BINANCE",
            "bar_semantic":onlyalpha_domain::market::OnlyBarSemantic::fixed_duration(1.into(), None)
                .unwrap().to_record(),
            "market_data_revision_fingerprint":"b".repeat(64),
            "start_ns":0, "end_ns":240_000_000_000_i64
        });
        let accepted = json!({
            "input":{"schema_version":3, "backtest_command_id":future,
                "expected_active_generation":generation,"source":source},
            "owner":"analyst","semantic_store_id":"c73415d7-0b61-477c-8347-9a40cc3bdaa8",
            "command_id":"65fa9389-8e87-44fb-9b02-808b75b50e76","runtime_work_id":run
        });
        let outputs = json!({
            "source":source, "preparation_fingerprint":"1".repeat(64),
            "runtime_work_binding":{"work_id":run,"actor":"analyst","reason":"backtest",
                "generation_fingerprint":generation},
            "strategy_fingerprint":"2".repeat(64),"validation_fingerprint":"3".repeat(64),
            "freeze_record_fingerprint":"4".repeat(64),"producer":{"input_fingerprint":"5".repeat(64)},
            "grant_preparation_command_id":"d8fc5160-ede3-4771-b20c-821c289c286a",
            "qualification_command_id":"2a4d00a8-1232-4421-bbdb-4a03b4763b50",
            "qualification_decision_fingerprint":"6".repeat(64),"promotion_fingerprint":"7".repeat(64)
        });
        (accepted, outputs)
    }

    #[test]
    fn report_joins_each_profile_to_its_confirmed_strategy_and_sample() {
        use crate::runtime_generation::{
            BACKTEST_PROFILE, MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE,
        };
        for (version, profile, market, instrument) in [
            (2, BACKTEST_PROFILE, "BINANCE_SPOT", "BTCUSDT.BINANCE"),
            (3, BACKTEST_PROFILE, "BINANCE_SPOT", "BTCUSDT.BINANCE"),
            (4, MINUTE_SPOT_PROFILE, "BINANCE_SPOT", "BTCUSDT.BINANCE"),
            (
                4,
                MINUTE_USDM_PROFILE,
                "BINANCE_USDM",
                crate::integration::USDM_INSTRUMENT,
            ),
        ] {
            let (mut accepted, mut outputs) = ready();
            let input = &mut accepted["input"];
            input["schema_version"] = json!(version);
            input["profile"] = json!(profile);
            input["origin"] = json!({"kind":"MANUAL_STRATEGY","strategy_id":"private.strategy.report",
                "strategy_revision_fingerprint":"8".repeat(64)});
            input["release_manifest_fingerprint"] = json!("9".repeat(64));
            outputs["source"]["instrument_id"] = json!(instrument);
            outputs["source"]["end_ns"] = json!(86_400_000_000_000_i64);
            input["source"] = outputs["source"].clone();
            if version == 2 {
                // 原准备未选定回放范围，确认后只能读取实际冻结的选择。
                input["source"] = json!({"instrument_id":instrument});
            } else if version == 4 {
                input["market"] = json!(market);
            }
            let frozen = Reservation::new(&accepted, &outputs).unwrap();
            let binding = frozen.binding;
            let mut stats = json!({"schema_version":1,"run_id":accepted["runtime_work_id"],
                "specification_fingerprint":binding["specification_fingerprint"],
                "strategy_revision_fingerprint":"8".repeat(64),"release_manifest_fingerprint":"9".repeat(64),
                "market_data_revision_fingerprint":"b".repeat(64),"market":market,
                "instrument_id":instrument,"start_ns":"0","end_ns":"86400000000000","bar_count":"1440"});
            if version == 4 {
                stats["profile"] = json!(profile);
            }
            outputs["confirmation"] = frozen.confirmation;
            let mut row = OriginalPreparation {
                state: "READY".into(),
                phase: "CONFIRMED".into(),
                revision: 6,
                id: accepted["command_id"].as_str().unwrap().into(),
                accepted,
                outputs,
                cancellation: None,
            };
            assert_eq!(
                report_specification(&row, &binding, &stats).unwrap(),
                frozen.specification
            );
            for key in [
                "run_id",
                "profile",
                "market",
                "strategy_revision_fingerprint",
                "specification_fingerprint",
                "release_manifest_fingerprint",
                "market_data_revision_fingerprint",
                "end_ns",
                "bar_count",
            ] {
                let mut other = stats.clone();
                other[key] = json!("f".repeat(64));
                assert_eq!(
                    report_specification(&row, &binding, &other),
                    Err(Error::Corrupt),
                    "{key}"
                );
            }
            let mut other = binding.clone();
            other["input_fingerprint"] = json!("e".repeat(64));
            assert_eq!(
                report_specification(&row, &other, &stats),
                Err(Error::Corrupt)
            );
            row.outputs["confirmation"]["binding_fingerprint"] = json!("f".repeat(64));
            assert_eq!(
                report_specification(&row, &binding, &stats),
                Err(Error::Corrupt)
            );
            row.outputs.as_object_mut().unwrap().remove("confirmation");
            assert_eq!(
                report_specification(&row, &binding, &stats),
                Err(Error::MissingEvidence)
            );
        }
    }

    #[test]
    fn two_year_result_plan_freezes_the_whole_minute_axis() {
        let (accepted, _) = ready();
        let mut source = accepted["input"]["source"].clone();
        const N: i64 = 731 * 1440;
        source["end_ns"] = json!(N * 60_000_000_000);
        let plan = result_plan(&source).unwrap();
        let close = &plan["members"][1];
        assert_eq!(close["rows"], N);
        assert!(pin(&close["axis"]).is_ok());
        assert!(onlyalpha_json::compact_len(&plan) < 4096);
    }

    #[test]
    fn confirmation_freezes_the_sample_axis_and_defers_only_execution_counts() {
        let (accepted, outputs) = ready();
        let frozen = Reservation::new(&accepted, &outputs).unwrap();
        let plan = &frozen.binding["result_plan"];
        assert_eq!(plan["kind"], "BACKTEST");
        let members = plan["members"].as_array().unwrap();
        assert_eq!(members.len(), 4);
        for (member, role) in members.iter().zip([
            "CAUSAL_EVIDENCE",
            "CLOSE_CURVE",
            "ECONOMIC_RESULT",
            "EXECUTION_FACTS",
        ]) {
            assert_eq!(member["kind"], role);
            assert_eq!(member["key"], role.to_ascii_lowercase());
            pin(&member["schema"]).unwrap();
        }
        for root in [&members[0], &members[2]] {
            assert_eq!(root["rows"], 1);
            assert_eq!(root.get("axis"), Some(&Value::Null));
            assert!(root.get("axis_rule").is_none());
        }
        assert_eq!(members[1]["rows"], 4);
        // 四个半开分钟区间，按收盘点的十进制字符串对独立计算。
        assert_eq!(
            members[1]["axis"],
            "87c00489a34e1584ef6bfd2b13ccab2955bdd4696bd3ba203d70b1ce9b5799cc"
        );
        assert_eq!(members[3].get("rows"), Some(&Value::Null));
        assert_eq!(members[3].get("axis"), Some(&Value::Null));
        assert_eq!(
            members[3]["axis_rule"],
            "2f3c823df0817d0786bbeb9eb3e939f712432c00c1d23f2cd0a5915cb2d9b5ef"
        );
        let mut missing_plan = frozen.binding.clone();
        missing_plan.as_object_mut().unwrap().remove("result_plan");
        assert_ne!(
            digest(&missing_plan).unwrap(),
            frozen.confirmation["binding_fingerprint"]
        );
    }

    #[test]
    fn confirmation_refuses_a_changed_or_incomplete_sample_window() {
        let (mut accepted, mut outputs) = ready();
        outputs["source"]["end_ns"] = json!(180_000_000_000_i64);
        assert!(Reservation::new(&accepted, &outputs).is_err());
        for end in [0, 240_000_000_001_i64, 86_460_000_000_000_i64, i64::MAX] {
            outputs["source"]["end_ns"] = json!(end);
            accepted["input"]["source"] = outputs["source"].clone();
            assert!(Reservation::new(&accepted, &outputs).is_err());
        }
    }
}
