//! 已发布修订只向上追溯。改稿和查回草稿还要核实当前指针覆盖本策略的全部修订。
use super::*;
use std::collections::BTreeSet;

fn parent_link(
    subject: &AuthenticatedSubject,
    id: &str,
    hash: &str,
    record: &Value,
    seen: &mut BTreeSet<String>,
) -> Result<Option<String>> {
    if record["strategy_id"] != id
        || record["owner"] != subject.id()
        || canonical(record)?.1 != hash
        || !seen.insert(hash.to_owned())
    {
        return Err(Error::Corrupt);
    }
    let parent = record
        .get("parent_revision_fingerprint")
        .ok_or(Error::Corrupt)?;
    if parent.is_null() {
        return Ok(None);
    }
    let next = pin(parent).map_err(|_| Error::Corrupt)?;
    if seen.contains(next) {
        return Err(Error::Corrupt);
    }
    Ok(Some(next.to_owned()))
}

// 每代从原发布和原保存回执重建，保留指定版本和已访问的摘要，不积存历史回调。
async fn lineage(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
    hash: &str,
) -> Result<(Value, BTreeSet<String>)> {
    let mut seen = BTreeSet::new();
    let first = read_revision(tx, subject, id, hash).await?;
    let mut parent = parent_link(subject, id, hash, &first, &mut seen)?;
    while let Some(next) = parent {
        let prior = read_revision(tx, subject, id, &next)
            .await
            .map_err(|error| {
                if error == Error::Denied {
                    Error::MissingEvidence
                } else {
                    error
                }
            })?;
        parent = parent_link(subject, id, &next, &prior, &mut seen)?;
    }
    Ok((first, seen))
}

pub(super) async fn original_revision(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
    hash: &str,
) -> Result<Value> {
    Ok(lineage(tx, subject, id, hash).await?.0)
}

pub(super) struct AuthoringState {
    pub(super) current: Option<String>,
    pub(super) draft: Value,
    pub(super) digest: String,
    versions: BTreeSet<String>,
}

impl AuthoringState {
    fn check_head(&self, head: Option<&Value>, count: i64) -> Result<()> {
        // 外键只能证明目标存在。全量计数才能排除指针回退、断链和分叉。
        if usize::try_from(count).ok() != Some(self.versions.len()) {
            return Err(Error::Corrupt);
        }
        // 发布沿用原草稿，下一次保存前其基线仍是上一版，不能再次发布。
        if self.draft["base_revision_fingerprint"] != json!(self.current)
            && !head.is_some_and(|h| h == &revision(&self.draft, &self.digest))
        {
            return Err(Error::Corrupt);
        }
        Ok(())
    }

    pub(super) fn observation(&self, draft: Value, digest: &str) -> Result<Value> {
        let base = &draft["base_revision_fingerprint"];
        if !base.is_null()
            && !self
                .versions
                .contains(pin(base).map_err(|_| Error::Corrupt)?)
        {
            return Err(Error::Corrupt);
        }
        let current = digest == self.digest;
        Ok(json!({
            "strategy_id":draft["strategy_id"], "command_id":draft["save_command_id"],
            "draft_fingerprint":digest, "draft":draft,
            "current_revision_fingerprint":self.current, "current_draft_fingerprint":self.digest,
            "is_current_draft":current, "is_unpublished_current_draft":current && *base == json!(self.current),
        }))
    }
}

struct SaveLink {
    previous: Option<String>,
    base: Option<String>,
    revision: String,
}

impl SaveLink {
    fn from_save(request: &Value, draft: &Value, digest: &str) -> Result<Self> {
        // 原命令已经通过 validate_request，两个预期值只能是 null 或严格摘要。
        Ok(Self {
            previous: request["expected_draft_fingerprint"]
                .as_str()
                .map(str::to_owned),
            base: request["expected_revision_fingerprint"]
                .as_str()
                .map(str::to_owned),
            revision: canonical(&revision(draft, digest))?.1,
        })
    }
}

