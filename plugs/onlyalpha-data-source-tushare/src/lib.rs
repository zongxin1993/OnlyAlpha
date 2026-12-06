//! Tushare 的配置声明、服务商协议、Wasm 安装与原件归档。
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
