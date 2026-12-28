//! Data-source sessions and their recorded or temporary operation paths.

use crate::io::{
    IoBudget, IoClock, Lease, OperationIo, Receipt, RouteUse, Routes, TransportDriver,
    TransportQueue, TransportRequest,
};
use crate::provider::broker::onlyalpha::provider::authority::{
    Response, SourceRead, SourceRecord, StreamFrame, TransportResult,
};
/// 数据源装配方构造配置、声明及查询所需的正式 WIT 值。
pub use crate::provider::source::exports::onlyalpha::provider::source as types;
use crate::provider::{ProviderComponent, ProviderInstance, World, source::DataSourceProvider};
use crate::source_verifier::{
    LookupEndpoint, ReadObservation, SourceVerifier, SourceVerifierArtifact,
};
pub use crate::source_verifier::{SourceVerifierInstallation, SourceVerifierWorld};
use crate::{Error, ResourceBudget, Result, WasmHostEngine, sha256_hex};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use types as wit;
use wasmtime::component::{Resource, ResourceAny};

#[path = "source_probe.rs"]
mod probe;
#[path = "source_reference.rs"]
mod reference;
#[path = "source_reference_price.rs"]
mod reference_price;

#[path = "source_bar.rs"]
mod bar;
#[path = "source_daily_codec.rs"]
mod daily_codec;
#[path = "source_daily_replay.rs"]
mod daily_replay;
pub use daily_replay::{
    ConfirmedDailyBatch, ConfirmedDailyObservation, DailyEvidence, DailyEvidenceBinding,
};
#[path = "source_facts.rs"]
mod market_facts;
#[path = "source_temporary.rs"]
mod temporary;
#[path = "source_trade.rs"]
mod trade;
#[path = "source_trade_stream.rs"]
mod trade_stream;
#[path = "source_usdm_history.rs"]
mod usdm_history;
#[path = "source_usdm_history_binding.rs"]
mod usdm_history_binding;
pub use usdm_history_binding::{UsdmReferenceHistoryBinding, UsdmReferenceHistoryEvidence};

pub use wit::{
    Bar, Calendar, CapturedReference, Configuration, DailyObservation, DailyQuery, DailyResult,
    DayHistory, Declaration, Fact, OperationRequest, OperationResult, ProbeTarget, ReferenceInput,
    ReferenceRole, SourceCutRow, SourceProfile, StreamEvent, TradeStreamEvent, UsdmSourceInput,
};

#[path = "source_historical_lookup.rs"]
mod historical_lookup;

#[path = "source_history.rs"]
mod history;
pub use history::{HistoryDeployment, RecordedHttpExchange, RecordedHttpTransport};

pub struct SourceInstallation {
    pub artifact_sha256: String,
    pub declaration: Declaration,
    pub configuration: Configuration,
    pub profile: SourceProfile,
    pub routes: Routes,
    pub queue: TransportQueue,
    pub io_budget: IoBudget,
    pub component_handles: usize,
    /// Exact configured route key for each supported Reference response role.
    pub reference_routes: Vec<(ReferenceRole, String)>,
}

pub(crate) struct SourceDefinition {
    component: ProviderComponent,
    verifiers: BTreeMap<SourceVerifierWorld, SourceVerifierArtifact>,
    budget: ResourceBudget,
    installation: SourceInstallation,
    pub(crate) lease: Lease,
}

impl SourceDefinition {
    pub(crate) fn load(
        engine: Arc<WasmHostEngine>,
        bytes: &[u8],
        verifier_installations: &[SourceVerifierInstallation<'_>],
        installation: SourceInstallation,
        budget: ResourceBudget,
    ) -> Result<Arc<Self>> {
        crate::contract::validate_non_empty_id(&installation.declaration.plugin_id, "plugin_id")?;
        crate::contract::validate_non_empty_id(
            &installation.declaration.implementation,
            "implementation",
        )?;
        crate::contract::validate_non_empty_id(&installation.declaration.version, "version")?;
        installation.io_budget.validate()?;
        check_configuration(
            &installation.configuration,
            &installation.profile,
            installation.io_budget,
        )?;
        for (index, (role, route)) in installation.reference_routes.iter().enumerate() {
            if route.is_empty()
                || installation.reference_routes[..index]
                    .iter()
                    .any(|(seen, key)| seen == role || key == route)
            {
                return Err(source_failure("WASM_SOURCE_REFERENCE_SCOPE"));
            }
        }
        let mut verifiers = BTreeMap::new();
        for verifier in verifier_installations {
            if verifier.artifact_sha256 == installation.artifact_sha256
                || verifiers.contains_key(&verifier.world)
            {
                return Err(source_failure("WASM_SOURCE_VERIFIER_ARTIFACT"));
            }
            let artifact = SourceVerifierArtifact::compile(Arc::clone(&engine), verifier, budget)?;
            verifiers.insert(verifier.world, artifact);
        }
        let component = ProviderComponent::compile(
            engine,
            World::DataSource,
            bytes,
            &installation.artifact_sha256,
            budget,
            installation.component_handles,
        )?;
        Ok(Arc::new(Self {
            component,
            verifiers,
            budget,
            installation,
            lease: Lease::default(),
        }))
    }

    pub(crate) fn artifact(&self) -> &str {
        self.component.artifact()
    }
    pub(crate) fn id(&self) -> &str {
        &self.installation.declaration.plugin_id
    }

    pub(crate) fn open(self: &Arc<Self>) -> Result<WasmSourceSession> {
        self.lease.with_current(|| {
            let mut instance = self.component.instantiate()?;
            let world =
                instance.bind(|store, instance| DataSourceProvider::new(store, instance))?;
            let interface = world.onlyalpha_provider_source();
            let declaration = instance.call(|store| interface.call_metadata(store))?;
            if declaration != self.installation.declaration {
                return Err(source_failure("WASM_SOURCE_DECLARATION_MISMATCH"));
            }
            let configuration = &self.installation.configuration;
            let checked = instance
                .call(|store| interface.call_validate_config(store, configuration))?
                .map_err(guest_failure)?;
            if checked != self.installation.profile {
                return Err(source_failure("WASM_SOURCE_PROFILE_MISMATCH"));
            }
            let resource = instance
                .call(|store| interface.call_create(store, configuration))?
                .map_err(guest_failure)?;
            let actual =
                instance.call(|store| interface.source_session().call_profile(store, resource))?;
            if actual != checked {
                return Err(source_failure("WASM_SOURCE_PROFILE_MISMATCH"));
            }
            Ok(WasmSourceSession {
                definition: Arc::clone(self),
                world,
                instance,
                resource,
                verifiers: self
                    .verifiers
                    .iter()
                    .map(|(&world, artifact)| Ok((world, artifact.open(self.budget)?)))
                    .collect::<Result<_>>()?,
            })
        })
    }
}

pub struct WasmSourceSession {
    definition: Arc<SourceDefinition>,
    world: DataSourceProvider,
    instance: ProviderInstance,
    resource: ResourceAny,
    verifiers: BTreeMap<SourceVerifierWorld, SourceVerifier>,
}

impl WasmSourceSession {
    /// Return the installed session's checked daily formation and cache policy.
    pub fn historical_day_semantic(
        &mut self,
    ) -> Result<Option<(wit::BarSemantic, wit::HistoryPolicy)>> {
        self.definition.lease.with_current(|| {
            let actual = self.instance.call(|store| {
                self.world
                    .onlyalpha_provider_source()
                    .source_session()
                    .call_historical_day_semantic(store, self.resource)
            })?;
            let expected = match &self.definition.installation.configuration {
                Configuration::HistoricalDay(config) => Some((
                    wit::BarSemantic {
                        formation: wit::Formation::Day("SESSION_START".into()),
                        price: wit::PriceKind::Trade,
                        adjustment: config.adjustment,
                    },
                    config.history_policy,
                )),
                _ => None,
            };
            if expected != actual {
                return Err(source_failure("WASM_SOURCE_DAY_CONFIGURATION"));
            }
            Ok(actual)
        })
    }

    /// Resolve a default or explicitly selected probe target against this installation.
    pub fn probe_target(&self, requested: Option<&ProbeTarget>) -> Result<ProbeTarget> {
        probe::target(&self.definition.installation, requested)
    }

    /// I/O limits frozen at installation, including the deadline for a capture.
    pub fn io_budget(&self) -> IoBudget {
        self.definition.installation.io_budget
    }

    /// The original route table for passive observation decoding after reopening a store.
    pub fn observation_routes(&self) -> Routes {
        self.definition.installation.routes.clone()
    }

    pub fn profile(&self) -> &SourceProfile {
        &self.definition.installation.profile
    }

    pub fn trading_calendar(&mut self) -> Result<Option<Calendar>> {
        self.definition.lease.with_current(|| {
            self.instance.call(|store| {
                self.world
                    .onlyalpha_provider_source()
                    .source_session()
                    .call_trading_calendar(store, self.resource)
            })
        })
    }

