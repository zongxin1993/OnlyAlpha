use std::collections::{BTreeMap, BTreeSet};

use onlyalpha_json::{Value, json};
use tokio_postgres::Transaction;

use super::records::{
    OperationOwner, Stamp, command, db, decode, digest, encode, fingerprint, pin, read_operation,
    required_pin, text,
};
use super::{ConfirmedFactor, Error, ProposalGrant, Result, StageFactorProposal, authoring};
use crate::admission::CommandId;

pub(super) const GRANT: &str = "CREATE_PROPOSAL_GRANT";
pub(super) const REVOKE: &str = "REVOKE_PROPOSAL_GRANT";
pub(super) const STAGE: &str = "STAGE_FACTOR_PROPOSAL";
pub(super) const CONFIRM: &str = "CONFIRM_FACTOR_PROPOSAL";
const WITHDRAW: &str = "WITHDRAW_FACTOR_PROPOSAL";

/// 仅在受信入口解析原凭据。后续请求仍须在各自的事务中复查授权。
#[derive(Clone)]
pub(crate) struct ProposalKey {
    grant_id: CommandId,
    digest: String,
}

impl ProposalKey {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        let (id, _) = raw
            .strip_prefix("oa-proposal-v1.")
            .and_then(|rest| rest.split_once('.'))
            .filter(|(_, secret)| pin(secret))
            .ok_or(Error::Denied)?;
        Ok(Self {
            grant_id: CommandId::parse(id).map_err(|_| Error::Denied)?,
            digest: digest(raw.as_bytes()),
        })
    }

    fn check(&self, grant: &Grant, service: Option<&str>, revoked: bool, now: i64) -> Result<()> {
        let mut difference = 0;
        for (left, right) in self.digest.bytes().zip(grant.credential_sha256.bytes()) {
            difference |= std::hint::black_box(left ^ right);
        }
        if difference != 0
            || self.grant_id.as_str() != grant.id
            || service.is_some_and(|name| name != grant.service)
            || revoked
        {
            return Err(Error::Denied);
        }
        grant.require_active_at(now)
    }
}

pub(super) struct Grant {
    pub(super) id: String,
    pub(super) command: CommandId,
    pub(super) owner: String,
    pub(super) service: String,
    pub(super) fingerprint: String,
    credential_sha256: String,
    expires_at: i64,
    proposal_limit: i64,
}

impl Grant {
    pub(super) fn require_active_at(&self, unix_ms: i64) -> Result<()> {
        if unix_ms >= self.expires_at {
            return Err(Error::Denied);
        }
        Ok(())
    }

    pub(super) fn effect(&self) -> Value {
        json!({"grant_id":self.id,"grant_fingerprint":self.fingerprint})
    }

    pub(super) fn receipt(
        &self,
        command: &CommandId,
        revoke_command: bool,
        edge: Option<&str>,
    ) -> Result<Value> {
        if revoke_command {
            if edge.ok_or(Error::MissingEvidence)? != command.as_str() {
                return Err(Error::Corrupt);
            }
        } else if self.command != *command {
            return Err(Error::Corrupt);
        }
        let mut result = self.effect();
        result["command_id"] = json!(command.as_str());
        result["revoked"] = json!(edge.is_some());
        Ok(result)
    }

    pub(super) fn check_stage(&self, actor: &str, request: &Value) -> Result<()> {
        if actor != self.service || request["grant"] != self.fingerprint {
            return Err(Error::Denied);
        }
        Ok(())
    }
}

