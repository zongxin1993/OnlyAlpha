//! An independently pinned, pure component interprets the actual bytes sent to the venue.

use crate::io::{HttpRequest, Receipt, Response, StreamFrame, WireRequest};
use crate::provider::broker::exports::onlyalpha::provider::broker as wit;
use crate::sandbox::{CompiledComponent, with_metered_store};
use crate::{
    Error, ResourceBudget, Result, WasmHostEngine,
    config::{HostMetrics, SandboxState},
};
use std::sync::Arc;
use wasmtime::{
    Store,
    component::{ComponentNamedList, ComponentType, Instance, Lift, Linker, Lower, TypedFunc},
};

#[derive(Clone, PartialEq, Eq, ComponentType, Lift, Lower)]
#[component(record)]
pub(crate) struct TradeSemantics {
    pub(crate) original: wit::Command,
    pub(crate) target: Option<wit::Command>,
    #[component(name = "venue-order")]
    pub(crate) venue_order: Option<String>,
    #[component(name = "venue-account")]
    pub(crate) venue_account: u64,
    pub(crate) environment: wit::Environment,
}

#[derive(Clone, Copy, PartialEq, Eq, ComponentType, Lift, Lower)]
#[component(enum)]
#[repr(u8)]
pub(crate) enum ResponseProof {
    #[component(name = "received")]
    Received,
    #[component(name = "rejected")]
    Rejected,
}

type RequestCheck = TypedFunc<(WireRequest, TradeSemantics), (Option<TradeSemantics>,)>;
type ResponseCheck = TypedFunc<(WireRequest, TradeSemantics, Response), (Option<ResponseProof>,)>;
type DiscoveryCheck = TypedFunc<
    (
        wit::Command,
        wit::JournalPrefix,
        Vec<RecordedHttp>,
        wit::Configuration,
        wit::DiscoveryContext,
    ),
    (Option<wit::Discovery>,),
>;
type ReplayCheck = TypedFunc<
    (
        wit::ReplayBatch,
        Vec<RecordedFrame>,
        Vec<RecordedHttp>,
        wit::Configuration,
    ),
    (Option<wit::ObservedFacts>,),
>;
type IngressCheck =
    TypedFunc<(wit::Scope, Vec<RecordedFrame>, wit::Configuration), (Option<wit::ObservedFacts>,)>;
type ReadCheck = TypedFunc<
    (
        wit::Scope,
        wit::ReadRequest,
        Vec<RecordedHttp>,
        wit::Configuration,
        wit::ReadContext,
    ),
    (Option<wit::ObservedRead>,),
>;
type SynchronizationCheck = TypedFunc<
    (
        wit::SynchronizationInput,
        Vec<RecordedHttp>,
        wit::Configuration,
    ),
    (Option<wit::SynchronizationObservation>,),
>;

#[derive(Clone, ComponentType, Lift, Lower)]
#[component(record)]
pub(crate) struct RecordedHttp {
    pub(crate) request: WireRequest,
    pub(crate) response: Response,
    pub(crate) receipt: Receipt,
}

#[derive(Clone, ComponentType, Lift, Lower)]
#[component(record)]
pub(crate) struct RecordedFrame {
    pub(crate) subscription: wit::ActiveSubscription,
    pub(crate) journal: wit::JournalPrefix,
    pub(crate) frame: StreamFrame,
    pub(crate) receipt: Receipt,
    pub(crate) commands: Vec<wit::JournalCommand>,
}

pub(crate) struct Verifier {
    store: Store<SandboxState>,
    metrics: Arc<HostMetrics>,
    request: RequestCheck,
    response: ResponseCheck,
    discovery: DiscoveryCheck,
    replay: ReplayCheck,
    read: ReadCheck,
    synchronize: SynchronizationCheck,
    ingress: IngressCheck,
}