    pub fn normalize_reference(&mut self, input: &ReferenceInput) -> Result<CapturedReference> {
        let installation = &self.definition.installation;
        let input = reference::freeze_input(input, installation)?;
        self.definition.lease.with_current(|| {
            let expected = self
                .verifiers
                .get_mut(&SourceVerifierWorld::Reference)
                .ok_or_else(|| source_failure("WASM_SOURCE_VERIFIER_REQUIRED"))?
                .reference(&installation.configuration, &input, &[])?;
            let result = self
                .instance
                .call(|store| {
                    self.world
                        .onlyalpha_provider_source()
                        .call_normalize_reference(store, &input)
                })?
                .map_err(guest_failure)?;
            reference::verify_output(
                &input,
                &expected,
                &result,
                installation.io_budget.output_bytes,
            )?;
            Ok(result)
        })
    }

    pub fn normalize_usdm_source_row(&mut self, input: &UsdmSourceInput) -> Result<SourceCutRow> {
        let installation = &self.definition.installation;
        if !matches!(&installation.configuration, Configuration::Usdm(_)) {
            return Err(source_failure("WASM_SOURCE_CAPABILITY"));
        }
        if input.raw.len() > installation.io_budget.response_bytes
            || input.raw_sha256 != sha256_hex(&input.raw)
        {
            return Err(source_failure("WASM_SOURCE_OBSERVATION_RELATION"));
        }
        self.definition.lease.with_current(|| {
            let result = self
                .instance
                .call(|store| {
                    self.world
                        .onlyalpha_provider_source()
                        .call_normalize_usdm_source_row(store, input)
                })?
                .map_err(guest_failure)?;
            market_facts::verify_usdm_row(
                input,
                &result,
                &installation.profile.identity.source_id,
                installation.io_budget.response_bytes,
            )?;
            Ok(result)
        })
    }

    pub fn start<'a, D: TransportDriver, C: IoClock>(
        &'a mut self,
        input: OperationRequest,
        driver: &'a mut D,
        clock: &'a C,
        recorder: Option<&'a mut dyn SourceRecorder>,
    ) -> Result<SourceOperation<'a, D, C>> {
        self.start_operation(input, driver, clock, recorder, None)
    }

    /// Start a recorded MARK or INDEX history request for the frozen USD-M selector.
    pub fn start_usdm_reference_history<'a, D: TransportDriver, C: IoClock>(
        &'a mut self,
        input: wit::UsdmHistoryRequest,
        binding: &UsdmReferenceHistoryBinding,
        driver: &'a mut D,
        clock: &'a C,
        recorder: &'a mut dyn SourceRecorder,
    ) -> Result<SourceOperation<'a, D, C>> {
        self.start_operation(
            OperationRequest::UsdmHistory(input),
            driver,
            clock,
            Some(recorder),
            Some(binding),
        )
    }

    fn start_operation<'a, D: TransportDriver, C: IoClock>(
        &'a mut self,
        mut input: OperationRequest,
        driver: &'a mut D,
        clock: &'a C,
        mut recorder: Option<&'a mut dyn SourceRecorder>,
        binding: Option<&UsdmReferenceHistoryBinding>,
    ) -> Result<SourceOperation<'a, D, C>> {
        let installation = &self.definition.installation;
        let kind = SourceKind::from(&input);
        if !installation
            .profile
            .capabilities
            .contains(&kind.capability())
        {
            return Err(source_failure("WASM_SOURCE_CAPABILITY"));
        }
        if kind.recorded() != recorder.is_some() {
            return Err(source_failure("WASM_SOURCE_RECORDER_SCOPE"));
        }
        let capture = recorder.as_ref().map(|owner| owner.capture_id().to_owned());
        if let Some(id) = &capture {
            crate::contract::validate_non_empty_id(id, "capture-id")?;
        }
        validate_request(&input)?;
        let usdm_reference_history =
            usdm_history_binding::ReferenceHistoryScope::open(&input, binding)?;
        let verifier = if kind.lookup() {
            check_lookup_scope(&installation.configuration, &input)?;
            Some(SourceVerifierWorld::Lookup)
        } else if kind == SourceKind::SpotReference {
            Some(SourceVerifierWorld::Reference)
        } else {
            None
        };
        let lookup_binding = if kind.historical_lookup() {
            Some(historical_lookup::binding(&self.definition)?)
        } else {
            None
        };
        let lookup_endpoint = lookup_binding
            .as_ref()
            .map(|_| historical_lookup::endpoint(&installation.routes))
            .transpose()?;
        let verifier = verifier
            .map(|world| {
                self.verifiers
                    .get_mut(&world)
                    .ok_or_else(|| source_failure("WASM_SOURCE_VERIFIER_REQUIRED"))
            })
            .transpose()?;
        let reference_read = reference::ReferenceRead::open(&mut input, installation)?;
        if kind.spot_market()
            && !matches!(&installation.configuration, Configuration::Spot(config)
                if installation.profile.identity.venue == "BINANCE"
                    && installation.profile.identity.market == "SPOT"
                    && installation.profile.identity.environment == config.environment)
        {
            return Err(source_failure("WASM_SOURCE_CONFIGURATION"));
        }
        trade::validate_input(&input, &installation.configuration)?;
        let trade_stream =
            trade_stream::TradeStreamTransport::open(&input, &installation.configuration)?;
        let reference_price =
            reference_price::ReferencePrice::open(&input, &installation.configuration)?;
        let spot_bars = bar::SpotBars::open(&input, &installation.configuration)?;
        let temporary = temporary::TemporaryBars::open(
            &input,
            &installation.configuration,
            clock.received_at_ns(),
        )?;
        let usdm_history = usdm_history::UsdmHistory::open(&input, installation)?;
        let daily = if let OperationRequest::FetchDay(query) = &input {
            Some(DailyFetch::open(installation, query, clock)?)
        } else {
            None
        };
        let probe = if let OperationRequest::Probe(selected) = &input {
            Some(probe::ProbeEvidence::open(installation, selected, clock)?)
        } else {
            None
        };
        let trade_pages = trade::TradePages::open(&input, &installation.configuration)?;
        let trade_cursor = if let OperationRequest::SpotTradeStream(stream) = &input {
            Some(self.definition.lease.with_current(|| {
                trade::TradeCursor::open(
                    stream,
                    recorder.as_deref_mut().expect("recorded source operation"),
                    &installation.profile.identity,
                    &installation.artifact_sha256,
                    &installation.configuration,
                    installation.io_budget.response_bytes,
                )
            })?)
        } else {
            None
        };
        let io = OperationIo::open(
            driver,
            clock,
            &installation.routes,
            &installation.queue,
            self.definition.lease.clone(),
            RouteUse::SourceRead,
            installation.io_budget,
        )?;
        let interface = self.world.onlyalpha_provider_source();
        let grant = self.instance.operation_authority()?;
        let resource = self.definition.lease.with_current(|| {
            self.instance
                .call(|store| {
                    interface.source_session().call_start(
                        store,
                        self.resource,
                        &input,
                        Resource::<SourceRead>::new_borrow(grant),
                    )
                })?
                .map_err(guest_failure)
        })?;
        Ok(SourceOperation {
            instance: &mut self.instance,
            interface,
            resource,
            input,
            kind,
            io,
            recorder,
            capture,
            profile: &installation.profile,
            artifact: &installation.artifact_sha256,
            routes_sha256: installation.routes.fingerprint(),
            lease: self.definition.lease.clone(),
            grant,
            configuration: &installation.configuration,
            verifier,
            probe,
            reference_read,
            lookup_binding,
            lookup_endpoint,
            lookup_reads: Vec::new(),
            daily,
            next: wit::StepInput::Next,
            latest: None,
            records: Vec::new(),
            delivered: 0,
            spot_bars,
            temporary,
            reference_price,
            usdm_history,
            usdm_reference_history,
            deferred_trade: None,
            trade_cursor,
            trade_stream,
            trade_pages,
            finished: false,
            closed: false,
            steps: u64::from(installation.io_budget.requests) * 8 + 8,
        })
    }
}

/// One confirmed raw observation and its exact, normalized facts. Capture identity is supplied
/// by the owning persistent store. The guest only proposes observation metadata and facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceObservation {
    pub routes_sha256: String,
    pub installation_sha256: Option<String>,
    pub usdm_reference_history: Option<UsdmReferenceHistoryEvidence>,
    pub capture: String,
    pub artifact: String,
    pub identity: wit::Identity,
    pub operation: OperationRequest,
    pub request: TransportRequest,
    pub raw: SourceRaw,
    pub value: wit::Observation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceRaw {
    Http(Response),
    Frame(StreamFrame),
}

