// Synchronous transport for the opt-in external protocol certification and its loopback vectors.
use crate::{
    Binding, Environment,
    stream::{Socket, next_text, subscribe_frame},
};
use futures_util::SinkExt;
use onlyalpha_domain::value::OnlyCurrency;
use onlyalpha_integration_contract::source::Clock;
use reqwest::{
    Method,
    header::{HeaderValue, RETRY_AFTER},
};
use std::{
    cell::{Cell, RefCell},
    future::Future,
    time::{Duration, Instant},
};
use tokio::runtime::{Builder, Handle, Runtime};
use tokio_tungstenite::{
    Connector,
    tungstenite::{Message, protocol::WebSocketConfig},
};
#[derive(Clone)]
struct Config {
    binding: Binding,
    currencies: BTreeMap<String, OnlyCurrency>,
    recv_window_ms: u64,
    timeout_ms: u64,
    max_bytes: usize,
    max_requests: usize,
}
impl std::ops::Deref for Config {
    type Target = Binding;
    fn deref(&self) -> &Binding {
        &self.binding
    }
}
impl Config {
    fn validate(&self) -> Result<()> {
        self.binding.validate()?;
        if self.currencies.is_empty()
            || self.currencies.iter().any(|(s, c)| s != c.code())
            || !(1..=60_000).contains(&self.recv_window_ms)
            || !(1..=30_000).contains(&self.timeout_ms)
            || !(1..=8 * 1024 * 1024).contains(&self.max_bytes)
            || !(1..=4096).contains(&self.max_requests)
        {
            return Err(err("BINANCE_CONFIGURATION"));
        }
        Ok(())
    }
}
/// 一次公开操作共享截止时刻和请求次数，翻页只消费同一个预算。
struct Budget {
    until: Instant,
    calls: Cell<usize>,
}
impl Budget {
    fn new(timeout_ms: u64, calls: usize) -> Self {
        Self {
            until: Instant::now() + Duration::from_millis(timeout_ms),
            calls: Cell::new(calls),
        }
    }
    fn take(&self) -> Result<Duration> {
        let remaining = self
            .until
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| err("BINANCE_DEADLINE"))?;
        self.calls.set(
            self.calls
                .get()
                .checked_sub(1)
                .ok_or_else(|| err("BINANCE_REQUEST_BUDGET"))?,
        );
        Ok(remaining)
    }
}
struct Response {
    status: u16,
    bytes: Vec<u8>,
}
struct Native {
    client: Client,
    keys: Credentials,
    clock: Arc<dyn Clock>,
    rt: Option<Runtime>,
    tls: Arc<rustls::ClientConfig>,
    socket: RefCell<Option<Socket>>,
    rest: String,
    ws: String,
    window: u64,
    limit: usize,
    blocked_until: Cell<Option<Instant>>,
}
fn trusted_clients(trust: &Trust) -> Result<(Client, rustls::ClientConfig)> {
    resolved_clients(trust, &[])
}
impl Native {
    fn preflight(&self, b: &Budget) -> Result<()> {
        self.executor_ready(b)?;
        if self
            .blocked_until
            .get()
            .is_some_and(|until| until > Instant::now())
        {
            return Err(err("BINANCE_RATE_LIMIT"));
        }
        if b.calls.get() == 0 {
            return Err(err("BINANCE_REQUEST_BUDGET"));
        }
        self.timestamp()?;
        Ok(())
    }

