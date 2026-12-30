//! The private authoring owner for native single-instrument callback revisions.

use onlyalpha_json::{Value, json, parse_record};
use onlyalpha_strategy::{
    callback::{
        InstrumentStrategy, NativeInstrumentEntry, NativeInstrumentRegistry, StrategyParameter,
    },
    definition::{CALLBACK_WIT_VERSION, StrategyDefinition},
};
use std::{collections::BTreeMap, sync::OnceLock};
use tokio_postgres::Transaction;

use super::{
    AdmissionError as Error, AdmissionService, AuthenticatedSubject, CommandId,
    backtest::{pin, text},
    exact_fields,
    operator::parse_parameters,
    research::semantic_root,
};
use crate::{
    factor_build::{BuildError, PreparedBuild, ReadyFactorBinding, executable_fingerprint},
    factor_confirmation::{FactorConfirmationError, load_confirmed_publication},
    runtime_generation::{RuntimeGenerations, describe_native_runtime},
    storage::{
        AuthoritySession, AuthorityTransaction, PostgresSettings, canonical, insert_command,
        insert_receipt, read_ready_factors, sha256_hex, stamp,
    },
};

mod manual;
mod minute;
#[path = "../../examples/strategy/minute_round_trip.rs"]
mod minute_round_trip;
#[path = "../../examples/strategy/moving_average_strategy.rs"]
mod moving_average_strategy;
pub(crate) use manual::{ManualStrategy, historical_strategy, manual_strategy};
pub(crate) use minute::{minute_callback, minute_factors};

use moving_average_strategy::MovingAverageStrategy;
pub(crate) const MOVING_AVERAGE_ENTRY: &str = MovingAverageStrategy::ENTRY_POINT;
pub(crate) const SPOT_MINUTE_ENTRY: &str = minute_round_trip::SpotRoundTrip::ENTRY_POINT;
pub(crate) const USDM_MINUTE_ENTRY: &str = minute_round_trip::UsdmDayLong::ENTRY_POINT;
const SAVE: &str = "SAVE_PRIVATE_STRATEGY_DRAFT";
const PUBLISH: &str = "PUBLISH_PRIVATE_STRATEGY_REVISION";
const OUTCOME: &str = "PRIVATE_STRATEGY_AUTHORING";
const LIMIT: usize = 256 * 1024;
type Result<T> = std::result::Result<T, Error>;

struct NativeCallback {
    registry: &'static NativeInstrumentRegistry,
    installed: Value,
}

pub(super) fn callback_factors(entry: &str) -> Result<&'static [&'static str]> {
    match entry {
        MOVING_AVERAGE_ENTRY => Ok(MovingAverageStrategy::FACTORS),
        SPOT_MINUTE_ENTRY => Ok(minute_round_trip::SpotRoundTrip::FACTORS),
        USDM_MINUTE_ENTRY => Ok(minute_round_trip::UsdmDayLong::FACTORS),
        _ => Err(Error::Invalid),
    }
}

// The capability probe runs while describing the loaded image. Only the
// caller that inspected that image supplies its digest, never a work request.
pub(crate) fn registry_for_executable(
    executable: &str,
) -> Result<&'static NativeInstrumentRegistry> {
    static REGISTRY: OnceLock<Result<(String, &'static NativeInstrumentRegistry)>> =
        OnceLock::new();
    // 安装只绑定映像和作者入口。执行能力、准备和签发仍须逐项通过对应契约。
    static ENTRIES: [NativeInstrumentEntry; 3] = [
        NativeInstrumentEntry::of::<MovingAverageStrategy>(),
        NativeInstrumentEntry::of::<minute_round_trip::SpotRoundTrip>(),
        NativeInstrumentEntry::of::<minute_round_trip::UsdmDayLong>(),
    ];
    let (pinned, registry) = REGISTRY
        .get_or_init(|| {
            let registry = NativeInstrumentRegistry::install(executable, &ENTRIES)
                .map_err(|_| Error::Corrupt)?;
            Ok((executable.to_owned(), registry))
        })
        .as_ref()
        .map_err(|error| *error)?;
    if pinned != executable {
        return Err(Error::Conflict);
    }
    Ok(*registry)
}

