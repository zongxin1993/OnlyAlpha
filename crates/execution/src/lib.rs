//! Isolated execution planning and exact committed projection recovery.
//! Storage drivers, provider rules and official Runtime activation remain outside this library.
mod components;
mod model;
mod perpetual;
mod perpetual_fees;
mod planning;
mod spot;
mod working;
pub use components::Components;
pub use model::{Error, Prepared, digest, input_id};
pub use planning::AdmissionPreview;
pub use working::{
    AttributionOwnerCut, AttributionOwnerFee, AttributionOwnerLedger, AttributionOwnerPosition,
    AttributionOwnerWindow, CashAllocationBook, CashFillBefore, CashFillObservation,
    CompletedWorkingState, MINUTE_EVIDENCE_PAGE_ROWS, MemoryAdmission, OriginalEvidence,
    ReplayCheck, VerifiedCashPositionFill, WorkingState, WorkingStep, minute_bar_reference,
    spot_execution_fingerprint,
};
mod coordinator;
pub use coordinator::{CommitIntent, Record, Store, coordinate, pending_events, recover};

mod margin;
mod valuation;

mod reconciliation;
pub use reconciliation::LedgerReconciliation;

mod performance;
pub use performance::{RuntimeCashFlowPerformance, RuntimeCashFlowWindow, RuntimePerformance};

mod backtest_result;
pub use backtest_result::{BacktestResult, TranscriptDraft};
mod finite_result;
pub use finite_result::{
    FiniteFundingSource, VerifiedFiniteBacktestResult, verify_finite_backtest_result,
    verify_finite_backtest_result_with_funding_source,
};

#[cfg(test)]
extern crate self as onlyalpha_execution;
// 单一 support 挂载点：单元与集成编译各自按 crate 根解析，避免同文件重复 mod。
// support 按父作用域契约读取这两个参考向量，与既有集成目标根作用域写法一致。
#[cfg(test)]
const FIXTURE: &str = include_str!("../../../test-data/execution/domain-inputs.json");
#[cfg(test)]
const SETTLEMENT_FIXTURE: &str = include_str!("../../../test-data/settlement/common-v1.json");
#[cfg(test)]
#[path = "tests/prepared_record_tests.rs"]
mod prepared_record_tests;
#[cfg(test)]
#[path = "tests/projection_digest_tests.rs"]
mod projection_digest_tests;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
pub(crate) mod support;

#[cfg(test)]
#[path = "tests/valuation_ledger_view_tests.rs"]
mod valuation_ledger_view_tests;

pub use onlyalpha_domain::market_source::OnlyMarketSourceCut as MarketSourceCut;

pub use perpetual::funding_boundary;

mod projection_data;
pub use projection_data::{FundingDraft, ProjectionData};
