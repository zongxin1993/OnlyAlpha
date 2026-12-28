//! Verified Broker component loading and the shared Runtime/Broker dispatch path.

use crate::broker_verifier::{ResponseProof, TradeSemantics, Verifier};
use crate::io::{
    HttpRequest, IoBudget, IoClock, Lease, OperationIo, Receipt, Response, RouteUse, Routes,
    TransportDriver, TransportQueue, TransportRequest,
};
use crate::provider::broker::onlyalpha::provider::authority::{
    BrokerCancel, BrokerSubmit, TransportResult,
};
use crate::provider::broker::{BrokerProvider, exports::onlyalpha::provider::broker as wit};
use crate::provider::{ProviderComponent, ProviderInstance, World};
use crate::{Error, ResourceBudget, Result, WasmHostEngine};
use onlyalpha_broker::{
    Broker, BrokerCommand, Capabilities, CommandState, DispatchObservation, DispatchResult,
    ExternalDispatchBinding, ExternalDispatchStart, ExternalFactEvidence, ExternalResultEvidence,
    Fact, FreshExternalDispatch, Journal, JournalPrefix, Operation, RuntimeReader, Scope,
};
use onlyalpha_domain::enums::OnlyOrderSide;
use onlyalpha_runtime::trading::execution::{
    AuthorizedLiveGateway, DurableEconomicOwner, LiveBrokerReader, LiveDispatch, ObservationState,
    VenueFacts,
};
use serde_json::{Value, json};
use std::sync::Arc;
use wasmtime::component::{Resource, ResourceAny};

pub use crate::observation_codec::BrokerObservationReader;
pub use wit::{ActiveSubscription, ReadRequest, ReadResult};
pub use wit::{
    Capability, Configuration, Connection, Currency, Declaration, Environment, RuntimeKind,
    Scope as BrokerScope,
};
#[path = "broker_read.rs"]
mod read;
#[path = "broker_recovery.rs"]
mod recovery;
#[path = "broker_stream.rs"]
mod stream;
#[path = "broker_synchronization.rs"]
mod synchronization;
#[cfg(test)]
#[path = "tests/task7_integration_tests.rs"]
mod task7_integration_tests;
pub use recovery::{BrokerCheckpoint, ReconciliationPhase};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerAccess {
    ReadOnly,
    Trading,
}

pub struct BrokerInstallation {
    pub artifact_sha256: String,
    pub verifier_sha256: Option<String>,
    pub declaration: Declaration,
    pub configuration: Configuration,
    pub access: BrokerAccess,
    pub credential_version: Option<String>,
    pub routes: Routes,
    pub queue: TransportQueue,
    pub io_budget: IoBudget,
    pub component_handles: usize,
}

pub(crate) struct BrokerDefinition {
    component: ProviderComponent,
    engine: Arc<WasmHostEngine>,
    budget: ResourceBudget,
    installation: BrokerInstallation,
    scope: Scope,
    binding: Option<ExternalDispatchBinding>,
    fingerprint: String,
    verifier_artifact: Option<Vec<u8>>,
    capabilities: Capabilities,
    pub(crate) lease: Lease,
}

impl BrokerDefinition {
    pub(crate) fn load(
        engine: Arc<WasmHostEngine>,
        bytes: &[u8],
        verifier: Option<&[u8]>,
        installation: BrokerInstallation,
        budget: ResourceBudget,
    ) -> Result<Arc<Self>> {
        crate::contract::validate_non_empty_id(&installation.declaration.plugin_id, "plugin_id")?;
        crate::contract::validate_non_empty_id(
            &installation.declaration.implementation,
            "implementation",
        )?;
        crate::contract::validate_non_empty_id(&installation.declaration.version, "version")?;
        installation.io_budget.validate()?;
        let config = &installation.configuration;
        if config.venue_account == 0
            || config.recv_window_ms == 0
            || config
                .timeout_ms
                .checked_mul(1_000_000)
                .is_none_or(|n| n < installation.io_budget.timeout_ns)
            || installation.io_budget.requests > config.max_requests
            || installation.io_budget.response_bytes > config.max_response_bytes as usize
            || config.currencies.is_empty()
        {
            return Err(failure("WASM_BROKER_CONFIGURATION"));
        }
        let scope = scope(&config.scope)?;
        if installation.access == BrokerAccess::Trading
            && (config.scope.runtime_kind != wit::RuntimeKind::Live
                || installation
                    .credential_version
                    .as_ref()
                    .is_none_or(String::is_empty))
        {
            return Err(failure("WASM_BROKER_TRADING_BINDING"));
        }
        if installation.verifier_sha256.is_some() != verifier.is_some()
            || (installation.access == BrokerAccess::Trading && verifier.is_none())
        {
            return Err(failure("WASM_BROKER_VERIFIER_REQUIRED"));
        }
        let component = ProviderComponent::compile(
            Arc::clone(&engine),
            World::Broker,
            bytes,
            &installation.artifact_sha256,
            budget,
            installation.component_handles,
        )?;
        let config_sha = onlyalpha_broker::digest(&configuration(config));
        let fingerprint = onlyalpha_broker::digest(&json!({
            "world": "onlyalpha:provider/broker-provider@1.0.0", "host": crate::HOST_RUNTIME_VERSION,
            "artifact": component.artifact(), "verifier": installation.verifier_sha256,
            "configuration": config_sha, "access": match installation.access { BrokerAccess::ReadOnly => "read-only", BrokerAccess::Trading => "trading" },
            "credential": installation.credential_version, "budget": budget.to_record(),
            "limits": [installation.io_budget.timeout_ns, u64::from(installation.io_budget.requests), installation.io_budget.request_bytes as u64,
                installation.io_budget.response_bytes as u64, installation.io_budget.output_bytes as u64,
                u64::from(installation.io_budget.streams), installation.component_handles as u64],
            "routes": installation.routes.fingerprint(),
            "declaration": [&installation.declaration.plugin_id, &installation.declaration.implementation, &installation.declaration.version],
            "capabilities": installation.declaration.capabilities.iter().map(|cap| capability(*cap)).collect::<Vec<_>>(),
        }));
        let binding = installation
            .verifier_sha256
            .as_ref()
            .map(|digest| {
                ExternalDispatchBinding::new(
                    component.artifact().into(),
                    digest.clone(),
                    config_sha,
                    fingerprint.clone(),
                )
            })
            .transpose()
            .map_err(broker_error)?;
        let names = installation
            .declaration
            .capabilities
            .iter()
            .filter(|cap| {
                installation.access == BrokerAccess::Trading
                    || !matches!(
                        cap,
                        wit::Capability::SubmitOrder
                            | wit::Capability::CancelOrder
                            | wit::Capability::MarketOrder
                            | wit::Capability::LimitOrder
                            | wit::Capability::PartialFill
                    )
            })
            .map(|cap| capability(*cap))
            .collect::<Vec<_>>();
        let capabilities = Capabilities::new(&names).map_err(broker_error)?;
        Ok(Arc::new(Self {
            component,
            engine,
            budget,
            installation,
            scope,
            binding,
            fingerprint,
            verifier_artifact: verifier.map(<[u8]>::to_vec),
            capabilities,
            lease: Lease::default(),
        }))
    }

