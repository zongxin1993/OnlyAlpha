//! Binance Spot 写入端。准备阶段只握手，最终授权内同步发送第一段 TLS 密文。
use crate::{Access, BoundCredentials, Environment};
use onlyalpha_wasm_host::{
    Error, Result,
    broker_plugin::{CheckedTrade, Environment as InstalledEnvironment},
    io::{HttpRequest, Method, Response, RouteUse, TransportResponse},
};
use rustls::{ClientConfig, pki_types::ServerName};
use std::{future::Future, io::Write, sync::Arc, time::SystemTime};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::{Instant, timeout_at},
};
use tokio_rustls::{TlsConnector, client::TlsStream};
use zeroize::Zeroizing;

const MAX_HEADER: usize = 16 * 1024;
const MAX_REQUEST: usize = 64 * 1024;
const MAX_RESPONSE: usize = 8 * 1024 * 1024;

fn error(code: &str) -> Error {
    Error::InvalidHostInput(code.into())
}

pub struct PreparedSpotOrder {
    stream: TlsStream<TcpStream>,
    request: HttpRequest,
    deadline: Instant,
}

impl PreparedSpotOrder {
    pub async fn connect(
        request: &HttpRequest,
        tls: Arc<ClientConfig>,
        deadline: Instant,
    ) -> Result<Self> {
        Self::connect_resolved(request, tls, deadline, None).await
    }
    /// DNS 可由装配方解析；握手和 Host 始终使用安装时冻结的 TLS authority。
    pub async fn connect_resolved(
        request: &HttpRequest,
        tls: Arc<ClientConfig>,
        deadline: Instant,
        address: Option<std::net::SocketAddr>,
    ) -> Result<Self> {
        let route = request.route();
        if !matches!(
            (route.purpose, request.method()),
            (RouteUse::BrokerSubmit, Method::Post) | (RouteUse::BrokerCancel, Method::Delete)
        ) || route.path != "/api/v3/order"
            || !request.body().is_empty()
            || request.query().is_empty()
            || request.query().len() > MAX_REQUEST / 2
            || route.credential.is_none()
            || !matches!(
                route.host.as_str(),
                "api.binance.com" | "testnet.binance.vision"
            )
            || route.port != 443
        {
            return Err(error("BINANCE_ORDER_ROUTE"));
        }
        let mut config = tls.as_ref().clone();
        config.enable_early_data = false;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let name =
            ServerName::try_from(route.host.clone()).map_err(|_| error("BINANCE_TLS_NAME"))?;
        let stream = timeout_at(deadline, async {
            let socket = match address {
                Some(addr) => TcpStream::connect(addr).await?,
                None => TcpStream::connect((route.host.as_str(), route.port)).await?,
            };
            let mut stream = TlsConnector::from(Arc::new(config))
                .connect(name, socket)
                .await?;
            stream.flush().await?;
            stream.get_ref().0.writable().await?;
            Ok::<_, std::io::Error>(stream)
        })
        .await
        .map_err(|_| error("BINANCE_DEADLINE"))?
        .map_err(|_| error("BINANCE_TLS_PREPARE"))?;
        if stream.get_ref().1.is_handshaking() || stream.get_ref().1.wants_write() {
            return Err(error("BINANCE_TLS_PREPARE"));
        }
        Ok(Self {
            stream,
            request: request.clone(),
            deadline,
        })
    }

    /// 凭证拥有者在授权回调中按精确的版本引用提供绑定。返回前已经发送应用记录的正字节。
    pub fn handoff<'a, F>(
        mut self,
        trade: CheckedTrade<'_>,
        resolve: F,
        timestamp_ms: u64,
        response_limit: usize,
    ) -> Result<std::pin::Pin<Box<dyn Future<Output = TransportResponse>>>>
    where
        F: FnOnce(&str) -> Result<&'a BoundCredentials>,
    {
        let request = trade.request();
        let route = request.route();
        let config = trade.configuration();
        if request != &self.request
            || route.credential.as_deref() != Some(trade.credential_version())
            || !(1..=MAX_RESPONSE).contains(&response_limit)
            || !(1..=60_000).contains(&config.recv_window_ms)
            || Instant::now() >= self.deadline
        {
            return Err(error("BINANCE_HANDOFF_BINDING"));
        }
        let auth = &route.authentication;
        if auth.query.len() != 3
            || !["timestamp", "recvWindow", "signature"]
                .iter()
                .all(|required| auth.query.iter().any(|name| name == required))
            || !matches!(&auth.headers[..], [header] if header.eq_ignore_ascii_case("X-MBX-APIKEY"))
        {
            return Err(error("BINANCE_AUTH_FIELDS"));
        }
        let credentials = resolve(trade.credential_version())?;
        let binding = &credentials.binding;
        if binding.access != Access::Trading
            || &binding.scope != trade.original().command().scope()
            || binding.uid != config.venue_account
            || binding.artifact_sha256 != trade.artifact_sha256()
            || !matches!(
                (binding.environment, config.environment, route.host.as_str()),
                (
                    Environment::SpotTestnet,
                    InstalledEnvironment::SpotTestnet,
                    "testnet.binance.vision"
                ) | (
                    Environment::Live,
                    InstalledEnvironment::Live,
                    "api.binance.com"
                )
            )
        {
            return Err(error("BINANCE_CREDENTIAL_BINDING"));
        }
        let public = request.query();
        let query = Zeroizing::new(format!(
            "{public}&recvWindow={}&timestamp={timestamp_ms}",
            config.recv_window_ms
        ));
        let signature = Zeroizing::new(
            credentials
                .keys
                .sign(query.as_bytes())
                .map_err(|_| error("BINANCE_SIGNING_ERROR"))?,
        );
        let verb = match request.method() {
            Method::Post => "POST",
            Method::Delete => "DELETE",
            _ => return Err(error("BINANCE_ORDER_ROUTE")),
        };
        let key = credentials.keys.key.as_str();
        reqwest::header::HeaderValue::from_str(key).map_err(|_| error("BINANCE_API_KEY"))?;
        let clear = Zeroizing::new(format!(
            "{verb} {}?{}&signature={} HTTP/1.1\r\nHost: {}\r\nX-MBX-APIKEY: {key}\r\nAccept: application/json\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            route.path,
            query.as_str(),
            signature.as_str(),
            route.host
        ));
        let (socket, session) = self.stream.get_mut();
        if clear.len() > MAX_REQUEST || session.wants_write() {
            return Err(error("BINANCE_TLS_RECORD"));
        }
        session.set_buffer_limit(Some(MAX_REQUEST * 2));
        session
            .writer()
            .write_all(clear.as_bytes())
            .map_err(|_| error("BINANCE_TLS_RECORD"))?;
        let mut records = Vec::new();
        while session.wants_write() {
            if session
                .write_tls(&mut records)
                .map_err(|_| error("BINANCE_TLS_RECORD"))?
                == 0
                || records.len() > MAX_REQUEST * 2
            {
                return Err(error("BINANCE_TLS_RECORD"));
            }
        }
        if Instant::now() >= self.deadline {
            return Err(error("BINANCE_DEADLINE"));
        }
        let written = socket
            .try_write(&records)
            .map_err(|_| error("BINANCE_FIRST_WRITE"))?;
        if written == 0 {
            return Err(error("BINANCE_FIRST_WRITE"));
        }
        Ok(Box::pin(async move {
            let result = timeout_at(self.deadline, async {
                self.stream
                    .get_mut()
                    .0
                    .write_all(&records[written..])
                    .await
                    .ok()?;
                read_response(self.stream, response_limit).await
            })
            .await;
            match result {
                Ok(Some(response)) => TransportResponse::Http(response),
                _ => TransportResponse::OutcomeUnknown,
            }
        }))
    }
}

