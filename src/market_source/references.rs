//! USD-M 参考序列归属行情采集。封存保留原件摘要和有序规范行承诺，不把参考价写进成交柱目录。
use crate::{
    admission::{AdmissionError as Error, AuthenticatedSubject, CommandId, exact_fields},
    integration::{self, FrozenInstallation},
    memory::MemoryReservation,
    storage::{
        AuthoritySession, AuthorityTransaction, ControlWriter, PostgresSettings, canonical,
        sha256_hex,
    },
    worker::minute::market_memory::{reserve, slots_and_text},
};
use onlyalpha_domain::execution_history::{
    ECONOMIC_PAGE_ROWS as WIDTH, EconomicPages, economic_page_rows,
};
use onlyalpha_json::{Value, compact_len, encode_record, json};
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
const PRICES: usize = 1440;
const SLOTS: usize = 3;
const DAILY_ROWS: usize = 2 * PRICES + SLOTS;

fn role_count(role: &str) -> usize {
    if role == "FUNDING" { SLOTS } else { PRICES }
}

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

struct References {
    seals: Value,
    series: BTreeMap<&'static str, Vec<Value>>,
}

pub(crate) struct ReferenceRange {
    pub(crate) seals: Value,
    pub(crate) pages: Value,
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
        let count = role_count(role);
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

// 每日只验读一次。按角色在全窗中的行号填页，日界和角色边界都不能提前截页。
// 每路已填区间始终连续，最多留下首尾两页。封好的页不再解码或复制。
struct Assembly<'a> {
    days: usize,
    count: usize,
    pages: Vec<Value>,
    seals: Vec<Value>,
    memory: &'a mut MemoryReservation,
    _workspace: MemoryReservation,
    market: MemoryReservation,
}

impl<'a> Assembly<'a> {
    fn new(days: usize, memory: &'a mut MemoryReservation, bars: &Value) -> Result<Self> {
        let count = days
            .checked_mul(DAILY_ROWS)
            .filter(|n| *n != 0)
            .ok_or(Error::Invalid)?;
        let capacity = count.div_ceil(WIDTH);
        // 三路原文加签发时单路组装、编码。FrozenReferences::read 每行至多 8192 字节，
        // 六个边页另加一页紧凑正文、zlib 和 Base64 暂存。目录槽位在装配前预留。
        const RAW: usize = WIDTH * (8192 + 1) + 1;
        const TEMPORARY: usize = 5 * MAX_SERIES + (6 + 5) * RAW + 512;
        let scratch = capacity
            .checked_add(days)
            .and_then(|n| n.checked_mul(size_of::<Value>()))
            .and_then(|n| n.checked_add(TEMPORARY))
            .ok_or(Error::InputBudgetExceeded)?;
        // BAR 已在手中。参考页、日封存和装配中的临时页共用其剩余额度。
        let market =
            reserve(scratch, slots_and_text(bars)).map_err(|_| Error::InputBudgetExceeded)?;
        let workspace = memory
            .reserve_workspace(scratch)
            .map_err(|_| Error::InputBudgetExceeded)?;
        Ok(Self {
            days,
            count,
            pages: vec![Value::Null; capacity],
            seals: Vec::with_capacity(days),
            memory,
            _workspace: workspace,
            market,
        })
    }

    fn push(&mut self, mut day: References) -> Result<()> {
        let mut base = 0;
        for role in ROLES {
            let width = role_count(role);
            let rows = day
                .series
                .remove(role)
                .filter(|rows| rows.len() == width)
                .ok_or(Error::Corrupt)?;
            self.place(base + self.seals.len() * width, rows)?;
            base += self.days * width;
        }
        self.market
            .grow_candidate(slots_and_text(&day.seals))
            .map_err(|_| Error::InputBudgetExceeded)?;
        self.memory.retain_history(compact_len(&day.seals))?;
        self.seals.push(day.seals);
        Ok(())
    }

