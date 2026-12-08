//! Frozen USD-M history selectors, raw pages and independently verified facts.
use super::{
    Configuration, Error, Fact, OperationRequest, Result, SourceInstallation, SourceObservation,
    SourceRaw, bar, market_facts, source_failure, wit,
};
use crate::io::{Method, Response, TransportRequest};
use onlyalpha_domain::{
    market::{OnlyReferencePriceFact, OnlyReferencePriceFactInput},
    time::{OnlyTimestamp, OnlyUtcDateTime},
    trading::OnlyReferencePriceKind,
    value::OnlyPrice,
};
use onlyalpha_json::{JsonError, Value};
use serde_json::value::RawValue;

const MINUTE: i64 = 60_000;
const MAX_PAGES_BYTES: usize = 8 * 1024 * 1024;
const BAD_SHAPE: &str = "BINANCE_PUBLIC_RESPONSE_SHAPE_INVALID";
const BAD_RANGE: &str = "BINANCE_KLINE_RANGE_INVALID";
const REFERENCE_ID_DOMAIN: &[u8] = b"onlyalpha.binance.usdm-reference-history-fact.v1\0";

struct Page {
    bytes: usize,
    next_ms: Option<i64>,
    facts: Vec<Fact>,
}

fn invalid_request() -> Error {
    source_failure("WASM_SOURCE_USDM_REQUEST")
}
fn invalid_page() -> Error {
    source_failure("WASM_SOURCE_FACT_RELATION")
}

pub(super) fn rest_authority(base: &str) -> Result<http::uri::Authority> {
    let uri: http::Uri = base.parse().map_err(|_| invalid_request())?;
    let authority = uri.authority().ok_or_else(invalid_request)?;
    if uri.scheme_str() != Some("https")
        || uri.path() != "/"
        || authority.host().is_empty()
        || authority.as_str().contains(['@', '%'])
        || uri.query().is_some()
        || base.contains('#')
        || (authority.as_str() != authority.host()
            && !authority.port().is_some_and(|port| {
                port.as_u16() > 0 && port.as_str().bytes().all(|byte| byte.is_ascii_digit())
            }))
    {
        return Err(invalid_request());
    }
    // Every native history endpoint is an absolute path. URL resolution keeps the origin
    // from the configured base and replaces its path with the requested endpoint.
    Ok(authority.clone())
}

pub(super) struct UsdmHistory {
    request: wit::UsdmHistoryRequest,
    authority: http::uri::Authority,
    path: &'static str,
    symbol_field: &'static str,
    limit: usize,
    next_ms: Option<i64>,
    bytes: usize,
}

impl UsdmHistory {
    pub(super) fn open(
        input: &OperationRequest,
        installation: &SourceInstallation,
    ) -> Result<Option<Self>> {
        let OperationRequest::UsdmHistory(input) = input else {
            return Ok(None);
        };
        let Configuration::Usdm(config) = &installation.configuration else {
            return Err(invalid_request());
        };
        let funding = input.kind == wit::UsdmHistoryKind::Funding;
        let instrument = &input.instrument;
        let symbol = &instrument.raw_symbol;
        if installation.profile.identity.source_id != "BINANCE_USDM"
            || input.data_version.trim().is_empty()
            || !super::market_facts::valid_binance_symbol(symbol)
            || instrument.id.strip_suffix("-PERP.BINANCE") != Some(symbol.as_str())
            || instrument.asset_class != "CRYPTOCURRENCY"
            || instrument.market_type != "DERIVATIVE"
            || instrument.instrument_type != "CRYPTO_PERPETUAL"
            || input.start_ms < 0
            || input.end_ms <= input.start_ms
            || (!funding && (input.start_ms % MINUTE != 0 || input.end_ms % MINUTE != 0))
            || !(1..=1500).contains(&config.rest_page_size)
        {
            return Err(invalid_request());
        }
        let authority = rest_authority(&config.rest_base_url)?;
        let (path, symbol_field) = match input.kind {
            wit::UsdmHistoryKind::Contract => ("/fapi/v1/klines", "symbol"),
            wit::UsdmHistoryKind::Mark => ("/fapi/v1/markPriceKlines", "symbol"),
            wit::UsdmHistoryKind::Index => ("/fapi/v1/indexPriceKlines", "pair"),
            wit::UsdmHistoryKind::Funding => ("/fapi/v1/fundingRate", "symbol"),
        };
        Ok(Some(Self {
            request: input.clone(),
            authority,
            path,
            symbol_field,
            limit: usize::from(config.rest_page_size.min(if funding { 1000 } else { 1500 })),
            next_ms: Some(input.start_ms),
            bytes: 0,
        }))
    }

