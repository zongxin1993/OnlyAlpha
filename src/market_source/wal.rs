//! Durable segment for one verified, provenance-bound source input.

use std::io::Write;

use base64::{Engine, engine::general_purpose::STANDARD};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    market::OnlyBar,
    time::{OnlyTimestamp, OnlyUtcDateTime},
};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use sha2::{Digest, Sha256};

use super::{
    SourceProofError as Error, array, catalog::Scope, fingerprint, integer, is_digest,
    normalize_utc, text,
};
use crate::storage::{
    protected_files::{ProtectedDirectory, ProtectedFileError, Publish, read_bounded},
    sha256_hex,
};

const FRAME_LIMIT: usize = 16 * 1024 * 1024;
const MAGIC: &[u8; 5] = b"OAMD\x01";
const HEADER: usize = 53;

type Result<T> = std::result::Result<T, Error>;

pub(super) struct ArchiveInput<'a> {
    pub(super) scope: &'a Value,
    pub(super) binding: &'a str,
    pub(super) captured_at: OnlyUtcDateTime,
    pub(super) acquisition_id: &'a str,
    pub(super) original: &'a [u8],
    pub(super) provenance: &'a Value,
    pub(super) fact_ids: &'a [String],
    pub(super) bars: &'a [OnlyBar],
}

pub(super) struct SealedArchive {
    record: Value,
    bundle: Value,
}

impl SealedArchive {
    /// A crash after this durable witness cannot authorize another delivery.
    pub(super) fn authorize_submission(&self, root: &ProtectedDirectory) -> Result<bool> {
        let id = text(&self.record["segment_id"])?;
        let name = format!("{id}.submitted.json");
        let document = json!({"schema_version":1,"segment_id":id,"segment_content_hash":self.record["content_hash"]});
        let body =
            encode_record(&document, super::MAX_CATALOG_BYTES).map_err(|_| Error::Mismatch)?;
        let lock = root.lock_file(".writer.lock", true, true).map_err(io)?;
        let first = !root.exists(&name).map_err(io)?;
        put_exact(root, &name, &body)?;
        root.verify_file(".writer.lock", &lock).map_err(io)?;
        Ok(first)
    }

    pub(super) fn record(&self) -> &Value {
        &self.record
    }

    pub(super) fn bundle(&self) -> &Value {
        &self.bundle
    }

    pub(super) fn recover(
        root: &ProtectedDirectory,
        scope: &Value,
        binding: &str,
        acquisition: &str,
        archive_sha256: &str,
        provenance: &Value,
        repair_from_attempt: Option<OnlyUtcDateTime>,
    ) -> Result<Option<Self>> {
        Self::open_archive(
            root,
            scope,
            binding,
            acquisition,
            archive_sha256,
            provenance,
            Some(repair_from_attempt),
        )
    }

    pub(super) fn read_sealed(
        root: &ProtectedDirectory,
        scope: &Value,
        binding: &str,
        acquisition: &str,
        archive_sha256: &str,
        provenance: &Value,
    ) -> Result<Self> {
        Self::open_archive(
            root,
            scope,
            binding,
            acquisition,
            archive_sha256,
            provenance,
            None,
        )?
        .ok_or(Error::MissingEvidence)
    }

