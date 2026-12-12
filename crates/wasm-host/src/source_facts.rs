//! Validation of the typed market facts crossing the Source component boundary.
use super::{Bar, Error, Fact, Result, SourceCutRow, UsdmSourceInput, source_failure, wit};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyAdjustmentType, OnlyPriceType},
    market::{
        OnlyBar, OnlyBarAlignment, OnlyBarFormation, OnlyBarFormationKind, OnlyBarInput,
        OnlyBarSemantic, OnlyBarSemanticInput, OnlyBarType, OnlyBarTypeInput,
        OnlyCalendarPeriodBarFormation, OnlyCalendarPeriodBarFormationInput,
        OnlyCalendarPeriodUnit, OnlyFundingRateFact, OnlyFundingRateFactInput,
        OnlyReferencePriceFact, OnlyReferencePriceFactInput,
    },
    market_source::OnlyMarketSourceCut,
    numeric::OnlyDecimal,
    time::{OnlyTimestamp, OnlyUtcDateTime},
    trading::OnlyReferencePriceKind,
    value::{OnlyCurrency, OnlyMoney, OnlyPrice, OnlyQuantity},
};
use onlyalpha_json::{JsonLimits, Value, json};
use std::str::FromStr;

#[cfg(test)]
#[path = "tests/source_fact_tests.rs"]
mod tests;

fn invalid() -> Error {
    source_failure("WASM_SOURCE_FACT_RELATION")
}

fn parse<T: FromStr>(value: &str) -> Result<T> {
    value.parse().map_err(|_| invalid())
}

fn adjustment(kind: wit::Adjustment) -> OnlyAdjustmentType {
    match kind {
        wit::Adjustment::Raw => OnlyAdjustmentType::Raw,
        wit::Adjustment::Forward => OnlyAdjustmentType::Forward,
        wit::Adjustment::Backward => OnlyAdjustmentType::Backward,
    }
}

fn price(value: &wit::Amount) -> Result<OnlyPrice> {
    OnlyPrice::new(parse(&value.0)?, value.1).map_err(|_| invalid())
}

fn quantity(value: &wit::Amount) -> Result<OnlyQuantity> {
    OnlyQuantity::new(parse(&value.0)?, value.1).map_err(|_| invalid())
}

fn money(value: &wit::Money) -> Result<OnlyMoney> {
    let currency = &value.currency;
    let currency = OnlyCurrency::new(&currency.code, currency.precision, parse(&currency.kind)?)
        .map_err(|_| invalid())?;
    OnlyMoney::new(parse(&value.value)?, currency).map_err(|_| invalid())
}

pub(super) fn validate_bar(bar: &Bar) -> Result<()> {
    domain_bar(bar).map(|_| ())
}

pub(super) fn domain_bar(bar: &Bar) -> Result<OnlyBar> {
    let formation = match &bar.semantic.formation {
        wit::Formation::Minutes(minutes) => {
            OnlyBarSemantic::fixed_duration((*minutes).into(), None)
                .map_err(|_| invalid())?
                .formation()
                .clone()
        }
        wit::Formation::Day(day) if !day.trim().is_empty() => OnlyBarFormation::CalendarPeriod(
            OnlyCalendarPeriodBarFormation::new(OnlyCalendarPeriodBarFormationInput {
                unit: OnlyCalendarPeriodUnit::Day,
                count: 1.into(),
                alignment: OnlyBarAlignment::SessionStart,
                kind: OnlyBarFormationKind::CalendarPeriod,
            })
            .map_err(|_| invalid())?,
        ),
        _ => return Err(invalid()),
    };
    let semantic = OnlyBarSemantic::new(OnlyBarSemanticInput {
        formation,
        price_type: match bar.semantic.price {
            wit::PriceKind::Trade => OnlyPriceType::Last,
            wit::PriceKind::Mark => OnlyPriceType::Mark,
            _ => return Err(invalid()),
        },
        adjustment_policy: adjustment(bar.semantic.adjustment),
    })
    .map_err(|_| invalid())?;
    let bar_type = OnlyBarType::new(OnlyBarTypeInput {
        instrument_id: parse(&bar.instrument)?,
        semantic,
    })
    .map_err(|_| invalid())?;
    OnlyBar::new(OnlyBarInput {
        bar_type,
        open: price(&bar.open)?,
        high: price(&bar.high)?,
        low: price(&bar.low)?,
        close: price(&bar.close)?,
        volume: quantity(&bar.volume)?,
        quote_volume: bar.quote_volume.as_ref().map(quantity).transpose()?,
        turnover: bar.turnover.as_ref().map(money).transpose()?,
        trade_count: bar.trade_count.as_deref().map(parse).transpose()?,
        open_interest: bar.open_interest.as_ref().map(quantity).transpose()?,
        bar_start: parse(&bar.start)?,
        bar_end: parse(&bar.end)?,
        ts_event: parse(&bar.event_at)?,
        ts_init: parse(&bar.initialized_at)?,
        is_closed: bar.closed,
        revision: parse(&bar.revision)?,
        adjustment_type: adjustment(bar.adjustment),
        trading_day: parse(&bar.day)?,
        session_type: parse(&bar.session_kind)?,
    })
    .map_err(|_| invalid())
}