fn callback_descriptor(installed: &Value, entry: &str, manifest: &[u8]) -> Result<Value> {
    Ok(json!({
        "schema_version":2,"interface_version":CALLBACK_WIT_VERSION,
        "entry_point":entry,
        "executable_sha256":pin(&installed["loaded_image"]["artifact_sha256"])?,
        "catalog_generation_fingerprint":pin(&installed["catalog"]["catalog_generation_fingerprint"])?,
        "artifact_sha256":sha256_hex(manifest),
    }))
}

fn native_callback() -> Result<&'static NativeCallback> {
    static NATIVE: OnceLock<Result<NativeCallback>> = OnceLock::new();
    if let Some(captured) = NATIVE.get() {
        return captured.as_ref().map_err(|error| *error);
    }
    let installed = describe_native_runtime()?;
    NATIVE
        .get_or_init(|| {
            let executable = pin(&installed["loaded_image"]["artifact_sha256"])?;
            let registry = registry_for_executable(executable)?;
            Ok(NativeCallback {
                registry,
                installed,
            })
        })
        .as_ref()
        .map_err(|error| *error)
}

pub(super) fn describe_callback() -> Result<Value> {
    describe_entry(MOVING_AVERAGE_ENTRY)
}

pub(super) fn describe_entry(entry: &str) -> Result<Value> {
    callback_factors(entry)?;
    let native = native_callback()?;
    let manifest = native
        .registry
        .artifact_manifest(entry)
        .map_err(|_| Error::Corrupt)?;
    callback_descriptor(&native.installed, entry, &manifest)
}

pub(super) fn factor_error(error: FactorConfirmationError) -> Error {
    match error {
        FactorConfirmationError::Denied => Error::Denied,
        FactorConfirmationError::MissingEvidence => Error::MissingEvidence,
        FactorConfirmationError::Corrupt => Error::Corrupt,
        FactorConfirmationError::Conflict => Error::Conflict,
        _ => Error::Unavailable,
    }
}

struct VerifiedFactor {
    record: Value,
    ready: ReadyFactorBinding,
    plan: PreparedBuild,
}

fn build_error(error: BuildError) -> Error {
    match error {
        BuildError::Denied => Error::Denied,
        BuildError::Unavailable | BuildError::OutcomeUnknown => Error::Unavailable,
        BuildError::Corrupt => Error::Corrupt,
        _ => Error::MissingEvidence,
    }
}

async fn verify_callback(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    callback: &Value,
) -> Result<()> {
    let descriptor = describe_entry(text(&callback["entry_point"])?)?;
    verify_published_factors(
        tx,
        subject,
        callback,
        &descriptor,
        Some(native_callback()?.registry),
    )
    .await?;
    Ok(())
}

