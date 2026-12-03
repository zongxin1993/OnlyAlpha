//! Public Spot REST acquisition. Product owns durable admission and publication;
//! these operations return original bytes and never mutate a Product store.
use onlyalpha_domain::time::OnlyTimestamp;
use onlyalpha_integration_contract::{authoring::parse_configuration_object, source::Trust};
use onlyalpha_json::{JsonError, JsonLimits};
use onlyalpha_market_crypto::{reference::raw_sha256, spot::SpotRuleSnapshot};
use reqwest::{Client, Url, redirect, retry};
use serde_json::{Value, value::RawValue};
use std::io::Read;
use std::{
    fmt,
    time::{Duration, Instant},
};

const RESPONSE_BUDGET: usize = 8 * 1024 * 1024;
pub(crate) const MINUTE_MS: i64 = 60_000;
const SPOT_EXCHANGE_INFO: &str = "/api/v3/exchangeInfo";
const BTCUSDT_SYMBOLS: &str = "[\"BTCUSDT\"]";
const GLOBAL_SPOT_SOURCE: &str = "binance.spot.market_data.live";
pub const NATIVE_MINUTES: [u16; 8] = [1, 3, 5, 15, 30, 60, 120, 240];
pub fn native_interval(minutes: u16) -> Result<(&'static str, i64)> {
    let interval = match minutes {
        1 => "1m",
        3 => "3m",
        5 => "5m",
        15 => "15m",
        30 => "30m",
        60 => "1h",
        120 => "2h",
        240 => "4h",
        _ => return Err(Error::Range),
    };
    Ok((interval, i64::from(minutes) * MINUTE_MS))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    ConfigurationUnavailable,
    Unsupported,
    Request,
    Deadline,
    Status,
    MediaType,
    Encoding,
    TooLarge,
    Json,
    Shape,
    Range,
    Order,
    Evidence,
}
impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::Configuration => "BINANCE_PLUGIN_CONFIG_INVALID",
            Self::ConfigurationUnavailable => "BINANCE_PLUGIN_CONFIG_UNAVAILABLE",
            Self::Unsupported => "BINANCE_PUBLIC_ENDPOINT_UNSUPPORTED",
            Self::Request => "BINANCE_PUBLIC_REQUEST_FAILED",
            Self::Deadline => "BINANCE_PUBLIC_REQUEST_DEADLINE_EXCEEDED",
            Self::Status => "BINANCE_HTTP_STATUS",
            Self::MediaType => "BINANCE_PUBLIC_RESPONSE_MEDIA_TYPE_INVALID",
            Self::Encoding => "BINANCE_PUBLIC_RESPONSE_ENCODING_UNSUPPORTED",
            Self::TooLarge => "BINANCE_PUBLIC_RESPONSE_TOO_LARGE",
            Self::Json => "BINANCE_PUBLIC_RESPONSE_NOT_JSON",
            Self::Shape => "BINANCE_PUBLIC_RESPONSE_SHAPE_INVALID",
            Self::Range => "BINANCE_KLINE_RANGE_INVALID",
            Self::Order => "BINANCE_KLINE_PAGE_ORDER_INVALID",
            Self::Evidence => "BINANCE_RAW_EVIDENCE_UNAVAILABLE",
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn configuration_error(error: onlyalpha_integration_contract::Error) -> Error {
    if error == onlyalpha_integration_contract::Error::Unavailable {
        Error::ConfigurationUnavailable
    } else {
        Error::Configuration
    }
}