    pub(crate) fn id(&self) -> &str {
        &self.installation.declaration.plugin_id
    }
    pub(crate) fn artifact(&self) -> &str {
        self.component.artifact()
    }

    pub(crate) fn open(self: &Arc<Self>) -> Result<WasmBrokerSession> {
        self.lease.with_current(|| {
            let mut instance = self.component.instantiate()?;
            let world = instance.bind(|store, instance| BrokerProvider::new(store, instance))?;
            let interface = world.onlyalpha_provider_broker();
            let metadata = instance.call(|store| interface.call_metadata(store))?;
            if metadata != self.installation.declaration {
                return Err(failure("WASM_BROKER_DECLARATION_MISMATCH"));
            }
            let configuration = &self.installation.configuration;
            instance
                .call(|store| interface.call_validate_config(store, configuration))?
                .map_err(guest_error)?;
            let resource = instance
                .call(|store| interface.call_create(store, configuration))?
                .map_err(guest_error)?;
            let verifier = self
                .verifier_artifact
                .as_ref()
                .zip(self.installation.verifier_sha256.as_ref())
                .map(|(bytes, hash)| {
                    Verifier::load(Arc::clone(&self.engine), bytes, hash, self.budget)
                })
                .transpose()?;
            Ok(WasmBrokerSession {
                definition: Arc::clone(self),
                instance,
                world,
                resource,
                verifier,
            })
        })
    }
}

pub struct WasmBrokerSession {
    definition: Arc<BrokerDefinition>,
    instance: ProviderInstance,
    world: BrokerProvider,
    resource: ResourceAny,
    verifier: Option<Verifier>,
}

impl WasmBrokerSession {
    pub fn observation_reader(&self) -> BrokerObservationReader {
        BrokerObservationReader {
            routes: self.definition.installation.routes.clone(),
            installation: self.definition.fingerprint.clone(),
            dispatch: self.definition.binding.clone(),
        }
    }

    pub fn scope(&self) -> &Scope {
        &self.definition.scope
    }
    pub fn capabilities(&self) -> &Capabilities {
        &self.definition.capabilities
    }

    /// Bind the guest session to the original Broker journal and its independent evidence owner.
    pub fn gateway<J: Journal, S: BrokerObservationStore, A: BrokerAuthority>(
        self,
        journal: J,
        observations: S,
        authority: A,
        pending_facts: usize,
    ) -> Result<WasmBrokerGateway<J, S, A>> {
        let broker =
            Broker::recover(self.scope().clone(), &journal, pending_facts).map_err(broker_error)?;
        Ok(WasmBrokerGateway {
            session: self,
            broker,
            journal,
            observations,
            authority,
            pending: None,
            pending_cancel: None,
            subscribed: None,
            synchronized: None,
        })
    }
}

/// Runs a bounded authorization check in the same order as approval change or revocation.
/// Implementations must hold that ordering through `action`, including the actual handoff.
pub trait BrokerAuthority {
    /// The monotonic clock is shared with the attached IoClock driver.
    fn monotonic_ns(&self) -> Result<u64> {
        Err(failure("WASM_BROKER_CLOCK_UNAVAILABLE"))
    }
    fn with_current<T>(
        &mut self,
        scope: &Scope,
        command: &BrokerCommand,
        credential_version: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T>;

    fn with_recovery<T>(
        &mut self,
        _: &Scope,
        _: &BrokerCommand,
        _: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        Err(failure("WASM_BROKER_RECONCILE_DENIED"))
    }

    fn with_read<T>(
        &mut self,
        _: &Scope,
        _: &ReadRequest,
        _: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        Err(failure("WASM_BROKER_READ_DENIED"))
    }

    /// Verify the exact frozen target, method, parameters and body for this specific read.
    /// For stream operations also check the active transport identity under the same grant.
    fn with_read_transport<T>(
        &mut self,
        _: &Scope,
        _: &ReadRequest,
        _: &TransportRequest,
        _: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        Err(failure("WASM_BROKER_READ_ROUTE_DENIED"))
    }

    fn with_recovery_transport<T>(
        &mut self,
        _: &Scope,
        _: &BrokerCommand,
        _: &TransportRequest,
        _: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        Err(failure("WASM_BROKER_RECONCILE_ROUTE_DENIED"))
    }

    fn with_synchronization<T>(&mut self, _: &Scope, _: impl FnOnce() -> Result<T>) -> Result<T> {
        Err(failure("WASM_BROKER_SYNCHRONIZATION_DENIED"))
    }

    fn with_synchronization_transport<T>(
        &mut self,
        _: &Scope,
        _: &ActiveSubscription,
        _: &TransportRequest,
        _: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        Err(failure("WASM_BROKER_SYNCHRONIZATION_ROUTE_DENIED"))
    }
}

/// This capability is minted only by the current dispatch's final authorization boundary.
pub struct CheckedTrade<'a> {
    request: &'a HttpRequest,
    original: &'a DispatchObservation,
    credential_version: &'a str,
    configuration: &'a Configuration,
    artifact_sha256: &'a str,
}

impl CheckedTrade<'_> {
    pub fn request(&self) -> &HttpRequest {
        self.request
    }
    pub fn original(&self) -> &DispatchObservation {
        self.original
    }
    pub fn credential_version(&self) -> &str {
        self.credential_version
    }
    pub fn configuration(&self) -> &Configuration {
        self.configuration
    }
    pub fn artifact_sha256(&self) -> &str {
        self.artifact_sha256
    }
}