    pub(super) fn verify_request(&self, effect: &TransportRequest) -> Result<()> {
        let TransportRequest::Http(req) = effect else {
            return Err(invalid_request());
        };
        let start = self.next_ms.ok_or_else(invalid_request)?;
        let funding = self.request.kind == wit::UsdmHistoryKind::Funding;
        let route = req.route();
        let matches = |name: &str, value: &str| {
            req.parameters()
                .iter()
                .any(|(key, v)| key == name && v == value)
        };
        if req.method() != Method::Get
            || !req.body().is_empty()
            || route.path != self.path
            || !route.host.eq_ignore_ascii_case(self.authority.host())
            || route.port != self.authority.port_u16().unwrap_or(443)
            || route.credential.is_some()
            || req.parameters().len() != if funding { 4 } else { 5 }
            || !matches(self.symbol_field, &self.request.instrument.raw_symbol)
            || !matches("startTime", &start.to_string())
            || !matches("endTime", &(self.page_end(start) - 1).to_string())
            || !matches("limit", &self.limit.to_string())
            || (!funding && !matches("interval", "1m"))
        {
            return Err(invalid_request());
        }
        Ok(())
    }

    fn reference_kind(&self) -> Option<(&'static str, wit::PriceKind, OnlyReferencePriceKind)> {
        match self.request.kind {
            wit::UsdmHistoryKind::Mark => {
                Some(("MARK", wit::PriceKind::Mark, OnlyReferencePriceKind::Mark))
            }
            wit::UsdmHistoryKind::Index => Some((
                "INDEX",
                wit::PriceKind::Index,
                OnlyReferencePriceKind::Index,
            )),
            _ => None,
        }
    }

    fn page_end(&self, start: i64) -> i64 {
        let end = self.request.end_ms;
        if self.reference_kind().is_some() {
            start + (end - start).min(self.limit as i64 * MINUTE)
        } else {
            end
        }
    }

    pub(super) fn verify_page(&mut self, observation: &SourceObservation) -> Result<Option<Error>> {
        self.verify_request(&observation.request)?;
        let SourceRaw::Http(response) = &observation.raw else {
            return Err(invalid_page());
        };
        let claim = &observation.value;
        if claim.stream_id != "rest"
            || claim.event_type != self.path
            || claim.event_ns.is_some()
            || claim.provider_event_id.is_some()
            || claim.provider_sequence.is_some()
        {
            return Err(invalid_page());
        }
        if response.status != 200 {
            // Preserve an error response as raw evidence. It cannot certify a page or advance the cursor.
            return Ok(None);
        }
        match self.decode_page(response) {
            Ok(page) if page.facts == claim.facts => {
                self.bytes = page.bytes;
                self.next_ms = page.next_ms;
                Ok(None)
            }
            Err(code) if claim.facts.is_empty() => Ok(Some(source_failure(code))),
            _ => Err(invalid_page()),
        }
    }

