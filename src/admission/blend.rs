//! 用户保存的是已有研究的组合配置，修订、命令及回执同事务追加。
//! 研究原件与读取权限仍由发布方核验。保存结果不能作为策略发布或交易授权。
use super::{
    AdmissionError as Error, AdmissionService, AuthenticatedSubject, CommandId, admission_error,
    backtest::{pin, text},
    directory, exact_fields, report,
};
use crate::{
    memory::MemoryManager,
    storage::{
        AuthoritySession, AuthorityTransaction, canonical, insert_command, insert_receipt,
        publication, stamp,
    },
};
use onlyalpha_json::{Value, json, parse_compact_record};
use std::collections::BTreeMap;
use tokio_postgres::Transaction;

type Result<T> = std::result::Result<T, Error>;
type Reply = std::result::Result<Value, Value>;
const SAVE: &str = "SAVE_RESEARCH_BLEND";
const OUTCOME: &str = "RESEARCH_BLEND_REVISION";
const CONTRACT: &str = "ONLYALPHA_RESEARCH_BLEND_REVISION_V1";
const LIMIT: usize = 256 * 1024;

fn blend_id(value: &Value) -> Result<&str> {
    let id = text(value)?;
    let name = id.strip_prefix("private.blend.").ok_or(Error::Invalid)?;
    if !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        || !name.split(['.', '_', '-']).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
    {
        return Err(Error::Invalid);
    }
    Ok(id)
}

enum Query<'a> {
    Save(CommandId, &'a str, Option<&'a str>),
    Observe(CommandId),
    Inspect(&'a str, &'a str),
    History(&'a str, Page<'a>),
    Directory(Page<'a>),
}

struct Page<'a> {
    limit: usize,
    cursor: Option<&'a str>,
    anchor: &'a str,
}

