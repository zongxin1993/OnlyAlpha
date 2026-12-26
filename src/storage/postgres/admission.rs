use onlyalpha_json::{Value, encode_record, json, parse_record};
use sha2::{Digest, Sha256};
use tokio_postgres::{Row, Transaction, types::FromSql};

use super::session::{AuthoritySession, AuthorityTransaction, StorageError};
use crate::{
    admission::{
        AdmissionError, AdmissionObservation, AuthenticatedSubject, CommandId, RunCommandKind,
    },
    research_novelty::{OriginalAdmission, verify_original_admission},
    storage::{PostgresSettings, sha256_hex, uuid4},
};

const PREPARATION_LIMIT: usize = 8 * 1024 * 1024;

const READ_PREPARATION: &str = "
    SELECT p.command_id::text, p.accepted_fingerprint,
           CASE WHEN octet_length(p.accepted_payload) <= $4 THEN p.accepted_payload END,
           a.command_fingerprint, a.schema_version, r.schema_version,
           r.accepted_at = (p.accepted_payload::jsonb->>'accepted_at')::timestamptz,
           p.state,
           CASE WHEN octet_length(p.outputs_payload) <= $4 THEN p.outputs_payload END,
           p.phase, p.revision,
           CASE WHEN octet_length(p.detail_payload) <= $4 THEN p.detail_payload END,
           a.command_kind, r.outcome_kind, r.outcome_id
    FROM public.research_preparation p
    LEFT JOIN public.product_command_admission a USING (command_id)
    LEFT JOIN public.product_command_receipt r USING (command_id, command_kind, command_fingerprint)
    WHERE p.owner = $2 AND p.preparation_kind = $3
      AND CASE WHEN $5::bool THEN p.command_id
               ELSE COALESCE(p.accepted_payload::jsonb->'input'->>'research_command_id',
                             p.accepted_payload::jsonb->'input'->>'backtest_command_id')::uuid
          END = $1::text::uuid";

struct PreparationContract {
    kind: &'static str,
    command: &'static str,
    intent: &'static str,
    accepted: &'static str,
    future_command: &'static str,
    schema_version: u64,
}

impl From<RunCommandKind> for PreparationContract {
    fn from(kind: RunCommandKind) -> Self {
        match kind {
            RunCommandKind::Research => Self {
                kind: "FACTOR_RESEARCH",
                command: "PREPARE_FACTOR_RESEARCH",
                intent: "ONLYALPHA_FACTOR_RESEARCH_PREPARATION_V1",
                accepted: "ONLYALPHA_ACCEPTED_RESEARCH_PREPARATION_V1",
                future_command: "research_command_id",
                schema_version: 1,
            },
            RunCommandKind::Backtest => Self {
                kind: "BACKTEST_PREPARATION",
                command: "PREPARE_BACKTEST",
                intent: "ONLYALPHA_BACKTEST_PREPARATION_V2",
                accepted: "ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V2",
                future_command: "backtest_command_id",
                schema_version: 2,
            },
        }
    }
}

impl PreparationContract {
    fn for_input(kind: RunCommandKind, input: &Value) -> Result<Self, AdmissionError> {
        let mut contract = Self::from(kind);
        if kind == RunCommandKind::Research && input.get("sampling").is_some() {
            contract.intent = "ONLYALPHA_FACTOR_RESEARCH_PREPARATION_V2";
        }
        if kind == RunCommandKind::Backtest {
            match input["schema_version"].as_u64() {
                Some(2) => {}
                Some(4) => {
                    contract.schema_version = 4;
                    contract.intent = "ONLYALPHA_BACKTEST_PREPARATION_V4";
                    contract.accepted = "ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V4";
                }
                Some(3) => {
                    contract.schema_version = 3;
                    contract.intent = "ONLYALPHA_BACKTEST_PREPARATION_V3";
                    contract.accepted = "ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V3";
                }
                _ => return Err(AdmissionError::Corrupt),
            }
        }
        Ok(contract)
    }

    fn intent_fingerprint(
        &self,
        subject: &AuthenticatedSubject,
        input: &Value,
    ) -> Result<String, AdmissionError> {
        let (_, fingerprint) = canonical(&json!({
            "contract": self.intent, "owner": subject.id(), "input": input,
        }))?;
        Ok(fingerprint)
    }
}