    fn open_archive(
        root: &ProtectedDirectory,
        scope: &Value,
        binding: &str,
        acquisition: &str,
        archive_sha256: &str,
        provenance: &Value,
        repair: Option<Option<OnlyUtcDateTime>>,
    ) -> Result<Option<Self>> {
        let (session, id) = segment_ids(scope, binding, acquisition, archive_sha256)?;
        let wal_name = format!("{id}.sealed.wal");
        let record_name = format!("{id}.segment.json");
        let lock = root
            .lock_file(".writer.lock", repair.is_some(), repair.is_some())
            .map_err(io)?;
        let has_record = root.exists(&record_name).map_err(io)?;
        let submitted = root.exists(&format!("{id}.submitted.json")).map_err(io)?;
        if !root.exists(&wal_name).map_err(io)? {
            return if has_record || submitted {
                Err(Error::MissingEvidence)
            } else {
                Ok(None)
            };
        }
        let frame = read_exact(root, &wal_name, FRAME_LIMIT + HEADER)?;
        let payload = frame.get(HEADER..).ok_or(Error::Mismatch)?;
        if frame.get(..5) != Some(MAGIC)
            || frame[5..13] != (payload.len() as u64).to_be_bytes()
            || frame[13..21] != 0_u64.to_be_bytes()
            || frame[21..HEADER] != Sha256::digest(payload)[..]
        {
            return Err(Error::Mismatch);
        }
        let bundle = parse_record(payload, FRAME_LIMIT).map_err(|_| Error::Mismatch)?;
        let evidence = &bundle["evidence"];
        let encoded_zip = evidence["payload_base64"].as_str().ok_or(Error::Mismatch)?;
        let zip = STANDARD.decode(encoded_zip).map_err(|_| Error::Mismatch)?;
        let capture_ns = integer(&evidence["ts_receive_ns"])?;
        let captured_at = OnlyTimestamp::from_unix_nanos(capture_ns.into())
            .to_datetime_exact()
            .map_err(|_| Error::Mismatch)?;
        let (start, end, stride) = Scope::parse(scope)?.grid();
        let count = usize::try_from((i128::from(end) - i128::from(start)) / i128::from(stride))
            .map_err(|_| Error::BudgetExceeded)?;
        let record = segment_record(
            scope,
            provenance,
            binding,
            &session,
            &id,
            captured_at,
            count,
            &frame,
        )?;
        let expected_record =
            encode_record(&record, super::MAX_CATALOG_BYTES).map_err(|_| Error::Mismatch)?;
        if bundle["schema_version"] != 2
            || bundle["source_provenance"] != *provenance
            || evidence["raw_sha256"] != archive_sha256
            || capture_ns < end
            || sha256_hex(&zip) != archive_sha256
            || evidence["capture_session_id"] != session
            || evidence["source_id"] != scope["source_id"]
            || evidence["bar_construction"] != scope["bar_construction"]
            || evidence["provider"] != provenance["provider"]
            || evidence["venue"] != provenance["venue"]
            || evidence["market"] != scope["market"]
            || evidence["stream"] != record["stream"]
            || evidence["provenance"] != "REPLAY"
            || evidence["payload_codec"] != provenance["codec"]
            || evidence["provider_schema"] != provenance["provider_schema"]
            || evidence["integration_binding_fingerprint"] != binding
            || evidence["provider_event_id"] != archive_sha256
            || evidence["raw_event_id"]
                != format!(
                    "raw-event:{}",
                    fingerprint(&json!([session, archive_sha256, 0]))?
                )
            || count != array(&bundle["canonical_facts"])?.len()
        {
            return Err(Error::Mismatch);
        }
        if has_record {
            if read_exact(root, &record_name, super::MAX_CATALOG_BYTES)? != expected_record {
                return Err(Error::Mismatch);
            }
        } else {
            // Before the submission witness exists the durable frame and the
            // original started attempt still determine the exact sidecar.
            if submitted || repair.flatten() != Some(captured_at) {
                return Err(Error::MissingEvidence);
            }
            put_exact(root, &record_name, &expected_record)?;
        }
        root.verify_file(".writer.lock", &lock).map_err(io)?;
        if repair.is_some() {
            root.sync_chain().map_err(io)?;
        }
        Ok(Some(Self { record, bundle }))
    }