/// The driver binds the actual transport subscription and connection lifetime to the recorded
/// Subscribe operation. Invalidation and the guarded action must be serialized.
pub trait BrokerSubscriptionTransport: TransportDriver {
    fn with_active<T>(
        &mut self,
        binding: &str,
        expected: &ActiveSubscription,
        action: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T>;

    /// Identify the actual active transport stream and its existing guest-local name.
    fn attach(&mut self, _expected: &ActiveSubscription) -> Result<StreamAttachment> {
        Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"))
    }

    /// Interpret the passive identity of the acknowledged connection. The operation retains it.
    fn subscription_candidate(
        &mut self,
        _: &str,
        _: u64,
        _: u32,
        _: &str,
        _: &Receipt,
        _: &crate::io::StreamFrame,
    ) -> Result<ActiveSubscription> {
        Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"))
    }

    /// Retain the same connection after the guest and independent verifier confirm the acknowledgement.
    fn retain_subscription(
        &mut self,
        _: &str,
        _: u64,
        _: u32,
        _: &ActiveSubscription,
    ) -> Result<()> {
        Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"))
    }
}

pub struct StreamAttachment {
    pub guest_id: u32,
    pub handle: u64,
    pub route: String,
}

pub trait TradingTransport: BrokerSubscriptionTransport {
    type Prepared;
    type Preparing: std::future::Future<Output = Result<Self::Prepared>>;
    /// Prepare transport for this exact route. The future performs no trading request or signing.
    fn prepare_trade(
        &mut self,
        request: &HttpRequest,
        deadline_ns: u64,
        response_limit: usize,
    ) -> Result<Self::Preparing>;
    /// Sign the exact request and make the first irreversible transport handoff synchronously.
    /// A deferred job that will sign or hand off after return violates this trait's contract.
    fn handoff(
        &mut self,
        request: CheckedTrade<'_>,
        prepared: Self::Prepared,
        deadline_ns: u64,
        response_limit: usize,
    ) -> Result<Self::Response>;
}

/// Typed durable evidence for an HTTP response, stream subscription or frame.
#[derive(Clone)]
pub struct BrokerObservation {
    pub binding: String,
    pub receipt: Receipt,
    pub previous: String,
    pub journal: JournalPrefix,
    pub operation: Option<DispatchObservation>,
    pub id: u32,
    pub body: BrokerObservationBody,
}

#[derive(Clone)]
pub enum BrokerObservationBody {
    Http {
        request: Box<HttpRequest>,
        response: Response,
    },
    Frame {
        subscription: ActiveSubscription,
        frame: crate::io::StreamFrame,
    },
    Subscription {
        route: String,
        request: String,
        frame: crate::io::StreamFrame,
    },
}

impl BrokerObservation {
    pub(crate) fn hash(&self) -> String {
        let body = match &self.body {
            BrokerObservationBody::Http { request, response } => json!({
                "request": {"verb": method(request.method()), "route": request.route().key,
                    "host": request.route().host, "port": request.route().port,
                    "path": request.route().path, "query": request.query(), "parameters": request.parameters(),
                    "body_sha256": crate::sha256_hex(request.body())},
                "response": {"status": response.status, "at_ns": response.received_at_ns,
                    "retry_after_ms": response.retry_after_ms, "bytes_sha256": crate::sha256_hex(&response.bytes)},
            }),
            BrokerObservationBody::Frame {
                subscription,
                frame,
            } => json!({
                "subscription": [subscription.subscription, subscription.epoch],
                "subscription_request": subscription.request,
                "subscription_receipt": [subscription.evidence.sequence.to_string(), subscription.evidence.sha256.clone()],
                "frame": {"kind": match frame.kind { crate::io::FrameKind::Binary => "binary", crate::io::FrameKind::Text => "text" },
                    "at_ns": frame.received_at_ns, "bytes_sha256": crate::sha256_hex(&frame.bytes)},
            }),
            BrokerObservationBody::Subscription {
                route,
                request,
                frame,
            } => json!({
                "route": route, "subscription_request": request, "frame": {"kind": match frame.kind { crate::io::FrameKind::Binary => "binary", crate::io::FrameKind::Text => "text" },
                    "at_ns": frame.received_at_ns, "bytes_sha256": crate::sha256_hex(&frame.bytes)},
            }),
        };
        onlyalpha_broker::digest(&json!({
            "binding": self.binding, "sequence": self.receipt.sequence, "previous": self.previous,
            "journal": [self.journal.sequence(), self.journal.fingerprint()],
            "original": self.operation.as_ref().map(|original| original.command().record()),
            "dispatch": self.operation.as_ref().map(DispatchObservation::record), "request_id": self.id,
            "body": body,
        }))
    }
}

pub trait BrokerObservationStore {
    fn length(&mut self, binding: &str) -> Result<u64>;
    fn read(&mut self, binding: &str, sequence: u64) -> Result<BrokerObservation>;
    /// Atomically compare the expected prefix using the record's `previous` and `sequence`.
    fn append(&mut self, observation: &BrokerObservation) -> Result<()>;
}

struct PendingWrite {
    resource: ResourceAny,
    fresh: FreshExternalDispatch,
    expected: TradeSemantics,
    deadline: u64,
    grant: u32,
}

pub struct WasmBrokerGateway<J, S, A> {
    session: WasmBrokerSession,
    broker: Broker,
    journal: J,
    observations: S,
    authority: A,
    pending: Option<PendingWrite>,
    pending_cancel: Option<PendingWrite>,
    subscribed: Option<ActiveSubscription>,
    synchronized: Option<ActiveSubscription>,
}

impl<J: Journal, S: BrokerObservationStore, A: BrokerAuthority> WasmBrokerGateway<J, S, A> {
    fn begin(
        &mut self,
        owner: &impl RuntimeReader,
        command: &BrokerCommand,
    ) -> Result<LiveDispatch> {
        let definition = &self.session.definition;
        let installation = &definition.installation;
        let slot_busy = match command.operation() {
            Operation::Submit => self.pending.is_some(),
            Operation::Cancel => self.pending_cancel.is_some(),
        };
        if command.scope() != &definition.scope
            || installation.access != BrokerAccess::Trading
            || slot_busy
        {
            return Err(failure("WASM_BROKER_DISPATCH_SCOPE"));
        }
        let binding = definition
            .binding
            .as_ref()
            .ok_or_else(|| failure("WASM_BROKER_VERIFIER_REQUIRED"))?;
        let credential = installation
            .credential_version
            .as_deref()
            .ok_or_else(|| failure("WASM_BROKER_CREDENTIAL_REQUIRED"))?;
        let deadline = self
            .authority
            .monotonic_ns()?
            .checked_add(installation.io_budget.timeout_ns)
            .ok_or_else(|| failure("WASM_IO_TIMEOUT"))?;
        let interface = self.session.world.onlyalpha_provider_broker();
        let original = project_command(command)?;
        let (target, venue_order) = match command.operation() {
            Operation::Submit => (None, None),
            Operation::Cancel => {
                let target = self
                    .broker
                    .cancellation_target(&self.journal, command)
                    .map_err(broker_error)?;
                let local = owner
                    .order_view(&target)
                    .map_err(broker_error)?
                    .ok_or_else(|| failure("WASM_BROKER_CANCEL_TARGET"))?;
                let local = local.record();
                if local["scope"] != target.scope().record()
                    || local["order"] != target.order()
                    || local["client"] != target.client()
                    || local["request"] != target.record()["request"]
                {
                    return Err(failure("WASM_BROKER_CANCEL_TARGET"));
                }
                (
                    Some(project_command(&target)?),
                    Some(
                        local["venue"]
                            .as_str()
                            .filter(|id| !id.is_empty())
                            .ok_or_else(|| failure("WASM_BROKER_CANCEL_TARGET"))?
                            .to_owned(),
                    ),
                )
            }
        };
        let start = definition.lease.with_current(|| {
            self.authority
                .with_current(&definition.scope, command, credential, || {
                    self.broker
                        .begin_external_dispatch(
                            &mut self.journal,
                            owner,
                            command,
                            &definition.capabilities,
                            binding,
                            |_| {
                                self.session
                                    .instance
                                    .call(|store| {
                                        interface.broker_session().call_preflight(
                                            store,
                                            self.session.resource,
                                            &original,
                                        )
                                    })
                                    .and_then(|result| result.map_err(guest_error))
                                    .map_err(|_| {
                                        onlyalpha_broker::Error::new("WASM_BROKER_PREFLIGHT")
                                    })
                            },
                        )
                        .map_err(broker_error)
                })
        })?;
        let fresh = match start {
            ExternalDispatchStart::Existing(_) => {
                return Err(failure("TRADING_SUBMISSION_RECOVERY_REQUIRED"));
            }
            ExternalDispatchStart::Started(fresh) => fresh,
        };
        let grant = self.session.instance.operation_authority()?;
        let resource = definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| match &target {
                    Some(target) => interface.broker_session().call_start_cancel(
                        store,
                        self.session.resource,
                        &original,
                        target,
                        venue_order
                            .as_deref()
                            .ok_or_else(|| failure("WASM_BROKER_CANCEL_TARGET"))?,
                        Resource::<BrokerCancel>::new_borrow(grant),
                    ),
                    None => interface.broker_session().call_start_submit(
                        store,
                        self.session.resource,
                        &original,
                        Resource::<BrokerSubmit>::new_borrow(grant),
                    ),
                })?
                .map_err(guest_error)
        })?;
        let observation = fresh.observation().clone();
        let expected = TradeSemantics {
            original,
            target,
            venue_order,
            venue_account: installation.configuration.venue_account,
            environment: installation.configuration.environment,
        };
        let pending = Some(PendingWrite {
            resource,
            fresh,
            expected,
            deadline,
            grant,
        });
        match command.operation() {
            Operation::Submit => self.pending = pending,
            Operation::Cancel => self.pending_cancel = pending,
        }
        Ok(LiveDispatch::Pending(observation))
    }

    pub fn begin_cancel(
        &mut self,
        owner: &impl RuntimeReader,
        command: &BrokerCommand,
    ) -> Result<LiveDispatch> {
        if command.operation() != Operation::Cancel {
            return Err(failure("WASM_BROKER_CANCEL_TARGET"));
        }
        self.begin(owner, command)
    }

    pub async fn drive_pending<O: DurableEconomicOwner>(
        &mut self,
        owner: &LiveBrokerReader<'_, O>,
        driver: &mut impl TradingTransport,
        clock: &impl IoClock,
    ) -> Result<CommandState> {
        let pending = self
            .pending_cancel
            .take()
            .or_else(|| self.pending.take())
            .ok_or_else(|| failure("WASM_BROKER_PENDING_MISSING"))?;
        let resource = OperationResource {
            instance: &mut self.session.instance,
            resource: pending.resource,
        };
        let Some(verifier) = &mut self.session.verifier else {
            return Err(failure("WASM_BROKER_VERIFIER_REQUIRED"));
        };
        let definition = &self.session.definition;
        let proof = WriteOperation {
            definition,
            interface: self.session.world.onlyalpha_provider_broker(),
            resource,
            journal: &mut self.journal,
            broker: &mut self.broker,
            observations: &mut self.observations,
            authority: &mut self.authority,
            verifier,
            synchronized: self.synchronized.as_ref(),
        };
        proof.drive(pending, owner, driver, clock).await
    }

    pub fn pending_facts(&mut self) -> Result<&[Fact]> {
        self.broker.refresh(&self.journal).map_err(broker_error)?;
        for fact in self.broker.pending() {
            let evidence = self
                .broker
                .external_fact_evidence(fact)
                .map_err(broker_error)?;
            verify_fact_evidence(
                &mut self.observations,
                &self.broker,
                &self.session.definition.fingerprint,
                evidence,
            )?;
        }
        Ok(self.broker.pending())
    }
}

