use std::collections::{BTreeMap, BTreeSet};

use onlyalpha_json::{Value, json};
use tokio_postgres::{Row, Transaction};

use super::{
    Error, LIMIT, MAX_ENTRIES, OriginalAdmission, Result, canonical, digest,
    identity::subject_guard,
    parse, pin,
    profile::{MANUAL_FAMILY, PG_FAMILIES},
    signed,
};

mod lifecycle;
mod publication;
#[cfg(test)]
mod tests;

pub(super) async fn verify_namespace(tx: &Transaction<'_>, expected: &str) -> Result<()> {
    let binding = tx.query_opt(
        "SELECT semantic_store_id::text FROM public.research_deployment_semantic_store_binding WHERE singleton",
        &[],
    ).await.map_err(db)?.ok_or(Error::Missing)?;
    let actual: String = binding.try_get(0).map_err(|_| Error::Invalid)?;
    if actual == expected {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

pub(super) async fn frontier(tx: &Transaction<'_>, lock: bool) -> Result<i64> {
    let sql = if lock {
        "SELECT last_index FROM public.research_source_history_frontier WHERE singleton FOR UPDATE"
    } else {
        "SELECT last_index FROM public.research_source_history_frontier WHERE singleton"
    };
    let row = tx
        .query_opt(sql, &[])
        .await
        .map_err(db)?
        .ok_or(Error::Missing)?;
    let frontier = row.try_get::<_, i64>(0).map_err(|_| Error::Invalid)?;
    if !(0..=MAX_ENTRIES as i64).contains(&frontier) {
        return Err(Error::Unavailable);
    }
    Ok(frontier)
}

pub(super) async fn verify_pristine(tx: &Transaction<'_>) -> Result<()> {
    if frontier(tx, true).await? != 0 {
        return Err(Error::Conflict);
    }
    history(tx, 0, true).await?;
    let empty: bool = tx
        .query_one(
            "SELECT NOT EXISTS (SELECT FROM public.research_source_closed_cut)
            AND NOT EXISTS (SELECT FROM public.research_novelty_admission)",
            &[],
        )
        .await
        .map_err(db)?
        .try_get(0)
        .map_err(|_| Error::Invalid)?;
    if empty { Ok(()) } else { Err(Error::Conflict) }
}

#[derive(PartialEq)]
struct SourceEvent {
    index: i64,
    family: String,
    locator: String,
    source_row: Value,
    operation: String,
}

impl SourceEvent {
    fn digest(&self) -> Result<String> {
        digest(&json!({
            "schema_version":1, "event_index":self.index, "source_family":self.family,
            "native_locator":self.locator, "source_row":self.source_row, "operation":self.operation,
        }))
    }
}

pub(super) struct History(Vec<SourceEvent>);

pub(super) async fn history(
    tx: &Transaction<'_>,
    frontier: i64,
    exact_head: bool,
) -> Result<History> {
    let row = tx
        .query_one(
            "SELECT COALESCE(sum(octet_length(source_row::text)),0)::bigint
         FROM public.research_source_history WHERE event_index <= $1",
            &[&frontier],
        )
        .await
        .map_err(db)?;
    if !(0..=LIMIT as i64).contains(&row.try_get(0).map_err(|_| Error::Invalid)?) {
        return Err(Error::Unavailable);
    }
    let rows = tx.query(
        "SELECT event_index,source_family,native_locator,source_row::text,operation,schema_version
         FROM public.research_source_history WHERE event_index <= $1 ORDER BY event_index LIMIT 32769",
        &[&frontier],
    ).await.map_err(db)?;
    if rows.len() != frontier as usize {
        return Err(Error::Invalid);
    }
    let mut events = Vec::with_capacity(rows.len());
    let mut prior = BTreeSet::new();
    for (offset, row) in rows.iter().enumerate() {
        let index: i64 = row.try_get(0).map_err(|_| Error::Invalid)?;
        let family: String = row.try_get(1).map_err(|_| Error::Invalid)?;
        let locator: String = row.try_get(2).map_err(|_| Error::Invalid)?;
        let raw: &str = row.try_get(3).map_err(|_| Error::Invalid)?;
        let operation: String = row.try_get(4).map_err(|_| Error::Invalid)?;
        let version: i16 = row.try_get(5).map_err(|_| Error::Invalid)?;
        if index != offset as i64 + 1 || version != 1 || !crate::storage::uuid4(&locator) {
            return Err(Error::Invalid);
        }
        let key = match family.as_str() {
            "RESEARCH_RUN" => "run_id",
            "RESEARCH_ATTEMPT" => "attempt_id",
            "PRODUCT_COMMAND_ADMISSION" | "PRODUCT_COMMAND_RECEIPT" | MANUAL_FAMILY => "command_id",
            _ => return Err(Error::Invalid),
        };
        let first = prior.insert((family.clone(), locator.clone()));
        if !matches!(
            (first, operation.as_str()),
            (true, "BASELINE" | "INSERT") | (false, "UPDATE")
        ) {
            return Err(Error::Invalid);
        }
        let source_row = parse(raw.as_bytes())?;
        if source_row[key] != locator {
            return Err(Error::Invalid);
        }
        if family == MANUAL_FAMILY {
            if operation != "INSERT"
                || source_row["schema_version"] != 2
                || source_row.as_object().map(onlyalpha_json::Map::len) != Some(6)
                || !source_row["preparation_command_id"]
                    .as_str()
                    .is_some_and(crate::storage::uuid4)
            {
                return Err(Error::Invalid);
            }
            for field in [
                "decision_fingerprint",
                "policy_fingerprint",
                "freeze_record_fingerprint",
            ] {
                pin(&source_row[field])?;
            }
        } else if family == "RESEARCH_RUN" && first {
            if source_row["state"] != "QUEUED"
                || source_row["revision"].as_u64() != Some(0)
                || source_row["origin_kind"] != "GENERAL"
                || source_row["specification_schema_version"].as_u64() != Some(6)
                || !source_row["research_result_fingerprint"].is_null()
                || !source_row["artifact_content_fingerprint"].is_null()
            {
                return Err(Error::Unavailable);
            }
            let spec = source_row["specification_payload"]
                .as_str()
                .ok_or(Error::Invalid)?;
            if crate::storage::sha256_hex(spec.as_bytes())
                != pin(&source_row["specification_fingerprint"])?
            {
                return Err(Error::Invalid);
            }
            let definition = parse(spec.as_bytes())?;
            if definition["schema_version"].as_u64() != Some(6)
                || definition["kind"] != "TIME_SERIES_FACTOR_RESEARCH"
            {
                return Err(Error::Invalid);
            }
            pin(&source_row["admission_resolution_fingerprint"])?;
        }
        events.push(SourceEvent {
            index,
            family,
            locator,
            source_row,
            operation,
        });
    }
    lifecycle::verify(&events)?;
    if exact_head {
        verify_current_rows(tx, frontier).await?;
    }
    Ok(History(events))
}

/// Cross-check actual owner rows at the same journal frontier. An intact
/// counter alone cannot prove its trigger recorded the current source rows.
async fn verify_current_rows(tx: &Transaction<'_>, frontier: i64) -> Result<()> {
    let row = tx.query_one(
        "WITH latest AS (
            SELECT DISTINCT ON (source_family,native_locator) source_family,native_locator,source_row
            FROM public.research_source_history ORDER BY source_family,native_locator,event_index DESC
        ), actual(family,locator,body) AS (
            SELECT 'RESEARCH_RUN',run_id::text,to_jsonb(r) FROM public.research_run r
            UNION ALL SELECT 'RESEARCH_ATTEMPT',attempt_id::text,to_jsonb(t) FROM public.research_run_attempt t
            UNION ALL SELECT 'PRODUCT_COMMAND_ADMISSION',command_id::text,to_jsonb(a) FROM public.product_command_admission a
            UNION ALL SELECT 'PRODUCT_COMMAND_RECEIPT',command_id::text,to_jsonb(p) FROM public.product_command_receipt p
            UNION ALL SELECT 'QUALIFICATION_DECISION',q.command_id::text,jsonb_build_object(
                'command_id',q.command_id,'decision_fingerprint',q.decision_fingerprint,
                'policy_fingerprint',q.policy_fingerprint,'preparation_command_id',q.preparation_command_id,
                'freeze_record_fingerprint',q.freeze_record_fingerprint,'schema_version',q.schema_version)
                FROM public.qualification_command_admission q
        )
        SELECT NOT EXISTS (SELECT FROM public.research_source_history WHERE event_index > $1)
          AND NOT EXISTS(
            SELECT 1 FROM latest l FULL JOIN actual a
              ON l.source_family=a.family AND l.native_locator=a.locator
            WHERE l.source_row IS DISTINCT FROM a.body
        )",
        &[&frontier],
    ).await.map_err(db)?;
    if row.try_get(0).map_err(|_| Error::Invalid)? {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

impl History {
    pub(super) fn has_qualifications(&self) -> bool {
        self.0.iter().any(|event| event.family == MANUAL_FAMILY)
    }

    /// A verified decision covers only its exact, immutable journal prefix in
    /// this transaction. A matching index or command ID alone is insufficient.
    pub(super) fn new_qualifications(
        &self,
        verified: Option<&History>,
    ) -> Result<impl Iterator<Item = (&str, &Value)>> {
        let remaining = match verified {
            Some(prefix) => self
                .0
                .strip_prefix(prefix.0.as_slice())
                .ok_or(Error::Invalid)?,
            None => self.0.as_slice(),
        };
        Ok(remaining
            .iter()
            .filter(|event| event.family == MANUAL_FAMILY)
            .map(|event| (event.locator.as_str(), &event.source_row)))
    }

    pub(super) fn cut(&self, family: &str, selected: i64) -> Result<Value> {
        if !(0..=self.0.len() as i64).contains(&selected) {
            return Err(Error::Invalid);
        }
        let (schema, enumeration) = if family == MANUAL_FAMILY {
            (2, 3)
        } else if PG_FAMILIES.contains(&family) {
            (1, 1)
        } else {
            return Err(Error::Invalid);
        };
        let mut entries = Vec::new();
        for event in self.0[..selected as usize]
            .iter()
            .filter(|event| event.family == family)
        {
            let identity = event.digest()?;
            entries.push(json!({
                "locator":format!("{:020}", event.index), "identity":identity, "content_fingerprint":identity,
            }));
        }
        signed(
            json!({
                "schema_version":1, "source_family":family, "source_schema_version":schema,
                "enumeration_contract_version":enumeration, "cut_boundary":format!("JOURNAL_INDEX:{selected}"),
                "completeness_proof":"SOURCE_TRANSACTIONAL_JOURNAL_V1", "entries":entries,
            }),
            "cut_fingerprint",
            None,
        )
    }

    pub(super) async fn verify_admissions(
        &self,
        authority: &crate::storage::AuthorityTransaction<'_, '_>,
        subject: &str,
        namespace: &str,
    ) -> Result<Vec<Value>> {
        let tx = authority.sql();
        let mut admissions = BTreeMap::new();
        let mut receipts = BTreeMap::new();
        let mut runs = BTreeMap::new();
        let mut winners = BTreeMap::new();
        let mut completed = BTreeMap::new();
        for event in &self.0 {
            match event.family.as_str() {
                "PRODUCT_COMMAND_ADMISSION" => {
                    if event.source_row["schema_version"].as_u64() != Some(1)
                        || event.source_row["command_kind"]
                            .as_str()
                            .is_none_or(str::is_empty)
                        || admissions
                            .insert(event.locator.as_str(), &event.source_row)
                            .is_some()
                    {
                        return Err(Error::Invalid);
                    }
                    pin(&event.source_row["command_fingerprint"])?;
                }
                "PRODUCT_COMMAND_RECEIPT" => {
                    if event.source_row["schema_version"].as_u64() != Some(1)
                        || receipts
                            .insert(event.locator.as_str(), &event.source_row)
                            .is_some()
                    {
                        return Err(Error::Invalid);
                    }
                }
                "RESEARCH_RUN" if event.operation != "UPDATE" => {
                    if runs
                        .insert(event.locator.as_str(), &event.source_row)
                        .is_some()
                    {
                        return Err(Error::Invalid);
                    }
                }
                "RESEARCH_ATTEMPT" if event.source_row["state"] == "SUCCEEDED" => {
                    let run = event.source_row["run_id"].as_str().ok_or(Error::Invalid)?;
                    if winners.insert(run, &event.source_row).is_some() {
                        return Err(Error::Invalid);
                    }
                }
                "RESEARCH_RUN" if event.source_row["state"] == "COMPLETED" => {
                    completed.insert(event.locator.as_str(), &event.source_row);
                }
                "RESEARCH_RUN" | "RESEARCH_ATTEMPT" | MANUAL_FAMILY => {}
                _ => return Err(Error::Unavailable),
            }
        }
        let mut receipts_by_run = BTreeMap::new();
        for (command, receipt) in &receipts {
            let admission = admissions.get(command).ok_or(Error::Invalid)?;
            if receipt["command_kind"] != admission["command_kind"]
                || receipt["command_fingerprint"] != admission["command_fingerprint"]
                || receipt["outcome_kind"].as_str().is_none_or(str::is_empty)
                || receipt["outcome_id"].as_str().is_none_or(str::is_empty)
            {
                return Err(Error::Invalid);
            }
            if receipt["command_kind"] == "CREATE_RESEARCH_RUN" {
                let run_id = receipt["outcome_id"].as_str().ok_or(Error::Invalid)?;
                if receipt["outcome_kind"] != "RESEARCH_RUN"
                    || !runs.contains_key(run_id)
                    || receipt["accepted_at"] != runs[run_id]["queued_at"]
                    || crate::storage::research_run_id(
                        &crate::admission::CommandId::parse(command).map_err(|_| Error::Invalid)?,
                    ) != run_id
                    || receipts_by_run
                        .insert(run_id, (*command, *receipt))
                        .is_some()
                {
                    return Err(Error::Invalid);
                }
            }
        }
        const COMMANDS_PER_BATCH: usize = 16;
        let mut seen_subject = false;
        let mut results = Vec::with_capacity(completed.len());
        let ordered_runs: Vec<_> = runs.into_iter().collect();
        for batch in ordered_runs.chunks(COMMANDS_PER_BATCH) {
            let commands: Vec<_> = batch
                .iter()
                .filter_map(|(run_id, _)| receipts_by_run.get(run_id).map(|(command, _)| *command))
                .collect();
            let rows = admission_rows(tx, &commands, LIMIT / COMMANDS_PER_BATCH).await?;
            for &(run_id, run) in batch {
                let (command, receipt) = receipts_by_run.get(run_id).ok_or(Error::Unavailable)?;
                let specification = parse(
                    run["specification_payload"]
                        .as_str()
                        .ok_or(Error::Invalid)?
                        .as_bytes(),
                )?;
                let original = OriginalAdmission {
                    command_id: command,
                    run_id,
                    command_fingerprint: pin(&receipt["command_fingerprint"])?,
                    admission_fingerprint: pin(&run["admission_resolution_fingerprint"])?,
                    specification: &specification,
                    namespace,
                };
                let row = one_admission(&rows, command)?;
                // Keep large valid authorizations on the existing single-record budget.
                let identity = if row
                    .try_get::<_, Option<&str>>(3)
                    .map_err(|_| Error::Invalid)?
                    .is_some()
                {
                    verify_admission_row(row, original)?
                } else {
                    exact_admission(tx, original).await?
                };
                seen_subject |= identity.subject == subject;
                if let Some(run) = completed.get(run_id) {
                    results.push(publication::Success {
                        run,
                        winner: winners.get(run_id).ok_or(Error::Missing)?,
                        admission: identity,
                    });
                }
            }
        }
        // Admit-only commands (for example an unrelated grant) may be present,
        // but an unmatched Research creation cannot exhaustively prove absence.
        for (command, row) in admissions {
            if row["command_kind"] == "CREATE_RESEARCH_RUN" && !receipts.contains_key(command) {
                return Err(Error::Unavailable);
            }
        }
        let records = publication::verify(authority, &results).await?;
        if seen_subject {
            return Err(Error::Stale);
        }
        Ok(records)
    }
}

pub(super) struct AdmissionIdentity {
    subject: String,
    binding: String,
}

pub(super) async fn exact_admission(
    tx: &Transaction<'_>,
    original: OriginalAdmission<'_>,
) -> Result<AdmissionIdentity> {
    let rows = admission_rows(tx, &[original.command_id], LIMIT).await?;
    verify_admission_row(one_admission(&rows, original.command_id)?, original)
}

async fn admission_rows(
    tx: &Transaction<'_>,
    commands: &[&str],
    max_payload_bytes: usize,
) -> Result<BTreeMap<String, Vec<Row>>> {
    let rows = tx.query(
        "SELECT proof.* FROM unnest($1::text[]) requested(command_id)
         CROSS JOIN LATERAL (
             SELECT row_to_json(a)::text, row_to_json(m)::text, h.fingerprint,
                    CASE WHEN octet_length(h.payload) <= $2 THEN h.payload END, a.command_id::text,
                    to_char(c.accepted_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
             FROM public.research_novelty_admission a
             JOIN public.research_novelty_admission_subject m USING (command_id, admission_fingerprint)
             JOIN public.research_factor_study_authorization h ON h.command_id=a.command_id AND h.run_id=a.run_id
             JOIN public.product_command_receipt c ON c.command_id=h.command_id AND c.outcome_id=h.run_id::text
                 AND c.command_kind='CREATE_RESEARCH_RUN' AND c.outcome_kind='RESEARCH_RUN'
                 AND c.command_fingerprint=a.command_fingerprint
             WHERE a.command_id=requested.command_id::uuid ORDER BY m.ordinal LIMIT 2
         ) proof",
        &[&commands, &(max_payload_bytes as i32)],
    ).await.map_err(db)?;
    let mut by_command = BTreeMap::<String, Vec<Row>>::new();
    for row in rows {
        let command: String = row.try_get(4).map_err(|_| Error::Invalid)?;
        by_command.entry(command).or_default().push(row);
    }
    Ok(by_command)
}

fn one_admission<'a>(rows: &'a BTreeMap<String, Vec<Row>>, command: &str) -> Result<&'a Row> {
    match rows.get(command).map(Vec::as_slice).unwrap_or_default() {
        [one] => Ok(one),
        [] => Err(Error::Missing),
        _ => Err(Error::Invalid),
    }
}

fn verify_admission_row(row: &Row, original: OriginalAdmission<'_>) -> Result<AdmissionIdentity> {
    let OriginalAdmission {
        command_id,
        run_id,
        command_fingerprint,
        admission_fingerprint,
        specification,
        namespace,
    } = original;
    let parent = parse(
        row.try_get::<_, &str>(0)
            .map_err(|_| Error::Invalid)?
            .as_bytes(),
    )?;
    let mut member = parse(
        row.try_get::<_, &str>(1)
            .map_err(|_| Error::Invalid)?
            .as_bytes(),
    )?;
    let auth_digest: &str = row.try_get(2).map_err(|_| Error::Invalid)?;
    let auth: &str = row
        .try_get::<_, Option<&str>>(3)
        .map_err(|_| Error::Invalid)?
        .ok_or(Error::Unavailable)?;
    let authorization = parse(auth.as_bytes())?;
    let specification_fingerprint = digest(specification)?;
    let owner = authorization["actor_id"].as_str().ok_or(Error::Invalid)?;
    crate::admission::AuthenticatedSubject::from_authenticated_identity(owner)
        .map_err(|_| Error::Invalid)?;
    let input = &authorization["request"];
    let contract = match specification["study"]["schema_version"].as_u64() {
        Some(1) if input.get("sampling").is_none() => "ONLYALPHA_NATIVE_RESEARCH_RUN_COMMAND_V1",
        Some(2)
            if crate::admission::study_for(input)
                .is_ok_and(|plan| plan.to_record() == specification["study"]) =>
        {
            "ONLYALPHA_NATIVE_RESEARCH_RUN_COMMAND_V2"
        }
        _ => return Err(Error::Invalid),
    };
    let expected = digest(&json!({"contract":contract,"owner":owner,"input":input}))?;
    let prepared = &authorization["prepared_inputs"];
    let binding = &prepared["frozen_binding"];
    if crate::storage::sha256_hex(auth.as_bytes()) != auth_digest
        || canonical(&authorization)? != auth
        || expected != command_fingerprint
        || authorization["accepted_at"] != row.try_get::<_, &str>(5).map_err(|_| Error::Invalid)?
        || authorization["factor_id"] != specification["revision"]["factor_id"]
        || authorization["factor_revision_fingerprint"]
            != specification["revision"]["revision_fingerprint"]
        || authorization["factor_proposal_fingerprint"]
            != specification["revision"]["proposal_fingerprint"]
        || authorization["factor_confirmation_command_id"]
            != input["factor_confirmation_command_id"]
        || prepared["authoring_generation_fingerprint"]
            != specification["authoring_generation_fingerprint"]
        || binding["scope"] != json!({"run_id":run_id,"owner":owner,"namespace":namespace})
        || binding["kind"] != "RESEARCH"
        || binding["schema_version"] != 1
        || binding["specification_fingerprint"] != specification_fingerprint
        || binding["runtime_generation"] != specification["runtime_generation_fingerprint"]
        || binding["runtime_work_binding"] != prepared["runtime_work_binding"]
        || input["runtime_generation_fingerprint"]
            != specification["runtime_generation_fingerprint"]
        || parent["schema_version"].as_u64() != Some(2)
        || parent["command_id"] != command_id
        || parent["command_fingerprint"] != command_fingerprint
        || parent["run_id"] != run_id
        || parent["runtime_work_id"] != run_id
        || parent["admission_fingerprint"] != admission_fingerprint
        || authorization["schema_version"].as_u64() != Some(1)
        || authorization["contract"] != "ONLYALPHA_FACTOR_RESEARCH_AUTHORIZATION_V1"
        || authorization["semantic_store_id"] != namespace
        || authorization["command_id"] != command_id
        || authorization["request"]["research_command_id"] != command_id
        || authorization["command_fingerprint"] != command_fingerprint
        || authorization["run_id"] != run_id
        || authorization["novelty_admission_fingerprint"] != admission_fingerprint
        || authorization["specification_fingerprint"] != specification_fingerprint
        || authorization["prepared_inputs"]["specification"] != *specification
        || member["command_id"] != command_id
        || member["admission_fingerprint"] != admission_fingerprint
        || member["ordinal"].as_u64() != Some(0)
        || member["schema_version"].as_u64() != Some(1)
    {
        return Err(Error::Invalid);
    }
    for key in [
        "novelty_decision_fingerprint",
        "canonical_intent_fingerprint",
        "decision_time_proof_fingerprint",
        "action_time_proof_fingerprint",
    ] {
        if !parent[key].is_null() {
            return Err(Error::Invalid);
        }
        pin(&member[key])?;
    }
    if !parent["evaluation_subject_fingerprint"].is_null()
        || !parent["same_subject_guard_key"].is_null()
    {
        return Err(Error::Invalid);
    }
    for key in [
        "command_fingerprint",
        "decision_group_fingerprint",
        "action_source_manifest_fingerprint",
    ] {
        pin(&parent[key])?;
    }
    let evaluation = crate::admission::novelty_subject_for_run_spec(specification)
        .map_err(|_| Error::Invalid)?;
    let subject = evaluation.fingerprint()?;
    if member["evaluation_subject_fingerprint"] != subject
        || member["same_subject_guard_key"] != subject_guard(&subject)?
        || parent["subject_set_fingerprint"] != evaluation.set_fingerprint()?
    {
        return Err(Error::Invalid);
    }
    let row = member.as_object_mut().ok_or(Error::Invalid)?;
    row.remove("command_id");
    row.remove("admission_fingerprint");
    let admission = parent_record(command_id, &parent, &[member])?;
    if admission["admission_fingerprint"] != admission_fingerprint {
        return Err(Error::Invalid);
    }
    Ok(AdmissionIdentity {
        subject,
        binding: digest(binding)?,
    })
}

pub(super) fn parent_record(command: &str, parent: &Value, members: &[Value]) -> Result<Value> {
    signed(
        json!({
            "schema_version":2, "command_id":command, "command_fingerprint":parent["command_fingerprint"],
            "decision_group_fingerprint":parent["decision_group_fingerprint"],
            "subject_set_fingerprint":parent["subject_set_fingerprint"],
            "action_source_manifest_fingerprint":parent["action_source_manifest_fingerprint"],
            "runtime_work_id":parent["run_id"], "run_id":parent["run_id"], "members":members,
        }),
        "admission_fingerprint",
        Some("onlyalpha.research.novelty-admission-v2"),
    )
}

pub(super) async fn write_cut(tx: &Transaction<'_>, cut: &Value, frontier: i64) -> Result<()> {
    let fingerprint = pin(&cut["cut_fingerprint"])?;
    let family = cut["source_family"].as_str().ok_or(Error::Invalid)?;
    let document = canonical(cut)?;
    tx.execute(
        "INSERT INTO public.research_source_closed_cut
            (cut_fingerprint,source_family,frontier,canonical_document,schema_version)
         VALUES($1,$2,$3,$4,1) ON CONFLICT(cut_fingerprint) DO NOTHING",
        &[&fingerprint, &family, &frontier, &document],
    )
    .await
    .map_err(db)?;
    verify_cut(tx, cut, frontier).await
}

pub(super) async fn verify_cut(tx: &Transaction<'_>, cut: &Value, frontier: i64) -> Result<()> {
    let row = tx
        .query_opt(
            "SELECT source_family,frontier,canonical_document,schema_version
           FROM public.research_source_closed_cut WHERE cut_fingerprint=$1",
            &[&pin(&cut["cut_fingerprint"])?],
        )
        .await
        .map_err(db)?
        .ok_or(Error::Missing)?;
    if cut["source_family"] != row.try_get::<_, &str>(0).map_err(|_| Error::Invalid)?
        || frontier != row.try_get::<_, i64>(1).map_err(|_| Error::Invalid)?
        || canonical(cut)? != row.try_get::<_, &str>(2).map_err(|_| Error::Invalid)?
        || row.try_get::<_, i16>(3).map_err(|_| Error::Invalid)? != 1
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) async fn xid(tx: &Transaction<'_>) -> Result<String> {
    tx.query_one("SELECT pg_catalog.pg_current_xact_id()::text", &[])
        .await
        .map_err(db)?
        .try_get(0)
        .map_err(|_| Error::Invalid)
}

pub(super) fn db(_: tokio_postgres::Error) -> Error {
    Error::Unavailable
}
