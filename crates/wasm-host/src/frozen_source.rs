//! Installed, independently replayed frozen history. Each read creates two isolated stores.
use crate::{
    Error, ResourceBudget, Result, WasmHostEngine,
    config::{HostMetrics, SandboxState},
    is_valid_sha256_hex,
    provider::init_error,
    provider_contract,
    sandbox::{CompiledComponent, with_metered_store},
    sha256_hex,
};
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar, time::OnlyTimestamp};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use std::{collections::BTreeSet, sync::Arc};
use wasmtime::{
    Store,
    component::{ComponentType, Instance, Lift, Linker, Lower, TypedFunc},
};

pub const EXECUTION_WORLD: &str = "onlyalpha:provider/frozen-source-v1@1.0.0";
pub const VERIFIER_WORLD: &str = "onlyalpha:provider/frozen-source-verifier-v1@1.0.0";
pub const REFERENCE_EXECUTION_WORLD: &str = "onlyalpha:provider/frozen-reference-v1@1.0.0";
pub const REFERENCE_VERIFIER_WORLD: &str = "onlyalpha:provider/frozen-reference-verifier-v1@1.0.0";

mod references;
pub use references::{FrozenReferenceOutput, FrozenReferences};
const PAGE: u16 = 8;
const MAX_ROWS: usize = 1440;
const MAX_BYTES: usize = 8 * 1024 * 1024;
type GuestResult<T> = std::result::Result<T, String>;
fn invalid(s: &str) -> Error {
    Error::InvalidArtifact(format!("frozen history: {s}"))
}

pub struct FrozenArtifact<'a> {
    pub bytes: &'a [u8],
    pub sha256: &'a str,
}
#[derive(Clone, ComponentType, Lower)]
#[component(record)]
pub struct FrozenObject {
    pub role: String,
    pub sha256: String,
    pub bytes: Vec<u8>,
}
#[derive(Clone, ComponentType, Lower)]
#[component(record)]
pub struct FrozenRequest {
    pub instrument: String,
    pub minutes: u16,
    #[component(name = "start-ms")]
    pub start_ms: i64,
    #[component(name = "end-ms")]
    pub end_ms: i64,
}
impl FrozenRequest {
    fn count(&self) -> Result<usize> {
        let stride = i64::from(self.minutes) * 60_000;
        let d = self
            .end_ms
            .checked_sub(self.start_ms)
            .ok_or_else(|| invalid("window overflow"))?;
        if self.instrument.is_empty()
            || self.instrument.len() > 128
            || stride == 0
            || self.start_ms < 0
            || d <= 0
            || d % stride != 0
        {
            return Err(invalid("invalid request"));
        }
        usize::try_from(d / stride)
            .ok()
            .filter(|n| *n <= MAX_ROWS)
            .ok_or_else(|| invalid("row limit"))
    }
}
#[derive(PartialEq, ComponentType, Lift)]
#[component(record)]
struct Observation {
    #[component(name = "fact-id")]
    fact_id: String,
    bar: String,
}
#[derive(PartialEq, ComponentType, Lift)]
#[component(record)]
struct Page {
    binding: String,
    ordinal: u32,
    observations: Vec<Observation>,
    complete: bool,
}
pub struct FrozenOutput {
    pub bars: Vec<OnlyBar>,
    pub fact_ids: Vec<String>,
    pub provenance: Value,
}

trait FrozenPage: Lift + PartialEq + 'static {
    const EXECUTE: (&'static str, &'static str);
    const VERIFY: (&'static str, &'static str);
    const BINDING: &'static str;
}
impl FrozenPage for Page {
    const EXECUTE: (&'static str, &'static str) = (
        "frozen-source-v1",
        "onlyalpha:provider/frozen-history@1.0.0",
    );
    const VERIFY: (&'static str, &'static str) = (
        "frozen-source-verifier-v1",
        "onlyalpha:provider/frozen-verification@1.0.0",
    );
    const BINDING: &'static str = "FROZEN_HISTORY_V1";
}

struct Endpoint<P: FrozenPage> {
    store: Store<SandboxState>,
    metrics: Arc<HostMetrics>,
    begin: TypedFunc<(FrozenRequest, String, Vec<FrozenObject>), (GuestResult<String>,)>,
    page: TypedFunc<(String, u32, u16), (GuestResult<P>,)>,
}
fn function<P, R>(
    store: &mut Store<SandboxState>,
    instance: &Instance,
    interface: &str,
    name: &str,
) -> Result<TypedFunc<P, R>>
where
    P: wasmtime::component::ComponentNamedList + Lower,
    R: wasmtime::component::ComponentNamedList + Lift,
{
    let group = instance
        .get_export_index(&mut *store, None, interface)
        .ok_or_else(|| invalid("missing interface"))?;
    let id = instance
        .get_export_index(&mut *store, Some(&group), name)
        .ok_or_else(|| invalid("missing function"))?;
    instance.get_typed_func(store, &id).map_err(init_error)
}

