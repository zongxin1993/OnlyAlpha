//! Public Spot REST acquisition. Product owns durable admission and publication;
//! these operations return original bytes and never mutate a Product store.
pub(crate) use crate::wire::decode_json;
use onlyalpha_wasm_host::io::ExplicitTlsRoots;
use reqwest::{Client, Url, redirect, retry};
use serde_json::Value;
use std::io::Read;
use std::time::{Duration, Instant};

const RESPONSE_BUDGET: usize = 8 * 1024 * 1024;
pub(crate) const MINUTE_MS: i64 = 60_000;
#[cfg(test)]
use crate::wire::symbol;
pub use crate::wire::{Error, NATIVE_MINUTES, Result, native_interval};
#[derive(Clone)]
pub(crate) struct PublicRest {
    client: Client,
    base: Url,
    timeout: Duration,
    response_limit: usize,
}
impl PublicRest {
    pub(crate) fn from_endpoint(
        base: Url,
        timeout: Duration,
        limit: usize,
        roots: &ExplicitTlsRoots,
        address: Option<std::net::SocketAddr>,
    ) -> Result<Self> {
        if base.scheme() != "https"
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || base.path() != "/"
            || timeout.is_zero()
            || timeout > Duration::from_secs(30)
            || limit == 0
        {
            return Err(Error::Configuration);
        }
        let mut certs = Vec::new();
        for pem in roots.bundles() {
            let bundle =
                reqwest::Certificate::from_pem_bundle(pem).map_err(|_| Error::Configuration)?;
            if bundle.is_empty() {
                return Err(Error::Configuration);
            }
            certs.extend(bundle);
        }
        let builder = Client::builder();
        let builder = match address {
            Some(addr) => builder.resolve(base.host_str().ok_or(Error::Configuration)?, addr),
            None => builder,
        };
        let client = builder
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
            base,
            timeout,
            response_limit: limit.min(RESPONSE_BUDGET),
        })
    }
    pub fn rest_base(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    async fn get(&self, path: &str, deadline: Instant) -> Result<Value> {
        let url = self.base.join(path).map_err(|_| Error::Configuration)?;
        let (status, _, bytes) = self
            .read_public_url(url, deadline, self.response_limit)
            .await?;
        if status != 200 {
            return Err(Error::Status);
        }
        decode_json(&bytes)
    }
    pub(crate) async fn read_public_url(
        &self,
        url: Url,
        deadline: Instant,
        response_limit: usize,
    ) -> Result<(u16, Option<u64>, Vec<u8>)> {
        let response_limit = response_limit.min(self.response_limit);
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(Error::Deadline)?;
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
        let status = response.status().as_u16();
        let retry_after_ms = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|s| s.checked_mul(1000));
        // Retain bounded HTTP failure evidence, including non-JSON gateway responses.
        if !(400..=599).contains(&status) {
            let media = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|header| header.to_str().ok())
                .and_then(|header| header.split(';').next())
                .ok_or(Error::MediaType)?
                .trim()
                .to_ascii_lowercase();
            if media != "application/json"
                && !(media.starts_with("application/") && media.ends_with("+json"))
            {
                return Err(Error::MediaType);
            }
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
            .is_some_and(|n| n > response_limit as u64)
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
            if chunk.len() > response_limit.saturating_sub(bytes.len()) {
                return Err(Error::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        if encoding == "gzip" {
            bytes = decode_gzip(&bytes, response_limit)?;
        }
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        Ok((status, retry_after_ms, bytes))
    }
    pub async fn server_time(&self, deadline: Instant) -> Result<i64> {
        let response = self.get("/api/v3/time", deadline).await?;
        response["serverTime"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or(Error::Shape)
    }
}
pub(crate) fn decode_gzip(bytes: &[u8], limit: usize) -> Result<Vec<u8>> {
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_spot_endpoints_resolve_only_the_supported_environment_pairs() {
        use crate::wire::spot_host;
        for (environment, profile, host) in [
            ("GLOBAL", "PUBLIC_MARKET_DATA", "data-api.binance.vision"),
            ("GLOBAL", "API4", "api4.binance.com"),
            ("US", "DEFAULT", "api.binance.us"),
            ("SPOT_TESTNET", "DEFAULT", "testnet.binance.vision"),
            ("SPOT_TESTNET", "GCP", "api1.testnet.binance.vision"),
        ] {
            assert_eq!(spot_host(environment, profile), Some(host));
        }
        for (environment, profile) in [
            ("US", "PUBLIC_MARKET_DATA"),
            ("GLOBAL", "DEFAULT"),
            ("SPOT_TESTNET", "STANDARD"),
            ("LIVE", "DEFAULT"),
        ] {
            assert_eq!(spot_host(environment, profile), None);
        }
    }

    #[test]
    fn driver_rejects_each_empty_certificate_bundle_before_transport() {
        let roots = ExplicitTlsRoots::new(vec![b"no PEM certificates".to_vec()]).unwrap();
        let url = Url::parse("https://fapi.binance.com").unwrap();
        assert!(
            PublicRest::from_endpoint(url, Duration::from_secs(1), 1024, &roots, None).is_err()
        );
        assert!(public_tls(&roots).is_err());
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
        (
            PublicRest {
                client: Client::builder()
                    .no_proxy()
                    .redirect(redirect::Policy::none())
                    .retry(retry::never())
                    .build()
                    .unwrap(),
                base: Url::parse(&base).unwrap(),
                timeout: Duration::from_secs(10),
                response_limit: RESPONSE_BUDGET,
            },
            rx,
            task,
        )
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
            let url = rest.base.join("/api/v3/time").unwrap();
            let wire = runtime().block_on(rest.read_public_url(
                url,
                Instant::now() + Duration::from_secs(5),
                limit,
            ));
            assert_eq!(
                wire.as_ref().ok().map(|(_, _, v)| v.as_slice()),
                observed,
                "{name}"
            );
            let result = wire.and_then(|(_, _, v)| decode_json(&v));
            server.join().unwrap();
            let request = requests.recv().unwrap().to_ascii_lowercase();
            assert!(
                request
                    .lines()
                    .any(|header| header == "accept-encoding: gzip"),
                "{name}"
            );
            match error {
                Some(expected) => assert_eq!(result.err(), Some(expected), "{name}"),
                None => {
                    let page = result.unwrap();
                    assert_eq!(page, serde_json::json!([1, 2]));
                }
            }
        }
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

pub(crate) fn public_tls(trust: &ExplicitTlsRoots) -> Result<rustls::ClientConfig> {
    use rustls::pki_types::pem::PemObject;
    let mut roots = rustls::RootCertStore::empty();
    for pem in trust.bundles() {
        let mut count = 0;
        for cert in rustls::pki_types::CertificateDer::pem_slice_iter(pem) {
            roots
                .add(cert.map_err(|_| Error::Configuration)?)
                .map_err(|_| Error::Configuration)?;
            count += 1;
        }
        if count == 0 {
            return Err(Error::Configuration);
        }
    }
    let tls = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| Error::Configuration)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(tls)
}
