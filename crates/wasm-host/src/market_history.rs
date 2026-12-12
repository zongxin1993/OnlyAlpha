//! Execute the exact zero-import historical market rule component and its frozen rule resource.
use std::sync::Arc;

use crate::{
    Error, ResourceBudget, Result, WasmHostEngine,
    provider::{ProviderComponent, ProviderInstance, World},
};
use wasmtime::component::ResourceAny;

mod bindings {
    wasmtime::component::bindgen!({
        path: "../../contracts/wasm/v3",
        world: "market-history-provider",
        additional_derives: [PartialEq, Eq],
    });
}

pub use bindings::exports::onlyalpha::provider::market_history::{RuleProfile, Violation, Window};

pub const WORLD: &str = "onlyalpha:provider/market-history-provider@1.0.0";
pub const PAGE_ROWS: usize = 4;
pub const BAR_BYTES: usize = 16 * 1024;
pub const CONFIG_BYTES: usize = 4096;
pub const SNAPSHOT_BYTES: usize = 128 * 1024;

/// The Wasm resource lives in this single instance. Dropping it releases the entire store.
pub struct HistoricalMarketRules {
    instance: ProviderInstance,
    bindings: bindings::MarketHistoryProvider,
    handle: ResourceAny,
    profile: RuleProfile,
}

impl HistoricalMarketRules {
    pub fn load(
        wasm: &[u8],
        artifact_sha256: &str,
        plugin_id: &str,
        version: &str,
        configuration: &[u8],
        snapshot: &[u8],
    ) -> Result<Self> {
        if configuration.len() > CONFIG_BYTES || snapshot.len() > SNAPSHOT_BYTES {
            return Err(Error::InvalidBudget(
                "historical market rule input too large".into(),
            ));
        }
        let engine = Arc::new(WasmHostEngine::new()?);
        let component = ProviderComponent::compile(
            engine,
            World::MarketHistory,
            wasm,
            artifact_sha256,
            ResourceBudget::default(),
            16,
        )?;
        let mut instance = component.instantiate()?;
        let bindings = instance
            .bind(|store, instance| bindings::MarketHistoryProvider::new(store, instance))?;
        let market = bindings.onlyalpha_provider_market_history();
        let metadata = instance.call(|store| market.call_metadata(store))?;
        if metadata.plugin_id != plugin_id || metadata.version != version {
            return Err(Error::BindingMismatch {
                plugin_id: plugin_id.into(),
                detail: "market history metadata mismatch".into(),
            });
        }
        let handle = instance
            .call(|store| market.call_bind(store, configuration, snapshot))?
            .map_err(|code| Error::GuestError {
                code,
                message: "market history rule binding failed".into(),
            })?;
        let profile = instance.call(|store| market.rules().call_profile(store, handle))?;
        if profile.configuration_sha256 != crate::sha256_hex(configuration)
            || profile.snapshot_sha256 != crate::sha256_hex(snapshot)
            || profile.from_ns >= profile.until_ns
            || profile.minutes == 0
            || [
                &profile.rule_version,
                &profile.market,
                &profile.instrument,
                &profile.basis,
            ]
            .iter()
            .any(|text| text.is_empty() || text.len() > 128)
        {
            return Err(Error::BindingMismatch {
                plugin_id: plugin_id.into(),
                detail: "invalid frozen market rule profile".into(),
            });
        }
        Ok(Self {
            instance,
            bindings,
            handle,
            profile,
        })
    }

    pub fn profile(&self) -> &RuleProfile {
        &self.profile
    }

    /// An inner error is an actual rule rejection. A trap or a malformed reply is a host error.
    pub fn check_page(
        &mut self,
        request: &Window,
        offset: u32,
        bars: &[Vec<u8>],
    ) -> Result<std::result::Result<(), Violation>> {
        if bars.is_empty()
            || bars.len() > PAGE_ROWS
            || bars
                .iter()
                .any(|row| row.is_empty() || row.len() > BAR_BYTES)
        {
            return Err(Error::InvalidBudget(
                "historical market Bar page too large".into(),
            ));
        }
        let market = self.bindings.onlyalpha_provider_market_history();
        let result = self.instance.call(|store| {
            market
                .rules()
                .call_check_page(store, self.handle, request, offset, bars)
        })?;
        if result.is_ok()
            && (request.instrument != self.profile.instrument
                || request.minutes != self.profile.minutes
                || request.start_ns < self.profile.from_ns
                || request.end_ns > self.profile.until_ns)
        {
            return Err(Error::GuestError {
                code: "MARKET_HISTORY_PROFILE_CONFLICT".into(),
                message: "accepted Bars outside the frozen rule profile".into(),
            });
        }
        if let Err(ref violation) = result
            && (violation.code.is_empty()
                || violation.code.len() > 128
                || violation.row.is_some_and(|n| {
                    n.checked_sub(offset)
                        .is_none_or(|delta| delta as usize >= bars.len())
                }))
        {
            return Err(Error::GuestError {
                code: "MARKET_HISTORY_INVALID_VIOLATION".into(),
                message: "invalid rule response".into(),
            });
        }
        Ok(result)
    }
}