struct OperationResource<'a> {
    instance: &'a mut ProviderInstance,
    resource: ResourceAny,
}

impl Drop for OperationResource<'_> {
    fn drop(&mut self) {
        let _ = self
            .instance
            .call(|store| self.resource.resource_drop(store));
    }
}

struct WriteOperation<'a, J, S, A> {
    definition: &'a BrokerDefinition,
    interface: &'a wit::Guest,
    resource: OperationResource<'a>,
    journal: &'a mut J,
    broker: &'a mut Broker,
    observations: &'a mut S,
    authority: &'a mut A,
    verifier: &'a mut Verifier,
    synchronized: Option<&'a ActiveSubscription>,
}

impl<J: Journal, S: BrokerObservationStore, A: BrokerAuthority> WriteOperation<'_, J, S, A> {
    async fn drive<D: TradingTransport, O: DurableEconomicOwner>(
        self,
        pending: PendingWrite,
        owner: &LiveBrokerReader<'_, O>,
        driver: &mut D,
        clock: &impl IoClock,
    ) -> Result<CommandState> {
        let original = pending.fresh.observation().clone();
        let command = original.command();
        let expected = pending.expected;
        let installation = &self.definition.installation;
        let credential = installation
            .credential_version
            .as_deref()
            .ok_or_else(|| failure("WASM_BROKER_CREDENTIAL_REQUIRED"))?;
        let purpose = match command.operation() {
            Operation::Submit => RouteUse::BrokerSubmit,
            Operation::Cancel => RouteUse::BrokerCancel,
        };
        let mut io = OperationIo::open_ending(
            driver,
            clock,
            &installation.routes,
            &installation.queue,
            self.definition.lease.clone(),
            purpose,
            (installation.io_budget, pending.deadline),
        )?;
        let mut next = wit::StepInput::Next;
        let mut fresh = Some(pending.fresh);
        let mut response = None;
        let mut recorded = None;
        let steps = u64::from(installation.io_budget.requests) * 4 + 4;
        for _ in 0..steps {
            io.check_current()?;
            let progress = self
                .resource
                .instance
                .call(|store| {
                    let operation = self.interface.operation();
                    match command.operation() {
                        Operation::Submit => operation.call_submit_step(
                            store,
                            self.resource.resource,
                            &next,
                            Resource::<BrokerSubmit>::new_borrow(pending.grant),
                        ),
                        Operation::Cancel => operation.call_cancel_step(
                            store,
                            self.resource.resource,
                            &next,
                            Resource::<BrokerCancel>::new_borrow(pending.grant),
                        ),
                    }
                })?
                .map_err(guest_error)?;
            match progress {
                wit::Progress::Transport(request) => {
                    let journal_checked = self
                        .broker
                        .check_external_dispatch(self.journal, &original)
                        .map_err(broker_error)?;
                    let runtime_checked = owner
                        .prepare_external_dispatch(&original)
                        .map_err(broker_error)?;
                    let (request, completion) = io
                        .exchange_staged(
                            request,
                            |driver, effect, deadline, limit| {
                                let TransportRequest::Http(http) = effect else {
                                    return Err(failure("WASM_BROKER_WRITE_ROUTE"));
                                };
                                if http.route().credential.as_deref() != Some(credential) {
                                    return Err(failure("WASM_BROKER_CREDENTIAL_MISMATCH"));
                                }
                                self.verifier.request(http, &expected)?;
                                driver.prepare_trade(http, deadline, limit)
                            },
                            |driver, effect, deadline, limit, prepared| {
                                let TransportRequest::Http(http) = effect else {
                                    return Err(failure("WASM_BROKER_WRITE_ROUTE"));
                                };
                                let send = |driver: &mut D| {
                                    self.authority.with_current(
                                        &self.definition.scope,
                                        command,
                                        credential,
                                        || {
                                            if clock.monotonic_ns() >= deadline {
                                                return Err(failure("WASM_IO_TIMEOUT"));
                                            }
                                            let fresh = fresh.take().ok_or_else(|| {
                                                failure("WASM_BROKER_WRITE_ALREADY_USED")
                                            })?;
                                            let verified = self
                                                .broker
                                                .consume_external_dispatch(
                                                    self.journal,
                                                    journal_checked,
                                                    fresh,
                                                    |actual| runtime_checked.confirm(actual),
                                                )
                                                .map_err(broker_error)?;
                                            if clock.monotonic_ns() >= deadline {
                                                return Err(failure("WASM_IO_TIMEOUT"));
                                            }
                                            driver.handoff(
                                                CheckedTrade {
                                                    request: http,
                                                    original: &verified,
                                                    credential_version: credential,
                                                    configuration: &installation.configuration,
                                                    artifact_sha256: &installation.artifact_sha256,
                                                },
                                                prepared,
                                                deadline,
                                                limit,
                                            )
                                        },
                                    )
                                };
                                match command.operation() {
                                    Operation::Submit => driver.with_active(
                                        &self.definition.fingerprint,
                                        self.synchronized.ok_or_else(|| {
                                            failure("WASM_BROKER_SYNCHRONIZATION_REQUIRED")
                                        })?,
                                        send,
                                    ),
                                    Operation::Cancel => send(driver),
                                }
                            },
                        )
                        .await?;
                    if let (Some(TransportRequest::Http(http)), TransportResult::Http(raw)) =
                        (request, &completion.outcome)
                    {
                        response = Some((completion.id, http, raw.clone()));
                    }
                    next = wit::StepInput::Transport(completion);
                }
                wit::Progress::RecordObservation(id) => {
                    let (confirmed_id, http, raw) = response
                        .take()
                        .filter(|(observed, _, _)| *observed == id)
                        .ok_or_else(|| failure("WASM_BROKER_OBSERVATION_RELATION"))?;
                    let journal = self
                        .broker
                        .journal_prefix(self.journal, None)
                        .map_err(broker_error)?;
                    let receipt = record_observation(
                        self.observations,
                        &self.definition.fingerprint,
                        journal,
                        Some(&original),
                        confirmed_id,
                        http.clone(),
                        raw.clone(),
                    )?;
                    let proof = self.verifier.response(&http, &expected, &raw)?;
                    recorded = Some((confirmed_id, receipt.clone(), proof));
                    next = wit::StepInput::Recorded(wit::ConfirmedObservation {
                        context: None,
                        request_id: id,
                        receipt,
                    });
                }
                wit::Progress::Done(wit::OperationResult::Sent(claim)) => {
                    if claim.original != expected.original {
                        return Err(failure("WASM_BROKER_RESULT_RELATION"));
                    }
                    let (receipt, required, outcome) = match claim.outcome {
                        wit::DispatchResult::Received(receipt) => {
                            (receipt, ResponseProof::Received, DispatchResult::Received)
                        }
                        wit::DispatchResult::Rejected(receipt) => {
                            (receipt, ResponseProof::Rejected, DispatchResult::Rejected)
                        }
                        wit::DispatchResult::Unknown => return Ok(CommandState::Unknown),
                    };
                    let Some((id, stored, Some(proof))) = recorded else {
                        return Err(failure("WASM_BROKER_RESULT_RELATION"));
                    };
                    if Some(id) != claim.request_id || stored != receipt || proof != required {
                        return Err(failure("WASM_BROKER_RESULT_RELATION"));
                    }
                    let evidence =
                        ExternalResultEvidence::new(receipt.sequence, receipt.sha256, id)
                            .map_err(broker_error)?;
                    return self.definition.lease.with_current(|| {
                        self.broker
                            .finish_external_dispatch(self.journal, &original, outcome, &evidence)
                            .map_err(broker_error)
                    });
                }
                wit::Progress::Stopped => return Ok(CommandState::Unknown),
                _ => return Err(failure("WASM_BROKER_RESULT_CATEGORY")),
            }
        }
        Err(failure("WASM_BROKER_STEP_LIMIT"))
    }
}