    fn new(c: &Config, keys: Credentials, trust: &Trust, clock: Arc<dyn Clock>) -> Result<Self> {
        let (client, tls) = trusted_clients(trust)?;
        let (rest, ws) = match c.environment {
            Environment::SpotTestnet => (
                "https://testnet.binance.vision",
                "wss://ws-api.testnet.binance.vision/ws-api/v3",
            ),
            Environment::Live => (
                "https://api.binance.com",
                "wss://ws-api.binance.com:443/ws-api/v3",
            ),
        };
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| err("BINANCE_IO_RUNTIME"))?;
        Ok(Self {
            client,
            keys,
            clock,
            rt: Some(rt),
            tls: Arc::new(tls),
            socket: RefCell::new(None),
            rest: rest.into(),
            ws: ws.into(),
            window: c.recv_window_ms,
            limit: c.max_bytes,
            blocked_until: Cell::new(None),
        })
    }
    fn executor_ready(&self, b: &Budget) -> Result<()> {
        if Handle::try_current().is_ok() {
            return Err(err("BINANCE_SYNCHRONOUS_OWNER_REQUIRED"));
        }
        if b.until <= Instant::now() {
            return Err(err("BINANCE_DEADLINE"));
        }
        Ok(())
    }
    fn sync<T>(&self, budget: &Budget, work: impl Future<Output = Result<T>>) -> Result<T> {
        self.executor_ready(budget)?;
        self.rt
            .as_ref()
            .ok_or_else(|| err("BINANCE_IO_CLOSED"))?
            .block_on(async {
                tokio::time::timeout_at(budget.until.into(), work)
                    .await
                    .map_err(|_| err("BINANCE_DEADLINE"))?
            })
    }
    fn timestamp(&self) -> Result<u64> {
        let ns = self.clock.now_ns().map_err(|_| err("BINANCE_CLOCK"))?;
        Ok(u64::try_from(ns).map_err(|_| err("BINANCE_CLOCK"))? / 1_000_000)
    }
    async fn rest_call(
        &self,
        method: Method,
        path: &str,
        params: &BTreeMap<String, String>,
        remaining: Duration,
    ) -> Result<Response> {
        let query = signed_query(&self.keys, params, self.timestamp()?, self.window)?;
        let mut key =
            HeaderValue::from_str(self.keys.key.as_str()).map_err(|_| err("BINANCE_API_KEY"))?;
        key.set_sensitive(true);
        let mut url = reqwest::Url::parse(&self.rest).map_err(|_| err("BINANCE_ENDPOINT"))?;
        url.set_path(path);
        url.set_query(Some(query.as_str()));
        let response = self
            .client
            .request(method, url)
            .header("X-MBX-APIKEY", key)
            .header("accept", "application/json")
            .timeout(remaining)
            .send()
            .await
            .map_err(|_| err("BINANCE_HTTP_UNCERTAIN"))?;
        let status = response.status().as_u16();
        let retry_after_ms = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|x| x.to_str().ok())
            .and_then(|x| x.parse::<u64>().ok())
            .and_then(|s| s.checked_mul(1000));
        if matches!(status, 418 | 429) {
            let until =
                retry_after_ms.and_then(|n| Instant::now().checked_add(Duration::from_millis(n)));
            self.blocked_until.set(until);
        }
        let bytes = response_bytes(response, self.limit).await?;
        Ok(Response { status, bytes })
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        self.socket.get_mut().take();
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}
impl Native {
    fn request(
        &self,
        m: &str,
        path: &str,
        p: &BTreeMap<String, String>,
        budget: &Budget,
    ) -> Result<Response> {
        self.preflight(budget)?;
        let method = match (m, path) {
            (
                "GET",
                "/api/v3/account" | "/api/v3/openOrders" | "/api/v3/order" | "/api/v3/myTrades",
            ) => Method::GET,
            ("POST", "/api/v3/order") => Method::POST,
            ("DELETE", "/api/v3/order") => Method::DELETE,
            _ => return Err(err("BINANCE_ENDPOINT")),
        };
        let remaining = budget.take()?;
        self.sync(budget, self.rest_call(method, path, p, remaining))
    }
    fn subscribe(&self, id: &str, b: &Budget) -> Result<Vec<u8>> {
        b.take()?;
        self.open_socket(id, b)
    }
    fn next(&self, b: &Budget) -> Result<Vec<u8>> {
        b.take()?;
        self.read_socket(b)
    }
    fn close(&self) {
        self.socket.borrow_mut().take();
    }
}

impl Native {
    fn open_socket(&self, id: &str, budget: &Budget) -> Result<Vec<u8>> {
        self.socket.borrow_mut().take();
        let (socket, reply) = self.sync(budget, async {
            let config = WebSocketConfig::default()
                .read_buffer_size(16 * 1024)
                .write_buffer_size(16 * 1024)
                .max_write_buffer_size(self.limit + 16 * 1024)
                .max_message_size(Some(self.limit))
                .max_frame_size(Some(self.limit));
            let (mut socket, _) = tokio_tungstenite::connect_async_tls_with_config(
                self.ws.as_str(),
                Some(config),
                true,
                Some(Connector::Rustls(Arc::clone(&self.tls))),
            )
            .await
            .map_err(|_| err("BINANCE_WS_CONNECT"))?;
            let request = subscribe_frame(&self.keys, id, self.timestamp()?, self.window)?;
            socket
                .send(Message::Text(request.as_str().into()))
                .await
                .map_err(|_| err("BINANCE_WS_SEND"))?;
            let reply = next_text(&mut socket).await?;
            Ok((socket, reply))
        })?;
        self.socket.replace(Some(socket));
        Ok(reply)
    }
    fn read_socket(&self, b: &Budget) -> Result<Vec<u8>> {
        let mut socket = self
            .socket
            .borrow_mut()
            .take()
            .ok_or_else(|| err("BINANCE_WS_DISCONNECTED"))?;
        let raw = self.sync(b, next_text(&mut socket))?;
        self.socket.replace(Some(socket));
        Ok(raw)
    }
}
