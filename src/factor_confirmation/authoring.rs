use onlyalpha_json::{Value, json};
use std::collections::BTreeSet;
use tokio_postgres::Transaction;

use super::records::{
    Accepted, Intent, Stamp, authoring_child, db, decode, digest, encode, fingerprint, text,
};
use super::{ConfirmedFactor, Error, PublishedFactor, Result};
use crate::admission::CommandId;

const SAVE: &str = "SAVE_PRIVATE_FACTOR_DRAFT";
const DISPLAY: &str = "UPDATE_PRIVATE_FACTOR_DISPLAY";
const PUBLISH: &str = "PUBLISH_PRIVATE_FACTOR_REVISION";

pub(super) struct AuthoringState {
    existed: bool,
    current_revision: Option<String>,
    draft: Value,
    draft_fingerprint: Option<String>,
    display: Value,
    display_fingerprint: Option<String>,
}

impl AuthoringState {
    fn edit_bases(
        &self,
        id: &str,
        head: Option<&str>,
        saved: Option<&ConfirmedFactor>,
    ) -> Result<Value> {
        if self.existed != saved.is_some() {
            return Err(Error::MissingEvidence);
        }
        if let Some(saved) = saved
            && (saved.factor_id != id
                || head.is_none()
                || self.draft_fingerprint.as_deref() != Some(&saved.draft_fingerprint)
                || self.display_fingerprint.as_deref() != Some(&saved.display_fingerprint))
        {
            return Err(Error::Corrupt);
        }
        Ok(json!({
            "factor_id":id, "expected_proposal_fingerprint":head,
            "expected_revision_fingerprint":self.current_revision,
            "expected_draft_fingerprint":self.draft_fingerprint,
            "expected_display_fingerprint":self.display_fingerprint,
        }))
    }