const FUNDING_SOURCE: &[u8] = b"onlyalpha.binance.funding-source.v2\0";
const FUNDING_FACT: &[u8] = b"onlyalpha.binance.funding-fact.v2\0";

fn digest(domain: &[u8], bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::new()
        .chain_update(domain)
        .chain_update(bytes)
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

struct UsdmRow<'a> {
    input: &'a UsdmSourceInput,
    event: OnlyUtcDateTime,
    received: OnlyUtcDateTime,
    record_hash: Option<String>,
}

impl UsdmRow<'_> {
    fn check_lineage(&self, lineage: &wit::FactLineage, family: &str, kind: &str) -> Result<()> {
        let timestamp = self.event.to_string();
        let time = timestamp.strip_suffix('Z').ok_or_else(invalid)?;
        let time = match time.split_once('.') {
            Some((base, fraction)) => format!("{base}.{fraction:0<6}+00:00"),
            None => format!("{time}+00:00"),
        };
        let input = self.input;
        let identity = format!(
            "{family}\x1f{}\x1f{kind}\x1f{time}\x1f{}\x1f{}",
            input.instrument, input.source_sequence, input.data_version
        );
        let prefix = if self.record_hash.is_some() {
            FUNDING_FACT
        } else {
            b""
        };
        let expected = format!(
            "BINANCE-USDM-{family}-{}",
            digest(prefix, identity.as_bytes())
        );
        let evidence = self
            .record_hash
            .as_ref()
            .map(|hash| format!("BINANCE-USDM-FUNDING-{hash}"));
        let revision = if family == "FUNDING_MARK" { "1" } else { "0" };
        if lineage.fact_id != expected
            || lineage.source != "BINANCE_USDM"
            || lineage.source_sequence != input.source_sequence.to_string()
            || lineage.data_version != input.data_version
            || lineage.revision != revision
            || lineage.source_sha256 != self.record_hash
            || lineage.evidence_id != evidence
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn price_record(
        &self,
        fact: &wit::ReferencePrice,
        field: &Value,
        kind: wit::PriceKind,
    ) -> Result<Value> {
        let value = wire_decimal(field)?;
        let precision = u8::try_from(value.fractional_precision()).map_err(|_| invalid())?;
        let (domain_kind, name) = match kind {
            wit::PriceKind::Mark => (OnlyReferencePriceKind::Mark, "MARK"),
            wit::PriceKind::Index => (OnlyReferencePriceKind::Index, "INDEX"),
            _ => return Err(invalid()),
        };
        let family = if self.record_hash.is_some() {
            "FUNDING_MARK"
        } else {
            "REFERENCE_PRICE"
        };
        let lineage = &fact.lineage;
        self.check_lineage(lineage, family, name)?;
        if fact.kind != kind
            || fact.instrument != self.input.instrument
            || fact.event_at != self.event.to_string()
            || fact.initialized_at != self.received.to_string()
            || fact.value != (value.to_string(), precision)
        {
            return Err(invalid());
        }
        Ok(OnlyReferencePriceFact::new(OnlyReferencePriceFactInput {
            fact_id: lineage.fact_id.clone(),
            instrument_id: parse(&fact.instrument)?,
            kind: domain_kind,
            value: price(&fact.value)?,
            ts_event: self.event,
            ts_init: self.received,
            source: lineage.source.clone(),
            source_sequence: self.input.source_sequence.into(),
            data_version: lineage.data_version.clone(),
            revision: parse(&lineage.revision)?,
            provider_evidence_id: lineage.evidence_id.clone(),
            source_record_hash: lineage.source_sha256.clone(),
        })
        .map_err(|_| invalid())?
        .to_record())
    }

    fn funding_record(&self, fact: &wit::FundingRate, field: &Value) -> Result<Value> {
        let rate = wire_decimal(field)?;
        let lineage = &fact.lineage;
        self.check_lineage(lineage, "FUNDING_RATE", "FUNDING")?;
        if fact.instrument != self.input.instrument
            || fact.funding_time != self.event.to_string()
            || fact.initialized_at != self.received.to_string()
            || fact.rate != rate.to_string()
        {
            return Err(invalid());
        }
        Ok(OnlyFundingRateFact::new(OnlyFundingRateFactInput {
            fact_id: lineage.fact_id.clone(),
            instrument_id: parse(&fact.instrument)?,
            rate,
            funding_time: self.event,
            ts_init: self.received,
            source: lineage.source.clone(),
            source_sequence: self.input.source_sequence.into(),
            data_version: lineage.data_version.clone(),
            revision: 0.into(),
            provider_evidence_id: lineage.evidence_id.clone(),
            source_record_hash: lineage.source_sha256.clone(),
        })
        .map_err(|_| invalid())?
        .to_record())
    }
}

