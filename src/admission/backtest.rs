//! Original Backtest preparation and independent observation.

use onlyalpha_domain::{base::OnlyDomainModel, identifiers::OnlyInstrumentId};
use onlyalpha_json::{Value, json};

use super::{
    AdmissionError as Error, AdmissionService, AuthenticatedSubject, CommandId, RunCommandKind,
    operator::exact_fields,
};
use super::{research::semantic_root, strategy};
use crate::{
    market_source::{authorize_backtest_source, check_backtest_source_access},
    runtime_generation::{RuntimeGenerations, require_issued},
    storage::{
        AuthoritySession, AuthorityTransaction, backtest_run_id, canonical,
        preparation_identity_taken, prepare_original, read_backtest_preparation_by_id, stamp,
    },
};

mod confirm;
mod manual;
mod preparation;
use crate::research_novelty::NoveltyAuthority;
use crate::storage::{
    OriginalPreparation, admission_receipt, insert_command, insert_receipt, read_preparation_record,
};
use crate::worker::spot;
pub(crate) use confirm::{backtest_receipt, verify_backtest_candidate};
pub(crate) use manual::verify_manual_decision;
pub(super) use preparation::Supervisors;
use tokio_postgres::Transaction;
const KIND: RunCommandKind = RunCommandKind::Backtest;

fn digest(value: &Value) -> Result<String> {
    Ok(canonical(value)?.1)
}

pub(crate) fn execution_axis_rule() -> Result<String> {
    digest(&json!({
        "contract":"ONLYALPHA_EXECUTION_FACT_AXIS_V1","partition":"SINGLE_INSTRUMENT",
        "order":"CONTIGUOUS_FROM_ONE","identity":["sequence","family","body_sha256"],
    }))
}

/// 当前现货回放区间全部属于样本。因子算子预热期间仍有真实的收盘净值点。
/// 收盘轴与 Runtime 的十进制纳秒字符串逐点对应，成交及拒绝数量必须等执行后核对。
pub(crate) fn result_plan(source: &Value) -> Result<Value> {
    let (start, end) = preparation::sample_window(source)?;
    let mut axis = Vec::new();
    let mut open = start;
    while open < end {
        let close = open
            .checked_add(preparation::MINUTE_NS)
            .ok_or(Error::Invalid)?;
        axis.push(json!([open.to_string(), close.to_string()]));
        open = close;
    }
    let rows = axis.len();
    let fingerprint = digest(&Value::Array(axis))?;
    let mut members = Vec::with_capacity(4);
    for role in [
        "CAUSAL_EVIDENCE",
        "CLOSE_CURVE",
        "ECONOMIC_RESULT",
        "EXECUTION_FACTS",
    ] {
        let mut member = json!({
            "key":role.to_ascii_lowercase(),"kind":role,"schema":super::member_schema(role)?,
            "rows":1,"axis":null,
        });
        match role {
            "CLOSE_CURVE" => {
                member["rows"] = rows.into();
                member["axis"] = json!(fingerprint);
            }
            "EXECUTION_FACTS" => {
                member["rows"] = Value::Null;
                member["axis_rule"] = execution_axis_rule()?.into();
            }
            _ => {}
        }
        members.push(member);
    }
    Ok(json!({"kind":"BACKTEST","members":members}))
}

fn command(value: &Value) -> Result<CommandId> {
    CommandId::parse(text(value)?)
}
fn policy(namespace: &str) -> Result<Value> {
    Ok(NoveltyAuthority::manual_policy(
        &semantic_root()?,
        namespace,
    )?)
}
fn db(error: tokio_postgres::Error) -> Error {
    use tokio_postgres::error::SqlState;
    match error.code() {
        Some(&SqlState::UNIQUE_VIOLATION) => Error::Conflict,
        Some(&SqlState::INSUFFICIENT_PRIVILEGE) => Error::Denied,
        _ => Error::Unavailable,
    }
}
fn ensure(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::Corrupt) }
}