async fn verify_published_factors(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    callback: &Value,
    descriptor: &Value,
    loaded: Option<&NativeInstrumentRegistry>,
) -> Result<BTreeMap<String, VerifiedFactor>> {
    exact_fields(
        callback,
        &[
            "schema_version",
            "interface_version",
            "entry_point",
            "executable_sha256",
            "catalog_generation_fingerprint",
            "definition",
            "factor_publications",
        ],
    )?;
    for field in [
        "schema_version",
        "interface_version",
        "entry_point",
        "executable_sha256",
        "catalog_generation_fingerprint",
    ] {
        if callback[field] != descriptor[field] {
            return Err(Error::Conflict);
        }
    }
    let entry = text(&callback["entry_point"])?;
    let aliases = callback_factors(entry)?;
    let definition =
        StrategyDefinition::from_record(&callback["definition"]).map_err(|_| Error::Invalid)?;
    let factors = definition.factors().clone();
    let params = definition.params();
    let minute_mean = entry == MOVING_AVERAGE_ENTRY && params.len() == 3;
    if entry == MOVING_AVERAGE_ENTRY {
        minute::mean_parameters(&definition, params.len() != 1)?;
    } else {
        minute::signals(entry, &definition)?;
    }
    if let Some(registry) = loaded {
        registry
            .load(entry, definition)
            .map_err(|_| Error::Conflict)?;
    }
    let image = pin(&descriptor["executable_sha256"])?;
    let publications = &callback["factor_publications"];
    exact_fields(publications, aliases)?;
    if loaded.is_some() && executable_fingerprint().map_err(build_error)? != image {
        return Err(Error::Conflict);
    }
    // Keep the immutable authoring commands in the strategy owner's transaction.
    // READY still requires its own login and read snapshot.
    let settings = PostgresSettings::from_env().map_err(|_| Error::Unavailable)?;
    let mut plans = BTreeMap::new();
    let mut records = BTreeMap::new();
    for (alias, binding) in factors {
        let source = &publications[&alias];
        exact_fields(
            source,
            &[
                "factor_id",
                "confirmation_command_id",
                "publication_command_id",
                "parameters",
            ],
        )?;
        if entry != MOVING_AVERAGE_ENTRY {
            exact_fields(&source["parameters"], &[])?;
        }
        let published = load_confirmed_publication(
            tx,
            subject,
            &command(&source["confirmation_command_id"])?,
            &command(&source["publication_command_id"])?,
        )
        .await
        .map_err(factor_error)?;
        if source["factor_id"] != published.factor_id()
            || binding.revision != published.revision_fingerprint()
        {
            return Err(Error::Conflict);
        }
        let plan = PreparedBuild::new(
            image,
            &published,
            published.source_text(),
            &parse_parameters(&source["parameters"])?,
        )
        .map_err(build_error)?;
        let record = factor_record(
            &alias,
            &published,
            &plan,
            &source["parameters"],
            minute_mean,
        )?;
        if binding.expression_sha256 != plan.binding().expression_sha256() {
            return Err(Error::Conflict);
        }
        if entry != MOVING_AVERAGE_ENTRY {
            minute::validate_close(&plan)?;
        } else if !crate::factor_build::is_close_mean(plan.expression())
            || (!minute_mean && plan.expression().minimum_observations() > 4)
        {
            return Err(Error::Conflict);
        }
        records.insert(alias.clone(), record);
        plans.insert(alias, plan);
    }
    if entry == MOVING_AVERAGE_ENTRY
        && (plans
            .get("fast")
            .ok_or(Error::Invalid)?
            .expression()
            .minimum_observations()
            >= plans
                .get("slow")
                .ok_or(Error::Invalid)?
                .expression()
                .minimum_observations())
    {
        return Err(Error::Conflict);
    }
    read_ready_factors(&settings, plans)
        .await
        .map_err(build_error)?
        .into_iter()
        .map(|(alias, (ready, plan))| {
            if ready.builder_artifact() != image || ready.primitive_artifact() != image {
                return Err(Error::Conflict);
            }
            let record = records.remove(&alias).ok_or(Error::Corrupt)?;
            Ok((
                alias,
                VerifiedFactor {
                    ready,
                    plan,
                    record,
                },
            ))
        })
        .collect()
}

/// 由已核对的发布原件生成执行输入，按 Worker 的装载规则核对同一绑定。
fn factor_record(
    alias: &str,
    published: &crate::factor_confirmation::PublishedFactor,
    plan: &PreparedBuild,
    parameters: &Value,
    minute_mean: bool,
) -> Result<Value> {
    let mut record = json!({"revision":published.revision_fingerprint(),
        "expression":plan.expression().canonical()});
    if minute_mean && plan.bound_asset {
        record["asset"] = json!({"name":published.asset_name(),"source":published.source_text(),
            "parameters":parameters});
    }
    let frozen = minute::frozen_factor(alias, &record)?;
    if frozen.revision != plan.binding().revision_fingerprint()
        || frozen.expression.expr().fingerprint() != plan.expression().fingerprint()
        || frozen.expression_sha256() != plan.binding().expression_sha256()
    {
        return Err(Error::Conflict);
    }
    Ok(record)
}