fn parse<'a>(op: &str, body: &'a Value) -> Result<Query<'a>> {
    let command = || CommandId::parse(text(&body["command_id"])?);
    match op {
        "save_research_blend" => {
            exact_fields(
                body,
                &[
                    "command_id",
                    "blend_id",
                    "expected_revision_fingerprint",
                    "configuration_fingerprint",
                    "components",
                ],
            )?;
            pin(&body["configuration_fingerprint"])?;
            report::validate_blend_components(&body["components"])?;
            let parent = match &body["expected_revision_fingerprint"] {
                Value::Null => None,
                field => Some(pin(field)?),
            };
            Ok(Query::Save(
                command()?,
                blend_id(&body["blend_id"])?,
                parent,
            ))
        }
        "observe_research_blend" => {
            exact_fields(body, &["command_id"])?;
            Ok(Query::Observe(command()?))
        }
        "inspect_research_blend" => {
            exact_fields(body, &["blend_id", "revision_fingerprint"])?;
            Ok(Query::Inspect(
                blend_id(&body["blend_id"])?,
                pin(&body["revision_fingerprint"])?,
            ))
        }
        "research_blend_history" | "list_research_blends" => {
            let history = op == "research_blend_history";
            if history {
                exact_fields(body, &["blend_id", "limit", "cursor"])?;
            } else {
                exact_fields(body, &["limit", "cursor"])?;
            }
            let limit = body["limit"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or(Error::Invalid)?;
            let cursor = match &body["cursor"] {
                Value::Null => None,
                field => Some(text(field)?),
            };
            let anchor = directory::page_arguments(limit, cursor)?;
            let page = Page {
                limit: limit as usize,
                cursor,
                anchor,
            };
            if history {
                Ok(Query::History(blend_id(&body["blend_id"])?, page))
            } else {
                Ok(Query::Directory(page))
            }
        }
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn validate(op: &str, body: &Value) -> Result<()> {
    parse(op, body).map(|_| ())
}

// 重开命令只使用有序原引用。发布摘要中的其余字段必须由原发布重新提供。
fn references(config: &Value) -> Result<Value> {
    let entries = config["components"].as_array().ok_or(Error::Corrupt)?;
    let mut items = Vec::with_capacity(entries.len());
    let mut previous = "";
    for entry in entries {
        exact_fields(entry, &["alias", "weight", "publication"])?;
        let alias = text(&entry["alias"])?;
        let info = &entry["publication"];
        exact_fields(
            info,
            &[
                "run_id",
                "publication_fingerprint",
                "factor_id",
                "factor_revision_fingerprint",
                "parameters_fingerprint",
                "graph_fingerprint",
                "instrument_id",
                "start_ns",
                "end_ns",
                "warmup_rows",
                "horizon_bars",
            ],
        )?;
        for field in [
            "factor_revision_fingerprint",
            "parameters_fingerprint",
            "graph_fingerprint",
        ] {
            pin(&info[field])?;
        }
        if alias <= previous
            || info["instrument_id"] != config["instrument_id"]
            || !crate::factor_confirmation::valid_factor_id(text(&info["factor_id"])?)
            || ["start_ns", "end_ns", "horizon_bars"]
                .iter()
                .any(|&key| info[key] != entries[0]["publication"][key])
        {
            return Err(Error::Corrupt);
        }
        previous = alias;
        items.push(
            json!({"alias":alias, "weight":entry["weight"], "run_id":info["run_id"],
            "publication_fingerprint":info["publication_fingerprint"]}),
        );
    }
    let result = Value::Array(items);
    report::validate_blend_components(&result)?;
    Ok(result)
}

fn revision(
    subject: &AuthenticatedSubject,
    id: &str,
    parent: Option<&str>,
    config: &Value,
) -> Result<(String, String)> {
    exact_fields(
        config,
        &[
            "configuration_fingerprint",
            "market",
            "instrument_id",
            "components",
        ],
    )?;
    text(&config["market"])?;
    text(&config["instrument_id"])?;
    if report::blend_configuration_fingerprint(&config["components"])?
        != config["configuration_fingerprint"]
    {
        return Err(Error::Corrupt);
    }
    canonical(
        &json!({"contract":CONTRACT,"owner":subject.id(),"blend_id":id,
        "parent_revision_fingerprint":parent,"configuration":config}),
    )
}

// 配置摘要已固定别名、权重和各份发布，调用方改变清单顺序不会改变命令意图。
fn intent(
    subject: &AuthenticatedSubject,
    command: &CommandId,
    id: &str,
    parent: Option<&str>,
    config: &Value,
) -> Result<String> {
    Ok(canonical(&json!([
        "ONLYALPHA_SAVE_RESEARCH_BLEND_V1",
        subject.id(),
        command.as_str(),
        id,
        parent,
        config["configuration_fingerprint"]
    ]))?
    .1)
}

fn detail(
    command: &CommandId,
    id: &str,
    parent: Option<&str>,
    hash: &str,
    mut config: Value,
) -> Value {
    config["command_id"] = json!(command.as_str());
    config["blend_id"] = json!(id);
    config["parent_revision_fingerprint"] = json!(parent);
    config["revision_fingerprint"] = json!(hash);
    config
}

fn verify_record(
    subject: &AuthenticatedSubject,
    id: &str,
    hash: &str,
    command: &CommandId,
    parent: Option<&str>,
    fingerprint: &str,
    raw: &str,
) -> Result<Value> {
    let saved = parse_compact_record(raw.as_bytes(), LIMIT).map_err(|_| Error::Corrupt)?;
    let config = &saved["configuration"];
    references(config).map_err(|_| Error::Corrupt)?;
    let (payload, revision) = revision(subject, id, parent, config).map_err(|_| Error::Corrupt)?;
    if raw != payload
        || revision != hash
        || intent(subject, command, id, parent, config)? != fingerprint
    {
        return Err(Error::Corrupt);
    }
    Ok(detail(command, id, parent, hash, config.clone()))
}

/// 仅供同一控制事务内核对不可变配置。对外读取还要通过 verified_blend 重开全部原研究。
pub(super) async fn original(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
    revision: &str,
) -> Result<Value> {
    let row=tx.query_opt(
        "SELECT v.command_id::text,v.parent_revision_fingerprint,v.command_fingerprint,v.payload,
            a.schema_version=1 AND r.schema_version=1 AND r.outcome_kind=$4 AND r.outcome_id=v.revision_fingerprint
            AND a.command_kind=$5
        FROM public.research_blend_revision v
        LEFT JOIN public.product_command_admission a USING (command_id,command_kind,command_fingerprint)
        LEFT JOIN public.product_command_receipt r USING (command_id,command_kind,command_fingerprint)
        WHERE v.owner=$1 AND v.blend_id=$2 AND v.revision_fingerprint=$3",
        &[&subject.id(),&id,&revision,&OUTCOME,&SAVE])
        .await.map_err(|_|Error::Unavailable)?.ok_or(Error::Denied)?;
    match row.get::<_, Option<bool>>(4) {
        None => return Err(Error::MissingEvidence),
        Some(false) => return Err(Error::Corrupt),
        Some(true) => {}
    }
    let command = CommandId::parse(row.get(0)).map_err(|_| Error::Corrupt)?;
    verify_record(
        subject,
        id,
        revision,
        &command,
        row.get(1),
        row.get(2),
        row.get(3),
    )
}

async fn observed(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    command: &CommandId,
) -> Result<Option<Value>> {
    let row = tx
        .query_opt(
            "SELECT blend_id,revision_fingerprint FROM public.research_blend_revision
        WHERE owner=$1 AND command_id=$2::text::uuid",
            &[&subject.id(), &command.as_str()],
        )
        .await
        .map_err(|_| Error::Unavailable)?;
    let Some(row) = row else { return Ok(None) };
    let saved = original(tx, subject, row.get(0), row.get(1)).await?;
    if saved["command_id"] != command.as_str() {
        return Err(Error::Corrupt);
    }
    Ok(Some(saved))
}

// 父链唯一决定顺序。时间戳相等、回执重读或 UUID 排序不会改变历史。
#[derive(Default)]
struct Chain(BTreeMap<Option<String>, String>);

impl Chain {
    fn push(&mut self, parent: Option<String>, hash: String) -> Result<()> {
        if !onlyalpha_wasm_host::is_valid_sha256_hex(&hash) || self.0.insert(parent, hash).is_some()
        {
            return Err(Error::Corrupt);
        }
        Ok(())
    }

    fn newest_first(mut self) -> Result<Vec<String>> {
        let mut order = Vec::with_capacity(self.0.len());
        let mut prior = None;
        while let Some(next) = self.0.remove(&prior) {
            prior = Some(next.clone());
            order.push(next);
        }
        if !self.0.is_empty() {
            return Err(Error::Corrupt);
        }
        order.reverse();
        Ok(order)
    }
}

async fn history(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
) -> Result<Vec<String>> {
    let cursor = tx
        .bind(
            "SELECT parent_revision_fingerprint,revision_fingerprint
        FROM public.research_blend_revision WHERE owner=$1 AND blend_id=$2",
            &[&subject.id(), &id],
        )
        .await
        .map_err(|_| Error::Unavailable)?;
    let mut chain = Chain::default();
    loop {
        let rows = tx
            .query_portal(&cursor, 128)
            .await
            .map_err(|_| Error::Unavailable)?;
        let end = rows.len() < 128;
        for row in rows {
            chain.push(row.get(0), row.get(1))?;
        }
        if end {
            return chain.newest_first();
        }
    }
}

impl Page<'_> {
    fn select<'a>(
        &self,
        namespace: &str,
        subject: &AuthenticatedSubject,
        id: &str,
        versions: &'a [String],
    ) -> Result<(&'a [String], Option<String>)> {
        let token = |key: &str| -> Result<String> {
            let digest = canonical(&json!([
                "ONLYALPHA_RESEARCH_BLEND_HISTORY_V1",
                namespace,
                subject.id(),
                subject.research_sources(),
                id,
                self.limit,
                versions.first(),
                key
            ]))?
            .1;
            Ok(format!("{key}.{digest}"))
        };
        let offset = if let Some(cursor) = self.cursor {
            if cursor != token(self.anchor)? {
                return Err(Error::Conflict);
            }
            versions
                .iter()
                .position(|v| v == self.anchor)
                .ok_or(Error::Conflict)?
                + 1
        } else {
            0
        };
        let tail = &versions[offset..];
        if tail.len() <= self.limit {
            return Ok((tail, None));
        }
        Ok((&tail[..self.limit], Some(token(&tail[self.limit - 1])?)))
    }
}