pub(crate) async fn observe_original_command(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    command: CommandId,
    kind: RunCommandKind,
) -> Result<AdmissionObservation, AdmissionError> {
    let mut session = AuthoritySession::connect(settings).await?;
    session
        .observe(async |authority| {
            let first = read_preparation_record(
                authority.sql(),
                subject,
                &settings.semantic_store,
                &command,
                kind,
            )
            .await?;
            let input = &first.accepted["input"];
            if subject.requires_source_check() {
                match kind {
                    RunCommandKind::Research
                        if !subject
                            .allows_research(input["source_revision_fingerprint"].as_str()) =>
                    {
                        return Err(AdmissionError::Denied);
                    }
                    RunCommandKind::Backtest => {
                        crate::market_source::references::check_run_source_access(
                            authority,
                            subject,
                            &input["source"],
                        )
                        .await?
                    }
                    _ => (),
                }
            }
            drop(first);
            if !authority.try_lock_command(&command).await? {
                return Ok(AdmissionObservation::Unresolved);
            }
            let original = read_preparation_record(
                authority.sql(),
                subject,
                &settings.semantic_store,
                &command,
                kind,
            )
            .await?;
            if let Some(receipt) = admission_receipt(
                authority,
                subject,
                &command,
                kind,
                &original.accepted,
                &original.outputs,
                None,
            )
            .await?
            {
                return Ok(AdmissionObservation::Accepted { receipt });
            }
            let (_, observed_at_unix_ms) = stamp(authority.sql()).await?;
            Ok(AdmissionObservation::NotAccepted {
                observed_at_unix_ms,
            })
        })
        .await
}

pub(crate) async fn read_preparation(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    namespace: &str,
    command: &CommandId,
    kind: RunCommandKind,
) -> Result<(String, Value, Value), AdmissionError> {
    let owner = read_preparation_record(tx, subject, namespace, command, kind).await?;
    if owner.cancellation.is_some() {
        return Err(AdmissionError::MissingEvidence);
    }
    Ok((owner.id, owner.accepted, owner.outputs))
}

pub(crate) struct OriginalPreparation {
    pub(crate) state: String,
    pub(crate) phase: String,
    pub(crate) revision: i64,
    pub(crate) id: String,
    pub(crate) accepted: Value,
    pub(crate) outputs: Value,
    pub(crate) cancellation: Option<Value>,
}

pub(crate) async fn read_preparation_record(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    namespace: &str,
    command: &CommandId,
    kind: RunCommandKind,
) -> Result<OriginalPreparation, AdmissionError> {
    read_preparation_record_by(tx, subject, namespace, command, kind, false).await
}

pub(crate) async fn read_research_preparation_by_id(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    namespace: &str,
    preparation: &CommandId,
) -> Result<OriginalPreparation, AdmissionError> {
    read_preparation_record_by(
        tx,
        subject,
        namespace,
        preparation,
        RunCommandKind::Research,
        true,
    )
    .await
}

pub(crate) async fn read_backtest_preparation_by_id(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    namespace: &str,
    command: &CommandId,
    input: &Value,
) -> Result<OriginalPreparation, AdmissionError> {
    let preparation = read_preparation_record_by(
        tx,
        subject,
        namespace,
        command,
        RunCommandKind::Backtest,
        true,
    )
    .await;
    if !matches!(preparation, Err(AdmissionError::Denied)) {
        return preparation;
    }

    // An exact intent proves this subject's command even if its preparation
    // relation is absent. A foreign subject's command has a different intent.
    let contract = PreparationContract::for_input(RunCommandKind::Backtest, input)?;
    let fingerprint = contract.intent_fingerprint(subject, input)?;
    let admitted: bool = tx
        .query_one(
            "SELECT EXISTS (SELECT FROM public.product_command_admission
              WHERE command_id=$1::text::uuid AND command_kind=$2 AND command_fingerprint=$3)",
            &[&command.as_str(), &contract.command, &fingerprint],
        )
        .await
        .map_err(|_| AdmissionError::Unavailable)?
        .get(0);
    Err(if admitted {
        AdmissionError::MissingEvidence
    } else {
        AdmissionError::Denied
    })
}

