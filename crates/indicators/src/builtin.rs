//! Built-in financial indicators composed strictly from certified operators.

mod alma;
mod atr;
mod bbands;
mod dema;
mod ema;
mod hma;
mod kama;
mod ma;
mod macd;
mod mama;
mod moving_average;
mod obv;
mod rma;
mod roc;
mod rolling_volatility;
mod rsi;
mod sma;
mod stochastic;
mod t3;
mod tema;
mod trima;
mod utc_session_vwap;
mod vidya;
mod vwap;
mod wma;
mod zlema;
mod zscore;

pub use atr::atr;
pub use bbands::bbands;
pub use dema::dema;
pub use ema::ema;
pub use hma::hma;
pub use ma::ma;
pub use macd::{MACDCross, macd};
pub use moving_average::MovingAverage;
pub use obv::obv;
pub use rma::rma;
pub use roc::roc;
pub use rolling_volatility::rolling_volatility;
pub use rsi::{RSIZone, rsi};
pub use sma::sma;
pub use stochastic::stochastic;
pub use tema::tema;
pub use trima::trima;
pub use utc_session_vwap::{UtcSessionVWAP, UtcSessionVwapState};
pub use vwap::vwap;
pub use wma::wma;
pub use zlema::zlema;
pub use zscore::zscore;

use onlyalpha_operators::algebra::{Decimal, Parameters};
use std::num::NonZeroUsize;

fn period_params(period: NonZeroUsize) -> Parameters {
    Parameters {
        period: Some(period),
        ..Default::default()
    }
}

fn scale_params(factor: Decimal) -> Parameters {
    Parameters {
        factor: Some(factor),
        ..Default::default()
    }
}
