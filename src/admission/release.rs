//! Cancel an authorized reservation before releasing its original Runtime work.

use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_json::{Value, json};

use crate::{
    runtime_generation::RuntimeGenerations,
    storage::{admission_receipt, canonical, read_preparation_record, research_run_id, stamp},
};

use super::{
    AdmissionError as Error, AdmissionService, AuthenticatedSubject, CommandId, ResearchRequest,
    RunCommandKind,
    research::{request_matches, semantic_root},
};

impl AdmissionService {
    pub(crate) async fn release_research(
        &self,
        subject: &AuthenticatedSubject,
        request: &ResearchRequest,
    ) -> Result<Value, Error> {
        let command = request.command_id();
        let generation = request.generation()?;
        let namespace = self.settings.semantic_store();
        crate::runtime_generation::diagnostic::request(
            namespace,
            subject.id(),
            RunCommandKind::Research,
            request.preparation_id().as_str(),
            command,
        )?;
        let work = CommandId::parse(&research_run_id(command))?;
        let runtime = RuntimeGenerations::open(&semantic_root()?, namespace)?;
        self.with_writer(async |session| {
            let cancellation: Value = session
                .durable(async |authority| {
                    authority
                        .lock_commands([command, request.preparation_id()])
                        .await?;
                    crate::storage::attempt::check_scope(authority, generation).await?;
                    let tx = authority.sql();
                    let original = read_preparation_record(
                        tx,
                        subject,
                        namespace,
                        command,
                        RunCommandKind::Research,
                    )
                    .await?;
                    request_matches(request, &original.id, &original.accepted)?;
                    if admission_receipt(
                        authority,
                        subject,
                        command,
                        RunCommandKind::Research,
                        &original.accepted,
                        &original.outputs,
                        None,
                    )
                    .await?
                    .is_some()
                    {
                        return Err(Error::Conflict);
                    }
                    if original.outputs.is_null() {
                        return Err(Error::MissingEvidence);
                    }
                    let retained = runtime.observe_work(
                        RunCommandKind::Research,
                        subject,
                        &work,
                        generation,
                    )?;
                    if retained["binding"] != original.outputs["runtime_work_binding"]
                        || retained["binding"]["actor"] != subject.id()
                    {
                        return Err(Error::Corrupt);
                    }
                    let at = match &original.cancellation {
                        Some(prior) => prior["cancelled_at"]
                            .as_str()
                            .ok_or(Error::Corrupt)?
                            .to_owned(),
                        None => stamp(tx).await?.0,
                    };
                    let cancellation = json!({
                        "schema_version":1,
                        "contract":"ONLYALPHA_UNADMITTED_RESEARCH_CANCELLATION_V1",
                        "semantic_store_id":namespace,
                        "preparation_command_id":original.id,
                        "research_command_id":command.as_str(),
                        "runtime_work_id":work.as_str(),
                        "runtime_generation_fingerprint":generation,
                        "cancelled_at":at,
                    });
                    if let Some(prior) = original.cancellation {
                        return if prior == cancellation {
                            Ok(cancellation)
                        } else {
                            Err(Error::Corrupt)
                        };
                    }
                    if !retained["release"].is_null() {
                        return Err(Error::Corrupt);
                    }
                    let detail = canonical(&cancellation)?.0;
                    let updated = tx
                        .execute(
                            "UPDATE public.research_preparation
                             SET revision=revision+1,state='CANCELLED',phase='CANCELLATION',
                                 detail_payload=$2
                             WHERE command_id=$1::text::uuid AND owner=$3 AND revision=2
                               AND state='READY' AND phase='INPUT_READY'",
                            &[&original.id, &detail, &subject.id()],
                        )
                        .await
                        .map_err(|_| Error::Unavailable)?;
                    if updated != 1 {
                        return Err(Error::Conflict);
                    }
                    Ok(cancellation)
                })
                .await?;

            // A cancellation with an unknown PostgreSQL outcome cannot authorize
            // release. Reentry recovers the original committed cancellation first.
            let at: OnlyUtcDateTime = cancellation["cancelled_at"]
                .as_str()
                .ok_or(Error::Corrupt)?
                .parse()
                .map_err(|_| Error::Corrupt)?;
            let release = runtime
                .release_work(RunCommandKind::Research, subject, &work, generation, at)
                .map_err(|_| Error::OutcomeUnknown)?;
            Ok(json!({"cancellation":cancellation,"runtime_release":release}))
        })
        .await
    }
}
