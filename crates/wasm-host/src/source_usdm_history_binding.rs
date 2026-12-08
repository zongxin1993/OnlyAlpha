//! The caller's frozen USD-M public catalogue anchors historical reference selectors.
use super::{Error, Result, bar, market_facts, source_failure, wit};
use crate::sha256_hex;

/// USD-M symbol and pair verified against the caller's original public Reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsdmReferenceHistoryBinding {
    exchange_info_sha256: String,
    symbol: String,
    base: String,
    quote: String,
}

impl UsdmReferenceHistoryBinding {
    /// Verify the public exchangeInfo part returned by `FetchUsdmPublicReference`.
    /// The expected digest must come from the caller's frozen Reference binding.
    pub fn from_exchange_info(
        part: &wit::ReferencePart,
        expected_sha256: &str,
        raw_symbol: &str,
    ) -> Result<Self> {
        if part.role != wit::ReferenceRole::UsdmExchangeInfo
            || part.source_ref != "/fapi/v1/exchangeInfo"
            || !part.request_parameters.is_empty()
            || part.bytes.len() > 8 * 1024 * 1024
            || part.original_sha256 != expected_sha256
            || sha256_hex(&part.bytes) != expected_sha256
            || !market_facts::valid_binance_symbol(raw_symbol)
        {
            return Err(invalid());
        }
        let catalogue = bar::decode(&part.bytes).map_err(|_| invalid())?;
        let mut selected = catalogue["symbols"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .filter(|row| row["symbol"].as_str() == Some(raw_symbol));
        let row = selected.next().ok_or_else(invalid)?;
        let base = row["baseAsset"].as_str().ok_or_else(invalid)?;
        let quote = row["quoteAsset"].as_str().ok_or_else(invalid)?;
        if selected.next().is_some()
            || row["contractType"].as_str() != Some("PERPETUAL")
            || row["pair"].as_str() != Some(raw_symbol)
            || !market_facts::valid_binance_symbol(base)
            || !market_facts::valid_binance_symbol(quote)
            || base == quote
            || row["marginAsset"].as_str() != Some(quote)
            || raw_symbol.strip_prefix(base) != Some(quote)
        {
            return Err(invalid());
        }
        Ok(Self {
            exchange_info_sha256: expected_sha256.into(),
            symbol: raw_symbol.into(),
            base: base.into(),
            quote: quote.into(),
        })
    }

    /// Confirm the exact MARK or INDEX selector and linear contract currencies.
    pub fn verify_request(&self, request: &wit::UsdmHistoryRequest) -> Result<()> {
        let a = &request.instrument;
        if !is_reference_history(request.kind)
            || a.raw_symbol != self.symbol
            || a.id.strip_suffix("-PERP.BINANCE") != Some(self.symbol.as_str())
            || a.asset_class != "CRYPTOCURRENCY"
            || a.instrument_type != "CRYPTO_PERPETUAL"
            || a.market_type != "DERIVATIVE"
            || a.base_currency.as_ref().map(|c| c.code.as_str()) != Some(self.base.as_str())
            || a.quote_currency.code != self.quote
            || a.settlement_currency.code != self.quote
            || a.margin_currency.as_ref().map(|c| c.code.as_str()) != Some(self.quote.as_str())
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn exchange_info_sha256(&self) -> &str {
        &self.exchange_info_sha256
    }
}

pub(super) fn is_reference_history(kind: wit::UsdmHistoryKind) -> bool {
    matches!(
        kind,
        wit::UsdmHistoryKind::Mark | wit::UsdmHistoryKind::Index
    )
}

pub(super) fn invalid() -> Error {
    source_failure("WASM_SOURCE_USDM_REFERENCE_BINDING")
}

/// Host-observed evidence for an actual MARK or INDEX REST page.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsdmReferenceHistoryEvidence {
    pub exchange_info_sha256: String,
    pub request_started_at_ns: i64,
}

pub(super) struct ReferenceHistoryScope {
    exchange_info_sha256: String,
    end_ns: i128,
    started_at_ns: Option<i64>,
}

impl ReferenceHistoryScope {
    pub(super) fn open(
        operation: &wit::OperationRequest,
        binding: Option<&UsdmReferenceHistoryBinding>,
    ) -> Result<Option<Self>> {
        if let wit::OperationRequest::UsdmHistory(request) = operation
            && is_reference_history(request.kind)
        {
            let binding = binding.ok_or_else(invalid)?;
            binding.verify_request(request)?;
            return Ok(Some(Self {
                exchange_info_sha256: binding.exchange_info_sha256().to_owned(),
                end_ns: i128::from(request.end_ms) * 1_000_000,
                started_at_ns: None,
            }));
        }
        if binding.is_some() {
            return Err(invalid());
        }
        Ok(None)
    }

    pub(super) fn begin(&mut self, started_at_ns: i64) -> Result<()> {
        if i128::from(started_at_ns) < self.end_ns {
            return Err(source_failure("WASM_SOURCE_USDM_NOT_CLOSED"));
        }
        self.started_at_ns = Some(started_at_ns);
        Ok(())
    }

    pub(super) fn evidence(&mut self) -> Result<UsdmReferenceHistoryEvidence> {
        Ok(UsdmReferenceHistoryEvidence {
            exchange_info_sha256: self.exchange_info_sha256.clone(),
            request_started_at_ns: self.started_at_ns.take().ok_or_else(invalid)?,
        })
    }
}

#[cfg(test)]
#[path = "tests/usdm_reference_history_binding_tests.rs"]
mod tests;
