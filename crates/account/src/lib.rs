//! Market-independent scoped cash state. No official Runtime admission or effects.
mod manager;
mod model;
mod reconciliation;
mod recovery;
mod reservation;
pub use manager::Manager;
pub use model::{Error, Outcome, Status, digest};

mod performance;
pub use performance::{Performance, equity_drawdown};

mod cash_flow_performance;
pub use cash_flow_performance::{
    AccountCashFlowBoundary, AccountCashFlowEquityEvidence, AccountCashFlowPerformance,
    AccountExternalCashFlow,
};
pub use onlyalpha_analytics::{
    CashFlowReturnReport, Metric as CashFlowMetric, UnavailableReason as CashFlowUnavailableReason,
};

#[cfg(test)]
#[path = "tests/extension_tests.rs"]
mod extension_tests;
