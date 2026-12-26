//! USD-M 参考序列归属行情采集。封存保留原件摘要和有序规范行承诺，不把参考价写进成交柱目录。
use crate::{
    admission::{AdmissionError as Error, AuthenticatedSubject, CommandId, exact_fields},
    integration::{self, FrozenInstallation},
    storage::{
        AuthoritySession, AuthorityTransaction, ControlWriter, PostgresSettings, canonical,
        sha256_hex,
    },
};
use onlyalpha_json::{Value, encode_record, json};
use onlyalpha_wasm_host::frozen_source::{
    FrozenArtifact, FrozenReferences, FrozenRequest, REFERENCE_EXECUTION_WORLD,
    REFERENCE_VERIFIER_WORLD,
};
use std::collections::{BTreeMap, BTreeSet};

type Result<T> = std::result::Result<T, Error>;
const ROLES: [&str; 3] = ["MARK", "INDEX", "FUNDING"];
const CONTRACT: &str = integration::USDM_CONTRACT_TYPE;
const INSTRUMENT: &str = integration::USDM_INSTRUMENT;
const DAY: i64 = 86_400_000;
const NS: i64 = 1_000_000;
const MAX_SERIES: usize = 8 * 1024 * 1024;

fn text<'a>(record: &'a Value, key: &str) -> Result<&'a str> {
    record[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid)
}

fn role_source(role: &str) -> String {
    format!("binance.usdm.{}.archive", role.to_ascii_lowercase())
}

fn window(source: &Value) -> Result<FrozenRequest> {
    exact_fields(
        source,
        &[
            "kind",
            "integration_id",
            "integration_revision_fingerprint",
            "expected_type_id",
            "source_id",
            "environment",
            "instrument_id",
            "market_data_revision_fingerprint",
            "bar_semantic",
            "start_ns",
            "end_ns",
        ],
    )?;
    let start = source["start_ns"].as_i64().ok_or(Error::Invalid)?;
    let end = start.checked_add(DAY * NS).ok_or(Error::Invalid)?;
    if start < 0
        || start % (DAY * NS) != 0
        || source["end_ns"] != end
        || source["kind"] != "RECORDED_REVISION"
        || source["expected_type_id"] != CONTRACT
        || source["source_id"] != CONTRACT
        || source["environment"] != "GLOBAL"
        || source["instrument_id"] != INSTRUMENT
        || !super::is_digest(text(source, "market_data_revision_fingerprint")?)
        || !super::is_digest(text(source, "integration_revision_fingerprint")?)
    {
        return Err(Error::Invalid);
    }
    Ok(FrozenRequest {
        instrument: INSTRUMENT.into(),
        minutes: 1,
        start_ms: start / NS,
        end_ms: end / NS,
    })
}

async fn publication(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
    sealing: bool,
    lock: bool,
) -> Result<Value> {
    let id = CommandId::parse(text(source, "integration_id")?)?;
    let revision = text(source, "integration_revision_fingerprint")?;
    super::authorize_backtest_source(tx, subject, source).await?;
    if !sealing {
        for role in ROLES {
            let mut selection = source.clone();
            selection["source_id"] = json!(role_source(role));
            super::require_subject_source_grant(tx, subject, &selection).await?;
        }
    }
    let original = if lock {
        integration::active_publication(tx, &id, revision).await?
    } else {
        integration::observe_active_publication(tx, &id, revision).await?
    };
    if original["publication"]["type_id"] != CONTRACT {
        return Err(Error::Corrupt);
    }
    Ok(original)
}

pub(crate) struct References {
    pub(crate) seals: Value,
    pub(crate) series: BTreeMap<&'static str, Vec<Value>>,
}

