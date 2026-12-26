//! Explicit historical Bar acquisition through an installed data-source component.
use super::{
    SourceProofError::{BudgetExceeded, InvalidRequest, Mismatch, MissingEvidence, Unavailable},
    catalog::Scope,
    fingerprint, is_digest, physical,
    publication::{self, PublicationError, PublishedRevision},
    wal::{ArchiveInput, SealedArchive},
};
use crate::{
    admission::{AdmissionError, AuthenticatedSubject, CommandId, exact_fields},
    integration::{self, FrozenInstallation},
    runtime_generation::RuntimeGenerations,
    storage::{
        AuthoritySession, ClickHouseSettings, ControlWriter, PostgresSettings,
        protected_files::ProtectedDirectory,
    },
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    market::{OnlyBarSemantic, OnlyBarType, OnlyBarTypeInput},
};
use onlyalpha_json::{Value, json};
use onlyalpha_market_data_construction::{
    OnlyConstructionCapability, OnlyConstructionIdentity, OnlyConstructionResolutionContext,
    OnlyConstructionResolutionPlan,
};
use onlyalpha_wasm_host::frozen_source::{
    EXECUTION_WORLD, FrozenObject, FrozenOutput, FrozenRequest,
};
use std::{
    env,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, PublicationError>;
pub(super) struct SourceOrigin {
    pub(super) integration: crate::admission::CommandId,
    pub(super) revision: String,
    pub(super) capability: String,
    pub(super) manifest: Value,
}

impl SourceOrigin {
    pub(super) fn binding(&self, namespace: &str) -> Result<String> {
        Ok(fingerprint(&json!([
            self.capability,
            namespace,
            self.integration.as_str(),
            self.revision,
            self.manifest
        ]))?)
    }

    pub(super) async fn bind(
        &self,
        tx: &crate::storage::AuthorityTransaction<'_, '_>,
        id: &str,
    ) -> Result<()> {
        let manifest = self.manifest.to_string();
        tx.sql().execute("INSERT INTO public.market_acquisition_source_origin
            (acquisition_id,integration_id,integration_revision,capability,object_manifest)
            VALUES ($1,$2::text::uuid,$3,$4,$5::text::jsonb) ON CONFLICT (acquisition_id) DO NOTHING",
            &[&id,&self.integration.as_str(),&self.revision,&self.capability,&manifest])
            .await.map_err(|_|Unavailable)?;
        self.check(tx, id).await
    }

    pub(super) async fn check(
        &self,
        tx: &crate::storage::AuthorityTransaction<'_, '_>,
        id: &str,
    ) -> Result<()> {
        let row=tx.sql().query_opt("SELECT integration_id::text,integration_revision,capability,object_manifest=$2::text::jsonb
            FROM public.market_acquisition_source_origin WHERE acquisition_id=$1", &[&id,&self.manifest.to_string()])
            .await.map_err(|_|Unavailable)?.ok_or(MissingEvidence)?;
        if row.get::<_, &str>(0) != self.integration.as_str()
            || row.get::<_, &str>(1) != self.revision
            || row.get::<_, &str>(2) != self.capability
            || !row.get::<_, bool>(3)
        {
            return Err(Mismatch.into());
        }
        Ok(())
    }
}

fn receipt(revision: &PublishedRevision, acquisition: &str, scope: &Value) -> Value {
    json!({"acquisition_id":acquisition,"revision_id":revision.id,"revision_fingerprint":revision.fingerprint,"seal_id":revision.seal_id,"scope":scope})
}

fn pending(error: PublicationError, original: &str) -> PublicationError {
    match error {
        PublicationError::Source(Unavailable) | PublicationError::Storage(_) => {
            PublicationError::OutcomeUnknown {
                original: original.into(),
            }
        }
        other => other,
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    super::text(value.get(key).ok_or(InvalidRequest)?).map_err(|_| InvalidRequest.into())
}

fn requested_scope(request: &FrozenRequest, declaration: &Value, binding: &str) -> Result<Value> {
    let semantic = OnlyBarSemantic::fixed_duration(request.minutes.into(), None)
        .map_err(|_| InvalidRequest)?;
    let instrument = request.instrument.parse().map_err(|_| InvalidRequest)?;
    let bar_type = OnlyBarType::new(OnlyBarTypeInput {
        instrument_id: instrument,
        semantic: semantic.clone(),
    })
    .map_err(|_| InvalidRequest)?;
    let calendar = field(declaration, "calendar_fingerprint")?;
    let source_id = field(declaration, "source_id")?;
    let context = OnlyConstructionResolutionContext::new(
        source_id,
        bar_type.instrument_id().clone(),
        binding,
        calendar,
    )
    .map_err(|_| Mismatch)?;
    let capability =
        OnlyConstructionCapability::new(semantic.clone(), true, false, calendar, Some(0.into()))
            .map_err(|_| Mismatch)?;
    let plan =
        OnlyConstructionResolutionPlan::resolve_historical_native(semantic, &[capability], context)
            .map_err(|_| Mismatch)?;
    let version = field(declaration, "data_version")?;
    let construction = OnlyConstructionIdentity::new(
        plan,
        version,
        Some(field(declaration, "source_definition")?.to_owned()),
        None,
        None,
    )
    .map_err(|_| Mismatch)?;
    let scope = json!({"source_id":source_id,"market":field(declaration,"market")?,"instrument_id":request.instrument,
        "data_kind":"BAR","start_ns":request.start_ms.checked_mul(1_000_000).ok_or(InvalidRequest)?,
        "end_ns":request.end_ms.checked_mul(1_000_000).ok_or(InvalidRequest)?,"data_version":version,
        "bar_type":fingerprint(&bar_type.to_record())?,"first_sequence":null,"last_sequence":null,"bar_construction":construction.to_record()});
    Scope::parse(&scope)?;
    Ok(scope)
}

/// USD-M 成交柱以插件声明的原来源身份和完整 UTC 日封存。读取窗口可在封存后缩小。
pub(super) fn contract_scope(installation: &Value, binding: &str) -> Result<Value> {
    const DAY_MS: i64 = 86_400_000;
    let start_ms = installation["configuration"]["day_start_ms"]
        .as_i64()
        .filter(|start| *start >= 0 && *start % DAY_MS == 0)
        .ok_or(Mismatch)?;
    requested_scope(
        &FrozenRequest {
            instrument: integration::USDM_INSTRUMENT.to_owned(),
            minutes: 1,
            start_ms,
            end_ms: start_ms.checked_add(DAY_MS).ok_or(Mismatch)?,
        },
        &installation["profile"]["frozen_scope"],
        binding,
    )
}

pub(crate) async fn import(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    host_writer: &ControlWriter,
    body: &Value,
    observed: Option<&str>,
) -> Result<Value> {
    acquire(subject, settings, host_writer, body, observed, false).await
}

pub(crate) async fn query_history(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    host_writer: &ControlWriter,
    body: &Value,
    observed: Option<&str>,
) -> Result<Value> {
    acquire(subject, settings, host_writer, body, observed, true).await
}

async fn acquire(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    host_writer: &ControlWriter,
    body: &Value,
    observed: Option<&str>,
    history: bool,
) -> Result<Value> {
    let mut fields = vec![
        "integration_id",
        "integration_revision_fingerprint",
        "instrument_id",
        "minutes",
        "start_ms",
        "end_ms",
    ];
    if !history {
        fields.push("files");
    }
    exact_fields(body, &fields).map_err(PublicationError::Integration)?;
    let id =
        CommandId::parse(field(body, "integration_id")?).map_err(PublicationError::Integration)?;
    let revision = field(body, "integration_revision_fingerprint")?;
    if !is_digest(revision) {
        return Err(InvalidRequest.into());
    }
    let request = FrozenRequest {
        instrument: field(body, "instrument_id")?.to_owned(),
        minutes: body["minutes"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or(InvalidRequest)?,
        start_ms: body["start_ms"].as_i64().ok_or(InvalidRequest)?,
        end_ms: body["end_ms"].as_i64().ok_or(InvalidRequest)?,
    };
    let namespace = settings.semantic_store();
    let mut reader = AuthoritySession::connect(settings).await?;
    let published = reader
        .control_snapshot(async |tx| {
            integration::verify_revision(tx.sql(), namespace, &id, revision).await
        })
        .await
        .map_err(PublicationError::Integration)?;
    let record = &published["publication"];
    let installed = FrozenInstallation::open(namespace, field(record, "type_id")?)
        .map_err(PublicationError::Integration)?;
    if history {
        installed.authorize_history(subject, &request)
    } else {
        installed.authorize(subject)
    }
    .map_err(PublicationError::Integration)?;
    installed
        .verify_original(record)
        .map_err(PublicationError::Integration)?;
    let config = &record["installation"]["configuration"];
    let profile = if history {
        &record["installation"]["history_profile"]
    } else {
        &record["installation"]["profile"]
    };
    let declaration = &profile["frozen_scope"];
    if !profile["historical_trade_minutes"]
        .as_array()
        .ok_or(MissingEvidence)?
        .contains(&json!(request.minutes))
    {
        return Err(InvalidRequest.into());
    }
    let source = SourceOrigin {
        integration: id,
        revision: revision.to_owned(),
        capability: if history {
            integration::HISTORY_WORLD
        } else {
            EXECUTION_WORLD
        }
        .to_owned(),
        manifest: if history {
            record["installation"]["descriptor"]["history"]["capture"].clone()
        } else {
            config["objects"].clone()
        },
    };
    let binding = source.binding(namespace)?;
    let scope = requested_scope(&request, declaration, &binding)?;
    if record["type_id"] == integration::USDM_CONTRACT_TYPE
        && (history || scope != contract_scope(&record["installation"], &binding)?)
    {
        return Err(InvalidRequest.into());
    }
    let capture_id = fingerprint(&json!([binding, scope]))?;
    let read_source = async |retained: bool| -> Result<(FrozenOutput, FrozenObject)> {
        if history {
            return installed
                .history(record, &request, &capture_id, retained)
                .await
                .map_err(PublicationError::Integration);
        }
        let session = installed
            .session(config)
            .map_err(PublicationError::Integration)?;
        if session.profile() != profile {
            return Err(Mismatch.into());
        }
        let mut objects = if retained {
            installed.original_objects(config)
        } else {
            installed.objects(config, &body["files"])
        }
        .map_err(PublicationError::Integration)?;
        let output = session.read(&request, &objects).map_err(|_| Mismatch)?;
        if output.provenance["objects"] != config["objects"]
            || declaration
                .as_object()
                .ok_or(MissingEvidence)?
                .iter()
                .any(|(k, v)| output.provenance.get(k) != Some(v))
        {
            return Err(Mismatch.into());
        }
        let primary = field(declaration, "primary_object_role")?;
        let index = objects
            .iter()
            .position(|obj| obj.role == primary)
            .ok_or(Mismatch)?;
        Ok((output, objects.swap_remove(index)))
    };
    let root = env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT")
        .map(PathBuf::from)
        .ok_or(Unavailable)?;
    RuntimeGenerations::open(&root, namespace).map_err(|_| MissingEvidence)?;
    let open_wal = || {
        ProtectedDirectory::open_root(Path::new(&root))
            .and_then(|dir| dir.open_dir("market-data"))
            .and_then(|market| market.open_dir("wal"))
            .map_err(|_| MissingEvidence)
    };
    let clickhouse = ClickHouseSettings::from_env().map_err(|_| Unavailable)?;
    if let Some(acquisition) = observed {
        let revision = reader
            .control_snapshot(async |tx| {
                source.check(tx, acquisition).await?;
                publication::original_archive_revision(tx, &scope, &binding, acquisition).await
            })
            .await?;
        let (output, raw) = read_source(true).await?;
        let provenance = &output.provenance;
        let wal_root = open_wal()?;
        let verified =
            super::verify_sealed_source(&mut reader, &clickhouse, &revision, &scope).await?;
        let wal = SealedArchive::read_sealed(
            &wal_root,
            &scope,
            &binding,
            acquisition,
            &raw.sha256,
            provenance,
        )?;
        physical::verify_wal_proof(&wal, &verified)?;
        let segments = super::array(verified.segments())?;
        if segments.len() != 1
            || segments[0]["segment_id"] != wal.record()["segment_id"]
            || segments[0]["content_hash"] != wal.record()["content_hash"]
            || verified.bars() != output.bars
            || verified.fact_ids != output.fact_ids
        {
            return Err(Mismatch.into());
        }
        return Ok(
            json!({"acquisition_id":acquisition,"source_revision":revision,"integration":published,
            "seal":verified.seal(),"collection_eligible_segment":wal.record()["segment_id"],"fact_ids":verified.fact_ids,
            "bars":verified.bars().iter().map(OnlyDomainModel::to_record).collect::<Vec<_>>()}),
        );
    }
    let mut result = host_writer
        .run(settings, async |writer| {
            if history {
                writer
                    .durable(async |authority| {
                        let active = integration::active_publication(
                            authority,
                            &source.integration,
                            &source.revision,
                        )
                        .await?;
                        if active != published {
                            return Err(AdmissionError::Corrupt);
                        }
                        let deployment = FrozenInstallation::open(
                            namespace,
                            field(record, "type_id").map_err(AdmissionError::from)?,
                        )?;
                        deployment.authorize_history(subject, &request)?;
                        deployment.verify_original(record)
                    })
                    .await
                    .map_err(PublicationError::Integration)?;
            }
            let at = publication::authoritative_time(writer).await?;
            let intent =
                publication::admit_acquisition(writer, &scope, &binding, &source, at).await?;
            let mut execution = publication::acquire_execution(writer, &intent).await?;
            let result: Result<PublishedRevision> = async {
                let complete = if let Some(original) = execution.recover_revision().await? {
                    let revision = reader
                        .control_snapshot(async |authority| {
                            publication::original_archive_revision(
                                authority,
                                &scope,
                                &binding,
                                intent.id(),
                            )
                            .await
                        })
                        .await?;
                    if revision != original.fingerprint {
                        return Err(Mismatch.into());
                    }
                    super::verify_sealed_source(&mut reader, &clickhouse, &revision, &scope)
                        .await?;
                    original
                } else {
                    let repair_at = execution.latest_open_attempt_time().await?;
                    let at = execution.observed_at().await?;
                    let attempt = publication::start_attempt(&mut execution, at, &source).await?;
                    let (output, raw) = match read_source(false).await {
                        Ok(capture) => capture,
                        Err(
                            error @ (PublicationError::Source(Mismatch)
                            | PublicationError::Integration(
                                AdmissionError::Invalid | AdmissionError::Conflict,
                            )),
                        ) => {
                            let at = execution.observed_at().await?;
                            publication::record_archive_rejection(&mut execution, &attempt, at)
                                .await
                                .map_err(|_| PublicationError::OutcomeUnknown {
                                    original: attempt.id().into(),
                                })?;
                            return Err(error);
                        }
                        Err(error) => return Err(error),
                    };
                    let provenance = &output.provenance;
                    let wal_root = open_wal()?;
                    let recovered = SealedArchive::recover(
                        &wal_root,
                        &scope,
                        &binding,
                        intent.id(),
                        &raw.sha256,
                        provenance,
                        repair_at,
                    )?;
                    let wal = match recovered {
                        Some(wal) => wal,
                        None => SealedArchive::seal(
                            &wal_root,
                            ArchiveInput {
                                scope: &scope,
                                binding: &binding,
                                captured_at: attempt.started_at()?,
                                acquisition_id: intent.id(),
                                original: &raw.bytes,
                                bars: &output.bars,
                                fact_ids: &output.fact_ids,
                                provenance,
                            },
                        )?,
                    };
                    let rows = super::array(&wal.bundle()["canonical_facts"])?;
                    if rows.len() != output.bars.len()
                        || rows
                            .iter()
                            .zip(output.bars.iter().zip(&output.fact_ids))
                            .any(|(r, (bar, id))| {
                                r["canonical_fact_id"] != id.as_str()
                                    || r["canonical_payload"]["payload"]["value"] != bar.to_record()
                            })
                    {
                        return Err(Mismatch.into());
                    }
                    execution.verify_held().await?;
                    let segment = physical::publish(&clickhouse, &wal, || {
                        wal.authorize_submission(&wal_root)
                    })
                    .await
                    .map_err(|error| pending(error, attempt.id()))?;
                    let at = execution.observed_at().await?;
                    publication::publish_catalog(&mut execution, &attempt, &segment, at).await?
                };
                Ok(complete)
            }
            .await;
            execution
                .close()
                .await
                .map_err(|error| pending(error, intent.id()))?;
            Ok::<_, PublicationError>(receipt(&result?, intent.id(), &scope))
        })
        .await?;
    if history {
        let revision = field(&result, "revision_fingerprint")?;
        let verified =
            super::verify_sealed_source(&mut reader, &clickhouse, revision, &scope).await?;
        result["bars"] = json!(
            verified
                .bars()
                .iter()
                .map(OnlyDomainModel::to_record)
                .collect::<Vec<_>>()
        );
        result["fact_ids"] = json!(verified.fact_ids);
    }
    Ok(result)
}

impl From<PublicationError> for AdmissionError {
    fn from(error: PublicationError) -> Self {
        match error {
            PublicationError::Integration(error) => error,
            // 采集按已发布来源的能力拒绝冲突。研究输入预算只属于 Dataset 绑定。
            PublicationError::Source(Unavailable) => Self::Unavailable,
            PublicationError::Source(MissingEvidence) => Self::MissingEvidence,
            PublicationError::Source(InvalidRequest | Mismatch | BudgetExceeded) => Self::Conflict,
            PublicationError::Storage(error) => error.into(),
            PublicationError::AcquisitionInProgress => Self::Conflict,
            PublicationError::OutcomeUnknown { .. } => Self::OutcomeUnknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquisition_keeps_source_conflicts_separate_from_research_input_errors() {
        for error in [InvalidRequest, Mismatch, BudgetExceeded] {
            let failure = AdmissionError::from(PublicationError::Source(error));
            assert_eq!(
                crate::admission::admission_error(failure)["code"],
                "CONFLICT"
            );
        }
    }
}
