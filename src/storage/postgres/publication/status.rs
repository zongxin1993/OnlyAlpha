//! 服务侧的轻量快照。只读取原控制事实与发布引用，不能用它替代正式正文复核。
use super::*;
use crate::admission::AdmissionError;
use crate::storage::postgres::admission::{backtest_run_id, research_run_id};

pub(super) mod history;

struct RunSnapshot {
    kind: RunCommandKind,
    run: CommandId,
    revision: i64,
    state: String,
    cancel_requested: bool,
    attempt: Option<(String, i32, String)>,
    publication_fingerprint: Option<String>,
}

impl RunSnapshot {
    fn record(&self) -> Value {
        let last = self.attempt.as_ref();
        json!({
            "kind": tables(self.kind).1, "run_id":self.run.as_str(),
            "revision":self.revision, "state":self.state, "cancel_requested":self.cancel_requested,
            "terminal":matches!(self.state.as_str(), "COMPLETED" | "CANCELLED" | "FAILED"),
            "attempt_id":last.map(|a| &a.0), "attempt_number":last.map(|a| a.1),
            "attempt_state":last.map(|a| &a.2), "publication_fingerprint":self.publication_fingerprint,
        })
    }
}

fn access_error(error: AdmissionError) -> Error {
    match error {
        AdmissionError::Denied => Error::Denied,
        AdmissionError::MissingEvidence => Error::MissingEvidence,
        AdmissionError::InputBudgetExceeded => Error::BudgetExceeded,
        AdmissionError::Invalid | AdmissionError::Corrupt | AdmissionError::Conflict => {
            Error::Integrity
        }
        _ => Error::Storage(StorageError::Unavailable),
    }
}