    pub(super) fn verify_bases(&self, snapshot: &Value) -> Result<()> {
        if snapshot["preview"]["draft"]["base_revision_fingerprint"] != json!(self.current_revision)
            || snapshot["expected_draft_fingerprint"] != json!(self.draft_fingerprint)
            || snapshot["expected_display_fingerprint"] != json!(self.display_fingerprint)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn verify_publication(&self, factor: &ConfirmedFactor) -> Result<()> {
        if self.current_revision != factor.base_revision_fingerprint
            || self.draft_fingerprint.as_deref() != Some(&factor.draft_fingerprint)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

pub(super) async fn load_authoring(
    tx: &Transaction<'_>,
    id: &str,
    owner: &str,
) -> Result<AuthoringState> {
    authoring_state(tx, id, owner, true).await
}

/// 只在同一只读快照内组合当前编辑基线。历史提案与已发布版本各有自己的身份。
pub(super) async fn current_bases(tx: &Transaction<'_>, owner: &str, id: &str) -> Result<Value> {
    let head = super::verified_head(tx, id, owner).await?;
    let saved = match head.latest_confirmation {
        Some((proposal, command)) => {
            let confirmed = super::load_confirmation(tx, owner, &command).await?;
            if confirmed.proposal_fingerprint != proposal {
                return Err(Error::Corrupt);
            }
            Some(confirmed)
        }
        None => None,
    };
    authoring_state(tx, id, owner, false).await?.edit_bases(
        id,
        head.fingerprint.as_deref(),
        saved.as_ref(),
    )
}

async fn authoring_state(
    tx: &Transaction<'_>,
    id: &str,
    owner: &str,
    lock: bool,
) -> Result<AuthoringState> {
    const QUERY: &str = "SELECT a.schema_version, a.current_revision_fingerprint, d.base_revision_fingerprint, \
                d.payload::text, d.schema_version, n.payload::text, n.fingerprint, n.schema_version, \
                (SELECT count(*) FROM public.private_factor_revision v WHERE v.factor_id=a.factor_id) \
         FROM public.private_factor_asset a LEFT JOIN public.private_factor_draft d USING (factor_id) \
         LEFT JOIN public.private_factor_display n USING (factor_id) WHERE a.factor_id=$1";
    let locked = lock.then(|| format!("{QUERY} FOR UPDATE OF a"));
    let row = tx
        .query_opt(locked.as_deref().unwrap_or(QUERY), &[&id])
        .await
        .map_err(db)?;
    let Some(row) = row else {
        return Ok(AuthoringState {
            existed: false,
            current_revision: None,
            draft: Value::Null,
            draft_fingerprint: None,
            display: Value::Null,
            display_fingerprint: None,
        });
    };
    let draft = decode(
        row.get::<_, Option<&str>>(3)
            .ok_or(Error::MissingEvidence)?,
    )?;
    let display = decode(
        row.get::<_, Option<&str>>(5)
            .ok_or(Error::MissingEvidence)?,
    )?;
    let draft_fingerprint = fingerprint(&draft)?;
    let display_fingerprint = fingerprint(&display)?;
    if row.get::<_, i32>(0) != 1
        || row.get::<_, Option<i32>>(4) != Some(1)
        || row.get::<_, Option<i32>>(7) != Some(1)
        || row.get::<_, Option<&str>>(6) != Some(display_fingerprint.as_str())
        || draft.get("base_revision_fingerprint") != Some(&json!(row.get::<_, Option<&str>>(2)))
        || text(&draft, "factor_id")? != id
        || !valid_display(&display, id)
    {
        return Err(Error::Corrupt);
    }
    // 写入前在谱系锁内证明当前指针覆盖所有既有版本，拒绝指针回退或分叉。
    let current_revision: Option<String> = row.get(1);
    let depth = verify_parents(tx, owner, id, current_revision.as_deref()).await?;
    if row.get::<_, i64>(8) != depth as i64 {
        return Err(Error::Corrupt);
    }
    Ok(AuthoringState {
        existed: true,
        current_revision,
        draft,
        draft_fingerprint: Some(draft_fingerprint),
        display,
        display_fingerprint: Some(display_fingerprint),
    })
}

fn valid_display(display: &Value, id: &str) -> bool {
    display["schema_version"].as_i64() == Some(1)
        && display["factor_id"].as_str() == Some(id)
        && display["display_name"].as_str().is_some()
        && display["usage_summary"].as_str().is_some()
        && display["version"]
            .as_u64()
            .is_some_and(|version| version > 0)
}

fn make_display(id: &str, preview: &Value, version: u64) -> Value {
    json!({"schema_version":1,"factor_id":id,"version":version,
        "display_name":preview["name"],"usage_summary":preview["purpose"]})
}

fn save_intent<'a>(save: &'a CommandId, owner: &'a str, snapshot: &Value) -> Result<Intent<'a>> {
    let preview = &snapshot["preview"];
    let initial_display = if snapshot["expected_display_fingerprint"].is_null() {
        json!({"display_name":preview["name"],"usage_summary":preview["purpose"]})
    } else {
        Value::Null
    };
    Intent::authoring(
        save,
        SAVE,
        owner,
        json!({
            "operation":"SAVE","owner":owner,"factor_id":snapshot["factor_id"],
            "expected_draft_fingerprint":snapshot["expected_draft_fingerprint"],"draft":preview["draft"],
            "initial_display":initial_display,
        }),
    )
}

fn display_intent<'a>(
    command: &'a CommandId,
    owner: &'a str,
    snapshot: &Value,
) -> Result<Intent<'a>> {
    Intent::authoring(
        command,
        DISPLAY,
        owner,
        json!({
            "operation":"DISPLAY","owner":owner,"factor_id":snapshot["factor_id"],
            "expected_display_fingerprint":snapshot["expected_display_fingerprint"],
            "display_name":snapshot["preview"]["name"],"usage_summary":snapshot["preview"]["purpose"],"actor_id":owner,
        }),
    )
}

fn draft_state(snapshot: &Value, before: &Value) -> Result<(Value, Value, Option<Value>)> {
    let id = text(snapshot, "factor_id")?;
    let preview = &snapshot["preview"];
    let draft = &preview["draft"];
    if preview["draft_fingerprint"] != json!(fingerprint(draft)?) {
        return Err(Error::Corrupt);
    }
    let (after_save, change) = if before.is_null() {
        if !snapshot["expected_display_fingerprint"].is_null() {
            return Err(Error::Corrupt);
        }
        (make_display(id, preview, 1), None)
    } else {
        if !valid_display(before, id)
            || snapshot["expected_display_fingerprint"] != json!(fingerprint(before)?)
        {
            return Err(Error::Corrupt);
        }
        let change = if before["display_name"] != preview["name"]
            || before["usage_summary"] != preview["purpose"]
        {
            let version = before["version"]
                .as_u64()
                .and_then(|version| version.checked_add(1))
                .ok_or(Error::Corrupt)?;
            Some(make_display(id, preview, version))
        } else {
            None
        };
        (before.clone(), change)
    };
    let effect = json!({"draft":draft,"draft_fingerprint":preview["draft_fingerprint"],
        "display_before":before,"display":after_save,"display_fingerprint":fingerprint(&after_save)?});
    Ok((after_save, effect, change))
}

fn child_effect(command: &CommandId, accepted: &Accepted) -> Value {
    json!({"command_id":command.as_str(),"fingerprint":accepted.fingerprint})
}

fn display_effect(display: &Value) -> Result<Value> {
    Ok(json!({"display":display,"display_fingerprint":fingerprint(display)?}))
}

pub(super) struct Saved {
    pub(super) authoring: Value,
    pub(super) display_authoring: Value,
}

pub(super) async fn save_draft(
    tx: &Transaction<'_>,
    snapshot: &Value,
    save: &CommandId,
    display: &CommandId,
    owner: &str,
) -> Result<Saved> {
    let id = text(snapshot, "factor_id")?;
    let current = load_authoring(tx, id, owner).await?;
    current.verify_bases(snapshot)?;
    let save_intent = save_intent(save, owner, snapshot)?;
    let display_intent = display_intent(display, owner, snapshot)?;
    if save_intent.read(tx).await?.is_some() || display_intent.read(tx).await?.is_some() {
        return Err(Error::Conflict);
    }
    let (display_after_save, save_effect, changed_display) =
        draft_state(snapshot, &current.display)?;
    if !current.existed {
        tx.query_one("SELECT pg_advisory_xact_lock(hashtextextended('ONLYALPHA_PRIVATE_FACTOR_INVENTORY',0))", &[]).await.map_err(db)?;
        let count: i64 = tx.query_one("SELECT count(*) FROM (SELECT 1 FROM public.private_factor_asset LIMIT 200) inventory", &[]).await.map_err(db)?.get(0);
        if count >= 200 {
            return Err(Error::Unavailable);
        }
        tx.execute(
            "INSERT INTO public.private_factor_asset (factor_id,schema_version) VALUES ($1,1)",
            &[&id],
        )
        .await
        .map_err(db)?;
        tx.execute("INSERT INTO public.private_factor_display (factor_id,payload,fingerprint,schema_version) VALUES ($1,$2::text::jsonb,$3,1)",
            &[&id,&encode(&display_after_save)?,&fingerprint(&display_after_save)?]).await.map_err(db)?;
    }
    let draft = &snapshot["preview"]["draft"];
    tx.execute("INSERT INTO public.private_factor_draft (factor_id,base_revision_fingerprint,payload,schema_version) VALUES ($1,$2,$3::text::jsonb,1) \
         ON CONFLICT (factor_id) DO UPDATE SET base_revision_fingerprint=EXCLUDED.base_revision_fingerprint,payload=EXCLUDED.payload",
        &[&id,&current.current_revision,&encode(draft)?]).await.map_err(db)?;
    let stamp = Stamp::now(tx).await?;
    let saved = save_intent.finish(tx, save_effect, &stamp).await?;
    let display_authoring = if let Some(change) = changed_display {
        tx.execute("UPDATE public.private_factor_display SET payload=$2::text::jsonb,fingerprint=$3 WHERE factor_id=$1", &[&id,&encode(&change)?,&fingerprint(&change)?]).await.map_err(db)?;
        child_effect(
            display,
            &display_intent
                .finish(tx, display_effect(&change)?, &stamp)
                .await?,
        )
    } else {
        Value::Null
    };
    Ok(Saved {
        authoring: child_effect(save, &saved),
        display_authoring,
    })
}

pub(super) struct VerifiedDraft {
    pub(super) draft_fingerprint: String,
    pub(super) display_fingerprint: String,
}

pub(super) async fn verify_saved_draft(
    tx: &Transaction<'_>,
    confirmation: &CommandId,
    snapshot: &Value,
    owner: &str,
    effect: &Value,
) -> Result<VerifiedDraft> {
    let save = authoring_child(confirmation, "save")?;
    let display = authoring_child(confirmation, "display")?;
    let saved = save_intent(&save, owner, snapshot)?
        .read(tx)
        .await?
        .ok_or(Error::MissingEvidence)?;
    let (_, expected, changed_display) = draft_state(snapshot, &saved.effect["display_before"])?;
    if saved.effect != expected || effect["authoring"] != child_effect(&save, &saved) {
        return Err(Error::Corrupt);
    }
    let read_display = display_intent(&display, owner, snapshot)?.read(tx).await?;
    let display_fingerprint = match (changed_display, read_display) {
        (Some(change), Some(original))
            if original.effect == display_effect(&change)?
                && effect["display_authoring"] == child_effect(&display, &original) =>
        {
            text(&original.effect, "display_fingerprint")?.to_owned()
        }
        (None, None) if effect["display_authoring"].is_null() => {
            text(&saved.effect, "display_fingerprint")?.to_owned()
        }
        (Some(_), None) => return Err(Error::MissingEvidence),
        _ => return Err(Error::Corrupt),
    };
    Ok(VerifiedDraft {
        draft_fingerprint: text(&saved.effect, "draft_fingerprint")?.to_owned(),
        display_fingerprint,
    })
}

pub(super) struct Publish<'a> {
    pub(super) intent: Intent<'a>,
    confirmed: &'a ConfirmedFactor,
    command: &'a CommandId,
}

