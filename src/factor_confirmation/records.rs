use onlyalpha_json::{Value, encode_record, json, parse_record};
use sha2::{Digest, Sha256};
use tokio_postgres::{Transaction, error::SqlState};

use super::{Error, Result};
use crate::{
    admission::{AdmissionError, CommandId},
    storage::insert_command,
};

const RECORD_LIMIT: usize = 256 * 1024;

pub(super) fn db(error: tokio_postgres::Error) -> Error {
    match error.code() {
        Some(&SqlState::UNIQUE_VIOLATION) => Error::Conflict,
        Some(&SqlState::INSUFFICIENT_PRIVILEGE) => Error::Denied,
        _ => Error::Unavailable,
    }
}

pub(super) fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn encode(value: &Value) -> Result<String> {
    let bytes = encode_record(value, RECORD_LIMIT).map_err(|_| Error::Invalid)?;
    String::from_utf8(bytes).map_err(|_| Error::Invalid)
}

pub(super) fn decode(value: &str) -> Result<Value> {
    parse_record(value.as_bytes(), RECORD_LIMIT).map_err(|_| Error::Corrupt)
}

pub(super) fn fingerprint(value: &Value) -> Result<String> {
    Ok(digest(encode(value)?.as_bytes()))
}

pub(super) fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key].as_str().ok_or(Error::Corrupt)
}