// 沿预期旧稿回走，必须恰好覆盖本人这项策略的每次保存。只有当前稿确实被发布时，
// 才能退回该稿的发布基线。同一基线上的多次编辑不能按时间戳或命令 ID 排序。
fn check_saves(
    links: &BTreeMap<String, SaveLink>,
    digest: &str,
    current: Option<&str>,
) -> Result<()> {
    let mut next = Some(digest);
    let mut expected = current;
    let mut remaining = links.len();
    while let Some(hash) = next {
        let link = links.get(hash).ok_or(Error::MissingEvidence)?;
        remaining = remaining.checked_sub(1).ok_or(Error::Corrupt)?;
        if expected == Some(link.revision.as_str()) {
            expected = link.base.as_deref();
        } else if expected != link.base.as_deref() {
            return Err(Error::Corrupt);
        }
        next = link.previous.as_deref();
    }
    if remaining != 0 || expected.is_some() {
        return Err(Error::Corrupt);
    }
    Ok(())
}

async fn verify_saves(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
    state: &AuthoringState,
) -> Result<()> {
    // 只枚举已落地的作者结果。被拒绝的请求不会生成保存事实，缺回执的结果不能跳过。
    let sql = format!(
        "{OUTCOME_SELECT} AND o.strategy_id=$2
        AND (a.command_kind=$3 OR o.payload->>'kind'=$3)"
    );
    let portal = tx
        .bind(sql.as_str(), &[&subject.id(), &id, &SAVE])
        .await
        .map_err(|_| Error::Unavailable)?;
    let mut links = BTreeMap::new();
    loop {
        let rows = tx
            .query_portal(&portal, 8)
            .await
            .map_err(|_| Error::Unavailable)?;
        let last = rows.len() < 8;
        for row in rows {
            let outcome = checked_outcome(subject, SAVE, &row)?;
            let (draft, digest) = saved_draft(subject, id, &outcome)?;
            let link = SaveLink::from_save(&outcome["input"], &draft, &digest)?;
            if links.insert(digest, link).is_some() {
                return Err(Error::Corrupt);
            }
        }
        if last {
            return check_saves(&links, &state.digest, state.current.as_deref());
        }
    }
}

pub(super) async fn authoring_state(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
) -> Result<Option<AuthoringState>> {
    let row = tx.query_opt("SELECT a.current_revision_fingerprint,a.schema_version,d.payload::text,
                d.base_revision_fingerprint,d.schema_version,
                (SELECT count(*) FROM public.private_strategy_revision v WHERE v.strategy_id=a.strategy_id)
                FROM public.private_strategy_asset a
                LEFT JOIN public.private_strategy_draft d USING(strategy_id) WHERE a.strategy_id=$1",
                &[&id]).await.map_err(|_| Error::Unavailable)?;
    let Some(row) = row else { return Ok(None) };
    let raw: Option<&str> = row.get(2);
    let stored = decode(raw.ok_or(Error::MissingEvidence)?)?;
    if stored["owner"] != subject.id() {
        return Err(Error::Denied);
    }
    let save = command(&stored["save_command_id"]).map_err(|_| Error::Corrupt)?;
    let (draft, digest) = original_draft(tx, subject, id, &save).await?;
    if stored != draft
        || row.get::<_, i32>(1) != 1
        || row.get::<_, Option<i32>>(4) != Some(1)
        || row.get::<_, Option<&str>>(3) != draft["base_revision_fingerprint"].as_str()
    {
        return Err(Error::Corrupt);
    }
    let current: Option<String> = row.get(0);
    let (head, versions) = match &current {
        Some(hash) => {
            let (head, versions) = lineage(tx, subject, id, hash).await?;
            (Some(head), versions)
        }
        None => (None, BTreeSet::new()),
    };
    let state = AuthoringState {
        current,
        draft,
        digest,
        versions,
    };
    state.check_head(head.as_ref(), row.get(5))?;
    verify_saves(tx, subject, id, &state).await?;
    Ok(Some(state))
}

fn history_token(
    namespace: &str,
    subject: &AuthenticatedSubject,
    id: &str,
    head: &Option<String>,
    limit: u32,
    next: &str,
) -> Result<String> {
    let hash = canonical(&json!([
        "ONLYALPHA_STRATEGY_HISTORY_V1",
        namespace,
        subject.id(),
        subject.research_sources(),
        id,
        head,
        limit,
        next
    ]))?
    .1;
    Ok(format!("{next}.{hash}"))
}

