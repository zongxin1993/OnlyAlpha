//! 取消意图和生产者回收是两份事实。仅在原事务已确认后释放生命周期绑定。
use super::*;

const CANCEL: &str = "CANCEL_BACKTEST_PREPARATION";
fn request(row: &OriginalPreparation, cancel: &CommandId, at: &str) -> Result<(Value, String)> {
    let mut record = json!({"schema_version":1,"contract":"ONLYALPHA_MANUAL_CANCEL_V1",
        "namespace":row.accepted["semantic_store_id"],"owner":row.accepted["owner"],
        "accepted_fingerprint":digest(&row.accepted)?,"preparation_command_id":row.id,
        "command_id":row.accepted["input"]["backtest_command_id"],"run_id":row.accepted["runtime_work_id"],
        "cancellation_command_id":cancel.as_str()});
    let intent = digest(&record)?;
    record["requested_at"] = json!(at);
    Ok((record, intent))
}

fn cancellation(out: &Value, exit: &Value) -> Result<Value> {
    let request = &out["cancel_request"];
    if out.get("producer").is_some() {
        if exit.is_null() {
            ensure(
                out["validation_failure"] == json!({"process":null,"reason":"Start"})
                    && out.get("validation_fingerprint").is_none(),
            )?;
        } else if exit["reaped"] != true
            || exit["pid"].as_u64().is_none_or(|pid| pid <= 1)
            || exit["elapsed_ms"].as_u64().is_none()
            || exit["signal"].is_null() == exit["exit_code"].is_null()
        {
            return Err(Error::OutcomeUnknown);
        }
    } else if !exit.is_null() {
        return Err(Error::Corrupt);
    }
    Ok(
        json!({"schema_version":1,"contract":"ONLYALPHA_MANUAL_CANCELLED_V1",
        "request_fingerprint":digest(request)?,"cancelled_at":request["requested_at"],
        "producer":out["producer"],"exit":exit}),
    )
}

