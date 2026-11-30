use super::{period_params, scale_params};
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::{Decimal, Operator, Parameters};
use std::num::NonZeroUsize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RSIZone {
    Oversold,
    Neutral,
    Overbought,
}

impl RSIZone {
    pub fn from_value(value: Option<&Decimal>) -> Self {
        let Some(v) = value else {
            return Self::Neutral;
        };
        if *v < 30 {
            Self::Oversold
        } else if *v > 70 {
            Self::Overbought
        } else {
            Self::Neutral
        }
    }
}

pub fn rsi(period: NonZeroUsize) -> Result<ComposedIndicator> {
    let mut b = Builder::new(1);
    let x = b.input(0);
    let zero = b.constant(Decimal::from(0));
    let fifty = b.constant(Decimal::from(50));
    let change = b.op(Operator::Delta, period_params(NonZeroUsize::MIN), &[x])?;
    let gain = b.op(
        Operator::Where,
        Parameters::default(),
        &[change, change, zero],
    )?;
    let abs_change = b.op(Operator::Abs, Parameters::default(), &[change])?;
    let loss = b.op(
        Operator::Where,
        Parameters::default(),
        &[change, zero, abs_change],
    )?;
    let avg_gain = b.op(Operator::RMA, period_params(period), &[gain])?;
    let avg_loss = b.op(Operator::RMA, period_params(period), &[loss])?;
    let total = b.op(Operator::Add, Parameters::default(), &[avg_gain, avg_loss])?;
    let ratio = b.op(Operator::Divide, Parameters::default(), &[avg_gain, total])?;
    let pct = b.op(Operator::Scale, scale_params(Decimal::from(100)), &[ratio])?;
    let out = b.op(Operator::Where, Parameters::default(), &[total, pct, fifty])?;
    Ok(b.finish(vec![out], period.get().saturating_add(1)))
}
