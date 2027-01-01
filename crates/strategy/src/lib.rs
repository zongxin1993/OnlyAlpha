//! 策略作者回调、冻结定义和工件绑定。
pub mod callback;
pub mod conditions;
pub mod definition;
pub mod entry;
pub mod freeze;
pub mod limits;
pub mod management;
pub mod partial;
mod record;
pub mod reentry;
pub mod sizing;
pub mod timing;
pub mod weekly_momentum_top10;
pub mod weighted;
pub use record::record_fingerprint;

#[cfg(test)]
#[path = "tests/freeze_tests.rs"]
mod freeze_tests;

#[cfg(test)]
#[path = "tests/weekly_momentum_top10.rs"]
mod weekly_momentum_top10_tests;
