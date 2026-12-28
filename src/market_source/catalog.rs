use std::collections::BTreeSet;

use onlyalpha_domain::{
    base::OnlyDomainModel,
    market::{OnlyBarType, OnlyBarTypeInput},
};
use onlyalpha_json::{Value, json, parse_record};
use onlyalpha_market_data_construction::OnlyConstructionIdentity;

use super::{
    MAX_CATALOG_BYTES, MAX_PHYSICAL_ROWS, PARTITION_NAMES, PhysicalPartition,
    SourceProofError::{self, BudgetExceeded, Mismatch, MissingEvidence, Unavailable},
    array, construction_projection, exact_fields, fingerprint, integer, is_digest, normalize_utc,
    text, utc,
};
use crate::storage::AuthorityTransaction;

const SCOPE_FIELDS: &[&str] = &[
    "source_id",
    "market",
    "instrument_id",
    "data_kind",
    "start_ns",
    "end_ns",
    "data_version",
    "bar_type",
    "first_sequence",
    "last_sequence",
    "bar_construction",
];
pub(super) const BAR_SEAL_CHECKS: &[&str] = &[
    "SEGMENT_HASH_VERIFIED",
    "SCHEMA_COMPATIBLE",
    "CANONICAL_IDENTITY_UNIQUE",
    "REQUESTED_SCOPE_VERIFIED",
    "COVERAGE_COMPLETE",
    "NO_UNRESOLVED_CORRUPTION",
    "BAR_TEMPORAL_GRID_VERIFIED",
];
const MAX_REVISION_CHAIN: usize = 256;

pub(super) struct Scope<'a> {
    record: &'a Value,
    start: i64,
    end: i64,
    stride: i64,
}

impl<'a> Scope<'a> {
    pub(super) fn parse(record: &'a Value) -> Result<Self, SourceProofError> {
        exact_fields(record, SCOPE_FIELDS)?;
        let start = integer(&record["start_ns"])?;
        let end = integer(&record["end_ns"])?;
        let source = text(&record["source_id"])?;
        let instrument = text(&record["instrument_id"])?;
        text(&record["market"])?;
        text(&record["data_version"])?;
        let construction = OnlyConstructionIdentity::from_record(&record["bar_construction"])
            .map_err(|_| Mismatch)?;
        let plan = construction.plan();
        let bar_type = OnlyBarType::new(OnlyBarTypeInput {
            instrument_id: instrument.parse().map_err(|_| Mismatch)?,
            semantic: plan.target().clone(),
        })
        .map_err(|_| Mismatch)?;
        let stride = plan
            .target()
            .stride_minutes()
            .ok()
            .and_then(|minutes| i64::try_from(minutes).ok())
            .and_then(|minutes| minutes.checked_mul(60_000_000_000))
            .filter(|stride| *stride > 0)
            .ok_or(Mismatch)?;
        let window = plan
            .target()
            .window_minutes()
            .ok()
            .and_then(|minutes| i64::try_from(minutes).ok())
            .and_then(|minutes| minutes.checked_mul(60_000_000_000))
            .ok_or(Mismatch)?;
        let origin = i64::try_from(plan.grid_origin()).map_err(|_| Mismatch)?;
        let width = i128::from(end) - i128::from(start);
        if record["data_kind"] != "BAR"
            || !record["first_sequence"].is_null()
            || !record["last_sequence"].is_null()
            || !plan.recipe().is_native()
            || !plan.target().is_aligned()
            || window != stride
            || plan.context().source() != source
            || plan.context().instrument() != bar_type.instrument_id()
            || record["data_version"] != record["bar_construction"]["data_version"]
            || record["bar_type"] != fingerprint(&bar_type.to_record())?
            || width <= 0
            || width % i128::from(stride) != 0
            || (i128::from(start) - i128::from(origin)) % i128::from(stride) != 0
        {
            return Err(Mismatch);
        }
        Ok(Self {
            record,
            start,
            end,
            stride,
        })
    }

    pub(super) fn grid(&self) -> (i64, i64, i64) {
        (self.start, self.end, self.stride)
    }

    pub(super) fn projection(&self) -> Value {
        let mut record = self.record.clone();
        project_construction(&mut record);
        record
    }

