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
    let original = if !sealing {
        integration::recorded_contract(tx, &id, revision, lock).await?
    } else if lock {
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

impl References {
    fn bytes(&self) -> Result<usize> {
        self.series.values().flatten().try_fold(
            onlyalpha_json::compact_len(&self.seals),
            |n, row| {
                n.checked_add(onlyalpha_json::compact_len(row))
                    .ok_or(Error::InputBudgetExceeded)
            },
        )
    }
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
        installed.verify_original(record)?;
    } else {
        installed.verify_reference_replay(record, false)?;
    }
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
        let objects = installed.reference_objects(role, record, paths.map(|v| &v[role]))?;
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
    for (part, proof) in daily_seals(source, seals)? {
        recheck_day(tx, subject, &part, proof, consuming).await?;
    }
    Ok(())
}

async fn recheck_day(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
    seals: &Value,
    consuming: bool,
) -> Result<()> {
    window(source)?;
    let original = publication(tx, subject, source, false, consuming).await?;
    check_commitments(source, seals, None)?;
    let descriptor = &original["publication"]["installation"]["descriptor"];
    for role in ROLES {
        let proof = &seals[role]["evidence"];
        if proof["configuration"] != descriptor["references"]["configurations"][role]
            || proof["descriptor_fingerprint"] != canonical(descriptor)?.1
            || proof["semantic_store_id"] != tx.semantic_store()
        {
            return Err(Error::Corrupt);
        }
    }
    verify_seals(tx, source, seals, false).await
}

pub(crate) async fn load_range(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    writer: &ControlWriter,
    source: &Value,
    memory: &mut crate::memory::MemoryReservation,
) -> Result<References> {
    if source["kind"] != "RECORDED_RANGE" {
        let day = load(subject, settings, writer, source, None).await?;
        memory.retain_history(day.bytes()?)?;
        return Ok(day);
    }
    let mut series: BTreeMap<&'static str, Vec<Value>> = BTreeMap::new();
    let mut seals = Vec::new();
    for part in super::recorded_parts(source)? {
        let day = load(subject, settings, writer, &part, None).await?;
        memory.retain_history(day.bytes()?)?;
        seals.push(day.seals);
        for (role, rows) in day.series {
            series.entry(role).or_default().extend(rows);
        }
    }
    // 旧日授权可能在下一日加载期间变化。返回前在同一快照复核完整区间。
    let seals = Value::Array(seals);
    let mut reader = AuthoritySession::connect(settings).await?;
    reader
        .observe(async |tx| recheck(tx, subject, source, &seals, false).await)
        .await?;
    Ok(References { series, seals })
}

async fn load(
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
    let sealed = if paths.is_none() {
        load_range(
            subject,
            settings,
            writer,
            source,
            &mut crate::worker::history_memory()?,
        )
        .await?
    } else {
        load(subject, settings, writer, source, paths).await?
    };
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
    for part in super::recorded_parts(source)? {
        check_day_access(tx, subject, &part).await?;
    }
    Ok(())
}

async fn check_day_access(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
) -> Result<()> {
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
    if source["kind"] != "RECORDED_RANGE" {
        return check_day(source, seals, series, None);
    }
    let days = daily_seals(source, seals)?;
    if let Some(all) = series {
        exact_fields(all, &ROLES)?;
        for role in ROLES {
            let count = if role == "FUNDING" { 3 } else { 1440 };
            if all[role].as_array().map(Vec::len)
                != Some(days.len().checked_mul(count).ok_or(Error::Corrupt)?)
            {
                return Err(Error::Corrupt);
            }
        }
    }
    for (i, (day, proof)) in days.into_iter().enumerate() {
        check_day(&day, proof, series, Some(i))?;
    }
    Ok(())
}

fn daily_seals<'a>(source: &Value, seals: &'a Value) -> Result<Vec<(Value, &'a Value)>> {
    let parts = super::recorded_parts(source)?;
    if parts.len() == 1 {
        return Ok(vec![(source.clone(), seals)]);
    }
    let items = seals
        .as_array()
        .filter(|a| a.len() == parts.len())
        .ok_or(Error::Corrupt)?;
    // Runtime 的一条参考曲线只允许一个数据版本。不能把不同版本的原件重标为首日版本。
    let version = text(
        &items[0]["MARK"]["evidence"]["configuration"],
        "data_version",
    )?;
    if items
        .iter()
        .any(|item| item["MARK"]["evidence"]["configuration"]["data_version"] != version)
    {
        return Err(Error::Conflict);
    }
    Ok(parts.into_iter().zip(items).collect())
}

// 与签发时 [fact_ids, rows] 的紧凑正文完全一致。只保留借用的 ID 和一条行编码。
fn reference_digest(rows: &[Value]) -> Result<String> {
    use sha2::{Digest, Sha256};
    let ids = rows
        .iter()
        .map(|row| {
            let fact = row["facts"]
                .as_array()
                .and_then(|facts| facts.last())
                .ok_or(Error::Corrupt)?;
            text(fact, "fact_id")?;
            Ok(&fact["fact_id"])
        })
        .collect::<Result<Vec<_>>>()?;
    let mut digest = Sha256::new();
    digest.update(b"[");
    digest.update(onlyalpha_json::compact_array(&ids));
    digest.update(b",[");
    for (i, row) in rows.iter().enumerate() {
        if i != 0 {
            digest.update(b",");
        }
        digest.update(onlyalpha_json::compact_bytes(row));
    }
    digest.update(b"]]");
    Ok(onlyalpha_domain::execution_history::digest_hex(
        &digest.finalize(),
    ))
}