fn verify(
    original: &Value,
    source: &Value,
    subject: &AuthenticatedSubject,
    paths: Option<&Value>,
) -> Result<References> {
    let q = window(source)?;
    let record = &original["publication"];
    let namespace = text(record, "semantic_store_id")?;
    let installed = FrozenInstallation::open(namespace, CONTRACT)?;
    if let Some(files) = paths {
        installed.authorize(subject)?;
        exact_fields(files, &ROLES)?;
    }
    installed.verify_original(record)?;
    let bar = &record["installation"]["configuration"];
    let descriptor = &record["installation"]["descriptor"];
    let declaration = &descriptor["references"];
    let configs = &declaration["configurations"];
    exact_fields(configs, &ROLES)?;
    if declaration["world"] != REFERENCE_EXECUTION_WORLD
        || declaration["verifier_world"] != REFERENCE_VERIFIER_WORLD
        || bar["schema_version"] != 3
        || bar["day_start_ms"] != q.start_ms
        || bar["environment"] != "GLOBAL"
        || descriptor["plugin_id"] != "onlyalpha-data-source-binance"
    {
        return Err(Error::Corrupt);
    }
    let (execution, execution_pin) =
        installed.artifact("reference_execution", "reference_execution.wasm")?;
    let (verifier, verifier_pin) =
        installed.artifact("reference_verifier", "reference_verifier.wasm")?;
    let mut seals = json!({});
    let mut series = BTreeMap::new();
    let mut unique = BTreeSet::new();
    for role in ROLES {
        let config = &configs[role];
        if config["schema_version"] != 4
            || config["kind"] != role
            || config["environment"] != "GLOBAL"
            || config["day_start_ms"] != q.start_ms
            || config["objects"]["instrument"] != bar["objects"]["instrument"]
            || config["data_version"] != configs["MARK"]["data_version"]
        {
            return Err(Error::Corrupt);
        }
        let objects = installed.reference_objects(role, paths.map(|v| &v[role]))?;
        let session = FrozenReferences::install(
            FrozenArtifact {
                bytes: &execution,
                sha256: execution_pin,
            },
            FrozenArtifact {
                bytes: &verifier,
                sha256: verifier_pin,
            },
            text(descriptor, "plugin_id")?,
            config,
        )
        .map_err(|_| Error::Corrupt)?;
        if session.profile()["version"] != descriptor["version"]
            || session.profile()["market"] != "USDM"
            || session.profile()["environment"] != "GLOBAL"
        {
            return Err(Error::Conflict);
        }
        let output = session.read(&q, &objects).map_err(|_| Error::Corrupt)?;
        let count = if role == "FUNDING" { 3 } else { 1440 };
        if output.rows.len() != count
            || output.fact_ids.len() != count
            || output
                .fact_ids
                .iter()
                .any(|id| id.is_empty() || !unique.insert(id.clone()))
        {
            return Err(Error::Corrupt);
        }
        let bytes = encode_record(&json!([output.fact_ids, output.rows]), MAX_SERIES)
            .map_err(|_| Error::InputBudgetExceeded)?;
        let evidence = json!({
            "schema_version":1,"role":role,"semantic_store_id":namespace,
            "source_id":role_source(role),"environment":"GLOBAL","instrument_id":INSTRUMENT,
            "integration_id":source["integration_id"],"integration_revision_fingerprint":source["integration_revision_fingerprint"],
            "contract_revision":source["market_data_revision_fingerprint"],
            "start_ns":source["start_ns"],"end_ns":source["end_ns"],
            "world":REFERENCE_EXECUTION_WORLD,"verifier_world":REFERENCE_VERIFIER_WORLD,
            "descriptor_fingerprint":canonical(descriptor)?.1,"configuration":config,
            "provenance":output.provenance,"count":count,"rows_sha256":sha256_hex(&bytes),
        });
        let pin = canonical(&json!(["ONLYALPHA_USDM_REFERENCE_SEAL_V1", evidence]))?.1;
        seals[role] = json!({"revision_fingerprint":pin,"evidence":evidence});
        series.insert(role, output.rows);
    }
    Ok(References { seals, series })
}