pub trait SourceRecorder {
    fn capture_id(&self) -> &str;
    /// A confirmed receipt requires the owning recorder's durable Raw + facts append.
    fn append(&mut self, observation: &SourceObservation) -> Result<Receipt>;
    fn read_confirmed(&mut self, receipt: &Receipt) -> Result<SourceObservation>;
    /// Confirm coverage using the original requested selectors and every exact committed response.
    /// For a finite result this includes the provider's successful page boundaries and end proof.
    /// Independently proven empty is valid. Missing pages and unreadable/pending evidence must fail.
    fn finish(&mut self, request: &OperationRequest, receipts: &[Receipt]) -> Result<()>;
    /// Check the durable baseline, subscription, gap fill and current stream cut before Ready.
    fn confirm_stream_ready(
        &mut self,
        request: &OperationRequest,
        receipts: &[Receipt],
        checkpoint: Option<i64>,
    ) -> Result<()>;
}

#[derive(Debug)]
pub enum SourceOutput {
    Bar(Box<StreamEvent>),
    Facts(Vec<Fact>),
    Trades(TradeStreamEvent),
    Finished(OperationResult),
    HistoricalLookup {
        result: OperationResult,
        receipt: Receipt,
    },
    Stopped,
}

impl SourceOutput {
    /// 借用本次输出中的 K 线流事件，其他输出返回 None。
    pub fn bar_event(&self) -> Option<&StreamEvent> {
        match self {
            Self::Bar(event) => Some(event),
            _ => None,
        }
    }
}

pub struct SourceOperation<'a, D: TransportDriver, C> {
    instance: &'a mut ProviderInstance,
    interface: &'a wit::Guest,
    resource: ResourceAny,
    input: OperationRequest,
    profile: &'a SourceProfile,
    artifact: &'a str,
    routes_sha256: String,
    lease: Lease,
    grant: u32,
    configuration: &'a Configuration,
    verifier: Option<&'a mut SourceVerifier>,
    probe: Option<probe::ProbeEvidence<'a>>,
    reference_read: Option<reference::ReferenceRead>,
    lookup_binding: Option<String>,
    lookup_endpoint: Option<LookupEndpoint>,
    lookup_reads: Vec<ReadObservation>,
    daily: Option<DailyFetch<'a>>,
    kind: SourceKind,
    io: OperationIo<'a, D, C>,
    recorder: Option<&'a mut dyn SourceRecorder>,
    capture: Option<String>,
    next: wit::StepInput,
    latest: Option<(u32, TransportRequest, SourceRaw)>,
    records: Vec<RecordedSource>,
    delivered: u64,
    spot_bars: Option<bar::SpotBars>,
    temporary: Option<temporary::TemporaryBars>,
    reference_price: Option<reference_price::ReferencePrice>,
    usdm_history: Option<usdm_history::UsdmHistory>,
    usdm_reference_history: Option<usdm_history_binding::ReferenceHistoryScope>,
    trade_cursor: Option<trade::TradeCursor>,
    deferred_trade: Option<DeferredTrade>,
    trade_stream: Option<trade_stream::TradeStreamTransport>,
    trade_pages: Option<trade::TradePages>,
    finished: bool,
    closed: bool,
    steps: u64,
}

/// One original frame, held only while recovering strictly earlier trade IDs.
struct DeferredTrade {
    last_missing: i64,
    original: (u32, TransportRequest, SourceRaw),
}

struct RecordedSource {
    receipt: Receipt,
    facts: Vec<Fact>,
    received_at_ns: i64,
    event_ns: Option<i64>,
    preview: Option<Box<Bar>>,
    emitted_bars: usize,
}

fn append_confirmed(
    recorder: &mut dyn SourceRecorder,
    observation: &SourceObservation,
    previous: Option<&RecordedSource>,
) -> Result<Receipt> {
    let receipt = recorder.append(observation)?;
    if receipt.sequence == 0
        || !crate::is_valid_sha256_hex(&receipt.sha256)
        || previous.is_some_and(|row| row.receipt.sequence.checked_add(1) != Some(receipt.sequence))
        || recorder.read_confirmed(&receipt)? != *observation
    {
        return Err(source_failure("WASM_SOURCE_RECEIPT_RELATION"));
    }
    Ok(receipt)
}

struct DailyFetch<'a> {
    route: &'a str,
    request_body: serde_json::Value,
    producer_started_ns: i64,
}

impl<'a> DailyFetch<'a> {
    fn open(
        installation: &'a SourceInstallation,
        query: &DailyQuery,
        clock: &impl IoClock,
    ) -> Result<Self> {
        if !matches!(installation.configuration, Configuration::HistoricalDay(_)) {
            return Err(source_failure("WASM_SOURCE_DAY_CONFIGURATION"));
        }
        let route = installation
            .routes
            .unique_http_route(RouteUse::SourceRead, crate::io::Method::Post)
            .ok_or_else(|| source_failure("WASM_SOURCE_DAY_ROUTE"))?;
        let parameters: std::collections::BTreeMap<_, _> = query
            .parameters
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        if parameters.len() != query.parameters.len() {
            return Err(source_failure("WASM_SOURCE_DAY_QUERY"));
        }
        Ok(Self {
            route,
            request_body: serde_json::json!({"api_name": query.api, "params": parameters, "fields": query.fields}),
            producer_started_ns: clock.received_at_ns(),
        })
    }

    fn verify_request(&self, effect: &TransportRequest) -> Result<()> {
        let TransportRequest::Http(http) = effect else {
            return Err(source_failure("WASM_SOURCE_DAY_QUERY"));
        };
        if http.route().key != self.route
            || http.method() != crate::io::Method::Post
            || !http.query().is_empty()
        {
            return Err(source_failure("WASM_SOURCE_DAY_QUERY"));
        }
        // Only the three public Tushare fields belong to the guest request. Resolve duplicate
        // JSON keys here, before any driver can interpret a different query or inject a credential.
        let bytes = http.body().len();
        let body = onlyalpha_json::parse_value(
            http.body(),
            &onlyalpha_json::JsonLimits {
                max_input_bytes: bytes,
                max_output_bytes: bytes,
                max_depth: 2,
                max_nodes: bytes,
                max_object_members: bytes,
                max_errors: 1,
                max_number_bytes: 0,
                max_abs_exponent: None,
            },
        )
        .map_err(|_| source_failure("WASM_SOURCE_DAY_QUERY"))?;
        if body != self.request_body {
            return Err(source_failure("WASM_SOURCE_DAY_QUERY"));
        }
        Ok(())
    }

    fn seal(
        &self,
        original: &OperationRequest,
        day: &mut DailyObservation,
        raw: &SourceRaw,
    ) -> Result<()> {
        let (OperationRequest::FetchDay(query), SourceRaw::Http(response)) = (original, raw) else {
            return Err(source_failure("WASM_SOURCE_DAY_EVIDENCE"));
        };
        if query != &day.query
            || !(200..300).contains(&response.status)
            || response.bytes != day.bytes
            || sha256_hex(&response.bytes) != day.original_sha256
            || response.received_at_ns < self.producer_started_ns
        {
            return Err(source_failure("WASM_SOURCE_DAY_EVIDENCE"));
        }
        // DailyObservation uses the domain's microsecond UTC instant. Check transport ordering
        // above at full precision, then publish the host's two samples at the contract precision.
        let instant = |ns: i64| {
            onlyalpha_domain::time::OnlyTimestamp::from_unix_nanos(ns.into())
                .to_datetime()
                .map(|time| time.to_string())
                .map_err(|_| source_failure("WASM_SOURCE_DAY_EVIDENCE"))
        };
        day.producer_started = instant(self.producer_started_ns)?;
        day.received_at = instant(response.received_at_ns)?;
        Ok(())
    }
}

