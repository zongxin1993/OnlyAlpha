//! Independent Tushare security lookup verification.
#[cfg(target_arch = "wasm32")]
mod guest;

#[cfg(target_arch = "wasm32")]
use onlyalpha_wasm_guest::source_lookup::exports::onlyalpha::provider::source_lookup_verification as wire;

#[cfg(target_arch = "wasm32")]
#[path = "../../src/calendar_wire.rs"]
mod calendar_wire;

#[cfg(target_arch = "wasm32")]
#[path = "../../src/lookup_wire.rs"]
mod lookup_wire;