pub(super) fn pin(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn required_pin(value: &str) -> Result<()> {
    if pin(value) {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

pub(super) fn command(value: &Value, key: &str) -> Result<CommandId> {
    CommandId::parse(text(value, key)?).map_err(|_| Error::Corrupt)
}

pub(super) async fn verify_absent(tx: &Transaction<'_>, query: &str, value: &str) -> Result<()> {
    if tx.query(query, &[&value]).await.map_err(db)?.is_empty() {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

pub(super) fn authoring_child(command: &CommandId, purpose: &str) -> Result<CommandId> {
    let digest = fingerprint(&json!({"parent":command.as_str(),"purpose":purpose}))?;
    CommandId::parse(&format!(
        "{}-{}-4{}-8{}-{}",
        &digest[..8],
        &digest[8..12],
        &digest[13..16],
        &digest[17..20],
        &digest[20..32]
    ))
    .map_err(|_| Error::Corrupt)
}

pub(super) struct Stamp {
    pub(super) unix_ms: i64,
    formatted: String,
}

impl Stamp {
    pub(super) async fn now(tx: &Transaction<'_>) -> Result<Self> {
        let row = tx
            .query_one(
                "SELECT floor(extract(epoch FROM instant) * 1000)::bigint, \
                    to_char(instant, 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
             FROM (SELECT clock_timestamp() AS instant) AS clock",
                &[],
            )
            .await
            .map_err(db)?;
        Ok(Self {
            unix_ms: row.get(0),
            formatted: row.get(1),
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum OperationOwner {
    Proposal,
    Authoring,
}

impl OperationOwner {
    fn outcome_kind(self) -> &'static str {
        match self {
            Self::Proposal => "FACTOR_PROPOSAL_OPERATION",
            Self::Authoring => "PRIVATE_FACTOR_AUTHORING",
        }
    }

    fn intent(self, owner: &str, actor: &str, kind: &str, request: &Value) -> Result<String> {
        let payload = match self {
            Self::Proposal => {
                json!({"contract":"ONLYALPHA_FACTOR_PROPOSAL_COMMAND_V1","owner":owner,"actor":actor,"kind":kind,"body":request})
            }
            Self::Authoring => {
                json!({"contract":"ONLYALPHA_PRIVATE_FACTOR_AUTHORING_INTENT_V1","input":request})
            }
        };
        fingerprint(&payload)
    }

    fn outcome(self, record: &Value) -> Result<String> {
        match self {
            Self::Proposal => fingerprint(record),
            Self::Authoring => fingerprint(
                &json!({"contract":"ONLYALPHA_PRIVATE_FACTOR_AUTHORING_OUTCOME_V1","outcome":record}),
            ),
        }
    }
}

pub(super) struct Intent<'a> {
    authority: OperationOwner,
    command: &'a CommandId,
    kind: &'static str,
    owner: &'a str,
    actor: &'a str,
    request: Value,
    fingerprint: String,
}

impl<'a> Intent<'a> {
    pub(super) fn proposal(
        command: &'a CommandId,
        kind: &'static str,
        owner: &'a str,
        actor: &'a str,
        request: Value,
    ) -> Result<Self> {
        let authority = OperationOwner::Proposal;
        Ok(Self {
            authority,
            command,
            kind,
            owner,
            actor,
            fingerprint: authority.intent(owner, actor, kind, &request)?,
            request,
        })
    }

    pub(super) fn authoring(
        command: &'a CommandId,
        kind: &'static str,
        owner: &'a str,
        request: Value,
    ) -> Result<Self> {
        let authority = OperationOwner::Authoring;
        let actor = "HUMAN";
        Ok(Self {
            authority,
            command,
            kind,
            owner,
            actor,
            fingerprint: authority.intent(owner, actor, kind, &request)?,
            request,
        })
    }

    pub(super) async fn read(&self, tx: &Transaction<'_>) -> Result<Option<Accepted>> {
        let Some(accepted) =
            read_operation(tx, self.authority, self.command, self.owner, self.kind).await?
        else {
            return Ok(None);
        };
        if accepted.actor != self.actor
            || accepted.intent != self.fingerprint
            || accepted.request != self.request
        {
            return Err(Error::Conflict);
        }
        Ok(Some(accepted))
    }

    pub(super) async fn finish(
        &self,
        tx: &Transaction<'_>,
        effect: Value,
        stamp: &Stamp,
    ) -> Result<Accepted> {
        let record = json!({
            "schema_version":1,"command_id":self.command.as_str(),"kind":self.kind,
            "owner":self.owner,"actor":self.actor,"intent":self.fingerprint,
            "request":self.request,"effect":effect,"accepted_at":stamp.formatted,
        });
        let outcome = self.authority.outcome(&record)?;
        let payload = encode(&record)?;
        let id = self.command.as_str();
        insert_command(tx, self.command, self.kind, &self.fingerprint)
            .await
            .map_err(|error| match error {
                AdmissionError::Conflict => Error::Conflict,
                AdmissionError::Denied => Error::Denied,
                AdmissionError::Corrupt => Error::Corrupt,
                _ => Error::Unavailable,
            })?;
        match self.authority {
            OperationOwner::Proposal => {
                tx.execute(
                    "INSERT INTO public.factor_proposal_operation (command_id, fingerprint, payload) VALUES ($1::text::uuid, $2, $3::text::jsonb)",
                    &[&id, &outcome, &payload],
                ).await.map_err(db)?;
            }
            OperationOwner::Authoring => {
                tx.execute(
                    "INSERT INTO public.private_factor_authoring_outcome (command_id, factor_id, fingerprint, payload, schema_version) \
                     VALUES ($1::text::uuid, $2, $3, $4::text::jsonb, 1)",
                    &[&id, &text(&self.request, "factor_id")?, &outcome, &payload],
                ).await.map_err(db)?;
            }
        }
        tx.execute(
            "INSERT INTO public.product_command_receipt (command_id, command_kind, command_fingerprint, outcome_kind, outcome_id, accepted_at, schema_version) \
             VALUES ($1::text::uuid, $2, $3, $4, $5, $6::text::timestamptz, 1)",
            &[&id, &self.kind, &self.fingerprint, &self.authority.outcome_kind(), &outcome, &stamp.formatted],
        ).await.map_err(db)?;
        Ok(Accepted {
            request: self.request.clone(),
            actor: self.actor.to_owned(),
            intent: self.fingerprint.clone(),
            effect,
            fingerprint: outcome,
        })
    }
}

pub(super) struct Accepted {
    pub(super) request: Value,
    pub(super) actor: String,
    intent: String,
    pub(super) effect: Value,
    pub(super) fingerprint: String,
}

pub(super) async fn read_operation(
    tx: &Transaction<'_>,
    authority: OperationOwner,
    command: &CommandId,
    owner: &str,
    kind: &str,
) -> Result<Option<Accepted>> {
    let query = match authority {
        OperationOwner::Proposal => {
            "SELECT a.command_kind, a.command_fingerprint, a.schema_version, \
            r.command_kind, r.command_fingerprint, r.outcome_kind, r.outcome_id, r.schema_version, \
            to_char(r.accepted_at, 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), o.fingerprint, o.payload::text, \
            NULL::text, NULL::integer FROM public.product_command_admission a \
            LEFT JOIN public.product_command_receipt r USING (command_id) \
            LEFT JOIN public.factor_proposal_operation o USING (command_id) WHERE a.command_id=$1::text::uuid"
        }
        OperationOwner::Authoring => {
            "SELECT a.command_kind, a.command_fingerprint, a.schema_version, \
            r.command_kind, r.command_fingerprint, r.outcome_kind, r.outcome_id, r.schema_version, \
            to_char(r.accepted_at, 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), o.fingerprint, o.payload::text, \
            o.factor_id, o.schema_version FROM public.product_command_admission a \
            LEFT JOIN public.product_command_receipt r USING (command_id) \
            LEFT JOIN public.private_factor_authoring_outcome o USING (command_id) WHERE a.command_id=$1::text::uuid"
        }
    };
    let Some(row) = tx
        .query_opt(query, &[&command.as_str()])
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    if row.get::<_, &str>(0) != kind {
        return Err(Error::Conflict);
    }
    let intent: &str = row.get(1);
    let raw = row
        .get::<_, Option<&str>>(10)
        .ok_or(Error::MissingEvidence)?;
    let record = decode(raw)?;
    if text(&record, "owner")? != owner {
        return Err(Error::Denied);
    }
    let accepted_at = text(&record, "accepted_at")?;
    let actual = authority.outcome(&record)?;
    let actor = text(&record, "actor")?;
    if record["schema_version"].as_i64() != Some(1)
        || row.get::<_, i16>(2) != 1
        || row.get::<_, Option<&str>>(3) != Some(kind)
        || row.get::<_, Option<&str>>(4) != Some(intent)
        || row.get::<_, Option<&str>>(5) != Some(authority.outcome_kind())
        || row.get::<_, Option<&str>>(6) != Some(actual.as_str())
        || row.get::<_, Option<i16>>(7) != Some(1)
        || row.get::<_, Option<&str>>(8) != Some(accepted_at)
        || row.get::<_, Option<&str>>(9) != Some(actual.as_str())
        || text(&record, "intent")? != intent
        || text(&record, "kind")? != kind
        || text(&record, "command_id")? != command.as_str()
        || !record["request"].is_object()
        || !record["effect"].is_object()
        || authority.intent(owner, actor, kind, &record["request"])? != intent
    {
        return Err(Error::Corrupt);
    }
    if matches!(authority, OperationOwner::Authoring)
        && (row.get::<_, Option<&str>>(11) != Some(text(&record["request"], "factor_id")?)
            || row.get::<_, Option<i32>>(12) != Some(1)
            || actor != "HUMAN")
    {
        return Err(Error::Corrupt);
    }
    Ok(Some(Accepted {
        request: record["request"].clone(),
        effect: record["effect"].clone(),
        actor: actor.to_owned(),
        intent: intent.to_owned(),
        fingerprint: actual,
    }))
}
