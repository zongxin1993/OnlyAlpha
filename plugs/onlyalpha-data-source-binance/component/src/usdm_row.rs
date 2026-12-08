use super::*;
use onlyalpha_data_source_binance::{reference_capture::read_json, usdm_facts as native};
use onlyalpha_domain::{
    market::{OnlyFundingRateFact, OnlyReferencePriceFact},
    trading::OnlyReferencePriceKind,
};
pub(super) fn normalize(i: UsdmSourceInput) -> Result<SourceCutRow> {
    let symbol = i
        .instrument
        .strip_suffix("-PERP.BINANCE")
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    if original_sha256(&i.raw) != i.raw_sha256 {
        return Err(invalid());
    }
    let raw = read_json(&i.raw).map_err(|_| invalid())?;
    if !raw.is_object()
        || ["s", "symbol"]
            .iter()
            .any(|key| raw.get(key).is_some_and(|v| v.as_str() != Some(symbol)))
    {
        return Err(invalid());
    }
    let instrument = i.instrument.parse().map_err(|_| invalid())?;
    let c = native::Context {
        instrument_id: &instrument,
        data_version: &i.data_version,
        source_sequence: i.source_sequence,
        received_at: i.received_at.parse().map_err(|_| invalid())?,
    };
    let facts = match i.kind {
        UsdmSourceKind::Mark | UsdmSourceKind::Index => {
            let kind = if matches!(i.kind, UsdmSourceKind::Mark) {
                OnlyReferencePriceKind::Mark
            } else {
                OnlyReferencePriceKind::Index
            };
            vec![price(
                &native::reference_price(&raw, kind, &c).map_err(|_| invalid())?,
            )]
        }
        UsdmSourceKind::FundingPair => {
            let (mark, rate) = native::funding_boundary(&raw, &c).map_err(|_| invalid())?;
            vec![price(&mark), funding(&rate)]
        }
    };
    Ok(SourceCutRow {
        raw: i.raw,
        raw_sha256: i.raw_sha256,
        facts,
    })
}
macro_rules! lineage {
    ($f:expr) => {
        FactLineage {
            fact_id: $f.fact_id().clone(),
            source: $f.source().clone(),
            source_sequence: $f.source_sequence().to_string(),
            data_version: $f.data_version().clone(),
            revision: $f.revision().to_string(),
            evidence_id: $f.provider_evidence_id().clone(),
            source_sha256: $f.source_record_hash().clone(),
        }
    };
}
pub(super) fn price(f: &OnlyReferencePriceFact) -> Fact {
    Fact::ReferencePrice(ReferencePrice {
        instrument: f.instrument_id().to_string(),
        kind: if *f.kind() == OnlyReferencePriceKind::Mark {
            PriceKind::Mark
        } else {
            PriceKind::Index
        },
        value: (f.value().value().to_string(), f.value().precision()),
        event_at: f.ts_event().to_string(),
        initialized_at: f.ts_init().to_string(),
        lineage: lineage!(f),
    })
}
fn funding(f: &OnlyFundingRateFact) -> Fact {
    Fact::Funding(FundingRate {
        instrument: f.instrument_id().to_string(),
        funding_time: f.funding_time().to_string(),
        initialized_at: f.ts_init().to_string(),
        rate: f.rate().to_string(),
        lineage: lineage!(f),
    })
}