async fn read_preparation_record_by(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    namespace: &str,
    command: &CommandId,
    kind: RunCommandKind,
    by_preparation: bool,
) -> Result<OriginalPreparation, AdmissionError> {
    let contract = PreparationContract::from(kind);
    let row = tx
        .query_opt(
            READ_PREPARATION,
            &[
                &command.as_str(),
                &subject.id(),
                &contract.kind,
                &(PREPARATION_LIMIT as i32),
                &by_preparation,
            ],
        )
        .await
        .map_err(|_| AdmissionError::Unavailable)?
        .ok_or(AdmissionError::Denied)?;

    let preparation_id: &str = field(&row, 0)?;
    let document_text: &str = field(&row, 2)?;
    let document = parse_record(document_text.as_bytes(), PREPARATION_LIMIT)
        .map_err(|_| AdmissionError::Corrupt)?;
    let bytes = encode_record(&document, PREPARATION_LIMIT).map_err(|_| AdmissionError::Corrupt)?;
    let input = &document["input"];
    let contract = PreparationContract::for_input(kind, input)?;
    let future_command = input[contract.future_command]
        .as_str()
        .and_then(|value| CommandId::parse(value).ok())
        .ok_or(AdmissionError::Corrupt)?;
    if !uuid4(preparation_id)
        || preparation_id == future_command.as_str()
        || bytes != document_text.as_bytes()
        || sha256_hex(&bytes) != field::<&str>(&row, 1)?
        || document["schema_version"].as_u64() != Some(contract.schema_version)
        || document["contract"] != contract.accepted
        || document["command_id"] != preparation_id
        || document["owner"] != subject.id()
        || if by_preparation {
            preparation_id != command.as_str()
        } else {
            future_command != *command
        }
        || field::<Option<i16>>(&row, 4)? != Some(1)
        || field::<Option<i16>>(&row, 5)? != Some(1)
        || field::<Option<bool>>(&row, 6)? != Some(true)
        || field::<Option<&str>>(&row, 12)? != Some(contract.command)
        || field::<Option<&str>>(&row, 13)? != Some("RESEARCH_PREPARATION_OPERATION")
        || field::<Option<&str>>(&row, 14)? != Some(field::<&str>(&row, 1)?)
    {
        return Err(AdmissionError::Corrupt);
    }
    if contract.kind == "BACKTEST_PREPARATION"
        && (document.as_object().map(onlyalpha_json::Map::len) != Some(8)
            || document["semantic_store_id"] != namespace
            || document["runtime_work_id"] != backtest_run_id(&future_command)
            || crate::admission::validate_backtest_input(input, &CommandId::parse(preparation_id)?)
                .is_err())
    {
        return Err(AdmissionError::Corrupt);
    }
    if contract
        .intent_fingerprint(subject, input)
        .map_err(|_| AdmissionError::Corrupt)?
        != field::<&str>(&row, 3)?
    {
        return Err(AdmissionError::Corrupt);
    }
    let state = field::<&str>(&row, 7)?;
    let phase = field::<&str>(&row, 9)?;
    let revision = field::<i64>(&row, 10)?;
    if crate::runtime_generation::diagnostic::ENABLED
        && state == "READY"
        && (field::<&str>(&row, 11)? != "null"
            || (kind == RunCommandKind::Research
                && (phase != "INPUT_READY"
                    || revision != 2
                    || document.as_object().map(onlyalpha_json::Map::len) != Some(8))))
    {
        return Err(AdmissionError::Corrupt);
    }
    let outputs = match state {
        "READY" => exact_payload(&row, 8)?,
        "RUNNING" | "UNKNOWN" | "BLOCKED" | "INPUT_PENDING" | "CANCEL_REQUESTED" | "CANCELLED"
            if kind == RunCommandKind::Backtest && revision > 0 =>
        {
            exact_payload(&row, 8)?
        }
        "CANCELLED"
            if contract.kind == "FACTOR_RESEARCH" && phase == "CANCELLATION" && revision == 3 =>
        {
            exact_payload(&row, 8)?
        }
        "ACCEPTED"
            if phase == "ACCEPTED"
                && revision == 0
                && field::<&str>(&row, 8)? == "{}"
                && field::<&str>(&row, 11)? == "null" =>
        {
            Value::Null
        }
        _ => return Err(AdmissionError::MissingEvidence),
    };
    let cancellation = if state == "CANCELLED" {
        Some(exact_payload(&row, 11)?)
    } else {
        None
    };
    Ok(OriginalPreparation {
        state: state.into(),
        phase: phase.into(),
        revision,
        id: preparation_id.to_owned(),
        accepted: document,
        outputs,
        cancellation,
    })
}