// HTTP/1.1 长度与分块两种响应均有界，遇到歧义时保留已派发命令的 UNKNOWN。
async fn line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R, limit: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut *reader)
        .take(limit as u64)
        .read_until(b'\n', &mut bytes)
        .await
        .ok()?;
    bytes.ends_with(b"\r\n").then_some(bytes)
}

async fn read_response(
    stream: impl tokio::io::AsyncRead + Unpin,
    limit: usize,
) -> Option<Response> {
    let mut reader = BufReader::new(stream);
    let mut header = Vec::new();
    loop {
        let next = line(&mut reader, MAX_HEADER.checked_sub(header.len())?).await?;
        header.extend_from_slice(&next);
        if next == b"\r\n" {
            break;
        }
    }
    let mut fields = [httparse::EMPTY_HEADER; 64];
    let mut parsed = httparse::Response::new(&mut fields);
    if !parsed.parse(&header).ok()?.is_complete() || parsed.version != Some(1) {
        return None;
    }
    let status = parsed.code?;
    if !(200..=599).contains(&status) || (300..400).contains(&status) {
        return None;
    }
    let field = |name: &str| -> Option<Option<&str>> {
        let mut matching = parsed
            .headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case(name));
        let value = matching
            .next()
            .map(|h| std::str::from_utf8(h.value))
            .transpose()
            .ok()?;
        matching.next().is_none().then_some(value)
    };
    let mime = field("Content-Type")??.split(';').next()?.trim();
    if !mime.eq_ignore_ascii_case("application/json")
        || field("Content-Encoding")?.is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
    {
        return None;
    }
    let retry_after_ms = match field("Retry-After")? {
        Some(value) => Some(value.parse::<u64>().ok()?.checked_mul(1000)?),
        None => None,
    };
    let mut bytes = Vec::new();
    match (field("Content-Length")?, field("Transfer-Encoding")?) {
        (Some(size), None) if size.bytes().all(|c| c.is_ascii_digit()) => {
            let size = size.parse::<usize>().ok()?;
            if size > limit {
                return None;
            }
            bytes.resize(size, 0);
            reader.read_exact(&mut bytes).await.ok()?;
        }
        (None, Some(coding)) if coding.eq_ignore_ascii_case("chunked") => {
            let mut framing_budget = MAX_HEADER;
            loop {
                let chunk = line(&mut reader, framing_budget).await?;
                framing_budget = framing_budget.checked_sub(chunk.len())?;
                let httparse::Status::Complete((used, size)) =
                    httparse::parse_chunk_size(&chunk).ok()?
                else {
                    return None;
                };
                if used != chunk.len() {
                    return None;
                }
                if size == 0 {
                    if line(&mut reader, framing_budget).await? != b"\r\n" {
                        return None;
                    }
                    break;
                }
                let start = bytes.len();
                let end = start.checked_add(usize::try_from(size).ok()?)?;
                if end > limit {
                    return None;
                }
                bytes.resize(end, 0);
                reader.read_exact(&mut bytes[start..]).await.ok()?;
                if line(&mut reader, 2).await? != b"\r\n" {
                    return None;
                }
            }
        }
        _ => return None,
    }
    let received_at_ns = i64::try_from(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()?
            .as_nanos(),
    )
    .ok()?;
    Some(Response {
        status,
        received_at_ns,
        bytes,
        retry_after_ms,
    })
}