impl<O: DurableEconomicOwner, J: Journal, S: BrokerObservationStore, A: BrokerAuthority>
    VenueFacts<O> for WasmBrokerGateway<J, S, A>
{
    fn scope(&self) -> &Scope {
        self.session.scope()
    }
    fn stage(
        &mut self,
        fact: &Fact,
    ) -> std::result::Result<ObservationState, onlyalpha_runtime::Error> {
        self.broker.refresh(&self.journal).map_err(runtime_error)?;
        let evidence = self
            .broker
            .external_fact_evidence(fact)
            .map_err(runtime_error)?;
        verify_fact_evidence(
            &mut self.observations,
            &self.broker,
            &self.session.definition.fingerprint,
            evidence,
        )
        .map_err(runtime_error)?;
        ObservationState::from_broker(&self.broker, fact)?
            .ok_or_else(|| runtime_error("TRADING_VENUE_UNOBSERVED"))
    }
    fn acknowledge(
        &mut self,
        owner: &O,
        fact: &Fact,
    ) -> std::result::Result<(), onlyalpha_runtime::Error> {
        self.broker
            .acknowledge(&mut self.journal, owner, fact.identity())
            .map_err(runtime_error)
    }
}

impl<O: DurableEconomicOwner, J: Journal, S: BrokerObservationStore, A: BrokerAuthority>
    AuthorizedLiveGateway<O> for WasmBrokerGateway<J, S, A>
{
    fn dispatch_authorized(
        &mut self,
        owner: &O,
        command: &BrokerCommand,
    ) -> std::result::Result<LiveDispatch, onlyalpha_runtime::Error> {
        self.begin(owner, command).map_err(runtime_error)
    }

    fn dispatch_completed(
        &mut self,
        _: &O,
        original: &DispatchObservation,
    ) -> std::result::Result<bool, onlyalpha_runtime::Error> {
        let binding = self
            .session
            .definition
            .binding
            .as_ref()
            .ok_or_else(|| runtime_error("WASM_BROKER_VERIFIER_REQUIRED"))?;
        let (observed, state) = self
            .broker
            .recover_external_dispatch(&self.journal, original.command(), binding)
            .map_err(runtime_error)?;
        if observed.record() != original.record() || original.binding() != Some(binding) {
            return Err(runtime_error("WASM_BROKER_RESULT_RELATION"));
        }
        match state {
            CommandState::Known => {
                let evidence = self
                    .broker
                    .external_result_evidence(&self.journal, original)
                    .map_err(runtime_error)?;
                let row = checked_observation_prefix(
                    &mut self.observations,
                    &self.session.definition.fingerprint,
                    evidence.sequence(),
                )
                .map_err(runtime_error)?
                .ok_or_else(|| runtime_error("WASM_BROKER_RESULT_RELATION"))?;
                let original_prefix = self
                    .broker
                    .journal_prefix(&self.journal, Some(row.journal.sequence()))
                    .map_err(runtime_error)?;
                if row.receipt.sha256 != evidence.sha256()
                    || row.id != evidence.request()
                    || row.journal != original_prefix
                    || row.journal.sequence() < original.sequence()
                    || !matches!(row.body, BrokerObservationBody::Http { .. })
                    || !row.operation.as_ref().is_some_and(|operation| {
                        operation.record() == original.record()
                            && operation.binding() == original.binding()
                    })
                {
                    return Err(runtime_error("WASM_BROKER_RESULT_RELATION"));
                }
                self.session
                    .definition
                    .lease
                    .with_current(|| Ok(true))
                    .map_err(runtime_error)
            }
            CommandState::Unknown
                if self.pending.as_ref().is_some_and(|pending| {
                    pending.fresh.observation().record() == original.record()
                }) =>
            {
                Ok(false)
            }
            _ => Err(runtime_error("TRADING_SUBMISSION_RECOVERY_REQUIRED")),
        }
    }

    fn requires_durable_input(&self) -> bool {
        true
    }

    fn seal_input_prefix(
        &mut self,
        _: &O,
    ) -> std::result::Result<JournalPrefix, onlyalpha_runtime::Error> {
        self.broker
            .journal_prefix(&self.journal, None)
            .map_err(runtime_error)
    }

    fn verify_input_prefix(
        &mut self,
        _: &O,
        expected: Option<&JournalPrefix>,
    ) -> std::result::Result<(), onlyalpha_runtime::Error> {
        let actual = self
            .broker
            .journal_prefix(&self.journal, None)
            .map_err(runtime_error)?;
        if expected.map_or(actual.sequence() == 0, |expected| *expected == actual) {
            Ok(())
        } else {
            Err(runtime_error("TRADING_BROKER_PREFIX_MISMATCH"))
        }
    }

    fn broker_observation_suffix(
        &mut self,
        _: &O,
        expected: &JournalPrefix,
    ) -> std::result::Result<
        Vec<(Fact, onlyalpha_broker::ApplicationReceipt)>,
        onlyalpha_runtime::Error,
    > {
        self.broker
            .acknowledged_observation_suffix(&self.journal, expected)
            .map_err(runtime_error)
    }
}