    pub(super) fn verify_segment(&self, record: &Value) -> Result<(), SourceProofError> {
        for field in SCOPE_FIELDS {
            if !matches!(*field, "start_ns" | "end_ns")
                && record.get(*field) != self.record.get(*field)
            {
                return Err(Mismatch);
            }
        }
        let start = integer(&record["start_ns"])?;
        let end = integer(&record["end_ns"])?;
        let grid_aligned =
            |time: i64| (i128::from(time) - i128::from(self.start)) % i128::from(self.stride) == 0;
        if start >= end
            || start >= self.end
            || end <= self.start
            || !grid_aligned(start)
            || !grid_aligned(end)
        {
            return Err(Mismatch);
        }
        Ok(())
    }
}

pub(super) struct Segment {
    pub(super) id: String,
    pub(super) partitions: [PhysicalPartition; 4],
    pub(super) record: Value,
    pub(super) proof: Value,
}

type SegmentRefs = Vec<(String, String)>;

// 同一事务中按 (owner, ordinal) 主键翻页，跨页仍须校验目录顺序和原件身份。
const REF_PAGE: usize = 128;

fn append_reference(refs: &mut SegmentRefs, value: &Value) -> Result<(), SourceProofError> {
    let segment = text(&value["segment_id"])?;
    let hash = text(&value["segment_content_hash"])?;
    if value["ordinal"].as_u64() != Some(refs.len() as u64)
        || !is_digest(hash)
        || refs
            .last()
            .is_some_and(|(prior, _)| prior.as_str() >= segment)
    {
        return Err(Mismatch);
    }
    refs.push((segment.into(), hash.into()));
    Ok(())
}

pub(super) struct SealedCatalog {
    pub(super) revision: Value,
    pub(super) manifest: Value,
    pub(super) seal: Value,
    pub(super) segments: Vec<Segment>,
}

struct RevisionRecord {
    revision: Value,
    manifest: Value,
    seal: Value,
    refs: SegmentRefs,
    parent: Option<String>,
}

pub(super) struct Catalog<'tx, 'client, 'scope> {
    authority: &'tx AuthorityTransaction<'client, 'scope>,
    remaining_bytes: usize,
}

impl<'tx, 'client, 'scope> Catalog<'tx, 'client, 'scope> {
    pub(super) fn new(authority: &'tx AuthorityTransaction<'client, 'scope>) -> Self {
        Self {
            authority,
            remaining_bytes: MAX_CATALOG_BYTES,
        }
    }

    pub(super) async fn load(
        &mut self,
        fingerprint: &str,
        scope: &Scope<'_>,
    ) -> Result<SealedCatalog, SourceProofError> {
        let original = format!("market-data-revision:{fingerprint}");
        let selected = self.revision(&original, scope).await?;
        let mut parent = selected.parent;
        let mut seen = BTreeSet::from([original]);
        while let Some(id) = parent {
            if seen.len() >= MAX_REVISION_CHAIN {
                return Err(BudgetExceeded);
            }
            if !seen.insert(id.clone()) {
                return Err(Mismatch);
            }
            parent = self.revision(&id, scope).await?.parent;
        }
        let mut segments = Vec::with_capacity(selected.refs.len());
        for (id, content_hash) in selected.refs {
            segments.push(self.segment(id, &content_hash, scope).await?);
        }
        Ok(SealedCatalog {
            revision: selected.revision,
            manifest: selected.manifest,
            seal: selected.seal,
            segments,
        })
    }

    fn parse_row(&mut self, raw: Option<&str>) -> Result<Value, SourceProofError> {
        let raw = raw.ok_or(BudgetExceeded)?;
        self.remaining_bytes = self
            .remaining_bytes
            .checked_sub(raw.len())
            .ok_or(BudgetExceeded)?;
        parse_record(raw.as_bytes(), MAX_CATALOG_BYTES).map_err(|_| Mismatch)
    }

    async fn read_record(&mut self, statement: &str, id: &str) -> Result<Value, SourceProofError> {
        let row = self
            .authority
            .sql()
            .query_opt(statement, &[&id, &(self.remaining_bytes as i32)])
            .await
            .map_err(|_| Unavailable)?
            .ok_or(MissingEvidence)?;
        self.parse_row(row.try_get(0).map_err(|_| Unavailable)?)
    }