fn service_name(subject: &str) -> bool {
    !subject.is_empty()
        && subject.len() <= 64
        && subject.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

pub(super) fn grant_body(input: &ProposalGrant) -> Result<Value> {
    if !service_name(&input.service_subject) || !(1..=100).contains(&input.proposal_limit) {
        return Err(Error::Invalid);
    }
    required_pin(&input.credential_sha256)?;
    Ok(json!({
        "schema_version":1,"grant_id":input.grant_id.as_str(),"service_subject":input.service_subject,
        "credential_sha256":input.credential_sha256,"proposal_limit":input.proposal_limit,
        "expires_at_unix_ms":input.expires_at_unix_ms,
    }))
}

pub(super) async fn write_grant(
    tx: &Transaction<'_>,
    input: &ProposalGrant,
    owner: &str,
    command: &CommandId,
    body: Value,
) -> Result<String> {
    let record =
        json!({"schema_version":1,"owner":owner,"command_id":command.as_str(),"input":body});
    let fingerprint = fingerprint(&record)?;
    let payload = encode(&record)?;
    tx.execute("INSERT INTO public.factor_proposal_grant (grant_id, fingerprint, payload) VALUES ($1::text::uuid, $2, $3::text::jsonb)", &[&input.grant_id.as_str(), &fingerprint, &payload]).await.map_err(db)?;
    Ok(fingerprint)
}

pub(super) async fn load_grant(tx: &Transaction<'_>, grant_id: &str, lock: bool) -> Result<Grant> {
    let query = if lock {
        "SELECT fingerprint, payload::text FROM public.factor_proposal_grant WHERE grant_id=$1::text::uuid FOR UPDATE"
    } else {
        "SELECT fingerprint, payload::text FROM public.factor_proposal_grant WHERE grant_id=$1::text::uuid"
    };
    let row = tx
        .query_opt(query, &[&grant_id])
        .await
        .map_err(db)?
        .ok_or(Error::MissingEvidence)?;
    let observed: &str = row.get(0);
    let record = decode(row.get(1))?;
    let body = &record["input"];
    let owner = text(&record, "owner")?;
    let grant_command = command(&record, "command_id")?;
    let original = read_operation(tx, OperationOwner::Proposal, &grant_command, owner, GRANT)
        .await?
        .ok_or(Error::MissingEvidence)?;
    let typed = ProposalGrant {
        grant_id: command(body, "grant_id")?,
        service_subject: text(body, "service_subject")?.to_owned(),
        credential_sha256: text(body, "credential_sha256")?.to_owned(),
        proposal_limit: body["proposal_limit"]
            .as_u64()
            .and_then(|limit| limit.try_into().ok())
            .ok_or(Error::Corrupt)?,
        expires_at_unix_ms: body["expires_at_unix_ms"].as_i64().ok_or(Error::Corrupt)?,
    };
    if typed.grant_id.as_str() != grant_id
        || grant_body(&typed).map_err(|_| Error::Corrupt)? != *body
        || record["schema_version"].as_i64() != Some(1)
        || fingerprint(&record)? != observed
        || original.actor != "HUMAN"
        || original.request != *body
        || original.effect != json!({"grant_id":grant_id,"grant_fingerprint":observed})
    {
        return Err(Error::Corrupt);
    }
    Ok(Grant {
        id: grant_id.to_owned(),
        command: grant_command,
        owner: owner.to_owned(),
        service: typed.service_subject,
        fingerprint: observed.to_owned(),
        credential_sha256: typed.credential_sha256,
        proposal_limit: i64::from(typed.proposal_limit),
        expires_at: typed.expires_at_unix_ms,
    })
}

pub(super) async fn revocation(tx: &Transaction<'_>, grant_id: &str) -> Result<Option<String>> {
    Ok(tx.query_opt("SELECT command_id::text FROM public.factor_proposal_revocation WHERE grant_id=$1::text::uuid", &[&grant_id]).await.map_err(db)?.map(|row| row.get(0)))
}

pub(super) async fn grant_for_key(
    tx: &Transaction<'_>,
    key: &ProposalKey,
    service: Option<&str>,
    lock: bool,
) -> Result<Grant> {
    let id = key.grant_id.as_str();
    let grant = load_grant(tx, id, lock).await.map_err(|error| {
        if error == Error::MissingEvidence {
            Error::Denied
        } else {
            error
        }
    })?;
    key.check(
        &grant,
        service,
        revocation(tx, id).await?.is_some(),
        Stamp::now(tx).await?.unix_ms,
    )?;
    Ok(grant)
}

fn label(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

pub(super) fn stage_body(input: &StageFactorProposal) -> Result<Value> {
    if input.source_text.len() > 16_384
        || !label(&input.asset_name, 64)
        || !label(&input.display_name, 400)
        || !label(&input.usage_summary, 4_000)
        || !label(&input.hypothesis, 4_000)
    {
        return Err(Error::Invalid);
    }
    for value in [
        &input.origin.event_fingerprint,
        &input.origin.result_fingerprint,
        &input.origin.workflow_fingerprint,
        &input.origin.model_revision,
    ]
    .into_iter()
    .chain(
        [
            &input.expected_proposal_fingerprint,
            &input.expected_revision_fingerprint,
            &input.expected_draft_fingerprint,
            &input.expected_display_fingerprint,
        ]
        .into_iter()
        .filter_map(Option::as_ref),
    ) {
        required_pin(value)?;
    }
    let mut body = json!({
        "schema_version":1,"origin":{
            "session_id":input.origin.session_id.as_str(),"event_fingerprint":input.origin.event_fingerprint,
            "result_fingerprint":input.origin.result_fingerprint,"workflow_fingerprint":input.origin.workflow_fingerprint,
            "model_revision":input.origin.model_revision,
        },
        "candidate":{"name":input.display_name,"purpose":input.usage_summary,"hypothesis":input.hypothesis,
            "asset_name":input.asset_name,"source_text":input.source_text},
        "expected_proposal_fingerprint":input.expected_proposal_fingerprint,
        "expected_draft_fingerprint":input.expected_draft_fingerprint,
        "expected_display_fingerprint":input.expected_display_fingerprint,
    });
    // 首版原命令没有基线键。仅在已有版本时把读取基线写入不可变意图。
    if let Some(base) = &input.expected_revision_fingerprint {
        body["expected_revision_fingerprint"] = json!(base);
    }
    Ok(body)
}

pub(super) fn factor_id(owner: &str, service: &str, session: &str) -> Result<String> {
    Ok(format!(
        "private.factor.agent_{}",
        fingerprint(&json!({"owner":owner,"service":service,"session":session}))?
    ))
}

pub(super) fn snapshot_body(grant: &Grant, command_id: &CommandId, stage: &Value) -> Result<Value> {
    let expected_pin = |key| -> Result<Option<String>> {
        if stage[key].is_null() {
            return Ok(None);
        }
        Ok(Some(text(stage, key)?.to_owned()))
    };
    let origin = &stage["origin"];
    let session_id = command(origin, "session_id")?;
    let candidate = &stage["candidate"];
    let asset_name = text(candidate, "asset_name")?;
    let source = text(candidate, "source_text")?;
    if source.len() > 16_384 || !label(asset_name, 64) {
        return Err(Error::Invalid);
    }
    let (asset, declaration) =
        crate::factor_build::DeclaredAsset::read(asset_name, source).map_err(|_| Error::Invalid)?;
    let (compiled, _) = crate::factor_build::bind(
        &asset,
        &declaration,
        &super::publication_fields(),
        &Default::default(),
    )
    .map_err(|_| Error::Invalid)?;
    if !compiled.supports_single_series_events() || compiled.inputs().is_empty() {
        return Err(Error::Invalid);
    }
    let typed = StageFactorProposal {
        origin: super::ProposalOrigin {
            session_id,
            event_fingerprint: text(origin, "event_fingerprint")?.to_owned(),
            result_fingerprint: text(origin, "result_fingerprint")?.to_owned(),
            workflow_fingerprint: text(origin, "workflow_fingerprint")?.to_owned(),
            model_revision: text(origin, "model_revision")?.to_owned(),
        },
        asset_name: asset_name.to_owned(),
        source_text: source.to_owned(),
        display_name: text(candidate, "name")?.to_owned(),
        usage_summary: text(candidate, "purpose")?.to_owned(),
        hypothesis: text(candidate, "hypothesis")?.to_owned(),
        expected_proposal_fingerprint: expected_pin("expected_proposal_fingerprint")?,
        expected_revision_fingerprint: expected_pin("expected_revision_fingerprint")?,
        expected_draft_fingerprint: expected_pin("expected_draft_fingerprint")?,
        expected_display_fingerprint: expected_pin("expected_display_fingerprint")?,
    };
    if stage_body(&typed)? != *stage {
        return Err(Error::Corrupt);
    }
    let id = factor_id(
        &grant.owner,
        &grant.service,
        typed.origin.session_id.as_str(),
    )?;
    let draft = json!({
        "schema_version":1,"factor_id":id,"base_revision_fingerprint":typed.expected_revision_fingerprint,"asset_name":asset_name,
        "source_text":source,"source_sha256":digest(source.as_bytes()),"canonical_expression":compiled.canonical(),
        "expression_fingerprint":compiled.fingerprint(),"allowed_inputs":compiled.inputs().iter().collect::<Vec<_>>(),
        "hypothesis":typed.hypothesis,
    });
    Ok(json!({
        "schema_version":1,"owner":grant.owner,"service_subject":grant.service,"grant_fingerprint":grant.fingerprint,
        "command_id":command_id.as_str(),"origin":origin,"factor_id":id,
        "preview":{"name":typed.display_name,"purpose":typed.usage_summary,"hypothesis":typed.hypothesis,
            "formula":compiled.canonical(),"draft_fingerprint":fingerprint(&draft)?,"draft":draft,"execution_admitted":false},
        "expected_draft_fingerprint":typed.expected_draft_fingerprint,
        "expected_display_fingerprint":typed.expected_display_fingerprint,"supersedes":typed.expected_proposal_fingerprint,
    }))
}

pub(super) async fn write_snapshot(
    tx: &Transaction<'_>,
    grant: &Grant,
    snapshot: &Value,
    pin: &str,
) -> Result<()> {
    let count: i64 = tx
        .query_one(
            "SELECT count(*) FROM public.factor_proposal_snapshot WHERE grant_id=$1::text::uuid",
            &[&grant.id],
        )
        .await
        .map_err(db)?
        .get(0);
    if count >= grant.proposal_limit {
        return Err(Error::GrantExhausted);
    }
    let id = text(snapshot, "factor_id")?;
    let origin = &snapshot["origin"];
    let payload = encode(snapshot)?;
    tx.execute("INSERT INTO public.factor_proposal_snapshot (fingerprint, factor_id, grant_id, session_id, event_fingerprint, payload) VALUES ($1,$2,$3::text::uuid,$4::text::uuid,$5,$6::text::jsonb)",
        &[&pin,&id,&grant.id,&text(origin,"session_id")?,&text(origin,"event_fingerprint")?,&payload]).await.map_err(db)?;
    tx.execute("INSERT INTO public.factor_proposal_head (factor_id,fingerprint) VALUES ($1,$2) ON CONFLICT (factor_id) DO UPDATE SET fingerprint=EXCLUDED.fingerprint", &[&id,&pin]).await.map_err(db)?;
    Ok(())
}

pub(super) async fn load_snapshot(tx: &Transaction<'_>, pin: &str, owner: &str) -> Result<Value> {
    let row = tx.query_opt("SELECT factor_id, grant_id::text, session_id::text, event_fingerprint, payload::text FROM public.factor_proposal_snapshot WHERE fingerprint=$1", &[&pin]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    let snapshot = decode(row.get(4))?;
    if text(&snapshot, "owner")? != owner {
        return Err(Error::Denied);
    }
    let grant = load_grant(tx, row.get(1), false).await?;
    let stage_command = command(&snapshot, "command_id")?;
    let accepted = read_operation(tx, OperationOwner::Proposal, &stage_command, owner, STAGE)
        .await?
        .ok_or(Error::MissingEvidence)?;
    if grant.owner != owner
        || accepted.actor != grant.service
        || accepted.request != json!({"grant":grant.fingerprint,"stage":accepted.request["stage"]})
        || accepted.effect != json!({"proposal_fingerprint":pin})
        || fingerprint(&snapshot)? != pin
        || row.get::<_, &str>(0) != text(&snapshot, "factor_id")?
        || row.get::<_, &str>(2) != text(&snapshot["origin"], "session_id")?
        || row.get::<_, &str>(3) != text(&snapshot["origin"], "event_fingerprint")?
        || snapshot_body(&grant, &stage_command, &accepted.request["stage"])
            .map_err(|_| Error::Corrupt)?
            != snapshot
    {
        return Err(Error::Corrupt);
    }
    Ok(snapshot)
}

pub(super) async fn lock_lineage(tx: &Transaction<'_>, factor_id: &str) -> Result<()> {
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,619))",
        &[&factor_id],
    )
    .await
    .map_err(db)?;
    Ok(())
}

