//! Tushare 的配置声明、服务商协议、Wasm 安装与原件归档。
pub mod daily;
#[cfg(not(target_arch = "wasm32"))]
mod http;
#[cfg(not(target_arch = "wasm32"))]
pub mod mapping;
pub mod protocol;
#[cfg(not(target_arch = "wasm32"))]
pub mod wasm;