    async fn read_refs(
        &mut self,
        statement: &str,
        id: &str,
    ) -> Result<SegmentRefs, SourceProofError> {
        let mut refs = Vec::new();
        loop {
            let from = i32::try_from(refs.len()).map_err(|_| BudgetExceeded)?;
            let rows = self
                .authority
                .sql()
                .query(
                    statement,
                    &[
                        &id,
                        &(REF_PAGE as i64),
                        &(self.remaining_bytes.min(1024) as i32),
                        &from,
                    ],
                )
                .await
                .map_err(|_| Unavailable)?;
            let last = rows.len() < REF_PAGE;
            for row in rows {
                let value = self.parse_row(row.try_get(0).map_err(|_| Unavailable)?)?;
                append_reference(&mut refs, &value)?;
            }
            if last {
                break;
            }
        }
        if refs.is_empty() {
            return Err(MissingEvidence);
        }
        Ok(refs)
    }

    async fn revision(
        &mut self,
        id: &str,
        scope: &Scope<'_>,
    ) -> Result<RevisionRecord, SourceProofError> {
        let document = self
            .read_record(
                "SELECT CASE WHEN octet_length(d) <= $2 THEN d END FROM
                 (SELECT jsonb_build_object('revision', to_jsonb(r), 'manifest', to_jsonb(m),
                       'seal', to_jsonb(s))::text AS d
                  FROM public.market_data_revision AS r
                  JOIN public.market_coverage_manifest AS m USING (manifest_id)
                  LEFT JOIN public.market_revision_seal AS s USING (revision_id)
                  WHERE r.revision_id = $1) AS retained",
                id,
            )
            .await?;
        let revision = &document["revision"];
        let manifest = &document["manifest"];
        let seal = &document["seal"];
        if seal.is_null() {
            return Err(MissingEvidence);
        }
        let manifest_id = text(&manifest["manifest_id"])?;
        if revision["revision_id"] != id
            || revision["manifest_id"] != manifest_id
            || revision["scope"] != *scope.record
            || manifest["scope"] != *scope.record
            || manifest["coverage_status"] != "COMPLETE"
            || manifest["complete"] != true
            || !array(&manifest["issues"])?.is_empty()
            || !array(&manifest["gaps"])?.is_empty()
            || utc(&manifest["created_at"])? > utc(&revision["created_at"])?
            || utc(&revision["created_at"])? > utc(&seal["sealed_at"])?
        {
            return Err(Mismatch);
        }
        for proof in array(&manifest["proof"])? {
            text(proof)?;
        }
        let refs = self
            .read_refs(
                "SELECT CASE WHEN octet_length(d) <= $3 THEN d END FROM (
                 SELECT to_jsonb(rs)::text AS d FROM public.market_revision_segment AS rs
                 WHERE rs.revision_id = $1 AND rs.ordinal >= $4 ORDER BY rs.ordinal LIMIT $2
             ) AS retained",
                id,
            )
            .await?;
        let manifest_refs = self
            .read_refs(
                "SELECT CASE WHEN octet_length(d) <= $3 THEN d END FROM (
                 SELECT to_jsonb(ms)::text AS d FROM public.market_coverage_manifest_segment AS ms
                 WHERE ms.manifest_id = $1 AND ms.ordinal >= $4 ORDER BY ms.ordinal LIMIT $2
             ) AS retained",
                manifest_id,
            )
            .await?;
        if manifest_refs != refs {
            return Err(Mismatch);
        }
        let manifest_hash = fingerprint(&json!({
            "scope": scope.projection(), "segments": refs,
            "coverage_status": manifest["coverage_status"], "proof": manifest["proof"],
            "issues": manifest["issues"], "gaps": manifest["gaps"],
        }))?;
        if manifest["manifest_fingerprint"] != manifest_hash
            || manifest_id != format!("manifest:{manifest_hash}")
        {
            return Err(Mismatch);
        }
        verify_normalizers(&revision["normalizers"])?;
        let parent = &revision["parent_revision_id"];
        let parent_id = if parent.is_null() {
            None
        } else {
            let id = text(parent)?;
            if !id
                .strip_prefix("market-data-revision:")
                .is_some_and(is_digest)
            {
                return Err(Mismatch);
            }
            Some(id.to_owned())
        };
        let reason = text(&revision["creation_reason"])?;
        let revision_hash = fingerprint(&json!({
            "scope": scope.projection(), "manifest": manifest_hash, "segments": refs,
            "normalizers": revision["normalizers"], "parent": parent, "reason": reason,
        }))?;
        let seal_checks = json!(BAR_SEAL_CHECKS);
        let seal_hash = fingerprint(&json!({
            "revision": revision_hash, "manifest": manifest_hash, "checks": seal_checks,
        }))?;
        if revision["revision_fingerprint"] != revision_hash
            || id != format!("market-data-revision:{revision_hash}")
            || seal["revision_id"] != id
            || seal["revision_fingerprint"] != revision_hash
            || seal["checks"] != seal_checks
            || seal["seal_id"] != format!("seal:{seal_hash}")
        {
            return Err(Mismatch);
        }
        let mut seal = seal.clone();
        normalize_utc(&mut seal["sealed_at"])?;
        Ok(RevisionRecord {
            revision: json!({
                "revision_id":id,"scope":revision["scope"],"manifest_id":manifest_id,
                "segment_refs":refs,"normalizers":revision["normalizers"],"parent_revision_id":parent,
                "creation_reason":reason,"fingerprint":revision_hash,
            }),
            manifest: json!({
                "manifest_id":manifest_id,"scope":manifest["scope"],"segment_refs":refs,
                "coverage_status":"COMPLETE","proof":manifest["proof"],"issues":manifest["issues"],
                "gaps":manifest["gaps"],"fingerprint":manifest_hash,
            }),
            seal,
            refs,
            parent: parent_id,
        })
    }

    async fn segment(
        &mut self,
        id: String,
        content_hash: &str,
        scope: &Scope<'_>,
    ) -> Result<Segment, SourceProofError> {
        let document = self
            .read_record(
                "SELECT CASE WHEN octet_length(d) <= $2 THEN d END FROM
                (SELECT jsonb_build_object('segment', to_jsonb(g), 'source', to_jsonb(s),
                     'session', to_jsonb(c), 'physical', to_jsonb(p), 'committed',
                     (SELECT jsonb_agg(to_jsonb(e)) FROM public.market_segment_state_event AS e
                      WHERE e.segment_id = g.segment_id AND e.state IN
                        ('COMMITTED', 'DURABLE_SEGMENT_COMMITTED')))::text AS d
                 FROM public.market_ingest_segment AS g
                 JOIN public.market_source AS s USING (source_id)
                 JOIN public.market_capture_session AS c USING (capture_session_id)
                 LEFT JOIN public.market_segment_physical_proof AS p USING (segment_id)
                 WHERE g.segment_id = $1) AS retained",
                &id,
            )
            .await?;
        let mut record = document["segment"].clone();
        let source = &document["source"];
        let session = &document["session"];
        let physical = &document["physical"];
        if document["committed"].is_null() || physical.is_null() {
            return Err(MissingEvidence);
        }
        let committed = array(&document["committed"])?;
        scope.verify_segment(&record)?;
        let sealed_at = utc(&record["sealed_at"])?;
        let created_at = utc(&record["created_at"])?;
        let capture_id = text(&record["capture_session_id"])?;
        if record["segment_id"] != id
            || record["content_hash"] != content_hash
            || record["schema_version"] != 1
            || source["schema_version"] != 1
            || session["capture_session_id"] != capture_id
            || !fields_match(
                source,
                &record,
                &["source_id", "provider", "venue", "market"],
            )
            || !fields_match(
                session,
                &record,
                &[
                    "capture_session_id",
                    "source_id",
                    "capture_mode",
                    "provider_schema",
                    "codec",
                ],
            )
            || record["integration_binding_fingerprint"]
                != record["bar_construction"]["plan"]["integration_revision_fingerprint"]
            || created_at > sealed_at
            || utc(&session["started_at"])? > created_at
            || (!session["ended_at"].is_null() && utc(&session["ended_at"])? < sealed_at)
            || committed.is_empty()
        {
            return Err(Mismatch);
        }
        for event in committed {
            if event["segment_id"] != id
                || event["detail"]["content_hash"] != content_hash
                || utc(&event["occurred_at"])? < sealed_at
            {
                return Err(Mismatch);
            }
        }
        normalize_utc(&mut record["created_at"])?;
        normalize_utc(&mut record["sealed_at"])?;
        project_construction(&mut record);
        let partitions = physical_partitions(physical, &record, &id, content_hash)?;
        Ok(Segment {
            id,
            partitions,
            record,
            proof: physical["proof"].clone(),
        })
    }
}