impl<'a> Publish<'a> {
    pub(super) fn new(command: &'a CommandId, factor: &'a ConfirmedFactor) -> Result<Self> {
        // 调用方已按主体核实原确认。确认和发布分属两张结果表，不能把复用命令误判为缺证。
        if command == &factor.command_id {
            return Err(Error::Conflict);
        }
        let intent = Intent::authoring(
            command,
            PUBLISH,
            &factor.owner,
            json!({
                "operation":"PUBLISH","owner":factor.owner,"factor_id":factor.factor_id,
                "expected_draft_fingerprint":factor.draft_fingerprint,"confirmation_command_id":factor.command_id.as_str(),
                "proposal_fingerprint":factor.proposal_fingerprint,
            }),
        )?;
        Ok(Self {
            intent,
            confirmed: factor,
            command,
        })
    }
}

fn revision(draft: &Value, factor: &ConfirmedFactor) -> Result<(Value, String)> {
    if draft["base_revision_fingerprint"] != json!(factor.base_revision_fingerprint)
        || draft["factor_id"] != factor.factor_id
        || fingerprint(draft)? != factor.draft_fingerprint
    {
        return Err(Error::Corrupt);
    }
    let record = json!({
        "schema_version":1,"factor_id":factor.factor_id,"owner":factor.owner,
        "confirmation_command_id":factor.command_id.as_str(),"proposal_fingerprint":factor.proposal_fingerprint,
        "asset_name":draft["asset_name"],"source_text":draft["source_text"],"source_sha256":draft["source_sha256"],
        "canonical_expression":draft["canonical_expression"],"expression_fingerprint":draft["expression_fingerprint"],
        "allowed_inputs":draft["allowed_inputs"],"parent_revision_fingerprint":factor.base_revision_fingerprint,
    });
    let pin = fingerprint(
        &json!({"contract":"ONLYALPHA_NATIVE_PRIVATE_FACTOR_REVISION_V1","revision":record}),
    )?;
    let mut record = record;
    record["revision_fingerprint"] = json!(pin);
    Ok((record, pin))
}

