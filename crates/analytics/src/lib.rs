//! Deterministic calculations over caller-owned financial observations.

mod cash_flows;
mod drawdown;
mod money_weighted;
mod numeric;
mod returns;

pub use cash_flows::{
    CASH_FLOW_RETURN_VERSION, CashFlowBoundary, CashFlowDayCount, CashFlowReturnReport,
    CashFlowValuation, ExternalCashFlow, analyze_cash_flows,
};
pub use drawdown::{
    DRAWDOWN_CALCULATION_VERSION, DrawdownBasis, DrawdownInterval, DrawdownObservation,
    DrawdownReport, EquityPoint, analyze_equity,
};
pub use numeric::equity_change_rate;
pub use returns::{
    PerformanceReport, PeriodAxis, PeriodFrequency, PeriodReturn, RETURN_CALCULATION_VERSION,
    ReturnSettings, analyze_returns,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalyticsError {
    InvalidInput(&'static str),
    Numeric(&'static str),
}

impl std::fmt::Display for AnalyticsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(reason) => write!(formatter, "invalid analytics input: {reason}"),
            Self::Numeric(reason) => write!(formatter, "analytics numeric error: {reason}"),
        }
    }
}

impl std::error::Error for AnalyticsError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnavailableReason {
    EmptySample,
    MissingPeriods,
    InsufficientSample,
    ZeroDenominator,
    NoPositiveBasis,
    MissingValuation,
    NonPositiveBasis,
    EmptyWindow,
    SameUtcDay,
    NoRoot,
    Indeterminate,
    UniquenessUnproven,
    RootOutsideRange,
    NumericUncertain,
    ResourceLimit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Metric<T> {
    Value(T),
    Unavailable(UnavailableReason),
}