pub(super) fn project_construction(record: &mut Value) {
    record["bar_construction"] = construction_projection(&record["bar_construction"]);
}

fn verify_normalizers(value: &Value) -> Result<(), SourceProofError> {
    let mut prior = None;
    for current in array(value)? {
        let [id, version] = array(current)? else {
            return Err(Mismatch);
        };
        let pair = (text(id)?, text(version)?);
        if prior.is_some_and(|prior| prior >= pair) {
            return Err(Mismatch);
        }
        prior = Some(pair);
    }
    if prior.is_none() {
        return Err(Mismatch);
    }
    Ok(())
}

fn fields_match(left: &Value, right: &Value, keys: &[&str]) -> bool {
    keys.iter()
        .all(|key| left[*key] == right[*key] && text(&left[*key]).is_ok())
}

pub(super) fn physical_partitions(
    physical: &Value,
    segment: &Value,
    id: &str,
    content_hash: &str,
) -> Result<[PhysicalPartition; 4], SourceProofError> {
    let proof = &physical["proof"];
    exact_fields(
        proof,
        &[
            "schema_version",
            "segment_id",
            "segment_content_hash",
            "segment_metadata_fingerprint",
            "raw_count",
            "canonical_count",
            "partitions",
            "fingerprint",
        ],
    )?;
    let metadata = fingerprint(segment)?;
    let raw_count = segment["raw_count"]
        .as_u64()
        .filter(|count| *count > 0)
        .ok_or(Mismatch)?;
    let canonical_count = segment["canonical_count"]
        .as_u64()
        .filter(|count| *count > 0)
        .ok_or(Mismatch)?;
    if physical["segment_id"] != id
        || proof["schema_version"] != 1
        || proof["segment_id"] != id
        || proof["segment_content_hash"] != content_hash
        || proof["segment_metadata_fingerprint"] != metadata
        || proof["raw_count"] != raw_count
        || proof["canonical_count"] != canonical_count
        || segment["record_count"] != raw_count
    {
        return Err(Mismatch);
    }
    let partitions = array(&proof["partitions"])?;
    if partitions.len() != PARTITION_NAMES.len() {
        return Err(Mismatch);
    }
    let mut checked = Vec::with_capacity(partitions.len());
    for (part, table) in partitions.iter().zip(PARTITION_NAMES) {
        exact_fields(part, &["table", "row_count", "row_set_digest"])?;
        let count = part["row_count"].as_u64().ok_or(Mismatch)?;
        let digest = text(&part["row_set_digest"])?;
        let expected_count = match table {
            "market_bar" => canonical_count,
            "market_raw_event" => raw_count,
            _ => 0,
        };
        if part["table"] != table || count != expected_count || !is_digest(digest) {
            return Err(Mismatch);
        }
        let rows = usize::try_from(count)
            .ok()
            .filter(|rows| *rows <= MAX_PHYSICAL_ROWS)
            .ok_or(BudgetExceeded)?;
        checked.push(PhysicalPartition {
            table: table.into(),
            rows,
            digest: digest.into(),
        });
    }
    let proof_hash = fingerprint(&json!([
        1,
        id,
        content_hash,
        metadata,
        raw_count,
        canonical_count,
        partitions
    ]))?;
    if proof["fingerprint"] != proof_hash || physical["proof_fingerprint"] != proof_hash {
        return Err(Mismatch);
    }
    checked.try_into().map_err(|_| Mismatch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_pages_preserve_a_single_ordinal_and_identity_order() {
        let mut refs = Vec::new();
        let reference = |ordinal: usize, id: usize| {
            json!({"ordinal":ordinal,"segment_id":format!("segment:{id:08}"),
                   "segment_content_hash":"a".repeat(64)})
        };
        for i in 0..=1440 {
            if i > 0 && i % REF_PAGE == 0 {
                for bad in [
                    reference(i - 1, i),
                    reference(i + 1, i),
                    reference(i, i - 1),
                ] {
                    assert_eq!(append_reference(&mut refs, &bad), Err(Mismatch));
                    assert_eq!(refs.len(), i);
                }
            }
            append_reference(&mut refs, &reference(i, i)).unwrap();
        }
        assert_eq!(refs.len(), 1441);
        let mut bad = reference(1441, 1441);
        bad["segment_content_hash"] = "wrong".into();
        assert_eq!(append_reference(&mut refs, &bad), Err(Mismatch));
    }
}
