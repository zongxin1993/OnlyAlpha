use onlyalpha_json::{Value, json};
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
    pub(super) fn verify_bases(&self, snapshot: &Value) -> Result<()> {
        if self.current_revision.is_some()
            || snapshot["expected_draft_fingerprint"] != json!(self.draft_fingerprint)
            || snapshot["expected_display_fingerprint"] != json!(self.display_fingerprint)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

pub(super) async fn load_authoring(tx: &Transaction<'_>, id: &str) -> Result<AuthoringState> {
    let row = tx.query_opt(
        "SELECT a.schema_version, a.current_revision_fingerprint, d.base_revision_fingerprint, \
                d.payload::text, d.schema_version, n.payload::text, n.fingerprint, n.schema_version \
         FROM public.private_factor_asset a LEFT JOIN public.private_factor_draft d USING (factor_id) \
         LEFT JOIN public.private_factor_display n USING (factor_id) WHERE a.factor_id=$1 FOR UPDATE OF a",
        &[&id],
    ).await.map_err(db)?;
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
        || row.get::<_, Option<&str>>(2) != draft["base_revision_fingerprint"].as_str()
        || text(&draft, "factor_id")? != id
        || !valid_display(&display, id)
    {
        return Err(Error::Corrupt);
    }
    Ok(AuthoringState {
        existed: true,
        current_revision: row.get(1),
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
    let current = load_authoring(tx, id).await?;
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
    tx.execute("INSERT INTO public.private_factor_draft (factor_id,base_revision_fingerprint,payload,schema_version) VALUES ($1,NULL,$2::text::jsonb,1) \
         ON CONFLICT (factor_id) DO UPDATE SET base_revision_fingerprint=NULL,payload=EXCLUDED.payload",
        &[&id,&encode(draft)?]).await.map_err(db)?;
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
    let record = json!({
        "schema_version":1,"factor_id":factor.factor_id,"owner":factor.owner,
        "confirmation_command_id":factor.command_id.as_str(),"proposal_fingerprint":factor.proposal_fingerprint,
        "asset_name":draft["asset_name"],"source_text":draft["source_text"],"source_sha256":draft["source_sha256"],
        "canonical_expression":draft["canonical_expression"],"expression_fingerprint":draft["expression_fingerprint"],
        "allowed_inputs":draft["allowed_inputs"],"parent_revision_fingerprint":null,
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
    let current = load_authoring(tx, &factor.factor_id).await?;
    if current.current_revision.is_some()
        || current.draft_fingerprint.as_deref() != Some(&factor.draft_fingerprint)
    {
        return Err(Error::Conflict);
    }
    let (revision, pin) = revision(&current.draft, factor)?;
    tx.execute(
        "INSERT INTO public.private_factor_revision (revision_fingerprint,factor_id,parent_revision_fingerprint,source_text,source_sha256,payload,schema_version) \
         VALUES ($1,$2,NULL,$3,$4,$5::text::jsonb,1)",
        &[&pin,&factor.factor_id,&text(&revision,"source_text")?,&text(&revision,"source_sha256")?,&encode(&revision)?],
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
    read_publication(tx, publish, &original).await
}

pub(super) async fn read_publication(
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
        || row.get::<_, Option<&str>>(1).is_some()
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