    fn place(&mut self, mut start: usize, rows: Vec<Value>) -> Result<()> {
        let mut remaining = rows.into_iter();
        while remaining.len() != 0 {
            let index = start / WIDTH;
            let first = index * WIDTH;
            let page = self.pages.get_mut(index).ok_or(Error::Corrupt)?;
            let size = WIDTH.min(self.count - first);
            if page.is_null() {
                *page = Value::Array(vec![Value::Null; size]);
            }
            let slots = page.as_array_mut().ok_or(Error::Corrupt)?;
            for (slot, row) in slots[start - first..].iter_mut().zip(&mut remaining) {
                if !slot.is_null() || !row.is_object() {
                    return Err(Error::Corrupt);
                }
                *slot = row;
                start += 1;
            }
            if slots.iter().any(Value::is_null) {
                continue;
            }
            let mut sealed = EconomicPages::encode(std::mem::take(slots))["pages"][0].take();
            sealed["first"] = first.into();
            self.market
                .grow_candidate(slots_and_text(&sealed))
                .map_err(|_| Error::InputBudgetExceeded)?;
            self.memory.retain_history(compact_len(&sealed))?;
            *page = sealed;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<ReferenceRange> {
        if self.seals.len() != self.days || self.pages.iter().any(|page| !page.is_object()) {
            return Err(Error::Corrupt);
        }
        let mut pages = EconomicPages::default().finish();
        pages["count"] = self.count.into();
        // 各页和封存正文已计费，只补外层对象、数组括号和逗号。
        let separators = self.pages.len() - 1 + if self.days > 1 { self.days + 1 } else { 0 };
        self.memory
            .retain_history(compact_len(&pages) + separators)?;
        pages["pages"] = Value::Array(self.pages);
        let seals = if self.days == 1 {
            self.seals.remove(0)
        } else {
            Value::Array(self.seals)
        };
        Ok(ReferenceRange { pages, seals })
    }
}

pub(crate) async fn load_range(
    subject: &AuthenticatedSubject,
    settings: &PostgresSettings,
    writer: &ControlWriter,
    source: &Value,
    memory: &mut MemoryReservation,
    bars: &Value,
) -> Result<ReferenceRange> {
    let parts = super::recorded_parts(source)?;
    let mut assembly = Assembly::new(parts.len(), memory, bars)?;
    for part in parts {
        assembly.push(load(subject, settings, writer, &part, None).await?)?;
    }
    let range = assembly.finish()?;
    if source["kind"] == "RECORDED_RANGE" {
        // 旧日授权可能在下一日加载期间变化。返回前在同一快照复核完整区间。
        let mut reader = AuthoritySession::connect(settings).await?;
        reader
            .observe(async |tx| recheck(tx, subject, source, &range.seals, false).await)
            .await?;
    }
    Ok(range)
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
            &Value::Null,
        )
        .await?
        .seals
    } else {
        load(subject, settings, writer, source, paths).await?.seals
    };
    Ok(json!({"source":source,"seals":sealed}))
}

/// 只供已核实原受理归属的本人历史使用。单笔查询仍统一隐藏无权和封存不符。
pub(crate) async fn run_visible(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
) -> Result<bool> {
    let access = check_run_source_access(tx, subject, source).await;
    history_visibility(source, access, async |part: &Value| {
        super::require_subject_source_grant(tx, subject, part).await
    })
    .await
}

