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
    component::{ComponentType, Lift, Linker, Lower, TypedFunc},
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
type DiscoveryCheck =
    TypedFunc<(wit::Command, wit::JournalPrefix, Vec<RecordedHttp>), (Option<wit::Discovery>,)>;
type ReplayCheck = TypedFunc<
    (wit::ReplayBatch, Vec<RecordedFrame>, Vec<RecordedHttp>),
    (Option<wit::ObservedFacts>,),
>;
type IngressCheck = TypedFunc<(wit::Scope, Vec<RecordedFrame>), (Option<wit::ObservedFacts>,)>;
type ReadCheck =
    TypedFunc<(wit::Scope, wit::ReadRequest, Vec<RecordedHttp>), (Option<wit::ObservedRead>,)>;
type SynchronizationCheck = TypedFunc<
    (wit::SynchronizationInput, Vec<RecordedHttp>),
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
        let ty = component.component_type();
        let mut functions = 0;
        for (_, export) in ty.exports(engine) {
            use wasmtime::component::types::ComponentItem;
            match export.ty {
                ComponentItem::ComponentFunc(_) => functions += 1,
                // Canonical component model public value types must be named.
                ComponentItem::Type(_)
                    if export.external_id.is_none() && export.implements.is_none() =>
                {
                    ()
                }
                _ => {
                    return Err(Error::InvalidArtifact(
                        "unexpected independent Broker verifier export".into(),
                    ));
                }
            }
        }
        if ty.imports(engine).len() != 0
            || functions != 7
            || ty.get_export(engine, "check-request").is_none()
            || ty.get_export(engine, "check-response").is_none()
            || ty.get_export(engine, "check-discovery").is_none()
            || ty.get_export(engine, "check-replay").is_none()
            || ty.get_export(engine, "check-read").is_none()
            || ty.get_export(engine, "check-synchronization").is_none()
            || ty.get_export(engine, "check-ingress").is_none()
        {
            return Err(Error::InvalidArtifact(
                "invalid independent Broker verifier ABI".into(),
            ));
        }
        let metrics = compiled.engine().metrics_handle();
        let mut store = Store::new(engine, SandboxState::new(budget, Arc::clone(&metrics)));
        store.limiter(|state| state);
        store.set_max_component_handles(0);
        let linker = Linker::new(engine);
        let instance = with_metered_store(&mut store, &metrics, |store| {
            linker.instantiate(store, component)
        })?;
        let request = instance
            .get_typed_func(&mut store, "check-request")
            .map_err(crate::provider::init_error)?;
        let response = instance
            .get_typed_func(&mut store, "check-response")
            .map_err(crate::provider::init_error)?;
        let discovery = instance
            .get_typed_func(&mut store, "check-discovery")
            .map_err(crate::provider::init_error)?;
        let replay = instance
            .get_typed_func(&mut store, "check-replay")
            .map_err(crate::provider::init_error)?;
        let read = instance
            .get_typed_func(&mut store, "check-read")
            .map_err(crate::provider::init_error)?;
        let synchronize = instance
            .get_typed_func(&mut store, "check-synchronization")
            .map_err(crate::provider::init_error)?;
        let ingress = instance
            .get_typed_func(&mut store, "check-ingress")
            .map_err(crate::provider::init_error)?;
        Ok(Self {
            store,
            metrics,
            request,
            response,
            discovery,
            replay,
            read,
            synchronize,
            ingress,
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
        proposed: &wit::Discovery,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.discovery
                .call(store, (expected, journal, observations))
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
        proposed: &wit::ObservedFacts,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.replay.call(store, (batch, frames, requests))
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
        proposed: &wit::ObservedFacts,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.ingress.call(store, (scope, frames))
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
        proposed: &wit::ObservedRead,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.read.call(store, (scope, request, observations))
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
        proposed: &wit::SynchronizationObservation,
    ) -> Result<()> {
        let (actual,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            self.synchronize.call(store, (input, observations))
        })?;
        if actual.as_ref() != Some(proposed) {
            return Err(Error::InvalidGuestOutput(
                "independent Broker synchronization mismatch".into(),
            ));
        }
        Ok(())
    }
}
