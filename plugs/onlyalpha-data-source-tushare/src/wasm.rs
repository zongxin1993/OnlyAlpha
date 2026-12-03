//! 按批准的摘要装载日线工件，并在冻结的 HTTPS 路由上使用指定版本的 token。
use crate::{
    http::HttpTransport,
    protocol::{self, Query},
};
use onlyalpha_wasm_host::io::ExplicitTlsRoots;
use onlyalpha_wasm_host::{
    Error, Result, WasmPluginManager,
    io::{
        self, IoClock, Route, RouteProtocol, RouteUse, TransportDriver, TransportRequest,
        TransportResponse,
    },
    source_plugin::{self, types::*},
};
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant as Monotonic, SystemTime, UNIX_EPOCH},
};

/// 工件来自应用指定的文件或发行包，期望摘要由安装方独立提供。
pub struct Artifact<'a> {
    pub bytes: &'a [u8],
    pub sha256: &'a str,
}
pub struct Installation<'a> {
    pub execution: Artifact<'a>,
    pub lookup: Artifact<'a>,
    pub daily: Artifact<'a>,
    pub configuration: TushareDayConfig,
    pub credential_version: &'a str,
    pub route: Route,
    pub budget: io::IoBudget,
    pub queue: io::TransportQueue,
    pub handles: usize,
}
fn invalid() -> Error {
    Error::InvalidHostInput("TUSHARE_INSTALLATION_INVALID".into())
}
fn validate_route(route: &Route, credential_version: &str) -> Result<()> {
    let official = route.host == "api.tushare.pro" && route.port == 443;
    let local = matches!(route.host.as_str(), "localhost" | "127.0.0.1");
    if !(official || local)
        || route.key != "tushare-daily"
        || route.path != "/"
        || route.purpose != RouteUse::SourceRead
        || route.credential.as_deref() != Some(credential_version)
        || credential_version.trim().is_empty()
        || !matches!(&route.protocol,RouteProtocol::Https{method:io::Method::Post,query_keys} if query_keys.is_empty())
        || route.authentication != io::AuthenticationFields::default()
    {
        return Err(invalid());
    }
    Ok(())
}
pub fn install(
    manager: &WasmPluginManager,
    input: Installation<'_>,
) -> Result<source_plugin::WasmSourceSession> {
    validate_route(&input.route, input.credential_version)?;
    let venue = &input.configuration.venue;
    if !matches!(venue.as_str(), "XSHG" | "XSHE" | "XBSE") {
        return Err(invalid());
    }
    let capabilities = vec![Capability::HistoricalDay, Capability::Probe];
    let declaration = Declaration {
        plugin_id: "tushare.daily.market_data".into(),
        implementation: "tushare-wasm".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        capabilities: capabilities.clone(),
        probe: Some(ProbeDeclaration {
            version: 2,
            defaults: ProbeDefault::ByVenue(DefaultsByVenue {
                default: "600000.XSHG".into(),
                instruments: vec![
                    ("XSHG".into(), "600000.XSHG".into()),
                    ("XSHE".into(), "000001.XSHE".into()),
                    ("XBSE".into(), "430047.XBSE".into()),
                ],
            }),
            user_selectable: true,
            required_checks: vec![
                ProbeCheckKind::Authentication,
                ProbeCheckKind::Connectivity,
                ProbeCheckKind::HistoricalData,
            ],
        }),
    };
    let profile = SourceProfile {
        identity: Identity {
            provider: "tushare".into(),
            venue: venue.clone(),
            market: "CN_EQUITY".into(),
            environment: "CN".into(),
            source_id: format!("tushare.daily.{}", venue.to_ascii_lowercase()),
        },
        normalizer: "tushare.daily.wasm".into(),
        capabilities,
        resume_max_bars: 0,
        constructions: vec![],
    };
    let verifiers = [
        (source_plugin::SourceVerifierWorld::Lookup, input.lookup),
        (source_plugin::SourceVerifierWorld::Daily, input.daily),
    ]
    .map(
        |(world, artifact)| source_plugin::SourceVerifierInstallation {
            world,
            bytes: artifact.bytes,
            artifact_sha256: artifact.sha256,
        },
    );
    manager.load_source(
        input.execution.bytes,
        &verifiers,
        source_plugin::SourceInstallation {
            artifact_sha256: input.execution.sha256.into(),
            declaration,
            profile,
            configuration: Configuration::HistoricalDay(input.configuration),
            routes: io::Routes::new([input.route])?,
            queue: input.queue,
            io_budget: input.budget,
            component_handles: input.handles,
            reference_routes: vec![],
        },
        None,
    )
}
#[derive(Clone)]
pub struct SourceClock {
    origin: Monotonic,
}
impl Default for SourceClock {
    fn default() -> Self {
        Self {
            origin: Monotonic::now(),
        }
    }
}
impl IoClock for SourceClock {
    fn monotonic_ns(&self) -> u64 {
        self.origin
            .elapsed()
            .as_nanos()
            .try_into()
            .unwrap_or(u64::MAX)
    }
    fn received_at_ns(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| d.as_nanos().try_into().ok())
            .unwrap_or(-1)
    }
    async fn until(&self, ns: u64) {
        tokio::time::sleep_until(tokio::time::Instant::from_std(
            self.origin + Duration::from_nanos(ns),
        ))
        .await
    }
}
pub struct DailyTransport {
    client: Arc<HttpTransport>,
    clock: SourceClock,
    route: Route,
}
impl DailyTransport {
    /// 调用方从冻结的凭证版本取得 token 和信任根；宿主与驱动共享同一单调时钟原点。
    pub fn new(
        route: Route,
        credential_version: &str,
        token: &str,
        trust: &ExplicitTlsRoots,
        clock: SourceClock,
    ) -> Result<Self> {
        validate_route(&route, credential_version)?;
        Ok(Self {
            route,
            clock,
            client: Arc::new(HttpTransport::new(token, trust).map_err(|_| invalid())?),
        })
    }
}
impl TransportDriver for DailyTransport {
    type Response = Pin<Box<dyn Future<Output = TransportResponse> + Send>>;
    fn start_read(
        &mut self,
        request: &TransportRequest,
        deadline_ns: u64,
        response_limit: usize,
    ) -> Result<Self::Response> {
        let TransportRequest::Http(http) = request else {
            return Err(invalid());
        };
        if http.route() != &self.route
            || http.method() != io::Method::Post
            || !http.query().is_empty()
        {
            return Err(invalid());
        }
        let document = protocol::response_json(http.body()).map_err(|_| invalid())?;
        let query = Query::restore(&document).map_err(|_| invalid())?;
        let limit = response_limit.min(protocol::MAX_RESPONSE);
        let deadline = self
            .clock
            .origin
            .checked_add(Duration::from_nanos(deadline_ns))
            .ok_or_else(invalid)?;
        let endpoint = format!(
            "https://{}:{}{}",
            self.route.host, self.route.port, self.route.path
        );
        let client = self.client.clone();
        let clock = self.clock.clone();
        Ok(Box::pin(async move {
            match client
                .post_original(&query, &endpoint, deadline, limit)
                .await
            {
                Ok((status, bytes)) => TransportResponse::Http(io::Response {
                    status,
                    received_at_ns: clock.received_at_ns(),
                    retry_after_ms: None,
                    bytes,
                }),
                Err(protocol::Error::Deadline) => TransportResponse::TimedOut,
                Err(_) => TransportResponse::Unavailable,
            }
        }))
    }
    fn release_stream(&mut self, _: u64) {}
}
mod evidence;
pub use evidence::DailyArchive;
mod lookup_archive;
pub use lookup_archive::HistoricalLookupArchive;