/// 授权、Run、当前尝试与发布引用均来自同一只读快照。来源授权另外按原签发屏障
/// 在 READ COMMITTED 中取最新决定，不能用排队等锁前的旧快照通过撤权检查。
pub(crate) async fn snapshot(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Value> {
    let mut session = AuthoritySession::connect(settings).await?;
    let (status, source) = session
        .control_snapshot(async |authority| {
            let namespace = authority.semantic_store();
            let status = authority
                .job_read(async |tx| load(tx, namespace, subject, kind, run).await)
                .await?;
            let source = original_source(authority.sql(), namespace, subject, kind, run).await?;
            Ok::<_, Error>((status, source))
        })
        .await?;
    if let Some(source) = source {
        session
            .observe(async |authority| {
                crate::market_source::references::check_run_source_access(
                    authority, subject, &source,
                )
                .await
            })
            .await
            .map_err(access_error)?;
    }
    Ok(status.record())
}

/// 只取各自归属方的原命令和受权来源。研究按原授权读取，现货须复核原 Integration。
async fn original_source(
    tx: &Transaction<'_>,
    namespace: &str,
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Option<Value>> {
    let (_, row) = source_row(tx, namespace, subject, kind, run).await?;
    match kind {
        RunCommandKind::Research => {
            if !subject.allows_stored_research_sources(row.try_get(1)?) {
                return Err(Error::Denied);
            }
            Ok(None)
        }
        RunCommandKind::Backtest => {
            let source = row.try_get::<_, Option<&str>>(1)?.ok_or(Error::Integrity)?;
            parse_record(source.as_bytes(), 8 << 20)
                .map(Some)
                .map_err(|_| Error::Integrity)
        }
    }
}

async fn source_row(
    tx: &Transaction<'_>,
    namespace: &str,
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<(CommandId, tokio_postgres::Row)> {
    let sql = match kind {
        RunCommandKind::Research =>
            "WITH auth AS MATERIALIZED (
                SELECT command_id, payload::jsonb AS body FROM public.research_factor_study_authorization
                WHERE run_id=$1::text::uuid)
             SELECT c.command_id::text, (a.body->'request'->'sources')::text FROM auth a
             JOIN public.research_run r ON r.run_id=$1::text::uuid
             JOIN public.product_command_receipt c USING(command_id)
             JOIN public.product_command_admission d USING(command_id,command_kind,command_fingerprint)
             JOIN public.research_novelty_admission n ON n.run_id=r.run_id AND n.command_id=c.command_id
             WHERE c.command_kind='CREATE_RESEARCH_RUN' AND c.outcome_kind='RESEARCH_RUN'
               AND c.outcome_id=r.run_id::text AND c.accepted_at=r.queued_at
               AND a.body->>'actor_id'=$2 AND a.body->>'semantic_store_id'=$3
               AND a.body->>'run_id'=r.run_id::text AND a.body->>'command_id'=c.command_id::text
               AND a.body->>'command_fingerprint'=c.command_fingerprint
               AND a.body->>'specification_fingerprint'=r.specification_fingerprint
               AND a.body->>'novelty_admission_fingerprint'=r.admission_resolution_fingerprint
               AND n.admission_fingerprint=r.admission_resolution_fingerprint
               AND n.command_fingerprint=c.command_fingerprint AND n.runtime_work_id=r.run_id::text",
        RunCommandKind::Backtest =>
            "SELECT c.command_id::text, CASE WHEN octet_length((r.specification_payload->'source')::text)<=8388608
                    THEN (r.specification_payload->'source')::text END
             FROM public.backtest_run r
             JOIN public.product_command_receipt c ON c.command_id=(r.admission_resolution_payload->>'command_id')::uuid
             JOIN public.product_command_admission d USING(command_id,command_kind,command_fingerprint)
             JOIN public.research_preparation p ON p.command_id=(r.admission_resolution_payload->>'preparation_command_id')::uuid
             WHERE r.run_id=$1::text::uuid AND c.command_kind='CREATE_BACKTEST_RUN'
               AND c.outcome_kind='BACKTEST_RUN' AND c.outcome_id=r.run_id::text AND c.accepted_at=r.queued_at
               AND r.admission_resolution_payload->>'owner'=$2 AND r.admission_resolution_payload->>'namespace'=$3
               AND r.admission_resolution_payload->>'run_id'=r.run_id::text
               AND r.admission_resolution_payload->>'specification_fingerprint'=r.specification_fingerprint
               AND p.owner=$2 AND p.preparation_kind='BACKTEST_PREPARATION'
               AND p.state='READY' AND p.phase='CONFIRMED'
               AND p.outputs_payload::jsonb->'source'=r.specification_payload->'source'
               AND p.outputs_payload::jsonb->'confirmation'->>'command_fingerprint'=c.command_fingerprint",
    };
    let row = tx
        .query_opt(sql, &[&run.as_str(), &subject.id(), &namespace])
        .await?
        .ok_or(Error::MissingEvidence)?;
    let command = CommandId::parse(row.try_get(0)?).map_err(|_| Error::Integrity)?;
    let derived = match kind {
        RunCommandKind::Research => research_run_id(&command),
        RunCommandKind::Backtest => backtest_run_id(&command),
    };
    if derived != run.as_str() {
        return Err(Error::Integrity);
    }
    Ok((command, row))
}

// 研究历史和组合目录都从原准备与原创建回执重开授权。admission_receipt 同时核对
// 原命令、授权正文、准备输入和独立 Reader 读取的冻结绑定，不能只信授权中的来源。
async fn research_receipt(
    control: &crate::storage::AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    command: &CommandId,
) -> Result<(crate::storage::OriginalPreparation, Value)> {
    let kind = RunCommandKind::Research;
    let row = crate::storage::read_preparation_record(
        control.sql(),
        subject,
        control.semantic_store(),
        command,
        kind,
    )
    .await
    .map_err(|error| match error {
        AdmissionError::Denied => Error::MissingEvidence,
        other => access_error(other),
    })?;
    if row.state != "READY" || row.phase != "INPUT_READY" || row.revision != 2 {
        return Err(Error::Integrity);
    }
    let receipt = crate::storage::admission_receipt(
        control,
        subject,
        command,
        kind,
        &row.accepted,
        &row.outputs,
        None,
    )
    .await
    .map_err(access_error)?
    .ok_or(Error::MissingEvidence)?;
    Ok((row, receipt))
}

fn research_binding(
    subject: &AuthenticatedSubject,
    ns: &str,
    run: &CommandId,
    row: &crate::storage::OriginalPreparation,
    receipt: &Value,
) -> Result<Value> {
    let binding = crate::admission::frozen_binding(subject, ns, run.as_str(), &row.outputs)
        .map_err(access_error)?;
    if receipt["binding_fingerprint"] != canonical(&binding).map_err(access_error)?.1 {
        return Err(Error::Integrity);
    }
    Ok(binding)
}

// 目录可以隐藏来源权限不足的组合。缺失、损坏或与原发布不符的证据不能被当成撤权。
fn research_visible(
    subject: &AuthenticatedSubject,
    status: &RunSnapshot,
    fingerprint: &str,
    raw: Option<&str>,
    prepared_sources: &Value,
) -> Result<bool> {
    if !subject.requires_source_check() {
        return Err(Error::Denied);
    }
    if status.state != "COMPLETED" || status.publication_fingerprint.is_none() {
        return Err(Error::MissingEvidence);
    }
    if status.publication_fingerprint.as_deref() != Some(fingerprint) {
        return Err(Error::Mismatch);
    }
    let sources = parse_record(raw.ok_or(Error::MissingEvidence)?.as_bytes(), 8 << 20)
        .map_err(|_| Error::Integrity)?;
    if sources != *prepared_sources {
        return Err(Error::Integrity);
    }
    Ok(subject.allows_research_sources(prepared_sources))
}

/// 在控制快照内按原发布核对授权。仅在来源仍可见时交付原请求的因子绑定。
/// 发布正文仍需独立复核，不能从有效参数反推本次构建使用的覆盖值。
pub(crate) async fn research_publication_inputs(
    control: &crate::storage::AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    run: &CommandId,
    fingerprint: &str,
) -> Result<Option<Value>> {
    let ns = control.semantic_store();
    let kind = RunCommandKind::Research;
    let status = control
        .job_read(async |tx| load(tx, ns, subject, kind, run).await)
        .await?;
    let (command, source) = source_row(control.sql(), ns, subject, kind, run).await?;
    let (row, receipt) = research_receipt(control, subject, &command).await?;
    let request = crate::admission::ResearchRequest::from_accepted(&row.id, &row.accepted)
        .map_err(access_error)?;
    request.check_stage(subject, &row).map_err(access_error)?;
    research_binding(subject, ns, run, &row, &receipt)?;
    let input = &row.accepted["input"];
    let visible = research_visible(
        subject,
        &status,
        fingerprint,
        source.try_get(1)?,
        &input["sources"],
    )?;
    Ok(visible.then(|| {
        json!({
            "factor_confirmation_command_id":input["factor_confirmation_command_id"],
            "factor_publication_command_id":input["factor_publication_command_id"],
            "parameters":input["parameters"]
        })
    }))
}

async fn load(
    tx: &Transaction<'_>,
    namespace: &str,
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<RunSnapshot> {
    let (table, job) = tables(kind);
    let (last, reference, supported) = match kind {
        RunCommandKind::Research => (
            "NULL::integer",
            "r.artifact_content_fingerprint",
            "r.origin_kind='GENERAL' AND r.specification_schema_version=6",
        ),
        RunCommandKind::Backtest => (
            "r.last_attempt_number",
            "r.result_fingerprint",
            "r.specification_schema_version=4 AND r.admission_resolution_schema_version=3",
        ),
    };
    // 缺少归属证明和跨主体访问使用相同错误，不能向请求者暴露其他主体的 Run。
    let row = tx.query_opt(&format!(
        "SELECT r.state,r.revision,r.cancel_requested_at IS NOT NULL AS cancelled,{last} AS last_number,
            p.publication_fingerprint,p.attempt_id::text,p.worker_id::text,p.attempt_number,p.fence,
            {supported} AND b.specification_fingerprint=r.specification_fingerprint
              AND b.admission_fingerprint=r.admission_resolution_fingerprint
              AND (r.state IN ('COMPLETED','FAILED','CANCELLED'))=(r.finished_at IS NOT NULL)
              AND (r.state='FAILED')=(r.failure_code IS NOT NULL)
              AND (r.state='COMPLETED')=(p.run_id IS NOT NULL)
              AND {reference} IS NOT DISTINCT FROM p.publication_fingerprint
              AND (p.run_id IS NULL OR p.binding_fingerprint=b.binding_fingerprint) AS consistent
         FROM public.job_frozen_binding b
         JOIN public.{table} r ON r.run_id=b.run_id
         LEFT JOIN public.job_publication p ON p.job_kind=b.job_kind AND p.run_id=b.run_id
         WHERE b.job_kind=$1 AND b.run_id=$2::text::uuid AND b.owner_id=$3 AND b.namespace_id=$4::text::uuid"
    ), &[&job, &run.as_str(), &subject.id(), &namespace]).await?.ok_or(Error::Denied)?;
    if row.try_get::<_, Option<bool>>("consistent")? != Some(true) {
        return Err(Error::Integrity);
    }
    let revision = row.try_get("revision")?;
    let state: &str = row.try_get("state")?;
    let latest = success::latest_attempt(tx, kind, run, state).await?;
    let count = latest.as_ref().map_or(0, |(id, _)| id.number);
    attempt::check_revision(kind, state, revision, row.try_get("last_number")?, count)?;
    let cancel_requested = row.try_get("cancelled")?;
    if cancel_requested != (state == "CANCEL_REQUESTED" || (state == "CANCELLED" && count > 0)) {
        return Err(Error::Integrity);
    }
    if state == "COMPLETED" {
        let (id, result) = latest.as_ref().ok_or(Error::Integrity)?;
        if result != "SUCCEEDED"
            || row.try_get::<_, &str>("attempt_id")? != id.attempt.as_str()
            || row.try_get::<_, &str>("worker_id")? != id.worker
            || row.try_get::<_, i32>("attempt_number")? != id.number
            || row.try_get::<_, i64>("fence")? != id.fence
        {
            return Err(Error::Integrity);
        }
    }
    Ok(RunSnapshot {
        kind,
        run: run.clone(),
        state: state.to_owned(),
        revision,
        cancel_requested,
        attempt: latest.map(|(id, state)| (id.attempt.as_str().to_owned(), id.number, state)),
        publication_fingerprint: row.try_get("publication_fingerprint")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admission::RunCommandKind::{Backtest, Research};

    const RUN: &str = "0458000f-9248-4bfd-8bfb-96e2c7e9dc36";
    const FIRST: &str = "634293c9-1b31-4466-b567-319b4de067b4";
    const NEXT: &str = "bfdf01c6-5024-4df4-a6a8-bd4fc0c7a14c";

    fn published_research(pin: &str) -> RunSnapshot {
        RunSnapshot {
            kind: Research,
            run: CommandId::parse(RUN).unwrap(),
            revision: 2,
            state: "COMPLETED".into(),
            cancel_requested: false,
            attempt: Some((FIRST.into(), 1, "SUCCEEDED".into())),
            publication_fingerprint: Some(pin.to_owned()),
        }
    }

    #[test]
    fn blend_visibility_rejects_substituted_sources_before_filtering() {
        let pin = "a".repeat(64);
        let accepted = "b".repeat(64);
        let other = "c".repeat(64);
        let reader = AuthenticatedSubject::from_authenticated_identity("reader")
            .unwrap()
            .with_research_sources([accepted.clone()].into());
        let status = published_research(&pin);
        let source = |key: &str| {
            json!([{"source_revision_fingerprint":key,
            "source_scope":{"instrument_id":"BTCUSDT.BINANCE"}}])
        };
        let original = source(&accepted);
        let changed = source(&other);
        assert!(reader.allows_research_sources(&original));
        assert!(!reader.allows_research_sources(&changed));
        // 即使其中一份来源没有读取权限，授权与原准备不一致仍是证据错误。
        for (auth, prepared) in [(&changed, &original), (&original, &changed)] {
            assert!(matches!(
                research_visible(&reader, &status, &pin, Some(&auth.to_string()), prepared),
                Err(Error::Integrity)
            ));
        }
        assert!(
            !research_visible(&reader, &status, &pin, Some(&changed.to_string()), &changed)
                .unwrap()
        );
    }

    #[test]
    fn blend_visibility_requires_the_pinned_publication_and_every_source() {
        let pin = "a".repeat(64);
        let one = "b".repeat(64);
        let two = "c".repeat(64);
        let pipe = AuthenticatedSubject::from_authenticated_identity("reader").unwrap();
        let both = pipe
            .clone()
            .with_research_sources([one.clone(), two.clone()].into());
        let partial = pipe.clone().with_research_sources([one.clone()].into());
        let status = published_research(&pin);
        let source = |key: &str| json!({"source_revision_fingerprint":key,"source_scope":{}});
        let prepared = json!([source(&one), source(&two)]);
        let raw = prepared.to_string();
        assert!(research_visible(&both, &status, &pin, Some(&raw), &prepared).unwrap());
        assert!(!research_visible(&partial, &status, &pin, Some(&raw), &prepared).unwrap());
        assert!(matches!(
            research_visible(&pipe, &status, &pin, Some(&raw), &prepared),
            Err(Error::Denied)
        ));
        assert!(matches!(
            research_visible(&partial, &status, &two, Some(&raw), &prepared),
            Err(Error::Mismatch)
        ));
        assert!(matches!(
            research_visible(&both, &status, &pin, None, &prepared),
            Err(Error::MissingEvidence)
        ));
        for malformed in [
            json!([]),
            json!([source(&two), source("broken")]),
            json!([source(&one), source(&one)]),
            json!([{"source_revision_fingerprint":one}]),
            json!([{"source_revision_fingerprint":two,"source_scope":{},"extra":true}]),
        ] {
            assert!(matches!(
                research_visible(
                    &partial,
                    &status,
                    &pin,
                    Some(&malformed.to_string()),
                    &prepared
                ),
                Err(Error::Integrity)
            ));
        }
        let absent = RunSnapshot {
            publication_fingerprint: None,
            ..status
        };
        assert!(matches!(
            research_visible(&both, &absent, &pin, Some(&raw), &prepared),
            Err(Error::MissingEvidence)
        ));
    }

    #[test]
    fn source_access_denial_stays_distinct_from_missing_or_unavailable_evidence() {
        use crate::publication::Error as ReadError;

        for (access, expected) in [
            (AdmissionError::Denied, ReadError::Denied),
            (AdmissionError::MissingEvidence, ReadError::MissingEvidence),
            (AdmissionError::Corrupt, ReadError::Integrity),
            (AdmissionError::Unavailable, ReadError::Unavailable),
        ] {
            assert_eq!(ReadError::from(access_error(access)), expected);
        }
    }

    #[test]
    fn research_takeover_changes_the_attempt_without_changing_run_revision() {
        let mut snapshot = RunSnapshot {
            kind: Research,
            run: CommandId::parse(RUN).unwrap(),
            revision: 1,
            state: "RUNNING".into(),
            cancel_requested: false,
            attempt: Some((FIRST.into(), 1, "ACTIVE".into())),
            publication_fingerprint: None,
        };
        let first = snapshot.record();
        snapshot.attempt = Some((NEXT.into(), 2, "ACTIVE".into()));
        let next = snapshot.record();
        assert_eq!(first["revision"], 1);
        assert_eq!(next["revision"], 1);
        assert_eq!(first["attempt_id"], FIRST);
        assert_eq!(next["attempt_id"], NEXT);
        assert_eq!(next["attempt_number"], 2);
        assert_eq!(next["attempt_state"], "ACTIVE");
        assert_eq!(next["terminal"], false);
        assert_eq!(next["publication_fingerprint"], Value::Null);
    }

    #[test]
    fn run_revision_tracks_claims_cancellation_and_terminal_transitions() {
        for (state, revision, count) in [
            ("QUEUED", 0, 0),
            ("CANCELLED", 1, 0),
            ("RUNNING", 1, 2),
            ("CANCEL_REQUESTED", 2, 2),
            ("CANCELLED", 3, 2),
            ("FAILED", 2, 2),
            ("COMPLETED", 2, 2),
        ] {
            let backtest_revision = revision + i64::from((count - 1_i32).max(0));
            assert!(attempt::check_revision(Research, state, revision, None, count).is_ok());
            assert!(
                attempt::check_revision(Backtest, state, backtest_revision, Some(count), count)
                    .is_ok()
            );
            assert!(
                attempt::check_revision(Backtest, state, backtest_revision, Some(count + 1), count)
                    .is_err()
            );
            assert!(attempt::check_revision(Research, state, revision + 1, None, count).is_err());
        }
        assert!(attempt::check_revision(Research, "COMPLETED", 2, None, 0).is_err());
        assert!(attempt::check_revision(Research, "RUNNING", 1, None, 4).is_err());
    }
}