type Result<T> = std::result::Result<T, Error>;

/// Preparation evidence scoped to the authenticated subject and exact input.
#[derive(Debug, Eq, PartialEq)]
pub enum BacktestPreparationObservation {
    Accepted { receipt: Value },
    NoPreparationForSubject { observed_at_unix_ms: i64 },
    Unresolved,
}

impl AdmissionService {
    pub(crate) async fn prepare_backtest(
        &self,
        subject: &AuthenticatedSubject,
        preparation: CommandId,
        input: &Value,
    ) -> Result<Value> {
        let future = validate_input(input, &preparation)?;
        crate::runtime_generation::diagnostic::request(
            self.settings.semantic_store(),
            subject.id(),
            RunCommandKind::Backtest,
            preparation.as_str(),
            &future,
        )?;
        let namespace = self.settings.semantic_store();
        self.with_writer(async |session| {
            session.durable(async |authority| {
                authority.lock_commands([&preparation, &future]).await?;
                if crate::runtime_generation::diagnostic::ENABLED {
                    let generation = input["expected_active_generation"].as_str().ok_or(Error::Conflict)?;
                    crate::storage::attempt::check_scope(authority, generation).await?;
                }
                if !lock_subject_preparation(authority, subject, &preparation, &future, true).await? {
                    return Err(Error::Unavailable);
                }
                match Self::original_backtest_receipt(authority, subject, &preparation, input).await {
                    Ok(receipt) => return Ok((receipt, None)),
                    Err(Error::Denied) => {}
                    Err(error) => return Err(error),
                }
                if input["origin"]["kind"] != "MANUAL_STRATEGY" {
                    return Err(Error::MissingEvidence);
                }
                strategy::verify_strategy_origin(authority, subject, &input["origin"], true).await?;
                authorize_backtest_source(authority, subject, &input["source"]).await?;
                if preparation_identity_taken(authority.sql(), RunCommandKind::Backtest, &preparation, &future).await? {
                    return Err(Error::Denied);
                }
                let runtime = RuntimeGenerations::open(&semantic_root()?, namespace)?;
                let hold = runtime.hold_backtest_release(pin(&input["release_manifest_fingerprint"])?,
                    input["expected_active_generation"].as_str().ok_or(Error::Conflict)?)?;
                require_issued(authority, hold.manifest()).await?;
                let version = input["schema_version"].as_u64().ok_or(Error::Invalid)?;
                if version == 3 && hold.manifest()["market_rule"]["instrument"] != input["source"]["instrument_id"] {
                    return Err(Error::Conflict);
                }
                let accepted = json!({
                    "schema_version":version,
                    "contract":format!("ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V{version}"),
                    "semantic_store_id":namespace, "command_id":preparation.as_str(),
                    "owner":subject.id(), "input":input, "runtime_work_id":backtest_run_id(&future),
                    "accepted_at":stamp(authority.sql()).await?.0,
                });
                prepare_original(authority.sql(), subject, &preparation, RunCommandKind::Backtest,
                    &accepted, None).await?;
                let receipt = Self::original_backtest_receipt(authority, subject, &preparation, input).await?;
                hold.verify()?;
                Ok((receipt, Some(hold)))
            }).await.map(|(receipt, _hold)| receipt)
        }).await
    }

    pub(crate) async fn read_accepted_backtest_input(
        authority: &AuthorityTransaction<'_, '_>,
        subject: &AuthenticatedSubject,
        preparation: &CommandId,
        input: &Value,
    ) -> Result<()> {
        Self::original_backtest_receipt(authority, subject, preparation, input)
            .await
            .map(|_| ())
    }

    async fn original_backtest_receipt(
        authority: &AuthorityTransaction<'_, '_>,
        subject: &AuthenticatedSubject,
        preparation: &CommandId,
        input: &Value,
    ) -> Result<Value> {
        let row = read_backtest_preparation_by_id(
            authority.sql(),
            subject,
            authority.semantic_store(),
            preparation,
            input,
        )
        .await?;
        if row.accepted["input"] != *input {
            return Err(Error::Conflict);
        }
        preparation_receipt(preparation, &row.accepted)
    }