fn command(value: &Value) -> Result<CommandId> {
    CommandId::parse(text(value)?)
}

pub(super) fn strategy_id(value: &Value) -> Result<&str> {
    let id = text(value)?;
    let name = id.strip_prefix("private.strategy.").ok_or(Error::Invalid)?;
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

fn validate_request(kind: &str, request: &Value) -> Result<()> {
    let fields: &[&str] = if kind == SAVE {
        &[
            "command_id",
            "strategy_id",
            "expected_revision_fingerprint",
            "expected_draft_fingerprint",
            "callback",
        ]
    } else {
        &[
            "command_id",
            "strategy_id",
            "save_command_id",
            "draft_fingerprint",
        ]
    };
    exact_fields(request, fields)?;
    command(&request["command_id"])?;
    strategy_id(&request["strategy_id"])?;
    if kind == SAVE {
        for field in [
            "expected_revision_fingerprint",
            "expected_draft_fingerprint",
        ] {
            if !request[field].is_null() {
                pin(&request[field])?;
            }
        }
    } else {
        command(&request["save_command_id"])?;
        if request["command_id"] == request["save_command_id"] {
            return Err(Error::Invalid);
        }
        pin(&request["draft_fingerprint"])?;
    }
    Ok(())
}

fn intent(subject: &AuthenticatedSubject, kind: &str, request: &Value) -> Result<String> {
    Ok(canonical(
        &json!({"contract":"ONLYALPHA_PRIVATE_CALLBACK_AUTHORING_INTENT_V2",
        "owner":subject.id(),"kind":kind,"input":request}),
    )?
    .1)
}

fn draft(subject: &AuthenticatedSubject, request: &Value) -> Value {
    json!({"schema_version":2,"contract":"ONLYALPHA_PRIVATE_CALLBACK_DRAFT_V2",
        "strategy_id":request["strategy_id"],"owner":subject.id(),"save_command_id":request["command_id"],
        "base_revision_fingerprint":request["expected_revision_fingerprint"],"callback":request["callback"]})
}

fn revision(draft: &Value, digest: &str) -> Value {
    json!({"schema_version":2,"contract":"ONLYALPHA_PRIVATE_CALLBACK_REVISION_V2",
        "strategy_id":draft["strategy_id"],"owner":draft["owner"],"save_command_id":draft["save_command_id"],
        "parent_revision_fingerprint":draft["base_revision_fingerprint"],"draft_fingerprint":digest,
        "callback":draft["callback"]})
}

fn decode(raw: &str) -> Result<Value> {
    parse_record(raw.as_bytes(), LIMIT).map_err(|_| Error::Corrupt)
}

// Project the independently joined original command, outcome and receipt.
async fn read_outcome(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    kind: &str,
    id: &CommandId,
) -> Result<Option<Value>> {
    let row = tx.query_opt("SELECT o.strategy_id,o.fingerprint,o.payload::text,o.schema_version,
        a.command_fingerprint,a.schema_version,r.outcome_id,r.schema_version,r.outcome_kind,
        r.accepted_at=(o.payload->>'accepted_at')::timestamptz,a.command_kind
        FROM public.private_strategy_authoring_outcome o
        LEFT JOIN public.product_command_admission a USING(command_id)
        LEFT JOIN public.product_command_receipt r USING(command_id,command_kind,command_fingerprint)
        WHERE o.owner=$1 AND o.command_id=$2::text::uuid", &[&subject.id(), &id.as_str()])
        .await.map_err(|_| Error::Unavailable)?;
    let Some(row) = row else { return Ok(None) };
    let record = decode(row.get(2))?;
    let request = &record["input"];
    validate_request(kind, request).map_err(|_| Error::Corrupt)?;
    exact_fields(
        &record,
        &[
            "schema_version",
            "contract",
            "owner",
            "kind",
            "input",
            "result",
            "accepted_at",
        ],
    )
    .map_err(|_| Error::Corrupt)?;
    if record["schema_version"] != 2
        || record["contract"] != "ONLYALPHA_PRIVATE_CALLBACK_AUTHORING_OUTCOME_V2"
        || record["owner"] != subject.id()
        || record["kind"] != kind
        || request["command_id"] != id.as_str()
        || request["strategy_id"] != row.get::<_, &str>(0)
        || row.get::<_, i32>(3) != 1
        || row.get::<_, Option<i16>>(5) != Some(1)
        || row.get::<_, Option<i16>>(7) != Some(1)
        || row.get::<_, Option<&str>>(8) != Some(OUTCOME)
        || row.get::<_, Option<bool>>(9) != Some(true)
        || row.get::<_, Option<&str>>(10) != Some(kind)
        || row.get::<_, Option<&str>>(4) != Some(intent(subject, kind, request)?.as_str())
        || row.get::<_, Option<&str>>(6) != Some(row.get::<_, &str>(1))
        || canonical(&record)?.1 != row.get::<_, &str>(1)
    {
        return Err(Error::Corrupt);
    }
    Ok(Some(record))
}

async fn finish(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    kind: &str,
    request: &Value,
    result: Value,
) -> Result<Value> {
    let at = stamp(tx).await?.0;
    let id = command(&request["command_id"])?;
    let intent = intent(subject, kind, request)?;
    let outcome = json!({"schema_version":2,"contract":"ONLYALPHA_PRIVATE_CALLBACK_AUTHORING_OUTCOME_V2",
        "owner":subject.id(),"kind":kind,"input":request,"result":result,"accepted_at":at});
    let (payload, hash) = canonical(&outcome)?;
    insert_command(tx, &id, kind, &intent).await?;
    tx.execute("INSERT INTO public.private_strategy_authoring_outcome
        (command_id,strategy_id,owner,fingerprint,payload,schema_version) VALUES($1::text::uuid,$2,$3,$4,$5::text::jsonb,1)",
        &[&id.as_str(), &strategy_id(&request["strategy_id"])?, &subject.id(), &hash, &payload])
        .await.map_err(|_| Error::Unavailable)?;
    insert_receipt(tx, &id, kind, &intent, OUTCOME, &hash, &at).await?;
    Ok(result)
}

async fn original_draft(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
    save: &CommandId,
) -> Result<(Value, String)> {
    let original = read_outcome(tx, subject, SAVE, save)
        .await?
        .ok_or(Error::Denied)?;
    let draft = draft(subject, &original["input"]);
    let digest = canonical(&draft)?.1;
    if draft["strategy_id"] != id
        || original["result"] != json!({"strategy_id":id,"draft_fingerprint":digest})
    {
        return Err(Error::Corrupt);
    }
    Ok((draft, digest))
}

async fn original_revision(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
    hash: &str,
) -> Result<Value> {
    // The owning publication, rather than a caller-supplied ID, selects the command.
    let row = tx.query_opt("SELECT v.payload::text,v.definition_fingerprint,v.parent_revision_fingerprint,v.schema_version,
            o.command_id::text FROM public.private_strategy_revision v JOIN public.private_strategy_authoring_outcome o
            ON o.strategy_id=v.strategy_id AND o.owner=$1 AND o.payload->'result'->>'revision_fingerprint'=v.revision_fingerprint
            WHERE v.strategy_id=$2 AND v.revision_fingerprint=$3", &[&subject.id(), &id, &hash])
        .await.map_err(|_| Error::Unavailable)?.ok_or(Error::Denied)?;
    let original = read_outcome(tx, subject, PUBLISH, &CommandId::parse(row.get(4))?)
        .await?
        .ok_or(Error::MissingEvidence)?;
    let req = &original["input"];
    let (draft, draft_hash) =
        original_draft(tx, subject, id, &command(&req["save_command_id"])?).await?;
    let expected = revision(&draft, &draft_hash);
    let def = StrategyDefinition::from_record(&expected["callback"]["definition"])
        .map_err(|_| Error::Corrupt)?;
    if req["draft_fingerprint"] != draft_hash
        || req["strategy_id"] != id
        || original["result"] != json!({"strategy_id":id,"revision_fingerprint":hash})
        || decode(row.get(0))? != expected
        || row.get::<_, &str>(1) != def.fingerprint()
        || row.get::<_, Option<&str>>(2) != expected["parent_revision_fingerprint"].as_str()
        || row.get::<_, i32>(3) != 1
        || canonical(&expected)?.1 != hash
    {
        return Err(Error::Corrupt);
    }
    Ok(expected)
}

pub(super) async fn verify_strategy_origin(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    origin: &Value,
    verify_native: bool,
) -> Result<Value> {
    let mut revision = original_revision(
        authority.sql(),
        subject,
        strategy_id(&origin["strategy_id"])?,
        pin(&origin["strategy_revision_fingerprint"])?,
    )
    .await?;
    if verify_native {
        verify_callback(authority.sql(), subject, &revision["callback"]).await?;
    }
    Ok(revision["callback"].take())
}

impl AdmissionService {
    pub(super) async fn strategy_operation(
        &self,
        subject: &AuthenticatedSubject,
        operation: &str,
        request: &Value,
    ) -> Result<Value> {
        let save = operation == "save_private_strategy_draft";
        let kind = if save { SAVE } else { PUBLISH };
        validate_request(kind, request)?;
        let id = strategy_id(&request["strategy_id"])?;
        let original_command = command(&request["command_id"])?;
        if operation == "observe_private_strategy_revision" {
            return AuthoritySession::connect(&self.settings)
                .await?
                .control_snapshot(async |authority| {
                    let tx = authority.sql();
                    let outcome = read_outcome(tx, subject, PUBLISH, &original_command)
                        .await?
                        .ok_or(Error::Denied)?;
                    if outcome["input"] != *request {
                        return Err(Error::Conflict);
                    }
                    let record = original_revision(
                        tx,
                        subject,
                        id,
                        pin(&outcome["result"]["revision_fingerprint"])?,
                    )
                    .await?;
                    RuntimeGenerations::open(&semantic_root()?, authority.semantic_store())?
                        .verify_current_image()?;
                    verify_callback(tx, subject, &record["callback"]).await?;
                    Ok(publication(record, &outcome["result"]))
                })
                .await;
        }
        RuntimeGenerations::open(&semantic_root()?, self.settings.semantic_store())?
            .verify_current_image()?;
        self.with_writer(async |session| {
            session
                .durable(async |authority| {
                    write_strategy(authority, subject, kind, id, &original_command, request).await
                })
                .await
        })
        .await
    }
}

fn publication(record: Value, result: &Value) -> Value {
    json!({"strategy_id":result["strategy_id"],"revision_fingerprint":result["revision_fingerprint"],
        "revision":record})
}

async fn write_strategy(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    kind: &str,
    id: &str,
    original_command: &CommandId,
    request: &Value,
) -> Result<Value> {
    let save = kind == SAVE;
    authority.lock_command(original_command).await?;
    let tx = authority.sql();
    if let Some(outcome) = read_outcome(tx, subject, kind, original_command).await? {
        if outcome["input"] != *request {
            return Err(Error::Conflict);
        }
        let callback = if save {
            original_draft(tx, subject, id, original_command).await?.0
        } else {
            original_revision(
                tx,
                subject,
                id,
                pin(&outcome["result"]["revision_fingerprint"])?,
            )
            .await?
        };
        verify_callback(tx, subject, &callback["callback"]).await?;
        return Ok(if save {
            outcome["result"].clone()
        } else {
            publication(callback, &outcome["result"])
        });
    }
    tx.query_one("SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.private-strategy:' || $1::text,0))", &[&id])
                .await.map_err(|_| Error::Unavailable)?;
    let state = tx.query_opt("SELECT a.current_revision_fingerprint,a.schema_version,d.payload::text,
                d.base_revision_fingerprint,d.schema_version FROM public.private_strategy_asset a
                LEFT JOIN public.private_strategy_draft d USING(strategy_id) WHERE a.strategy_id=$1",
                &[&id]).await.map_err(|_| Error::Unavailable)?;
    let current: Option<String> = state.as_ref().and_then(|row| row.get(0));
    let prior = if let Some(row) = &state {
        let raw: Option<&str> = row.get(2);
        let stored = decode(raw.ok_or(Error::MissingEvidence)?)?;
        if stored["owner"] != subject.id() {
            return Err(Error::Denied);
        }
        let save_id = command(&stored["save_command_id"])?;
        let (original, digest) = original_draft(tx, subject, id, &save_id).await?;
        if stored != original
            || row.get::<_, i32>(1) != 1
            || row.get::<_, Option<i32>>(4) != Some(1)
            || row.get::<_, Option<&str>>(3) != stored["base_revision_fingerprint"].as_str()
        {
            return Err(Error::Corrupt);
        }
        if let Some(hash) = &current {
            original_revision(tx, subject, id, hash).await?;
        }
        Some((stored, digest))
    } else {
        None
    };
    if save {
        if request["expected_revision_fingerprint"] != json!(current)
            || request["expected_draft_fingerprint"] != json!(prior.as_ref().map(|(_, hash)| hash))
        {
            return Err(Error::Conflict);
        }
        verify_callback(tx, subject, &request["callback"]).await?;
        let (payload, hash) = canonical(&draft(subject, request))?;
        if state.is_none() {
            tx.execute("INSERT INTO public.private_strategy_asset(strategy_id,schema_version) VALUES($1,1)",
                        &[&id]).await.map_err(|_| Error::Unavailable)?;
        }
        tx.execute("INSERT INTO public.private_strategy_draft(strategy_id,base_revision_fingerprint,payload,schema_version)
                    VALUES($1,$2,$3::text::jsonb,1) ON CONFLICT(strategy_id) DO UPDATE
                    SET base_revision_fingerprint=EXCLUDED.base_revision_fingerprint,payload=EXCLUDED.payload",
                    &[&id,&current,&payload]).await.map_err(|_| Error::Unavailable)?;
        finish(
            tx,
            subject,
            SAVE,
            request,
            json!({"strategy_id":id,"draft_fingerprint":hash}),
        )
        .await
    } else {
        let (draft, digest) = prior.ok_or(Error::Denied)?;
        if request["save_command_id"] != draft["save_command_id"]
            || request["draft_fingerprint"] != digest
            || draft["base_revision_fingerprint"] != json!(current)
        {
            return Err(Error::Conflict);
        }
        verify_callback(tx, subject, &draft["callback"]).await?;
        let record = revision(&draft, &digest);
        let (payload, hash) = canonical(&record)?;
        let definition = StrategyDefinition::from_record(&record["callback"]["definition"])
            .map_err(|_| Error::Corrupt)?;
        tx.execute("INSERT INTO public.private_strategy_revision
                    (strategy_id,revision_fingerprint,parent_revision_fingerprint,definition_fingerprint,payload,schema_version)
                    VALUES($1,$2,$3,$4,$5::text::jsonb,1)", &[&id,&hash,&current,&definition.fingerprint(),&payload])
                    .await.map_err(|_| Error::Unavailable)?;
        tx.execute("UPDATE public.private_strategy_asset SET current_revision_fingerprint=$2 WHERE strategy_id=$1",
                    &[&id,&hash]).await.map_err(|_| Error::Unavailable)?;
        let result = finish(
            tx,
            subject,
            PUBLISH,
            request,
            json!({"strategy_id":id,"revision_fingerprint":hash}),
        )
        .await?;
        Ok(publication(record, &result))
    }
}