fn exact_payload(row: &Row, index: usize) -> Result<Value, AdmissionError> {
    let original = field::<&str>(row, index)?;
    let value = parse_record(original.as_bytes(), PREPARATION_LIMIT)
        .map_err(|_| AdmissionError::Corrupt)?;
    if canonical(&value)?.0 != original {
        return Err(AdmissionError::Corrupt);
    }
    Ok(value)
}

pub(crate) fn backtest_run_id(command: &CommandId) -> String {
    derived_run_id("ONLYALPHA_NEXT_OPEN_BACKTEST_RUN_ID_V1", command)
}

pub(crate) fn research_run_id(command: &CommandId) -> String {
    derived_run_id("ONLYALPHA_NOVELTY_GATED_RESEARCH_RUN_ID_V4", command)
}

/// Check both identities after locking the preparation and future commands.
pub(crate) async fn preparation_identity_taken(
    tx: &Transaction<'_>,
    kind: RunCommandKind,
    preparation: &CommandId,
    future: &CommandId,
) -> Result<bool, AdmissionError> {
    let (run_table, run) = match kind {
        RunCommandKind::Research => ("research_run", research_run_id(future)),
        RunCommandKind::Backtest => ("backtest_run", backtest_run_id(future)),
    };
    let query = format!(
        "SELECT EXISTS (SELECT FROM public.product_command_admission WHERE command_id IN ($1::text::uuid,$2::text::uuid))
            OR EXISTS (SELECT FROM public.product_command_receipt WHERE command_id IN ($1::text::uuid,$2::text::uuid))
            OR EXISTS (SELECT FROM public.research_preparation WHERE command_id IN ($1::text::uuid,$2::text::uuid)
                OR COALESCE(accepted_payload::jsonb->'input'->>'research_command_id',
                            accepted_payload::jsonb->'input'->>'backtest_command_id')::uuid
                    IN ($1::text::uuid,$2::text::uuid))
            OR EXISTS (SELECT FROM public.{run_table} WHERE run_id=$3::text::uuid)"
    );
    let row = tx
        .query_one(&query, &[&preparation.as_str(), &future.as_str(), &run])
        .await
        .map_err(|_| AdmissionError::Unavailable)?;
    field(&row, 0)
}