impl<D: TransportDriver, C: IoClock> SourceOperation<'_, D, C> {
    /// Pull exactly one output. A subsequent stream read is driven by the next caller pull.
    pub async fn next(&mut self) -> Result<SourceOutput> {
        if self.closed {
            return Err(source_failure("WASM_SOURCE_OPERATION_CLOSED"));
        }
        // Dropping an in-flight read invalidates the operation as well as the transport future.
        self.closed = true;
        let output = self.advance().await?;
        self.closed = matches!(
            output,
            SourceOutput::Finished(_)
                | SourceOutput::HistoricalLookup { .. }
                | SourceOutput::Stopped
        ) || (matches!(self.kind, SourceKind::Bars | SourceKind::TemporaryStream)
            && matches!(output.bar_event(), Some(StreamEvent::Lost(_))));
        Ok(output)
    }

    async fn advance(&mut self) -> Result<SourceOutput> {
        loop {
            self.io.check_current()?;
            if let Some(retry_at) = self
                .temporary
                .as_ref()
                .and_then(temporary::TemporaryBars::retry_at)
            {
                self.io.wait_until(retry_at).await?;
            }
            self.steps = self
                .steps
                .checked_sub(1)
                .ok_or_else(|| source_failure("WASM_SOURCE_STEP_LIMIT"))?;
            let input = std::mem::replace(&mut self.next, wit::StepInput::Next);
            let record = self
                .recorder
                .as_ref()
                .filter(|_| !self.kind.historical_lookup())
                .map(|_| Resource::<SourceRecord>::new_borrow(self.grant));
            let progress = self
                .instance
                .call(|store| {
                    self.interface.operation().call_step(
                        store,
                        self.resource,
                        &input,
                        Resource::<SourceRead>::new_borrow(self.grant),
                        record,
                    )
                })?
                .map_err(guest_failure)?;
            if self.deferred_trade.is_some()
                && !matches!(
                    progress,
                    wit::Progress::Transport(_) | wit::Progress::RecordObservation(_)
                )
            {
                return Err(source_failure("WASM_SOURCE_TRADE_GAP"));
            }
            match progress {
                wit::Progress::Transport(request) => {
                    if let Some(cursor) = &self.trade_cursor
                        && let Some((_, effect, raw)) = &self.latest
                        && self.deferred_trade.is_none()
                    {
                        let last_missing = cursor.deferred_frame_end(effect, raw)?;
                        let original = self.latest.take().expect("verified trade frame");
                        self.deferred_trade = Some(DeferredTrade {
                            last_missing,
                            original,
                        });
                    }
                    if self.deferred_trade.is_some() && !matches!(request.effect,crate::provider::broker::onlyalpha::provider::authority::TransportEffect::Http(_)){return Err(source_failure("WASM_SOURCE_TRADE_GAP"))}
                    if self.finished || (self.kind.recorded() && self.latest.is_some()) {
                        return Err(source_failure("WASM_SOURCE_OBSERVATION_MISSING"));
                    }
                    if self.pending_reference_delivery() {
                        return Err(source_failure("WASM_SOURCE_RECEIPT_ORDER"));
                    }
                    let probe_start = self.probe.as_ref().map(|evidence| {
                        (
                            self.io.received_at_ns(),
                            self.io.monotonic_ns(),
                            evidence.opening_request(&request.effect),
                        )
                    });
                    let bar_at = self.spot_bars.as_ref().map(|_| self.io.received_at_ns());
                    let clock = self.io.clock();
                    let usdm_reference_history = self.usdm_reference_history.as_mut();
                    let (transport, completion) = self
                        .io
                        .exchange_staged(
                            request,
                            |_, effect, _, _| {
                                if self.kind.lookup() {
                                    let TransportRequest::Http(http) = effect else {
                                        return Err(source_failure("WASM_SOURCE_LOOKUP_REQUEST"));
                                    };
                                    let expected = self
                                        .verifier
                                        .as_deref_mut()
                                        .ok_or_else(|| {
                                            source_failure("WASM_SOURCE_VERIFIER_REQUIRED")
                                        })?
                                        .lookup_next(
                                            self.configuration,
                                            self.lookup_endpoint.as_ref(),
                                            &self.input,
                                            &self.lookup_reads,
                                        )?;
                                    if expected.as_ref()
                                        != Some(&crate::io::WireRequest::from(http))
                                    {
                                        return Err(source_failure("WASM_SOURCE_LOOKUP_REQUEST"));
                                    }
                                }
                                if let Some(reference) = &self.reference_read {
                                    reference.verify_request(effect)?;
                                }
                                if let Some(stream) = &self.trade_stream {
                                    stream.check_request(effect, self.trade_cursor.as_ref())?;
                                    if let Some(pending) = &self.deferred_trade {
                                        self.trade_cursor
                                            .as_ref()
                                            .expect("deferred trade operation")
                                            .check_gap_request(effect, pending.last_missing)?;
                                    }
                                }
                                if let Some(pages) = &self.trade_pages {
                                    pages.check_request(effect, &self.input)?;
                                }
                                if let Some(reference) = &self.reference_price {
                                    reference.verify_request(effect)?;
                                }
                                if let Some(bars) = &self.spot_bars {
                                    bars.verify_request(effect)?;
                                }
                                if let Some(bars) = &self.temporary {
                                    bars.verify_request(effect, clock.received_at_ns())?;
                                }
                                if let Some(history) = &self.usdm_history {
                                    history.verify_request(effect)?;
                                }
                                if let Some(fetch) = &self.daily {
                                    fetch.verify_request(effect)?;
                                }
                                if let Some(evidence) = &self.probe {
                                    evidence.verify_request(
                                        effect,
                                        probe_start.and_then(|(_, _, open)| open),
                                    )?;
                                }
                                Ok(std::future::ready(Ok(())))
                            },
                            |driver, effect, deadline, limit, ()| {
                                if let Some(history) = usdm_reference_history {
                                    history.begin(clock.received_at_ns())?;
                                }
                                driver.start_read(effect, deadline, limit)
                            },
                        )
                        .await?;
                    let handle = match completion.outcome {
                        TransportResult::Opened(id) => Some(self.io.stream_handle(id)?),
                        _ => None,
                    };
                    if (self.kind.lookup() || self.reference_read.is_some())
                        && !matches!(completion.outcome, TransportResult::Http(_))
                    {
                        return Err(source_failure("WASM_SOURCE_FAILED_RESPONSE"));
                    }
                    if let (Some(bars), Some(actual)) = (&mut self.temporary, transport.as_ref()) {
                        if let (TransportRequest::Receive { stream }, TransportResult::Failed(_)) =
                            (actual, &completion.outcome)
                        {
                            self.io.release_stream(*stream);
                        }
                        if let Some(error) = bars.completed(
                            actual,
                            &completion.outcome,
                            handle,
                            self.io.monotonic_ns(),
                        )? {
                            return Ok(SourceOutput::Bar(Box::new(StreamEvent::Lost(error))));
                        }
                    }
                    if let (Some(stream), Some(actual)) =
                        (&mut self.trade_stream, transport.as_ref())
                    {
                        stream.completed(actual, &completion.outcome, handle)?;
                    }
                    if let (Some(reference), Some(actual)) =
                        (&mut self.reference_price, transport.as_ref())
                    {
                        reference.completed(actual, &completion.outcome, handle)?;
                    }
                    if let (Some(bars), Some(now), Some(actual)) =
                        (&mut self.spot_bars, bar_at, transport.as_ref())
                    {
                        bars.completed(actual, &completion.outcome, now, handle)?;
                    }
                    if let (Some(evidence), Some((at, mono, opening)), Some(actual)) =
                        (self.probe.as_mut(), probe_start, transport.as_ref())
                    {
                        evidence.record(
                            actual.clone(),
                            &completion,
                            opening,
                            at,
                            self.io.received_at_ns(),
                            (mono, self.io.monotonic_ns()),
                        )?;
                    }
                    self.latest = match (transport, &completion.outcome) {
                        (Some(transport), TransportResult::Http(response)) => {
                            if let TransportRequest::Http(http) = &transport {
                                if let Some(reference) = &mut self.reference_read {
                                    reference.observe(http, response)?;
                                }
                                if self.kind.lookup() {
                                    if response.status != 200 {
                                        return Err(source_failure("WASM_SOURCE_FAILED_RESPONSE"));
                                    }
                                    self.lookup_reads
                                        .push(ReadObservation::new(http, response.clone()));
                                }
                            }
                            Some((completion.id, transport, SourceRaw::Http(response.clone())))
                        }
                        (Some(transport), TransportResult::StreamMessage(frame)) => {
                            Some((completion.id, transport, SourceRaw::Frame(frame.clone())))
                        }
                        (None, TransportResult::Clock(_)) if self.daily.is_some() => {
                            self.latest.take()
                        }
                        _ => None,
                    };
                    self.next = wit::StepInput::Transport(completion);
                }
                wit::Progress::RecordObservation(observation) => {
                    if self.kind.historical_lookup() {
                        return Err(source_failure("WASM_SOURCE_LOOKUP_EVIDENCE"));
                    }
                    if let Some(pending) = &self.deferred_trade
                        && self.latest.is_none()
                    {
                        if observation.request_id != pending.original.0
                            || self
                                .trade_cursor
                                .as_ref()
                                .and_then(trade::TradeCursor::next_id)
                                != pending.last_missing.checked_add(1)
                        {
                            return Err(source_failure("WASM_SOURCE_TRADE_GAP"));
                        }
                        self.latest = self.deferred_trade.take().map(|p| p.original);
                    }
                    if let Some(error) = self
                        .lease
                        .clone()
                        .with_current(|| self.record(observation))?
                    {
                        return Ok(SourceOutput::Bar(Box::new(StreamEvent::Lost(error))));
                    }
                }
                wit::Progress::FinishRecording => {
                    if let Some(history) = &self.usdm_history {
                        history.require_complete()?;
                    }
                    if let Some(bars) = &self.spot_bars {
                        bars.require_complete()?;
                    }
                    if let Some(pages) = &self.trade_pages {
                        pages.require_complete()?;
                    }
                    self.records
                        .last()
                        .filter(|_| self.latest.is_none() && !self.finished)
                        .ok_or_else(|| source_failure("WASM_SOURCE_FINISH_RELATION"))?;
                    let receipts = self
                        .records
                        .iter()
                        .map(|row| row.receipt.clone())
                        .collect::<Vec<_>>();
                    self.lease.with_current(|| {
                        self.recorder
                            .as_mut()
                            .ok_or_else(|| source_failure("WASM_SOURCE_RECORDER_SCOPE"))?
                            .finish(&self.input, &receipts)
                    })?;
                    self.finished = true;
                    self.next = wit::StepInput::RecordingFinished;
                }
                wit::Progress::BarEvent(mut event) => {
                    if !matches!(self.kind, SourceKind::Bars | SourceKind::TemporaryStream) {
                        return Err(source_failure("WASM_SOURCE_RESULT_CATEGORY"));
                    }
                    let delivered = match &mut event.event {
                        StreamEvent::Closed(delivered) if delivered.bar.closed => Some(delivered),
                        StreamEvent::Preview(delivered) if !delivered.bar.closed => Some(delivered),
                        StreamEvent::Ready | StreamEvent::Recovering | StreamEvent::Lost(_) => None,
                        _ => return Err(source_failure("WASM_SOURCE_FACT_RELATION")),
                    };
                    if self.kind.recorded() {
                        if let Some(delivered) = delivered {
                            self.deliver_bar(&event.receipts, delivered)?;
                        } else if matches!(event.event, StreamEvent::Ready) {
                            self.spot_bars
                                .as_ref()
                                .ok_or_else(|| source_failure("WASM_SOURCE_RESULT_CATEGORY"))?
                                .require_ready()?;
                            if self
                                .records
                                .iter()
                                .any(|row| row.emitted_bars != row.facts.len())
                            {
                                return Err(source_failure("WASM_SOURCE_BAR_GAP"));
                            }
                            self.confirm_stream_ready(&event.receipts, None)?;
                        }
                    } else if !event.receipts.is_empty() {
                        return Err(source_failure("WASM_SOURCE_RECORDER_SCOPE"));
                    } else {
                        self.io.with_current(|| {
                            self.temporary
                                .as_mut()
                                .ok_or_else(|| source_failure("WASM_SOURCE_RESULT_CATEGORY"))?
                                .verify_event(&mut event.event, self.io.monotonic_ns())
                        })?;
                    }
                    return Ok(SourceOutput::Bar(Box::new(event.event)));
                }
                wit::Progress::Facts(observed) => {
                    if !matches!(self.kind, SourceKind::Facts | SourceKind::ReferenceTicks) {
                        return Err(source_failure("WASM_SOURCE_RESULT_CATEGORY"));
                    }
                    if self.kind == SourceKind::ReferenceTicks
                        && !matches!(observed.facts.as_slice(), [Fact::ReferenceTick(_)])
                    {
                        return Err(source_failure("WASM_SOURCE_FACT_RELATION"));
                    }
                    self.confirm_next(&observed.receipts, &observed.facts)?;
                    return Ok(SourceOutput::Facts(observed.facts));
                }
                wit::Progress::TradeEvent(mut event) => {
                    if self.trade_cursor.is_none() {
                        return Err(source_failure("WASM_SOURCE_RESULT_CATEGORY"));
                    }
                    if !event.observed.facts.is_empty() {
                        self.confirm_next(&event.observed.receipts, &event.observed.facts)?;
                    } else if !event.observed.receipts.is_empty() {
                        self.confirm_facts(&event.observed.receipts, &[])?;
                    }
                    let cursor = self.trade_cursor.as_mut().expect("trade operation");
                    let checkpoint = cursor.deliver(&event)?;
                    let subscription = self.trade_stream.as_mut().expect("trade subscription");
                    if event.state == wit::TradeContinuity::Lost {
                        subscription.reported_lost();
                    } else if event.state == wit::TradeContinuity::Ready {
                        subscription.require_ready()?;
                        self.confirm_stream_ready(&event.observed.receipts, checkpoint)?;
                    }
                    event.checkpoint_id = checkpoint;
                    return Ok(SourceOutput::Trades(event));
                }
                wit::Progress::Done(mut result) => {
                    let mut verifier = self.verifier.take();
                    let checked = self
                        .io
                        .with_current(|| self.confirm_result(&mut result, verifier.as_deref_mut()));
                    self.verifier = verifier;
                    checked?;
                    if self.kind.historical_lookup() {
                        let receipt = self.confirm_historical_lookup()?;
                        return Ok(SourceOutput::HistoricalLookup { result, receipt });
                    }
                    return Ok(SourceOutput::Finished(result));
                }
                wit::Progress::Stopped if self.pending_reference_delivery() => {
                    return Err(source_failure("WASM_SOURCE_RECEIPT_ORDER"));
                }
                wit::Progress::Stopped if self.latest.is_none() || !self.kind.recorded() => {
                    return Ok(SourceOutput::Stopped);
                }
                wit::Progress::Stopped => {
                    return Err(source_failure("WASM_SOURCE_OBSERVATION_MISSING"));
                }
            }
        }
    }

    fn record(&mut self, value: wit::Observation) -> Result<Option<wit::SourceError>> {
        let recorder = self
            .recorder
            .as_mut()
            .filter(|_| !self.finished)
            .ok_or_else(|| source_failure("WASM_SOURCE_RECORDER_SCOPE"))?;
        let (request_id, request, raw) = self
            .latest
            .take()
            .filter(|(id, _, _)| *id == value.request_id)
            .ok_or_else(|| source_failure("WASM_SOURCE_OBSERVATION_RELATION"))?;
        if matches!(&raw, SourceRaw::Frame(frame) if frame.kind == crate::io::FrameKind::Binary)
            && !value.facts.is_empty()
        {
            return Err(source_failure("WASM_SOURCE_BINARY_FACTS"));
        }
        let scope = selected_instrument(&self.input);
        let usdm_reference_history = self
            .usdm_reference_history
            .as_mut()
            .map(usdm_history_binding::ReferenceHistoryScope::evidence)
            .transpose()?;
        let mut observation = SourceObservation {
            capture: self
                .capture
                .clone()
                .ok_or_else(|| source_failure("WASM_SOURCE_CAPTURE"))?,
            artifact: self.artifact.to_owned(),
            routes_sha256: self.routes_sha256.clone(),
            installation_sha256: None,
            usdm_reference_history,
            identity: self.profile.identity.clone(),
            operation: self.input.clone(),
            request,
            raw,
            value,
        };
        let mut failed = match &observation.raw {
            SourceRaw::Http(response) if self.kind.spot_market() || self.usdm_history.is_some() => {
                response.status != 200
            }
            SourceRaw::Http(response) => !(200..300).contains(&response.status),
            SourceRaw::Frame(frame) => frame.kind == crate::io::FrameKind::Binary,
        };
        if failed && !observation.value.facts.is_empty() {
            return Err(source_failure("WASM_SOURCE_FACT_FROM_FAILED_RESPONSE"));
        }
        if let Some(reference) = &mut self.reference_price {
            failed = !reference.verify_observation(&mut observation)?;
        }
        let failed_reference_time = match (&observation.usdm_reference_history, &observation.raw) {
            (Some(history), SourceRaw::Http(response)) => {
                response.received_at_ns < history.request_started_at_ns
            }
            (Some(_), _) => true,
            (None, _) => false,
        };
        let raw_error = if failed_reference_time {
            observation.value.facts.clear();
            Some(source_failure("WASM_SOURCE_USDM_OBSERVATION_TIME"))
        } else if let Some(history) = &mut self.usdm_history {
            history.verify_page(&observation)?
        } else {
            for fact in &observation.value.facts {
                fact_in_scope(fact, scope, &self.profile.identity.source_id)?;
                fact_for_request(fact, &self.input)?;
            }
            None
        };
        if self.spot_bars.is_none()
            && let [Fact::Bar(bar)] = observation.value.facts.as_slice()
            && let Some(claimed) = observation.value.event_ns
            && claimed != event_nanos(&bar.event_at)?
        {
            return Err(source_failure("WASM_SOURCE_BAR_TIMING"));
        }
        let bar_observation = if let Some(bars) = &self.spot_bars {
            Some(bars.verify_observation(&mut observation)?)
        } else {
            None
        };
        let emitted_bars = if !failed && let Some(bars) = &self.spot_bars {
            bars.confirmed_overlap(&observation)?
        } else {
            0
        };
        let trade_update = if !failed && let Some(cursor) = &self.trade_cursor {
            Some(cursor.check_observation(&mut observation)?)
        } else {
            None
        };
        if !failed
            && let (Some(stream), SourceRaw::Frame(_)) = (&self.trade_stream, &observation.raw)
        {
            stream.verify_frame(&observation)?;
        }
        let page_update = if failed {
            None
        } else if let Some(pages) = &self.trade_pages {
            Some(pages.check(&mut observation)?)
        } else {
            if let OperationRequest::SpotFacts((instrument, wit::SpotFactFamily::Trades)) =
                &self.input
            {
                trade::check_trade_frame(&mut observation, instrument)?;
            }
            None
        };
        let receipt = match append_confirmed(*recorder, &observation, self.records.last()) {
            Ok(receipt) => receipt,
            Err(_) if self.kind == SourceKind::Bars => return Ok(Some(bar::evidence_error())),
            Err(error) => return Err(error),
        };
        let preview = if let (Some(bars), Some(checked)) = (&mut self.spot_bars, bar_observation) {
            bars.confirm_overlap(&observation, emitted_bars);
            match bars.confirm(checked) {
                Ok(preview) => preview,
                Err(error) if self.kind == SourceKind::Bars => return Ok(Some(error)),
                Err(error) => return Err(guest_failure(error)),
            }
        } else {
            None
        };
        if failed {
            return Err(source_failure("WASM_SOURCE_FAILED_RESPONSE"));
        }
        if let Some(error) = raw_error {
            return Err(error);
        }
        if let (Some(stream), SourceRaw::Frame(_)) = (&mut self.trade_stream, &observation.raw) {
            stream.confirm_frame(&observation);
        }
        if let Some(update) = trade_update {
            self.trade_cursor
                .as_mut()
                .expect("trade operation")
                .confirm(update, &observation.value.facts);
        }
        if let Some(next) = page_update {
            self.trade_pages = Some(next);
        }
        let received_at_ns = match observation.raw {
            SourceRaw::Http(raw) => raw.received_at_ns,
            SourceRaw::Frame(raw) => raw.received_at_ns,
        };
        self.records.push(RecordedSource {
            receipt: receipt.clone(),
            facts: observation.value.facts,
            received_at_ns,
            event_ns: observation.value.event_ns,
            preview,
            emitted_bars,
        });
        self.next = wit::StepInput::Recorded(wit::ConfirmedObservation {
            request_id,
            receipt,
        });
        Ok(None)
    }

    fn pending_reference_delivery(&self) -> bool {
        self.kind == SourceKind::ReferenceTicks
            && self
                .records
                .last()
                .is_some_and(|row| row.receipt.sequence > self.delivered && !row.facts.is_empty())
    }

    fn confirm_facts(&self, receipts: &[Receipt], facts: &[Fact]) -> Result<()> {
        if self.confirmed_facts(receipts)?.into_iter().ne(facts.iter()) {
            return Err(source_failure("WASM_SOURCE_FACT_RELATION"));
        }
        Ok(())
    }

    fn confirm_next(&mut self, receipts: &[Receipt], facts: &[Fact]) -> Result<()> {
        self.confirm_facts(receipts, facts)?;
        self.delivered = verified_delivery_cut(&self.records, self.delivered, receipts)?;
        Ok(())
    }

    fn deliver_bar(
        &mut self,
        receipts: &[Receipt],
        delivered: &mut wit::DeliveredBar,
    ) -> Result<()> {
        if self.latest.is_some() {
            return Err(source_failure("WASM_SOURCE_RECEIPT_MISSING"));
        }
        let (last, preceding) = receipts
            .split_last()
            .ok_or_else(|| source_failure("WASM_SOURCE_RECEIPT_MISSING"))?;
        let mut previous = self.delivered;
        for receipt in preceding {
            let row = self.recorded(receipt)?;
            if receipt.sequence <= previous || !row.facts.is_empty() {
                return Err(source_failure("WASM_SOURCE_RECEIPT_ORDER"));
            }
            previous = receipt.sequence;
        }
        if last.sequence <= previous {
            return Err(source_failure("WASM_SOURCE_RECEIPT_ORDER"));
        }
        let cut = verified_delivery_cut(&self.records, self.delivered, receipts)?;
        let index = self
            .records
            .binary_search_by_key(&last.sequence, |row| row.receipt.sequence)
            .map_err(|_| source_failure("WASM_SOURCE_RECEIPT_RELATION"))?;
        let row = &mut self.records[index];
        if row.receipt != *last {
            return Err(source_failure("WASM_SOURCE_RECEIPT_RELATION"));
        }
        if delivered.bar.closed {
            if !matches!(row.facts.get(row.emitted_bars),Some(Fact::Bar(expected)) if expected==&delivered.bar)
            {
                return Err(source_failure("WASM_SOURCE_FACT_RELATION"));
            }
            row.emitted_bars += 1;
        } else if row.preview.as_deref() != Some(&delivered.bar) {
            return Err(source_failure("WASM_SOURCE_FACT_RELATION"));
        }
        if row.emitted_bars == row.facts.len() {
            self.delivered = cut;
        }
        delivered.received_ns = row.received_at_ns;
        delivered.timing = row.event_ns.map(|event_ns| wit::Timing {
            event_ns,
            ingest_ns: row.received_at_ns,
        });
        self.spot_bars
            .as_mut()
            .ok_or_else(|| source_failure("WASM_SOURCE_RESULT_CATEGORY"))?
            .delivered(&delivered.bar)
    }

    fn confirm_stream_ready(
        &mut self,
        receipts: &[Receipt],
        checkpoint: Option<i64>,
    ) -> Result<()> {
        self.confirmed_facts(receipts)?;
        if self.records.last().map(|row| &row.receipt) != receipts.last() {
            return Err(source_failure("WASM_SOURCE_RECEIPT_RELATION"));
        }
        self.lease.with_current(|| {
            self.recorder
                .as_mut()
                .ok_or_else(|| source_failure("WASM_SOURCE_RECORDER_SCOPE"))?
                .confirm_stream_ready(&self.input, receipts, checkpoint)
        })
    }

    fn recorded(&self, receipt: &Receipt) -> Result<&RecordedSource> {
        self.records
            .binary_search_by_key(&receipt.sequence, |row| row.receipt.sequence)
            .ok()
            .map(|index| &self.records[index])
            .filter(|row| &row.receipt == receipt)
            .ok_or_else(|| source_failure("WASM_SOURCE_RECEIPT_RELATION"))
    }

    fn confirmed_facts(&self, receipts: &[Receipt]) -> Result<Vec<&Fact>> {
        if receipts.is_empty() || self.latest.is_some() {
            return Err(source_failure("WASM_SOURCE_RECEIPT_MISSING"));
        }
        let mut previous = 0;
        let mut actual = Vec::new();
        for receipt in receipts {
            if receipt.sequence <= previous {
                return Err(source_failure("WASM_SOURCE_RECEIPT_ORDER"));
            }
            let recorded = self.recorded(receipt)?;
            previous = receipt.sequence;
            actual.extend(recorded.facts.iter());
        }
        Ok(actual)
    }

    fn confirm_result(
        &self,
        result: &mut OperationResult,
        verifier: Option<&mut SourceVerifier>,
    ) -> Result<()> {
        let finite = matches!(
            self.kind,
            SourceKind::History
                | SourceKind::Trades
                | SourceKind::Suffix
                | SourceKind::UsdmHistory
                | SourceKind::ReferencePrice
        );
        if finite && (!self.finished || self.latest.is_some()) {
            return Err(source_failure("WASM_SOURCE_FINISH_RELATION"));
        }
        match (&self.kind, &mut *result) {
            (SourceKind::History, OperationResult::Bars(bars)) => {
                self.all_facts(bars.iter().cloned().map(Fact::Bar))
            }
            (SourceKind::TemporaryHistory, OperationResult::Bars(bars)) => self
                .temporary
                .as_ref()
                .ok_or_else(|| source_failure("WASM_SOURCE_RESULT_CATEGORY"))?
                .verify_history(bars),
            (SourceKind::Trades | SourceKind::Suffix, OperationResult::Trades(trades)) => {
                if self
                    .records
                    .iter()
                    .map(|row| &row.receipt)
                    .ne(&trades.receipts)
                {
                    return Err(source_failure("WASM_SOURCE_RECEIPT_RELATION"));
                }
                let facts = trades
                    .trades
                    .iter()
                    .cloned()
                    .map(Fact::Trade)
                    .collect::<Vec<_>>();
                self.confirm_facts(&trades.receipts, &facts)?;
                self.all_facts(facts.into_iter())?;
                match (&self.input, &trades.coverage) {
                    (OperationRequest::SpotTradeHistory(_), wit::TradeCoverage::ObservedWindow) => {
                        Ok(())
                    }
                    (
                        OperationRequest::SpotTradeSuffix(input),
                        wit::TradeCoverage::ExactSuffix((first, last)),
                    ) if input.first_id == *first && input.last_id == *last => Ok(()),
                    _ => Err(source_failure("WASM_SOURCE_TRADE_GAP")),
                }
            }
            (
                SourceKind::UsdmHistory | SourceKind::ReferencePrice,
                OperationResult::Facts(observed),
            ) => {
                if self.usdm_history.is_some()
                    && self
                        .records
                        .iter()
                        .map(|row| &row.receipt)
                        .ne(&observed.receipts)
                {
                    return Err(source_failure("WASM_SOURCE_RECEIPT_RELATION"));
                }
                self.confirm_facts(&observed.receipts, &observed.facts)?;
                self.all_facts(observed.facts.iter().cloned())
            }
            (SourceKind::Instruments, OperationResult::Instruments(_))
            | (SourceKind::Quotes, OperationResult::Quotes(_))
            | (SourceKind::Securities, OperationResult::HistoricalSecurities(_))
            | (SourceKind::Calendar, OperationResult::HistoricalCalendar(_)) => {
                let verifier =
                    verifier.ok_or_else(|| source_failure("WASM_SOURCE_VERIFIER_REQUIRED"))?;
                let reads = &self.lookup_reads;
                if reads.is_empty()
                    || verifier
                        .lookup_next(
                            self.configuration,
                            self.lookup_endpoint.as_ref(),
                            &self.input,
                            reads,
                        )?
                        .is_some()
                    || &verifier.lookup_result(
                        self.configuration,
                        self.lookup_endpoint.as_ref(),
                        &self.input,
                        reads,
                    )? != result
                {
                    return Err(source_failure("WASM_SOURCE_LOOKUP_EVIDENCE"));
                }
                check_lookup_output(self.configuration, &self.input, result)
            }
            (SourceKind::Day, OperationResult::RawDay(day)) => {
                let (_, _, raw) = self
                    .latest
                    .as_ref()
                    .ok_or_else(|| source_failure("WASM_SOURCE_DAY_EVIDENCE"))?;
                self.daily
                    .as_ref()
                    .ok_or_else(|| source_failure("WASM_SOURCE_DAY_CONFIGURATION"))?
                    .seal(&self.input, day, raw)
            }
            (SourceKind::SpotReference, OperationResult::Reference(capture)) => {
                let reference = self
                    .reference_read
                    .as_ref()
                    .expect("Spot Reference operation");
                let input = reference.spot_input()?;
                let expected = verifier
                    .ok_or_else(|| source_failure("WASM_SOURCE_VERIFIER_REQUIRED"))?
                    .reference(self.configuration, &input, reference.wire_observations())?;
                reference::verify_output(&input, &expected, capture, reference.output_limit)
            }
            (SourceKind::UsdmReference, OperationResult::RawReference(parts)) => {
                let expected = self
                    .reference_read
                    .as_ref()
                    .expect("USD-M Reference operation")
                    .raw_parts()?;
                if parts.as_slice() != expected {
                    return Err(source_failure("WASM_SOURCE_REFERENCE_EVIDENCE"));
                }
                Ok(())
            }
            (SourceKind::Probe, OperationResult::Probe(report)) => self
                .probe
                .as_ref()
                .ok_or_else(|| source_failure("WASM_SOURCE_PROBE_RELATION"))?
                .verify(report, self.io.received_at_ns(), self.io.monotonic_ns()),
            _ => Err(source_failure("WASM_SOURCE_RESULT_CATEGORY")),
        }
    }

    fn all_facts(&self, facts: impl Iterator<Item = Fact>) -> Result<()> {
        if self
            .records
            .iter()
            .flat_map(|row| row.facts.iter())
            .ne(facts.collect::<Vec<_>>().iter())
        {
            return Err(source_failure("WASM_SOURCE_FACT_RELATION"));
        }
        Ok(())
    }
}

