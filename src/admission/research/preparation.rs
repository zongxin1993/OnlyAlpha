//! 预约与完成分别走短事务。行情、Dataset、原生工件核验都在写会话外完成。
use super::*;
use crate::{
    market_source::{MAX_CATALOG_BYTES, MAX_PHYSICAL_BYTES, VerifiedDatasetSource},
    memory::{MemoryCharge, MemoryError, MemoryManager, MemoryReservation},
    runtime_generation::{diagnostic, research_factor_record},
    storage::attempt,
};
use onlyalpha_domain::time::OnlyUtcDateTime;
use std::sync::LazyLock;

// 独立于 Worker 的两个执行槽。预留物理读取、目录复核和 Dataset 原件及复核副本。
// 两个并发请求可分别核对同一原命令，后来的请求在读取前明确返回容量不足。
const INPUT_BYTES: usize =
    MAX_PHYSICAL_BYTES + 2 * MAX_CATALOG_BYTES + 2 * crate::research_dataset::LIMIT;
static INPUTS: LazyLock<MemoryManager> =
    LazyLock::new(|| MemoryManager::new(2 * INPUT_BYTES).expect("研究输入准备额度"));

pub(super) fn reserve_inputs() -> Result<MemoryReservation> {
    INPUTS
        .try_reserve(MemoryCharge::workspace(INPUT_BYTES))
        .map_err(|error| match error {
            MemoryError::CapacityUnavailable => Error::Unavailable,
            MemoryError::JobBudgetExceeded | MemoryError::Overflow => Error::InputBudgetExceeded,
        })
}

impl ResearchRequest {
    pub(crate) fn from_accepted(id: &str, document: &Value) -> Result<Self> {
        let mut input = document["input"].clone();
        let fields = input.as_object_mut().ok_or(Error::Corrupt)?;
        let command = fields.remove("research_command_id").ok_or(Error::Corrupt)?;
        if fields.insert("command_id".into(), command).is_some() {
            return Err(Error::Corrupt);
        }
        let request = Self::from_record(&input).map_err(|_| Error::Corrupt)?;
        request_matches(&request, id, document).map_err(|_| Error::Corrupt)?;
        Ok(request)
    }

    fn selection(&self) -> Result<&[Value]> {
        self.input["sources"]
            .as_array()
            .map(Vec::as_slice)
            .filter(|sources| !sources.is_empty())
            .ok_or(Error::Corrupt)
    }

    pub(super) async fn sources(
        &self,
        reader: &mut AuthoritySession,
        window: DatasetWindow,
    ) -> Result<Vec<VerifiedDatasetSource>> {
        let selection = self.selection()?;
        let scopes: Vec<_> = selection.iter().map(|s| &s["source_scope"]).collect();
        window.validate_scopes(&scopes)?;
        let clickhouse = ClickHouseSettings::from_env().map_err(Error::Configuration)?;
        let mut remaining = MAX_CATALOG_BYTES;
        let mut verified = Vec::with_capacity(selection.len());
        for source in selection {
            let segment = verify_sealed_source(
                reader,
                &clickhouse,
                pin(&source["source_revision_fingerprint"])?,
                &source["source_scope"],
            )
            .await
            .map_err(DatasetError::from)?;
            crate::research_dataset::charge_source_proof(&segment, &mut remaining)?;
            verified.push(segment);
        }
        let rows = verified.iter().map(|segment| segment.bars().len()).sum();
        minute_observations(window, rows)?;
        Ok(verified)
    }