#[derive(Default)]
struct Latest {
    visible: directory::VisibleKeys,
    items: Vec<Value>,
    more: bool,
}

impl Latest {
    fn push(&mut self, page: &Page<'_>, item: Value, allowed: bool) -> Result<()> {
        if !allowed {
            return Ok(());
        }
        let id = blend_id(&item["blend_id"]).map_err(|_| Error::Corrupt)?;
        let key = pin(&item["revision_fingerprint"]).map_err(|_| Error::Corrupt)?;
        if self.visible.push_ordered(id, key, page.anchor)? {
            if self.items.len() < page.limit {
                self.items.push(item);
            } else {
                self.more = true;
            }
        }
        Ok(())
    }

    fn finish(
        self,
        page: &Page<'_>,
        namespace: &str,
        subject: &AuthenticatedSubject,
    ) -> Result<Value> {
        let version = self.visible.finish(page.anchor)?;
        let token = |key: &str| -> Result<String> {
            let digest = canonical(&json!([
                "ONLYALPHA_RESEARCH_BLEND_DIRECTORY_ID_ASC_V1",
                namespace,
                subject.id(),
                subject.research_sources(),
                page.limit,
                version,
                key
            ]))?
            .1;
            Ok(format!("{key}.{digest}"))
        };
        if let Some(raw) = page.cursor
            && token(page.anchor)? != raw
        {
            return Err(Error::Conflict);
        }
        let next = if self.more {
            let last = self.items.last().ok_or(Error::Corrupt)?;
            Some(token(pin(&last["revision_fingerprint"])?)?)
        } else {
            None
        };
        Ok(json!({"items":self.items,"next_cursor":next}))
    }
}

