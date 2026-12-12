//! Projection and independent readback of the rows specified by the sealed WAL.

use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar};
use onlyalpha_json::{Value, json};

use super::{
    MAX_PHYSICAL_BYTES, SourceProofError as Error, array, fingerprint, fingerprint_with_limit,
    integer,
    publication::{PublicationError, physical_proof},
    text,
    wal::{SealedArchive, nanos},
};
use crate::storage::{ClickHouseConnection, ClickHouseSettings, expected_partition};

pub(super) struct VerifiedMarketSegment {
    record: Value,
    proof: Value,
    events: Vec<(i64, String, String)>,
}

impl VerifiedMarketSegment {
    pub(super) fn record(&self) -> &Value {
        &self.record
    }

    pub(super) fn proof(&self) -> &Value {
        &self.proof
    }

    pub(super) fn events(&self) -> &[(i64, String, String)] {
        &self.events
    }
}

pub(super) async fn publish(
    settings: &ClickHouseSettings,
    wal: &SealedArchive,
    authorize_submission: impl FnOnce() -> Result<bool, Error>,
) -> Result<VerifiedMarketSegment, PublicationError> {
    let projection = WalProjection::from_wal(wal)?;
    let connection = ClickHouseConnection::verified(settings)
        .await
        .map_err(|_| Error::Unavailable)?;
    connection
        .publish_market_segment(
            text(&wal.record()["segment_id"])?,
            std::slice::from_ref(&projection.raw),
            &projection.bars,
            &projection.partitions,
            MAX_PHYSICAL_BYTES,
            authorize_submission,
        )
        .await?;
    Ok(VerifiedMarketSegment {
        record: wal.record().clone(),
        proof: projection.proof,
        events: projection.events,
    })
}

struct WalProjection {
    raw: Value,
    bars: Vec<Value>,
    events: Vec<(i64, String, String)>,
    partitions: [super::PhysicalPartition; 4],
    proof: Value,
}

pub(super) fn verify_wal_proof(
    wal: &SealedArchive,
    seal: &super::VerifiedDatasetSource,
) -> Result<(), PublicationError> {
    let projection = WalProjection::from_wal(wal)?;
    let proofs = super::array(&seal.evidence()["physical_proofs"])?;
    if proofs.len() != 1 || proofs[0] != projection.proof {
        return Err(Error::Mismatch.into());
    }
    Ok(())
}

impl WalProjection {
    fn from_wal(wal: &SealedArchive) -> Result<Self, PublicationError> {
        let record = wal.record();
        let evidence = &wal.bundle()["evidence"];
        let facts = array(&wal.bundle()["canonical_facts"])?;
        let mut raw = json!({
            "segment_id": record["segment_id"],
            "segment_content_hash": record["content_hash"],
            "raw_payload_base64": evidence["payload_base64"],
            "record_ordinal": 0,
            "ts_ingest_ns": evidence["ts_receive_ns"],
        });
        for key in [
            "raw_event_id",
            "source_id",
            "provider",
            "venue",
            "market",
            "stream",
            "capture_session_id",
            "provider_event_type",
            "provider_event_id",
            "provider_sequence",
            "ts_event_ns",
            "ts_receive_ns",
            "payload_codec",
            "provider_schema",
            "provenance",
            "raw_sha256",
            "integration_binding_fingerprint",
        ] {
            raw[key] = evidence[key].clone();
        }
        raw["record_hash"] = fingerprint_with_limit(&raw, MAX_PHYSICAL_BYTES)?.into();

        let mut bars = Vec::with_capacity(facts.len());
        let mut events = Vec::with_capacity(facts.len());
        for fact in facts {
            let canonical = &fact["canonical_payload"];
            let payload = &canonical["payload"]["value"];
            let bar = OnlyBar::from_record(payload).map_err(|_| Error::Mismatch)?;
            if fact["raw_event_id"] != evidence["raw_event_id"]
                || fact["canonical_payload_hash"] != fingerprint(canonical)?
                || fact["data_kind"] != "BAR"
                || fact["ts_event_ns"] != nanos(*bar.bar_end())?
            {
                return Err(Error::Mismatch.into());
            }
            let mut row = json!({
                "segment_content_hash": record["content_hash"],
                "canonical_payload_json": canonical_text(canonical)?,
                "bar_type_json": canonical_text(&payload["bar_type"])?,
                "bar_start_ns": nanos(*bar.bar_start())?,
                "bar_end_ns": nanos(*bar.bar_end())?,
                "price_precision": payload["open"]["precision"],
                "quantity_precision": payload["volume"]["precision"],
                "trade_count": payload["trade_count"],
            });
            for key in ["open", "high", "low", "close", "volume", "quote_volume"] {
                row[key] = payload[key]["value"].clone();
            }
            for key in [
                "canonical_fact_id",
                "source_id",
                "instrument_id",
                "segment_id",
                "capture_session_id",
                "raw_event_id",
                "ts_event_ns",
                "ts_receive_ns",
                "ts_ingest_ns",
                "provenance",
                "quality_state",
                "canonical_payload_hash",
                "normalizer_id",
                "normalizer_version",
            ] {
                row[key] = fact[key].clone();
            }
            row["record_hash"] = fingerprint(&row)?.into();
            events.push((
                integer(&row["ts_event_ns"])?,
                text(&row["normalizer_id"])?.to_owned(),
                text(&row["normalizer_version"])?.to_owned(),
            ));
            bars.push(row);
        }
        let partitions = [
            expected_partition("market_bar", &bars)?,
            expected_partition("market_raw_event", std::slice::from_ref(&raw))?,
            expected_partition("market_reference_price", &[])?,
            expected_partition("market_trade", &[])?,
        ];
        let proof = physical_proof(record, &partitions)?;
        Ok(Self {
            raw,
            bars,
            events,
            partitions,
            proof,
        })
    }
}

fn canonical_text(value: &Value) -> Result<String, Error> {
    let bytes = onlyalpha_json::encode_record(value, super::MAX_CATALOG_BYTES)
        .map_err(|_| Error::Mismatch)?;
    String::from_utf8(bytes).map_err(|_| Error::Mismatch)
}