pub(super) fn wire_decimal(field: &Value) -> Result<OnlyDecimal> {
    wire_decimal_text(field.as_str().ok_or_else(invalid)?)
}

const WIRE_DECIMAL_LIMIT: usize = 128;

pub(super) const SPOT_FACT_SOURCE: &str = "BINANCE_SPOT";

pub(super) fn valid_spot_instrument(asset: &wit::Instrument) -> bool {
    asset.id.strip_suffix(".BINANCE") == Some(asset.raw_symbol.as_str())
        && valid_binance_symbol(&asset.raw_symbol)
        && asset.asset_class == "CRYPTOCURRENCY"
        && asset.instrument_type == "CRYPTO_SPOT"
        && asset.market_type == "CASH"
}

pub(super) fn supports_spot_facts(config: &wit::BinanceSpotConfig, stream_only: bool) -> bool {
    match (
        config.environment.as_str(),
        config.endpoint_profile.as_str(),
    ) {
        ("GLOBAL", "STANDARD" | "GCP" | "API1" | "API2" | "API3" | "API4") => true,
        ("GLOBAL", "PUBLIC_MARKET_DATA")
        | ("US", "DEFAULT")
        | ("SPOT_TESTNET", "DEFAULT" | "GCP") => stream_only,
        _ => false,
    }
}

pub(super) fn valid_binance_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol.len() <= 64
        && symbol
            .chars()
            .all(|c| c.is_alphanumeric() && !c.is_lowercase())
}

pub(super) fn wire_decimal_text(wire: &str) -> Result<OnlyDecimal> {
    if wire.is_empty()
        || wire.len() > WIRE_DECIMAL_LIMIT
        || !wire
            .bytes()
            .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b))
    {
        return Err(invalid());
    }
    let (mantissa, exponent) = match wire.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, parse::<i64>(exponent)?),
        None => (wire, 0),
    };
    let places = mantissa
        .split_once('.')
        .map_or(0, |(_, digits)| digits.len() as i64);
    if places
        .checked_sub(exponent)
        .is_none_or(|scale| scale.unsigned_abs() > WIRE_DECIMAL_LIMIT as u64)
    {
        return Err(invalid());
    }
    parse(wire)
}

