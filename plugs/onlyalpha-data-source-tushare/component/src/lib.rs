//! Stateful Tushare execution component. All network and clock effects belong to the host.
#[cfg(target_arch = "wasm32")]
use onlyalpha_wasm_guest::source::exports::onlyalpha::provider::source as wire;
#[cfg(target_arch = "wasm32")]
#[path = "../../src/day_wire.rs"]
mod day;
#[cfg(target_arch = "wasm32")]
mod guest;
#[cfg(target_arch = "wasm32")]
onlyalpha_wasm_guest::retain_source_authority_types!();

#[cfg(target_arch = "wasm32")]
#[path = "../../src/calendar_wire.rs"]
mod calendar_wire;

#[cfg(target_arch = "wasm32")]
#[path = "../../src/lookup_wire.rs"]
mod lookup_wire;