    /// Observe the original preparation command on an independent connection.
    /// The future command's Run observation cannot establish this receipt.
    pub async fn observe_backtest_preparation(
        &self,
        subject: &AuthenticatedSubject,
        preparation: &CommandId,
        input: &Value,
    ) -> Result<BacktestPreparationObservation> {
        use BacktestPreparationObservation as Observation;

        let future = validate_input(input, preparation)?;
        let mut session = AuthoritySession::connect(&self.settings).await?;
        session
            .observe(async |authority| {
                let locked =
                    lock_subject_preparation(authority, subject, preparation, &future, false)
                        .await?;
                match Self::original_backtest_receipt(authority, subject, preparation, input).await
                {
                    Ok(receipt) if locked => return Ok(Observation::Accepted { receipt }),
                    Ok(_) => return Ok(Observation::Unresolved),
                    Err(Error::Denied) if input["origin"]["kind"] == "MANUAL_STRATEGY" => {}
                    Err(error) => return Err(error),
                }
                // Only an authenticated owner with the exact source grant may use
                // an empty preparation lookup, including observations of a busy ID.
                strategy::verify_strategy_origin(authority, subject, &input["origin"], false)
                    .await?;
                check_backtest_source_access(authority, subject, &input["source"]).await?;
                if !locked {
                    return Ok(Observation::Unresolved);
                }
                require_available_for_subject(authority, subject, preparation, &future).await?;
                Ok(Observation::NoPreparationForSubject {
                    observed_at_unix_ms: stamp(authority.sql()).await?.1,
                })
            })
            .await
    }
}