async fn list_latest(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    page: &Page<'_>,
) -> Result<Value> {
    // 0105 保证同一主体的每个组合只有一个根、每版至多一个后继，且父版存在。
    // 先找没有后继的修订再核对权限，撤权后不能用仍可见的旧版冒充最新版本。
    let tx = authority.sql();
    let portal = tx
        .bind(
            r#"SELECT v.blend_id, v.revision_fingerprint
           FROM public.research_blend_revision v
           WHERE v.owner=$1 AND NOT EXISTS (
               SELECT FROM public.research_blend_revision child
               WHERE child.owner=v.owner AND child.blend_id=v.blend_id
                 AND child.parent_revision_fingerprint=v.revision_fingerprint)
           ORDER BY v.blend_id COLLATE "C""#,
            &[&subject.id()],
        )
        .await
        .map_err(|_| Error::Unavailable)?;
    let mut latest = Latest::default();
    loop {
        let batch = tx
            .query_portal(&portal, 128)
            .await
            .map_err(|_| Error::Unavailable)?;
        for row in &batch {
            let saved = original(tx, subject, row.get(0), row.get(1)).await?;
            let mut allowed = true;
            for entry in saved["components"].as_array().ok_or(Error::Corrupt)? {
                let info = &entry["publication"];
                let run = CommandId::parse(text(&info["run_id"])?)?;
                let fingerprint = pin(&info["publication_fingerprint"])?;
                // 每份引用都须有同属证据。权限不足时仍核对其余成员，不掩盖缺证。
                allowed &= original_inputs(authority, subject, &run, fingerprint)
                    .await?
                    .is_some();
            }
            latest.push(page, saved, allowed)?;
        }
        if batch.len() < 128 {
            return latest.finish(page, authority.semantic_store(), subject);
        }
    }
}