fn record_observation(
    store: &mut impl BrokerObservationStore,
    binding: &str,
    journal: JournalPrefix,
    original: Option<&DispatchObservation>,
    id: u32,
    request: HttpRequest,
    response: Response,
) -> Result<Receipt> {
    append_observation(
        store,
        binding,
        journal,
        original,
        id,
        BrokerObservationBody::Http {
            request: Box::new(request),
            response,
        },
    )
}

fn checked_observation_prefix(
    store: &mut impl BrokerObservationStore,
    binding: &str,
    end: u64,
) -> Result<Option<BrokerObservation>> {
    verify_observation_prefix(store, binding, end, |_| Ok(()))
}

fn external_fact_evidence<'a>(
    binding: &str,
    receipts: impl IntoIterator<Item = &'a Receipt>,
) -> Result<ExternalFactEvidence> {
    ExternalFactEvidence::new(
        binding.to_owned(),
        receipts
            .into_iter()
            .map(|receipt| (receipt.sequence, receipt.sha256.clone()))
            .collect(),
    )
    .map_err(broker_error)
}

fn verify_fact_evidence(
    store: &mut impl BrokerObservationStore,
    broker: &Broker,
    binding: &str,
    evidence: &ExternalFactEvidence,
) -> Result<()> {
    if binding != evidence.binding() {
        return Err(failure("WASM_BROKER_OBSERVATION_BINDING"));
    }
    let end = evidence.receipts().last().expect("nonempty evidence").0;
    let mut expected = evidence.receipts().iter().peekable();
    verify_observation_prefix(store, binding, end, |row| {
        if let Some((sequence, digest)) = expected.peek()
            && *sequence == row.receipt.sequence
        {
            if *digest != row.receipt.sha256 || !broker.contains_prefix(&row.journal) {
                return Err(failure("WASM_BROKER_OBSERVATION_PREFIX"));
            }
            expected.next();
        }
        Ok(())
    })?;
    Ok(())
}