    // 冻结和重开都必须与原申请逐项、按顺序吻合。不能只核对第一段或一个集合。
    pub(super) fn frozen_proofs<'a>(
        &self,
        frozen: &'a Value,
    ) -> Result<Vec<(&'a Value, &'a Value)>> {
        let selected = self.selection()?;
        let manifest = &frozen["dataset_manifest"];
        let sources = manifest["provenance"]
            .as_array()
            .filter(|v| v.len() == selected.len())
            .ok_or(Error::Corrupt)?;
        research_market(manifest, &frozen["dataset_lineage"])?;
        selected
            .iter()
            .zip(sources)
            .map(|(part, original)| {
                let sealed = &original["source_metadata"]["sealed_input"];
                if sealed["scope"] != part["source_scope"]
                    || sealed["evidence"]["revision"]["fingerprint"]
                        != part["source_revision_fingerprint"]
                {
                    return Err(Error::Corrupt);
                }
                Ok((&sealed["evidence"], &sealed["segments"]))
            })
            .collect()
    }

    pub(super) async fn original(
        &self,
        tx: &AuthorityTransaction<'_, '_>,
        subject: &AuthenticatedSubject,
    ) -> Result<OriginalPreparation> {
        self.find_original(tx, subject).await?.ok_or(Error::Denied)
    }

    async fn find_original(
        &self,
        tx: &AuthorityTransaction<'_, '_>,
        subject: &AuthenticatedSubject,
    ) -> Result<Option<OriginalPreparation>> {
        let row = match read_preparation_record(
            tx.sql(),
            subject,
            tx.semantic_store(),
            &self.command,
            KIND,
        )
        .await
        {
            Ok(row) => row,
            Err(Error::Denied) => return Ok(None),
            Err(error) => return Err(error),
        };
        // 比较意图前先核对持久化的原修订，防止用另一份有权的修订探测原命令。
        if !subject.allows_research_sources(&row.accepted["input"]["sources"]) {
            return Err(Error::Denied);
        }
        request_matches(self, &row.id, &row.accepted)?;
        self.check_stage(subject, &row)?;
        if row.cancellation.is_some() {
            return Err(Error::MissingEvidence);
        }
        if row.outputs.is_null()
            && admission_receipt(
                tx,
                subject,
                &self.command,
                KIND,
                &row.accepted,
                &row.outputs,
                Some(&self.fingerprint(subject)?),
            )
            .await?
            .is_some()
        {
            return Err(Error::Corrupt);
        }
        Ok(Some(row))
    }

    pub(crate) fn check_stage(
        &self,
        subject: &AuthenticatedSubject,
        row: &OriginalPreparation,
    ) -> Result<()> {
        if row
            .accepted
            .as_object()
            .is_none_or(|fields| fields.len() != 8)
            || row.accepted["accepted_at"]
                .as_str()
                .and_then(|at| at.parse::<OnlyUtcDateTime>().ok())
                .is_none()
        {
            return Err(Error::Corrupt);
        }
        match (row.state.as_str(), row.phase.as_str(), row.revision) {
            ("ACCEPTED", "ACCEPTED", 0) if row.outputs.is_null() && row.cancellation.is_none() => {
                Ok(())
            }
            ("READY", "INPUT_READY", 2) if row.cancellation.is_none() => {
                self.check_frozen(subject, &row.accepted, &row.outputs)
            }
            ("CANCELLED", "CANCELLATION", 3) if row.cancellation.is_some() => {
                self.check_frozen(subject, &row.accepted, &row.outputs)
            }
            _ => Err(Error::Corrupt),
        }
    }

    pub(super) fn check_frozen(
        &self,
        subject: &AuthenticatedSubject,
        accepted: &Value,
        frozen: &Value,
    ) -> Result<()> {
        let spec = &frozen["specification"];
        let authoring = &frozen["authoring"];
        let key = "authoring_generation_fingerprint";
        let unsigned = onlyalpha_json::compact_without_root_member(authoring, key)
            .map_err(|_| Error::Corrupt)?;
        let work = &frozen["runtime_work_binding"];
        let manifest = &frozen["dataset_manifest"];
        let lineage = &frozen["dataset_lineage"];
        self.frozen_proofs(frozen)?;
        if frozen["schema_version"] != 2
            || frozen["contract"] != "ONLYALPHA_RESEARCH_PREPARED_INPUTS_V2"
            || spec["schema_version"] != 6
            || spec["kind"] != "TIME_SERIES_FACTOR_RESEARCH"
            || authoring["schema_version"] != 2
            || authoring["contract"] != "ONLYALPHA_NATIVE_AUTHORING_GENERATION_V2"
            || authoring[key] != crate::storage::sha256_hex(&unsigned)
            || authoring[key] != frozen[key]
            || authoring[key] != spec[key]
            || authoring["catalog_generation_fingerprint"] != spec["catalog_generation_fingerprint"]
            || authoring["execution_binding"] != spec["execution_binding"]
            || spec["execution_binding"]["runtime_generation_fingerprint"] != self.generation()?
            || spec["execution_binding"]["artifact_sha256"]
                != spec["algorithm_artifact_fingerprint"]
            || spec["revision"] != accepted["factor_confirmation"]
            || spec["revision"] != authoring["factor"]
            || spec["study"] != accepted["study"]
            || spec["runtime_generation_fingerprint"] != self.generation()?
            || work["generation_fingerprint"] != self.generation()?
            || work["work_id"] != research_run_id(&self.command)
            || work["actor"] != subject.id()
            || work["reason"] != "research"
            || !frozen["materialization_id"].is_string()
            || lineage["materialization_id"] != frozen["materialization_id"]
            || lineage["dataset_snapshot_fingerprint"] != spec["dataset_snapshot_fingerprint"]
        {
            return Err(Error::Corrupt);
        }
        crate::research_dataset::verify_snapshot(manifest, &spec["dataset_snapshot_fingerprint"])
            .map_err(|_| Error::Corrupt)
    }

    pub(super) async fn lock(
        &self,
        tx: &AuthorityTransaction<'_, '_>,
        subject: &AuthenticatedSubject,
    ) -> Result<()> {
        tx.lock_commands([&self.command, &self.preparation]).await?;
        tx.sql()
            .query_opt(
                "SELECT revision FROM public.research_preparation WHERE command_id=$1::text::uuid
             AND owner=$2 AND preparation_kind='FACTOR_RESEARCH' FOR UPDATE",
                &[&self.preparation.as_str(), &subject.id()],
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(())
    }

    pub(super) async fn recheck(
        &self,
        tx: &AuthorityTransaction<'_, '_>,
        subject: &AuthenticatedSubject,
        published: &PublishedFactor,
        proofs: Vec<(&Value, &Value)>,
    ) -> Result<()> {
        let original =
            load_confirmed_publication(tx.sql(), subject, &self.confirmation, &self.publication)
                .await?;
        if original != *published {
            return Err(Error::Corrupt);
        }
        let selection = self.selection()?;
        if selection.len() != proofs.len() {
            return Err(Error::Corrupt);
        }
        for (part, (evidence, segments)) in selection.iter().zip(proofs) {
            recheck_sealed_source(
                tx,
                pin(&part["source_revision_fingerprint"])?,
                &part["source_scope"],
                evidence,
                segments,
            )
            .await
            .map_err(DatasetError::from)?;
        }
        Ok(())
    }

    pub(super) async fn check_pending(&self, tx: &AuthorityTransaction<'_, '_>) -> Result<()> {
        attempt::check_pending(
            tx,
            self.generation()?,
            diagnostic::QueueCheck::Enqueue {
                command: &self.command,
            },
        )
        .await?;
        Ok(())
    }
}