pub(super) async fn publish(
    tx: &Transaction<'_>,
    publish: &Publish<'_>,
) -> Result<PublishedFactor> {
    let factor = publish.confirmed;
    let current = load_authoring(tx, &factor.factor_id, &factor.owner).await?;
    current.verify_publication(factor)?;
    let (revision, pin) = revision(&current.draft, factor)?;
    tx.execute(
        "INSERT INTO public.private_factor_revision (revision_fingerprint,factor_id,parent_revision_fingerprint,source_text,source_sha256,payload,schema_version) \
         VALUES ($1,$2,$3,$4,$5,$6::text::jsonb,1)",
        &[&pin,&factor.factor_id,&factor.base_revision_fingerprint,&text(&revision,"source_text")?,&text(&revision,"source_sha256")?,&encode(&revision)?],
    ).await.map_err(db)?;
    tx.execute(
        "UPDATE public.private_factor_asset SET current_revision_fingerprint=$2 WHERE factor_id=$1",
        &[&factor.factor_id, &pin],
    )
    .await
    .map_err(db)?;
    let stamp = Stamp::now(tx).await?;
    let original = publish
        .intent
        .finish(tx, json!({"revision_fingerprint":pin}), &stamp)
        .await?;
    // load_authoring 已在同一事务的谱系锁内核对了完整父链。
    read_revision(tx, publish, &original).await
}