fn verify_observation_prefix(
    store: &mut impl BrokerObservationStore,
    binding: &str,
    end: u64,
    mut check: impl FnMut(&BrokerObservation) -> Result<()>,
) -> Result<Option<BrokerObservation>> {
    if store.length(binding)? < end {
        return Err(failure("WASM_BROKER_OBSERVATION_PREFIX"));
    }
    let mut head: Option<BrokerObservation> = None;
    for sequence in 1..=end {
        let next = store.read(binding, sequence)?;
        let previous = head
            .as_ref()
            .map_or(recovery::EMPTY_PREFIX, |row| row.receipt.sha256.as_str());
        if next.binding != binding
            || next.receipt.sequence != sequence
            || next.previous != previous
            || next.hash() != next.receipt.sha256
        {
            return Err(failure("WASM_BROKER_OBSERVATION_PREFIX"));
        }
        check(&next)?;
        head = Some(next);
    }
    Ok(head)
}

fn append_observation(
    store: &mut impl BrokerObservationStore,
    binding: &str,
    journal: JournalPrefix,
    original: Option<&DispatchObservation>,
    id: u32,
    body: BrokerObservationBody,
) -> Result<Receipt> {
    let length = store.length(binding)?;
    let previous = if length == 0 {
        "0".repeat(64)
    } else {
        let original = store.read(binding, length)?;
        if original.binding != binding
            || original.receipt.sequence != length
            || original.hash() != original.receipt.sha256
        {
            return Err(failure("WASM_BROKER_OBSERVATION_PREFIX"));
        }
        original.receipt.sha256
    };
    let sequence = length
        .checked_add(1)
        .ok_or_else(|| failure("WASM_BROKER_OBSERVATION_PREFIX"))?;
    let mut row = BrokerObservation {
        binding: binding.to_owned(),
        receipt: Receipt {
            sequence,
            sha256: String::new(),
        },
        previous,
        journal,
        operation: original.cloned(),
        id,
        body,
    };
    row.receipt.sha256 = row.hash();
    store.append(&row)?;
    let actual = store.read(binding, sequence)?;
    if actual.receipt != row.receipt || actual.hash() != row.receipt.sha256 {
        return Err(failure("WASM_BROKER_OBSERVATION_NOT_CONFIRMED"));
    }
    Ok(row.receipt)
}

fn scope(value: &wit::Scope) -> Result<Scope> {
    Scope::decode(&json!({"engine": value.engine, "runtime": value.runtime, "gateway": value.gateway,
        "account": value.account, "generation": value.generation,
        "runtime_kind": match value.runtime_kind { wit::RuntimeKind::Backtest => "BACKTEST", wit::RuntimeKind::Sim => "SIM", wit::RuntimeKind::Live => "LIVE" },
    })).map_err(broker_error)
}

fn read_context(
    broker: &mut Broker,
    journal: &impl Journal,
    prefix: &JournalPrefix,
    needs_commands: bool,
    stream: Option<(u32, ActiveSubscription)>,
    limit: usize,
) -> Result<wit::ReadContext> {
    let mut commands = Vec::new();
    if needs_commands {
        for (original, dispatched_sequence) in broker
            .commands_at(journal, prefix, limit)
            .map_err(broker_error)?
        {
            commands.push(project_journal_command(
                broker,
                prefix,
                &original,
                dispatched_sequence,
            )?);
        }
    }
    Ok(wit::ReadContext {
        journal: recovery::prefix_wit(prefix),
        commands,
        stream,
    })
}

fn project_journal_command(
    broker: &Broker,
    prefix: &JournalPrefix,
    command: &BrokerCommand,
    dispatched_sequence: Option<u64>,
) -> Result<wit::JournalCommand> {
    Ok(wit::JournalCommand {
        original: project_command(command)?,
        dispatched_sequence,
        venue_order: broker
            .venue_order_at(prefix, command.order())
            .map_err(broker_error)?
            .map(str::to_owned),
    })
}