pub(super) const MAX_PROPOSAL_CHAIN: usize = 512;

pub(super) struct ProposalHead {
    pub(super) fingerprint: Option<String>,
    pub(super) latest_confirmation: Option<(String, CommandId)>,
    chain_length: usize,
}

impl ProposalHead {
    pub(super) fn verify_capacity(&self) -> Result<()> {
        (self.chain_length < MAX_PROPOSAL_CHAIN)
            .then_some(())
            .ok_or(Error::GrantExhausted)
    }
}

pub(super) async fn verified_head(
    tx: &Transaction<'_>,
    factor_id: &str,
    owner: &str,
) -> Result<ProposalHead> {
    let head: Option<String> = tx
        .query_opt(
            "SELECT fingerprint FROM public.factor_proposal_head WHERE factor_id=$1",
            &[&factor_id],
        )
        .await
        .map_err(db)?
        .map(|row| row.get(0));
    let rows = tx
        .query(
            "SELECT s.fingerprint, c.command_id::text FROM public.factor_proposal_snapshot s
         LEFT JOIN public.factor_proposal_confirmation c ON c.proposal_fingerprint=s.fingerprint
         WHERE s.factor_id=$1 ORDER BY s.fingerprint LIMIT $2",
            &[&factor_id, &((MAX_PROPOSAL_CHAIN + 1) as i64)],
        )
        .await
        .map_err(db)?;
    if rows.is_empty() {
        return if head.is_none() {
            Ok(ProposalHead {
                fingerprint: None,
                latest_confirmation: None,
                chain_length: 0,
            })
        } else {
            Err(Error::Corrupt)
        };
    }
    let chain_length = rows.len();
    if chain_length > MAX_PROPOSAL_CHAIN {
        return Err(Error::Unavailable);
    }
    let terminal = head.as_deref().ok_or(Error::Corrupt)?;
    let mut chain = BTreeMap::new();
    let mut superseded = BTreeSet::new();
    for row in rows {
        let pin: String = row.get(0);
        let snapshot = load_snapshot(tx, &pin, owner).await?;
        let previous = snapshot["supersedes"].as_str().map(str::to_owned);
        if let Some(previous) = &previous
            && !superseded.insert(previous.clone())
        {
            return Err(Error::Corrupt);
        }
        chain.insert(pin, (previous, row.get::<_, Option<String>>(1)));
    }
    if superseded.contains(terminal) {
        return Err(Error::Corrupt);
    }
    let mut next = Some(terminal.to_owned());
    // 当前草稿由最近一次确认决定，后续未确认的提案只推进提案头。
    let mut latest_confirmation = None;
    while let Some(pin) = next {
        let (previous, confirmed) = chain.remove(&pin).ok_or(Error::Corrupt)?;
        if latest_confirmation.is_none()
            && let Some(id) = confirmed
        {
            latest_confirmation = Some((pin, CommandId::parse(&id).map_err(|_| Error::Corrupt)?));
        }
        next = previous;
    }
    if chain.is_empty() {
        Ok(ProposalHead {
            fingerprint: head,
            latest_confirmation,
            chain_length,
        })
    } else {
        Err(Error::Corrupt)
    }
}