    pub(super) fn seal(root: &ProtectedDirectory, input: ArchiveInput<'_>) -> Result<Self> {
        let scope = Scope::parse(input.scope)?;
        let (start, end, stride) = scope.grid();
        let count = usize::try_from((i128::from(end) - i128::from(start)) / i128::from(stride))
            .map_err(|_| Error::BudgetExceeded)?;
        if input.bars.len() != count
            || input.fact_ids.len() != count
            || input
                .fact_ids
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != count
            || input.original.is_empty()
            || input.original.len() > FRAME_LIMIT / 2
        {
            return Err(Error::Mismatch);
        }
        let checksum = sha256_hex(input.original);
        let (session, id) =
            segment_ids(input.scope, input.binding, input.acquisition_id, &checksum)?;
        let raw_id = format!(
            "raw-event:{}",
            fingerprint(&json!([&session, &checksum, 0]))?
        );
        let captured_ns = nanos(input.captured_at)?;
        let mut facts = Vec::with_capacity(count);
        for (index, (bar, update)) in (1_i64..).zip(input.bars.iter().zip(input.fact_ids)) {
            let event = nanos(*bar.ts_event())?;
            let init = nanos(*bar.ts_init())?;
            let inst = bar.instrument_id().to_string();
            if !*bar.is_closed()
                || event
                    != start
                        .checked_add(index.checked_mul(stride).ok_or(Error::InvalidRequest)?)
                        .ok_or(Error::InvalidRequest)?
                || captured_ns < event
                || init < event
                || !is_digest(update)
                || bar.ts_event() != bar.bar_end()
                || fingerprint(&bar.bar_type().to_record())? != text(&input.scope["bar_type"])?
                || inst != text(&input.scope["instrument_id"])?
            {
                return Err(Error::Mismatch);
            }
            let payload = json!({"kind":"BAR","value":bar.to_record()});
            let canonical = json!({
                "schema_version":1,"update_id":update,"source_id":input.scope["source_id"],
                "instrument_id":inst,"data_type":"BAR","ts_event":event,"ts_init":init,
                "data_version":input.scope["data_version"],"payload":payload,
            });
            let digest = fingerprint(&canonical)?;
            facts.push(json!({
                "canonical_fact_id":update,"raw_event_id":raw_id,"source_id":input.scope["source_id"],
                "segment_id":id,"capture_session_id":session,"data_kind":"BAR",
                "instrument_id":inst,"canonical_payload_hash":digest,"canonical_payload":canonical,
                "ts_event_ns":event,"ts_receive_ns":captured_ns,"ts_ingest_ns":captured_ns,
                "provenance":"REPLAY","quality_state":"VALID",
                "normalizer_id":input.provenance["normalizer_id"],"normalizer_version":input.provenance["normalizer_version"],
            }));
        }

        let provenance = input.provenance;
        let bundle = json!({
            "schema_version":2,"source_provenance":provenance,"evidence":{
                "raw_event_id":raw_id,"source_id":input.scope["source_id"],"capture_session_id":session,
                "provider":provenance["provider"],"venue":provenance["venue"],"market":input.scope["market"],"stream":provenance["stream"],
                "provider_event_type":provenance["provider_event_type"],"provider_event_id":checksum,
                "provider_sequence":null,"ts_event_ns":null,"ts_receive_ns":captured_ns,
                "provenance":"REPLAY","payload_codec":provenance["codec"],"provider_schema":provenance["provider_schema"],
                "integration_binding_fingerprint":input.binding,"bar_construction":input.scope["bar_construction"],
                "payload_base64":STANDARD.encode(input.original),"raw_sha256":checksum,
            }, "canonical_facts":facts,
        });
        let payload = encode_record(&bundle, FRAME_LIMIT).map_err(|_| Error::BudgetExceeded)?;
        let mut frame = Vec::with_capacity(HEADER + payload.len());
        frame.extend_from_slice(MAGIC);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        frame.extend_from_slice(&0_u64.to_be_bytes());
        frame.extend_from_slice(&Sha256::digest(&payload));
        frame.extend_from_slice(&payload);

        let record = segment_record(
            input.scope,
            input.provenance,
            input.binding,
            &session,
            &id,
            input.captured_at,
            count,
            &frame,
        )?;
        let wal_name = format!("{id}.sealed.wal");
        let record_name = format!("{id}.segment.json");
        let _lock = root.lock_file(".writer.lock", true, true).map_err(io)?;
        put_exact(root, &wal_name, &frame)?;
        put_exact(
            root,
            &record_name,
            &encode_record(&record, super::MAX_CATALOG_BYTES).map_err(|_| Error::Mismatch)?,
        )?;
        let mut file = root.open_file(&wal_name).map_err(io)?;
        let checked = read_bounded(&mut file, FRAME_LIMIT + HEADER).map_err(io)?;
        root.verify_file(&wal_name, &file).map_err(io)?;
        if sha256_hex(&checked) != text(&record["content_hash"])?
            || integer(&record["record_count"])? != 1
            || checked != frame
        {
            return Err(Error::Mismatch);
        }
        let bundle = parse_record(&checked[HEADER..], FRAME_LIMIT).map_err(|_| Error::Mismatch)?;
        Ok(Self { record, bundle })
    }
}