pub(super) async fn read_publication(
    tx: &Transaction<'_>,
    publish: &Publish<'_>,
    original: &Accepted,
) -> Result<PublishedFactor> {
    let published = read_revision(tx, publish, original).await?;
    verify_parents(
        tx,
        published.owner_subject_id(),
        published.factor_id(),
        published.parent_revision_fingerprint(),
    )
    .await?;
    Ok(published)
}

pub(super) async fn read_confirmation(
    tx: &Transaction<'_>,
    owner: &str,
    command: &CommandId,
) -> Result<ConfirmedFactor> {
    let confirmed = super::proposals::load_confirmation(tx, owner, command).await?;
    verify_parents(
        tx,
        owner,
        &confirmed.factor_id,
        confirmed.base_revision_fingerprint.as_deref(),
    )
    .await?;
    Ok(confirmed)
}

// 历史读取只沿所选版本的父链回溯，不要求它仍是当前版本。每个父版本必须有唯一的
// 发布、人工确认和完整的原草稿证据。逐个重开避免递归和保留整条谱系的源码。
async fn verify_parents(
    tx: &Transaction<'_>,
    owner: &str,
    id: &str,
    parent: Option<&str>,
) -> Result<usize> {
    let mut seen = BTreeSet::new();
    let mut next = parent.map(str::to_owned);
    while let Some(pin) = next {
        let rows = tx
            .query(
                "SELECT command_id::text,payload->'request'->>'confirmation_command_id' \
             FROM public.private_factor_authoring_outcome \
             WHERE factor_id=$1 AND payload->'effect'->>'revision_fingerprint'=$2 LIMIT 2",
                &[&id, &pin],
            )
            .await
            .map_err(db)?;
        let row = match rows.as_slice() {
            [row] => row,
            [] => return Err(Error::MissingEvidence),
            _ => return Err(Error::Corrupt),
        };
        let command = CommandId::parse(row.get(0)).map_err(|_| Error::Corrupt)?;
        let confirmation = CommandId::parse(row.get::<_, Option<&str>>(1).ok_or(Error::Corrupt)?)
            .map_err(|_| Error::Corrupt)?;
        let confirmed = super::proposals::load_confirmation(tx, owner, &confirmation).await?;
        let publish = Publish::new(&command, &confirmed)?;
        let accepted = publish
            .intent
            .read(tx)
            .await?
            .ok_or(Error::MissingEvidence)?;
        let prior = read_revision(tx, &publish, &accepted).await?;
        next = parent_link(owner, id, &pin, prior, &mut seen)?;
    }
    Ok(seen.len())
}

fn parent_link(
    owner: &str,
    id: &str,
    pin: &str,
    prior: PublishedFactor,
    seen: &mut BTreeSet<String>,
) -> Result<Option<String>> {
    if prior.owner_subject_id() != owner
        || prior.factor_id() != id
        || prior.revision_fingerprint() != pin
        || seen.len() >= super::proposals::MAX_PROPOSAL_CHAIN
        || !seen.insert(prior.revision_fingerprint)
    {
        return Err(Error::Corrupt);
    }
    Ok(prior.confirmed.base_revision_fingerprint)
}

