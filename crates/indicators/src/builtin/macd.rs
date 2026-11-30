use super::ema::append_ema;
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::{Decimal, Error, Operator, Parameters};
use std::num::NonZeroUsize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MACDCross {
    None,
    Golden,
    Death,
}

impl MACDCross {
    pub fn from_histograms(previous: Option<&Decimal>, current: Option<&Decimal>) -> Self {
        let Some(curr) = current else {
            return Self::None;
        };
        let zero = Decimal::from(0);
        let prev = previous.unwrap_or(&zero);
        if curr > &zero && prev <= &zero {
            Self::Golden
        } else if curr < &zero && prev >= &zero {
            Self::Death
        } else {
            Self::None
        }
    }
}

pub fn macd(
    fast: NonZeroUsize,
    slow: NonZeroUsize,
    signal: NonZeroUsize,
) -> Result<ComposedIndicator> {
    if fast.get() < 2 || slow.get() < 2 {
        return Err(Error::InvalidParameters);
    }
    let (fast, slow) = (fast.min(slow), fast.max(slow));
    let mut b = Builder::with_working_precision(1);
    let x = b.input(0);
    let slow_ema = append_ema(&mut b, x, slow, None)?;
    let fast_ema = append_ema(&mut b, x, fast, Some(slow_ema))?;
    let dif = b.op(
        Operator::Subtract,
        Parameters::default(),
        &[fast_ema, slow_ema],
    )?;
    let dea = append_ema(&mut b, dif, signal, None)?;
    let histogram = b.op(Operator::Subtract, Parameters::default(), &[dif, dea])?;
    let line = b.op(Operator::RequireValid, Parameters::default(), &[dif, dea])?;
    Ok(b.finish(vec![line, dea, histogram], slow.get() + signal.get() - 1))
}