fn derived_run_id(domain: &str, command: &CommandId) -> String {
    let mut digest = Sha256::new();
    digest.update(domain.as_bytes());
    digest.update(b"\x1f");
    digest.update(command.as_str().as_bytes());
    let mut bytes = digest.finalize();
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex: String = bytes[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

pub(crate) fn canonical(value: &Value) -> Result<(String, String), AdmissionError> {
    let bytes = encode_record(value, PREPARATION_LIMIT).map_err(|_| AdmissionError::Corrupt)?;
    let fingerprint = sha256_hex(&bytes);
    let payload = String::from_utf8(bytes).map_err(|_| AdmissionError::Corrupt)?;
    Ok((payload, fingerprint))
}

pub(crate) async fn stamp(tx: &Transaction<'_>) -> Result<(String, i64), AdmissionError> {
    let row = tx
        .query_one(
            "SELECT to_char(instant AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                floor(extract(epoch FROM instant) * 1000)::bigint
         FROM (SELECT clock_timestamp() AS instant) AS clock",
            &[],
        )
        .await
        .map_err(|_| AdmissionError::Unavailable)?;
    Ok((field(&row, 0)?, field(&row, 1)?))
}

pub(crate) async fn prepare_original(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    command: &CommandId,
    kind: RunCommandKind,
    document: &Value,
) -> Result<Value, AdmissionError> {
    let contract = PreparationContract::for_input(kind, &document["input"])?;
    let command_fp = contract.intent_fingerprint(subject, &document["input"])?;
    let (payload, fingerprint) = canonical(document)?;
    let at = document["accepted_at"]
        .as_str()
        .ok_or(AdmissionError::Corrupt)?;
    insert_command(tx, command, contract.command, &command_fp).await?;
    tx.execute(
        "INSERT INTO public.research_preparation
            (command_id,owner,accepted_fingerprint,accepted_payload,revision,state,phase,
             outputs_payload,detail_payload,preparation_kind)
         VALUES ($1::text::uuid,$2,$3,$4,0,'ACCEPTED','ACCEPTED','{}','null',$5)",
        &[
            &command.as_str(),
            &subject.id(),
            &fingerprint,
            &payload,
            &contract.kind,
        ],
    )
    .await
    .map_err(write_error)?;
    insert_receipt(
        tx,
        command,
        contract.command,
        &command_fp,
        "RESEARCH_PREPARATION_OPERATION",
        &fingerprint,
        at,
    )
    .await?;
    Ok(
        json!({"command_id": command.as_str(), "accepted_fingerprint":fingerprint, "accepted_at":at}),
    )
}

/// 调用方已锁定原命令、核实原预约和实际输入。两个后继状态在同一事务内生效。
pub(crate) async fn finish_research_preparation(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    command: &CommandId,
    outputs: &str,
) -> Result<(), AdmissionError> {
    let started = tx.execute(
        "UPDATE public.research_preparation SET revision=1,state='RUNNING',phase='FREEZING_INPUT'
         WHERE command_id=$1::text::uuid AND owner=$2 AND preparation_kind='FACTOR_RESEARCH'
           AND revision=0 AND state='ACCEPTED' AND phase='ACCEPTED' AND outputs_payload='{}'",
        &[&command.as_str(), &subject.id()],
    ).await.map_err(write_error)?;
    if started != 1 {
        return Err(AdmissionError::Conflict);
    }
    let updated = tx.execute(
        "UPDATE public.research_preparation SET revision=2,state='READY',phase='INPUT_READY',outputs_payload=$2
         WHERE command_id=$1::text::uuid AND owner=$3 AND preparation_kind='FACTOR_RESEARCH'
           AND revision=1 AND state='RUNNING' AND phase='FREEZING_INPUT'",
        &[&command.as_str(), &outputs, &subject.id()],
    ).await.map_err(write_error)?;
    if updated != 1 {
        return Err(AdmissionError::Conflict);
    }
    Ok(())
}

pub(crate) async fn insert_command(
    tx: &Transaction<'_>,
    command: &CommandId,
    kind: &str,
    fingerprint: &str,
) -> Result<(), AdmissionError> {
    lock_product_command(tx, command).await?;
    if tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM public.research_preparation
                WHERE COALESCE(accepted_payload::jsonb->'input'->>'research_command_id',
                               accepted_payload::jsonb->'input'->>'backtest_command_id')::uuid = $1::text::uuid)",
            &[&command.as_str()],
        )
        .await
        .map_err(|_| AdmissionError::Unavailable)?
        .get::<_, bool>(0)
    {
        return Err(AdmissionError::Conflict);
    }
    tx.execute(
        "INSERT INTO public.product_command_admission VALUES ($1::text::uuid,$2,$3,1)",
        &[&command.as_str(), &kind, &fingerprint],
    )
    .await
    .map_err(write_error)?;
    Ok(())
}

/// Only the original owner can consume the locked research reservation once
/// the exact preparation and its frozen inputs have been rechecked.
pub(crate) async fn consume_research_reservation(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    preparation: &CommandId,
    command: &CommandId,
    fingerprint: &str,
) -> Result<(), AdmissionError> {
    lock_product_command(tx, command).await?;
    let inserted = tx.execute(
        "INSERT INTO public.product_command_admission(command_id,command_kind,command_fingerprint,schema_version)
         SELECT $1::text::uuid,'CREATE_RESEARCH_RUN',$2,1 FROM public.research_preparation p
          WHERE p.command_id=$3::text::uuid AND p.owner=$4 AND p.preparation_kind='FACTOR_RESEARCH'
            AND p.state='READY' AND p.phase='INPUT_READY' AND p.revision=2
            AND p.accepted_payload::jsonb->'input'->>'research_command_id'=$1",
        &[&command.as_str(), &fingerprint, &preparation.as_str(), &subject.id()],
    ).await.map_err(write_error)?;
    if inserted != 1 {
        return Err(AdmissionError::Conflict);
    }
    Ok(())
}