impl Verifier {
    pub(crate) fn load(
        engine: Arc<WasmHostEngine>,
        bytes: &[u8],
        artifact: &str,
        budget: ResourceBudget,
    ) -> Result<Self> {
        let compiled = CompiledComponent::compile_artifact(engine, bytes, artifact, budget)?;
        let component = compiled.component();
        let engine = component.engine();
        crate::provider_contract::verify(component, "broker-verifier")?;
        let metrics = compiled.engine().metrics_handle();
        let mut store = Store::new(engine, SandboxState::new(budget, Arc::clone(&metrics)));
        store.limiter(|state| state);
        store.set_max_component_handles(0);
        let linker = Linker::new(engine);
        let instance = with_metered_store(&mut store, &metrics, |store| {
            linker.instantiate(store, component)
        })?;
        let interface = instance
            .get_export_index(
                &mut store,
                None,
                "onlyalpha:provider/broker-verification@1.0.0",
            )
            .ok_or_else(|| {
                Error::InvalidArtifact("missing Broker verification interface".into())
            })?;
        fn function<P: ComponentNamedList + Lower, R: ComponentNamedList + Lift>(
            store: &mut Store<SandboxState>,
            instance: &Instance,
            interface: &wasmtime::component::ComponentExportIndex,
            name: &str,
        ) -> Result<TypedFunc<P, R>> {
            let function = instance
                .get_export_index(&mut *store, Some(interface), name)
                .ok_or_else(|| {
                    Error::InvalidArtifact(format!("missing Broker verifier function {name}"))
                })?;
            instance
                .get_typed_func(store, &function)
                .map_err(crate::provider::init_error)
        }
        Ok(Self {
            request: function(&mut store, &instance, &interface, "check-request")?,
            response: function(&mut store, &instance, &interface, "check-response")?,
            discovery: function(&mut store, &instance, &interface, "check-discovery")?,
            replay: function(&mut store, &instance, &interface, "check-replay")?,
            read: function(&mut store, &instance, &interface, "check-read")?,
            synchronize: function(&mut store, &instance, &interface, "check-synchronization")?,
            ingress: function(&mut store, &instance, &interface, "check-ingress")?,
            store,
            metrics,
        })
    }

    pub(crate) fn request(&mut self, http: &HttpRequest, expected: &TradeSemantics) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.request
                .call(store, (WireRequest::from(http), expected.clone()))
        })?;
        if actual.as_ref() != Some(expected) {
            return Err(Error::InvalidGuestOutput(
                "independent Broker request semantics mismatch".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn response(
        &mut self,
        http: &HttpRequest,
        expected: &TradeSemantics,
        raw: &Response,
    ) -> Result<Option<ResponseProof>> {
        let (proof,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.response.call(
                store,
                (WireRequest::from(http), expected.clone(), raw.clone()),
            )
        })?;
        Ok(proof)
    }

    pub(crate) fn discovery(
        &mut self,
        expected: wit::Command,
        journal: wit::JournalPrefix,
        observations: Vec<RecordedHttp>,
        config: &wit::Configuration,
        context: wit::DiscoveryContext,
        proposed: &wit::Discovery,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.discovery.call(
                store,
                (expected, journal, observations, config.clone(), context),
            )
        })?;
        if actual.as_ref() != Some(proposed) {
            return Err(Error::InvalidGuestOutput(
                "independent Broker discovery mismatch".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn replay(
        &mut self,
        batch: wit::ReplayBatch,
        frames: Vec<RecordedFrame>,
        requests: Vec<RecordedHttp>,
        config: &wit::Configuration,
        proposed: &wit::ObservedFacts,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.replay
                .call(store, (batch, frames, requests, config.clone()))
        })?;
        if actual.as_ref() != Some(proposed) {
            return Err(Error::InvalidGuestOutput(
                "independent Broker replay facts mismatch".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn ingress(
        &mut self,
        scope: wit::Scope,
        frames: Vec<RecordedFrame>,
        config: &wit::Configuration,
        proposed: &wit::ObservedFacts,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.ingress.call(store, (scope, frames, config.clone()))
        })?;
        if actual.as_ref() != Some(proposed) {
            return Err(Error::InvalidGuestOutput(
                "independent Broker ingress mismatch".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn read(
        &mut self,
        scope: wit::Scope,
        request: wit::ReadRequest,
        observations: Vec<RecordedHttp>,
        config: &wit::Configuration,
        context: wit::ReadContext,
        proposed: &wit::ObservedRead,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.read.call(
                store,
                (scope, request, observations, config.clone(), context),
            )
        })?;
        if actual.as_ref() != Some(proposed) {
            return Err(Error::InvalidGuestOutput(
                "independent Broker read mismatch".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn synchronize(
        &mut self,
        input: wit::SynchronizationInput,
        observations: Vec<RecordedHttp>,
        config: &wit::Configuration,
        proposed: &wit::SynchronizationObservation,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.synchronize
                .call(store, (input, observations, config.clone()))
        })?;
        if actual.as_ref() != Some(proposed) {
            return Err(Error::InvalidGuestOutput(
                "independent Broker synchronization mismatch".into(),
            ));
        }
        Ok(())
    }
}
