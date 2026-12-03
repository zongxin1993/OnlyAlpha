//! Authenticated HTTPS boundary. No ambient credentials, proxies or roots.
use crate::protocol::{Error, MAX_RESPONSE, Query, Result};
use crate::protocol::{RESPONSE_LIMITS, response_json};
use onlyalpha_integration_contract::source::{Budget, Trust};
use onlyalpha_json::{JsonError, JsonLimits, SchemaCatalog, SchemaLimits, SchemaResource};
use reqwest::{Client, redirect, retry};
use serde_json::Value;
use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(crate) struct HttpTransport {
    client: Client,
    token: Zeroizing<String>,
}
impl HttpTransport {
    /// Host must resolve an admitted exact Secret binding before calling this.
    /// No Debug, serialization, environment lookup or HTTP fallback is provided.
    pub fn new(secret: &str, trust: &Trust) -> Result<Self> {
        if secret.is_empty()
            || secret.len() > 4096
            || secret.trim() != secret
            || secret.chars().any(char::is_control)
        {
            return Err(Error::Configuration);
        }
        let mut certs = Vec::new();
        for root in trust.roots_pem() {
            // reqwest/rustls from_pem merely stores bytes, and its builder
            // accepts a PEM with zero certificates as an empty root store.
            // Require an actual certificate in every explicit root bundle.
            // The builder then validates each DER through RootCertStore::add.
            let bundle =
                reqwest::Certificate::from_pem_bundle(root).map_err(|_| Error::Configuration)?;
            if bundle.is_empty() {
                return Err(Error::Configuration);
            }
            certs.extend(bundle);
        }
        let client = Client::builder()
            .https_only(true)
            .no_proxy()
            .http1_only()
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .tls_certs_only(certs)
            .tls_sslkeylogfile(false)
            .build()
            .map_err(|_| Error::Configuration)?;
        Ok(Self {
            client,
            token: Zeroizing::new(secret.into()),
        })
    }
}
impl HttpTransport {
    pub(crate) async fn post_original(
        &self,
        query: &Query,
        endpoint: &str,
        deadline: Instant,
        limit: usize,
    ) -> Result<(u16, Vec<u8>)> {
        // Revalidate public fields: Query is intentionally transparent for replay.
        Query::new(&query.api, query.parameters.clone(), &query.fields)?;
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(Error::Deadline)?;
        let operation = async {
            // Build secret JSON in a zeroizing byte buffer. Never retain request bytes.
            let token = Zeroizing::new(
                serde_json::to_string(self.token.as_str()).map_err(|_| Error::Configuration)?,
            );
            let params =
                serde_json::to_string(&query.parameters).map_err(|_| Error::Configuration)?;
            let fields = serde_json::to_string(&query.fields).map_err(|_| Error::Configuration)?;
            let body = Zeroizing::new(
                format!(
                    "{{\"api_name\":\"{}\",\"token\":{},\"params\":{},\"fields\":{}}}",
                    query.api,
                    token.as_str(),
                    params,
                    fields
                )
                .into_bytes(),
            );
            let mut response = self
                .client
                .post(endpoint)
                .header("content-type", "application/json")
                .header("accept", "application/json")
                .timeout(remaining)
                .body(body.to_vec())
                .send()
                .await
                .map_err(|e| {
                    if e.is_timeout() {
                        Error::Deadline
                    } else {
                        Error::Request
                    }
                })?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                return Ok((status, Vec::new()));
            }
            if response.content_length().is_some_and(|n| n > limit as u64) {
                return Err(Error::TooLarge);
            }
            let content = response
                .headers()
                .get("content-type")
                .and_then(|h| h.to_str().ok())
                .ok_or(Error::Shape)?;
            if content.split(';').next().map(str::trim) != Some("application/json")
                || response
                    .headers()
                    .get("content-encoding")
                    .is_some_and(|v| v != "identity")
            {
                return Err(Error::Shape);
            }
            let mut bytes = Zeroizing::new(Vec::new());
            while let Some(chunk) = response.chunk().await.map_err(|_| Error::Request)? {
                if bytes
                    .len()
                    .checked_add(chunk.len())
                    .is_none_or(|n| n > limit)
                {
                    return Err(Error::TooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
            // Never alter provider evidence. Echoed secrets fail closed before escape.
            let value = response_json(&bytes)?;
            if bytes
                .windows(self.token.len())
                .any(|w| w == self.token.as_bytes())
                || contains_secret(&value, self.token.as_str())
            {
                return Err(Error::Evidence);
            }
            success(deadline, (status, bytes.to_vec()))
        };
        let response = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), operation)
            .await
            .map_err(|_| Error::Deadline)??;
        success(deadline, response)
    }
}
fn contains_secret(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(s) => s.contains(secret),
        Value::Array(v) => v.iter().any(|v| contains_secret(v, secret)),
        Value::Object(v) => v
            .iter()
            .any(|(k, v)| k.contains(secret) || contains_secret(v, secret)),
        _ => false,
    }
}
/// Every admitted success, including synchronous decoding after the final
/// await, must still belong to the original absolute monotonic budget.
pub(crate) fn success<T>(deadline: Instant, value: T) -> Result<T> {
    success_at(deadline, Instant::now(), value)
}
fn success_at<T>(deadline: Instant, observed: Instant, value: T) -> Result<T> {
    if observed >= deadline {
        Err(Error::Deadline)
    } else {
        Ok(value)
    }
}
pub fn deadline(budget: Budget) -> Result<Instant> {
    Instant::now()
        .checked_add(Duration::from_millis(budget.millis()))
        .ok_or(Error::Deadline)
}

const TABLE_SCHEMA: SchemaResource<'static> = SchemaResource {
    id: "urn:onlyalpha:json:tushare-table:1",
    json: include_str!("../../../contracts/json/plugin/tushare-table.schema.json"),
};
static TABLE_CATALOG: OnceLock<std::result::Result<SchemaCatalog, JsonError>> = OnceLock::new();

pub(crate) fn check_table_shape(data: &Value) -> Result<()> {
    let catalog = TABLE_CATALOG
        .get_or_init(|| {
            SchemaCatalog::compile(
                &[TABLE_SCHEMA],
                &SchemaLimits {
                    document: JsonLimits {
                        max_input_bytes: 4096,
                        max_nodes: 128,
                        ..RESPONSE_LIMITS
                    },
                    max_resources: 1,
                    max_total_bytes: 8192,
                    max_regex_bytes: 16 * 1024,
                    max_regex_backtracks: 4096,
                },
            )
        })
        .as_ref()
        .map_err(|_| Error::Unavailable)?;
    // 原始响应已按字节限额验证，给此处的 Value 编码检查预留转义空间。
    let limits = JsonLimits {
        max_input_bytes: MAX_RESPONSE * 6,
        ..RESPONSE_LIMITS
    };
    catalog
        .validate(TABLE_SCHEMA.id, data, &limits)
        .map_err(|error| match error {
            JsonError::ResourceLimit => Error::TooLarge,
            JsonError::Unavailable | JsonError::SchemaInvalid | JsonError::SchemaMissing => {
                Error::Unavailable
            }
            _ => Error::Shape,
        })
}

#[cfg(test)]
#[path = "tests/http.rs"]
mod tests;
