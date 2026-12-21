use crate::config::{HostMetrics, SandboxState};
use crate::sandbox::{CompiledComponent, with_metered_store};
use crate::{Error, ResourceBudget, Result, WasmHostEngine, provider_contract};
use std::sync::{Arc, Mutex};
use wasmtime::{
    Store,
    component::{Instance, Linker, ResourceType},
};

pub(crate) mod broker {
    wasmtime::component::bindgen!({
        path: "../../contracts/wasm/v3",
        world: "broker-provider",
        additional_derives: [PartialEq, Eq, serde::Serialize, serde::Deserialize],
    });
}

pub(crate) mod source {
    wasmtime::component::bindgen!({
        path: "../../contracts/wasm/v3",
        world: "data-source-provider",
        additional_derives: [PartialEq, Eq, serde::Serialize, serde::Deserialize],
        with: {
            "onlyalpha:provider/authority@1.0.0": super::broker::onlyalpha::provider::authority,
        },
    });
}

pub(crate) mod market {
    wasmtime::component::bindgen!({
        path: "../../contracts/wasm/v3",
        world: "market-provider",
        additional_derives: [PartialEq, Eq],
    });
}

use broker::onlyalpha::provider::authority;

#[derive(Clone, Copy)]
pub(crate) enum World {
    Broker,
    DataSource,
    Market,
    MarketHistory,
}

impl World {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Broker => "broker-provider",
            Self::DataSource => "data-source-provider",
            Self::Market => "market-provider",
            Self::MarketHistory => "market-history-provider",
        }
    }
}

pub(crate) struct ProviderComponent {
    compiled: Arc<CompiledComponent>,
    budget: ResourceBudget,
    handles: usize,
    requires_authority: bool,
}

impl ProviderComponent {
    pub(crate) fn compile(
        engine: Arc<WasmHostEngine>,
        world: World,
        bytes: &[u8],
        artifact: &str,
        budget: ResourceBudget,
        handles: usize,
    ) -> Result<Self> {
        Self::check_handles(handles)?;
        let compiled = CompiledComponent::compile_artifact(engine, bytes, artifact, budget)?;
        provider_contract::verify(compiled.component(), world.name())?;
        Ok(Self {
            compiled: Arc::new(compiled),
            budget,
            handles,
            requires_authority: matches!(world, World::Broker | World::DataSource),
        })
    }

    fn check_handles(handles: usize) -> Result<()> {
        if !(3..=4096).contains(&handles) {
            return Err(Error::InvalidBudget(
                "invalid provider component handle limit".into(),
            ));
        }
        Ok(())
    }

    /// Only the two immutable rule worlds retain code between opens. A managed
    /// plugin must release its own compiled reference on unload.
    pub(crate) fn frozen_market(
        world: World,
        bytes: &[u8],
        artifact: &str,
        budget: ResourceBudget,
        handles: usize,
    ) -> Result<Self> {
        static MARKET: Mutex<Option<Arc<CompiledComponent>>> = Mutex::new(None);
        static HISTORY: Mutex<Option<Arc<CompiledComponent>>> = Mutex::new(None);
        let slot = match world {
            World::Market => &MARKET,
            World::MarketHistory => &HISTORY,
            _ => {
                return Err(Error::InvalidHostInput(
                    "expected frozen market rules".into(),
                ));
            }
        };
        let mut slot = slot.lock().map_err(|_| Error::LockPoisoned)?;
        if let Some(code) = slot.as_ref().filter(|c| c.artifact_sha256() == artifact) {
            let compiled = Arc::clone(code);
            drop(slot);
            Self::check_handles(handles)?;
            CompiledComponent::check_artifact(bytes, artifact, budget)?;
            provider_contract::verify(compiled.component(), world.name())?;
            return Ok(Self {
                compiled,
                budget,
                handles,
                requires_authority: false,
            });
        }
        let current = Self::compile(
            Arc::new(WasmHostEngine::new()?),
            world,
            bytes,
            artifact,
            budget,
            handles,
        )?;
        *slot = Some(Arc::clone(&current.compiled));
        Ok(current)
    }

    pub(crate) fn artifact(&self) -> &str {
        self.compiled.artifact_sha256()
    }

    pub(crate) fn instantiate(&self) -> Result<ProviderInstance> {
        let engine = self.compiled.engine().engine();
        let metrics = self.compiled.engine().metrics_handle();
        let mut store = Store::new(engine, SandboxState::new(self.budget, Arc::clone(&metrics)));
        store.limiter(|state| state);
        store.set_max_component_handles(self.handles);
        let mut linker = Linker::new(engine);
        if self.requires_authority {
            link_authority(&mut linker)?;
        }
        let instance = with_metered_store(&mut store, &metrics, |store| {
            linker.instantiate(store, self.compiled.component())
        })?;
        Ok(ProviderInstance {
            instance,
            store,
            metrics,
            next_authority: 1,
        })
    }
}

fn link_authority(linker: &mut Linker<SandboxState>) -> Result<()> {
    let mut authority = linker
        .instance("onlyalpha:provider/authority@1.0.0")
        .map_err(init_error)?;
    for (name, ty) in [
        ("source-read", ResourceType::host::<authority::SourceRead>()),
        (
            "source-record",
            ResourceType::host::<authority::SourceRecord>(),
        ),
        ("broker-read", ResourceType::host::<authority::BrokerRead>()),
        (
            "broker-submit",
            ResourceType::host::<authority::BrokerSubmit>(),
        ),
        (
            "broker-cancel",
            ResourceType::host::<authority::BrokerCancel>(),
        ),
        (
            "broker-reconcile",
            ResourceType::host::<authority::BrokerReconcile>(),
        ),
    ] {
        authority
            .resource(name, ty, |_, _| {
                Err(wasmtime::Error::msg(
                    "provider authority is borrowed, never guest-owned",
                ))
            })
            .map_err(init_error)?;
    }
    Ok(())
}

pub(crate) fn init_error(error: wasmtime::Error) -> Error {
    Error::HostInitialization(error.to_string())
}

pub(crate) struct ProviderInstance {
    instance: Instance,
    store: Store<SandboxState>,
    metrics: Arc<HostMetrics>,
    next_authority: u32,
}

impl ProviderInstance {
    /// Allocate a monotonically unique operation identity within this Store. Imported resources
    /// only occur as nominal borrows during the corresponding generated calls.
    pub(crate) fn operation_authority(&mut self) -> Result<u32> {
        let key = self.next_authority;
        self.next_authority = key
            .checked_add(1)
            .ok_or_else(|| Error::InvalidBudget("provider operation identity exhausted".into()))?;
        Ok(key)
    }
    pub(crate) fn bind<T>(
        &mut self,
        bind: impl FnOnce(&mut Store<SandboxState>, &Instance) -> wasmtime::Result<T>,
    ) -> Result<T> {
        bind(&mut self.store, &self.instance).map_err(init_error)
    }

    pub(crate) fn call<T>(
        &mut self,
        call: impl FnOnce(&mut Store<SandboxState>) -> wasmtime::Result<T>,
    ) -> Result<T> {
        with_metered_store(&mut self.store, &self.metrics, call)
    }
}