pub(super) async fn load_confirmation(
    tx: &Transaction<'_>,
    owner: &str,
    confirmation_command: &CommandId,
) -> Result<ConfirmedFactor> {
    let operation = read_operation(
        tx,
        OperationOwner::Proposal,
        confirmation_command,
        owner,
        CONFIRM,
    )
    .await?
    .ok_or(Error::MissingEvidence)?;
    let proposal = text(&operation.request, "proposal_fingerprint")?;
    if operation.actor != "HUMAN"
        || operation.request != json!({"proposal_fingerprint":proposal})
        || text(&operation.effect, "proposal_fingerprint")? != proposal
    {
        return Err(Error::Corrupt);
    }
    let actual = tx.query_opt("SELECT command_id::text FROM public.factor_proposal_confirmation WHERE proposal_fingerprint=$1", &[&proposal]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    if actual.get::<_, &str>(0) != confirmation_command.as_str() {
        return Err(Error::Corrupt);
    }
    if let Some(row) = tx.query_opt("SELECT command_id::text FROM public.factor_proposal_withdrawal WHERE proposal_fingerprint=$1", &[&proposal]).await.map_err(db)? {
        let withdrawal = CommandId::parse(row.get(0)).map_err(|_| Error::Corrupt)?;
        let _ = read_operation(tx, OperationOwner::Proposal, &withdrawal, owner, WITHDRAW).await?.ok_or(Error::MissingEvidence)?;
        return Err(Error::Corrupt);
    }
    let snapshot = load_snapshot(tx, proposal, owner).await?;
    let verified = authoring::verify_saved_draft(
        tx,
        confirmation_command,
        &snapshot,
        owner,
        &operation.effect,
    )
    .await?;
    Ok(ConfirmedFactor {
        owner: owner.to_owned(),
        command_id: confirmation_command.clone(),
        proposal_fingerprint: proposal.to_owned(),
        factor_id: text(&snapshot, "factor_id")?.to_owned(),
        base_revision_fingerprint: snapshot["preview"]["draft"]["base_revision_fingerprint"]
            .as_str()
            .map(str::to_owned),
        draft_fingerprint: verified.draft_fingerprint,
        display_fingerprint: verified.display_fingerprint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::factor_confirmation::ProposalOrigin;

    fn grant() -> Grant {
        Grant {
            id: "5664c190-de01-4d32-9dbc-8fdf78c81260".into(),
            command: CommandId::parse("bf26359f-6c5e-4530-a8f2-81a98a210089").unwrap(),
            owner: "owner".into(),
            service: "research".into(),
            fingerprint: "a".repeat(64),
            credential_sha256: "b".repeat(64),
            expires_at: 1000,
            proposal_limit: 3,
        }
    }

    #[test]
    fn proposal_keys_bind_the_whole_credential_and_current_service() {
        let mut grant = grant();
        let secret = "c".repeat(64);
        let raw = format!("oa-proposal-v1.{}.{secret}", grant.id);
        for invalid in [
            raw.replacen("v1", "v2", 1),
            raw.replace(&grant.id, "not-a-grant"),
            raw.replace(&secret, &secret.to_uppercase()),
            raw[..raw.len() - 1].to_owned(),
            format!("{raw}.extra"),
            format!("{raw}\n"),
        ] {
            assert!(matches!(ProposalKey::parse(&invalid), Err(Error::Denied)));
        }
        let key = ProposalKey::parse(&raw).unwrap();
        grant.credential_sha256 = digest(secret.as_bytes());
        assert_eq!(
            key.check(&grant, Some("research"), false, 999),
            Err(Error::Denied)
        );
        grant.credential_sha256 = digest(raw.as_bytes());
        assert_eq!(key.check(&grant, Some("research"), false, 999), Ok(()));
        assert_eq!(key.check(&grant, None, false, 999), Ok(()));
        for (service, revoked, now) in [
            ("other", false, 999),
            ("research", true, 999),
            ("research", false, 1000),
        ] {
            assert_eq!(
                key.check(&grant, Some(service), revoked, now),
                Err(Error::Denied)
            );
        }
        // 获锁时有效，完成谱系复核时可能恰好到期。回执时间也须在授权内。
        assert_eq!(grant.require_active_at(999), Ok(()));
        assert_eq!(grant.require_active_at(1000), Err(Error::Denied));
        assert_eq!(grant.require_active_at(1001), Err(Error::Denied));
        grant.id = grant.command.as_str().into();
        assert_eq!(
            key.check(&grant, Some("research"), false, 999),
            Err(Error::Denied)
        );
    }

    #[test]
    fn grant_receipts_bind_original_commands_and_current_revocation() {
        let grant = grant();
        let revoke = CommandId::parse("27571d59-290f-41c1-ad0f-f9944b553e21").unwrap();
        let edge = Some(revoke.as_str());
        let issued = grant.receipt(&grant.command, false, None).unwrap();
        assert_eq!(
            issued,
            json!({"command_id":grant.command.as_str(),"grant_id":grant.id,
            "grant_fingerprint":grant.fingerprint,"revoked":false})
        );
        let mut after = issued;
        after["revoked"] = json!(true);
        assert_eq!(
            grant.receipt(&grant.command, false, edge),
            Ok(after.clone())
        );
        after["command_id"] = json!(revoke.as_str());
        assert_eq!(grant.receipt(&revoke, true, edge), Ok(after));
        assert_eq!(grant.receipt(&revoke, false, edge), Err(Error::Corrupt));
        assert_eq!(
            grant.receipt(&grant.command, true, edge),
            Err(Error::Corrupt)
        );
        assert_eq!(
            grant.receipt(&revoke, true, None),
            Err(Error::MissingEvidence)
        );
        let mut request = json!({"grant":grant.fingerprint});
        assert_eq!(grant.check_stage("research", &request), Ok(()));
        assert_eq!(grant.check_stage("other", &request), Err(Error::Denied));
        request["grant"] = json!("d".repeat(64));
        assert_eq!(grant.check_stage("research", &request), Err(Error::Denied));
    }

    #[test]
    fn staged_revision_binds_parent_without_changing_initial_intent() {
        let command = CommandId::parse("27571d59-290f-41c1-ad0f-f9944b553e21").unwrap();
        let grant = grant();
        let mut proposal = StageFactorProposal {
            origin: ProposalOrigin {
                session_id: CommandId::parse("cba193dd-caf1-4132-b358-fe19a36c659a").unwrap(),
                event_fingerprint: "1".repeat(64),
                result_fingerprint: "2".repeat(64),
                workflow_fingerprint: "3".repeat(64),
                model_revision: "4".repeat(64),
            },
            asset_name: "price_close".into(),
            source_text: r#"{"factor_set":"onlyalpha.private","factor_set_version":"1","name":"price_close","description":"Closed price","expression":"$close"}"#.into(),
            display_name: "收盘价".into(),
            usage_summary: "观察收盘价".into(),
            hypothesis: "使用已闭合的收盘价".into(),
            expected_proposal_fingerprint: None,
            expected_revision_fingerprint: None,
            expected_draft_fingerprint: None,
            expected_display_fingerprint: None,
        };
        let mut initial = stage_body(&proposal).unwrap();
        assert!(initial.get("expected_revision_fingerprint").is_none());
        let first = snapshot_body(&grant, &command, &initial).unwrap();
        assert_eq!(
            first["preview"]["draft"].get("base_revision_fingerprint"),
            Some(&Value::Null)
        );
        for (file, source) in crate::factor_build::macd::MEMBERS {
            let mut member = initial.clone();
            member["candidate"]["asset_name"] = json!(file.strip_suffix(".json").unwrap());
            member["candidate"]["source_text"] = json!(source);
            let pinned = snapshot_body(&grant, &command, &member).unwrap();
            assert_eq!(pinned["preview"]["draft"]["source_text"], source);
            member["candidate"]["source_text"] =
                json!(source.replace("onlyalpha.talib.indicators", "different"));
            assert!(snapshot_body(&grant, &command, &member).is_err());
        }
        initial["expected_revision_fingerprint"] = Value::Null;
        assert_eq!(
            snapshot_body(&grant, &command, &initial),
            Err(Error::Corrupt)
        );
        proposal.expected_revision_fingerprint = Some("A".repeat(64));
        assert_eq!(stage_body(&proposal), Err(Error::Invalid));
        let parent = "f".repeat(64);
        proposal.expected_revision_fingerprint = Some(parent.clone());
        proposal.expected_proposal_fingerprint = Some(fingerprint(&first).unwrap());
        proposal.expected_draft_fingerprint =
            Some(text(&first["preview"], "draft_fingerprint").unwrap().into());
        proposal.expected_display_fingerprint = Some("e".repeat(64));
        let revised = stage_body(&proposal).unwrap();
        let next = snapshot_body(&grant, &command, &revised).unwrap();
        crate::admission::authoring::assert_proposal_review(next.clone(), &revised);
        assert_eq!(next["factor_id"], first["factor_id"]);
        assert_eq!(
            next["preview"]["draft"]["base_revision_fingerprint"],
            parent
        );
        assert_ne!(
            next["preview"]["draft_fingerprint"],
            first["preview"]["draft_fingerprint"]
        );
        assert_ne!(fingerprint(&first).unwrap(), fingerprint(&next).unwrap());
    }
}