pub(super) async fn page(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    id: &str,
    body: &Value,
) -> Result<Value> {
    exact_fields(body, &["strategy_id", "limit", "cursor"])?;
    let limit = body["limit"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or(Error::Invalid)?;
    let cursor = match &body["cursor"] {
        Value::Null => None,
        v => Some(text(v)?),
    };
    let anchor = crate::admission::directory::page_arguments(limit, cursor)?;
    let tx = authority.sql();
    let state = authoring_state(tx, subject, id)
        .await?
        .ok_or(Error::Denied)?;
    let token = |key: &str| {
        history_token(
            authority.semantic_store(),
            subject,
            id,
            &state.current,
            limit,
            key,
        )
    };
    // authoring_state 已重开完整父链并核对总数。游标仅用于在该链中定位本页。
    let mut next = if let Some(raw) = cursor {
        if raw != token(anchor)? || !state.versions.contains(anchor) {
            return Err(Error::Conflict);
        }
        Some(anchor.to_owned())
    } else {
        state.current.clone()
    };
    let mut items = Vec::new();
    for _ in 0..limit {
        let Some(key) = next.take() else { break };
        let original = read_revision(tx, subject, id, &key).await?;
        let view =
            crate::admission::strategy_view::load_record(authority, subject, &original).await?;
        let callback = &original["callback"];
        let blend = if view.blend.is_some() {
            json!({"blend_id":callback["blend_id"],"revision_fingerprint":callback["blend_revision_fingerprint"]})
        } else {
            Value::Null
        };
        next = original["parent_revision_fingerprint"]
            .as_str()
            .map(str::to_owned);
        items.push(json!({"strategy_id":id,"strategy_revision_fingerprint":key,"parent_revision_fingerprint":next,"entry_point":callback["entry_point"],
        "definition_fingerprint":callback_definition(callback)?.fingerprint(),"editable":callback.get("author_target").is_some(),"blend":blend}));
    }
    Ok(json!({"items":items,"next_cursor":next.as_deref().map(token).transpose()?}))
}

fn draft_query<'a>(
    subject: &AuthenticatedSubject,
    request: &'a Value,
) -> Result<(&'a str, CommandId)> {
    // 仅部署管道可读取本人草稿。HTTP 和 MCP 凭据即使有操作权限也不可读取。
    if subject.requires_source_check() {
        return Err(Error::Denied);
    }
    exact_fields(request, &["strategy_id", "command_id"])?;
    Ok((
        strategy_id(&request["strategy_id"])?,
        command(&request["command_id"])?,
    ))
}

pub(super) async fn observe_draft(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    request: &Value,
) -> Result<Value> {
    let (id, save) = draft_query(subject, request)?;
    read_draft(settings, subject, id, &save).await
}