fn check_lookup_scope(configuration: &Configuration, request: &OperationRequest) -> Result<()> {
    let (symbols, empty_allowed) = match (configuration, request) {
        (Configuration::Spot(_), OperationRequest::Instruments(symbols)) => (symbols, true),
        (Configuration::Spot(_), OperationRequest::Quotes(symbols)) => (symbols, false),
        (Configuration::HistoricalDay(_), OperationRequest::HistoricalSecurities(_)) => {
            return Ok(());
        }
        (Configuration::HistoricalDay(config), OperationRequest::HistoricalCalendar(request)) => {
            return historical_lookup::check_calendar_request(config, request);
        }
        _ => return Err(source_failure("WASM_SOURCE_CAPABILITY")),
    };
    if symbols.len() > 25
        || (!empty_allowed && symbols.is_empty())
        || symbols
            .iter()
            .any(|symbol| !market_facts::valid_binance_symbol(symbol))
        || symbols.iter().collect::<BTreeSet<_>>().len() != symbols.len()
    {
        return Err(source_failure("WASM_SOURCE_LOOKUP_REQUEST"));
    }
    Ok(())
}

fn check_lookup_output(
    configuration: &Configuration,
    request: &OperationRequest,
    result: &OperationResult,
) -> Result<()> {
    let error = || source_failure("WASM_SOURCE_LOOKUP_EVIDENCE");
    let mut seen = BTreeSet::new();
    match (request, result) {
        (OperationRequest::Instruments(symbols), OperationResult::Instruments(rows)) => {
            if rows.iter().any(|row| {
                !market_facts::valid_spot_instrument(row)
                    || (!symbols.is_empty() && !symbols.contains(&row.raw_symbol))
                    || !seen.insert(row.id.as_str())
            }) {
                return Err(error());
            }
        }
        (OperationRequest::Quotes(symbols), OperationResult::Quotes(rows)) => {
            for row in rows {
                let symbol = row.instrument.strip_suffix(".BINANCE").ok_or_else(error)?;
                let price = market_facts::wire_decimal_text(&row.last).map_err(|_| error())?;
                market_facts::wire_decimal_text(&row.change_percent).map_err(|_| error())?;
                if !symbols.iter().any(|requested| requested == symbol)
                    || !seen.insert(symbol)
                    || row.event_ns <= 0
                    || price.is_negative()
                    || price.is_zero()
                {
                    return Err(error());
                }
            }
        }
        (
            OperationRequest::HistoricalSecurities(requested),
            OperationResult::HistoricalSecurities(securities),
        ) => {
            let Configuration::HistoricalDay(config) = configuration else {
                return Err(error());
            };
            if securities.scope != *requested {
                return Err(error());
            }
            historical_lookup::check_securities(config, &securities.rows)?;
        }
        (
            OperationRequest::HistoricalCalendar(request),
            OperationResult::HistoricalCalendar(calendar),
        ) => {
            historical_lookup::check_calendar_result(request, calendar)?;
        }
        _ => return Err(error()),
    }
    Ok(())
}

