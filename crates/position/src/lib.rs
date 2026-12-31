//! Isolated Position semantics. No Runtime activation or external effects.
mod checkpoint;
mod finite;
mod manager;
pub use finite::PositionPrefix;
mod valuation;
pub use valuation::{CashPositionValue, ValuationEffect, ValuationReplay};
mod model;
mod reconciliation;
mod recovery;
mod reservation;
pub use manager::Manager;
pub use model::{Error, Outcome, Status, average_cost, digest, release_cost};
mod funding;
pub use funding::FundingEffect;
pub use onlyalpha_domain::market_source::OnlyMarketSourceCut as MarketSourceCut;

mod trade_evidence;
pub use trade_evidence::TradeEvidence;

#[cfg(test)]
#[path = "tests/finite_cash.rs"]
mod finite_cash_tests;