    fn decode_page(&self, response: &Response) -> std::result::Result<Page, &'static str> {
        let size = self
            .bytes
            .checked_add(response.bytes.len())
            .filter(|total| *total <= MAX_PAGES_BYTES)
            .ok_or("BINANCE_PUBLIC_RESPONSE_TOO_LARGE")?;
        let raw = bar::decode(&response.bytes).map_err(|err| match err {
            JsonError::ResourceLimit | JsonError::Unavailable => {
                "BINANCE_PUBLIC_RESPONSE_TOO_LARGE"
            }
            _ => "BINANCE_PUBLIC_RESPONSE_NOT_JSON",
        })?;
        let rows = raw
            .as_array()
            .filter(|rows| rows.len() <= self.limit)
            .ok_or(BAD_SHAPE)?;
        let instrument = &self.request.instrument;
        let start = self.next_ms.ok_or(BAD_RANGE)?;
        if let Some(kind) = self.reference_kind() {
            return self.decode_reference_page(response, rows, kind, start, size);
        }
        let mut previous = None;
        let mut cursor = start;
        let mut facts = Vec::new();
        for row in rows {
            let (time, stride) = if self.request.kind == wit::UsdmHistoryKind::Funding {
                if row["symbol"].as_str() != Some(instrument.raw_symbol.as_str()) {
                    return Err(BAD_SHAPE);
                }
                (row["fundingTime"].as_i64().ok_or(BAD_SHAPE)?, 1)
            } else {
                let columns = row.as_array().filter(|c| c.len() >= 11).ok_or(BAD_SHAPE)?;
                let time = columns[0].as_i64().ok_or(BAD_SHAPE)?;
                if time % MINUTE != 0
                    || time
                        .checked_add(MINUTE - 1)
                        .is_none_or(|close| columns[6].as_i64() != Some(close))
                {
                    return Err(BAD_RANGE);
                }
                (time, MINUTE)
            };
            if time < start || time >= self.request.end_ms {
                return Err(BAD_RANGE);
            }
            if previous.is_some_and(|prev| time <= prev) {
                return Err("BINANCE_KLINE_PAGE_ORDER_INVALID");
            }
            previous = Some(time);
            cursor = time.checked_add(stride).ok_or(BAD_RANGE)?;
            if self.request.kind == wit::UsdmHistoryKind::Contract {
                let expected = bar::kline(
                    row,
                    &instrument.id,
                    1,
                    instrument.price_precision,
                    instrument.quantity_precision,
                    true,
                )
                .ok_or(BAD_SHAPE)?;
                if i128::from(cursor) * 1_000_000 <= i128::from(response.received_at_ns) {
                    facts.push(Fact::Bar(expected));
                }
            }
        }
        Ok(Page {
            bytes: size,
            next_ms: (rows.len() == self.limit && cursor < self.request.end_ms).then_some(cursor),
            facts,
        })
    }

    fn decode_reference_page(
        &self,
        response: &Response,
        rows: &[Value],
        kind: (&str, wit::PriceKind, OnlyReferencePriceKind),
        start: i64,
        bytes: usize,
    ) -> std::result::Result<Page, &'static str> {
        if rows.is_empty() {
            return Err(BAD_RANGE);
        }
        // The strict page decoder above checks JSON limits and duplicate object keys.
        // Borrow the same rows again so the evidence hashes the unmodified JSON fragments.
        let raw_rows: Vec<&RawValue> =
            serde_json::from_slice(&response.bytes).map_err(|_| BAD_SHAPE)?;
        if rows.len() != raw_rows.len() {
            return Err(BAD_SHAPE);
        }
        let received = OnlyTimestamp::from_unix_nanos(response.received_at_ns.into())
            .to_datetime()
            .map_err(|_| BAD_RANGE)?;
        let page_end = self.page_end(start);
        let mut cursor = start;
        let mut facts = Vec::with_capacity(rows.len());
        for (row, raw) in rows.iter().zip(raw_rows) {
            let row = row
                .as_array()
                .filter(|row| row.len() == 12)
                .ok_or(BAD_SHAPE)?;
            let close = cursor.checked_add(MINUTE).ok_or(BAD_RANGE)?;
            if cursor >= page_end
                || row[0].as_i64() != Some(cursor)
                || row[6].as_i64() != Some(close - 1)
            {
                return Err(BAD_RANGE);
            }
            facts.push(self.reference_fact(row, raw.get(), kind, cursor, received)?);
            cursor = close;
        }
        Ok(Page {
            bytes,
            next_ms: (cursor < self.request.end_ms).then_some(cursor),
            facts,
        })
    }

    fn reference_fact(
        &self,
        row: &[Value],
        raw: &str,
        (name, wire_kind, domain_kind): (&str, wit::PriceKind, OnlyReferencePriceKind),
        open_ms: i64,
        received: OnlyUtcDateTime,
    ) -> std::result::Result<Fact, &'static str> {
        let parse_price = |column: usize| {
            market_facts::wire_decimal(&row[column])
                .ok()
                .filter(|price| !price.is_negative() && !price.is_zero())
                .ok_or(BAD_SHAPE)
        };
        let (open, high, low, close) = (
            parse_price(1)?,
            parse_price(2)?,
            parse_price(3)?,
            parse_price(4)?,
        );
        if low > open || low > close || high < open || high < close {
            return Err(BAD_SHAPE);
        }
        let numeric_close = close.to_bounded_plain_string(256, 128).ok_or(BAD_SHAPE)?;
        let precision = u8::try_from(close.fractional_precision()).map_err(|_| BAD_SHAPE)?;
        let instrument = &self.request.instrument.id;
        let data_version = &self.request.data_version;
        let identity =
            format!("{instrument}\x1f{name}\x1f{open_ms}\x1f{data_version}\x1f{numeric_close}");
        let digest = crate::sha256_hex(&[REFERENCE_ID_DOMAIN, identity.as_bytes()].concat());
        let row_sha256 = crate::sha256_hex(raw.as_bytes());
        let event = OnlyTimestamp::from_unix_millis((open_ms + MINUTE).into())
            .to_datetime_exact()
            .map_err(|_| BAD_RANGE)?;
        let fact = OnlyReferencePriceFact::new(OnlyReferencePriceFactInput {
            fact_id: format!("BINANCE-USDM-HISTORY-{name}-{digest}"),
            instrument_id: instrument.parse().map_err(|_| BAD_SHAPE)?,
            kind: domain_kind,
            value: OnlyPrice::new(close, precision).map_err(|_| BAD_SHAPE)?,
            ts_event: event,
            ts_init: received,
            source: "BINANCE_USDM".into(),
            source_sequence: (open_ms / MINUTE).into(),
            data_version: data_version.clone(),
            revision: 0.into(),
            provider_evidence_id: Some(format!("BINANCE-USDM-HISTORY-ROW-{row_sha256}")),
            source_record_hash: Some(row_sha256),
        })
        .map_err(|_| BAD_SHAPE)?;
        Ok(Fact::ReferencePrice(wit::ReferencePrice {
            instrument: instrument.clone(),
            kind: wire_kind,
            value: (fact.value().value().to_string(), precision),
            event_at: event.to_string(),
            initialized_at: received.to_string(),
            lineage: wit::FactLineage {
                fact_id: fact.fact_id().clone(),
                source: fact.source().clone(),
                source_sequence: fact.source_sequence().to_string(),
                data_version: fact.data_version().clone(),
                revision: fact.revision().to_string(),
                evidence_id: fact.provider_evidence_id().clone(),
                source_sha256: fact.source_record_hash().clone(),
            },
        }))
    }

    pub(super) fn require_complete(&self) -> Result<()> {
        if self.next_ms.is_some() {
            return Err(source_failure("WASM_SOURCE_FINISH_RELATION"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/usdm_history_destination_tests.rs"]
mod tests;
