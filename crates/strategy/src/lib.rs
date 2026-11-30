//! 策略作者回调、冻结定义和工件绑定。
pub mod callback;
pub mod definition;
pub mod freeze;
mod record;
pub use record::record_fingerprint;

#[cfg(test)]
#[path = "tests/freeze_tests.rs"]
mod freeze_tests;
