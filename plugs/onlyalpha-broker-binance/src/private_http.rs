use crate::{Result, err};
use hmac::{Hmac, KeyInit, Mac};
#[cfg(test)]
use onlyalpha_broker::DispatchResult;
#[cfg(test)]
use serde_json::Value;
use sha2::Sha256;
use std::collections::BTreeMap;
use zeroize::Zeroizing;

/// 宿主从当前 Slot 解析内存凭据；无 Debug、序列化和环境变量回退。
pub struct Credentials {
    pub(crate) key: Zeroizing<String>,
    secret: Zeroizing<String>,
}
impl Credentials {
    pub fn new(key: String, secret: String) -> Result<Self> {
        let key = Zeroizing::new(key);
        let secret = Zeroizing::new(secret);
        if [&key, &secret]
            .iter()
            .any(|s| s.is_empty() || s.len() > 4096 || !s.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(err("BINANCE_INVALID_CREDENTIALS"));
        }
        Ok(Self { key, secret })
    }
    pub(crate) fn sign(&self, data: &[u8]) -> Result<String> {
        signature(self.secret.as_bytes(), data)
    }
}
pub(crate) fn signature(secret: &[u8], payload: &[u8]) -> Result<String> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret).map_err(|_| err("BINANCE_SIGNING_ERROR"))?;
    mac.update(payload);
    Ok(crate::hex(&mac.finalize().into_bytes()))
}
pub(crate) fn signed_query(
    keys: &Credentials,
    params: &BTreeMap<String, String>,
    timestamp: u64,
    window: u64,
) -> Result<Zeroizing<String>> {
    if !(1..=60_000).contains(&window)
        || params.keys().any(|k| {
            matches!(
                k.as_str(),
                "recvWindow" | "timestamp" | "signature" | "apiKey"
            )
        })
    {
        return Err(err("BINANCE_REQUEST_PARAMETERS"));
    }
    let mut params = params.clone();
    params.insert("recvWindow".into(), window.to_string());
    params.insert("timestamp".into(), timestamp.to_string());
    let mut url = reqwest::Url::parse("https://localhost").expect("fixed URL");
    url.query_pairs_mut().extend_pairs(params.iter());
    let query = url.query().ok_or_else(|| err("BINANCE_QUERY"))?;
    Ok(Zeroizing::new(format!(
        "{query}&signature={}",
        keys.sign(query.as_bytes())?
    )))
}
use onlyalpha_integration_contract::source::Trust;
use reqwest::{
    Client,
    header::{CONTENT_ENCODING, CONTENT_TYPE},
    redirect, retry,
};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::sync::Arc;
pub(crate) fn resolved_clients(
    trust: &Trust,
    addresses: &[(&str, std::net::SocketAddr)],
) -> Result<(Client, rustls::ClientConfig)> {
    let mut certs = Vec::new();
    let mut roots = rustls::RootCertStore::empty();
    for pem in trust.roots_pem() {
        let bundle =
            reqwest::Certificate::from_pem_bundle(pem).map_err(|_| err("BINANCE_TLS_ROOT"))?;
        if bundle.is_empty() {
            return Err(err("BINANCE_TLS_ROOT"));
        }
        certs.extend(bundle);
        for cert in CertificateDer::pem_slice_iter(pem) {
            roots
                .add(cert.map_err(|_| err("BINANCE_TLS_ROOT"))?)
                .map_err(|_| err("BINANCE_TLS_ROOT"))?;
        }
    }
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| err("BINANCE_TLS_CONFIG"))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let mut builder = Client::builder()
        .https_only(true)
        .no_proxy()
        .http1_only()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .tls_certs_only(certs)
        .tls_sslkeylogfile(false);
    for (host, addr) in addresses {
        builder = builder.resolve(host, *addr);
    }
    let client = builder.build().map_err(|_| err("BINANCE_HTTP_CONFIG"))?;
    Ok((client, tls))
}

pub(crate) async fn response_bytes(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > limit as u64)
        || response
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|v| v != "identity")
        || response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            != Some("application/json")
    {
        return Err(err("BINANCE_HTTP_SHAPE"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| err("BINANCE_HTTP_UNCERTAIN"))?
    {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(err("BINANCE_RESPONSE_SIZE"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
#[cfg(test)]
include!("tests/support/private_client.rs");

#[cfg(test)]
pub(crate) use crate::wire_response::{error_outcome, wire_json};
#[cfg(test)]
#[path = "tests/loopback_tls.rs"]
mod loopback_tls;
#[cfg(test)]
#[path = "tests/spot_testnet_external.rs"]
mod spot_testnet_external;
#[cfg(test)]
#[path = "tests/private_protocol.rs"]
mod tests;