async fn lock_subject_preparation(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    preparation: &CommandId,
    future: &CommandId,
    wait: bool,
) -> Result<bool> {
    let mut commands = [preparation.as_str(), future.as_str()];
    commands.sort_unstable();
    for command in commands {
        let locked: bool = authority.sql().query_one(
            "SELECT CASE WHEN $4::boolean THEN (SELECT true FROM pg_advisory_xact_lock(lock_key))
                         ELSE pg_try_advisory_xact_lock(lock_key) END
             FROM (SELECT hashtextextended(jsonb_build_array('onlyalpha.backtest-preparation-observation',
                       $1::text, $2::text, $3::text)::text, 0) AS lock_key) key",
            &[&authority.semantic_store(), &subject.id(), &command, &wait],
        ).await.map_err(|_| Error::Unavailable)?.get(0);
        if !locked {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn require_available_for_subject(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    preparation: &CommandId,
    future: &CommandId,
) -> Result<()> {
    let reserved: bool = authority
        .sql()
        .query_one(
            "SELECT EXISTS (SELECT FROM public.research_preparation
         WHERE owner=$1 AND (command_id IN ($2::text::uuid, $3::text::uuid)
             OR COALESCE(accepted_payload::jsonb->'input'->>'research_command_id',
                         accepted_payload::jsonb->'input'->>'backtest_command_id') IN ($2, $3)))",
            &[&subject.id(), &preparation.as_str(), &future.as_str()],
        )
        .await
        .map_err(|_| Error::Unavailable)?
        .get(0);
    if reserved {
        return Err(Error::Denied);
    }
    Ok(())
}

fn preparation_receipt(preparation: &CommandId, accepted: &Value) -> Result<Value> {
    let future = validate_input(&accepted["input"], preparation).map_err(|_| Error::Corrupt)?;
    let run = backtest_run_id(&future);
    if accepted["runtime_work_id"] != run {
        return Err(Error::Corrupt);
    }
    let (_, fingerprint) = canonical(accepted)?;
    Ok(json!({
        "command_id": preparation.as_str(),
        "accepted_fingerprint": fingerprint,
        "runtime_work_id": run,
        "accepted_at": accepted["accepted_at"],
    }))
}

pub(crate) fn validate_input(input: &Value, preparation: &CommandId) -> Result<CommandId> {
    exact_fields(
        input,
        &[
            "schema_version",
            "profile",
            "origin",
            "source",
            "release_manifest_fingerprint",
            "expected_active_generation",
            "initialize_fresh_runtime",
            "backtest_command_id",
        ],
    )?;
    let command = CommandId::parse(text(&input["backtest_command_id"])?)?;
    let version = input["schema_version"].as_u64().ok_or(Error::Invalid)?;
    if !matches!(version, 2 | 3)
        || input["profile"] != "BTC_SPOT_NEXT_OPEN_BACKTEST_V1"
        || input["initialize_fresh_runtime"] != false
        || &command == preparation
    {
        return Err(Error::Invalid);
    }
    pin(&input["release_manifest_fingerprint"])?;
    if !input["expected_active_generation"].is_null() {
        pin(&input["expected_active_generation"])?;
    }
    let origin = &input["origin"];
    match origin["kind"].as_str() {
        Some("MANUAL_STRATEGY") => {
            exact_fields(
                origin,
                &["kind", "strategy_id", "strategy_revision_fingerprint"],
            )?;
            strategy::strategy_id(&origin["strategy_id"])?;
            pin(&origin["strategy_revision_fingerprint"])?;
        }
        Some("FROZEN_STRATEGY") => {
            let fields = [
                "strategy_fingerprint",
                "freeze_relation_fingerprint",
                "qualification_decision_fingerprint",
                "promotion_fingerprint",
            ];
            exact_fields(
                origin,
                &["kind", fields[0], fields[1], fields[2], fields[3]],
            )?;
            for field in fields {
                pin(&origin[field])?;
            }
            pin(&input["expected_active_generation"])?;
        }
        _ => return Err(Error::Invalid),
    }
    let source = &input["source"];
    let mut fields = vec![
        "integration_id",
        "integration_revision_fingerprint",
        "expected_type_id",
        "source_id",
        "environment",
        "instrument_id",
    ];
    if version == 3 {
        fields.extend([
            "kind",
            "market_data_revision_fingerprint",
            "bar_semantic",
            "start_ns",
            "end_ns",
        ]);
        let start = source["start_ns"].as_i64().ok_or(Error::Invalid)?;
        let end = source["end_ns"].as_i64().ok_or(Error::Invalid)?;
        let semantic = onlyalpha_domain::market::OnlyBarSemantic::fixed_duration(1.into(), None)
            .map_err(|_| Error::Corrupt)?;
        if source["kind"] != "RECORDED_REVISION"
            || start >= end
            || start.rem_euclid(60_000_000_000) != 0
            || end.rem_euclid(60_000_000_000) != 0
            || source["bar_semantic"] != semantic.to_record()
        {
            return Err(Error::Invalid);
        }
        pin(&source["market_data_revision_fingerprint"])?;
    }
    exact_fields(source, &fields)?;
    let instrument = text(&source["instrument_id"])?;
    if (version == 2 && instrument != "BTCUSDT.BINANCE")
        || instrument
            .parse::<OnlyInstrumentId>()
            .map_err(|_| Error::Invalid)?
            .to_string()
            != instrument
    {
        return Err(Error::Invalid);
    }
    text(&source["expected_type_id"])?;
    CommandId::parse(text(&source["integration_id"])?)?;
    pin(&source["integration_revision_fingerprint"])?;
    text(&source["source_id"])?;
    text(&source["environment"])?;
    Ok(command)
}

pub(super) fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 512)
        .ok_or(Error::Invalid)
}

pub(super) fn pin(value: &Value) -> Result<&str> {
    let pin = text(value)?;
    if pin.len() != 64
        || !pin
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(Error::Invalid);
    }
    Ok(pin)
}