pub(in crate::admission::backtest) async fn verify_cancel(
    tx: &Transaction<'_>,
    row: &OriginalPreparation,
) -> Result<()> {
    let out = &row.outputs;
    let original = &out["cancel_request"];
    let id = command(&original["cancellation_command_id"])?;
    let at = text(&original["requested_at"])?;
    let (expected, fp) = request(row, &id, at)?;
    ensure(*original == expected && out.get("confirmation").is_none())?;
    tx.query_opt("SELECT 1 FROM public.product_command_admission a JOIN public.product_command_receipt r
        USING(command_id,command_kind,command_fingerprint) WHERE command_id=$1::text::uuid AND command_kind=$2
        AND command_fingerprint=$3 AND outcome_kind='RESEARCH_PREPARATION_OPERATION' AND outcome_id=$4
        AND r.accepted_at=$5::text::timestamptz AND r.schema_version=1 AND a.schema_version=1",
        &[&id.as_str(),&CANCEL,&fp,&digest(original)?,&at]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    if row.state == "CANCELLED" {
        let final_record = &out["cancellation"];
        if out.get("producer").is_some() {
            preparation::verify_scope(row)?;
        }
        ensure(
            *final_record == cancellation(out, &final_record["exit"])?
                && row.cancellation.as_ref() == Some(final_record),
        )?;
    } else {
        ensure(row.state == "CANCEL_REQUESTED" && out.get("cancellation").is_none())?;
    }
    Ok(())
}

pub(in crate::admission::backtest) async fn drain(
    a: &AuthorityTransaction<'_, '_>,
    row: &mut OriginalPreparation,
    exit: Value,
) -> Result<()> {
    verify_cancel(a.sql(), row).await?;
    let mut out = row.outputs.clone();
    out["cancellation"] = cancellation(&out, &exit)?;
    transition(a.sql(), row, "CANCELLED", "OWNER_DRAINED", out).await
}

impl AdmissionService {
    pub(in crate::admission::backtest) async fn cancel_manual(
        &self,
        id: &Identity<'_>,
        cancel: CommandId,
    ) -> Result<Value> {
        if cancel == id.preparation || cancel == id.future {
            return Err(Error::Invalid);
        }
        let (row,receipt)=self.with_writer(async |session|session.durable(async |a|{
            a.lock_commands([&id.preparation,&id.future,&cancel]).await?;
            let mut row=id.locked(a).await?;
            if let Some(prior)=admission_receipt(a,id.subject,&id.future,KIND,&row.accepted,&row.outputs,None).await?{
                return Ok((row,Some(prior)))
            }
            if row.outputs.get("cancel_request").is_some(){
                if row.outputs["cancel_request"]["cancellation_command_id"]!=cancel.as_str(){return Err(Error::Conflict)}
                verify_cancel(a.sql(),&row).await?;
                return Ok((row,None))
            }
            let tx=a.sql();
            let at=stamp(tx).await?.0;
            let (record,fp)=request(&row,&cancel,&at)?;
            insert_command(tx,&cancel,CANCEL,&fp).await?;
            insert_receipt(tx,&cancel,CANCEL,&fp,"RESEARCH_PREPARATION_OPERATION",&digest(&record)?,&at).await?;
            let mut out=if row.outputs.is_null(){json!({})}else{row.outputs.clone()};
            out["cancel_request"]=record;
            match row.state.as_str(){
                "RUNNING"|"UNKNOWN"=>transition(tx,&mut row,"CANCEL_REQUESTED","CANCELLATION",out).await?,
                "READY"|"BLOCKED"|"ACCEPTED"|"INPUT_PENDING"=>{
                    let exit=if row.state=="READY"{
                        let stored=tx.query_opt("SELECT producer_payload FROM public.strategy_validation_publication
                              WHERE preparation_command_id=$1::text::uuid AND validation_fingerprint=$2 AND validation_version=1",
                            &[&row.id,&pin(&out["validation_fingerprint"])?]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
                        let raw:&str=stored.try_get(0).map_err(|_|Error::Corrupt)?;
                        let producer=onlyalpha_json::parse_record(raw.as_bytes(),262144).map_err(|_|Error::Corrupt)?;
                        ensure(canonical(&producer)?.0==raw && producer["scope"]==out["producer"] && producer["validation_fingerprint"]==out["validation_fingerprint"])?;
                        producer
                    }else{out["validation_failure"]["process"].clone()};
                    out["cancellation"]=cancellation(&out,&exit)?;
                    transition(tx,&mut row,"CANCELLED","CANCELLATION",out).await?;
                }
                _=>return Err(Error::Conflict)
            }
            Ok((row,None))
        }).await).await?;
        if let Some(prior) = receipt {
            return Ok(prior);
        }
        let mut row = row;
        if row.state == "CANCEL_REQUESTED" {
            if let Some(owner) = row.outputs.get("producer") {
                self.preparations
                    .stop(command(&owner["validation_id"])?.as_str())?;
                return Ok(response(&row));
            }
            row = self
                .with_writer(async |session| {
                    session
                        .durable(async |a| {
                            a.lock_commands([&id.preparation, &id.future, &cancel])
                                .await?;
                            let mut current = id.locked(a).await?;
                            if current.state == "CANCEL_REQUESTED" {
                                ensure(
                                    current.outputs == row.outputs
                                        && current.outputs.get("producer").is_none(),
                                )?;
                                drain(a, &mut current, Value::Null).await?;
                            }
                            Ok::<_, Error>(current)
                        })
                        .await
                })
                .await?;
        }
        self.release_cancelled(id).await?;
        Ok(response(&row))
    }

    pub(in crate::admission::backtest) async fn release_cancelled(
        &self,
        id: &Identity<'_>,
    ) -> Result<()> {
        let ns = self.settings.semantic_store();
        let runtime = RuntimeGenerations::open(&semantic_root()?, ns)?;
        let work = CommandId::parse(&backtest_run_id(&id.future))?;
        self.with_writer(async |session| {
            let row = session
                .durable(async |a| {
                    let row = id.lock(a).await?;
                    ensure(row.state == "CANCELLED")?;
                    verify_cancel(a.sql(), &row).await?;
                    if admission_receipt(
                        a,
                        id.subject,
                        &id.future,
                        KIND,
                        &row.accepted,
                        &row.outputs,
                        None,
                    )
                    .await?
                    .is_some()
                    {
                        return Err(Error::Conflict);
                    }
                    a.verify().await?;
                    Ok(row)
                })
                .await?;
            let generation = pin(&row.accepted["input"]["expected_active_generation"])?;
            let retained = runtime.reserved_backtest(id.subject, &work, generation)?;
            let Some(observed) = retained else {
                return ensure(row.outputs.get("runtime_work_binding").is_none());
            };
            if let Some(binding) = row.outputs.get("runtime_work_binding") {
                ensure(*binding == observed["binding"])?;
            }
            let at = text(&row.outputs["cancellation"]["cancelled_at"])?
                .parse()
                .map_err(|_| Error::Corrupt)?;
            if observed["release"].is_null() {
                runtime
                    .release_work(KIND, id.subject, &work, generation, at)
                    .map_err(|_| Error::OutcomeUnknown)?;
            }
            Ok(())
        })
        .await
    }
}