async fn verify_seals(
    tx: &AuthorityTransaction<'_, '_>,
    source: &Value,
    seals: &Value,
    create: bool,
) -> Result<()> {
    exact_fields(seals, &ROLES)?;
    let id = text(source, "integration_id")?;
    let revision = text(source, "integration_revision_fingerprint")?;
    for role in ROLES {
        let item = &seals[role];
        let pin = text(item, "revision_fingerprint")?;
        let body = canonical(&item["evidence"])?.0;
        let args: &[&(dyn tokio_postgres::types::ToSql + Sync)] =
            &[&tx.semantic_store(), &id, &revision, &role, &pin, &body];
        if create {
            tx.sql().execute("INSERT INTO public.market_reference_seal
                (semantic_store_id,integration_id,integration_revision,role,revision_fingerprint,evidence)
                VALUES ($1::text::uuid,$2::text::uuid,$3,$4,$5,$6::text::jsonb)
                ON CONFLICT (semantic_store_id,integration_id,integration_revision,role) DO NOTHING",args)
                .await.map_err(|_|Error::Unavailable)?;
        }
        let row=tx.sql().query_opt("SELECT revision_fingerprint=$5 AND evidence=$6::text::jsonb
            FROM public.market_reference_seal WHERE semantic_store_id=$1::text::uuid AND integration_id=$2::text::uuid
              AND integration_revision=$3 AND role=$4",args).await.map_err(|_|Error::Unavailable)?.ok_or(Error::MissingEvidence)?;
        if !row.get::<_, bool>(0) {
            return Err(Error::Corrupt);
        }
    }
    Ok(())
}

/// Use the same barrier in the transaction that consumes a preparation.
pub(crate) async fn recheck(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
    seals: &Value,
    consuming: bool,
) -> Result<()> {
    window(source)?;
    let original = publication(tx, subject, source, false, consuming).await?;
    integration::verify_installed(tx.semantic_store(), &original)?;
    check_commitments(source, seals, None)?;
    let installed = FrozenInstallation::open(tx.semantic_store(), CONTRACT)?;
    installed.artifact("reference_execution", "reference_execution.wasm")?;
    installed.artifact("reference_verifier", "reference_verifier.wasm")?;
    verify_seals(tx, source, seals, false).await
}

pub(crate) async fn load(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    writer: &ControlWriter,
    source: &Value,
    paths: Option<&Value>,
) -> Result<References> {
    window(source)?;
    let mut reader = AuthoritySession::connect(settings).await?;
    let original = reader
        .control_snapshot(async |tx| publication(tx, subject, source, paths.is_some(), false).await)
        .await?;
    // File IO and component execution stay outside the writer transaction.
    let references = verify(&original, source, subject, paths)?;
    let seals = &references.seals;
    if paths.is_some() {
        writer
            .run(settings, async |session| {
                session
                    .durable(async |tx| {
                        if publication(tx, subject, source, true, true).await? != original {
                            return Err(Error::Conflict);
                        }
                        let installed = FrozenInstallation::open(tx.semantic_store(), CONTRACT)?;
                        installed.authorize(subject)?;
                        installed.verify_original(&original["publication"])?;
                        verify_seals(tx, source, seals, true).await
                    })
                    .await
            })
            .await?;
    } else {
        reader
            .observe(async |tx| recheck(tx, subject, source, seals, false).await)
            .await?;
    }
    Ok(references)
}

pub(crate) async fn acquire(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    writer: &ControlWriter,
    source: &Value,
    paths: Option<&Value>,
) -> Result<Value> {
    let sealed = load(subject, settings, writer, source, paths).await?;
    Ok(json!({"source":source,"seals":sealed.seals}))
}

/// This is the access barrier for Run operations. Standalone trade BAR reads
/// continue to require just the BAR permission. No guest code runs on lookup.
pub(crate) async fn check_run_source_access(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
) -> Result<()> {
    super::check_backtest_source_access(tx, subject, source).await?;
    if source["expected_type_id"] != CONTRACT {
        return Ok(());
    }
    window(source)?;
    let id = text(source, "integration_id")?;
    let revision = text(source, "integration_revision_fingerprint")?;
    for role in ROLES {
        let mut selection = source.clone();
        selection["source_id"] = json!(role_source(role));
        super::require_subject_source_grant(tx, subject, &selection).await?;
        let row=tx.sql().query_opt("SELECT revision_fingerprint,evidence::text FROM public.market_reference_seal
                WHERE semantic_store_id=$1::text::uuid AND integration_id=$2::text::uuid AND integration_revision=$3 AND role=$4",
                &[&tx.semantic_store(),&id,&revision,&role]).await.map_err(|_|Error::Unavailable)?.ok_or(Error::MissingEvidence)?;
        let raw: &str = row.get(1);
        let evidence =
            onlyalpha_json::parse_record(raw.as_bytes(), 65536).map_err(|_| Error::Corrupt)?;
        if evidence["contract_revision"] != source["market_data_revision_fingerprint"]
            || evidence["start_ns"] != source["start_ns"]
            || evidence["end_ns"] != source["end_ns"]
            || evidence["role"] != role
            || evidence["world"] != REFERENCE_EXECUTION_WORLD
            || evidence["verifier_world"] != REFERENCE_VERIFIER_WORLD
            || canonical(&json!(["ONLYALPHA_USDM_REFERENCE_SEAL_V1", evidence]))?.1
                != row.get::<_, &str>(0)
        {
            return Err(Error::Corrupt);
        }
    }
    Ok(())
}

/// Verify the immutable commitment independently of the installation. Cold
/// readers have no access to the provider, the strategy or the writable store.
pub(crate) fn check_commitments(
    source: &Value,
    seals: &Value,
    series: Option<&Value>,
) -> Result<()> {
    window(source)?;
    exact_fields(seals, &ROLES)?;
    if let Some(all) = series {
        exact_fields(all, &ROLES)?;
    }
    let mut version = None;
    for role in ROLES {
        let item = &seals[role];
        exact_fields(item, &["revision_fingerprint", "evidence"])?;
        let e = &item["evidence"];
        let expected = if role == "FUNDING" { 3 } else { 1440 };
        let data_version = text(&e["configuration"], "data_version")?;
        if e["role"] != role
            || e["configuration"]["kind"] != role
            || e["source_id"] != role_source(role)
            || e["count"] != expected
            || e["world"] != REFERENCE_EXECUTION_WORLD
            || e["verifier_world"] != REFERENCE_VERIFIER_WORLD
            || e["contract_revision"] != source["market_data_revision_fingerprint"]
            || e["integration_revision_fingerprint"] != source["integration_revision_fingerprint"]
            || [
                "instrument_id",
                "environment",
                "integration_id",
                "start_ns",
                "end_ns",
            ]
            .iter()
            .any(|key| e[*key] != source[*key])
            || version
                .replace(data_version)
                .is_some_and(|v| v != data_version)
            || item["revision_fingerprint"]
                != canonical(&json!(["ONLYALPHA_USDM_REFERENCE_SEAL_V1", e]))?.1
        {
            return Err(Error::Corrupt);
        }
        if let Some(all) = series {
            let rows = all[role]
                .as_array()
                .filter(|rows| rows.len() == expected)
                .ok_or(Error::Corrupt)?;
            let ids = rows
                .iter()
                .map(|row| {
                    text(
                        row["facts"]
                            .as_array()
                            .and_then(|facts| facts.last())
                            .ok_or(Error::Corrupt)?,
                        "fact_id",
                    )
                })
                .collect::<Result<Vec<_>>>()?;
            if e["rows_sha256"]
                != sha256_hex(&onlyalpha_json::compact_array(&[&json!(ids), &all[role]]))
            {
                return Err(Error::Corrupt);
            }
        }
    }
    Ok(())
}
