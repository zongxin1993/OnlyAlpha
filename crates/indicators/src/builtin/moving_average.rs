use std::num::NonZeroUsize;

use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::{Error, MAX_WINDOW, Operator};

use super::{period_params, scale_params};

/// Moving average selectors accepted by TA-Lib 0.8.3 MA and BBANDS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum MovingAverage {
    #[default]
    Sma,
    Ema,
    Wma,
    Dema,
    Tema,
    Trima,
    Kama,
    Mama,
    T3,
    Hma,
    Disabled,
    Default,
    Zlema,
    Rma,
    Vidya,
    Alma,
}

impl TryFrom<i64> for MovingAverage {
    type Error = Error;

    fn try_from(value: i64) -> Result<Self> {
        const KINDS: [MovingAverage; 16] = [
            MovingAverage::Sma,
            MovingAverage::Ema,
            MovingAverage::Wma,
            MovingAverage::Dema,
            MovingAverage::Tema,
            MovingAverage::Trima,
            MovingAverage::Kama,
            MovingAverage::Mama,
            MovingAverage::T3,
            MovingAverage::Hma,
            MovingAverage::Disabled,
            MovingAverage::Default,
            MovingAverage::Zlema,
            MovingAverage::Rma,
            MovingAverage::Vidya,
            MovingAverage::Alma,
        ];
        usize::try_from(value)
            .ok()
            .and_then(|index| KINDS.get(index))
            .copied()
            .ok_or(Error::InvalidParameters)
    }
}

impl MovingAverage {
    pub(super) fn append(
        self,
        builder: &mut Builder,
        input: usize,
        period: NonZeroUsize,
    ) -> Result<(usize, usize)> {
        use MovingAverage::*;
        let n = period.get();
        let (node, lookback) = match self {
            Sma | Default => (
                window(builder, Operator::ExactRollingMean, input, period)?,
                n - 1,
            ),
            Ema => (super::ema::append_ema(builder, input, period, None)?, n - 1),
            Wma => (super::wma::append(builder, input, period)?, n - 1),
            Dema => (super::dema::append(builder, input, period)?, 2 * (n - 1)),
            Tema => (super::tema::append(builder, input, period)?, 3 * (n - 1)),
            Trima => (super::trima::append(builder, input, period)?, n - 1),
            Kama => (super::kama::append(builder, input, period)?, n),
            Mama => (super::mama::append(builder, input)?, 32),
            T3 => (super::t3::append(builder, input, period)?, 6 * (n - 1)),
            Hma => (
                super::hma::append(builder, input, period)?,
                n + n.isqrt() - 2,
            ),
            Disabled => (input, 0),
            Zlema => (
                super::zlema::append(builder, input, period)?,
                (n - 1) / 2 + n - 1,
            ),
            Rma => (super::rma::append(builder, input, period)?, n - 1),
            Vidya => (
                super::vidya::append(builder, input, period)?,
                super::vidya::change_period(period).get(),
            ),
            Alma => (super::alma::append(builder, input, period)?, n - 1),
        };
        Ok((node, lookback))
    }
}

pub(super) fn build(period: NonZeroUsize, average: MovingAverage) -> Result<ComposedIndicator> {
    if period.get() > MAX_WINDOW {
        return Err(Error::BudgetExceeded);
    }
    let mut builder = Builder::with_working_precision(1);
    let input = builder.input(0);
    let (output, lookback) = if period == NonZeroUsize::MIN {
        (input, 0)
    } else {
        average.append(&mut builder, input, period)?
    };
    Ok(builder.finish(vec![output], lookback + 1))
}

pub(super) fn window(
    builder: &mut Builder,
    operator: Operator,
    input: usize,
    period: NonZeroUsize,
) -> Result<usize> {
    builder.op(operator, period_params(period), &[input])
}

pub(super) fn apply(builder: &mut Builder, operator: Operator, nodes: &[usize]) -> Result<usize> {
    builder.op(operator, Default::default(), nodes)
}

pub(super) fn scale(builder: &mut Builder, input: usize, multiplier: i64) -> Result<usize> {
    builder.op(Operator::Scale, scale_params(multiplier.into()), &[input])
}