fn verified_delivery_cut(
    records: &[RecordedSource],
    previous: u64,
    receipts: &[Receipt],
) -> Result<u64> {
    let first_receipt = receipts
        .first()
        .ok_or_else(|| source_failure("WASM_SOURCE_RECEIPT_MISSING"))?;
    if first_receipt.sequence <= previous {
        return Err(source_failure("WASM_SOURCE_RECEIPT_ORDER"));
    }
    let through = receipts.last().expect("nonempty receipts").sequence;
    let first = records.partition_point(|row| row.receipt.sequence <= previous);
    let end = records.partition_point(|row| row.receipt.sequence <= through);
    if records[first..end].iter().any(|row| {
        row.emitted_bars < row.facts.len()
            && receipts
                .binary_search_by_key(&row.receipt.sequence, |receipt| receipt.sequence)
                .is_err()
    }) {
        return Err(source_failure("WASM_SOURCE_RECEIPT_ORDER"));
    }
    Ok(through)
}

#[cfg(test)]
#[path = "tests/source_delivery_tests.rs"]
mod delivery_tests;

impl<D: TransportDriver, C> Drop for SourceOperation<'_, D, C> {
    fn drop(&mut self) {
        let _ = self
            .instance
            .call(|store| self.resource.resource_drop(store));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceKind {
    Instruments,
    Quotes,
    History,
    Bars,
    Facts,
    Trades,
    ReferenceTicks,
    Suffix,
    TradeStream,
    ReferencePrice,
    TemporaryHistory,
    TemporaryStream,
    Securities,
    Calendar,
    Day,
    UsdmHistory,
    SpotReference,
    UsdmReference,
    Probe,
}

impl From<&OperationRequest> for SourceKind {
    fn from(request: &OperationRequest) -> Self {
        match request {
            OperationRequest::Instruments(_) => Self::Instruments,
            OperationRequest::Quotes(_) => Self::Quotes,
            OperationRequest::History(_) => Self::History,
            OperationRequest::StreamBars(_) => Self::Bars,
            OperationRequest::SpotFacts((_, wit::SpotFactFamily::Trades)) => Self::Facts,
            OperationRequest::SpotFacts((_, wit::SpotFactFamily::ReferencePrices)) => {
                Self::ReferenceTicks
            }
            OperationRequest::SpotTradeHistory(_) => Self::Trades,
            OperationRequest::SpotTradeSuffix(_) => Self::Suffix,
            OperationRequest::SpotTradeStream(_) => Self::TradeStream,
            OperationRequest::SpotReferencePrice(_) => Self::ReferencePrice,
            OperationRequest::TemporaryHistory(_) => Self::TemporaryHistory,
            OperationRequest::TemporaryStream(_) => Self::TemporaryStream,
            OperationRequest::HistoricalSecurities(_) => Self::Securities,
            OperationRequest::HistoricalCalendar(_) => Self::Calendar,
            OperationRequest::FetchDay(_) => Self::Day,
            OperationRequest::UsdmHistory(_) => Self::UsdmHistory,
            OperationRequest::CaptureSpotReference(_) => Self::SpotReference,
            OperationRequest::FetchUsdmPublicReference => Self::UsdmReference,
            OperationRequest::Probe(_) => Self::Probe,
        }
    }
}

impl SourceKind {
    fn lookup(self) -> bool {
        matches!(self, Self::Instruments | Self::Quotes) || self.historical_lookup()
    }
    fn historical_lookup(self) -> bool {
        matches!(self, Self::Securities | Self::Calendar)
    }
    fn spot_market(self) -> bool {
        matches!(
            self,
            Self::History
                | Self::Bars
                | Self::TemporaryHistory
                | Self::TemporaryStream
                | Self::Facts
                | Self::Trades
                | Self::Suffix
                | Self::TradeStream
                | Self::ReferencePrice
                | Self::ReferenceTicks
        )
    }

    fn recorded(self) -> bool {
        matches!(
            self,
            Self::History
                | Self::Bars
                | Self::Facts
                | Self::Trades
                | Self::Suffix
                | Self::TradeStream
                | Self::ReferencePrice
                | Self::ReferenceTicks
                | Self::UsdmHistory
                | Self::Securities
                | Self::Calendar
        )
    }

    fn capability(self) -> wit::Capability {
        use wit::Capability as Cap;
        match self {
            Self::Instruments => Cap::Instruments,
            Self::Quotes => Cap::Quotes,
            Self::History => Cap::History,
            Self::Bars => Cap::StreamBars,
            Self::Facts | Self::Trades | Self::Suffix | Self::TradeStream => Cap::SpotTrades,
            Self::ReferencePrice | Self::ReferenceTicks => Cap::SpotReferencePrice,
            Self::TemporaryHistory => Cap::TemporaryHistory,
            Self::TemporaryStream => Cap::TemporaryStream,
            Self::Securities | Self::Calendar | Self::Day => Cap::HistoricalDay,
            Self::UsdmHistory => Cap::UsdmHistory,
            Self::SpotReference => Cap::ReferenceCapture,
            Self::UsdmReference => Cap::UsdmReference,
            Self::Probe => Cap::Probe,
        }
    }
}

fn check_configuration(
    configuration: &Configuration,
    profile: &SourceProfile,
    budget: IoBudget,
) -> Result<()> {
    let valid = match configuration {
        Configuration::Spot(value) => {
            value.environment == profile.identity.environment
                && value.timeout_ns > 0
                && budget.timeout_ns <= value.timeout_ns
                && budget.response_bytes <= value.max_response_bytes as usize
                && value.rest_page_size > 0
                && value.resume_max_bars == profile.resume_max_bars
        }
        Configuration::Usdm(value) => {
            usdm_history::rest_authority(&value.rest_base_url).is_ok()
                && value.timeout_ns > 0
                && budget.timeout_ns <= value.timeout_ns
                && budget.response_bytes <= value.max_response_bytes as usize
                && value.rest_page_size > 0
        }
        Configuration::HistoricalDay(value) => value.venue == profile.identity.venue,
    };
    if !valid || profile.identity.source_id.is_empty() {
        return Err(source_failure("WASM_SOURCE_CONFIGURATION"));
    }
    Ok(())
}

fn validate_request(request: &OperationRequest) -> Result<()> {
    let window = match request {
        OperationRequest::History(input)
        | OperationRequest::TemporaryHistory(input)
        | OperationRequest::TemporaryStream((input, _))
        | OperationRequest::StreamBars((input, _)) => {
            if input.minutes == 0 {
                return Err(source_failure("WASM_SOURCE_HISTORY_MINUTES"));
            }
            Some((input.start_ms, input.end_ms))
        }
        OperationRequest::SpotTradeHistory(input) => Some((input.start_ms, input.end_ms)),
        OperationRequest::UsdmHistory(input) => Some((input.start_ms, input.end_ms)),
        OperationRequest::SpotTradeSuffix(input)
            if input.first_id < 0 || input.first_id > input.last_id =>
        {
            return Err(source_failure("WASM_SOURCE_TRADE_GAP"));
        }
        _ => None,
    };
    if window.is_some_and(|(start, end)| start < 0 || end <= start) {
        return Err(source_failure("WASM_SOURCE_HISTORY_RANGE"));
    }
    Ok(())
}

fn selected_instrument(request: &OperationRequest) -> Option<&str> {
    let instrument = match request {
        OperationRequest::History(input)
        | OperationRequest::TemporaryHistory(input)
        | OperationRequest::TemporaryStream((input, _))
        | OperationRequest::StreamBars((input, _)) => &input.instrument,
        OperationRequest::SpotFacts((instrument, _))
        | OperationRequest::SpotReferencePrice(instrument) => instrument,
        OperationRequest::SpotTradeHistory(input) => &input.instrument,
        OperationRequest::SpotTradeSuffix(input) => &input.instrument,
        OperationRequest::SpotTradeStream(input) => &input.instrument,
        OperationRequest::UsdmHistory(input) => &input.instrument,
        _ => return None,
    };
    Some(&instrument.id)
}

fn fact_in_scope(fact: &Fact, instrument: Option<&str>, source: &str) -> Result<()> {
    let (actual_instrument, valid_source) = match fact {
        Fact::Bar(fact) => (&fact.instrument, true),
        Fact::Trade(fact) => (
            &fact.instrument,
            fact.source == market_facts::SPOT_FACT_SOURCE,
        ),
        Fact::ReferencePrice(fact) => (&fact.instrument, fact.lineage.source == source),
        Fact::Funding(fact) => (&fact.instrument, fact.lineage.source == source),
        Fact::ReferenceTick(fact) => (
            &fact.instrument,
            fact.source == market_facts::SPOT_FACT_SOURCE,
        ),
    };
    if instrument.is_some_and(|value| value != actual_instrument) || !valid_source {
        return Err(source_failure("WASM_SOURCE_FACT_SCOPE"));
    }
    Ok(())
}

fn fact_for_request(fact: &Fact, request: &OperationRequest) -> Result<()> {
    use onlyalpha_domain::time::OnlyTimestamp;
    if let Fact::Bar(bar) = fact {
        market_facts::validate_bar(bar)?;
    }
    let valid = match (request, fact) {
        (
            OperationRequest::History(input) | OperationRequest::TemporaryHistory(input),
            Fact::Bar(bar),
        ) => {
            let lower = OnlyTimestamp::from_unix_millis(input.start_ms.into());
            let upper = OnlyTimestamp::from_unix_millis(input.end_ms.into());
            let coverage_start = OnlyTimestamp::from_datetime(instant(&bar.start)?);
            let coverage_end = OnlyTimestamp::from_datetime(instant(&bar.end)?);
            bar.closed
                && bar.semantic.formation == wit::Formation::Minutes(input.minutes)
                && coverage_start >= lower
                && coverage_end <= upper
                && coverage_end > coverage_start
        }
        (
            OperationRequest::StreamBars((input, _))
            | OperationRequest::TemporaryStream((input, _)),
            Fact::Bar(bar),
        ) => {
            bar.semantic.formation == wit::Formation::Minutes(input.minutes)
                && instant(&bar.end)? > instant(&bar.start)?
        }
        (OperationRequest::SpotTradeHistory(input), Fact::Trade(trade)) => {
            let at = OnlyTimestamp::from_datetime(instant(&trade.event_at)?);
            at >= OnlyTimestamp::from_unix_millis(input.start_ms.into())
                && at < OnlyTimestamp::from_unix_millis(input.end_ms.into())
        }
        (
            OperationRequest::SpotTradeSuffix(_) | OperationRequest::SpotTradeStream(_),
            Fact::Trade(_),
        )
        | (OperationRequest::SpotFacts((_, wit::SpotFactFamily::Trades)), Fact::Trade(_))
        | (
            OperationRequest::SpotFacts((_, wit::SpotFactFamily::ReferencePrices)),
            Fact::ReferenceTick(_),
        )
        | (OperationRequest::SpotReferencePrice(_), Fact::ReferenceTick(_)) => true,
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(source_failure("WASM_SOURCE_FACT_SELECTOR"))
    }
}

fn instant(value: &str) -> Result<onlyalpha_domain::time::OnlyUtcDateTime> {
    value
        .parse()
        .map_err(|_| source_failure("WASM_SOURCE_INVALID_INSTANT"))
}

fn event_nanos(value: &str) -> Result<i64> {
    let timestamp = onlyalpha_domain::time::OnlyTimestamp::from_datetime(instant(value)?);
    i64::try_from(timestamp.unix_nanos()).map_err(|_| source_failure("WASM_SOURCE_EVENT_TIME"))
}

fn guest_failure(error: wit::SourceError) -> Error {
    let code = if error.code.len() <= 128
        && error
            .code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        error.code
    } else {
        "WASM_SOURCE_INVALID_ERROR_CODE".to_owned()
    };
    Error::GuestError {
        code,
        message: format!("{:?}", error.kind),
    }
}

pub(crate) fn source_failure(code: &str) -> Error {
    Error::GuestError {
        code: code.to_owned(),
        message: String::new(),
    }
}
