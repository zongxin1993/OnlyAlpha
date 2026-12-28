//! 从已冻结的请求构造真实 HTTPS/WSS 运输，凭证始终留在宿主。
use crate::{
    Access, BoundCredentials,
    component::{self, SpotBinding, hosts},
    prepared_transport::PreparedSpotOrder,
    private_http, stream,
};
use futures_util::SinkExt;
use onlyalpha_wasm_host::{
    Error, Result,
    broker_plugin::{
        ActiveSubscription, BrokerAccess, BrokerSubscriptionTransport, CheckedTrade, Configuration,
        RuntimeKind, StreamAttachment, TradingTransport,
    },
    io::{
        ExplicitTlsRoots, FrameKind, HttpRequest, IoClock, Method, Receipt, Response, Route,
        RouteUse, StreamFrame, TransportDriver, TransportRequest, TransportResponse,
    },
};
use std::{
    cell::RefCell, collections::BTreeMap, future::Future, net::SocketAddr, pin::Pin, rc::Rc,
    sync::Arc, time::Duration,
};
use tokio::{net::TcpStream, time::Instant};
use tokio_tungstenite::{
    Connector,
    tungstenite::{Message, protocol::WebSocketConfig},
};

type Reply = Pin<Box<dyn Future<Output = TransportResponse>>>;
fn record_cooldown(blocked: &RefCell<Option<Instant>>, status: u16, retry_after_ms: Option<u64>) {
    if matches!(status, 418 | 429)
        && let Some(until) =
            retry_after_ms.and_then(|n| Instant::now().checked_add(Duration::from_millis(n)))
    {
        let mut previous = blocked.borrow_mut();
        *previous = Some(previous.map_or(until, |old| old.max(until)));
    }
}
fn denied() -> Error {
    Error::InvalidHostInput("BINANCE_TRANSPORT_BINDING".into())
}
struct Active {
    binding: String,
    guest: u32,
    sub: ActiveSubscription,
}
struct Stream {
    handle: u64,
    socket: stream::Socket,
}
/// 独立的 REST 与 WS 解析结果只选择 TCP 对端；TLS 仍校验冻结域名。
#[derive(Clone, Copy, Default)]
pub struct Addresses {
    pub rest: Option<SocketAddr>,
    pub websocket: Option<SocketAddr>,
}
pub struct SpotTransport<C, F> {
    client: reqwest::Client,
    tls: Arc<rustls::ClientConfig>,
    clock: Arc<C>,
    resolve: F,
    config: Configuration,
    artifact: String,
    access: BrokerAccess,
    credential: String,
    routes: BTreeMap<String, Route>,
    addresses: Addresses,
    socket: Rc<RefCell<Option<Stream>>>,
    next_handle: u64,
    active: Option<Active>,
    blocked_until: Rc<RefCell<Option<Instant>>>,
}
impl<C: IoClock + 'static, F: Fn(&str) -> Result<Arc<BoundCredentials>>> SpotTransport<C, F> {
    pub fn new(
        SpotBinding {
            config,
            access,
            credential_version: credential,
        }: SpotBinding<'_>,
        artifact: &str,
        trust: &ExplicitTlsRoots,
        clock: Arc<C>,
        resolve: F,
        addresses: Addresses,
    ) -> Result<Self> {
        if !onlyalpha_wasm_host::is_valid_sha256_hex(artifact) || credential.is_empty() {
            return Err(denied());
        }
        let (rest, _) = hosts(config.environment);
        let override_rest = addresses
            .rest
            .map(|addr| (rest, addr))
            .into_iter()
            .collect::<Vec<_>>();
        let (client, tls) = private_http::resolved_clients(trust, &override_rest)
            .map_err(|e| Error::InvalidHostInput(e.to_string()))?;
        let routes = component::routes(config.environment, credential, access)?
            .into_iter()
            .map(|r| (r.key.clone(), r))
            .collect();
        Ok(Self {
            client,
            tls: Arc::new(tls),
            clock,
            resolve,
            config,
            artifact: artifact.into(),
            access,
            credential: credential.into(),
            routes,
            addresses,
            socket: Default::default(),
            next_handle: 0,
            active: None,
            blocked_until: Default::default(),
        })
    }
    fn remaining(&self, deadline: u64) -> Result<Duration> {
        deadline
            .checked_sub(self.clock.monotonic_ns())
            .filter(|n| *n > 0)
            .map(Duration::from_nanos)
            .ok_or_else(denied)
    }
    fn cooling_down(&self) -> bool {
        self.blocked_until
            .borrow()
            .is_some_and(|until| until > Instant::now())
    }
    fn timestamp(&self) -> Result<u64> {
        u64::try_from(self.clock.received_at_ns())
            .map(|n| n / 1_000_000)
            .map_err(|_| denied())
    }
    fn keys(&self) -> Result<Arc<BoundCredentials>> {
        let keys = (self.resolve)(&self.credential)?;
        let scope = &self.config.scope;
        let kind = match scope.runtime_kind {
            RuntimeKind::Live => "LIVE",
            RuntimeKind::Sim => "SIM",
            RuntimeKind::Backtest => "BACKTEST",
        };
        let expected = serde_json::json!({"account":scope.account,"engine":scope.engine,"runtime":scope.runtime,"gateway":scope.gateway,"generation":scope.generation,"runtime_kind":kind});
        if keys.binding.scope.record() != expected
            || keys.binding.artifact_sha256 != self.artifact
            || keys.binding.uid != self.config.venue_account
            || !matches!(
                (self.config.environment, keys.binding.environment),
                (
                    onlyalpha_wasm_host::broker_plugin::Environment::Live,
                    crate::Environment::Live
                ) | (
                    onlyalpha_wasm_host::broker_plugin::Environment::SpotTestnet,
                    crate::Environment::SpotTestnet
                )
            )
            || (self.access == BrokerAccess::Trading && keys.binding.access != Access::Trading)
        {
            return Err(denied());
        }
        Ok(keys)
    }
    fn http(&self, req: &HttpRequest, remaining: Duration, limit: usize) -> Result<Reply> {
        let r = req.route();
        if self.routes.get(&r.key) != Some(r)
            || !matches!(r.purpose, RouteUse::BrokerRead | RouteUse::BrokerReconcile)
            || req.method() != Method::Get
            || !req.body().is_empty()
        {
            return Err(denied());
        }
        if matches!(r.key.as_str(), "spot-order" | "recovery-order") {
            let params = req.parameters();
            if params.len() != 2
                || !params.iter().any(|(key, _)| key == "symbol")
                || !params
                    .iter()
                    .any(|(key, _)| matches!(key.as_str(), "orderId" | "origClientOrderId"))
            {
                return Err(denied());
            }
        }
        if self.cooling_down() {
            return Err(Error::InvalidHostInput("BINANCE_RATE_LIMIT".into()));
        }
        let mut url =
            reqwest::Url::parse(&format!("https://{}{}", r.host, r.path)).map_err(|_| denied())?;
        let mut headers = reqwest::header::HeaderMap::new();
        if r.credential.is_some() {
            let keys = self.keys()?;
            let params = req.parameters().iter().cloned().collect();
            let query = private_http::signed_query(
                &keys.keys,
                &params,
                self.timestamp()?,
                self.config.recv_window_ms,
            )
            .map_err(|_| denied())?;
            url.set_query(Some(query.as_str()));
            let mut key = reqwest::header::HeaderValue::from_str(keys.keys.key.as_str())
                .map_err(|_| denied())?;
            key.set_sensitive(true);
            headers.insert("X-MBX-APIKEY", key);
        } else if !req.query().is_empty() {
            return Err(denied());
        }
        let request = self
            .client
            .get(url)
            .headers(headers)
            .header("accept", "application/json")
            .timeout(remaining);
        let clock = self.clock.clone();
        let blocked = self.blocked_until.clone();
        Ok(Box::pin(async move {
            let response = match request.send().await {
                Ok(r) => r,
                Err(e) if e.is_timeout() => return TransportResponse::TimedOut,
                Err(_) => return TransportResponse::Unavailable,
            };
            let status = response.status().as_u16();
            let retry_after_ms = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|n| n.checked_mul(1000));
            record_cooldown(&blocked, status, retry_after_ms);
            match private_http::response_bytes(response, limit).await {
                Ok(bytes) => TransportResponse::Http(Response {
                    status,
                    received_at_ns: clock.received_at_ns(),
                    retry_after_ms,
                    bytes,
                }),
                Err(_) => TransportResponse::Unavailable,
            }
        }))
    }
}
impl<C: IoClock + 'static, F: Fn(&str) -> Result<Arc<BoundCredentials>>> TransportDriver
    for SpotTransport<C, F>
{
    type Response = Reply;
    fn start_read(
        &mut self,
        request: &TransportRequest,
        deadline: u64,
        limit: usize,
    ) -> Result<Reply> {
        let remaining = self.remaining(deadline)?;
        if limit == 0 || limit > self.config.max_response_bytes as usize {
            return Err(denied());
        }
        match request {
            TransportRequest::Http(req) => self.http(req, remaining, limit),
            TransportRequest::Open { route, subscribe } => {
                if self.routes.get(&route.key) != Some(route)
                    || route.key != "spot-user-stream"
                    || subscribe != component::SUBSCRIBE
                {
                    return Err(denied());
                }
                let keys = self.keys()?;
                let window = self.config.recv_window_ms;
                let clock = self.clock.clone();
                let peer = self.addresses.websocket;
                let name = route.host.clone();
                let uri = format!("wss://{}{}", route.host, route.path);
                let tls = self.tls.clone();
                self.active = None;
                self.socket.borrow_mut().take();
                let slot = self.socket.clone();
                self.next_handle = self.next_handle.checked_add(1).ok_or_else(denied)?;
                let handle = self.next_handle;
                Ok(Box::pin(async move {
                    let open = async {
                        let socket = match peer {
                            Some(a) => TcpStream::connect(a).await,
                            None => TcpStream::connect((name.as_str(), 443)).await,
                        }
                        .ok()?;
                        let limits = WebSocketConfig::default()
                            .read_buffer_size(16 * 1024)
                            .write_buffer_size(16 * 1024)
                            .max_write_buffer_size(limit + 16 * 1024)
                            .max_message_size(Some(limit))
                            .max_frame_size(Some(limit));
                        let (mut ws, _) = tokio_tungstenite::client_async_tls_with_config(
                            uri,
                            socket,
                            Some(limits),
                            Some(Connector::Rustls(tls)),
                        )
                        .await
                        .ok()?;
                        let now = u64::try_from(clock.received_at_ns()).ok()? / 1_000_000;
                        let frame =
                            stream::subscribe_frame(&keys.keys, "spot-user-stream", now, window)
                                .ok()?;
                        ws.send(Message::Text(frame.as_str().into())).await.ok()?;
                        slot.borrow_mut().replace(Stream { handle, socket: ws });
                        Some(TransportResponse::Opened(handle))
                    };
                    tokio::time::timeout(remaining, open)
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or(TransportResponse::Unavailable)
                }))
            }
            TransportRequest::Receive { stream: handle } => {
                if self.socket.borrow().as_ref().map(|s| s.handle) != Some(*handle) {
                    return Err(denied());
                }
                let mut s = self.socket.borrow_mut().take().ok_or_else(denied)?;
                let slot = self.socket.clone();
                let clock = self.clock.clone();
                Ok(Box::pin(async move {
                    match tokio::time::timeout(remaining, stream::next_text(&mut s.socket)).await {
                        Ok(Ok(bytes)) if bytes.len() <= limit => {
                            let received_at_ns = clock.received_at_ns();
                            slot.borrow_mut().replace(s);
                            TransportResponse::Message(StreamFrame {
                                kind: FrameKind::Text,
                                received_at_ns,
                                bytes,
                            })
                        }
                        Err(_) => TransportResponse::TimedOut,
                        _ => TransportResponse::Ended,
                    }
                }))
            }
            _ => Err(denied()),
        }
    }
    fn release_stream(&mut self, handle: u64) {
        if self
            .socket
            .borrow()
            .as_ref()
            .is_some_and(|s| s.handle == handle)
        {
            self.socket.borrow_mut().take();
            self.active = None;
        }
    }
}
impl<C: IoClock + 'static, F: Fn(&str) -> Result<Arc<BoundCredentials>>> BrokerSubscriptionTransport
    for SpotTransport<C, F>
{
    fn with_active<T>(
        &mut self,
        binding: &str,
        expected: &ActiveSubscription,
        action: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let active = self.active.as_ref().ok_or_else(denied)?;
        if active.binding != binding || &active.sub != expected || self.socket.borrow().is_none() {
            return Err(denied());
        }
        action(self)
    }
    fn attach(&mut self, expected: &ActiveSubscription) -> Result<StreamAttachment> {
        let active = self.active.as_ref().ok_or_else(denied)?;
        if &active.sub != expected {
            return Err(denied());
        }
        Ok(StreamAttachment {
            guest_id: active.guest,
            handle: self.socket.borrow().as_ref().ok_or_else(denied)?.handle,
            route: "spot-user-stream".into(),
        })
    }
    fn subscription_candidate(
        &mut self,
        _: &str,
        handle: u64,
        _: u32,
        request: &str,
        receipt: &Receipt,
        frame: &StreamFrame,
    ) -> Result<ActiveSubscription> {
        if receipt.sequence == 0
            || self.socket.borrow().as_ref().map(|s| s.handle) != Some(handle)
            || !matches!(frame.kind, FrameKind::Text)
        {
            return Err(denied());
        }
        let id = crate::normalize::subscription_id(
            "spot-user-stream",
            &crate::wire_response::wire_json(&frame.bytes).map_err(|_| denied())?,
        )
        .map_err(|_| denied())?;
        Ok(ActiveSubscription {
            request: request.into(),
            subscription: id,
            epoch: receipt.sequence,
            evidence: receipt.clone(),
        })
    }
    fn retain_subscription(
        &mut self,
        binding: &str,
        handle: u64,
        guest: u32,
        sub: &ActiveSubscription,
    ) -> Result<()> {
        if self.socket.borrow().as_ref().map(|s| s.handle) != Some(handle) || self.active.is_some()
        {
            return Err(denied());
        }
        self.active = Some(Active {
            binding: binding.into(),
            guest,
            sub: sub.clone(),
        });
        Ok(())
    }
}
impl<C: IoClock + 'static, F: Fn(&str) -> Result<Arc<BoundCredentials>>> TradingTransport
    for SpotTransport<C, F>
{
    type Prepared = PreparedSpotOrder;
    type Preparing = Pin<Box<dyn Future<Output = Result<PreparedSpotOrder>>>>;
    fn prepare_trade(
        &mut self,
        request: &HttpRequest,
        deadline: u64,
        _: usize,
    ) -> Result<Self::Preparing> {
        if self.access != BrokerAccess::Trading
            || self.routes.get(&request.route().key) != Some(request.route())
            || self.cooling_down()
        {
            return Err(denied());
        }
        self.timestamp()?;
        let until = Instant::now() + self.remaining(deadline)?;
        let req = request.clone();
        let tls = self.tls.clone();
        let peer = self.addresses.rest;
        Ok(Box::pin(async move {
            PreparedSpotOrder::connect_resolved(&req, tls, until, peer).await
        }))
    }
    fn handoff(
        &mut self,
        trade: CheckedTrade<'_>,
        prepared: Self::Prepared,
        deadline: u64,
        limit: usize,
    ) -> Result<Reply> {
        if trade.credential_version() != self.credential || self.cooling_down() {
            return Err(denied());
        }
        self.remaining(deadline)?;
        let keys = self.keys()?;
        let now = self.timestamp()?;
        let response = prepared.handoff(trade, |_| Ok(keys.as_ref()), now, limit)?;
        let blocked = self.blocked_until.clone();
        Ok(Box::pin(async move {
            let result = response.await;
            if let TransportResponse::Http(reply) = &result {
                record_cooldown(&blocked, reply.status, reply.retry_after_ms);
            }
            result
        }))
    }
}
