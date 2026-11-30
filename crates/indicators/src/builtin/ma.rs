use std::num::NonZeroUsize;

use super::{MovingAverage, moving_average::build};
use crate::compose::{ComposedIndicator, Result};

/// Select a moving average for one price column, with the TA-Lib default bindings.
pub fn ma(period: NonZeroUsize, average: MovingAverage) -> Result<ComposedIndicator> {
    build(period, average)
}