/// Raw provider bytes are retained for the caller's durable evidence recorder.
/// Parsed values confer no canonical fact or COMPLETE coverage authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestContext {
    source_id: &'static str,
    rest_base: String,
    path: String,
    parameters: Vec<(String, String)>,
}
impl RequestContext {
    pub fn source_id(&self) -> &str {
        self.source_id
    }
    pub fn rest_base(&self) -> &str {
        &self.rest_base
    }
    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn parameter(&self, key: &str) -> Option<&str> {
        self.parameters
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

pub struct PublicResponse {
    request: RequestContext,
    bytes: Vec<u8>,
    value: Value,
}
impl PublicResponse {
    pub fn request(&self) -> &RequestContext {
        &self.request
    }

    /// Decode only for the exact source and provider symbol that produced this
    /// private response. This does not grant Seal or storage publication authority.
    pub fn canonical_bars(
        &self,
        source_id: &str,
        instrument: &onlyalpha_domain::instrument::OnlyInstrument,
    ) -> Result<Vec<onlyalpha_domain::market::OnlyBar>> {
        if self.request.source_id() != source_id
            || self.request.path() != "/api/v3/klines"
            || self.request.parameter("symbol")
                != Some(instrument.specification().raw_symbol().value())
        {
            return Err(Error::Shape);
        }
        let minutes = NATIVE_MINUTES
            .into_iter()
            .find(|m| {
                native_interval(*m)
                    .is_ok_and(|(i, _)| Some(i) == self.request.parameter("interval"))
            })
            .ok_or(Error::Range)?;
        self.value
            .as_array()
            .ok_or(Error::Shape)?
            .iter()
            .map(|row| crate::spot_normalize::rest_bar_interval(row, instrument, minutes))
            .collect()
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn value(&self) -> &Value {
        &self.value
    }
    /// Convert the actual bounded public occurrence into explicit simulation
    /// configuration. This does not certify venue acceptance or historical rules.
    pub fn spot_rule_snapshot(
        &self,
        expected_source_id: &str,
        captured_at: OnlyTimestamp,
        source_ref: &str,
    ) -> Result<SpotRuleSnapshot> {
        if self.request.source_id() != expected_source_id
            || self.request.path() != SPOT_EXCHANGE_INFO
            || self.request.parameter("symbols") != Some(BTCUSDT_SYMBOLS)
        {
            return Err(Error::Shape);
        }
        capture_btcusdt_rules(&self.value, captured_at, source_ref)
    }
}

/// Use original Global Binance Spot `exchangeInfo` response bytes for a
/// BTCUSDT-only request and the caller's actual capture time. The snapshot
/// binds the declared endpoint scope and SHA-256 of the complete response.
pub fn spot_rule_snapshot_from_bytes(
    bytes: &[u8],
    captured_at: OnlyTimestamp,
) -> Result<SpotRuleSnapshot> {
    if bytes.len() > RESPONSE_BUDGET {
        return Err(Error::TooLarge);
    }
    let value = decode_json(bytes)?;
    let source_ref = format!(
        "{GLOBAL_SPOT_SOURCE}:{SPOT_EXCHANGE_INFO}:BTCUSDT#{}",
        raw_sha256(bytes)
    );
    capture_btcusdt_rules(&value, captured_at, &source_ref)
}

fn capture_btcusdt_rules(
    value: &Value,
    captured_at: OnlyTimestamp,
    source_ref: &str,
) -> Result<SpotRuleSnapshot> {
    let symbols = value["symbols"]
        .as_array()
        .filter(|rows| rows.len() == 1)
        .ok_or(Error::Shape)?;
    let raw = &symbols[0];
    // The raw filters and independent commission precision are required.
    if raw["symbol"] != "BTCUSDT"
        || raw["baseCommissionPrecision"]
            .as_u64()
            .is_none_or(|n| n > 18)
    {
        return Err(Error::Shape);
    }
    SpotRuleSnapshot::capture(raw.clone(), captured_at, source_ref).map_err(|_| Error::Shape)
}

#[derive(Clone)]
pub struct PublicRest {
    client: Client,
    base: Url,
    source_id: &'static str,
    timeout: Duration,
    response_limit: usize,
    page_size: usize,
    standard_spot: bool,
}
impl PublicRest {
    #[cfg(test)]
    pub(crate) fn page_size_for_test(&mut self, n: usize) {
        self.page_size = n;
    }

    #[cfg(test)]
    pub(crate) fn test_transport(base: &str) -> Self {
        let mut client = Self::configured(
            RawValue::from_string("{}".into()).unwrap().as_ref(),
            64 * 1024 * 1024,
            &[],
        )
        .unwrap();
        client.base = Url::parse(base).unwrap();
        client.standard_spot = true;
        client
    }

    /// Consume an already selected exact Integration public configuration. No
    /// provider endpoint discovery, fallback or credential surface exists.
    /// TLS trust is immutable, explicit Host input. No ambient proxy or CA discovery.
    pub fn from_configuration(input: &RawValue, work: usize, trust: &Trust) -> Result<Self> {
        Self::configured(input, work, trust.roots_pem())
    }
    pub(crate) fn configured(input: &RawValue, work: usize, roots: &[Vec<u8>]) -> Result<Self> {
        crate::spot_authoring(work)
            .and_then(|r| r.validate_public_configuration(input, work))
            .map_err(configuration_error)?;
        let document = parse_configuration_object(input, work).map_err(configuration_error)?;
        let values = document.value();
        let environment = values["environment"].as_str().unwrap_or("GLOBAL");
        let default_profile = if environment == "GLOBAL" {
            "PUBLIC_MARKET_DATA"
        } else {
            "DEFAULT"
        };
        let profile = values["endpoint_profile"]
            .as_str()
            .unwrap_or(default_profile);
        let (rest, source_id) = match (environment, profile) {
            ("GLOBAL", p) => {
                let rest = match p {
                    "PUBLIC_MARKET_DATA" => "https://data-api.binance.vision",
                    "STANDARD" => "https://api.binance.com",
                    "GCP" => "https://api-gcp.binance.com",
                    "API1" => "https://api1.binance.com",
                    "API2" => "https://api2.binance.com",
                    "API3" => "https://api3.binance.com",
                    "API4" => "https://api4.binance.com",
                    _ => return Err(Error::Configuration),
                };
                (rest, GLOBAL_SPOT_SOURCE)
            }
            ("US", "DEFAULT") => ("https://api.binance.us", "binance.spot.market_data.us"),
            ("SPOT_TESTNET", p) if matches!(p, "DEFAULT" | "GCP") => (
                if p == "GCP" {
                    "https://api1.testnet.binance.vision"
                } else {
                    "https://testnet.binance.vision"
                },
                "binance.spot.market_data.spot_testnet",
            ),
            _ => return Err(Error::Configuration),
        };
        let seconds = values
            .get("timeout_seconds")
            .map(|v| v.as_f64().ok_or(Error::Configuration))
            .transpose()?
            .unwrap_or(10.0);
        let timeout = Duration::try_from_secs_f64(seconds).map_err(|_| Error::Configuration)?;
        let limit = values
            .get("max_response_bytes")
            .map(|v| {
                v.as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or(Error::Configuration)
            })
            .transpose()?
            .unwrap_or(RESPONSE_BUDGET);
        let page_size = values
            .get("rest_page_size")
            .map(|v| {
                v.as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or(Error::Configuration)
            })
            .transpose()?
            .unwrap_or(1000);
        let certs = roots
            .iter()
            .map(|r| reqwest::Certificate::from_pem(r).map_err(|_| Error::Configuration))
            .collect::<Result<Vec<_>>>()?;
        let client = Client::builder()
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .no_proxy()
            .http1_only()
            .tls_certs_only(certs)
            .tls_sslkeylogfile(false)
            .connect_timeout(timeout)
            .timeout(timeout)
            .build()
            .map_err(|_| Error::Request)?;
        Ok(Self {
            client,
            base: Url::parse(rest).map_err(|_| Error::Configuration)?,
            source_id,
            timeout,
            response_limit: limit.min(RESPONSE_BUDGET),
            page_size,
            standard_spot: environment == "GLOBAL" && profile != "PUBLIC_MARKET_DATA",
        })
    }
    /// USD-M public transport shares the same bounded TLS/HTTP implementation.
    pub(crate) fn usdm(input: &RawValue, work: usize, trust: &Trust) -> Result<(Self, usize)> {
        crate::usdm_authoring(work)
            .and_then(|r| r.validate_public_configuration(input, work))
            .map_err(configuration_error)?;
        let document = parse_configuration_object(input, work).map_err(configuration_error)?;
        let v = document.value();
        let page_size = v.get("rest_page_size")
            .map(|value| {
                value.as_u64().and_then(|size| usize::try_from(size).ok()).ok_or(Error::Configuration)
            })
            .transpose()?
            .unwrap_or(1000);
        let spot = serde_json::json!({"timeout_seconds":v.get("timeout_seconds").cloned().unwrap_or(serde_json::json!(10)),"max_response_bytes":v.get("max_response_bytes").cloned().unwrap_or(serde_json::json!(8388608))});
        let raw = RawValue::from_string(spot.to_string()).map_err(|_| Error::Configuration)?;
        let mut client = Self::from_configuration(&raw, work, trust)?;
        client.base = Url::parse(
            v["rest_base_url"]
                .as_str()
                .unwrap_or("https://fapi.binance.com"),
        )
        .map_err(|_| Error::Configuration)?;
        client.source_id = "binance.usdm.market_data";
        Ok((client, page_size))
    }
    pub fn source_id(&self) -> &str {
        self.source_id
    }
    pub fn rest_base(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    async fn get(
        &self,
        path: &str,
        parameters: &[(&str, String)],
        deadline: Instant,
    ) -> Result<PublicResponse> {
        self.get_observed(path, parameters, deadline, &mut |_, _| Ok(()))
            .await
    }
    pub(crate) async fn get_observed<F>(
        &self,
        path: &str,
        parameters: &[(&str, String)],
        deadline: Instant,
        capture: &mut F,
    ) -> Result<PublicResponse>
    where
        F: FnMut(&RequestContext, &[u8]) -> Result<()>,
    {
        let request = RequestContext {
            source_id: self.source_id,
            rest_base: self.rest_base().into(),
            path: path.into(),
            parameters: parameters
                .iter()
                .map(|(k, v)| ((*k).into(), v.clone()))
                .collect(),
        };
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(Error::Deadline)?;
        let mut url = self.base.join(path).map_err(|_| Error::Configuration)?;
        if !parameters.is_empty() {
            let mut query = url.query_pairs_mut();
            for (key, value) in parameters {
                query.append_pair(key, value);
            }
        }
        let mut response = self
            .client
            .get(url)
            .header("Accept", "application/json")
            .header("Accept-Encoding", "gzip")
            .timeout(remaining.min(self.timeout))
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    Error::Deadline
                } else {
                    Error::Request
                }
            })?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(Error::Status);
        }
        let media = response
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .ok_or(Error::MediaType)?
            .split(';')
            .next()
            .ok_or(Error::MediaType)?
            .trim()
            .to_ascii_lowercase();
        if media != "application/json"
            && !(media.starts_with("application/") && media.ends_with("+json"))
        {
            return Err(Error::MediaType);
        }
        let encoding = response
            .headers()
            .get("content-encoding")
            .map(|h| h.to_str().map(str::to_owned).map_err(|_| Error::Encoding))
            .transpose()?
            .unwrap_or_else(|| "identity".into());
        if !matches!(encoding.as_str(), "identity" | "gzip") {
            return Err(Error::Encoding);
        }
        if response
            .content_length()
            .is_some_and(|n| n > self.response_limit as u64)
        {
            return Err(Error::TooLarge);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| {
            if e.is_timeout() {
                Error::Deadline
            } else {
                Error::Request
            }
        })? {
            if chunk.len() > self.response_limit.saturating_sub(bytes.len()) {
                return Err(Error::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        if encoding == "gzip" {
            bytes = decode_gzip(&bytes, self.response_limit)?;
        }
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        // The owning recorder must finish its durable write before decode or
        // the next request. Malformed JSON remains an observed provider input.
        capture(&request, &bytes).map_err(|_| Error::Evidence)?;
        let value = decode_json(&bytes)?;
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        Ok(PublicResponse {
            request,
            bytes,
            value,
        })
    }
    pub async fn ping(&self, deadline: Instant) -> Result<()> {
        let response = self.get("/api/v3/ping", &[], deadline).await?;
        if response.value != serde_json::json!({}) {
            return Err(Error::Shape);
        }
        Ok(())
    }
    pub async fn server_time(&self, deadline: Instant) -> Result<i64> {
        let response = self.get("/api/v3/time", &[], deadline).await?;
        response.value["serverTime"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or(Error::Shape)
    }
    /// 使用相同的确切 symbols、截止时间与原文回调，读取完整 Spot 规则快照。
    pub async fn reference_capture_observed<F>(
        &self,
        symbols: &[String],
        captured_at: onlyalpha_domain::time::OnlyUtcDateTime,
        deadline: Instant,
        capture: &mut F,
    ) -> Result<crate::reference_capture::ReferenceCapture>
    where
        F: FnMut(&RequestContext, &[u8]) -> Result<()>,
    {
        use crate::reference_capture::{ReferenceCapture, SPOT_ENDPOINTS, symbols_parameter};
        let environment = if self.standard_spot {
            "LIVE"
        } else if self.source_id == "binance.spot.market_data.spot_testnet" {
            "SPOT_TESTNET"
        } else {
            return Err(Error::Unsupported);
        };
        if symbols.is_empty() || symbols.iter().any(|s| !symbol(s)) {
            return Err(Error::Range);
        }
        let mut selected: Vec<_> = symbols.iter().map(String::as_str).collect();
        selected.sort_unstable();
        selected.dedup();
        let parameters = [(
            "symbols",
            symbols_parameter(&selected).map_err(|_| Error::Range)?,
        )];
        let exchange = self
            .get_observed(SPOT_ENDPOINTS[0], &parameters, deadline, capture)
            .await?;
        let rules = self
            .get_observed(SPOT_ENDPOINTS[1], &parameters, deadline, capture)
            .await?;
        let result = ReferenceCapture::spot(
            exchange.bytes(),
            rules.bytes(),
            captured_at,
            environment,
            &selected,
        )
        .map_err(|_| Error::Shape)?;
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        Ok(result)
    }
    pub async fn exchange_info(
        &self,
        symbols: &[String],
        deadline: Instant,
    ) -> Result<PublicResponse> {
        if symbols.len() > 25
            || symbols.iter().any(|s| !symbol(s))
            || symbols
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != symbols.len()
        {
            return Err(Error::Range);
        }
        let mut parameters = vec![("showPermissionSets", "false".into())];
        if symbols.is_empty() {
            parameters.push(("permissions", "SPOT".into()));
        } else {
            parameters.push((
                "symbols",
                serde_json::to_string(symbols).map_err(|_| Error::Range)?,
            ));
        }
        let response = self.get(SPOT_EXCHANGE_INFO, &parameters, deadline).await?;
        let rows = response.value["symbols"].as_array().ok_or(Error::Shape)?;
        let mut seen = std::collections::BTreeSet::new();
        for row in rows {
            let id = row["symbol"]
                .as_str()
                .filter(|s| symbol(s))
                .ok_or(Error::Shape)?;
            if !seen.insert(id) || (!symbols.is_empty() && !symbols.iter().any(|s| s == id)) {
                return Err(Error::Shape);
            }
        }
        Ok(response)
    }
    pub async fn tickers(&self, symbols: &[String], deadline: Instant) -> Result<PublicResponse> {
        if symbols.is_empty()
            || symbols.len() > 25
            || symbols.iter().any(|s| !symbol(s))
            || symbols
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != symbols.len()
        {
            return Err(Error::Range);
        }
        let response = self
            .get(
                "/api/v3/ticker/24hr",
                &[(
                    "symbols",
                    serde_json::to_string(symbols).map_err(|_| Error::Range)?,
                )],
                deadline,
            )
            .await?;
        let rows = response.value.as_array().ok_or(Error::Shape)?;
        let mut seen = std::collections::BTreeSet::new();
        for row in rows {
            let id = row["symbol"].as_str().ok_or(Error::Shape)?;
            if !symbols.iter().any(|s| s == id) || !seen.insert(id) {
                return Err(Error::Shape);
            }
        }
        Ok(response)
    }
    /// Exact declared venue reference price, never `/avgPrice` substitution.
    pub async fn reference_price_observed<F>(
        &self,
        symbol_id: &str,
        deadline: Instant,
        capture: &mut F,
    ) -> Result<PublicResponse>
    where
        F: FnMut(&RequestContext, &[u8]) -> Result<()>,
    {
        if !self.standard_spot {
            return Err(Error::Unsupported);
        }
        if !symbol(symbol_id) {
            return Err(Error::Range);
        }
        let response = self
            .get_observed(
                "/api/v3/referencePrice",
                &[("symbol", symbol_id.into())],
                deadline,
                capture,
            )
            .await?;
        if response.value()["symbol"].as_str() != Some(symbol_id)
            || response.value().get("referencePrice").is_none()
            || response.value()["timestamp"].as_i64().is_none_or(|n| n < 0)
        {
            return Err(Error::Shape);
        }
        Ok(response)
    }
    /// Raw trade ID suffix recovery. Every ID must be contiguous including the
    /// first one; missing IDs are an unproven gap, never an empty success.
    pub async fn trade_suffix_observed<F>(
        &self,
        symbol_id: &str,
        first: i64,
        last: i64,
        deadline: Instant,
        capture: &mut F,
    ) -> Result<Vec<PublicResponse>>
    where
        F: FnMut(&RequestContext, &[u8]) -> Result<()>,
    {
        if !self.standard_spot {
            return Err(Error::Unsupported);
        }
        if !symbol(symbol_id) || first < 0 || last < first {
            return Err(Error::Range);
        }
        let mut cursor = first;
        let mut pages = Vec::new();
        let mut total = 0usize;
        while cursor <= last {
            let limit = usize::try_from(last - cursor + 1)
                .map_err(|_| Error::Range)?
                .min(self.page_size);
            let response = self
                .get_observed(
                    "/api/v3/historicalTrades",
                    &[
                        ("symbol", symbol_id.into()),
                        ("fromId", cursor.to_string()),
                        ("limit", limit.to_string()),
                    ],
                    deadline,
                    capture,
                )
                .await?;
            total = total
                .checked_add(response.bytes().len())
                .filter(|n| *n <= RESPONSE_BUDGET)
                .ok_or(Error::TooLarge)?;
            let rows = response
                .value()
                .as_array()
                .filter(|r| !r.is_empty() && r.len() <= limit)
                .ok_or(Error::Order)?;
            for row in rows {
                if row["id"].as_i64() != Some(cursor) {
                    return Err(Error::Order);
                }
                cursor = cursor.checked_add(1).ok_or(Error::Range)?;
            }
            pages.push(response);
        }
        Ok(pages)
    }
    /// Time locator plus raw trade pages. Aggregate rows only locate raw IDs;
    /// they are never returned as canonical trades. Returned short/empty pages
    /// do not independently prove historical completeness.
    pub async fn historical_trades_observed<F>(
        &self,
        symbol_id: &str,
        start_ms: i64,
        end_ms: i64,
        deadline: Instant,
        capture: &mut F,
    ) -> Result<Vec<PublicResponse>>
    where
        F: FnMut(&RequestContext, &[u8]) -> Result<()>,
    {
        if !self.standard_spot {
            return Err(Error::Unsupported);
        }
        if !symbol(symbol_id) || start_ms < 0 || start_ms >= end_ms {
            return Err(Error::Range);
        }
        let locator = self
            .get_observed(
                "/api/v3/aggTrades",
                &[
                    ("symbol", symbol_id.into()),
                    ("startTime", start_ms.to_string()),
                    ("endTime", (end_ms - 1).to_string()),
                    ("limit", "1".into()),
                ],
                deadline,
                capture,
            )
            .await?;
        let located = locator
            .value()
            .as_array()
            .filter(|v| v.len() <= 1)
            .ok_or(Error::Shape)?;
        let Some(first) = located.first() else {
            return Ok(Vec::new());
        };
        let mut cursor = first["f"]
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or(Error::Shape)?;
        let mut pages = Vec::new();
        let mut total = locator.bytes().len();
        let mut previous_time = None;
        loop {
            let response = self
                .get_observed(
                    "/api/v3/historicalTrades",
                    &[
                        ("symbol", symbol_id.into()),
                        ("fromId", cursor.to_string()),
                        ("limit", self.page_size.to_string()),
                    ],
                    deadline,
                    capture,
                )
                .await?;
            total = total
                .checked_add(response.bytes().len())
                .filter(|n| *n <= RESPONSE_BUDGET)
                .ok_or(Error::TooLarge)?;
            let rows = response
                .value()
                .as_array()
                .filter(|r| r.len() <= self.page_size)
                .ok_or(Error::Shape)?;
            let mut crossed = false;
            for row in rows {
                if row["id"].as_i64() != Some(cursor) {
                    return Err(Error::Order);
                }
                let time = row["time"]
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .ok_or(Error::Shape)?;
                if previous_time.is_some_and(|p| time < p) {
                    return Err(Error::Order);
                }
                previous_time = Some(time);
                crossed |= time >= end_ms;
                cursor = cursor.checked_add(1).ok_or(Error::Range)?;
            }
            let count = rows.len();
            pages.push(response);
            if crossed || count < self.page_size {
                break;
            }
        }
        Ok(pages)
    }
    /// One bounded volatile display page. This returns no durable acceptance.
    pub async fn temporary_klines(
        &self,
        symbol_id: &str,
        minutes: u16,
        start_ms: i64,
        end_ms: i64,
        deadline: Instant,
    ) -> Result<PublicResponse> {
        let (interval, stride) = native_interval(minutes)?;
        if !symbol(symbol_id)
            || start_ms < 0
            || start_ms >= end_ms
            || start_ms % stride != 0
            || end_ms % stride != 0
            || (end_ms - start_ms) / stride > 1000
        {
            return Err(Error::Range);
        }
        self.get(
            "/api/v3/klines",
            &[
                ("symbol", symbol_id.into()),
                ("interval", interval.into()),
                ("startTime", start_ms.to_string()),
                ("endTime", (end_ms - 1).to_string()),
                ("limit", ((end_ms - start_ms) / stride).to_string()),
            ],
            deadline,
        )
        .await
    }
    /// Acquire only canonical provider-base 1m rows. Capture is mandatory and
    /// runs before JSON decoding; Product must supply its durable WAL recorder.
    /// The returned pages alone do not prove persistence or COMPLETE coverage.
    /// One deadline covers every page; no automatic retry or source substitution.
    pub async fn historical_klines_observed<F>(
        &self,
        symbol_id: &str,
        start_ms: i64,
        end_ms: i64,
        deadline: Instant,
        capture: &mut F,
    ) -> Result<Vec<PublicResponse>>
    where
        F: FnMut(&RequestContext, &[u8]) -> Result<()>,
    {
        self.historical_interval_observed(symbol_id, 1, start_ms, end_ms, deadline, capture)
            .await
    }
    pub async fn historical_interval_observed<F>(
        &self,
        symbol_id: &str,
        minutes: u16,
        start_ms: i64,
        end_ms: i64,
        deadline: Instant,
        capture: &mut F,
    ) -> Result<Vec<PublicResponse>>
    where
        F: FnMut(&RequestContext, &[u8]) -> Result<()>,
    {
        let (interval, stride) = native_interval(minutes)?;
        if !symbol(symbol_id)
            || start_ms < 0
            || start_ms >= end_ms
            || start_ms % stride != 0
            || end_ms % stride != 0
            || end_ms - start_ms > 7 * 24 * 60 * MINUTE_MS
        {
            return Err(Error::Range);
        }
        let mut cursor = start_ms;
        let mut pages = Vec::new();
        let mut used = 0usize;
        while cursor < end_ms {
            let response = self
                .get_observed(
                    "/api/v3/klines",
                    &[
                        ("symbol", symbol_id.into()),
                        ("interval", interval.into()),
                        ("startTime", cursor.to_string()),
                        ("endTime", (end_ms - 1).to_string()),
                        ("limit", self.page_size.to_string()),
                    ],
                    deadline,
                    capture,
                )
                .await?;
            used = used
                .checked_add(response.bytes.len())
                .filter(|n| *n <= RESPONSE_BUDGET)
                .ok_or(Error::TooLarge)?;
            let rows = response
                .value
                .as_array()
                .filter(|r| r.len() <= self.page_size)
                .ok_or(Error::Shape)?;
            let mut previous = None;
            for row in rows {
                let row = row
                    .as_array()
                    .filter(|r| r.len() >= 11)
                    .ok_or(Error::Shape)?;
                let opened = row[0].as_i64().ok_or(Error::Shape)?;
                // OHLC, base volume and quote volume are JSON strings on this wire.
                if row[1..=5].iter().chain([&row[7]]).any(|v| !v.is_string()) {
                    return Err(Error::Shape);
                }
                if opened < cursor || opened >= end_ms || opened % stride != 0 {
                    return Err(Error::Range);
                }
                if previous.is_some_and(|p| p >= opened) {
                    return Err(Error::Order);
                }
                previous = Some(opened);
            }
            let count = rows.len();
            let next = previous
                .map(|p| p.checked_add(stride).ok_or(Error::Range))
                .transpose()?;
            pages.push(response);
            match next {
                Some(n) if n > cursor => cursor = n,
                None => break,
                _ => return Err(Error::Order),
            }
            if count < self.page_size {
                break;
            }
        }
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        Ok(pages)
    }
}
pub(crate) const RESPONSE_JSON_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: RESPONSE_BUDGET,
    max_output_bytes: RESPONSE_BUDGET,
    max_depth: 64,
    max_nodes: RESPONSE_BUDGET,
    max_object_members: RESPONSE_BUDGET,
    max_errors: 1,
    max_number_bytes: RESPONSE_BUDGET,
    max_abs_exponent: Some(4096),
};

pub(crate) fn response_json_error(error: JsonError) -> Error {
    match error {
        JsonError::ResourceLimit | JsonError::Unavailable => Error::TooLarge,
        _ => Error::Json,
    }
}

pub(crate) fn decode_json(bytes: &[u8]) -> Result<Value> {
    let limits = JsonLimits {
        max_nodes: bytes.len(),
        max_object_members: bytes.len(),
        max_number_bytes: bytes.len(),
        ..RESPONSE_JSON_LIMITS
    };
    let value = onlyalpha_json::parse_value(bytes, &limits).map_err(response_json_error)?;
    if !value.is_array() && !value.is_object() {
        return Err(Error::Shape);
    }
    Ok(value)
}
fn decode_gzip(bytes: &[u8], limit: usize) -> Result<Vec<u8>> {
    let decoder = flate2::bufread::MultiGzDecoder::new(bytes);
    let mut out = Vec::new();
    decoder
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| Error::Encoding)?;
    if out.len() > limit {
        return Err(Error::TooLarge);
    }
    Ok(out)
}
pub(crate) fn symbol(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_alphanumeric() && !c.is_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::value::RawValue;
    fn test_configuration(input: &RawValue, work: usize) -> Result<PublicRest> {
        PublicRest::configured(input, work, &[])
    }

    #[test]
    fn configured_public_transport_keeps_market_environments_distinct() {
        let global =
            test_configuration(RawValue::from_string("{}".into()).unwrap().as_ref(), 65536)
                .unwrap();
        assert_eq!(global.source_id(), "binance.spot.market_data.live");
        assert_eq!(global.rest_base(), "https://data-api.binance.vision");
        let us = test_configuration(
            RawValue::from_string(r#"{"environment":"US"}"#.into())
                .unwrap()
                .as_ref(),
            65536,
        )
        .unwrap();
        assert_eq!(us.source_id(), "binance.spot.market_data.us");
        assert_eq!(us.rest_base(), "https://api.binance.us");
        let testnet = test_configuration(
            RawValue::from_string(r#"{"environment":"SPOT_TESTNET"}"#.into())
                .unwrap()
                .as_ref(),
            65536,
        )
        .unwrap();
        assert_eq!(testnet.source_id(), "binance.spot.market_data.spot_testnet");
        assert_eq!(testnet.rest_base(), "https://testnet.binance.vision");
        assert!(
            test_configuration(
                RawValue::from_string(r#"{"environment":"US","endpoint_profile":"API1"}"#.into())
                    .unwrap()
                    .as_ref(),
                65536
            )
            .is_err()
        );
        assert!(
            test_configuration(
                RawValue::from_string(r#"{"rest_base_url":"http://127.0.0.1"}"#.into())
                    .unwrap()
                    .as_ref(),
                65536
            )
            .is_err()
        );
    }
    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }
    fn fixture(
        replies: Vec<String>,
    ) -> (
        PublicRest,
        std::sync::mpsc::Receiver<String>,
        std::thread::JoinHandle<()>,
    ) {
        fixture_bytes(replies.into_iter().map(String::into_bytes).collect())
    }
    fn fixture_bytes(
        replies: Vec<Vec<u8>>,
    ) -> (
        PublicRest,
        std::sync::mpsc::Receiver<String>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    assert!(request.len() < 16384);
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                tx.send(String::from_utf8(request).unwrap()).unwrap();
                stream.write_all(&reply).unwrap();
            }
        });
        let mut client =
            test_configuration(RawValue::from_string("{}".into()).unwrap().as_ref(), 65536)
                .unwrap();
        client.base = reqwest::Url::parse(&base).unwrap();
        (client, rx, task)
    }
    #[test]
    fn reference_capture_observed_records_both_exact_requests_and_respects_original_failure() {
        runtime().block_on(async {
            let exchange = serde_json::json!({"timezone":"UTC","serverTime":1,"exchangeFilters":[],"symbols":[{"symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","orderTypes":["LIMIT"],"isSpotTradingAllowed":true,"permissionSets":[["SPOT"]],"defaultSelfTradePreventionMode":"NONE","allowedSelfTradePreventionModes":["NONE"],"filters":[{"filterType":"PRICE_FILTER","minPrice":"0.01","maxPrice":"1000000","tickSize":"0.01"},{"filterType":"LOT_SIZE","minQty":"1","maxQty":"10000","stepSize":"1"},{"filterType":"MIN_NOTIONAL","minNotional":"1","applyToMarket":true,"avgPriceMins":0}]}]}).to_string();
            let rules=serde_json::json!({"symbolRules":[{"symbol":"BTCUSDT","rules":[{"ruleType":"PRICE_RANGE","bidLimitMultUp":"2","bidLimitMultDown":"0.5","askLimitMultUp":"2","askLimitMultDown":"0.5"}]}]}).to_string();
            let at="2026-09-01T08:00:01Z".parse().unwrap();
            let symbols=["BTCUSDT".to_owned()];
            for testnet in [false,true] {
                let (mut rest,requests,server)=fixture(vec![ok(&exchange),ok(&rules)]);
                rest.standard_spot = !testnet;
                if testnet {rest.source_id="binance.spot.market_data.spot_testnet";}
                let mut saved=Vec::new();
                let capture=rest.reference_capture_observed(&symbols,at,Instant::now()+Duration::from_secs(5),&mut |request,bytes|{
                    assert_eq!(request.parameter("symbols"),Some(r#"["BTCUSDT"]"#));
                    assert!(request.parameter("symbolStatus").is_none());
                    saved.push((request.path().to_owned(),bytes.to_vec()));Ok(())
                }).await.unwrap();
                assert_eq!(capture.manifest()["provenance"]["environment"],if testnet {"SPOT_TESTNET"}else{"LIVE"});
                assert_eq!(saved,vec![("/api/v3/exchangeInfo".to_owned(),exchange.as_bytes().to_vec()),("/api/v3/executionRules".to_owned(),rules.as_bytes().to_vec())]);
                for route in ["/api/v3/exchangeInfo","/api/v3/executionRules"] {
                    assert!(requests.recv().unwrap().starts_with(&format!("GET {route}?symbols=%5B%22BTCUSDT%22%5D HTTP/")));
                }
                server.join().unwrap();
            }
            // 独立 wire 样本：排序、去重，UTF-8 查询参数由 URL 编码。
            let mut multi_exchange: Value = serde_json::from_str(&exchange).unwrap();
            let mut second = multi_exchange["symbols"][0].clone();
            second["symbol"] = serde_json::json!("币USDT");
            multi_exchange["symbols"].as_array_mut().unwrap().push(second);
            let mut multi_rules: Value = serde_json::from_str(&rules).unwrap();
            let mut second = multi_rules["symbolRules"][0].clone();
            second["symbol"] = serde_json::json!("币USDT");
            multi_rules["symbolRules"].as_array_mut().unwrap().push(second);
            let (mut rest, requests, server) = fixture(vec![ok(&multi_exchange.to_string()), ok(&multi_rules.to_string())]);
            rest.standard_spot = true;
            let input = ["币USDT".to_owned(), "BTCUSDT".to_owned(), "BTCUSDT".to_owned()];
            let expected = r#"["BTCUSDT","币USDT"]"#;
            let result = rest.reference_capture_observed(&input, at, Instant::now()+Duration::from_secs(5), &mut |ctx, _| {
                assert_eq!(ctx.parameter("symbols"), Some(expected));
                Ok(())
            }).await.unwrap();
            for (i, route) in ["/api/v3/exchangeInfo", "/api/v3/executionRules"].iter().enumerate() {
                assert!(requests.recv().unwrap().starts_with(&format!("GET {route}?symbols=%5B%22BTCUSDT%22%2C%22%E5%B8%81USDT%22%5D HTTP/")));
                assert_eq!(result.manifest()["evidence"][i]["request_parameters"][0][1], expected);
            }
            server.join().unwrap();
            let (mut rest,rx,server)=fixture(vec![ok(&exchange)]);
            rest.standard_spot=true;
            assert_eq!(rest.reference_capture_observed(&symbols,at,Instant::now()+Duration::from_secs(5),&mut |_,_|Err(Error::Evidence)).await.unwrap_err(),Error::Evidence);
            assert!(rx.recv().unwrap().contains("exchangeInfo"));server.join().unwrap();
            assert_eq!(rest.reference_capture_observed(&symbols,at,Instant::now(),&mut |_,_|panic!()).await.unwrap_err(),Error::Deadline);
            for configuration in [r#"{}"#,r#"{"environment":"US","endpoint_profile":"DEFAULT"}"#] {
                let rest=test_configuration(RawValue::from_string(configuration.into()).unwrap().as_ref(),65536).unwrap();
                assert_eq!(rest.reference_capture_observed(&symbols,at,Instant::now(),&mut |_,_|panic!()).await.unwrap_err(),Error::Unsupported);
            }
        });
    }
    #[test]
    fn unicode_spot_symbols_keep_the_exact_provider_identity() {
        assert!(symbol("币安人生USDT"));
        for invalid in [
            "",
            "btcusdt",
            "BTC USDT",
            "BTC/USDT",
            "BTCUSDT&symbol=ETHUSDT",
            "BTCUSDT#x",
            "BTC\u{200b}USDT",
        ] {
            assert!(!symbol(invalid), "{invalid}");
        }
    }
    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    }
    #[test]
    fn compressed_http_response_observes_only_complete_bounded_decoded_bytes() {
        use super::gzip_regressions::compressed;
        use std::time::Duration;
        let valid = b"[1,2]";
        let members = [compressed(b"[1,"), compressed(b"2]")].concat();
        let mut broken = [compressed(b"{}"), compressed(b" ")].concat();
        let trailer = broken.len() - 8;
        broken[trailer] ^= 1;
        let mut truncated = members.clone();
        truncated.pop();
        let mut trailing = compressed(b"{}");
        trailing.extend_from_slice(b"unexpected trailer");
        let expanded = compressed(&[b' '; 2048]);
        assert!(expanded.len() < 128);
        let wire = compressed(b"{}");
        assert!(wire.len() > 16);
        let invalid = b"{invalid";
        for (name, body, limit, chunked, observed, error) in [
            ("members", members, 512, false, Some(valid.as_slice()), None),
            (
                "invalid json",
                compressed(invalid),
                512,
                false,
                Some(invalid.as_slice()),
                Some(Error::Json),
            ),
            (
                "expanded size",
                expanded,
                128,
                false,
                None,
                Some(Error::TooLarge),
            ),
            (
                "declared wire size",
                wire.clone(),
                16,
                false,
                None,
                Some(Error::TooLarge),
            ),
            (
                "streamed wire size",
                wire,
                16,
                true,
                None,
                Some(Error::TooLarge),
            ),
            (
                "corrupt second member",
                broken,
                512,
                false,
                None,
                Some(Error::Encoding),
            ),
            (
                "truncated member",
                truncated,
                512,
                false,
                None,
                Some(Error::Encoding),
            ),
            (
                "trailing garbage",
                trailing,
                512,
                false,
                None,
                Some(Error::Encoding),
            ),
        ] {
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Encoding: gzip\r\nConnection: close\r\n";
            let mut reply;
            if chunked {
                reply = format!("{headers}Transfer-Encoding: chunked\r\n\r\n").into_bytes();
                for part in body.chunks(8) {
                    reply.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
                    reply.extend_from_slice(part);
                    reply.extend_from_slice(b"\r\n");
                }
                reply.extend_from_slice(b"0\r\n\r\n");
            } else {
                reply = format!("{headers}Content-Length: {}\r\n\r\n", body.len()).into_bytes();
                reply.extend_from_slice(&body);
            }
            let (mut rest, requests, server) = fixture_bytes(vec![reply]);
            rest.response_limit = limit;
            let mut captures = vec![];
            let result = runtime().block_on(rest.get_observed(
                "/api/v3/time",
                &[],
                Instant::now() + Duration::from_secs(5),
                &mut |context, bytes| {
                    assert_eq!(context.path(), "/api/v3/time");
                    captures.push(bytes.to_vec());
                    Ok(())
                },
            ));
            server.join().unwrap();
            let request = requests.recv().unwrap().to_ascii_lowercase();
            assert!(
                request
                    .lines()
                    .any(|header| header == "accept-encoding: gzip"),
                "{name}"
            );
            assert_eq!(
                captures.iter().map(Vec::as_slice).collect::<Vec<_>>(),
                observed.into_iter().collect::<Vec<_>>(),
                "{name}"
            );
            match error {
                Some(expected) => assert_eq!(result.err(), Some(expected), "{name}"),
                None => {
                    let page = result.unwrap();
                    assert_eq!(page.bytes(), valid);
                    assert_eq!(page.value(), &serde_json::json!([1, 2]));
                }
            }
        }
    }

    #[test]
    fn observed_history_cannot_start_another_page_after_recorder_exhausts_deadline() {
        history_with_expired_recording(120_000);
    }
    #[test]
    fn observed_history_cannot_return_a_last_page_after_recorder_exhausts_deadline() {
        history_with_expired_recording(60_000);
    }
    fn history_with_expired_recording(end_ms: i64) {
        use std::{sync::mpsc, time::Duration};
        let row = r#"[[0,"1","2","1","2","3",59999,"6",4,"0","0","0"]]"#;
        let (mut rest, requests, server) = fixture(vec![ok(row)]);
        rest.page_size = 1;
        let deadline = Instant::now() + Duration::from_secs(1);
        let (_ack, acknowledgement) = mpsc::channel::<()>();
        let mut captured = vec![];
        let result = runtime().block_on(rest.historical_klines_observed(
            "BTCUSDT",
            0,
            end_ms,
            deadline,
            &mut |_, bytes| {
                captured.push(bytes.to_vec());
                // 原始证据写入的确认在调用方预算内一直未到；保存完成才返回。
                assert_eq!(
                    acknowledgement
                        .recv_timeout(deadline.saturating_duration_since(Instant::now())),
                    Err(mpsc::RecvTimeoutError::Timeout)
                );
                assert!(Instant::now() >= deadline);
                Ok(())
            },
        ));
        server.join().unwrap();
        assert_eq!(requests.into_iter().count(), 1);
        assert_eq!(captured, [row.as_bytes()]);
        assert_eq!(result.err(), Some(Error::Deadline));
    }
    #[test]
    fn real_public_transport_downloads_exact_pages_and_keeps_raw_evidence() {
        runtime().block_on(async {
            let first = r#"[[0,"1","2","1","2","3",59999,"6",4,"0","0","0"],[60000,"2","3","2","3","4",119999,"12",5,"0","0","0"]]"#;
            let second = r#"[[120000,"3","4","3","4","5",179999,"20",6,"0","0","0"]]"#;
            let (mut client, requests, server) = fixture(vec![ok(first), ok(second)]);
            client.page_size = 2;
            let pages = client.historical_klines_observed("BTCUSDT", 0, 180000, std::time::Instant::now()+std::time::Duration::from_secs(5), &mut |_, _| Ok(())).await.unwrap();
            assert_eq!(pages.len(), 2);
            assert_eq!(pages[0].bytes(), first.as_bytes());
            assert_eq!(pages[1].bytes(), second.as_bytes());
            let a = requests.recv().unwrap(); let b = requests.recv().unwrap();
            assert!(a.starts_with("GET /api/v3/klines?"));
            assert!(a.contains("symbol=BTCUSDT") && a.contains("interval=1m") && a.contains("startTime=0") && a.contains("endTime=179999"));
            assert!(b.contains("startTime=120000"));
            server.join().unwrap();
        });
    }
    #[test]
    fn public_transport_refuses_redirect_media_duplicate_keys_and_oversized_bodies() {
        runtime().block_on(async {
            for response in [
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/stolen\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".into(),
                ok(r#"{"serverTime":1,"serverTime":2}"#),
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 9000000\r\nConnection: close\r\n\r\n".into(),
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: br\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".into(),
            ] {
                let (client, requests, server) = fixture(vec![response]);
                assert!(client.server_time(std::time::Instant::now()+std::time::Duration::from_secs(5)).await.is_err());
                assert!(requests.recv().unwrap().starts_with("GET /api/v3/time "));
                server.join().unwrap();
            }
        });
    }
    #[test]
    fn historical_page_conflicts_are_rejected_without_automatic_retry() {
        runtime().block_on(async {
            let row = |opened: Value| {
                serde_json::json!([
                    opened, "1", "2", "1", "2", "3", 59999, "6", 4, "0", "0", "0"
                ])
            };
            for (rows, expected) in [
                (vec![row(60000.into()), row(0.into())], Error::Order),
                (vec![row(0.into()), row(0.into())], Error::Order),
                (vec![row(180000.into())], Error::Range),
                (vec![row(1.into())], Error::Range),
                (vec![row((-60000).into())], Error::Range),
                (vec![row("0".into())], Error::Shape),
            ] {
                let (client, requests, server) =
                    fixture(vec![ok(&serde_json::to_string(&rows).unwrap())]);
                let result = client
                    .historical_klines_observed(
                        "BTCUSDT",
                        0,
                        180000,
                        Instant::now() + Duration::from_secs(5),
                        &mut |_, _| Ok(()),
                    )
                    .await;
                assert_eq!(result.err(), Some(expected));
                assert!(requests.recv().unwrap().contains("symbol=BTCUSDT"));
                server.join().unwrap();
            }
        });
    }
    #[test]
    fn capture_precedes_decode_and_survives_later_page_failure() {
        runtime().block_on(async {
            let row = r#"[[0,"1","2","1","2","3",59999,"6",4,"0","0","0"]]"#;
            let (mut client, requests, server) = fixture(vec![ok(row), ok("not JSON")]);
            client.page_size = 1;
            let mut captured = Vec::new();
            let result = client
                .historical_klines_observed(
                    "BTCUSDT",
                    0,
                    120000,
                    Instant::now() + Duration::from_secs(5),
                    &mut |request, bytes| {
                        assert_eq!(request.source_id(), "binance.spot.market_data.live");
                        assert_eq!(request.path(), "/api/v3/klines");
                        assert_eq!(request.parameter("symbol"), Some("BTCUSDT"));
                        captured.push(bytes.to_vec());
                        Ok(())
                    },
                )
                .await;
            assert_eq!(result.err(), Some(Error::Json));
            assert_eq!(
                captured,
                vec![row.as_bytes(), b"not JSON"]
                    .into_iter()
                    .map(Vec::from)
                    .collect::<Vec<_>>()
            );
            assert!(requests.recv().unwrap().contains("startTime=0"));
            assert!(requests.recv().unwrap().contains("startTime=60000"));
            server.join().unwrap();
        });
    }
    #[test]
    fn provider_json_objects_cannot_impersonate_prices_or_timestamps() {
        runtime().block_on(async {
            for body in [
                r#"[[{"$serde_json::private::Number":"0"},"1","2","1","2","3",59999,"6",4,"0","0","0"]]"#,
                r#"[[0,{"$serde_json::private::RawValue":"\"1\""},"2","1","2","3",59999,"6",4,"0","0","0"]]"#,
                r#"[[0,{"$serde_json::private::RawValue":"\"1\"","sibling":1},"2","1","2","3",59999,"6",4,"0","0","0"]]"#,
            ] {
                let (client, requests, server) = fixture(vec![ok(body)]);
                let mut captured = Vec::new();
                let result = client.historical_klines_observed("BTCUSDT", 0, 60000,
                    Instant::now()+Duration::from_secs(5), &mut |_, bytes| {
                        captured.push(bytes.to_vec()); Ok(())
                    }).await;
                assert!(result.is_err(), "provider objects must retain their original JSON kind");
                assert_eq!(captured, vec![body.as_bytes().to_vec()]);
                requests.recv().unwrap(); server.join().unwrap();
            }
            let (client, requests, server) = fixture(vec![ok(r#"{"serverTime":1,"ordinary_float":1.5}"#)]);
            assert_eq!(client.server_time(Instant::now()+Duration::from_secs(5)).await.unwrap(), 1);
            requests.recv().unwrap(); server.join().unwrap();
        });
    }
    #[test]
    fn canonical_bars_are_bound_to_the_actual_source_request_and_instrument() {
        runtime().block_on(async {
            let instrument = crate::spot_normalize::instrument(&serde_json::json!({
                "symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT","status":"TRADING",
                "filters":[{"filterType":"PRICE_FILTER","tickSize":"0.01"},
                {"filterType":"LOT_SIZE","stepSize":"0.00001","minQty":"0.00001"}]}))
            .unwrap();
            let row = r#"[[0,"1","2","1","2","3",59999,"6",4,"0","0","0"]]"#;
            for requested in ["BTCUSDT", "ETHUSDT"] {
                let (client, requests, server) = fixture(vec![ok(row)]);
                let pages = client
                    .historical_klines_observed(
                        requested,
                        0,
                        60000,
                        Instant::now() + Duration::from_secs(5),
                        &mut |_, _| Ok(()),
                    )
                    .await
                    .unwrap();
                let page = &pages[0];
                assert_eq!(page.request().parameter("symbol"), Some(requested));
                assert!(!page.request().rest_base().is_empty());
                assert_eq!(
                    page.canonical_bars("binance.spot.market_data.live", &instrument)
                        .is_ok(),
                    requested == "BTCUSDT"
                );
                assert!(
                    page.canonical_bars("binance.spot.market_data.us", &instrument)
                        .is_err()
                );
                requests.recv().unwrap();
                server.join().unwrap();
            }
        });
    }
    #[test]
    fn failed_capture_stops_before_another_request_or_success() {
        runtime().block_on(async {
            let row = r#"[[0,"1","2","1","2","3",59999,"6",4,"0","0","0"]]"#;
            let (mut client, requests, server) = fixture(vec![ok(row)]);
            client.page_size = 1;
            let result = client
                .historical_klines_observed(
                    "BTCUSDT",
                    0,
                    120000,
                    Instant::now() + Duration::from_secs(5),
                    &mut |_, _| Err(Error::Evidence),
                )
                .await;
            assert_eq!(result.err(), Some(Error::Evidence));
            requests.recv().unwrap();
            server.join().unwrap();
        });
    }
    #[test]
    fn invalid_symbols_ranges_and_expired_deadlines_cannot_start_network_io() {
        runtime().block_on(async {
            let client =
                test_configuration(RawValue::from_string("{}".into()).unwrap().as_ref(), 65536)
                    .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            assert!(
                client
                    .historical_klines_observed(
                        "BTCUSDT&symbol=ETHUSDT",
                        0,
                        60000,
                        deadline,
                        &mut |_, _| Ok(())
                    )
                    .await
                    .is_err()
            );
            assert!(
                client
                    .historical_klines_observed("BTCUSDT", 1, 60000, deadline, &mut |_, _| Ok(()))
                    .await
                    .is_err()
            );
            assert!(
                client
                    .historical_klines_observed("BTCUSDT", 60000, 0, deadline, &mut |_, _| Ok(()))
                    .await
                    .is_err()
            );
            assert!(
                client
                    .historical_klines_observed(
                        "BTCUSDT",
                        0,
                        60000,
                        std::time::Instant::now(),
                        &mut |_, _| Ok(())
                    )
                    .await
                    .is_err()
            );
        });
    }
    fn controlled_backtest_rule_symbol() -> Value {
        // Deliberately controlled HTTP bytes, not evidence of current Binance rules.
        serde_json::json!({"symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT","status":"TRADING",
        "isSpotTradingAllowed":true,"orderTypes":["LIMIT","MARKET"],"baseAssetPrecision":8,
        "quoteAssetPrecision":8,"baseCommissionPrecision":6,"quoteCommissionPrecision":8,"filters":[
            {"filterType":"PRICE_FILTER","minPrice":"0.01000000","maxPrice":"1000000.00000000","tickSize":"0.01000000"},
            {"filterType":"LOT_SIZE","minQty":"0.00001000","maxQty":"9000.00000000","stepSize":"0.00001000"},
            {"filterType":"MARKET_LOT_SIZE","minQty":"0.00000000","maxQty":"100.00000000","stepSize":"0.00000000"},
            {"filterType":"MIN_NOTIONAL","minNotional":"5.00000000","applyToMarket":true,"avgPriceMins":5},
            {"filterType":"NOTIONAL","minNotional":"5.00000000","applyMinToMarket":true,
                "maxNotional":"9000000.00000000","applyMaxToMarket":false,"avgPriceMins":5}
        ]})
    }
    #[test]
    fn offline_rule_capture_binds_original_response_and_actual_time() {
        use onlyalpha_domain::base::OnlyDomainModel;

        let symbol = controlled_backtest_rule_symbol();
        let body = serde_json::json!({"symbols":[symbol]}).to_string();
        let at = OnlyTimestamp::from_unix_nanos(1793577600123456000_u64.into());
        let record = spot_rule_snapshot_from_bytes(body.as_bytes(), at.clone())
            .unwrap()
            .record();
        assert_eq!(record["captured_at"], at.to_record());
        assert_eq!(
            record["source_ref"],
            format!(
                "binance.spot.market_data.live:/api/v3/exchangeInfo:BTCUSDT#{}",
                raw_sha256(body.as_bytes())
            )
        );
        let changed = spot_rule_snapshot_from_bytes(format!("{body}\n").as_bytes(), at.clone())
            .unwrap()
            .record();
        assert_eq!(record["raw_symbol"], changed["raw_symbol"]);
        assert_ne!(record["fingerprint"], changed["fingerprint"]);
        assert!(
            spot_rule_snapshot_from_bytes(
                body.replace("BTCUSDT", "ETHUSDT").as_bytes(),
                at.clone()
            )
            .is_err()
        );
        let duplicate = serde_json::json!({"symbols":[symbol, symbol]}).to_string();
        assert!(spot_rule_snapshot_from_bytes(duplicate.as_bytes(), at).is_err());
    }

    #[test]
    fn actual_public_response_captures_full_backtest_rules_without_guessing_normalized_metadata() {
        use onlyalpha_domain::{base::OnlyDomainModel, time::OnlyTimestamp};
        runtime().block_on(async {
            let raw=controlled_backtest_rule_symbol();
            let body=serde_json::to_string(&serde_json::json!({"timezone":"UTC","serverTime":1,"symbols":[raw]})).unwrap();
            let (client,requests,server)=fixture(vec![ok(&body)]);
            let response=client.exchange_info(&["BTCUSDT".into()],Instant::now()+Duration::from_secs(5)).await.unwrap();
            let at=OnlyTimestamp::from_unix_nanos(1793577600123456000_u64.into());
            let captured=response.spot_rule_snapshot(client.source_id(),at.clone(),"controlled-public-response").unwrap();
            let record=captured.record();
            assert_eq!(response.bytes(),body.as_bytes());
            assert_eq!(response.request().source_id(),client.source_id());
            assert_eq!(response.request().path(),"/api/v3/exchangeInfo");
            assert_eq!(response.request().parameter("symbols"),Some("[\"BTCUSDT\"]"));
            assert_eq!(record["raw_symbol"],raw);
            assert_eq!(record["captured_at"],at.to_record());
            assert_eq!(record["source_ref"],"controlled-public-response");
            assert_eq!(record["raw_symbol"]["baseCommissionPrecision"],6);
            assert_eq!(record["raw_symbol"]["quoteCommissionPrecision"],8);
            assert_eq!(record["raw_symbol"]["filters"][2]["maxQty"],"100.00000000");
            assert_eq!(record["raw_symbol"]["filters"][3]["avgPriceMins"],5);
            assert_eq!(record["raw_symbol"]["filters"][4]["applyMaxToMarket"],false);
            assert_eq!(captured.model_instrument().unwrap().to_record()["settlement_currency"]["precision"],8);
            assert_eq!(onlyalpha_market_crypto::spot::SpotRuleSnapshot::from_record(&record).unwrap().record(),record);
            for hidden in ["venue_acceptance_proven","historical_2025_rules","runtime_hold","backtest_admission"] {
                assert!(record.get(hidden).is_none());
            }
            let request=requests.recv().unwrap();assert!(request.starts_with("GET /api/v3/exchangeInfo?"));
            assert!(request.contains("showPermissionSets=false"));assert!(!request.to_ascii_lowercase().contains("x-mbx-apikey"));
            server.join().unwrap();
        });
    }
    #[test]
    fn actual_public_response_rejects_missing_or_unsupported_backtest_rule_inputs() {
        use onlyalpha_domain::time::OnlyTimestamp;
        runtime().block_on(async {
            let mut cases = Vec::new();
            for key in [
                "baseAssetPrecision",
                "quoteAssetPrecision",
                "baseCommissionPrecision",
                "quoteCommissionPrecision",
            ] {
                let mut raw = controlled_backtest_rule_symbol();
                raw.as_object_mut().unwrap().remove(key);
                cases.push(raw);
            }
            for (index, key, bad) in [
                (3, "avgPriceMins", serde_json::json!("5")),
                (4, "avgPriceMins", serde_json::json!({"minutes":5})),
                (3, "avgPriceMins", serde_json::json!(1441)),
                (4, "avgPriceMins", Value::Null),
                (3, "applyToMarket", Value::Null),
                (4, "applyMinToMarket", serde_json::json!("true")),
                (4, "maxNotional", Value::Null),
                (2, "stepSize", Value::Null),
            ] {
                let mut raw = controlled_backtest_rule_symbol();
                raw["filters"][index][key] = bad;
                cases.push(raw);
            }
            let mut raw = controlled_backtest_rule_symbol();
            raw["filters"] = serde_json::json!([]);
            cases.push(raw);
            let mut raw = controlled_backtest_rule_symbol();
            raw["quoteCommissionPrecision"] = serde_json::json!(19);
            cases.push(raw);
            for raw in cases {
                let body = serde_json::to_string(&serde_json::json!({"symbols":[raw]})).unwrap();
                let (client, requests, server) = fixture(vec![ok(&body)]);
                let response = client
                    .exchange_info(&["BTCUSDT".into()], Instant::now() + Duration::from_secs(5))
                    .await
                    .unwrap();
                assert!(
                    response
                        .spot_rule_snapshot(
                            client.source_id(),
                            OnlyTimestamp::from_unix_nanos(1.into()),
                            "controlled-public-response"
                        )
                        .is_err()
                );
                assert_eq!(
                    response.bytes(),
                    body.as_bytes(),
                    "refusal cannot replace the actual source occurrence"
                );
                requests.recv().unwrap();
                server.join().unwrap();
            }
        });
    }
    #[test]
    fn actual_public_response_rule_capture_requires_the_exact_source_request() {
        use onlyalpha_domain::time::OnlyTimestamp;
        runtime().block_on(async {
            let body = serde_json::to_string(
                &serde_json::json!({"symbols":[controlled_backtest_rule_symbol()]}),
            )
            .unwrap();
            for path in ["/api/v3/time", "/api/v3/exchangeInfo"] {
                let (client, requests, server) = fixture(vec![ok(&body)]);
                let response = client
                    .get(
                        path,
                        &[("symbols", "[\"BTCUSDT\"]".into())],
                        Instant::now() + Duration::from_secs(5),
                    )
                    .await
                    .unwrap();
                let at = OnlyTimestamp::from_unix_nanos(1.into());
                assert!(
                    response
                        .spot_rule_snapshot(
                            "binance.spot.market_data.us",
                            at.clone(),
                            "controlled-public-response"
                        )
                        .is_err()
                );
                assert_eq!(
                    response
                        .spot_rule_snapshot(client.source_id(), at, "controlled-public-response")
                        .is_ok(),
                    path == "/api/v3/exchangeInfo"
                );
                requests.recv().unwrap();
                server.join().unwrap();
            }
            let (client, requests, server) = fixture(vec![ok(&body)]);
            let response = client
                .exchange_info(&[], Instant::now() + Duration::from_secs(5))
                .await
                .unwrap();
            assert!(
                response
                    .spot_rule_snapshot(
                        client.source_id(),
                        OnlyTimestamp::from_unix_nanos(1.into()),
                        "controlled-public-response"
                    )
                    .is_err(),
                "the fixed profile must not widen its source request"
            );
            requests.recv().unwrap();
            server.join().unwrap();
        });
    }
}

#[cfg(test)]
mod gzip_regressions {
    use super::*;
    use std::io::Write;
    pub(super) fn compressed(data: &[u8]) -> Vec<u8> {
        let mut writer = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }
    #[test]
    fn complete_multimember_gzip_has_independent_bounds_and_no_partial_acceptance() {
        let a = compressed(b"[1,");
        let b = compressed(b"2]");
        let both = [a.clone(), b.clone()].concat();
        assert_eq!(decode_gzip(&both, 10).unwrap(), b"[1,2]");
        assert_eq!(decode_gzip(&both, 4), Err(Error::TooLarge));
        let mut wrong = both.clone();
        wrong[12] ^= 0xff;
        assert!(decode_gzip(&wrong, 100).is_err());
        for n in [1, 8, both.len() - 1] {
            assert!(decode_gzip(&both[..n], 100).is_err());
        }
        let mut trailing = both;
        trailing.extend_from_slice(b"garbage");
        assert!(decode_gzip(&trailing, 100).is_err());
    }
}