impl AdmissionService {
    /// 只查原准备的已提交版本。预约不代表输入已冻结，也不证明原 Run 已受理。
    pub(crate) async fn observe_research_preparation(
        &self,
        subject: &AuthenticatedSubject,
        preparation: &CommandId,
    ) -> Result<Value> {
        let namespace = self.settings.semantic_store();
        let mut reader = AuthoritySession::connect(&self.settings).await?;
        reader.control_snapshot(async |tx| {
            let row = crate::storage::read_research_preparation_by_id(
                tx.sql(), subject, namespace, preparation,
            ).await?;
            if !subject.allows_research_sources(&row.accepted["input"]["sources"]) {
                return Err(Error::Denied);
            }
            let request = ResearchRequest::from_accepted(&row.id, &row.accepted)?;
            diagnostic::request(namespace, subject.id(), KIND, &row.id, &request.command)?;
            request.check_stage(subject, &row)?;
            let published = load_confirmed_publication(
                tx.sql(), subject, &request.confirmation, &request.publication,
            ).await?;
            if row.accepted["factor_confirmation"] != research_factor_record(&published) {
                return Err(Error::Corrupt);
            }
            let mut result = json!({
                "preparation_command_id":row.id, "command_id":request.command.as_str(),
                "state":row.state, "phase":row.phase, "revision":row.revision,
                "accepted_fingerprint":digest(&row.accepted)?, "accepted_at":row.accepted["accepted_at"],
            });
            if let Some(cancellation) = row.cancellation {
                if cancellation["schema_version"] != 1
                    || cancellation["contract"] != "ONLYALPHA_UNADMITTED_RESEARCH_CANCELLATION_V1"
                    || cancellation["semantic_store_id"] != namespace
                    || cancellation["preparation_command_id"] != row.id
                    || cancellation["research_command_id"] != request.command.as_str()
                    || cancellation["runtime_work_id"] != research_run_id(&request.command)
                    || cancellation["runtime_generation_fingerprint"] != request.generation()?
                    || cancellation.as_object().is_none_or(|fields| fields.len() != 8)
                    || cancellation["cancelled_at"].as_str()
                        .and_then(|at| at.parse::<OnlyUtcDateTime>().ok()).is_none()
                {
                    return Err(Error::Corrupt);
                }
                result["cancellation"] = cancellation;
            } else {
                result["outputs"] = row.outputs;
            }
            Ok(result)
        }).await
    }