/// The future command is reserved at acceptance. Only the confirming owner
/// can consume it, while holding that exact preparation and command lock.
pub(crate) async fn consume_backtest_reservation(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    preparation: &CommandId,
    command: &CommandId,
    ready: &str,
    fingerprint: &str,
) -> Result<(), AdmissionError> {
    lock_product_command(tx, command).await?;
    if tx.execute(
        "INSERT INTO public.product_command_admission(command_id,command_kind,command_fingerprint,schema_version)
         SELECT $1::text::uuid,'CREATE_BACKTEST_RUN',$2,1 FROM public.research_preparation p
          WHERE p.command_id=$3::text::uuid AND p.owner=$4 AND p.preparation_kind='BACKTEST_PREPARATION'
            AND p.state='RUNNING' AND p.phase='CONFIRMING'
            AND p.accepted_payload::jsonb->'input'->>'backtest_command_id'=$1
            AND p.accepted_payload::jsonb->>'runtime_work_id'=$5
            AND p.outputs_payload::jsonb->>'preparation_fingerprint'=$6
            AND NOT (p.outputs_payload::jsonb ?| ARRAY['confirmation','cancel_request','cancellation'])",
        &[&command.as_str(),&fingerprint,&preparation.as_str(),&subject.id(),&backtest_run_id(command),&ready]
    ).await.map_err(write_error)?!=1 {return Err(AdmissionError::Conflict)}
    Ok(())
}

pub(super) async fn lock_product_command(
    tx: &Transaction<'_>,
    command: &CommandId,
) -> Result<(), StorageError> {
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.product-command:' || $1::text, 0))",
        &[&command.as_str()],
    )
    .await
    .map_err(|_| StorageError::Unavailable)?;
    Ok(())
}

pub(crate) async fn insert_receipt(
    tx: &Transaction<'_>,
    command: &CommandId,
    kind: &str,
    fingerprint: &str,
    outcome_kind: &str,
    outcome_id: &str,
    at: &str,
) -> Result<(), AdmissionError> {
    tx.execute(
        "INSERT INTO public.product_command_receipt
         (command_id,command_kind,command_fingerprint,outcome_kind,outcome_id,accepted_at,schema_version)
         VALUES ($1::text::uuid,$2,$3,$4,$5,$6::text::timestamptz,1)",
        &[&command.as_str(), &kind, &fingerprint, &outcome_kind, &outcome_id, &at],
    ).await.map_err(write_error)?;
    Ok(())
}