async fn write(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    command: &CommandId,
    id: &str,
    parent: Option<&str>,
    config: &Value,
) -> Result<Value> {
    authority.lock_command(command).await?;
    let tx = authority.sql();
    let (payload, revision) = revision(subject, id, parent, config)?;
    // 同一原命令必须先查原结果。后续版本不能改变已保存回执。
    if let Some(existing) = observed(tx, subject, command).await? {
        if existing["revision_fingerprint"] != revision {
            return Err(Error::Conflict);
        }
        return Ok(existing);
    }
    let lock = canonical(&json!(["ONLYALPHA_RESEARCH_BLEND_LOCK", subject.id(), id]))?.1;
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1::text,0))",
        &[&lock],
    )
    .await
    .map_err(|_| Error::Unavailable)?;
    let versions = history(tx, subject, id).await?;
    if versions.first().map(String::as_str) != parent {
        return Err(Error::Conflict);
    }
    if let Some(base) = parent {
        original(tx, subject, id, base).await?;
    }
    let fingerprint = intent(subject, command, id, parent, config)?;
    let at = stamp(tx).await?.0;
    insert_command(tx, command, SAVE, &fingerprint).await?;
    insert_receipt(tx, command, SAVE, &fingerprint, OUTCOME, &revision, &at).await?;
    tx.execute("INSERT INTO public.research_blend_revision
        (command_id,command_fingerprint,owner,blend_id,revision_fingerprint,parent_revision_fingerprint,payload)
        VALUES ($1::text::uuid,$2,$3,$4,$5,$6,$7)",
        &[&command.as_str(),&fingerprint,&subject.id(),&id,&revision,&parent,&payload])
        .await.map_err(|_|Error::Unavailable)?;
    original(tx, subject, id, &revision).await
}

async fn read(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    query: &Query<'_>,
) -> Result<Value> {
    let tx = authority.sql();
    match query {
        Query::Save(..) => Err(Error::Invalid),
        Query::Observe(command) => observed(tx, subject, command).await?.ok_or(Error::Denied),
        Query::Inspect(id, hash) => original(tx, subject, id, hash).await,
        Query::Directory(page) => list_latest(authority, subject, page).await,
        Query::History(id, page) => {
            let versions = history(tx, subject, id).await?;
            let (keys, next_cursor) =
                page.select(authority.semantic_store(), subject, id, &versions)?;
            let mut items = Vec::with_capacity(keys.len());
            for key in keys {
                items.push(original(tx, subject, id, key).await?);
            }
            Ok(json!({"items":items,"next_cursor":next_cursor}))
        }
    }
}

async fn authorize(
    service: &AdmissionService,
    subject: &AuthenticatedSubject,
    saved: &Value,
    manager: &MemoryManager,
) -> std::result::Result<(), Value> {
    let refs = references(saved).map_err(|_| admission_error(Error::Corrupt))?;
    let verified = report::verified_blend(&service.settings, subject, &refs, manager).await?;
    verify_config(saved, &verified).map_err(admission_error)
}

fn verify_config(saved: &Value, verified: &Value) -> Result<()> {
    if [
        "configuration_fingerprint",
        "market",
        "instrument_id",
        "components",
    ]
    .iter()
    .any(|&key| saved[key] != verified[key])
    {
        return Err(Error::Corrupt);
    }
    Ok(())
}

pub(super) async fn original_inputs(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    run: &CommandId,
    fingerprint: &str,
) -> Result<Option<Value>> {
    publication::research_publication_inputs(authority, subject, run, fingerprint)
        .await
        .map_err(|error| match error {
            publication::Error::Storage(error) => error.into(),
            publication::Error::MissingEvidence => Error::MissingEvidence,
            publication::Error::Denied => Error::Denied,
            publication::Error::BudgetExceeded => Error::InputBudgetExceeded,
            _ => Error::Corrupt,
        })
}

pub(super) async fn strategy_inputs(
    service: &AdmissionService,
    subject: &AuthenticatedSubject,
    reference: &Value,
    manager: &MemoryManager,
) -> Reply {
    let query = parse("inspect_research_blend", reference).map_err(admission_error)?;
    let saved = AuthoritySession::connect(&service.settings)
        .await
        .map_err(|e| admission_error(e.into()))?
        .control_snapshot(async |authority| {
            let mut saved = read(authority, subject, &query).await?;
            let mut sources = json!({});
            for item in saved["components"].as_array().ok_or(Error::Corrupt)? {
                let info = &item["publication"];
                let run = CommandId::parse(text(&info["run_id"])?)?;
                sources[text(&item["alias"])?] = original_inputs(
                    authority,
                    subject,
                    &run,
                    pin(&info["publication_fingerprint"])?,
                )
                .await?
                .ok_or(Error::Denied)?;
            }
            saved["sources"] = sources;
            Ok(saved)
        })
        .await
        .map_err(admission_error)?;
    authorize(service, subject, &saved, manager).await?;
    Ok(saved)
}

