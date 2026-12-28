//! Independently pinned, effect-free Source verification.
use crate::config::{HostMetrics, SandboxState};
use crate::io::{HttpRequest, Response, WireRequest};
use crate::provider::source::exports::onlyalpha::provider::source as wit;
use crate::sandbox::{CompiledComponent, with_metered_store};
use crate::{Error, ResourceBudget, Result, WasmHostEngine};
use std::sync::Arc;
use wasmtime::Store;
use wasmtime::component::{ComponentType, Instance, Lift, Linker, Lower, TypedFunc};

const NEXT_READ: &str = "lookup-next-v1";
const LOOKUP_RESULT: &str = "lookup-result-v1";
const REFERENCE: &str = "reference-v1";
const DAY_QUERIES: &str = "day-queries-v1";
const REPLAY_DAY: &str = "replay-day-v1";
const LOOKUP: &str = "onlyalpha:provider/source-lookup-verification@1.0.0";
const REFERENCE_GROUP: &str = "onlyalpha:provider/source-reference-verification@1.0.0";
const DAY: &str = "onlyalpha:provider/source-daily-verification@1.0.0";

/// The single WIT world exported by an independently approved Source artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub enum SourceVerifierWorld {
    Lookup,
    Reference,
    Daily,
}

impl SourceVerifierWorld {
    fn name(self) -> &'static str {
        match self {
            Self::Lookup => "source-lookup-verifier",
            Self::Reference => "source-reference-verifier",
            Self::Daily => "source-daily-verifier",
        }
    }
}

/// Component bytes and the independently selected digest for this world.
pub struct SourceVerifierInstallation<'a> {
    pub world: SourceVerifierWorld,
    pub bytes: &'a [u8],
    pub artifact_sha256: &'a str,
}

#[derive(ComponentType, Lower)]
#[component(variant)]
enum LookupRequest {
    #[component(name = "instruments")]
    Instruments(Vec<String>),
    #[component(name = "quotes")]
    Quotes(Vec<String>),
    #[component(name = "historical-securities")]
    Securities(wit::SecurityScope),
    #[component(name = "historical-calendar")]
    Calendar(Box<wit::HistoricalCalendarRequest>),
}

impl TryFrom<&wit::OperationRequest> for LookupRequest {
    type Error = Error;

    fn try_from(value: &wit::OperationRequest) -> Result<Self> {
        match value {
            wit::OperationRequest::Instruments(symbols) => Ok(Self::Instruments(symbols.clone())),
            wit::OperationRequest::Quotes(symbols) => Ok(Self::Quotes(symbols.clone())),
            wit::OperationRequest::HistoricalSecurities(scope) => Ok(Self::Securities(*scope)),
            wit::OperationRequest::HistoricalCalendar(request) => {
                Ok(Self::Calendar(Box::new(request.clone())))
            }
            _ => Err(invalid()),
        }
    }
}

// Wasmtime 能直接将 WIT 字符串和列表读入定长堆存储，但不支持 Lift<Box<Calendar>>。
// 核验器只读这些字段，转回公开类型时复用同一份数据。
#[derive(ComponentType, Lift)]
#[component(record)]
struct LookupCalendar {
    id: Box<str>,
    venue: Box<str>,
    timezone: Box<str>,
    profile: Option<Box<str>>,
    sessions: Box<[wit::Session]>,
    holidays: Box<[String]>,
    weekend: Box<[u8]>,
    special: Box<[wit::Schedule]>,
    version: Box<str>,
    #[component(name = "effective-from")]
    effective_from: Option<Box<str>>,
    #[component(name = "effective-to")]
    effective_to: Option<Box<str>>,
}

impl From<LookupCalendar> for wit::Calendar {
    fn from(calendar: LookupCalendar) -> Self {
        Self {
            id: calendar.id.into(),
            venue: calendar.venue.into(),
            timezone: calendar.timezone.into(),
            profile: calendar.profile.map(Into::into),
            sessions: calendar.sessions.into(),
            holidays: calendar.holidays.into(),
            weekend: calendar.weekend.into(),
            special: calendar.special.into(),
            version: calendar.version.into(),
            effective_from: calendar.effective_from.map(Into::into),
            effective_to: calendar.effective_to.map(Into::into),
        }
    }
}