pub(crate) async fn admission_receipt(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    command: &CommandId,
    kind: RunCommandKind,
    preparation: &Value,
    preparation_outputs: &Value,
    expected: Option<&str>,
) -> Result<Option<Value>, AdmissionError> {
    let tx = authority.sql();
    let id = command.as_str();
    let run = match kind {
        RunCommandKind::Research => research_run_id(command),
        RunCommandKind::Backtest => backtest_run_id(command),
    };
    let row = tx.query_opt(
        "SELECT a.command_kind,a.command_fingerprint,a.schema_version,c.schema_version,c.outcome_kind,
                c.outcome_id,to_char(c.accepted_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM public.product_command_admission a LEFT JOIN public.product_command_receipt c
           USING (command_id,command_kind,command_fingerprint) WHERE a.command_id=$1::text::uuid",
         &[&id],
    ).await.map_err(|_| AdmissionError::Unavailable)?;
    let Some(row) = row else {
        let orphan = tx.query_one(
            "SELECT EXISTS (SELECT FROM public.research_run WHERE run_id=$1::text::uuid)
                  OR EXISTS (SELECT FROM public.research_factor_study_authorization WHERE command_id=$2::text::uuid)
                  OR EXISTS (SELECT FROM public.research_novelty_admission WHERE command_id=$2::text::uuid)
                  OR EXISTS (SELECT FROM public.product_command_receipt WHERE command_id=$2::text::uuid)
                  OR EXISTS (SELECT FROM public.backtest_run WHERE run_id=$3::text::uuid)",
             &[&research_run_id(command), &id, &backtest_run_id(command)],
        ).await.map_err(|_| AdmissionError::Unavailable)?;
        return if field::<bool>(&orphan, 0)?
            || (kind == RunCommandKind::Backtest
                && preparation_outputs.get("confirmation").is_some())
        {
            Err(AdmissionError::Corrupt)
        } else {
            Ok(None)
        };
    };
    let stored_fingerprint = field::<&str>(&row, 1)?;
    if expected.is_some_and(|expected| expected != stored_fingerprint) {
        return Err(AdmissionError::Conflict);
    }
    let (command_kind, outcome_kind) = match kind {
        RunCommandKind::Research => ("CREATE_RESEARCH_RUN", "RESEARCH_RUN"),
        RunCommandKind::Backtest => ("CREATE_BACKTEST_RUN", "BACKTEST_RUN"),
    };
    if field::<&str>(&row, 0)? != command_kind {
        return Err(AdmissionError::Conflict);
    }
    if field::<i16>(&row, 2)? != 1
        || field::<Option<i16>>(&row, 3)? != Some(1)
        || field::<&str>(&row, 4)? != outcome_kind
        || field::<&str>(&row, 5)? != run
    {
        return Err(AdmissionError::Corrupt);
    }
    if kind == RunCommandKind::Backtest {
        return crate::admission::backtest_receipt(
            authority,
            subject,
            command,
            preparation,
            preparation_outputs,
            stored_fingerprint,
            field(&row, 6)?,
        )
        .await
        .map(Some);
    }
    let at = field::<&str>(&row, 6)?;
    let relation = tx.query_opt(
        "SELECT r.specification_fingerprint,
                CASE WHEN octet_length(r.specification_payload) <= $4 THEN r.specification_payload END,
                r.admission_resolution_fingerprint, a.fingerprint,
                CASE WHEN octet_length(a.payload) <= $4 THEN a.payload END,
                n.admission_fingerprint, n.command_fingerprint, n.runtime_work_id,
                r.queued_at=$2::text::timestamptz,r.specification_schema_version
         FROM public.research_run r JOIN public.research_factor_study_authorization a USING (run_id)
         JOIN public.research_novelty_admission n USING (run_id, command_id)
         WHERE r.run_id=$1::text::uuid AND a.command_id=$3::text::uuid",
        &[&run, &at, &id, &(PREPARATION_LIMIT as i32)],
    ).await.map_err(|_| AdmissionError::Unavailable)?.ok_or(AdmissionError::MissingEvidence)?;
    let spec = exact_record(field(&relation, 1)?, field(&relation, 0)?)?;
    let authorization = exact_record(field(&relation, 4)?, field(&relation, 3)?)?;
    let mut prepared = authorization["prepared_inputs"].clone();
    let pinned_binding = prepared
        .as_object_mut()
        .ok_or(AdmissionError::Corrupt)?
        .remove("frozen_binding")
        .ok_or(AdmissionError::Corrupt)?;
    // A retained input-only receipt is still observable. It confers no execution rights.
    let contract = match spec["study"]["schema_version"].as_u64() {
        Some(1) if preparation["input"].get("sampling").is_none() => {
            "ONLYALPHA_NATIVE_RESEARCH_RUN_COMMAND_V1"
        }
        Some(2)
            if crate::admission::study_for(&preparation["input"])
                .is_ok_and(|study| study.to_record() == spec["study"]) =>
        {
            "ONLYALPHA_NATIVE_RESEARCH_RUN_COMMAND_V2"
        }
        _ => return Err(AdmissionError::Corrupt),
    };
    let (_, recomputed_command) = canonical(&json!({
        "contract":contract, "owner":subject.id(),
        "input":preparation["input"],
    }))?;
    if stored_fingerprint != recomputed_command
        || preparation["study"] != spec["study"]
        || preparation["factor_confirmation"] != spec["revision"]
        || authorization["schema_version"] != 1
        || authorization["contract"] != "ONLYALPHA_FACTOR_RESEARCH_AUTHORIZATION_V1"
        || authorization["command_fingerprint"] != stored_fingerprint
        || authorization["factor_id"] != spec["revision"]["factor_id"]
        || authorization["factor_proposal_fingerprint"] != spec["revision"]["proposal_fingerprint"]
        || authorization["factor_confirmation_command_id"]
            != preparation["input"]["factor_confirmation_command_id"]
        || authorization["factor_revision_fingerprint"] != spec["revision"]["revision_fingerprint"]
        || authorization["accepted_at"] != at
        || authorization["actor_id"] != subject.id()
        || authorization["command_id"] != id
        || authorization["run_id"] != run
        || authorization["request"] != preparation["input"]
        || prepared != *preparation_outputs
        || spec != prepared["specification"]
        || authorization["specification_fingerprint"] != field::<&str>(&relation, 0)?
        || authorization["novelty_admission_fingerprint"] != field::<&str>(&relation, 2)?
        || authorization["prepared_inputs"]["authoring_generation_fingerprint"]
            != spec["authoring_generation_fingerprint"]
        || field::<&str>(&relation, 5)? != field::<&str>(&relation, 2)?
        || field::<&str>(&relation, 6)? != stored_fingerprint
        || field::<&str>(&relation, 7)? != run
        || !field::<bool>(&relation, 8)?
        || field::<i32>(&relation, 9)? != 6
    {
        return Err(AdmissionError::Corrupt);
    }
    verify_original_admission(
        tx,
        OriginalAdmission {
            command_id: id,
            run_id: &run,
            command_fingerprint: stored_fingerprint,
            admission_fingerprint: field(&relation, 2)?,
            specification: &spec,
            namespace: authority.semantic_store(),
        },
    )
    .await?;
    let bound = authority
        .job_read(async |tx| {
            let binding = tx
                .query_opt(
                    "SELECT binding_fingerprint,payload,namespace_id::text,owner_id,
                    specification_fingerprint,admission_fingerprint
             FROM public.job_frozen_binding WHERE job_kind='RESEARCH' AND run_id=$1::text::uuid",
                    &[&run],
                )
                .await
                .map_err(|_| AdmissionError::Unavailable)?
                .ok_or(AdmissionError::MissingEvidence)?;
            let digest = field::<String>(&binding, 0)?;
            let payload = exact_record(field(&binding, 1)?, &digest)?;
            if field::<&str>(&binding, 2)? != authority.semantic_store()
                || authorization["semantic_store_id"] != authority.semantic_store()
                || field::<&str>(&binding, 3)? != subject.id()
                || field::<&str>(&binding, 4)? != field::<&str>(&relation, 0)?
                || field::<&str>(&binding, 5)? != field::<&str>(&relation, 5)?
                || payload != pinned_binding
            {
                return Err(AdmissionError::Corrupt);
            }
            Ok(digest)
        })
        .await?;
    Ok(Some(json!({
        "command_id":id, "command_kind":command_kind, "command_fingerprint":stored_fingerprint,
        "run_id":run, "outcome_kind":outcome_kind, "accepted_at":at,
        "specification_fingerprint":field::<&str>(&relation, 0)?, "binding_fingerprint":bound,
    })))
}

fn exact_record(payload: &str, fingerprint: &str) -> Result<Value, AdmissionError> {
    let record =
        parse_record(payload.as_bytes(), PREPARATION_LIMIT).map_err(|_| AdmissionError::Corrupt)?;
    let (canonical, hash) = canonical(&record)?;
    if payload != canonical || fingerprint != hash {
        return Err(AdmissionError::Corrupt);
    }
    Ok(record)
}

fn write_error(error: tokio_postgres::Error) -> AdmissionError {
    match error.code() {
        Some(code) if code == &tokio_postgres::error::SqlState::UNIQUE_VIOLATION => {
            AdmissionError::Conflict
        }
        Some(_) => AdmissionError::Corrupt,
        None => AdmissionError::Unavailable,
    }
}

fn field<'a, T: FromSql<'a>>(row: &'a Row, index: usize) -> Result<T, AdmissionError> {
    row.try_get(index).map_err(|_| AdmissionError::Corrupt)
}