pub(super) async fn execute(
    service: &AdmissionService,
    subject: &AuthenticatedSubject,
    op: &str,
    body: &Value,
    manager: &MemoryManager,
) -> Reply {
    if !subject.requires_source_check() {
        return Err(admission_error(Error::Denied));
    }
    let query = parse(op, body).map_err(admission_error)?;
    if let Query::Save(command, id, parent) = query {
        let config =
            report::verified_blend(&service.settings, subject, &body["components"], manager)
                .await?;
        if config["configuration_fingerprint"] != body["configuration_fingerprint"] {
            return Err(admission_error(Error::Conflict));
        }
        return service
            .with_writer(async |session| {
                session
                    .durable(async |authority| {
                        write(authority, subject, &command, id, parent, &config).await
                    })
                    .await
            })
            .await
            .map_err(admission_error);
    }
    let value = AuthoritySession::connect(&service.settings)
        .await
        .map_err(|e| admission_error(e.into()))?
        .control_snapshot(async |authority| read(authority, subject, &query).await)
        .await
        .map_err(admission_error)?;
    // 退出控制快照后逐份独立冷读。缺证或撤权时整页拒绝，不发部分结果。
    if matches!(query, Query::History(..) | Query::Directory(_)) {
        for item in value["items"]
            .as_array()
            .ok_or_else(|| admission_error(Error::Corrupt))?
        {
            authorize(service, subject, item, manager).await?;
        }
    } else {
        authorize(service, subject, &value, manager).await?;
    }
    Ok(value)
}