#[derive(ComponentType, Lift)]
#[component(variant)]
enum LookupOutput {
    #[component(name = "instruments")]
    Instruments(Vec<wit::Instrument>),
    #[component(name = "quotes")]
    Quotes(Vec<wit::Quote>),
    #[component(name = "historical-securities")]
    Securities(wit::HistoricalSecuritiesResult),
    #[component(name = "historical-calendar")]
    Calendar(LookupCalendar),
}

impl From<LookupOutput> for wit::OperationResult {
    fn from(value: LookupOutput) -> Self {
        match value {
            LookupOutput::Instruments(rows) => Self::Instruments(rows),
            LookupOutput::Quotes(rows) => Self::Quotes(rows),
            LookupOutput::Securities(rows) => Self::HistoricalSecurities(rows),
            LookupOutput::Calendar(calendar) => Self::HistoricalCalendar(calendar.into()),
        }
    }
}

#[derive(Clone, ComponentType, Lift, Lower)]
#[component(record)]
pub(crate) struct ReadObservation {
    request: WireRequest,
    response: Response,
}

impl ReadObservation {
    pub(crate) fn new(request: &HttpRequest, response: Response) -> Self {
        Self {
            request: request.into(),
            response,
        }
    }
}

#[derive(Clone, ComponentType, Lower)]
#[component(record)]
pub(crate) struct LookupEndpoint {
    route: String,
    host: String,
    port: u16,
    path: String,
}

impl From<&crate::io::Route> for LookupEndpoint {
    fn from(route: &crate::io::Route) -> Self {
        Self {
            route: route.key.clone(),
            host: route.host.clone(),
            port: route.port,
            path: route.path.clone(),
        }
    }
}

type LookupArgs = (
    wit::Configuration,
    Option<LookupEndpoint>,
    LookupRequest,
    Vec<ReadObservation>,
);
type NextRead = TypedFunc<LookupArgs, (Option<WireRequest>,)>;
type LookupResult = TypedFunc<LookupArgs, (Option<LookupOutput>,)>;
type Reference = TypedFunc<
    (
        wit::Configuration,
        wit::ReferenceInput,
        Vec<ReadObservation>,
    ),
    (Option<wit::CapturedReference>,),
>;
type DayQueries = TypedFunc<(wit::Configuration, wit::DayHistory), (Option<Vec<wit::DailyQuery>>,)>;
type ReplayDay = TypedFunc<
    (
        wit::Configuration,
        wit::DayHistory,
        Vec<wit::DailyObservation>,
        String,
    ),
    (Option<wit::DailyResult>,),
>;

pub(crate) struct SourceVerifier {
    store: Store<SandboxState>,
    metrics: Arc<HostMetrics>,
    next_read: Option<NextRead>,
    lookup_result: Option<LookupResult>,
    reference: Option<Reference>,
    day_queries: Option<DayQueries>,
    replay_day: Option<ReplayDay>,
}

pub(crate) struct SourceVerifierArtifact(CompiledComponent);

impl SourceVerifierArtifact {
    pub(crate) fn compile(
        engine: Arc<WasmHostEngine>,
        installation: &SourceVerifierInstallation<'_>,
        budget: ResourceBudget,
    ) -> Result<Self> {
        let compiled = CompiledComponent::compile_artifact(
            engine,
            installation.bytes,
            installation.artifact_sha256,
            budget,
        )?;
        crate::provider_contract::verify(compiled.component(), installation.world.name())?;
        Ok(Self(compiled))
    }

    pub(crate) fn artifact(&self) -> &str {
        self.0.artifact_sha256()
    }

