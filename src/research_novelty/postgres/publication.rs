//! 仅核对原历史切点内的完成引用。这里不装载数值正文，也不签发结果复用或晋级许可。
use super::{AdmissionIdentity, Error, Result, db, parse};
use crate::storage::AuthorityTransaction;
use onlyalpha_json::{Value, json};

pub(super) struct Success<'a> {
    pub run: &'a Value,
    pub winner: &'a Value,
    pub admission: AdmissionIdentity,
}

// 先按原 Run 划定范围。每个结果至多返回四个成员摘要和一个赢家，避免与
// Source 历史或历次心跳联接。原受理绑定、发布、成员和成功终态均不可变。
const REFERENCES: &str = r#"
    SELECT jsonb_build_object(
        'run_id',r.run_id,'revision',r.revision,'finished_at',r.finished_at,'winner',a,
        'research_result_fingerprint',r.research_result_fingerprint,
        'publication_fingerprint',p.publication_fingerprint,
        'binding_fingerprint',p.binding_fingerprint,
        'members',inventory.members)::text
    FROM unnest($1::text[]) WITH ORDINALITY requested(id,ordinal)
    JOIN public.job_publication p ON p.run_id=requested.id::uuid AND p.job_kind='RESEARCH'
    JOIN public.job_frozen_binding b USING (job_kind,run_id,binding_fingerprint)
    JOIN public.research_run r ON r.run_id=p.run_id AND r.state='COMPLETED'
        AND r.artifact_content_fingerprint=p.publication_fingerprint
        AND r.specification_fingerprint=b.specification_fingerprint
        AND r.admission_resolution_fingerprint=b.admission_fingerprint
    JOIN public.research_run_attempt a ON a.run_id=p.run_id AND a.state='SUCCEEDED'
        AND a.attempt_id=p.attempt_id AND a.attempt_number=p.attempt_number
        AND a.worker_instance_id=p.worker_id AND p.fence=p.attempt_number
        AND a.finished_at>=a.last_heartbeat_at AND a.finished_at<a.lease_expires_at
    CROSS JOIN LATERAL (
        SELECT jsonb_agg(jsonb_build_object(
            'key',m.member_key,
            'descriptor_fingerprint',encode(sha256(convert_to(m.descriptor,'UTF8')),'hex'),
            'content_fingerprint',m.content_fingerprint) ORDER BY m.member_key COLLATE "C") members,
            array_agg(m.content_fingerprint) FILTER (WHERE m.member_key='causal_evidence') causal
        FROM public.job_result_member m WHERE m.job_kind=p.job_kind AND m.run_id=p.run_id
        HAVING count(*)=4 AND bool_and((m.descriptor::jsonb->>'kind')
            IS NOT DISTINCT FROM upper(m.member_key COLLATE "C"))
    ) inventory
    WHERE b.namespace_id=$2::text::uuid AND r.calculation_execution_evidence_fingerprints=inventory.causal
        AND NOT EXISTS (SELECT FROM public.research_run_attempt other
            WHERE other.run_id=p.run_id AND other.state='SUCCEEDED' AND other.attempt_id<>p.attempt_id)
    ORDER BY requested.ordinal
"#;

pub(super) async fn verify(
    authority: &AuthorityTransaction<'_, '_>,
    completed: &[Success<'_>],
) -> Result<Vec<Value>> {
    if completed.is_empty() {
        return Ok(Vec::new());
    }
    let namespace = authority.semantic_store();
    authority
        .job_read(async |tx| {
            let mut records = Vec::with_capacity(completed.len());
            for batch in completed.chunks(32) {
                let runs = batch
                    .iter()
                    .map(|s| s.run["run_id"].as_str().ok_or(Error::Invalid))
                    .collect::<Result<Vec<_>>>()?;
                let rows = tx
                    .query(REFERENCES, &[&runs, &namespace])
                    .await
                    .map_err(db)?;
                if rows.len() != batch.len() {
                    return Err(Error::Missing);
                }
                for (success, row) in batch.iter().zip(rows) {
                    let receipt = parse(
                        row.try_get::<_, &str>(0)
                            .map_err(|_| Error::Invalid)?
                            .as_bytes(),
                    )?;
                    records.push(success.record(&receipt)?);
                }
            }
            Ok(records)
        })
        .await
}

impl Success<'_> {
    pub(super) fn record(&self, receipt: &Value) -> Result<Value> {
        let members = receipt["members"].as_array().ok_or(Error::Invalid)?;
        if receipt["run_id"] != self.run["run_id"]
            || receipt["revision"] != self.run["revision"]
            || receipt["finished_at"] != self.run["finished_at"]
            || receipt["winner"] != *self.winner
            || receipt["binding_fingerprint"] != self.admission.binding
            || receipt["research_result_fingerprint"] != self.run["research_result_fingerprint"]
            || receipt["publication_fingerprint"] != self.run["artifact_content_fingerprint"]
            || members.iter().map(|m| m["key"].as_str()).ne([
                Some("calculation_values"),
                Some("causal_evidence"),
                Some("research_report"),
                Some("statistics"),
            ])
            || self.run["calculation_execution_evidence_fingerprints"][0]
                != members[1]["content_fingerprint"]
        {
            return Err(Error::Invalid);
        }
        let (_, publication) =
            crate::storage::publication::manifest(&self.admission.binding, members.clone())
                .map_err(|_| Error::Invalid)?;
        if receipt["publication_fingerprint"] != publication {
            return Err(Error::Invalid);
        }
        Ok(json!({
            "evaluation_subject_fingerprint":self.admission.subject,
            "run_id":self.run["run_id"],"revision":self.run["revision"],
            "attempt_id":self.winner["attempt_id"],"publication_fingerprint":publication,
            "research_result_fingerprint":self.run["research_result_fingerprint"],
            "causal_evidence_fingerprint":members[1]["content_fingerprint"],
        }))
    }
}
