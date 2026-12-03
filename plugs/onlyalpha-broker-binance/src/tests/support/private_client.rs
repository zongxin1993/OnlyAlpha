// Synchronous transport for local TLS fixtures.
use crate::stream::{Socket, next_text, subscribe_frame};
use futures_util::SinkExt;
use reqwest::header::{HeaderValue, RETRY_AFTER};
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
struct LoopbackClient {
    client: Client,
    keys: Credentials,
    timestamp_ms: u64,
    rt: Option<Runtime>,
    tls: Arc<rustls::ClientConfig>,
    socket: RefCell<Option<Socket>>,
    rest: String,
    ws: String,
    window: u64,
    limit: usize,
    blocked_until: Cell<Option<Instant>>,
}
impl LoopbackClient {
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
        Ok(())
    }

    fn new(keys: Credentials, trust: &ExplicitTlsRoots, address: &str) -> Result<Self> {
        let (client, tls) = resolved_clients(trust, &[])?;
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| err("BINANCE_IO_RUNTIME"))?;
        Ok(Self {
            client,
            keys,
            timestamp_ms: 1000,
            rt: Some(rt),
            tls: Arc::new(tls),
            socket: RefCell::new(None),
            rest: format!("https://{address}"),
            ws: format!("wss://{address}/ws-api/v3"),
            window: 5000,
            limit: 4096,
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
    async fn rest_call(
        &self,
        path: &str,
        params: &BTreeMap<String, String>,
        remaining: Duration,
    ) -> Result<Vec<u8>> {
        let query = signed_query(&self.keys, params, self.timestamp_ms, self.window)?;
        let mut key =
            HeaderValue::from_str(self.keys.key.as_str()).map_err(|_| err("BINANCE_API_KEY"))?;
        key.set_sensitive(true);
        let mut url = reqwest::Url::parse(&self.rest).map_err(|_| err("BINANCE_ENDPOINT"))?;
        url.set_path(path);
        url.set_query(Some(query.as_str()));
        let response = self
            .client
            .get(url)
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
        response_bytes(response, self.limit).await
    }
}
impl Drop for LoopbackClient {
    fn drop(&mut self) {
        self.socket.get_mut().take();
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}
impl LoopbackClient {
    fn request(
        &self,
        path: &str,
        p: &BTreeMap<String, String>,
        budget: &Budget,
    ) -> Result<Vec<u8>> {
        self.preflight(budget)?;
        let remaining = budget.take()?;
        self.sync(budget, self.rest_call(path, p, remaining))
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

impl LoopbackClient {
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
            let request = subscribe_frame(&self.keys, id, self.timestamp_ms, self.window)?;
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
