//! Built-in financial indicators composed strictly from certified dual-kernel operators.

pub mod builtin;
pub mod compose;

pub use builtin::{
    MACDCross, MovingAverage, RSIZone, UtcSessionVWAP, UtcSessionVwapState, atr, bbands, dema, ema,
    hma, ma, macd, obv, rma, roc, rolling_volatility, rsi, sma, stochastic, tema, trima, vwap, wma,
    zlema, zscore,
};
pub use compose::{
    ComposedIndicator, ComposedStream, IndicatorDefinition, IndicatorNode, IndicatorState, Result,
};
pub use onlyalpha_operators::algebra::{Columns, Decimal, Error as IndicatorError};

#[cfg(test)]
#[path = "tests/talib_indicators.rs"]
mod talib_indicators;

#[cfg(test)]
#[path = "tests/talib_rust_reference.rs"]
mod talib_rust_reference;

#[cfg(test)]
#[path = "tests/talib_moving_averages.rs"]
mod talib_moving_averages;