// 部署管道交付完整原件。产品策略作者只能取得经过裁剪的状态和参数。
pub(super) async fn read_draft(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    id: &str,
    save: &CommandId,
) -> Result<Value> {
    AuthoritySession::connect(settings)
        .await?
        .control_snapshot(async |authority| {
            let tx = authority.sql();
            let original = read_outcome(tx, subject, SAVE, save)
                .await?
                .ok_or(Error::Denied)?;
            if original["input"]["strategy_id"] != id {
                return Err(Error::Denied);
            }
            let (draft, digest) = saved_draft(subject, id, &original)?;
            weighted::reopen(tx, subject, &draft["callback"]).await?;
            if subject.requires_source_check()
                && !is_blend(text(&draft["callback"]["entry_point"])?)
            {
                crate::admission::strategy_view::load_record(authority, subject, &draft).await?;
            }
            let state = authoring_state(tx, subject, id)
                .await?
                .ok_or(Error::MissingEvidence)?;
            state.observation(draft, &digest)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "private.strategy.average";
    const FIRST: &str = "9a8a8431-4c6c-4d48-9d51-e881a58ec448";
    const SECOND: &str = "016ac604-b7e6-4d1f-95dc-f8d01f1b41b2";
    const THIRD: &str = "32e1e3de-cb56-4873-9288-bea5769e2799";

    fn owner() -> AuthenticatedSubject {
        AuthenticatedSubject::from_authenticated_identity("offline").unwrap()
    }

    // 仅验证作者身份和回执关系，回调正文由写入与执行各自核对。
    fn saved(save: &str, base: Option<&str>) -> (Value, String) {
        let input = json!({"command_id":save, "strategy_id":ID,
            "expected_revision_fingerprint":base, "callback":{"entry_point":MOVING_AVERAGE_ENTRY}});
        let digest = canonical(&draft(&owner(), &input)).unwrap().1;
        let mut receipt =
            json!({"input":input, "result":{"strategy_id":ID,"draft_fingerprint":digest}});
        let pair = saved_draft(&owner(), ID, &receipt).unwrap();
        receipt["input"]["callback"] = Value::Null;
        assert_eq!(saved_draft(&owner(), ID, &receipt), Err(Error::Corrupt));
        pair
    }

    fn save_link(command: &str, previous: Option<&str>, base: Option<&str>) -> (String, SaveLink) {
        let input = json!({"command_id":command,"strategy_id":ID,
            "expected_draft_fingerprint":previous,"expected_revision_fingerprint":base,
            "callback":{"entry_point":MOVING_AVERAGE_ENTRY}});
        validate_request(SAVE, &input).unwrap();
        let draft = draft(&owner(), &input);
        let digest = canonical(&draft).unwrap().1;
        let link = SaveLink::from_save(&input, &draft, &digest).unwrap();
        (digest, link)
    }

    #[test]
    fn history_cursor_follows_one_head_and_strategy() {
        let subject = owner();
        let revision = "f".repeat(64);
        let key = |space, id, head: &str, limit| {
            history_token(space, &subject, id, &Some(head.into()), limit, &revision).unwrap()
        };
        let token = key("s", "a", "head", 2);
        assert_eq!(
            crate::admission::directory::page_arguments(2, Some(&token)).unwrap(),
            revision
        );
        for other in [
            key("other", "a", "head", 2),
            key("s", "b", "head", 2),
            key("s", "a", "changed", 2),
            key("s", "a", "head", 3),
        ] {
            assert_ne!(token, other);
        }
    }
    #[test]
    fn draft_receipts_reject_rollback_forks_and_broken_history() {
        let (a, first) = save_link(FIRST, None, None);
        let mut links = BTreeMap::from([(a.clone(), first)]);
        check_saves(&links, &a, None).unwrap();
        let (b, second) = save_link(SECOND, Some(&a), None);
        links.insert(b.clone(), second);
        check_saves(&links, &b, None).unwrap();
        // 同一基线下，A 的原文、保存回执和摘要都是真的，仍不可回退。
        assert_eq!(check_saves(&links, &a, None), Err(Error::Corrupt));
        let (c, fork) = save_link(THIRD, Some(&a), None);
        links.insert(c.clone(), fork);
        for head in [&b, &c] {
            assert_eq!(check_saves(&links, head, None), Err(Error::Corrupt));
        }
        links.remove(&c);
        links.get_mut(&a).unwrap().previous = Some(b.clone());
        assert_eq!(check_saves(&links, &b, None), Err(Error::Corrupt));
        links.remove(&a);
        assert_eq!(check_saves(&links, &b, None), Err(Error::MissingEvidence));
    }

    #[test]
    fn draft_receipts_follow_the_original_save_across_publication() {
        let (a, first) = save_link(FIRST, None, None);
        let v1 = first.revision.clone();
        let (b, second) = save_link(SECOND, Some(&a), Some(&v1));
        let (c, third) = save_link(THIRD, Some(&b), Some(&v1));
        let v2 = third.revision.clone();
        let mut links = BTreeMap::from([(a, first), (b.clone(), second), (c.clone(), third)]);
        check_saves(&links, &c, Some(&v1)).unwrap();
        check_saves(&links, &c, Some(&v2)).unwrap();
        assert_eq!(check_saves(&links, &b, Some(&v1)), Err(Error::Corrupt));
        assert_eq!(check_saves(&links, &c, None), Err(Error::Corrupt));
        links.get_mut(&b).unwrap().base = None;
        assert_eq!(check_saves(&links, &c, Some(&v2)), Err(Error::Corrupt));
    }

    #[test]
    fn strategy_history_binds_owner_strategy_and_each_parent() {
        let owner = owner();
        let (draft, digest) = saved(FIRST, None);
        let root = revision(&draft, &digest);
        let first = canonical(&root).unwrap().1;
        let (draft, digest) = saved(SECOND, Some(&first));
        let head = revision(&draft, &digest);
        let second = canonical(&head).unwrap().1;
        let mut seen = BTreeSet::new();
        assert_eq!(
            parent_link(&owner, ID, &second, &head, &mut seen),
            Ok(Some(first.clone()))
        );
        assert_eq!(parent_link(&owner, ID, &first, &root, &mut seen), Ok(None));
        assert_eq!(
            parent_link(&owner, ID, &first, &root, &mut seen),
            Err(Error::Corrupt)
        );
        let other = AuthenticatedSubject::from_authenticated_identity("other").unwrap();
        for (actor, id, pin) in [
            (&other, ID, &first),
            (&owner, "private.strategy.other", &first),
            (&owner, ID, &second),
        ] {
            assert_eq!(
                parent_link(actor, id, pin, &root, &mut BTreeSet::new()),
                Err(Error::Corrupt)
            );
        }
        // 即使重封外围摘要，错误父指针和指向已经过的祖先环仍应被拒绝。
        let mut malformed = head.clone();
        malformed["parent_revision_fingerprint"] = json!("invalid");
        let invalid_hash = canonical(&malformed).unwrap().1;
        assert_eq!(
            parent_link(&owner, ID, &invalid_hash, &malformed, &mut BTreeSet::new()),
            Err(Error::Corrupt)
        );
        assert_eq!(
            parent_link(&owner, ID, &second, &head, &mut [first].into()),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn current_pointer_must_cover_all_revisions_and_match_the_draft() {
        let (draft, digest) = saved(FIRST, None);
        let head = revision(&draft, &digest);
        let pin = canonical(&head).unwrap().1;
        let mut state = AuthoringState {
            current: None,
            draft,
            digest,
            versions: BTreeSet::new(),
        };
        state.check_head(None, 0).unwrap();
        assert_eq!(state.check_head(None, 1), Err(Error::Corrupt));
        state.current = Some(pin.clone());
        state.versions.insert(pin);
        state.check_head(Some(&head), 1).unwrap();
        assert_eq!(state.check_head(Some(&head), 2), Err(Error::Corrupt));
        (state.draft, state.digest) = saved(SECOND, None);
        assert_eq!(state.check_head(Some(&head), 1), Err(Error::Corrupt));
    }

    #[test]
    fn saved_draft_distinguishes_published_replaced_and_unpublished() {
        let (draft, digest) = saved(FIRST, None);
        let head = revision(&draft, &digest);
        let pin = canonical(&head).unwrap().1;
        let mut state = AuthoringState {
            current: Some(pin.clone()),
            draft: draft.clone(),
            digest: digest.clone(),
            versions: [pin.clone()].into(),
        };
        let published = state.observation(draft.clone(), &digest).unwrap();
        assert_eq!(published["is_current_draft"], true);
        assert_eq!(published["is_unpublished_current_draft"], false);
        (state.draft, state.digest) = saved(SECOND, Some(&pin));
        state.check_head(Some(&head), 1).unwrap();
        let old = state.observation(draft.clone(), &digest).unwrap();
        assert_eq!(old["draft"], draft);
        assert_eq!(old["command_id"], FIRST);
        assert_eq!(old["current_draft_fingerprint"], state.digest);
        assert_eq!(old["is_current_draft"], false);
        assert_eq!(old["is_unpublished_current_draft"], false);
        let current = state
            .observation(state.draft.clone(), &state.digest)
            .unwrap();
        assert_eq!(current["current_revision_fingerprint"], pin);
        assert_eq!(current["is_current_draft"], true);
        assert_eq!(current["is_unpublished_current_draft"], true);
        let (foreign, hash) = saved(SECOND, Some(&"e".repeat(64)));
        assert_eq!(state.observation(foreign, &hash), Err(Error::Corrupt));
    }

    #[test]
    fn draft_observation_requires_local_identity_and_original_save() {
        let subject = owner();
        let query = json!({"strategy_id":ID, "command_id":FIRST});
        let (id, command) = draft_query(&subject, &query).unwrap();
        assert_eq!(id, ID);
        assert_eq!(command.as_str(), FIRST);
        for invalid in [
            json!({"strategy_id":ID}),
            json!({"strategy_id":ID,"command_id":"missing"}),
            json!({"strategy_id":ID,"command_id":FIRST,"owner":"offline"}),
        ] {
            assert!(matches!(
                draft_query(&subject, &invalid),
                Err(Error::Invalid)
            ));
        }
        let credential = subject.with_research_sources(Default::default());
        assert!(matches!(
            draft_query(&credential, &query),
            Err(Error::Denied)
        ));
    }
}