    pub(in crate::admission) async fn preflight_research(
        &self,
        subject: &AuthenticatedSubject,
        request: &ResearchRequest,
    ) -> Result<Value> {
        let _memory = reserve_inputs()?;
        let mut reader = AuthoritySession::connect(&self.settings).await?;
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
        let (ready, expression) = FactorBuildService::from_env()?
            .ready_with_expression(subject, &published, &request.parameters)
            .await?;
        let window = request.window(expression.minimum_observations().saturating_sub(1))?;
        let verified = request.sources(&mut reader, window).await?;
        let runtime = crate::runtime_generation::discover(&self.settings, None).await?;
        if runtime["runtime_generation_fingerprint"] != request.generation()? {
            return Err(Error::Conflict);
        }
        let parts = verified.len();
        let input_rows = verified.iter().map(|s| s.bars().len()).sum::<usize>();
        let observations = input_rows - window.warmup_rows;
        Ok(
            json!({"factor_revision_fingerprint":ready.revision_fingerprint(),"graph_fingerprint":expression.fingerprint(),
            "warmup_rows":window.warmup_rows,"source_count":parts,"input_rows":input_rows,
            "observation_rows":observations,"development_rows":observations/2,"out_of_sample_rows":observations-observations/2,
            "forecast_bars":window.forecast_bars}),
        )
    }

