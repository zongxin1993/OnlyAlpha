//! Isolated deterministic Order component. No transport, execution permission or economic projections.
mod manager;
mod model;
mod recovery;
pub use manager::Manager;
pub use model::{ApplyResult, Error, Outcome, digest};

#[cfg(test)]
#[path = "tests/late_fills.rs"]
mod late_fill_tests;
#[cfg(test)]
#[path = "tests/order_budget.rs"]
mod order_budget_tests;
