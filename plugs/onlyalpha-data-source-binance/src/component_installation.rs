//! Binance WASM 执行及独立核验工件的装配与公开 HTTP 传输。
use onlyalpha_wasm_host::{
    Error, ResourceBudget, Result,
    io::{
        ExplicitTlsRoots, IoClock, Method, Response, RouteUse, TransportDriver, TransportRequest,
        TransportResponse,
    },
    manager::WasmPluginManager,
    source_plugin::{
        SourceInstallation, SourceVerifierInstallation, SourceVerifierWorld, WasmSourceSession,
    },
};
use std::{
    future::Future,
    pin::Pin,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub struct Artifact<'a> {
    pub bytes: &'a [u8],
    pub sha256: &'a str,
}
mod public_history;
pub use public_history::global_spot_history_deployment;
pub fn install(
    manager: &WasmPluginManager,
    execution: Artifact<'_>,
    lookup: Artifact<'_>,
    reference: Artifact<'_>,
    installation: SourceInstallation,
    budget: Option<ResourceBudget>,
) -> Result<WasmSourceSession> {
    if execution.sha256 != installation.artifact_sha256 || lookup.sha256 == reference.sha256 {
        return Err(Error::InvalidHostInput("BINANCE_COMPONENT_BINDING".into()));
    }
    manager.load_source(
        execution.bytes,
        &[
            SourceVerifierInstallation {
                world: SourceVerifierWorld::Lookup,
                bytes: lookup.bytes,
                artifact_sha256: lookup.sha256,
            },
            SourceVerifierInstallation {
                world: SourceVerifierWorld::Reference,
                bytes: reference.bytes,
                artifact_sha256: reference.sha256,
            },
        ],
        installation,
        budget,
    )
}
#[derive(Clone, Copy)]
pub struct TransportClock(Instant);
impl Default for TransportClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}
impl IoClock for TransportClock {
    fn monotonic_ns(&self) -> u64 {
        self.0.elapsed().as_nanos().try_into().unwrap_or(u64::MAX)
    }
    fn received_at_ns(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|v| i64::try_from(v.as_nanos()).ok())
            .unwrap_or(-1)
    }
    async fn until(&self, deadline: u64) {
        tokio::time::sleep(Duration::from_nanos(
            deadline.saturating_sub(self.monotonic_ns()),
        ))
        .await;
    }
}

pub struct PublicHttpDriver {
    rest: crate::spot_rest::PublicRest,
    clock: TransportClock,
}
impl PublicHttpDriver {
    /// Typed Spot endpoint with optional pre-resolved TCP address; TLS and HTTP retain the configured DNS authority.
    pub fn spot(
        config: &onlyalpha_wasm_host::source_plugin::types::BinanceSpotConfig,
        trust: &ExplicitTlsRoots,
        clock: TransportClock,
        address: Option<std::net::SocketAddr>,
    ) -> Result<Self> {
        let bad = || Error::InvalidHostInput("BINANCE_SPOT_CONFIGURATION".into());
        if !(1..=1000).contains(&config.rest_page_size) {
            return Err(bad());
        }
        let host = crate::wire::spot_host(&config.environment, &config.endpoint_profile)
            .ok_or_else(bad)?;
        let rest = crate::spot_rest::PublicRest::from_endpoint(
            reqwest::Url::parse(&format!("https://{host}")).map_err(|_| bad())?,
            Duration::from_nanos(config.timeout_ns),
            config.max_response_bytes as usize,
            trust,
            address,
        )
        .map_err(|e| Error::InvalidHostInput(e.to_string()))?;
        Ok(Self { rest, clock })
    }
    pub fn usdm(
        config: &onlyalpha_wasm_host::source_plugin::types::BinanceUsdmConfig,
        trust: &ExplicitTlsRoots,
        clock: TransportClock,
    ) -> Result<Self> {
        if !(1..=1500).contains(&config.rest_page_size)
            || !crate::wire::valid_usdm_base(&config.rest_base_url)
        {
            return Err(Error::InvalidHostInput("BINANCE_USDM_CONFIGURATION".into()));
        }
        let base = reqwest::Url::parse(&config.rest_base_url)
            .map_err(|_| Error::InvalidHostInput("BINANCE_USDM_CONFIGURATION".into()))?;
        let rest = crate::spot_rest::PublicRest::from_endpoint(
            base,
            Duration::from_nanos(config.timeout_ns),
            config.max_response_bytes as usize,
            trust,
            None,
        )
        .map_err(|e| Error::InvalidHostInput(e.to_string()))?;
        Ok(Self { rest, clock })
    }

    /// Read the public Spot clock for choosing an already-closed history interval.
    pub async fn spot_server_time(&self, deadline: Instant) -> Result<i64> {
        self.rest
            .server_time(deadline)
            .await
            .map_err(|e| Error::InvalidHostInput(e.to_string()))
    }
}
impl TransportDriver for PublicHttpDriver {
    type Response = Pin<Box<dyn Future<Output = TransportResponse> + Send>>;
    fn start_read(
        &mut self,
        request: &TransportRequest,
        deadline: u64,
        response_limit: usize,
    ) -> Result<Self::Response> {
        let TransportRequest::Http(r) = request else {
            return Err(Error::InvalidHostInput(
                "BINANCE_PUBLIC_HTTP_REQUIRED".into(),
            ));
        };
        let route = r.route();
        let base = reqwest::Url::parse(self.rest.rest_base())
            .map_err(|_| Error::InvalidHostInput("BINANCE_PUBLIC_BASE_URL".into()))?;
        if route.purpose != RouteUse::SourceRead
            || r.method() != Method::Get
            || route.credential.is_some()
            || !route.authentication.headers.is_empty()
            || !route.authentication.query.is_empty()
            || !r.body().is_empty()
            || base.scheme() != "https"
            || !base
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case(&route.host))
            || base.port_or_known_default() != Some(route.port)
        {
            return Err(Error::InvalidHostInput("BINANCE_PUBLIC_ROUTE".into()));
        }
        let mut url = base
            .join(&route.path)
            .map_err(|_| Error::InvalidHostInput("BINANCE_PUBLIC_ROUTE".into()))?;
        if !r.query().is_empty() {
            url.set_query(Some(r.query()));
        }
        let clock = self.clock;
        let end = clock
            .0
            .checked_add(Duration::from_nanos(deadline))
            .ok_or_else(|| Error::InvalidBudget("BINANCE_PUBLIC_DEADLINE".into()))?;
        let rest = self.rest.clone();
        Ok(Box::pin(async move {
            match rest.read_public_url(url, end, response_limit).await {
                Ok((status, retry_after_ms, bytes)) => TransportResponse::Http(Response {
                    status,
                    received_at_ns: clock.received_at_ns(),
                    retry_after_ms,
                    bytes,
                }),
                Err(crate::wire::Error::Deadline) => TransportResponse::TimedOut,
                Err(_) => TransportResponse::Unavailable,
            }
        }))
    }
    fn release_stream(&mut self, _: u64) {}
}

#[path = "observation_store.rs"]
mod observation_store;
pub use observation_store::{FileHistoryRecorder, VerifiedUsdmReferenceRow};
#[path = "component_stream_transport.rs"]
mod stream_transport;
pub use stream_transport::PublicTransport;