#[cfg(test)]
pub(super) fn verify_official(config: &Value) {
    // 原行情和信号已独立复验，这里只模拟作者、保存命令和回执。
    let owner = AuthenticatedSubject::from_authenticated_identity("offline").unwrap();
    let other = AuthenticatedSubject::from_authenticated_identity("other").unwrap();
    let id = "private.blend.sma";
    let command = CommandId::parse("488d653c-520d-4c77-8ffb-a893715dc275").unwrap();
    let second = CommandId::parse("b59daaec-e993-4807-b3a9-13385a39ef15").unwrap();
    let refs = references(config).unwrap();
    let mut request = json!({"command_id":command.as_str(),"blend_id":id,
        "expected_revision_fingerprint":null,"configuration_fingerprint":config["configuration_fingerprint"],
        "components":refs});
    validate("save_research_blend", &request).unwrap();
    let (payload, first) = revision(&owner, id, None, config).unwrap();
    let proof = intent(&owner, &command, id, None, config).unwrap();
    let check = |actor: &AuthenticatedSubject, cmd: &CommandId, parent: Option<&str>| {
        verify_record(actor, id, &first, cmd, parent, &proof, &payload)
    };
    let original = check(&owner, &command, None).unwrap();
    assert_eq!(original["revision_fingerprint"], first);
    assert_eq!(references(&original).unwrap(), refs);
    assert_eq!(check(&owner, &command, None).unwrap(), original);
    assert_eq!(check(&other, &command, None), Err(Error::Corrupt));
    assert_eq!(check(&owner, &second, None), Err(Error::Corrupt));
    assert_eq!(check(&owner, &command, Some(&first)), Err(Error::Corrupt));
    let mut updated = config.clone();
    for entry in updated["components"].as_array_mut().unwrap() {
        entry["weight"] = match entry["weight"].as_str().unwrap() {
            "0.5" => json!("0.6"),
            "-0.5" => json!("-0.4"),
            _ => unreachable!(),
        };
    }
    // 仍带原摘要的权重变更必须被拒绝。用新摘要保存时，新旧两个版本可分别重开。
    assert_eq!(
        revision(&owner, id, Some(&first), &updated),
        Err(Error::Corrupt)
    );
    updated["configuration_fingerprint"] =
        json!(report::blend_configuration_fingerprint(&updated["components"]).unwrap());
    request["expected_revision_fingerprint"] = json!(first);
    request["command_id"] = json!(second.as_str());
    request["configuration_fingerprint"] = updated["configuration_fingerprint"].clone();
    request["components"] = references(&updated).unwrap();
    validate("save_research_blend", &request).unwrap();
    let (raw, latest) = revision(&owner, id, Some(&first), &updated).unwrap();
    assert_ne!(first, latest);
    let new_intent = intent(&owner, &second, id, Some(&first), &updated).unwrap();
    let saved = verify_record(
        &owner,
        id,
        &latest,
        &second,
        Some(&first),
        &new_intent,
        &raw,
    )
    .unwrap();
    assert_eq!(saved["parent_revision_fingerprint"], first);
    assert_eq!(saved["components"], updated["components"]);
    assert_eq!(
        verify_record(
            &owner,
            id,
            &latest,
            &second,
            Some(&first),
            &new_intent,
            &payload
        ),
        Err(Error::Corrupt)
    );
    assert_eq!(check(&owner, &command, None).unwrap(), original);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revisions_follow_one_parent_chain_and_pages_bind_the_visible_context() {
        let (first, middle, last) = ("f".repeat(64), "1".repeat(64), "9".repeat(64));
        let mut chain = Chain::default();
        chain.push(Some(middle.clone()), last.clone()).unwrap();
        chain.push(None, first.clone()).unwrap();
        chain.push(Some(first.clone()), middle.clone()).unwrap();
        let keys = chain.newest_first().unwrap();
        assert_eq!(keys, [last.clone(), middle.clone(), first.clone()]);
        let mut broken = Chain::default();
        broken.push(Some(first.clone()), last.clone()).unwrap();
        assert_eq!(broken.newest_first(), Err(Error::Corrupt));
        let mut fork = Chain::default();
        fork.push(None, first.clone()).unwrap();
        assert_eq!(fork.push(None, middle.clone()), Err(Error::Corrupt));
        let mut cycle = Chain::default();
        cycle.push(Some(first.clone()), middle.clone()).unwrap();
        cycle.push(Some(middle.clone()), first.clone()).unwrap();
        assert_eq!(cycle.newest_first(), Err(Error::Corrupt));

        let owner = AuthenticatedSubject::from_authenticated_identity("reader")
            .unwrap()
            .with_research_sources([first.clone()].into());
        let id = "private.blend.signal_1";
        let page = Page {
            limit: 2,
            cursor: None,
            anchor: "",
        };
        let (values, token) = page.select("space", &owner, id, &keys).unwrap();
        assert_eq!(values, &keys[..2]);
        let query = json!({"blend_id":id,"limit":2,"cursor":token.unwrap()});
        let Query::History(id, next) = parse("research_blend_history", &query).unwrap() else {
            panic!()
        };
        assert_eq!(
            next.select("space", &owner, id, &keys).unwrap(),
            (&keys[2..], None)
        );
        let revoked = owner.clone().with_research_sources(Default::default());
        assert_eq!(
            next.select("space", &revoked, id, &keys),
            Err(Error::Conflict)
        );
        assert_eq!(
            next.select("space", &owner, id, &keys[1..]),
            Err(Error::Conflict)
        );
        assert_eq!(
            next.select("other", &owner, id, &keys),
            Err(Error::Conflict)
        );
        let resized = Page { limit: 1, ..next };
        assert_eq!(
            resized.select("space", &owner, id, &keys),
            Err(Error::Conflict)
        );
    }

    #[test]
    fn blend_directory_pages_follow_ids_and_bind_all_visible_heads() {
        let user = |name: &str| {
            AuthenticatedSubject::from_authenticated_identity(name)
                .unwrap()
                .with_research_sources(["a".repeat(64)].into())
        };
        let actor = user("reader");
        // ID 和修订指纹顺序相反，隐藏项不能占用页长或泄露在游标中。
        let item = |name: &str, key: &str| {
            json!({
                "blend_id":format!("private.blend.{name}"), "revision_fingerprint":key.repeat(64)
            })
        };
        let a = item("a", "f");
        let b = item("b", "e");
        let c = item("c", "1");
        let scan = |page: &Page<'_>, hidden: &Value, last: &Value| {
            let mut result = Latest::default();
            result.push(page, a.clone(), true).unwrap();
            result.push(page, hidden.clone(), false).unwrap();
            result.push(page, last.clone(), true).unwrap();
            result
        };
        let first = Page {
            limit: 1,
            cursor: None,
            anchor: "",
        };
        let reply = scan(&first, &b, &c)
            .finish(&first, "space", &actor)
            .unwrap();
        assert_eq!(reply["items"], json!([a]));
        let body = json!({"limit":1, "cursor":reply["next_cursor"]});
        let Query::Directory(page) = parse("list_research_blends", &body).unwrap() else {
            panic!()
        };
        assert_eq!(page.anchor, "f".repeat(64));
        let tail = scan(&page, &item("b", "2"), &c)
            .finish(&page, "space", &actor)
            .unwrap();
        assert_eq!(tail, json!({"items":[c],"next_cursor":null}));
        let denied = actor.clone().with_research_sources(Default::default());
        for (ns, reader) in [
            ("other", &actor),
            ("space", &user("other")),
            ("space", &denied),
        ] {
            assert_eq!(
                scan(&page, &b, &c).finish(&page, ns, reader),
                Err(Error::Conflict)
            );
        }
        assert_eq!(
            scan(&page, &b, &item("c", "2")).finish(&page, "space", &actor),
            Err(Error::Conflict)
        );
        assert_eq!(
            Latest::default().finish(&page, "space", &actor),
            Err(Error::Conflict)
        );
        assert_eq!(
            Latest::default().finish(&first, "space", &actor).unwrap(),
            json!({"items":[],"next_cursor":null})
        );
        assert_eq!(
            page.select("space", &actor, "private.blend.a", &["f".repeat(64)]),
            Err(Error::Conflict)
        );
        let resized = Page { limit: 2, ..page };
        assert_eq!(
            scan(&resized, &b, &c).finish(&resized, "space", &actor),
            Err(Error::Conflict)
        );
        let mut duplicate = Latest::default();
        duplicate.push(&first, a.clone(), true).unwrap();
        assert_eq!(
            duplicate.push(&first, item("a", "3"), true),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn blend_directory_requires_only_explicit_page_fields() {
        let op = "list_research_blends";
        for limit in [0, 1, 32, 33] {
            let body = json!({"limit":limit,"cursor":null});
            assert_eq!(validate(op, &body).is_ok(), (1..=32).contains(&limit));
            assert!(validate("research_blend_history", &body).is_err());
        }
        for body in [
            json!({"limit":1}),
            json!({"cursor":null}),
            json!({"limit":1,"cursor":"bad"}),
            json!({"limit":1,"cursor":null,"owner":"other"}),
            json!({"limit":1,"cursor":null,"blend_id":"private.blend.a"}),
        ] {
            assert!(validate(op, &body).is_err());
        }
    }

    #[test]
    fn rejects_unpinned_or_foreign_configuration_queries() {
        let id = "private.blend.sma";
        let command = json!("488d653c-520d-4c77-8ffb-a893715dc275");
        let mut observe = json!({"command_id":command});
        assert!(validate("observe_research_blend", &observe).is_ok());
        observe["owner"] = json!("other");
        assert!(validate("observe_research_blend", &observe).is_err());
        for invalid in [
            "private.strategy.sma",
            "private.blend.SMA",
            "private.blend.1",
            "private.blend.a..b",
        ] {
            assert!(blend_id(&json!(invalid)).is_err());
        }
        let details = json!({"blend_id":id,"revision_fingerprint":"1".repeat(64)});
        assert!(validate("inspect_research_blend", &details).is_ok());
        assert!(
            validate(
                "inspect_research_blend",
                &json!({"blend_id":id,"revision_fingerprint":"latest"})
            )
            .is_err()
        );
        for limit in [0, 1, 32, 33] {
            let page = json!({"blend_id":id,"limit":limit,"cursor":null});
            assert_eq!(
                validate("research_blend_history", &page).is_ok(),
                (1..=32).contains(&limit)
            );
        }
        let save = json!({"command_id":command,"blend_id":id,"expected_revision_fingerprint":null,
            "configuration_fingerprint":"1".repeat(64),"components":[]});
        assert!(validate("save_research_blend", &save).is_err());
        assert!(validate("delete_research_blend", &details).is_err());
    }
}