    pub(crate) fn open(&self, budget: ResourceBudget) -> Result<SourceVerifier> {
        let compiled = &self.0;
        let component = compiled.component();
        let engine = component.engine();
        let metrics = compiled.engine().metrics_handle();
        let mut store = Store::new(engine, SandboxState::new(budget, Arc::clone(&metrics)));
        store.limiter(|state| state);
        store.set_max_component_handles(0);
        let linker = Linker::new(engine);
        let instance = with_metered_store(&mut store, &metrics, |store| {
            linker.instantiate(store, component)
        })?;
        fn export<P, R>(
            store: &mut Store<SandboxState>,
            instance: Instance,
            group: &str,
            name: &str,
        ) -> Result<Option<TypedFunc<P, R>>>
        where
            P: wasmtime::component::ComponentNamedList + Lower,
            R: wasmtime::component::ComponentNamedList + Lift,
        {
            let Some(group) = instance.get_export_index(&mut *store, None, group) else {
                return Ok(None);
            };
            let function = instance
                .get_export_index(&mut *store, Some(&group), name)
                .ok_or_else(|| Error::InvalidArtifact("missing Source verifier function".into()))?;
            instance
                .get_typed_func(store, function)
                .map(Some)
                .map_err(crate::provider::init_error)
        }
        Ok(SourceVerifier {
            next_read: export(&mut store, instance, LOOKUP, NEXT_READ)?,
            lookup_result: export(&mut store, instance, LOOKUP, LOOKUP_RESULT)?,
            reference: export(&mut store, instance, REFERENCE_GROUP, REFERENCE)?,
            day_queries: export(&mut store, instance, DAY, DAY_QUERIES)?,
            replay_day: export(&mut store, instance, DAY, REPLAY_DAY)?,
            store,
            metrics,
        })
    }
}

fn required() -> Error {
    super::source_plugin::source_failure("WASM_SOURCE_VERIFIER_REQUIRED")
}
fn invalid() -> Error {
    super::source_plugin::source_failure("WASM_SOURCE_VERIFIER_RESULT")
}

impl SourceVerifier {
    pub(crate) fn lookup_next(
        &mut self,
        configuration: &wit::Configuration,
        endpoint: Option<&LookupEndpoint>,
        request: &wit::OperationRequest,
        observations: &[ReadObservation],
    ) -> Result<Option<WireRequest>> {
        let call = self.next_read.ok_or_else(required)?;
        let request = LookupRequest::try_from(request)?;
        let (next,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            call.call(
                store,
                (
                    configuration.clone(),
                    endpoint.cloned(),
                    request,
                    observations.to_vec(),
                ),
            )
        })?;
        Ok(next)
    }

    pub(crate) fn lookup_result(
        &mut self,
        configuration: &wit::Configuration,
        endpoint: Option<&LookupEndpoint>,
        request: &wit::OperationRequest,
        observations: &[ReadObservation],
    ) -> Result<wit::OperationResult> {
        let call = self.lookup_result.ok_or_else(required)?;
        let request = LookupRequest::try_from(request)?;
        let (result,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            call.call(
                store,
                (
                    configuration.clone(),
                    endpoint.cloned(),
                    request,
                    observations.to_vec(),
                ),
            )
        })?;
        result.map(Into::into).ok_or_else(invalid)
    }

    pub(crate) fn reference(
        &mut self,
        configuration: &wit::Configuration,
        input: &wit::ReferenceInput,
        observed: &[ReadObservation],
    ) -> Result<wit::CapturedReference> {
        let call = self.reference.ok_or_else(required)?;
        let (result,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            call.call(
                store,
                (configuration.clone(), input.clone(), observed.to_vec()),
            )
        })?;
        result.ok_or_else(invalid)
    }

    pub(crate) fn day_queries(
        &mut self,
        configuration: &wit::Configuration,
        request: &wit::DayHistory,
    ) -> Result<Vec<wit::DailyQuery>> {
        let call = self.day_queries.ok_or_else(required)?;
        let (result,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            call.call(store, (configuration.clone(), request.clone()))
        })?;
        result.ok_or_else(invalid)
    }

    pub(crate) fn replay_day(
        &mut self,
        configuration: &wit::Configuration,
        request: &wit::DayHistory,
        observations: &[wit::DailyObservation],
        at: &str,
    ) -> Result<wit::DailyResult> {
        let call = self.replay_day.ok_or_else(required)?;
        let (result,) = with_metered_store(&mut self.store, &self.metrics, |store| {
            call.call(
                store,
                (
                    configuration.clone(),
                    request.clone(),
                    observations.to_vec(),
                    at.into(),
                ),
            )
        })?;
        result.ok_or_else(invalid)
    }
}