async fn history_visibility(
    source: &Value,
    access: Result<()>,
    mut grant: impl AsyncFnMut(&Value) -> Result<()>,
) -> Result<bool> {
    match access {
        Ok(()) => return Ok(true),
        Err(Error::Denied) => {}
        Err(error) => return Err(error),
    }
    // 只有拒绝时才在同一事务中澄清授权。全部授权完整也不能放行原件未通过的 Run。
    let parts = if source.get("kind").is_none() {
        vec![source.clone()]
    } else {
        super::recorded_parts(source)?
    };
    let roles = if source["expected_type_id"] == CONTRACT {
        ROLES.as_slice()
    } else {
        &[]
    };
    for mut part in parts {
        for role in std::iter::once(None).chain(roles.iter().copied().map(Some)) {
            if let Some(role) = role {
                part["source_id"] = json!(role_source(role));
            }
            match grant(&part).await {
                Ok(()) => {}
                Err(Error::Denied) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
    }
    Err(Error::MissingEvidence)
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
    let days = daily_seals(source, seals)?;
    for (day, proof) in &days {
        check_day(day, proof)?;
    }
    let Some(record) = series else { return Ok(()) };
    let count = days.len().checked_mul(DAILY_ROWS).ok_or(Error::Corrupt)?;
    let mut rows = economic_page_rows(record, count)
        .map_err(|_| Error::Corrupt)?
        .map(|row| row.map_err(|_| Error::Corrupt));
    let mut body = Vec::with_capacity(MAX_SERIES);
    for role in ROLES {
        for (_, proof) in &days {
            let actual = reference_digest(&mut rows, role_count(role), &mut body)?;
            if proof[role]["evidence"]["rows_sha256"] != actual {
                return Err(Error::Corrupt);
            }
        }
    }
    if rows.next().is_some() {
        return Err(Error::Corrupt);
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

// 签发原文是 [fact_ids, rows]。按行写入 ID 摘要，仅暂存当日当前角色的规范行字节。
// 传输页可以跨日或跨角色，消费准确的行数后在下一份封印接续。
fn reference_digest(
    rows: &mut impl Iterator<Item = Result<Value>>,
    count: usize,
    body: &mut Vec<u8>,
) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"[[");
    body.clear();
    for i in 0..count {
        let row = rows.next().ok_or(Error::Corrupt)??;
        let fact = row["facts"]
            .as_array()
            .and_then(|facts| facts.last())
            .ok_or(Error::Corrupt)?;
        text(fact, "fact_id")?;
        if i != 0 {
            if body.len() == MAX_SERIES {
                return Err(Error::Corrupt);
            }
            digest.update(b",");
            body.push(b',');
        }
        digest.update(onlyalpha_json::compact_bytes(&fact["fact_id"]));
        let available = MAX_SERIES - body.len();
        onlyalpha_json::write_record(&row, &mut *body, available).map_err(|_| Error::Corrupt)?;
    }
    digest.update(b"],[");
    digest.update(body.as_slice());
    digest.update(b"]]");
    Ok(onlyalpha_domain::execution_history::digest_hex(
        &digest.finalize(),
    ))
}

fn check_day(source: &Value, seals: &Value) -> Result<()> {
    window(source)?;
    exact_fields(seals, &ROLES)?;
    let mut version = None;
    for role in ROLES {
        let item = &seals[role];
        exact_fields(item, &["revision_fingerprint", "evidence"])?;
        let e = &item["evidence"];
        let expected = role_count(role);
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
    }
    Ok(())
}

#[cfg(test)]
pub(crate) use tests::simulated_daily_references;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryCharge, MemoryManager};
    use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBarSemantic};

    #[tokio::test]
    async fn history_skips_only_explicitly_denied_original_grants() {
        let spot = json!({"source_id":"bar","expected_type_id":"spot"});
        for access in [Ok(()), Err(Error::Corrupt), Err(Error::Unavailable)] {
            assert_eq!(
                history_visibility(&spot, access, async |_| panic!("不应重查授权")).await,
                access.map(|()| true)
            );
        }
        let denied = Err(Error::Denied);
        assert_eq!(
            history_visibility(&spot, denied, async |part: &Value| {
                assert_eq!(part, &spot);
                Ok(())
            })
            .await,
            Err(Error::MissingEvidence)
        );
        assert_eq!(
            history_visibility(&spot, denied, async |_| denied).await,
            Ok(false)
        );
        assert_eq!(
            history_visibility(&spot, denied, async |_| Err(Error::Unavailable)).await,
            Err(Error::Unavailable)
        );

        // 模拟两个连续交易日。原件断链时仍按每日的原修订核对成交柱及三种参考价角色。
        let (range, _, _) = simulated_daily_references(2);
        let mut seen = Vec::new();
        let visible = history_visibility(&range, denied, async |part: &Value| {
            let role = text(part, "source_id")?;
            seen.push((
                part["integration_revision_fingerprint"].clone(),
                role.to_owned(),
            ));
            if part["start_ns"] == DAY * NS && role == "binance.usdm.funding.archive" {
                return denied;
            }
            Ok(())
        })
        .await;
        assert_eq!(visible, Ok(false));
        assert_eq!(seen.len(), 8);
        for (day, keys) in seen.as_chunks::<4>().0.iter().enumerate() {
            for ((revision, role), expected) in keys.iter().zip([
                CONTRACT,
                "binance.usdm.mark.archive",
                "binance.usdm.index.archive",
                "binance.usdm.funding.archive",
            ]) {
                assert_eq!(
                    revision,
                    &range["parts"][day]["integration_revision_fingerprint"]
                );
                assert_eq!(role, expected);
            }
        }
        assert_eq!(
            history_visibility(&range, denied, async |_| Ok(())).await,
            Err(Error::MissingEvidence)
        );
    }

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
        let mut source = json!({"kind":"RECORDED_RANGE","source_id":CONTRACT,"expected_type_id":CONTRACT,
            "environment":"GLOBAL","instrument_id":INSTRUMENT,"start_ns":0,"end_ns":days*DAY*NS,
            "bar_semantic":OnlyBarSemantic::fixed_duration(1.into(),None).unwrap().to_record(),
            "parts":parts});
        if days == 1 {
            source["kind"] = json!("RECORDED_REVISION");
            let part = source.as_object_mut().unwrap().remove("parts").unwrap();
            source
                .as_object_mut()
                .unwrap()
                .extend(part[0].as_object().unwrap().clone());
        }
        let pool = MemoryManager::new(128 << 20).unwrap();
        let mut held = pool.try_reserve(MemoryCharge::default()).unwrap();
        let mut assembly = Assembly::new(days as usize, &mut held, &Value::Null).unwrap();
        let mut all = json!({"MARK":[],"INDEX":[],"FUNDING":[]});
        for (day, part) in super::super::recorded_parts(&source)
            .unwrap()
            .iter()
            .enumerate()
        {
            let mut proof = json!({});
            let mut series = BTreeMap::new();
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
                all[role]
                    .as_array_mut()
                    .unwrap()
                    .extend(rows.iter().cloned());
                series.insert(role, rows);
            }
            assembly
                .push(References {
                    seals: proof,
                    series,
                })
                .unwrap();
        }
        let range = assembly.finish().unwrap();
        let bytes = 2 * (compact_len(&range.pages) + compact_len(&range.seals));
        assert_eq!(pool.usage().reserved.workspace, bytes);
        assert!(pool.usage().peak_bytes > bytes);
        drop(held);
        assert_eq!(pool.usage().reserved, MemoryCharge::default());
        let original = ["MARK", "INDEX", "FUNDING"]
            .into_iter()
            .flat_map(|role| all[role].as_array().unwrap().iter().cloned());
        assert_eq!(range.pages, EconomicPages::encode(original));
        assert!(check_commitments(&source, &range.seals, Some(&all)).is_err());
        (source, range.seals, range.pages)
    }

    #[test]
    fn streamed_day_matches_the_original_seal_encoding_and_rejects_an_incomplete_fact() {
        let digest = |rows: &Value| {
            let items = rows.as_array().unwrap();
            reference_digest(
                &mut items.iter().cloned().map(Ok),
                items.len(),
                &mut Vec::new(),
            )
        };
        let ids = json!(["报价\\\"\\n", "B"]);
        let mut rows = json!([{"facts":[{"fact_id":"m"},{"fact_id":ids[0]}],"raw":"a,b"},
            {"facts":[{"fact_id":"B"}],"value":"-0.00000001"}]);
        let original = sha256_hex(&onlyalpha_json::compact_array(&[&ids, &rows]));
        assert_eq!(digest(&rows).unwrap(), original);
        rows[1]["value"] = json!("0.00000001");
        assert_ne!(digest(&rows).unwrap(), original);
        for missing in [Value::Null, json!("")] {
            rows[1]["facts"][0]["fact_id"] = missing;
            assert!(matches!(digest(&rows), Err(Error::Invalid)));
        }
        rows[0]["facts"] = json!([]);
        assert!(matches!(digest(&rows), Err(Error::Corrupt)));
    }

    #[test]
    fn reference_assembly_reserves_before_loading_and_keeps_single_day_seals() {
        let pool = MemoryManager::new(1 << 20).unwrap();
        let mut held = pool.try_reserve(MemoryCharge::default()).unwrap();
        assert!(matches!(
            Assembly::new(1, &mut held, &Value::Null),
            Err(Error::InputBudgetExceeded)
        ));
        assert_eq!(pool.usage().reserved, MemoryCharge::default());
        let (source, seals, pages) = simulated_daily_references(1);
        assert!(seals.is_object());
        check_commitments(&source, &seals, Some(&pages)).unwrap();
    }

    #[test]
    fn two_days_bind_each_role_to_its_own_seal_in_order() {
        let (source, seals, mut all) = simulated_daily_references(2);
        check_commitments(&source, &seals, Some(&all)).unwrap();
        let mut swapped = seals.clone();
        swapped.as_array_mut().unwrap().swap(0, 1);
        assert!(check_commitments(&source, &swapped, None).is_err());
        let mut rows = economic_page_rows(&all, 5766)
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        rows.swap(0, 1440);
        let changed = EconomicPages::encode(rows.iter().cloned());
        assert!(check_commitments(&source, &seals, Some(&changed)).is_err());
        rows.swap(0, 1440);
        rows.pop();
        let short = EconomicPages::encode(rows);
        assert!(check_commitments(&source, &seals, Some(&short)).is_err());
        all["pages"][45]["first"] = json!(5759);
        assert!(check_commitments(&source, &seals, Some(&all)).is_err());
    }
}