async fn read_revision(
    tx: &Transaction<'_>,
    publish: &Publish<'_>,
    original: &Accepted,
) -> Result<PublishedFactor> {
    let factor = publish.confirmed;
    let pin = text(&original.effect, "revision_fingerprint")?;
    if original.effect != json!({"revision_fingerprint":pin}) {
        return Err(Error::Corrupt);
    }
    let row = tx.query_opt("SELECT factor_id,parent_revision_fingerprint,source_text,source_sha256,payload::text,schema_version \
         FROM public.private_factor_revision WHERE revision_fingerprint=$1", &[&pin]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    let stored = decode(row.get(4))?;
    let snapshot =
        super::proposals::load_snapshot(tx, &factor.proposal_fingerprint, &factor.owner).await?;
    let draft = &snapshot["preview"]["draft"];
    let (expected, expected_pin) = revision(draft, factor)?;
    let source: &str = row.get(2);
    let source_sha256: &str = row.get(3);
    if expected != stored
        || expected_pin != pin
        || row.get::<_, &str>(0) != factor.factor_id
        || row.get::<_, Option<&str>>(1) != factor.base_revision_fingerprint.as_deref()
        || row.get::<_, i32>(5) != 1
        || text(&stored, "source_text")? != source
        || text(&stored, "source_sha256")? != source_sha256
        || digest(source.as_bytes()) != source_sha256
    {
        return Err(Error::Corrupt);
    }
    Ok(PublishedFactor {
        confirmed: factor.clone(),
        publication_command: publish.command.clone(),
        revision_fingerprint: pin.to_owned(),
        source_sha256: source_sha256.to_owned(),
        source_text: source.to_owned(),
        asset_name: text(&stored, "asset_name")?.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // 只模拟已核准的命令和草稿，用来核对原件身份和并发基线，不代替实库回执。
    fn draft(parent: Option<&str>) -> (Value, ConfirmedFactor) {
        let mut factor = PublishedFactor::test_publication("price", "$close").confirmed;
        factor.base_revision_fingerprint = parent.map(str::to_owned);
        let draft = json!({
            "schema_version":1,"factor_id":factor.factor_id,"base_revision_fingerprint":parent,
            "asset_name":"price","source_text":"$close","source_sha256":digest(b"$close"),
            "canonical_expression":"$close","expression_fingerprint":"d".repeat(64),
            "allowed_inputs":["close"],"hypothesis":"收盘价",
        });
        factor.draft_fingerprint = fingerprint(&draft).unwrap();
        (draft, factor)
    }

    #[test]
    fn revision_preserves_the_first_publication_and_binds_each_parent() {
        let (first, confirmed) = draft(None);
        let (record, root) = revision(&first, &confirmed).unwrap();
        let original = json!({
            "schema_version":1,"factor_id":"private.factor.price","owner":"offline",
            "confirmation_command_id":"cba193dd-caf1-4132-b358-fe19a36c659a",
            "proposal_fingerprint":"a".repeat(64),"asset_name":"price",
            "source_text":"$close","source_sha256":digest(b"$close"),
            "canonical_expression":"$close","expression_fingerprint":"d".repeat(64),
            "allowed_inputs":["close"],"parent_revision_fingerprint":null,
        });
        assert_eq!(
            root,
            fingerprint(&json!({"contract":"ONLYALPHA_NATIVE_PRIVATE_FACTOR_REVISION_V1","revision":original})).unwrap()
        );
        assert_eq!(record["revision_fingerprint"], root);
        let (mut second, next) = draft(Some(&root));
        let (updated, child) = revision(&second, &next).unwrap();
        assert_eq!(updated["parent_revision_fingerprint"], root);
        assert_ne!(child, root);
        assert_eq!(revision(&first, &confirmed).unwrap(), (record, root));
        assert_eq!(revision(&first, &next), Err(Error::Corrupt));
        second["source_text"] = json!("$open");
        assert_eq!(revision(&second, &next), Err(Error::Corrupt));
    }

    #[test]
    fn edit_bases_keep_pending_head_and_confirmed_draft_separate() {
        let (draft, confirmed) = draft(None);
        let id = &confirmed.factor_id;
        let mut state = AuthoringState {
            existed: false,
            current_revision: None,
            draft: Value::Null,
            draft_fingerprint: None,
            display: Value::Null,
            display_fingerprint: None,
        };
        let empty = json!({"factor_id":id,"expected_proposal_fingerprint":null,
            "expected_revision_fingerprint":null,"expected_draft_fingerprint":null,
            "expected_display_fingerprint":null});
        assert_eq!(state.edit_bases(id, None, None), Ok(empty.clone()));
        let pending = "c".repeat(64);
        let mut expected = empty;
        expected["expected_proposal_fingerprint"] = json!(pending);
        assert_eq!(
            state.edit_bases(id, Some(&pending), None),
            Ok(expected.clone())
        );
        assert_eq!(
            state.edit_bases(id, Some(&pending), Some(&confirmed)),
            Err(Error::MissingEvidence)
        );
        state.existed = true;
        state.draft = draft;
        state.draft_fingerprint = Some(confirmed.draft_fingerprint.clone());
        state.display_fingerprint = Some(confirmed.display_fingerprint.clone());
        state.current_revision = Some("e".repeat(64));
        expected["expected_revision_fingerprint"] = json!(state.current_revision);
        expected["expected_draft_fingerprint"] = json!(confirmed.draft_fingerprint);
        expected["expected_display_fingerprint"] = json!(confirmed.display_fingerprint);
        let check = |state: &AuthoringState| state.edit_bases(id, Some(&pending), Some(&confirmed));
        assert_eq!(check(&state), Ok(expected));
        assert_eq!(
            state.edit_bases(id, Some(&pending), None),
            Err(Error::MissingEvidence)
        );
        assert_eq!(
            state.edit_bases(id, None, Some(&confirmed)),
            Err(Error::Corrupt)
        );
        state.display_fingerprint = Some("f".repeat(64));
        assert_eq!(check(&state), Err(Error::Corrupt));
        state.display_fingerprint = Some(confirmed.display_fingerprint.clone());
        state.draft_fingerprint = Some("b".repeat(64));
        assert_eq!(check(&state), Err(Error::Corrupt));
    }

    #[test]
    fn revised_drafts_require_current_revision_draft_and_display() {
        let base = "e".repeat(64);
        let (draft, confirmed) = draft(Some(&base));
        let mut state = AuthoringState {
            existed: true,
            current_revision: Some(base),
            draft,
            draft_fingerprint: Some(confirmed.draft_fingerprint.clone()),
            display: Value::Null,
            display_fingerprint: Some(confirmed.display_fingerprint.clone()),
        };
        let snapshot = json!({
            "preview":{"draft":state.draft},
            "expected_draft_fingerprint":state.draft_fingerprint,
            "expected_display_fingerprint":state.display_fingerprint,
        });
        assert_eq!(state.verify_bases(&snapshot), Ok(()));
        assert_eq!(state.verify_publication(&confirmed), Ok(()));
        for key in ["expected_draft_fingerprint", "expected_display_fingerprint"] {
            let mut stale = snapshot.clone();
            stale[key] = Value::Null;
            assert_eq!(state.verify_bases(&stale), Err(Error::Conflict));
        }
        // 发布推进时草稿字节可以不变。第二次确认或另一个发布命令都不能复用旧基线。
        state.current_revision = Some("f".repeat(64));
        assert_eq!(state.verify_bases(&snapshot), Err(Error::Conflict));
        assert_eq!(state.verify_publication(&confirmed), Err(Error::Conflict));
        state.current_revision = confirmed.base_revision_fingerprint.clone();
        state.draft_fingerprint = Some("0".repeat(64));
        assert_eq!(state.verify_publication(&confirmed), Err(Error::Conflict));
    }

    #[test]
    fn parents_reject_cross_owner_cross_factor_substitution_and_cycles() {
        let first = PublishedFactor::test_publication("price", "$close");
        let mut second = PublishedFactor::test_publication("price", "$open");
        let pin = first.revision_fingerprint();
        let id = first.factor_id();
        second.confirmed.base_revision_fingerprint = Some(pin.into());
        assert_eq!(first.parent_revision_fingerprint(), None);
        assert_eq!(second.parent_revision_fingerprint(), Some(pin));
        let mut seen = BTreeSet::new();
        for (owner, factor, expected) in [
            ("other", id, pin),
            ("offline", "private.factor.other", pin),
            ("offline", id, second.revision_fingerprint()),
        ] {
            assert_eq!(
                parent_link(owner, factor, expected, first.clone(), &mut seen),
                Err(Error::Corrupt)
            );
        }
        let prior = parent_link(
            "offline",
            id,
            second.revision_fingerprint(),
            second.clone(),
            &mut seen,
        )
        .unwrap();
        assert_eq!(prior.as_deref(), Some(pin));
        assert_eq!(
            parent_link("offline", id, pin, first.clone(), &mut seen),
            Ok(None)
        );
        assert_eq!(
            parent_link("offline", id, pin, first.clone(), &mut seen),
            Err(Error::Corrupt)
        );
    }
}
