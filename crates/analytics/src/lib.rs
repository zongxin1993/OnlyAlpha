//! Deterministic calculations over caller-owned financial observations.

mod drawdown;
mod numeric;
mod returns;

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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Metric<T> {
    Value(T),
    Unavailable(UnavailableReason),
}