fn project_command(command: &BrokerCommand) -> Result<wit::Command> {
    let original_scope = command.scope().record();
    let field = |name: &str| {
        original_scope[name]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| failure("WASM_BROKER_SCOPE"))
    };
    let scope = wit::Scope {
        engine: field("engine")?,
        runtime: field("runtime")?,
        gateway: field("gateway")?,
        account: field("account")?,
        generation: field("generation")?,
        runtime_kind: match field("runtime_kind")?.as_str() {
            "LIVE" => wit::RuntimeKind::Live,
            "SIM" => wit::RuntimeKind::Sim,
            "BACKTEST" => wit::RuntimeKind::Backtest,
            _ => return Err(failure("WASM_BROKER_SCOPE")),
        },
    };
    let body = match command.operation() {
        Operation::Submit => {
            let row = command
                .submit_request()
                .ok_or_else(|| failure("WASM_BROKER_COMMAND"))?;
            let execution = row
                .execution_intent()
                .as_ref()
                .ok_or_else(|| failure("WASM_BROKER_COMMAND"))?;
            let quantity = row
                .quantity()
                .as_ref()
                .ok_or_else(|| failure("WASM_BROKER_QUOTE_BUDGET_UNSUPPORTED"))?;
            let side = match row.side() {
                OnlyOrderSide::Buy => wit::OrderSide::Buy,
                OnlyOrderSide::Sell => wit::OrderSide::Sell,
            };
            wit::CommandBody::Submit(wit::OrderRequest {
                id: row.request_id().value().to_owned(),
                instrument: row.instrument_id().to_string(),
                side,
                order_type: row.order_type().as_str().to_owned(),
                quantity: (quantity.value().to_string(), quantity.precision()),
                time_in_force: row.time_in_force().as_str().to_owned(),
                account: scope.account.clone(),
                offset: row.offset().as_str().to_owned(),
                price: row
                    .price()
                    .as_ref()
                    .map(|price| (price.value().to_string(), price.precision())),
                stop_price: row
                    .stop_price()
                    .as_ref()
                    .map(|price| (price.value().to_string(), price.precision())),
                expire_ns: row
                    .expire_time()
                    .as_ref()
                    .map(|time| time.unix_nanos().to_string()),
                tags: row.tags().clone(),
                metadata: row
                    .metadata()
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
                intent: wit::ExecutionIntent {
                    side,
                    effect: execution.position_effect().as_str().to_owned(),
                    position_side: execution.position_side().as_str().to_owned(),
                    position_mode: execution.position_mode().as_str().to_owned(),
                    close_scope: execution.close_scope().as_str().to_owned(),
                    exposure_constraint: execution.exposure_constraint().as_str().to_owned(),
                },
            })
        }
        Operation::Cancel => {
            let row = command
                .cancel_request()
                .ok_or_else(|| failure("WASM_BROKER_COMMAND"))?;
            wit::CommandBody::Cancel(wit::CancelRequest {
                id: row.request_id().value().to_owned(),
                order: row.order_id().value().to_owned(),
                reason: row.reason().clone(),
                metadata: row
                    .metadata()
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            })
        }
    };
    Ok(wit::Command {
        scope,
        id: command.id().to_owned(),
        order: command.order().to_owned(),
        client: command.client().to_owned(),
        body,
    })
}

fn configuration(value: &Configuration) -> Value {
    json!({"scope": {"engine": value.scope.engine, "runtime": value.scope.runtime, "gateway": value.scope.gateway,
        "account": value.scope.account, "generation": value.scope.generation, "runtime-kind": match value.scope.runtime_kind {
            wit::RuntimeKind::Backtest => "backtest", wit::RuntimeKind::Sim => "sim", wit::RuntimeKind::Live => "live" }},
        "environment": match value.environment { Environment::Live => "live", Environment::SpotTestnet => "spot-testnet" },
        "venue-account": value.venue_account, "currencies": value.currencies.iter().map(|currency| json!({"code": currency.code, "precision": currency.precision, "kind": currency.kind})).collect::<Vec<_>>(),
        "recv-window-ms": value.recv_window_ms, "timeout-ms": value.timeout_ms,
        "max-response-bytes": value.max_response_bytes, "max-requests": value.max_requests })
}

fn method(value: crate::io::Method) -> &'static str {
    match value {
        crate::io::Method::Get => "get",
        crate::io::Method::Post => "post",
        crate::io::Method::Put => "put",
        crate::io::Method::Delete => "delete",
    }
}

fn capability(value: wit::Capability) -> &'static str {
    use wit::Capability as Cap;
    match value {
        Cap::Connect => "CONNECT",
        Cap::Authenticate => "AUTHENTICATE",
        Cap::SubmitOrder => "SUBMIT_ORDER",
        Cap::CancelOrder => "CANCEL_ORDER",
        Cap::QueryAccount => "QUERY_ACCOUNT",
        Cap::QueryBalances => "QUERY_BALANCES",
        Cap::QueryPositions => "QUERY_POSITIONS",
        Cap::QueryOpenOrders => "QUERY_OPEN_ORDERS",
        Cap::QueryOrders => "QUERY_ORDERS",
        Cap::QueryTrades => "QUERY_TRADES",
        Cap::QueryFeeEvidence => "QUERY_FEE_EVIDENCE",
        Cap::PushOrderUpdates => "PUSH_ORDER_UPDATES",
        Cap::PushTradeUpdates => "PUSH_TRADE_UPDATES",
        Cap::PushAccountUpdates => "PUSH_ACCOUNT_UPDATES",
        Cap::PushPositionUpdates => "PUSH_POSITION_UPDATES",
        Cap::MarketOrder => "MARKET_ORDER",
        Cap::LimitOrder => "LIMIT_ORDER",
        Cap::PartialFill => "PARTIAL_FILL",
    }
}

fn guest_error(error: wit::BrokerError) -> Error {
    let code = if error.code.len() <= 128
        && !error.code.is_empty()
        && error
            .code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        error.code
    } else {
        "WASM_BROKER_INVALID_ERROR_CODE".to_owned()
    };
    Error::GuestError {
        code,
        message: format!("{:?}", error.kind),
    }
}

fn failure(code: &str) -> Error {
    Error::GuestError {
        code: code.to_owned(),
        message: String::new(),
    }
}
fn broker_error(error: onlyalpha_broker::Error) -> Error {
    failure(&error.to_string())
}
fn runtime_error(error: impl std::fmt::Display) -> onlyalpha_runtime::Error {
    onlyalpha_runtime::Error(error.to_string())
}
