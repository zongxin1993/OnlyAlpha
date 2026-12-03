//! Binance Spot 私有协议边界。场所观察由 Runtime 确认应用。
use onlyalpha_broker::{BrokerCommand, Error};
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub mod codec;
pub mod normalize;
pub mod wire_response;
pub use codec::usdm_order_parameters;
use codec::*;
type Result<T> = std::result::Result<T, Error>;
fn err(code: &str) -> Error {
    Error::new(code)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
#[cfg(not(target_arch = "wasm32"))]
include!("native.rs");
