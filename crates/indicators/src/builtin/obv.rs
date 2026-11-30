use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::{Operator, Parameters};

/// Inputs: `[close, volume]`. Outputs: `[obv]`.
pub fn obv() -> Result<ComposedIndicator> {
    let mut b = Builder::with_working_precision(2);
    let close = b.input(0);
    let volume = b.input(1);
    let out = b.op(
        Operator::SignedAccumulation,
        Parameters::default(),
        &[close, volume, volume],
    )?;
    Ok(b.finish(vec![out], 1))
}
