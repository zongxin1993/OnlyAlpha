//! Crypto market rules and versioned spot rule inputs.

mod instrument;
pub mod spot;

pub mod market_policy;
pub mod reference;

#[cfg(test)]
#[path = "tests/usdm_backtest_policy.rs"]
mod usdm_backtest_policy;