pub(super) fn canonical_spot_decimal(raw: &str, precision: u8) -> Result<OnlyDecimal> {
    let value = wire_decimal_text(raw)?;
    if value.is_zero() && value.is_negative() {
        return parse("-0");
    }
    // Wire limits bound both the coefficient length and the exponent expansion.
    let plain = value
        .to_bounded_plain_string((2 * WIRE_DECIMAL_LIMIT) as u64, i64::from(precision))
        .ok_or_else(invalid)?;
    parse(&plain)
}

pub(super) fn verify_usdm_row(
    input: &UsdmSourceInput,
    row: &SourceCutRow,
    source: &str,
    response_bytes: usize,
) -> Result<()> {
    let symbol = input
        .instrument
        .strip_suffix("-PERP.BINANCE")
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    if source != "BINANCE_USDM"
        || input.source_sequence < 0
        || input.data_version.trim().is_empty()
        || row.raw != input.raw
        || row.raw_sha256 != input.raw_sha256
        || crate::sha256_hex(&row.raw) != row.raw_sha256
    {
        return Err(invalid());
    }
    let raw_text = std::str::from_utf8(&row.raw).map_err(|_| invalid())?;
    let limit = row.raw.len();
    let limits = JsonLimits {
        max_input_bytes: limit,
        max_output_bytes: response_bytes,
        max_depth: 64,
        max_nodes: limit,
        max_object_members: limit,
        max_errors: 1,
        max_number_bytes: limit,
        max_abs_exponent: Some(4096),
    };
    let raw = onlyalpha_json::parse_value(&row.raw, &limits).map_err(|_| invalid())?;
    if !raw.is_object()
        || raw
            .get("symbol")
            .is_some_and(|v| v.as_str() != Some(symbol))
        || raw.get("s").is_some_and(|v| v.as_str() != Some(symbol))
    {
        return Err(invalid());
    }
    let funding = input.kind == wit::UsdmSourceKind::FundingPair;
    let event_ms = raw[if funding { "fundingTime" } else { "T" }]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or_else(invalid)?;
    let record_hash = if funding {
        if raw
            .get("rateType")
            .is_some_and(|v| !matches!(v.as_str(), Some("Regular" | "REGULAR" | "FUNDING_RATE")))
        {
            return Err(invalid());
        }
        Some(digest(
            FUNDING_SOURCE,
            &onlyalpha_json::encode(&raw, &limits).map_err(|_| invalid())?,
        ))
    } else {
        None
    };
    let context = UsdmRow {
        input,
        event: OnlyTimestamp::from_unix_millis(event_ms.into())
            .to_datetime_exact()
            .map_err(|_| invalid())?,
        received: super::instant(&input.received_at)?,
        record_hash,
    };
    let records = match (input.kind, row.facts.as_slice()) {
        (wit::UsdmSourceKind::Mark, [Fact::ReferencePrice(mark)]) => {
            vec![context.price_record(mark, &raw["p"], wit::PriceKind::Mark)?]
        }
        (wit::UsdmSourceKind::Index, [Fact::ReferencePrice(index)]) => {
            vec![context.price_record(index, &raw["i"], wit::PriceKind::Index)?]
        }
        (wit::UsdmSourceKind::FundingPair, [Fact::ReferencePrice(mark), Fact::Funding(rate)]) => {
            vec![
                context.price_record(mark, &raw["markPrice"], wit::PriceKind::Mark)?,
                context.funding_record(rate, &raw["fundingRate"])?,
            ]
        }
        _ => return Err(invalid()),
    };
    let cut = json!([{"raw":raw_text, "raw_sha256":row.raw_sha256,"facts":records}]);
    let bytes = onlyalpha_json::compact_bytes(&cut);
    OnlyMarketSourceCut::read(&bytes, &crate::sha256_hex(&bytes))
        .map(|_| ())
        .map_err(|_| invalid())
}
