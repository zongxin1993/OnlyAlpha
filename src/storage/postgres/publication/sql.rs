//! 仅使用封闭的作业种类生成发布语句。独立数据库用例按真实参数验证这些语句。
use super::{RunCommandKind, tables};

pub(super) const INSERT_MEMBER: &str = "INSERT INTO public.job_result_member
            (job_kind,run_id,member_key,descriptor,content,content_fingerprint,block_index,block_count)
            VALUES ($1,$2::text::uuid,$3,$4,$5,$6,$7,$8)";

pub(super) const INSERT_PUBLICATION: &str = "INSERT INTO public.job_publication
        (job_kind,run_id,attempt_id,worker_id,attempt_number,fence,binding_fingerprint,
            publication_fingerprint,manifest_payload)
        VALUES ($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,$6,$7,$8,$9)";

pub(super) fn finish_run(kind: RunCommandKind) -> String {
    let (table, _) = tables(kind);
    let columns = match kind {
        RunCommandKind::Research => {
            "artifact_content_fingerprint=$4,research_result_fingerprint=$5,
              calculation_execution_evidence_fingerprints=ARRAY[$6::text]"
        }
        RunCommandKind::Backtest => {
            "result_fingerprint=$4,evidence_fingerprint=$5,determinism_fingerprint=$6"
        }
    };
    format!("UPDATE public.{table} r
        SET state='COMPLETED',revision=revision+1,finished_at=$3,{columns}
        WHERE r.run_id=$1::text::uuid AND r.revision=$2 AND r.state='RUNNING'
        AND r.started_at <= $3 AND r.cancel_requested_at IS NULL AND EXISTS (
            SELECT FROM public.{table}_attempt a WHERE a.run_id=r.run_id AND a.attempt_id=$7::text::uuid
            AND a.state='SUCCEEDED' AND a.finished_at=$8 AND a.lease_expires_at>clock_timestamp())")
}