    pub(crate) async fn prepare_research(
        &self,
        subject: &AuthenticatedSubject,
        request: &ResearchRequest,
    ) -> Result<Value> {
        let namespace = self.settings.semantic_store();
        diagnostic::request(
            namespace,
            subject.id(),
            KIND,
            request.preparation.as_str(),
            &request.command,
        )?;
        let _memory = reserve_inputs()?;
        let root = semantic_root()?;
        let mut reader = AuthoritySession::connect(&self.settings).await?;
        let (published, needs_binding) = reader
            .control_snapshot(async |tx| {
                // 全库检查会命中其他主体的命令，须先核实调用人对这份发布的权限。
                let published = load_confirmed_publication(
                    tx.sql(),
                    subject,
                    &request.confirmation,
                    &request.publication,
                )
                .await?;
                let needs_binding = request
                    .find_original(tx, subject)
                    .await?
                    .is_none_or(|row| row.outputs.is_null());
                Ok::<_, Error>((published, needs_binding))
            })
            .await?;
        let (ready, expression) = FactorBuildService::from_env()?
            .ready_with_expression(subject, &published, &request.parameters)
            .await?;
        let window = request.window(expression.minimum_observations().saturating_sub(1))?;
        let source = request.sources(&mut reader, window).await?;
        let study = study_for(&request.input)?;
        let factor = research_factor_record(&published);
        let run = CommandId::parse(&research_run_id(&request.command))?;
        let generation = request.generation()?;
        let runtime = RuntimeGenerations::open(&root, namespace)?;
        let image = needs_binding
            .then(|| runtime.prepare_binding(KIND, subject, &run, generation))
            .transpose()?;

        // Dataset 物化和 Runtime 工作绑定是跨归属操作。先持久化唯一预约，
        // 中断后只允许相同主体和意图接续，并沿用原受理时刻。
        let (accepted, existing) = self.with_writer(async |session| {
            session.durable(async |tx| {
                request.lock(tx, subject).await?;
                let proofs = || source.iter().map(|s|(s.evidence(),s.segments())).collect::<Vec<_>>();
                request.recheck(tx, subject, &published, proofs()).await?;
                match request.find_original(tx, subject).await? {
                    Some(row) => {
                        if row.accepted["factor_confirmation"] != factor {
                            return Err(Error::Corrupt);
                        }
                        if !row.outputs.is_null() {
                            if request.frozen_proofs(&row.outputs)? != proofs() {
                                return Err(Error::Corrupt);
                            }
                            attempt::check_scope(tx, request.generation()?).await?;
                            return Ok((row.accepted, Some(row.outputs)));
                        }
                        request.check_pending(tx).await?;
                        Ok((row.accepted, None))
                    }
                    None => {
                        request.check_pending(tx).await?;
                        if preparation_identity_taken(tx.sql(), KIND, &request.preparation, &request.command).await? {
                            return Err(Error::Conflict);
                        }
                        let accepted = json!({
                            "schema_version":1, "contract":"ONLYALPHA_ACCEPTED_RESEARCH_PREPARATION_V1",
                            "command_id":request.preparation.as_str(), "owner":subject.id(), "input":request.input,
                            "study":study.to_record(), "factor_confirmation":factor, "accepted_at":stamp(tx.sql()).await?.0,
                        });
                        prepare_original(tx.sql(), subject, &request.preparation, KIND, &accepted).await?;
                        Ok((accepted, None))
                    }
                }
            }).await
        }).await?;
        if let Some(frozen) = existing {
            return Ok(frozen);
        }
        let at = text(&accepted["accepted_at"])?;
        let frozen = {
            let materialized = DatasetStore::open(&root)?
                .materialize(window, &source, at)
                .await?;
            let bind = runtime.bind_work(
                image.as_ref().ok_or(Error::Corrupt)?,
                KIND,
                subject,
                &run,
                generation,
                at.parse().map_err(|_| Error::Corrupt)?,
            )?;
            let hold = runtime.hold_work(KIND, subject, &run, generation)?;
            let authoring = hold.authoring_generation(subject, &published, &ready)?;
            prepared(
                &published,
                &ready,
                &authoring,
                &expression,
                (&materialized, window),
                &bind,
                &study,
            )?
        };
        drop(source);
        request.check_frozen(subject, &accepted, &frozen)?;
        // 多段原件占用同一份冻结绑定预算。查重之前就要确认该作业能够受理。
        encode_binding(&frozen_binding(
            subject,
            self.settings.semantic_store(),
            run.as_str(),
            &frozen,
        )?)?;
        let outputs = canonical(&frozen)?.0;
        let binding = &frozen["runtime_work_binding"];
        let proof = runtime.verify_execution(KIND, &run, subject.id(), generation, binding)?;
        self.with_writer(async |session| {
            session
                .durable(async |tx| {
                    request.lock(tx, subject).await?;
                    let row = request.original(tx, subject).await?;
                    if row.accepted != accepted || (!row.outputs.is_null() && row.outputs != frozen)
                    {
                        return Err(Error::Conflict);
                    }
                    request
                        .recheck(tx, subject, &published, request.frozen_proofs(&frozen)?)
                        .await?;
                    proof.verify_identity(KIND, &run, subject.id(), generation, binding)?;
                    if row.outputs.is_null() {
                        request.check_pending(tx).await?;
                        let hold = proof.hold()?;
                        finish_research_preparation(
                            tx.sql(),
                            subject,
                            &request.preparation,
                            &outputs,
                        )
                        .await?;
                        Ok(Some(hold))
                    } else {
                        attempt::check_scope(tx, generation).await?;
                        Ok(None)
                    }
                })
                .await
                .map(drop)
        })
        .await?;
        Ok(frozen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_exact_accepted_reservation_can_resume_without_outputs() {
        let subject = AuthenticatedSubject::from_authenticated_identity("owner").unwrap();
        let request = super::super::tests::example_request();
        let mut row = OriginalPreparation {
            id: request.preparation.as_str().to_owned(),
            accepted: json!({
                "schema_version":1, "contract":"ONLYALPHA_ACCEPTED_RESEARCH_PREPARATION_V1",
                "command_id":request.preparation.as_str(), "owner":subject.id(), "input":request.input,
                "study":study_for(&request.input).unwrap().to_record(),
                "factor_confirmation":{
                    "confirmation_command_id":request.confirmation.as_str(),
                    "publication_command_id":request.publication.as_str(),
                },
                "accepted_at":"2026-12-25T00:00:00.000000Z",
            }),
            outputs: Value::Null,
            state: "ACCEPTED".into(),
            phase: "ACCEPTED".into(),
            revision: 0,
            cancellation: None,
        };
        assert_eq!(request.check_stage(&subject, &row), Ok(()));
        row.outputs = json!({});
        assert_eq!(request.check_stage(&subject, &row), Err(Error::Corrupt));
        row.outputs = Value::Null;
        row.revision = 1;
        assert_eq!(request.check_stage(&subject, &row), Err(Error::Corrupt));
        row.revision = 0;
        row.accepted["accepted_at"] = Value::Null;
        assert_eq!(request.check_stage(&subject, &row), Err(Error::Corrupt));
        row.accepted["accepted_at"] = json!("2026-12-25T00:00:00.000000Z");
        row.state = "READY".into();
        row.phase = "INPUT_READY".into();
        row.revision = 2;
        assert_eq!(request.check_stage(&subject, &row), Err(Error::Corrupt));
    }

    #[test]
    fn preparation_pressure_preserves_both_inputs_until_their_owners_release_them() {
        let first = reserve_inputs().unwrap();
        let other = reserve_inputs().unwrap();
        assert!(matches!(reserve_inputs(), Err(Error::Unavailable)));
        drop(first);
        let next = reserve_inputs().unwrap();
        assert!(matches!(reserve_inputs(), Err(Error::Unavailable)));
        drop((other, next));
        assert_eq!(INPUTS.usage().reserved, MemoryCharge::default());
    }
}
