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
    dispatch(subject, settings, host_writer, body, observed, false).await
}

pub(crate) async fn query_history(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    host_writer: &ControlWriter,
    body: &Value,
    observed: Option<&str>,
) -> Result<Value> {
    dispatch(subject, settings, host_writer, body, observed, true).await
}

// 整批先核对时间轴。每段沿用自己的意图、恢复路径和封存事务，失败即停止。
fn incremental_parts(body: &Value, history: bool) -> Result<&[Value]> {
    let base = body.get("base");
    if base.is_some() {
        exact_fields(body, &["base", "segments"])
    } else {
        exact_fields(body, &["segments"])
    }
    .map_err(PublicationError::Integration)?;
    let items = body["segments"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or(InvalidRequest)?;
    let mut next = if let Some(source) = base {
        super::recorded_parts(source).map_err(PublicationError::Integration)?;
        let step = items[0]["minutes"].as_u64().ok_or(InvalidRequest)?;
        let semantic =
            OnlyBarSemantic::fixed_duration(step.into(), None).map_err(|_| InvalidRequest)?;
        let end = source["end_ns"].as_i64().ok_or(InvalidRequest)?;
        if source["bar_semantic"] != semantic.to_record()
            || source["instrument_id"] != items[0]["instrument_id"]
            || end % 1_000_000 != 0
        {
            return Err(InvalidRequest.into());
        }
        Some(end / 1_000_000)
    } else {
        None
    };
    for item in items {
        let (_, _, request) = parse_request(item, history)?;
        let step = i64::from(request.minutes) * 60_000;
        let (start, end) = (request.start_ms, request.end_ms);
        if item["instrument_id"] != items[0]["instrument_id"]
            || item["minutes"] != items[0]["minutes"]
            || request
                .instrument
                .parse::<onlyalpha_domain::identifiers::OnlyInstrumentId>()
                .is_err()
            || step == 0
            || start < 0
            || start >= end
            || end.checked_mul(1_000_000).is_none()
            || start % step != 0
            || end % step != 0
            || next.is_some_and(|n| start != n)
            || (!history && !item["files"].is_object())
        {
            return Err(InvalidRequest.into());
        }
        next = Some(end);
    }
    Ok(items)
}

async fn dispatch(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    writer: &ControlWriter,
    body: &Value,
    observed: Option<&str>,
    history: bool,
) -> Result<Value> {
    if observed.is_some() || body.get("segments").is_none() {
        return acquire(subject, settings, writer, body, observed, history, None).await;
    }
    let items = incremental_parts(body, history)?;
    let mut identity = Value::Null;
    let mut receipts = Vec::new();
    let mut parts = Vec::new();
    if let Some(base) = body.get("base") {
        check_base(subject, settings, base).await?;
        identity = json!({"expected_type_id":base["expected_type_id"],"source_id":base["source_id"],
            "environment":base["environment"]});
        for part in super::recorded_parts(base).map_err(PublicationError::Integration)? {
            parts.push(json!({"integration_id":part["integration_id"],
                "integration_revision_fingerprint":part["integration_revision_fingerprint"],
                "market_data_revision_fingerprint":part["market_data_revision_fingerprint"],
                "start_ns":part["start_ns"],"end_ns":part["end_ns"]}));
        }
    }
    for request in items {
        let receipt = acquire(
            subject,
            settings,
            writer,
            request,
            None,
            history,
            Some(&mut identity),
        )
        .await?;
        parts.push(json!({"integration_id":request["integration_id"],
            "integration_revision_fingerprint":request["integration_revision_fingerprint"],
            "market_data_revision_fingerprint":receipt["revision_fingerprint"],
            "start_ns":receipt["scope"]["start_ns"],"end_ns":receipt["scope"]["end_ns"]}));
        receipts.push(receipt);
    }
    let minutes = items[0]["minutes"].as_u64().ok_or(InvalidRequest)?;
    let mut source = identity;
    source["instrument_id"] = items[0]["instrument_id"].clone();
    source["bar_semantic"] = OnlyBarSemantic::fixed_duration(minutes.into(), None)
        .map_err(|_| InvalidRequest)?
        .to_record();
    source["start_ns"] = parts[0]["start_ns"].clone();
    source["end_ns"] = parts.last().ok_or(InvalidRequest)?["end_ns"].clone();
    if parts.len() == 1 {
        source["kind"] = json!("RECORDED_REVISION");
        for k in [
            "integration_id",
            "integration_revision_fingerprint",
            "market_data_revision_fingerprint",
        ] {
            source[k] = parts[0][k].clone();
        }
    } else {
        source["kind"] = json!("RECORDED_RANGE");
        source["parts"] = Value::Array(parts);
    }
    super::recorded_parts(&source).map_err(PublicationError::Integration)?;
    if let Some(base) = body.get("base") {
        check_base(subject, settings, base).await?;
    }
    Ok(json!({"source":source,"receipts":receipts}))
}

// 已有前缀只查证目录和授权。拼接读与回测仍需对每一段做物理复核。
async fn check_base(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    base: &Value,
) -> Result<()> {
    let mut reader = AuthoritySession::connect(settings).await?;
    reader
        .observe(async |tx| super::authorize_backtest_source(tx, subject, base).await)
        .await
        .map_err(PublicationError::Integration)
}

fn parse_request(body: &Value, history: bool) -> Result<(CommandId, &str, FrozenRequest)> {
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
    Ok((id, revision, request))
}

async fn acquire(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    host_writer: &ControlWriter,
    body: &Value,
    observed: Option<&str>,
    history: bool,
    mut batch: Option<&mut Value>,
) -> Result<Value> {
    let (id, revision, request) = parse_request(body, history)?;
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
    if let Some(common) = batch.as_deref_mut() {
        let identity = json!({"expected_type_id":record["type_id"],"source_id":profile["source_id"],
            "environment":profile["environment"]});
        if !common.is_null() && *common != identity {
            return Err(InvalidRequest.into());
        }
        *common = identity;
    }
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
    if history && batch.is_none() {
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
mod incremental_tests {
    use super::*;
    #[test]
    fn preflight_checks_all_segments_before_any_acquisition() {
        let request = |start, end, pin: &str| {
            json!({"integration_id":"31e4d89f-f714-4c68-9fe7-0c453ee347b9",
            "integration_revision_fingerprint":pin.repeat(64),"instrument_id":"ETHUSDT.BINANCE",
            "minutes":1,"start_ms":start,"end_ms":end,"files":{"klines":"example"}})
        };
        let batch = json!({"segments":[request(0,60_000,"a"),request(60_000,180_000,"b")]});
        assert_eq!(incremental_parts(&batch, false).unwrap().len(), 2);
        assert!(incremental_parts(&batch, true).is_err());
        let mut append = json!({"base":{"kind":"RECORDED_REVISION","source_id":"binance.spot.market_data.live","environment":"GLOBAL",
            "expected_type_id":"binance.spot.market_data","instrument_id":"ETHUSDT.BINANCE",
            "integration_id":batch["segments"][0]["integration_id"],"integration_revision_fingerprint":"a".repeat(64),
            "bar_semantic":OnlyBarSemantic::fixed_duration(1.into(),None).unwrap().to_record(),
            "market_data_revision_fingerprint":"e".repeat(64),"start_ns":0,"end_ns":60_000_000_000_i64},
            "segments":[batch["segments"][1]]});
        assert_eq!(incremental_parts(&append, false).unwrap().len(), 1);
        append["segments"][0]["start_ms"] = json!(0);
        assert!(incremental_parts(&append, false).is_err());
        for (key, v) in [
            ("start_ms", json!(0)),
            ("start_ms", json!(120000)),
            ("end_ms", json!(60001)),
            ("minutes", json!(0)),
            ("instrument_id", json!("BTCUSDT.BINANCE")),
            ("integration_revision_fingerprint", json!("bad")),
        ] {
            let mut bad = batch.clone();
            bad["segments"][1][key] = v;
            assert!(incremental_parts(&bad, false).is_err());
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
