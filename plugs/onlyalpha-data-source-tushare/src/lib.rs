//! Tushare 的配置声明、服务商协议、Wasm 安装与原件归档。
#[cfg(not(target_arch = "wasm32"))]
pub mod asset_return_archive;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tests/support/attribution_replay.rs"]
mod attribution_test_replay;
#[cfg(not(target_arch = "wasm32"))]
pub mod attribution_window;
#[cfg(not(target_arch = "wasm32"))]
pub mod benchmark_weights;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tests/csi300_attribution.rs"]
mod csi300_attribution_tests;
pub mod daily;
#[cfg(not(target_arch = "wasm32"))]
mod http;
#[cfg(not(target_arch = "wasm32"))]
pub mod industry;
#[cfg(not(target_arch = "wasm32"))]
pub mod industry_archive;
#[cfg(not(target_arch = "wasm32"))]
pub mod industry_attribution;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tests/support/industry.rs"]
mod industry_test_support;
#[cfg(not(target_arch = "wasm32"))]
pub mod mapping;
pub mod protocol;
#[cfg(not(target_arch = "wasm32"))]
pub mod wasm;
