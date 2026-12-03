//! Independent replay of the frozen Tushare observations.
#[cfg(target_arch = "wasm32")]
use onlyalpha_wasm_guest::source_daily::exports::onlyalpha::provider::source_daily_verification as wire;
#[cfg(target_arch = "wasm32")]
#[path = "../../src/day_wire.rs"]
mod day;
#[cfg(target_arch = "wasm32")]
mod guest;

#[cfg(target_arch = "wasm32")]
#[path = "../../src/calendar_wire.rs"]
mod calendar_wire;
