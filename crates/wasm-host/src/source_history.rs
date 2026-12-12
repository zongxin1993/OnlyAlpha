//! Install a protected data-source-provider declaration and run its recorded History capability.
use super::*;
use crate::io::{Method, Response, Route, TransportResponse};
use onlyalpha_domain::market::OnlyBar;
use std::{
    collections::VecDeque,
    future::{Ready, ready},
};

/// Deployment supplies these typed WIT values and exact transport routes. Every created
/// session rechecks metadata, validated configuration and its actual profile against them.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryDeployment {
    pub declaration: Declaration,
    pub configuration: Configuration,
    pub profile: SourceProfile,
    pub routes: Vec<Route>,
    pub io_budget: IoBudget,
    pub component_handles: usize,
    pub reference_routes: Vec<(ReferenceRole, String)>,
}
impl HistoryDeployment {
    /// Decode the exact declaration stored with the protected Integration.
    pub fn from_record(document: &onlyalpha_json::Value) -> Result<Self> {
        serde_json::from_value(document.clone())
            .map_err(|_| source_failure("WASM_SOURCE_HISTORY_DEPLOYMENT"))
    }

    pub fn install(
        self,
        manager: &crate::WasmPluginManager,
        execution: &[u8],
        sha256: &str,
        verifiers: &[SourceVerifierInstallation<'_>],
    ) -> Result<WasmSourceSession> {
        if !self
            .profile
            .capabilities
            .contains(&wit::Capability::History)
        {
            return Err(source_failure("WASM_SOURCE_HISTORY_CAPABILITY"));
        }
        manager.load_source(
            execution,
            verifiers,
            SourceInstallation {
                artifact_sha256: sha256.into(),
                declaration: self.declaration,
                configuration: self.configuration,
                profile: self.profile,
                routes: Routes::new(self.routes)?,
                io_budget: self.io_budget,
                component_handles: self.component_handles,
                reference_routes: self.reference_routes,
                queue: TransportQueue::new(1, 1)?,
            },
            None,
        )
    }
}
impl WasmSourceSession {
    /// Calls the installed History operation and converts its receipt-confirmed WIT Bars to domain values.
    pub async fn read_history<D: TransportDriver, C: IoClock>(
        &mut self,
        history: wit::MarketHistory,
        transport: &mut D,
        clock: &C,
        recorder: &mut dyn SourceRecorder,
    ) -> Result<Vec<OnlyBar>> {
        let mut op = self.start(
            OperationRequest::History(history),
            transport,
            clock,
            Some(recorder),
        )?;
        match op.next().await? {
            SourceOutput::Finished(OperationResult::Bars(bars)) => {
                bars.iter().map(market_facts::domain_bar).collect()
            }
            _ => Err(source_failure("WASM_SOURCE_HISTORY_RESULT")),
        }
    }
}

/// Actual HTTP observation, with its original destination, encoded query and trusted response digest.
pub struct RecordedHttpExchange {
    pub route: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub query: String,
    pub sha256: String,
    pub response: Response,
}
pub struct RecordedHttpTransport {
    exchanges: VecDeque<RecordedHttpExchange>,
}
impl RecordedHttpTransport {
    pub fn new(exchanges: Vec<RecordedHttpExchange>) -> Result<Self> {
        if exchanges.is_empty() || exchanges.len() > 256 {
            return Err(source_failure("WASM_SOURCE_HISTORY_PAGE_LIMIT"));
        }
        let mut total = 0usize;
        for page in &exchanges {
            total = total
                .checked_add(page.response.bytes.len())
                .ok_or_else(|| source_failure("WASM_SOURCE_HISTORY_PAGE_LIMIT"))?;
            if total > 8 * 1024 * 1024
                || page.response.received_at_ns <= 0
                || sha256_hex(&page.response.bytes) != page.sha256
            {
                return Err(source_failure("WASM_SOURCE_HISTORY_ORIGINAL"));
            }
        }
        Ok(Self {
            exchanges: exchanges.into(),
        })
    }
    pub fn require_consumed(&self) -> Result<()> {
        if self.exchanges.is_empty() {
            Ok(())
        } else {
            Err(source_failure("WASM_SOURCE_HISTORY_UNUSED_RESPONSE"))
        }
    }
}
impl TransportDriver for RecordedHttpTransport {
    type Response = Ready<TransportResponse>;
    fn start_read(
        &mut self,
        request: &TransportRequest,
        _deadline_ns: u64,
        limit: usize,
    ) -> Result<Self::Response> {
        let (TransportRequest::Http(h), Some(p)) = (request, self.exchanges.front()) else {
            return Err(source_failure("WASM_SOURCE_HISTORY_TRANSPORT"));
        };
        if h.method() != Method::Get
            || h.route().purpose != RouteUse::SourceRead
            || h.route().credential.is_some()
            || !h.body().is_empty()
            || h.route().key != p.route
            || h.route().host != p.host
            || h.route().port != p.port
            || h.route().path != p.path
            || h.query() != p.query
            || p.response.bytes.len() > limit
        {
            return Err(source_failure("WASM_SOURCE_HISTORY_REQUEST_MISMATCH"));
        }
        let page = self
            .exchanges
            .pop_front()
            .ok_or_else(|| source_failure("WASM_SOURCE_HISTORY_TRANSPORT"))?;
        Ok(ready(TransportResponse::Http(page.response)))
    }
    fn release_stream(&mut self, _: u64) {}
}

impl SourceObservation {
    /// Domain Bar projection of the recorded HTTP facts in a history query.
    pub fn history_bars(&self) -> Result<Vec<OnlyBar>> {
        if !matches!(&self.operation, OperationRequest::History(_)) {
            return Err(source_failure("WASM_SOURCE_HISTORY_RESULT"));
        }
        self.value
            .facts
            .iter()
            .map(|fact| match fact {
                Fact::Bar(bar) => market_facts::domain_bar(bar),
                _ => Err(source_failure("WASM_SOURCE_HISTORY_RESULT")),
            })
            .collect()
    }
}
