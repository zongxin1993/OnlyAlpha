//! Binance provider protocols and WASM installation.
#[cfg(not(target_arch = "wasm32"))]
pub mod spot_archive;
#[cfg(not(target_arch = "wasm32"))]
pub mod spot_rest;

pub mod spot_normalize;
pub mod wire;

/// Canonical Spot Trade / venue Reference 转换，不隐含已安装事实采集流。
pub mod spot_facts;
#[cfg(not(target_arch = "wasm32"))]
pub mod usdm_archive;
/// Canonical USD-M 历史参考价、资金费事实转换。
pub mod usdm_contract_history;
pub mod usdm_facts;
#[cfg(not(target_arch = "wasm32"))]
pub mod usdm_funding_replay;
pub mod usdm_reference_history;

pub mod reference_capture;
#[cfg(not(target_arch = "wasm32"))]
pub mod reference_store;

pub mod spot_reference;
mod usdm_reference;

#[cfg(not(target_arch = "wasm32"))]
pub mod component_installation;
