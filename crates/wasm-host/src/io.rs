//! Host-side scheduling and transport for the effects proposed by a Provider component.

use crate::provider::broker::onlyalpha::provider::authority as wit;
use crate::{Error, Result};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::{Future, poll_fn},
    pin::pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};
use wasmtime::component::{ComponentType, Lift, Lower};

#[cfg(test)]
#[path = "tests/provider_io_tests.rs"]
mod tests;

pub use wit::{FrameKind, Method, Receipt, Response, StreamFrame};

/// Bounded PEM trust input supplied by the installer. The transport parses and validates it.
#[derive(Clone)]
pub struct ExplicitTlsRoots(Arc<[Vec<u8>]>);

impl ExplicitTlsRoots {
    pub fn new(bundles: Vec<Vec<u8>>) -> Result<Self> {
        if bundles.is_empty()
            || bundles.len() > 64
            || bundles
                .iter()
                .any(|pem| pem.is_empty() || pem.len() > 1024 * 1024)
        {
            return Err(denied("WASM_IO_TLS_ROOTS_INVALID"));
        }
        Ok(Self(bundles.into()))
    }

    pub fn bundles(&self) -> &[Vec<u8>] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RouteUse {
    SourceRead,
    BrokerRead,
    BrokerSubmit,
    BrokerCancel,
    BrokerReconcile,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RouteProtocol {
    Https {
        method: Method,
        query_keys: Vec<String>,
    },
    Wss {
        subscribe: Vec<u8>,
        control: Option<Vec<u8>>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Route {
    pub key: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub purpose: RouteUse,
    pub protocol: RouteProtocol,
    /// A versioned credential reference. The driver resolves it without exposing secret bytes.
    pub credential: Option<String>,
    /// The driver may add only these host-controlled query parameters and headers.
    pub authentication: AuthenticationFields,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AuthenticationFields {
    pub query: Vec<String>,
    pub headers: Vec<String>,
}

#[derive(Clone)]
pub struct Routes(BTreeMap<String, Route>);

impl Routes {
    pub fn new(routes: impl IntoIterator<Item = Route>) -> Result<Self> {
        let mut entries = BTreeMap::new();
        for route in routes {
            let field = |name: &str| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            };
            let mut reserved = BTreeSet::new();
            let authentication_valid = route
                .authentication
                .query
                .iter()
                .all(|key| field(key) && reserved.insert(key.to_ascii_lowercase()))
                && !matches!(&route.protocol, RouteProtocol::Https { query_keys, .. } if query_keys.iter().any(|key| reserved.contains(&key.to_ascii_lowercase())))
                && {
                    reserved.clear();
                    route
                        .authentication
                        .headers
                        .iter()
                        .all(|name| field(name) && reserved.insert(name.to_ascii_lowercase()))
                }
                && (route.credential.is_some()
                    || (route.authentication.headers.is_empty()
                        && route.authentication.query.is_empty()));
            if route.key.is_empty()
                || !authentication_valid
                || !route
                    .key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
                || route.host.is_empty()
                || !route
                    .host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
                || route.port == 0
                || !route.path.starts_with('/')
                || !route
                    .path
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
                || route.path.contains("//")
                || route
                    .path
                    .split('/')
                    .any(|segment| matches!(segment, "." | ".."))
                || (matches!(
                    route.purpose,
                    RouteUse::BrokerSubmit | RouteUse::BrokerCancel
                ) && !matches!(route.protocol, RouteProtocol::Https { .. }))
            {
                return Err(denied("WASM_IO_ROUTE_INVALID"));
            }
            if entries.insert(route.key.clone(), route).is_some() {
                return Err(denied("WASM_IO_ROUTE_DUPLICATE"));
            }
        }
        Ok(Self(entries))
    }

    pub(crate) fn route(&self, key: &str, purpose: RouteUse) -> Result<&Route> {
        self.0
            .get(key)
            .filter(|route| route.purpose == purpose)
            .ok_or_else(|| denied("WASM_IO_ROUTE_DENIED"))
    }

    pub(crate) fn unique_http_route(&self, purpose: RouteUse, method: Method) -> Option<&str> {
        let mut routes = self.0.values().filter(|route| {
            route.purpose == purpose
                && matches!(&route.protocol, RouteProtocol::Https { method: actual, .. } if *actual == method)
        });
        let route = routes.next()?;
        routes.next().is_none().then_some(route.key.as_str())
    }

    pub(crate) fn fingerprint(&self) -> String {
        let routes = self.0.values().map(|route| {
            let purpose = match route.purpose {
                RouteUse::SourceRead => "source-read", RouteUse::BrokerRead => "broker-read",
                RouteUse::BrokerSubmit => "broker-submit", RouteUse::BrokerCancel => "broker-cancel",
                RouteUse::BrokerReconcile => "broker-reconcile",
            };
            let transport = match &route.protocol {
                RouteProtocol::Https { method, query_keys } => serde_json::json!({ "https": {
                    "method": match method { Method::Get => "get", Method::Post => "post", Method::Put => "put", Method::Delete => "delete" },
                    "query-keys": query_keys,
                } }),
                RouteProtocol::Wss { subscribe, control } => serde_json::json!({ "wss": {
                    "subscribe": crate::sha256_hex(subscribe), "control": control.as_ref().map(|frame| crate::sha256_hex(frame)),
                } }),
            };
            serde_json::json!({"key": route.key, "host": route.host, "port": route.port, "path": route.path,
                    "purpose": purpose, "transport": transport, "credential-version": route.credential,
                    "authentication-query": route.authentication.query, "authentication-headers": route.authentication.headers})
        }).collect::<Vec<_>>();
        crate::sha256_hex(&onlyalpha_json::compact_bytes(&serde_json::Value::Array(
            routes,
        )))
    }
}

/// Exact, encoded public HTTP request. The driver may only append approved credential material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    route: Route,
    method: Method,
    query: String,
    parameters: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpRequest {
    pub(crate) fn from_route(
        route: &Route,
        request: wit::HttpRequest,
        limit: usize,
    ) -> Result<Self> {
        let RouteProtocol::Https { method, query_keys } = &route.protocol else {
            return Err(denied("WASM_IO_ROUTE_PROTOCOL"));
        };
        if *method != request.method || request.body.len() > limit {
            return Err(denied("WASM_IO_REQUEST_DENIED"));
        }
        let mut keys = BTreeSet::new();
        let mut query = String::new();
        for (key, value) in &request.query {
            if !query_keys.contains(key) || !keys.insert(key) {
                return Err(denied("WASM_IO_QUERY_DENIED"));
            }
            if !query.is_empty() {
                query.push('&')
            }
            encode(key, &mut query);
            query.push('=');
            encode(value, &mut query);
            if query.len() > limit - request.body.len() {
                return Err(denied("WASM_IO_REQUEST_LIMIT"));
            }
        }
        Ok(HttpRequest {
            route: route.clone(),
            method: *method,
            query,
            parameters: request.query,
            body: request.body,
        })
    }
    pub fn route(&self) -> &Route {
        &self.route
    }
    pub fn method(&self) -> Method {
        self.method
    }
    pub fn query(&self) -> &str {
        &self.query
    }
    pub fn parameters(&self) -> &[(String, String)] {
        &self.parameters
    }
    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

/// The immutable public request as received by an independent protocol verifier.
#[derive(Clone, PartialEq, Eq, ComponentType, Lift, Lower)]
#[component(record)]
pub(crate) struct WireRequest {
    method: Method,
    route: String,
    host: String,
    port: u16,
    path: String,
    query: String,
    body: Vec<u8>,
}

impl From<&HttpRequest> for WireRequest {
    fn from(request: &HttpRequest) -> Self {
        Self {
            method: request.method,
            route: request.route.key.clone(),
            host: request.route.host.clone(),
            port: request.route.port,
            path: request.route.path.clone(),
            query: request.query.clone(),
            body: request.body.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportRequest {
    Http(HttpRequest),
    Open { route: Route, subscribe: Vec<u8> },
    Receive { stream: u64 },
    Send { stream: u64, bytes: Vec<u8> },
    Close { stream: u64 },
}

pub enum TransportResponse {
    Http(Response),
    Opened(u64),
    Message(StreamFrame),
    Ended,
    Sent,
    Closed,
    Unavailable,
    /// The transport timed out while the host operation still has time to observe the result.
    TimedOut,
    OutcomeUnknown,
}

/// A dropped response future must cancel further work. A write already handed to the transport
/// remains potentially effective. Implementations must refuse redirects, ambient credentials,
/// and any TLS authority different from the validated route.
pub trait TransportDriver {
    type Response: Future<Output = TransportResponse>;

    /// Starts only read/control transports. Trading writes require a separate checked handoff.
    fn start_read(
        &mut self,
        request: &TransportRequest,
        deadline_ns: u64,
        response_limit: usize,
    ) -> Result<Self::Response>;
    /// Releases a handle that has not been closed explicitly. Receiving `Ended` leaves
    /// cleanup to the owner. A `Closed` result confirms that the driver already released it.
    fn release_stream(&mut self, stream: u64);
}

pub trait IoClock {
    fn monotonic_ns(&self) -> u64;
    /// UTC nanoseconds. A negative value means the clock is unavailable.
    fn received_at_ns(&self) -> i64;
    fn until(&self, deadline_ns: u64) -> impl Future<Output = ()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IoBudget {
    pub timeout_ns: u64,
    pub requests: u32,
    pub request_bytes: usize,
    pub response_bytes: usize,
    pub output_bytes: usize,
    pub streams: u32,
}

impl IoBudget {
    pub(crate) fn validate(self) -> Result<()> {
        if self.timeout_ns == 0
            || self.requests == 0
            || self.request_bytes == 0
            || self.response_bytes == 0
            || self.output_bytes < self.response_bytes
            || self.streams > self.requests
        {
            return Err(Error::InvalidBudget("invalid provider I/O budget".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(crate) struct Lease(Arc<Mutex<LeaseState>>);

#[derive(Default)]
struct LeaseState {
    revoked: bool,
    waiting: BTreeMap<LeaseWaitId, Waker>,
    next_timer: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LeaseWaitId {
    Transport(u64),
    Timer(u64),
}

impl Lease {
    pub(crate) fn revoke(&self) -> Result<()> {
        let waiting = {
            let mut state = self.0.lock().map_err(|_| Error::LockPoisoned)?;
            state.revoked = true;
            std::mem::take(&mut state.waiting)
        };
        for waker in waiting.into_values() {
            waker.wake();
        }
        Ok(())
    }

    /// Final side-effect handoff shares this critical section with revocation.
    pub(crate) fn with_current<T>(&self, call: impl FnOnce() -> Result<T>) -> Result<T> {
        let state = self.0.lock().map_err(|_| Error::LockPoisoned)?;
        if state.revoked {
            return Err(denied("WASM_IO_REVOKED"));
        }
        call()
    }

    fn observe(&self, id: LeaseWaitId, cx: &Context<'_>) -> Result<()> {
        let mut state = self.0.lock().map_err(|_| Error::LockPoisoned)?;
        if state.revoked {
            return Err(denied("WASM_IO_REVOKED"));
        }
        state.waiting.insert(id, cx.waker().clone());
        Ok(())
    }

    fn unobserve(&self, id: LeaseWaitId) {
        if let Ok(mut state) = self.0.lock() {
            state.waiting.remove(&id);
        }
    }

    fn timer(&self) -> Result<LeaseTimer<'_>> {
        let mut state = self.0.lock().map_err(|_| Error::LockPoisoned)?;
        if state.revoked {
            return Err(denied("WASM_IO_REVOKED"));
        }
        let number = state.next_timer;
        state.next_timer = number
            .checked_add(1)
            .ok_or_else(|| denied("WASM_IO_TIMER_EXHAUSTED"))?;
        Ok(LeaseTimer {
            lease: self,
            id: LeaseWaitId::Timer(number),
        })
    }
}

struct LeaseTimer<'a> {
    lease: &'a Lease,
    id: LeaseWaitId,
}

impl Drop for LeaseTimer<'_> {
    fn drop(&mut self) {
        self.lease.unobserve(self.id);
    }
}

/// Bounds transport admission across all operations of one installation.
#[derive(Clone)]
pub struct TransportQueue(Arc<Mutex<Queue>>);

struct Queue {
    limit: usize,
    max_active: usize,
    active: usize,
    next: u64,
    waiting: VecDeque<(u64, Option<Waker>)>,
}

impl TransportQueue {
    pub fn new(max_active: usize, max_queued: usize) -> Result<Self> {
        if !(1..=4096).contains(&max_active) || !(1..=4096).contains(&max_queued) {
            return Err(Error::InvalidBudget(
                "invalid provider transport queue".into(),
            ));
        }
        Ok(Self(Arc::new(Mutex::new(Queue {
            limit: max_queued,
            max_active,
            active: 0,
            next: 0,
            waiting: VecDeque::new(),
        }))))
    }

    fn enqueue(&self, lease: &Lease) -> Result<Ticket> {
        let mut queue = self.0.lock().map_err(|_| Error::LockPoisoned)?;
        if queue.waiting.len() >= queue.limit {
            return Err(denied("WASM_IO_QUEUE_FULL"));
        }
        let id = queue.next;
        queue.next = id
            .checked_add(1)
            .ok_or_else(|| denied("WASM_IO_QUEUE_EXHAUSTED"))?;
        queue.waiting.push_back((id, None));
        Ok(Ticket {
            queue: self.clone(),
            lease: lease.clone(),
            id,
            running: false,
        })
    }
}

struct Ticket {
    queue: TransportQueue,
    lease: Lease,
    id: u64,
    running: bool,
}

impl Ticket {
    fn observe_lease(&self, cx: &Context<'_>) -> Result<()> {
        self.lease.observe(LeaseWaitId::Transport(self.id), cx)
    }

    fn poll_ready(&mut self, cx: &Context<'_>) -> Poll<Result<()>> {
        self.observe_lease(cx)?;
        let mut queue = self.queue.0.lock().map_err(|_| Error::LockPoisoned)?;
        if queue.active < queue.max_active
            && queue.waiting.front().is_some_and(|(id, _)| *id == self.id)
        {
            queue.waiting.pop_front();
            queue.active += 1;
            self.running = true;
            let waker = queue.next_waker();
            drop(queue);
            if let Some(waker) = waker {
                waker.wake()
            }
            return Poll::Ready(Ok(()));
        }
        let (_, waker) = queue
            .waiting
            .iter_mut()
            .find(|(id, _)| *id == self.id)
            .ok_or_else(|| denied("WASM_IO_TICKET_MISSING"))?;
        *waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Queue {
    fn next_waker(&mut self) -> Option<Waker> {
        if self.active < self.max_active {
            self.waiting.front_mut().and_then(|(_, waker)| waker.take())
        } else {
            None
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.lease.unobserve(LeaseWaitId::Transport(self.id));
        if let Ok(mut queue) = self.queue.0.lock() {
            if self.running {
                queue.active -= 1;
            } else {
                queue.waiting.retain(|(id, _)| *id != self.id);
            }
            let waker = queue.next_waker();
            drop(queue);
            if let Some(waker) = waker {
                waker.wake()
            }
        }
    }
}

pub(crate) struct OperationIo<'a, D: TransportDriver, C> {
    driver: &'a mut D,
    clock: &'a C,
    routes: &'a Routes,
    queue: &'a TransportQueue,
    lease: Lease,
    purpose: RouteUse,
    budget: IoBudget,
    deadline: u64,
    last_id: Option<u32>,
    remaining: u32,
    bytes: usize,
    next_stream: u32,
    streams: BTreeMap<u32, StreamBinding>,
}

struct StreamBinding {
    handle: u64,
    route: Route,
    borrowed: bool,
}

impl<'a, D: TransportDriver, C: IoClock> OperationIo<'a, D, C> {
    pub(crate) fn open(
        driver: &'a mut D,
        clock: &'a C,
        routes: &'a Routes,
        queue: &'a TransportQueue,
        lease: Lease,
        purpose: RouteUse,
        budget: IoBudget,
    ) -> Result<Self> {
        budget.validate()?;
        let deadline = clock
            .monotonic_ns()
            .checked_add(budget.timeout_ns)
            .ok_or_else(|| Error::InvalidBudget("provider deadline overflow".into()))?;
        Self::open_ending(
            driver,
            clock,
            routes,
            queue,
            lease,
            purpose,
            (budget, deadline),
        )
    }

    pub(crate) fn open_ending(
        driver: &'a mut D,
        clock: &'a C,
        routes: &'a Routes,
        queue: &'a TransportQueue,
        lease: Lease,
        purpose: RouteUse,
        (budget, deadline): (IoBudget, u64),
    ) -> Result<Self> {
        budget.validate()?;
        check_deadline(clock, deadline)?;
        Ok(Self {
            driver,
            clock,
            routes,
            queue,
            lease,
            purpose,
            budget,
            deadline,
            last_id: None,
            remaining: budget.requests,
            bytes: 0,
            next_stream: 0,
            streams: BTreeMap::new(),
        })
    }

    pub(crate) fn received_at_ns(&self) -> i64 {
        self.clock.received_at_ns()
    }

    pub(crate) fn clock(&self) -> &'a C {
        self.clock
    }

    pub(crate) fn stream_handle(&self, guest_id: u32) -> Result<u64> {
        Ok(self.stream(guest_id)?.handle)
    }

    pub(crate) fn monotonic_ns(&self) -> u64 {
        self.clock.monotonic_ns()
    }

    /// Wait without holding an I/O slot. Both revoke and the original deadline
    /// can terminate the wait before an operation regains transport authority.
    pub(crate) async fn wait_until(&self, at: u64) -> Result<()> {
        let waiting = self.lease.timer()?;
        let until = at.min(self.deadline);
        let mut delay = pin!(self.clock.until(until));
        poll_fn(|cx| {
            waiting.lease.observe(waiting.id, cx)?;
            let now = self.clock.monotonic_ns();
            if now >= self.deadline {
                return Poll::Ready(Err(denied("WASM_IO_TIMEOUT")));
            }
            if now >= at {
                return Poll::Ready(Ok(()));
            }
            if delay.as_mut().poll(cx).is_ready() {
                // Read the clock again after a timer becomes ready.
                let now = self.clock.monotonic_ns();
                return Poll::Ready(if now >= self.deadline {
                    Err(denied("WASM_IO_TIMEOUT"))
                } else if now >= at {
                    Ok(())
                } else {
                    Err(denied("WASM_IO_TIMER_EARLY"))
                });
            }
            Poll::Pending
        })
        .await?;
        self.check_current()
    }

    pub(crate) fn release_stream(&mut self, handle: u64) {
        self.streams.retain(|_, binding| {
            if binding.handle != handle {
                return true;
            }
            if !binding.borrowed {
                self.driver.release_stream(handle);
            }
            false
        });
    }

    pub(crate) fn check_current(&self) -> Result<()> {
        self.with_current(|| Ok(()))
    }

    pub(crate) fn with_current<T>(&self, action: impl FnOnce() -> Result<T>) -> Result<T> {
        self.lease.with_current(|| {
            check_deadline(self.clock, self.deadline)?;
            let result = action()?;
            check_deadline(self.clock, self.deadline)?;
            Ok(result)
        })
    }

    pub(crate) fn attach_stream(&mut self, guest: u32, handle: u64, route: &str) -> Result<()> {
        self.check_current()?;
        let route = self.routes.route(route, self.purpose)?;
        if !matches!(route.protocol, RouteProtocol::Wss { .. })
            || self.streams.len() >= self.budget.streams as usize
            || self.streams.contains_key(&guest)
            || self.streams.values().any(|stream| stream.handle == handle)
        {
            return Err(denied("WASM_IO_STREAM_SCOPE"));
        }
        self.next_stream = self.next_stream.max(
            guest
                .checked_add(1)
                .ok_or_else(|| denied("WASM_IO_STREAM_SCOPE"))?,
        );
        self.streams.insert(
            guest,
            StreamBinding {
                handle,
                route: route.clone(),
                borrowed: true,
            },
        );
        Ok(())
    }

    pub(crate) fn inspect_stream<T>(
        &mut self,
        handle: u64,
        action: impl FnOnce(&mut D, u32) -> Result<T>,
    ) -> Result<T> {
        let guest = self
            .streams
            .iter()
            .find(|(_, stream)| !stream.borrowed && stream.handle == handle)
            .map(|(guest, _)| *guest)
            .ok_or_else(|| denied("WASM_IO_STREAM_SCOPE"))?;
        self.lease.with_current(|| {
            check_deadline(self.clock, self.deadline)?;
            action(self.driver, guest)
        })
    }

    pub(crate) fn with_current_driver<T>(
        &mut self,
        action: impl FnOnce(&mut D) -> Result<T>,
    ) -> Result<T> {
        self.lease.with_current(|| {
            check_deadline(self.clock, self.deadline)?;
            action(self.driver)
        })
    }

    pub(crate) fn keep_stream(
        &mut self,
        handle: u64,
        action: impl FnOnce(&mut D, u32) -> Result<()>,
    ) -> Result<()> {
        let guest = self.inspect_stream(handle, |driver, guest| {
            action(driver, guest)?;
            Ok(guest)
        })?;
        self.streams.remove(&guest);
        Ok(())
    }

    /// `start` is called only with a validated effect and at the actual transport handoff. A
    /// write caller must atomically revalidate and consume its dispatch inside this callback.
    pub(crate) async fn exchange<F>(
        &mut self,
        request: wit::Request,
        start: impl FnOnce(&mut D, &TransportRequest, u64, usize) -> Result<F>,
    ) -> Result<(Option<TransportRequest>, wit::Completion)>
    where
        F: Future<Output = TransportResponse>,
    {
        self.exchange_staged(
            request,
            |_, _, _, _| Ok(std::future::ready(Ok(()))),
            |driver, effect, at, limit, ()| start(driver, effect, at, limit),
        )
        .await
    }

    pub(crate) async fn exchange_staged<P, T, F>(
        &mut self,
        request: wit::Request,
        prepare: impl FnOnce(&mut D, &TransportRequest, u64, usize) -> Result<P>,
        start: impl FnOnce(&mut D, &TransportRequest, u64, usize, T) -> Result<F>,
    ) -> Result<(Option<TransportRequest>, wit::Completion)>
    where
        P: Future<Output = Result<T>>,
        F: Future<Output = TransportResponse>,
    {
        self.check_current()?;
        if self.last_id.is_some_and(|last| request.id <= last) {
            return Err(denied("WASM_IO_REQUEST_ORDER"));
        }
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or_else(|| denied("WASM_IO_REQUEST_LIMIT"))?;
        self.last_id = Some(request.id);
        let Some(effect) = self.prepare(request.effect)? else {
            let now = self.clock.received_at_ns();
            if now < 0 {
                return Err(denied("WASM_IO_CLOCK_UNAVAILABLE"));
            }
            return Ok((
                None,
                wit::Completion {
                    id: request.id,
                    outcome: wit::TransportResult::Clock(now),
                },
            ));
        };
        let mut ticket = self.queue.enqueue(&self.lease)?;
        let mut deadline = pin!(self.clock.until(self.deadline));
        poll_fn(|cx| {
            check_deadline(self.clock, self.deadline)?;
            if deadline.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(denied("WASM_IO_TIMEOUT")));
            }
            ticket.poll_ready(cx)
        })
        .await?;
        let limit = self
            .budget
            .response_bytes
            .min(self.budget.output_bytes - self.bytes);
        let mut preparation = pin!(prepare(self.driver, &effect, self.deadline, limit)?);
        let prepared = poll_fn(|cx| {
            ticket.observe_lease(cx)?;
            check_deadline(self.clock, self.deadline)?;
            if deadline.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(denied("WASM_IO_TIMEOUT")));
            }
            preparation.as_mut().poll(cx)
        })
        .await?;
        let mut result = pin!(self.lease.with_current(|| {
            check_deadline(self.clock, self.deadline)?;
            start(self.driver, &effect, self.deadline, limit, prepared)
        })?);
        let response = poll_fn(|cx| {
            ticket.observe_lease(cx)?;
            check_deadline(self.clock, self.deadline)?;
            if deadline.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(denied("WASM_IO_TIMEOUT")));
            }
            result.as_mut().poll(cx).map(Ok)
        })
        .await?;
        let outcome = self.complete(&effect, response)?;
        self.check_current()?;
        Ok((
            Some(effect),
            wit::Completion {
                id: request.id,
                outcome,
            },
        ))
    }

    fn prepare(&self, effect: wit::TransportEffect) -> Result<Option<TransportRequest>> {
        let transport = match effect {
            wit::TransportEffect::Clock => return Ok(None),
            wit::TransportEffect::Http(request) => {
                let route = self.routes.route(&request.route, self.purpose)?;
                TransportRequest::Http(HttpRequest::from_route(
                    route,
                    request,
                    self.budget.request_bytes,
                )?)
            }
            wit::TransportEffect::OpenStream((route, subscribe)) => {
                let route = self.routes.route(&route, self.purpose)?;
                if self.streams.len() >= self.budget.streams as usize
                    || self.next_stream == u32::MAX
                    || subscribe.len() > self.budget.request_bytes
                    || !matches!(&route.protocol, RouteProtocol::Wss { subscribe: allowed, .. } if *allowed == subscribe)
                {
                    return Err(denied("WASM_IO_SUBSCRIPTION_DENIED"));
                }
                TransportRequest::Open {
                    route: route.clone(),
                    subscribe,
                }
            }
            wit::TransportEffect::ReceiveStream(stream) => TransportRequest::Receive {
                stream: self.stream(stream)?.handle,
            },
            wit::TransportEffect::SendStream((stream, bytes)) => {
                let stream = self.stream(stream)?;
                if bytes.len() > self.budget.request_bytes
                    || !matches!(&stream.route.protocol, RouteProtocol::Wss { control: Some(allowed), .. } if *allowed == bytes)
                {
                    return Err(denied("WASM_IO_STREAM_SEND_DENIED"));
                }
                TransportRequest::Send {
                    stream: stream.handle,
                    bytes,
                }
            }
            wit::TransportEffect::CloseStream(stream) => {
                let stream = self.stream(stream)?;
                if stream.borrowed {
                    return Err(denied("WASM_IO_STREAM_SCOPE"));
                }
                TransportRequest::Close {
                    stream: stream.handle,
                }
            }
        };
        Ok(Some(transport))
    }

    fn stream(&self, id: u32) -> Result<&StreamBinding> {
        self.streams
            .get(&id)
            .ok_or_else(|| denied("WASM_IO_STREAM_SCOPE"))
    }

    fn complete(
        &mut self,
        request: &TransportRequest,
        result: TransportResponse,
    ) -> Result<wit::TransportResult> {
        use wit::TransportResult as Outcome;
        let result = match (request, result) {
            (TransportRequest::Http(_), TransportResponse::Http(response)) => {
                if !(100..=599).contains(&response.status) || response.received_at_ns < 0 {
                    return Err(denied("WASM_IO_HTTP_RESPONSE"));
                }
                self.account(response.bytes.len())?;
                Outcome::Http(response)
            }
            (TransportRequest::Receive { .. }, TransportResponse::Message(frame)) => {
                if frame.received_at_ns < 0 {
                    return Err(denied("WASM_IO_STREAM_TIME"));
                }
                self.account(frame.bytes.len())?;
                Outcome::StreamMessage(frame)
            }
            (TransportRequest::Open { route, .. }, TransportResponse::Opened(stream)) => {
                if self.streams.values().any(|known| known.handle == stream) {
                    return Err(denied("WASM_IO_STREAM_ALIAS"));
                }
                let id = self.next_stream;
                self.next_stream += 1;
                self.streams.insert(
                    id,
                    StreamBinding {
                        handle: stream,
                        route: route.clone(),
                        borrowed: false,
                    },
                );
                Outcome::Opened(id)
            }
            (TransportRequest::Receive { stream }, TransportResponse::Ended) => {
                self.release_stream(*stream);
                Outcome::StreamEnded
            }
            (TransportRequest::Close { stream }, TransportResponse::Closed) => {
                self.streams.retain(|_, known| known.handle != *stream);
                Outcome::Closed
            }
            (TransportRequest::Send { .. }, TransportResponse::Sent) => Outcome::Sent,
            (_, TransportResponse::Unavailable) => {
                Outcome::Failed(wit::TransportError::Unavailable)
            }
            (_, TransportResponse::TimedOut) => Outcome::Failed(wit::TransportError::TimedOut),
            (_, TransportResponse::OutcomeUnknown) => {
                Outcome::Failed(wit::TransportError::OutcomeUnknown)
            }
            (_, TransportResponse::Opened(stream)) => {
                self.driver.release_stream(stream);
                return Err(denied("WASM_IO_RESPONSE_CATEGORY"));
            }
            _ => return Err(denied("WASM_IO_RESPONSE_CATEGORY")),
        };
        Ok(result)
    }

    fn account(&mut self, size: usize) -> Result<()> {
        if size > self.budget.response_bytes {
            return Err(denied("WASM_IO_RESPONSE_LIMIT"));
        }
        self.bytes = self
            .bytes
            .checked_add(size)
            .filter(|bytes| *bytes <= self.budget.output_bytes)
            .ok_or_else(|| denied("WASM_IO_OUTPUT_LIMIT"))?;
        Ok(())
    }
}

impl<D: TransportDriver, C> Drop for OperationIo<'_, D, C> {
    fn drop(&mut self) {
        for stream in self.streams.values().filter(|stream| !stream.borrowed) {
            self.driver.release_stream(stream.handle)
        }
    }
}

fn check_deadline(clock: &impl IoClock, deadline: u64) -> Result<()> {
    if clock.monotonic_ns() >= deadline {
        Err(denied("WASM_IO_TIMEOUT"))
    } else {
        Ok(())
    }
}

fn encode(value: &str, output: &mut String) {
    const HEX: &[u8] = b"0123456789ABCDEF";
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            output.push(char::from(byte));
        } else {
            output.push('%');
            output.push(char::from(HEX[usize::from(byte >> 4)]));
            output.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
}

fn denied(code: &str) -> Error {
    Error::GuestError {
        code: code.to_owned(),
        message: String::new(),
    }
}