fn segment_record(
    scope: &Value,
    provenance: &Value,
    binding: &str,
    session: &str,
    id: &str,
    captured_at: OnlyUtcDateTime,
    count: usize,
    frame: &[u8],
) -> Result<Value> {
    let stream = text(&provenance["stream"])?;
    let at = captured_at.to_string();
    let additions = json!({
        "segment_id":id, "capture_session_id":session, "stream":stream, "provider":provenance["provider"],
        "venue":provenance["venue"], "capture_mode":"REPLAY", "provider_schema":provenance["provider_schema"],
        "codec":provenance["codec"], "schema_version":1, "record_count":1, "raw_count":1, "canonical_count":count,
        "content_hash":sha256_hex(frame), "created_at":at, "sealed_at":at,
        "integration_binding_fingerprint":binding,
    });
    let mut record = scope.clone();
    record
        .as_object_mut()
        .ok_or(Error::InvalidRequest)?
        .extend(additions.as_object().ok_or(Error::InvalidRequest)?.clone());
    normalize_utc(&mut record["created_at"])?;
    normalize_utc(&mut record["sealed_at"])?;
    Ok(record)
}

fn segment_ids(
    scope: &Value,
    binding: &str,
    acquisition: &str,
    digest: &str,
) -> Result<(String, String)> {
    if !is_digest(digest) || !is_digest(binding) {
        return Err(Error::InvalidRequest);
    }
    let session = fingerprint(&json!([
        "ONLYALPHA_FROZEN_INPUT_CAPTURE_V1",
        acquisition,
        digest,
    ]))?;
    let id = fingerprint(&json!([
        "ONLYALPHA_FROZEN_INPUT_SEGMENT_V1",
        session,
        scope,
        binding,
    ]))?;
    Ok((session, id))
}

fn read_exact(root: &ProtectedDirectory, name: &str, limit: usize) -> Result<Vec<u8>> {
    let mut original = root.open_file(name).map_err(io)?;
    let bytes = read_bounded(&mut original, limit).map_err(io)?;
    root.verify_file(name, &original).map_err(io)?;
    Ok(bytes)
}

fn put_exact(root: &ProtectedDirectory, name: &str, bytes: &[u8]) -> Result<()> {
    if !root.exists(name).map_err(io)? {
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
        let staging = format!(".stage-{}", sha256_hex(&nonce));
        let mut file = root.write_new(&staging).map_err(io)?;
        file.write_all(bytes).map_err(|_| Error::Unavailable)?;
        file.sync_all().map_err(|_| Error::Unavailable)?;
        root.verify_file(&staging, &file).map_err(io)?;
        if root.publish(&staging, name).map_err(io)? == Publish::AlreadyExists {
            return Err(Error::Mismatch);
        }
    }
    let mut original = root.open_file(name).map_err(io)?;
    if read_bounded(&mut original, bytes.len()).map_err(io)? != bytes {
        return Err(Error::Mismatch);
    }
    root.verify_file(name, &original).map_err(io)?;
    root.sync_chain().map_err(io)
}

pub(super) fn nanos(at: OnlyUtcDateTime) -> Result<i64> {
    i64::try_from(at.timestamp().total_nanoseconds()).map_err(|_| Error::InvalidRequest)
}

fn io(_: ProtectedFileError) -> Error {
    Error::Unavailable
}