fn check_day(
    source: &Value,
    seals: &Value,
    series: Option<&Value>,
    day: Option<usize>,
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
            let rows = all[role].as_array().ok_or(Error::Corrupt)?;
            let slice = if let Some(index) = day {
                // check_commitments 已验证完整长度，按封存日期借用本日，绝不复制整段 JSON。
                &rows[index * expected..(index + 1) * expected]
            } else {
                rows.as_slice()
            };
            if slice.len() != expected || e["rows_sha256"] != reference_digest(slice)? {
                return Err(Error::Corrupt);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) use tests::simulated_daily_references;

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBarSemantic};

    // 受控 UTC 时钟，每日独立修订。只模拟行身份与封存，不代表实际行情。
    pub(crate) fn simulated_daily_references(days: i64) -> (Value, Value, Value) {
        let parts: Vec<_> = (0..days)
            .map(|day| {
                json!({"integration_id":"f68216f3-2ef6-4dfd-b6ec-a2c29c82dc68",
                "integration_revision_fingerprint":format!("{:064x}",2*day+1),
                "market_data_revision_fingerprint":format!("{:064x}",2*day+2),
                "start_ns":day*DAY*NS,"end_ns":(day+1)*DAY*NS})
            })
            .collect();
        let source = json!({"kind":"RECORDED_RANGE","source_id":CONTRACT,"expected_type_id":CONTRACT,
            "environment":"GLOBAL","instrument_id":INSTRUMENT,"start_ns":0,"end_ns":days*DAY*NS,
            "bar_semantic":OnlyBarSemantic::fixed_duration(1.into(),None).unwrap().to_record(),
            "parts":parts});
        let mut proofs = vec![];
        let mut all = json!({"MARK":[],"INDEX":[],"FUNDING":[]});
        for (day, part) in super::super::recorded_parts(&source)
            .unwrap()
            .iter()
            .enumerate()
        {
            let mut proof = json!({});
            for role in ROLES {
                let count = if role == "FUNDING" { 3 } else { 1440 };
                let ids: Vec<_> = (0..count).map(|i| format!("{day}-{role}-{i}")).collect();
                let rows: Vec<_> = ids
                    .iter()
                    .map(|id| json!({"facts":[{"fact_id":id}]}))
                    .collect();
                let bytes = encode_record(&json!([ids, rows]), MAX_SERIES).unwrap();
                let evidence = json!({"role":role,"source_id":role_source(role),"count":count,
                    "configuration":{"kind":role,"data_version":"simulated-v1"},
                    "instrument_id":INSTRUMENT,"environment":"GLOBAL","integration_id":part["integration_id"],
                    "integration_revision_fingerprint":part["integration_revision_fingerprint"],
                    "contract_revision":part["market_data_revision_fingerprint"],
                    "start_ns":part["start_ns"],"end_ns":part["end_ns"],"world":REFERENCE_EXECUTION_WORLD,
                    "verifier_world":REFERENCE_VERIFIER_WORLD,"rows_sha256":sha256_hex(&bytes)});
                let fingerprint = canonical(&json!(["ONLYALPHA_USDM_REFERENCE_SEAL_V1", evidence]))
                    .unwrap()
                    .1;
                proof[role] = json!({"revision_fingerprint":fingerprint,"evidence":evidence});
                all[role].as_array_mut().unwrap().extend(rows);
            }
            proofs.push(proof);
        }
        (source, Value::Array(proofs), all)
    }

    #[test]
    fn borrowed_day_matches_the_original_seal_encoding_and_rejects_an_incomplete_fact() {
        let ids = json!(["报价\\\"\\n", "B"]);
        let mut rows = json!([{"facts":[{"fact_id":"m"},{"fact_id":ids[0]}],"raw":"a,b"},
            {"facts":[{"fact_id":"B"}],"value":"-0.00000001"}]);
        let original = sha256_hex(&onlyalpha_json::compact_array(&[&ids, &rows]));
        assert_eq!(
            reference_digest(rows.as_array().unwrap()).unwrap(),
            original
        );
        rows[1]["value"] = json!("0.00000001");
        assert_ne!(
            reference_digest(rows.as_array().unwrap()).unwrap(),
            original
        );
        for missing in [Value::Null, json!("")] {
            rows[1]["facts"][0]["fact_id"] = missing;
            assert!(matches!(
                reference_digest(rows.as_array().unwrap()),
                Err(Error::Invalid)
            ));
        }
        rows[0]["facts"] = json!([]);
        assert!(matches!(
            reference_digest(rows.as_array().unwrap()),
            Err(Error::Corrupt)
        ));
    }

    #[test]
    fn two_days_bind_each_role_to_its_own_seal_in_order() {
        let (source, seals, mut all) = simulated_daily_references(2);
        check_commitments(&source, &seals, Some(&all)).unwrap();
        let mut swapped = seals.clone();
        swapped.as_array_mut().unwrap().swap(0, 1);
        assert!(check_commitments(&source, &swapped, None).is_err());
        let mark = all["MARK"].as_array_mut().unwrap();
        mark.swap(0, 1440);
        assert!(check_commitments(&source, &seals, Some(&all)).is_err());
        all["MARK"].as_array_mut().unwrap().swap(0, 1440);
        all["FUNDING"].as_array_mut().unwrap().pop();
        assert!(check_commitments(&source, &seals, Some(&all)).is_err());
    }
}
