use super::super::{BigInt, Decimal, Error, Result, pow10, round};

/// Correctly rounded natural logarithm. Positive rational atanh series give
/// rigorous lower/upper bounds, including truncation and fixed-scale rounding.
/// No binary float, inverse approximation or unproved convergence threshold.
pub(in crate::algebra) fn ln(v: &Decimal) -> Result<Decimal> {
    if v == &Decimal::from(1) {
        return Ok(Decimal::from(0));
    }
    let (mut n, scale) = v.as_bigint_and_exponent();
    let mut d = BigInt::from(1);
    if scale >= 0 {
        d = pow10(scale as usize)
    } else {
        n *= pow10((-scale) as usize)
    }
    let negative = n < d;
    if negative {
        std::mem::swap(&mut n, &mut d);
    }
    let mut k = 0u32;
    while n >= (&d << 1) {
        d <<= 1;
        k += 1;
    }
    let zn = &n - &d;
    let zd = &n + &d;
    // Relative precision must include leading zeros of ln(x) when x is close
    // to one. Input admission bounds this offset; absolute precision alone
    // would fail for valid 256-digit values such as 1 + 10^-255.
    let offset = if k == 0 {
        zd.to_str_radix(10)
            .len()
            .saturating_sub(zn.to_str_radix(10).len())
    } else {
        0
    };
    for extra in [64usize, 96, 144, 216] {
        let precision = offset + extra;
        let unit = pow10(precision);
        let (mut low, mut high) = log_bounds(&zn, &zd, &unit, precision)?;
        if k != 0 {
            let (lo, hi) = log_bounds(&BigInt::from(1), &BigInt::from(3), &unit, precision)?;
            low += lo * k;
            high += hi * k;
        }
        if negative {
            let old_low = low;
            low = -high;
            high = -old_low;
        }
        let lo = round(Decimal::new(low, precision as i64));
        let hi = round(Decimal::new(high, precision as i64));
        if lo == hi {
            return Ok(lo);
        }
    }
    Err(Error::NumericFailure)
}
fn ceil_ratio(n: &BigInt, d: &BigInt) -> BigInt {
    (n + d - 1) / d
}
fn log_bounds(n: &BigInt, d: &BigInt, unit: &BigInt, precision: usize) -> Result<(BigInt, BigInt)> {
    if n == &BigInt::ZERO {
        return Ok((BigInt::ZERO, BigInt::ZERO));
    }
    if n * 3 > d.clone() {
        return Err(Error::NumericFailure);
    }
    // All interval endpoints are directed fixed-scale integer bounds. Keeping
    // powers at fixed scale bounds resource use even for very long inputs.
    let zl = n * unit / d;
    let zu = ceil_ratio(&(n * unit), d);
    let z2l = &zl * &zl / unit;
    let z2u = ceil_ratio(&(&zu * &zu), unit);
    let (mut pl, mut pu) = (zl, zu);
    let (mut low, mut high) = (BigInt::ZERO, BigInt::ZERO);
    let terms = precision * 2;
    for i in 0..terms {
        let odd = BigInt::from(2 * i + 1);
        low += &pl / &odd;
        high += ceil_ratio(&pu, &odd);
        pl = &pl * &z2l / unit;
        pu = ceil_ratio(&(&pu * &z2u), unit);
    }
    // For 0 <= z <= 1/3, remainder <= 3*z^(2M+1)/(2M+1).
    // M=2*precision makes this < 10^-precision, i.e. one unit.
    Ok((low * 2, high * 2 + 1))
}

pub(in crate::algebra) fn evaluate(value: &Decimal) -> Result<super::super::Cell> {
    if value <= &Decimal::from(0) {
        return Ok(None);
    }
    super::super::q(ln(value)?).map(Some)
}