struct InstalledWorld {
    compiled: CompiledComponent,
    interface: &'static str,
    budget: ResourceBudget,
}
impl InstalledWorld {
    fn compile(
        engine: Arc<WasmHostEngine>,
        artifact: FrozenArtifact<'_>,
        world: &str,
        interface: &'static str,
        budget: ResourceBudget,
    ) -> Result<Self> {
        let compiled =
            CompiledComponent::compile_artifact(engine, artifact.bytes, artifact.sha256, budget)?;
        provider_contract::verify(compiled.component(), world)?;
        Ok(Self {
            compiled,
            interface,
            budget,
        })
    }
    fn create<P: FrozenPage>(
        &self,
        plugin: &str,
        configuration: &str,
    ) -> Result<(Endpoint<P>, Value)> {
        let engine = self.compiled.engine();
        let metrics = engine.metrics_handle();
        let mut store = Store::new(
            engine.engine(),
            SandboxState::new(self.budget, Arc::clone(&metrics)),
        );
        store.limiter(|s| s);
        store.set_max_component_handles(0);
        let linker = Linker::new(engine.engine());
        let instance = with_metered_store(&mut store, &metrics, |s| {
            linker.instantiate(s, self.compiled.component())
        })?;
        let metadata =
            function::<(), ((String, String),)>(&mut store, &instance, self.interface, "metadata")?;
        let ((id, version),) = with_metered_store(&mut store, &metrics, |s| metadata.call(s, ()))?;
        if id != plugin || version.is_empty() || version.len() > 64 {
            return Err(invalid("plugin metadata mismatch"));
        }
        let validate = function::<(&str,), (bool,)>(
            &mut store,
            &instance,
            self.interface,
            "validate-configuration",
        )?;
        if !with_metered_store(&mut store, &metrics, |s| validate.call(s, (configuration,)))?.0 {
            return Err(invalid("configuration rejected"));
        }
        let create = function::<(&str,), (GuestResult<String>,)>(
            &mut store,
            &instance,
            self.interface,
            "create",
        )?;
        let (profile,) =
            with_metered_store(&mut store, &metrics, |s| create.call(s, (configuration,)))?;
        let profile = parse_record(profile.map_err(|e| invalid(&e))?.as_bytes(), 32_768)
            .map_err(|_| invalid("invalid profile"))?;
        if profile["plugin_id"] != id || profile["version"] != version {
            return Err(invalid("created profile mismatch"));
        }
        let begin = function(&mut store, &instance, self.interface, "begin")?;
        let page = function(&mut store, &instance, self.interface, "read-page")?;
        Ok((
            Endpoint {
                store,
                metrics,
                begin,
                page,
            },
            profile,
        ))
    }
}
impl<P: FrozenPage> Endpoint<P> {
    fn begin(
        &mut self,
        request: &FrozenRequest,
        binding: &str,
        objects: &[FrozenObject],
    ) -> Result<Value> {
        let (result,) = with_metered_store(&mut self.store, &self.metrics, |s| {
            self.begin
                .call(s, (request.clone(), binding.into(), objects.to_vec()))
        })?;
        parse_record(result.map_err(|e| invalid(&e))?.as_bytes(), 32_768)
            .map_err(|_| invalid("provenance record"))
    }
    fn page(&mut self, binding: &str, ordinal: u32) -> Result<P> {
        let (result,) = with_metered_store(&mut self.store, &self.metrics, |s| {
            self.page.call(s, (binding.into(), ordinal, PAGE))
        })?;
        result.map_err(|e| invalid(&e))
    }
}
pub struct FrozenSource {
    execution: InstalledWorld,
    verifier: InstalledWorld,
    plugin: String,
    config: String,
    profile: Value,
}
impl FrozenSource {
    pub fn install(
        execution: FrozenArtifact<'_>,
        verifier: FrozenArtifact<'_>,
        expected_plugin: &str,
        configuration: &Value,
    ) -> Result<Self> {
        Self::install_pages::<Page>(execution, verifier, expected_plugin, configuration)
    }
    fn install_pages<P: FrozenPage>(
        execution: FrozenArtifact<'_>,
        verifier: FrozenArtifact<'_>,
        expected_plugin: &str,
        configuration: &Value,
    ) -> Result<Self> {
        if execution.sha256 == verifier.sha256
            || expected_plugin.is_empty()
            || expected_plugin.len() > 128
        {
            return Err(invalid("installation identity"));
        }
        let config = String::from_utf8(
            encode_record(configuration, 32_768).map_err(|_| invalid("configuration limit"))?,
        )
        .map_err(|_| invalid("configuration"))?;
        let budget = ResourceBudget {
            max_fuel_per_call: crate::HARD_MAX_FUEL_PER_CALL,
            max_host_lift_bytes: 128 * 1024,
            ..ResourceBudget::default()
        };
        let engine = Arc::new(WasmHostEngine::new()?);
        let execution = InstalledWorld::compile(
            engine.clone(),
            execution,
            P::EXECUTE.0,
            P::EXECUTE.1,
            budget,
        )?;
        let verifier = InstalledWorld::compile(engine, verifier, P::VERIFY.0, P::VERIFY.1, budget)?;
        let (_, profile) = execution.create::<P>(expected_plugin, &config)?;
        if verifier.create::<P>(expected_plugin, &config)?.1 != profile {
            return Err(invalid("independent profile mismatch"));
        }
        Ok(Self {
            execution,
            verifier,
            plugin: expected_plugin.into(),
            config,
            profile,
        })
    }
    pub fn profile(&self) -> &Value {
        &self.profile
    }
    fn open<P: FrozenPage>(
        &self,
        request: &FrozenRequest,
        objects: &[FrozenObject],
    ) -> Result<(Endpoint<P>, Endpoint<P>, String, Value)> {
        let mut roles = BTreeSet::new();
        let mut size = 0usize;
        if objects.is_empty() || objects.len() > 8 {
            return Err(invalid("original count"));
        }
        for o in objects {
            size = size
                .checked_add(o.bytes.len())
                .ok_or_else(|| invalid("size overflow"))?;
            if size > MAX_BYTES
                || o.bytes.is_empty()
                || o.role.is_empty()
                || o.role.len() > 64
                || !roles.insert(&o.role)
                || !is_valid_sha256_hex(&o.sha256)
                || sha256_hex(&o.bytes) != o.sha256
            {
                return Err(invalid("original manifest mismatch"));
            }
        }
        let entries = objects
            .iter()
            .map(|o| (&o.role, &o.sha256, o.bytes.len()))
            .collect::<BTreeSet<_>>();
        let binding = sha256_hex(
            &encode_record(
                &json!([
                    P::BINDING,
                    self.execution.compiled.artifact_sha256(),
                    self.verifier.compiled.artifact_sha256(),
                    self.config,
                    request.instrument,
                    request.minutes,
                    request.start_ms,
                    request.end_ms,
                    entries
                ]),
                65536,
            )
            .map_err(|_| invalid("request identity"))?,
        );
        let (mut reader, profile) = self.execution.create::<P>(&self.plugin, &self.config)?;
        let (mut verifier, verified_profile) =
            self.verifier.create::<P>(&self.plugin, &self.config)?;
        if profile != self.profile || verified_profile != self.profile {
            return Err(invalid("changed profile"));
        }
        let provenance = reader.begin(request, &binding, objects)?;
        if provenance != verifier.begin(request, &binding, objects)? {
            return Err(invalid("independent provenance mismatch"));
        }
        Ok((reader, verifier, binding, provenance))
    }
    pub fn read(&self, request: &FrozenRequest, objects: &[FrozenObject]) -> Result<FrozenOutput> {
        let count = request.count()?;
        let (mut reader, mut verifier, binding, provenance) =
            self.open::<Page>(request, objects)?;
        let mut bars = Vec::with_capacity(count);
        let mut fact_ids = Vec::with_capacity(count);
        let mut unique = BTreeSet::new();
        for ordinal in 0..count.div_ceil(usize::from(PAGE)) as u32 {
            let page = reader.page(&binding, ordinal)?;
            if page != verifier.page(&binding, ordinal)?
                || page.ordinal != ordinal
                || page.binding != binding
                || page.observations.len() != usize::from(PAGE).min(count - bars.len())
                || page.complete != (bars.len() + page.observations.len() == count)
            {
                return Err(invalid("independent page or sequence mismatch"));
            }
            for row in page.observations {
                let record =
                    parse_record(row.bar.as_bytes(), 8192).map_err(|_| invalid("bar encoding"))?;
                let bar =
                    OnlyBar::from_record(&record).map_err(|_| invalid("invalid domain Bar"))?;
                let stride = i64::from(request.minutes) * 60_000;
                let start = request.start_ms + bars.len() as i64 * stride;
                let timestamp = |ms: i64| {
                    OnlyTimestamp::from_unix_millis(ms.into())
                        .to_datetime_exact()
                        .map_err(|_| invalid("time range"))
                };
                if !is_valid_sha256_hex(&row.fact_id)
                    || !unique.insert(row.fact_id.clone())
                    || bar.to_record() != record
                    || bar.instrument_id().to_string() != request.instrument
                    || !*bar.is_closed()
                    || *bar.bar_start() != timestamp(start)?
                    || *bar.bar_end() != timestamp(start + stride)?
                    || bar.ts_event() != bar.bar_end()
                    || bar.ts_init() < bar.ts_event()
                    || record["bar_type"]["semantic"]["formation"]["window_minutes"]
                        != request.minutes
                    || record["bar_type"]["semantic"]["formation"]["stride_minutes"]
                        != request.minutes
                    || record["bar_type"]["semantic"]["price_type"] != "LAST"
                    || record["bar_type"]["semantic"]["adjustment_policy"] != "RAW"
                {
                    return Err(invalid("canonical fact identity or history axis"));
                }
                fact_ids.push(row.fact_id);
                bars.push(bar);
            }
        }
        Ok(FrozenOutput {
            bars,
            fact_ids,
            provenance,
        })
    }
}
