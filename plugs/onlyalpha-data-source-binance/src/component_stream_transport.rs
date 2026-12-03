//! 冻结 WSS 订阅、TLS 和可取消的逐帧读取。
use super::{PublicHttpDriver, TransportClock};
use futures_util::{SinkExt, StreamExt};
use onlyalpha_wasm_host::io::ExplicitTlsRoots;
use onlyalpha_wasm_host::{
    Error, Result,
    io::{
        FrameKind, IoClock, RouteProtocol, RouteUse, StreamFrame, TransportDriver,
        TransportRequest, TransportResponse,
    },
};
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
type Reply = Pin<Box<dyn Future<Output = TransportResponse> + Send>>;
/// 只使用经配置允许的 HTTP 与 WSS 地址；每次 pull 至多取得一帧。
pub struct PublicTransport {
    http: PublicHttpDriver,
    tls: Arc<rustls::ClientConfig>,
    host: String,
    port: u16,
    frame_limit: usize,
    address: Option<std::net::SocketAddr>,
    next: u64,
    sockets: Arc<Mutex<BTreeMap<u64, Socket>>>,
}
impl PublicTransport {
    pub fn new(
        http: PublicHttpDriver,
        config: &onlyalpha_wasm_host::source_plugin::types::BinanceSpotConfig,
        trust: &ExplicitTlsRoots,
    ) -> Result<Self> {
        Self::with_address(http, config, trust, None)
    }
    pub fn with_address(
        http: PublicHttpDriver,
        config: &onlyalpha_wasm_host::source_plugin::types::BinanceSpotConfig,
        trust: &ExplicitTlsRoots,
        address: Option<std::net::SocketAddr>,
    ) -> Result<Self> {
        let rest_host = crate::wire::spot_host(&config.environment, &config.endpoint_profile)
            .ok_or_else(invalid)?;
        if http.rest.rest_base().strip_prefix("https://") != Some(rest_host)
            || config.max_message_bytes == 0
        {
            return Err(invalid());
        }
        let (host, port) = match (
            config.environment.as_str(),
            config.endpoint_profile.as_str(),
        ) {
            ("GLOBAL", "PUBLIC_MARKET_DATA") => ("data-stream.binance.vision", 443),
            ("GLOBAL", _) => ("stream.binance.com", 9443),
            ("US", "DEFAULT") => ("stream.binance.us", 9443),
            ("SPOT_TESTNET", "DEFAULT" | "GCP") => ("stream.testnet.binance.vision", 443),
            _ => return Err(invalid()),
        };
        let tls = crate::spot_rest::public_tls(trust).map_err(|_| invalid())?;
        Ok(Self {
            http,
            tls: Arc::new(tls),
            host: host.into(),
            port,
            frame_limit: (config.max_message_bytes as usize).min(1024 * 1024),
            next: 0,
            address,
            sockets: Default::default(),
        })
    }
}
fn invalid() -> Error {
    Error::InvalidHostInput("BINANCE_WSS_ROUTE".into())
}
impl TransportDriver for PublicTransport {
    type Response = Reply;
    fn start_read(
        &mut self,
        request: &TransportRequest,
        deadline: u64,
        limit: usize,
    ) -> Result<Reply> {
        if matches!(request, TransportRequest::Http(_)) {
            return self.http.start_read(request, deadline, limit);
        }
        let clock: TransportClock = self.http.clock;
        let end = clock
            .0
            .checked_add(Duration::from_nanos(deadline))
            .ok_or_else(invalid)?;
        let sockets = self.sockets.clone();
        match request {
            TransportRequest::Open { route, subscribe } => {
                if route.purpose != RouteUse::SourceRead
                    || route.path != "/ws"
                    || route.host != self.host
                    || route.port != self.port
                    || route.credential.is_some()
                    || !route.authentication.query.is_empty()
                    || !route.authentication.headers.is_empty()
                    || !matches!(&route.protocol,RouteProtocol::Wss{subscribe:s,control:None} if s==subscribe)
                {
                    return Err(invalid());
                }
                let payload = String::from_utf8(subscribe.clone()).map_err(|_| invalid())?;
                let id = self.next.checked_add(1).ok_or_else(invalid)?;
                self.next = id;
                let uri = format!("wss://{}:{}/ws", route.host, route.port);
                let tls = self.tls.clone();
                let host = self.host.clone();
                let port = self.port;
                let address = self.address;
                let cap = limit.min(self.frame_limit);
                if cap == 0 {
                    return Err(invalid());
                }
                let config = WebSocketConfig::default()
                    .max_message_size(Some(cap))
                    .max_frame_size(Some(cap));
                Ok(Box::pin(async move {
                    let f = async {
                        let tcp = match address {
                            Some(peer) => tokio::net::TcpStream::connect(peer).await,
                            None => tokio::net::TcpStream::connect((host.as_str(), port)).await,
                        }
                        .ok()?;
                        tcp.set_nodelay(true).ok()?;
                        let (mut socket, _) = tokio_tungstenite::client_async_tls_with_config(
                            uri,
                            tcp,
                            Some(config),
                            Some(Connector::Rustls(tls)),
                        )
                        .await
                        .ok()?;
                        socket.send(Message::Text(payload.into())).await.ok()?;
                        sockets.lock().ok()?.insert(id, socket);
                        Some(TransportResponse::Opened(id))
                    };
                    match tokio::time::timeout_at(end.into(), f).await {
                        Ok(Some(r)) => r,
                        Ok(None) => TransportResponse::Unavailable,
                        Err(_) => TransportResponse::TimedOut,
                    }
                }))
            }
            TransportRequest::Receive { stream } => {
                let id = *stream;
                let mut socket = sockets
                    .lock()
                    .map_err(|_| invalid())?
                    .remove(&id)
                    .ok_or_else(invalid)?;
                Ok(Box::pin(async move {
                    let future = async {
                        loop {
                            let (kind, bytes) = match socket.next().await {
                                Some(Ok(Message::Text(t))) => {
                                    (FrameKind::Text, t.as_bytes().to_vec())
                                }
                                Some(Ok(Message::Binary(b))) => (FrameKind::Binary, b.to_vec()),
                                Some(Ok(Message::Ping(_))) => {
                                    if socket.flush().await.is_err() {
                                        return TransportResponse::Unavailable;
                                    }
                                    continue;
                                }
                                Some(Ok(Message::Pong(_))) => continue,
                                Some(Ok(Message::Close(_))) | None => {
                                    return TransportResponse::Ended;
                                }
                                _ => return TransportResponse::Unavailable,
                            };
                            let received = clock.received_at_ns();
                            if bytes.len() > limit || received <= 0 {
                                return TransportResponse::Unavailable;
                            }
                            let Ok(mut map) = sockets.lock() else {
                                return TransportResponse::Unavailable;
                            };
                            map.insert(id, socket);
                            return TransportResponse::Message(StreamFrame {
                                kind,
                                received_at_ns: received,
                                bytes,
                            });
                        }
                    };
                    tokio::time::timeout_at(end.into(), future)
                        .await
                        .unwrap_or(TransportResponse::TimedOut)
                }))
            }
            TransportRequest::Close { stream } => {
                let mut socket = sockets
                    .lock()
                    .map_err(|_| invalid())?
                    .remove(stream)
                    .ok_or_else(invalid)?;
                Ok(Box::pin(async move {
                    match tokio::time::timeout_at(end.into(), socket.close(None)).await {
                        Ok(Ok(())) => TransportResponse::Closed,
                        Ok(Err(_)) => TransportResponse::Unavailable,
                        Err(_) => TransportResponse::TimedOut,
                    }
                }))
            }
            _ => Err(invalid()),
        }
    }
    fn release_stream(&mut self, id: u64) {
        if let Ok(mut s) = self.sockets.lock() {
            s.remove(&id);
        }
    }
}
