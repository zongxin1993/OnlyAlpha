use super::{Cell, Decimal, Error, PRECISION, Result, Sign, pow10, q, round, validate_input};
use bigdecimal::{ToPrimitive, Zero};
use num_bigint::BigInt;
use num_integer::Integer;

fn fraction(value: &Decimal) -> (BigInt, BigInt) {
    let (n, scale) = value.normalized().as_bigint_and_exponent();
    if scale <= 0 {
        (n * pow10((-scale) as usize), BigInt::from(1))
    } else {
        let d = pow10(scale as usize);
        let gcd = n.gcd(&d);
        (n / &gcd, d / gcd)
    }
}

fn exact_root(mut n: BigInt, mut d: BigInt, degree: u32) -> Decimal {
    let estimate = n.to_str_radix(10).len() as i64 - d.to_str_radix(10).len() as i64;
    let below = if estimate >= 0 {
        n < &d * pow10(estimate as usize)
    } else {
        &n * pow10((-estimate) as usize) < d
    };
    let magnitude = (estimate - i64::from(below)).div_euclid(i64::from(degree));
    let scale = 27 - magnitude;
    let shift = scale * i64::from(degree);
    if shift >= 0 {
        n *= pow10(shift as usize);
    } else {
        d *= pow10((-shift) as usize);
    }
    let mut floor = (&n / &d).nth_root(degree);
    let midpoint = ((&floor << 1usize) + BigInt::from(1)).pow(degree) * d;
    let scaled = n << degree;
    if scaled > midpoint || (scaled == midpoint && floor.is_odd()) {
        floor += 1;
    }
    Decimal::new(floor, scale)
}

struct Bounds {
    low: BigInt,
    high: BigInt,
}

impl Bounds {
    fn ratio(n: &BigInt, d: &BigInt, unit: &BigInt) -> Self {
        let scaled = n * unit;
        Self {
            low: &scaled / d,
            high: scaled.div_ceil(d),
        }
    }

    fn sqrt(&self, unit: &BigInt) -> Self {
        let upper = &self.high * unit;
        let root = upper.sqrt();
        Self {
            low: (&self.low * unit).sqrt(),
            high: if &root * &root == upper {
                root
            } else {
                root + 1
            },
        }
    }

    fn multiply(&self, other: &Self, unit: &BigInt, cap: &BigInt) -> Self {
        Self {
            low: ((&self.low * &other.low) / unit).min(cap.clone()),
            high: (&self.high * &other.high).div_ceil(unit).min(cap.clone()),
        }
    }

    fn rounded(&self, inverse: bool, precision: usize, unit: &BigInt) -> Option<Result<Decimal>> {
        let (low, high) = if inverse {
            let square = unit * unit;
            (&square / &self.high, square.div_ceil(&self.low))
        } else {
            (self.low.clone(), self.high.clone())
        };
        let finish = |bound| q(round(Decimal::new(bound, precision as i64)));
        let low = finish(low);
        (low == finish(high)).then_some(low)
    }
}

fn power_bounds<T>(
    base: (&BigInt, &BigInt),
    exponent: (&BigInt, &BigInt),
    precision: usize,
    cap_exponent: usize,
    mut finish: impl FnMut(&Bounds, &BigInt, &BigInt) -> Option<T>,
) -> Option<T> {
    let unit = pow10(precision);
    let cap = &unit * pow10(cap_exponent);
    let original = Bounds::ratio(base.0, base.1, &unit);
    let mut factor = Bounds {
        low: original.low.clone(),
        high: original.high.clone(),
    };
    let mut result = Bounds {
        low: unit.clone(),
        high: unit.clone(),
    };
    let (mut integer, mut remainder) = exponent.0.div_rem(exponent.1);
    while !integer.is_zero() {
        if integer.is_odd() {
            result = result.multiply(&factor, &unit, &cap);
        }
        integer >>= 1;
        factor = factor.multiply(&factor, &unit, &cap);
        if result.low == cap {
            return finish(&result, &unit, &cap);
        }
    }
    if remainder.is_zero() {
        return finish(&result, &unit, &cap);
    }
    // After k binary digits the omitted fractional power lies in [1, base^(1/2^k)].
    let mut root = original;
    for bit in 1..=4 * precision + 16 {
        root = root.sqrt(&unit);
        remainder <<= 1;
        if &remainder >= exponent.1 {
            remainder -= exponent.1;
            result = result.multiply(&root, &unit, &cap);
        }
        if remainder.is_zero() {
            return finish(&result, &unit, &cap);
        }
        if bit % 16 == 0 {
            let envelope = Bounds {
                low: result.low.clone(),
                high: (&result.high * &root.high).div_ceil(&unit).min(cap.clone()),
            };
            if let Some(value) = finish(&envelope, &unit, &cap) {
                return Some(value);
            }
        }
    }
    None
}

const MIN_POWER_EXPONENT: i64 = -96;
const MAX_POWER_EXPONENT: i64 = 96;
const POWER_PRECISIONS: [usize; 4] = [48, 96, 192, 384];

fn in_power_range(value: &Decimal) -> bool {
    let (_, scale) = value.as_bigint_and_exponent();
    let adjusted = i128::from(value.digits()) - 1 - i128::from(scale);
    (i128::from(MIN_POWER_EXPONENT)..=i128::from(MAX_POWER_EXPONENT)).contains(&adjusted)
}

fn exact_decimal_power(base: &Decimal, numerator: u128, denominator: u128) -> Option<Decimal> {
    if numerator > 16 || denominator > 16 {
        return None;
    }
    let degree = denominator as u32;
    let (coefficient, scale) = base.as_bigint_and_exponent();
    let padding = (-scale).rem_euclid(i64::from(degree));
    let radicand = coefficient * pow10(padding as usize);
    let root = radicand.nth_root(degree);
    (root.pow(degree) == radicand).then(|| {
        let root_scale = (scale + padding) / i64::from(degree);
        Decimal::new(root.pow(numerator as u32), root_scale * numerator as i64)
    })
}

/// Certifies a result using inclusive bounds on a positive decimal raised to a
/// positive rational exponent. The caller returns a value only when the bounds
/// prove its calculation, or `None` to request tighter bounds.
///
/// The normalized base admits at most 28 significant digits. The base and its
/// power must have adjusted decimal exponent in `-96..=96`. Resolving the
/// result within the bounded precision budget is required for success.
pub fn certify_positive_rational_power<T>(
    base: &Decimal,
    exponent_numerator: u128,
    exponent_denominator: u128,
    mut certify: impl FnMut(&Decimal, &Decimal) -> Option<T>,
) -> Result<T> {
    validate_input(base)?;
    if base.sign() != Sign::Plus || exponent_numerator == 0 || exponent_denominator == 0 {
        return Err(Error::InvalidInputs);
    }
    let base = base.normalized();
    if base.digits() > PRECISION || !in_power_range(&base) {
        return Err(Error::BudgetExceeded);
    }
    let common = exponent_numerator.gcd(&exponent_denominator);
    let numerator = exponent_numerator / common;
    let denominator = exponent_denominator / common;
    if base == Decimal::from(1) {
        return certify(&base, &base).ok_or(Error::NumericFailure);
    }
    if let Some(exact) = exact_decimal_power(&base, numerator, denominator) {
        if !in_power_range(&exact) {
            return Err(Error::NumericFailure);
        }
        return certify(&exact, &exact).ok_or(Error::NumericFailure);
    }
    let (mut base_numerator, mut base_denominator) = fraction(&base);
    let inverse = base_numerator < base_denominator;
    if inverse {
        std::mem::swap(&mut base_numerator, &mut base_denominator);
    }
    let exponent = (BigInt::from(numerator), BigInt::from(denominator));
    let inverse_limit = pow10((-MIN_POWER_EXPONENT) as usize);
    POWER_PRECISIONS
        .into_iter()
        .find_map(|precision| {
            power_bounds(
                (&base_numerator, &base_denominator),
                (&exponent.0, &exponent.1),
                precision,
                MAX_POWER_EXPONENT as usize + 1,
                |bounds, unit, cap| {
                    let (low, high) = if inverse {
                        let limit = unit * &inverse_limit;
                        if bounds.low > limit {
                            return Some(Err(Error::NumericFailure));
                        }
                        if bounds.high > limit {
                            return None;
                        }
                        let square = unit * unit;
                        (&square / &bounds.high, square.div_ceil(&bounds.low))
                    } else {
                        if bounds.low == *cap {
                            return Some(Err(Error::NumericFailure));
                        }
                        if bounds.high == *cap {
                            return None;
                        }
                        (bounds.low.clone(), bounds.high.clone())
                    };
                    let low = Decimal::new(low, precision as i64);
                    let high = Decimal::new(high, precision as i64);
                    certify(&low, &high).map(Ok)
                },
            )
        })
        .ok_or(Error::NumericFailure)?
}

pub(super) fn power(base: &Decimal, exponent: &Decimal) -> Result<Cell> {
    if base.is_zero() {
        return if exponent.sign() == Sign::Plus {
            q(Decimal::from(0)).map(Some)
        } else {
            Ok(None)
        };
    }
    if exponent.is_zero() {
        return q(Decimal::from(1)).map(Some);
    }
    let (p, degree) = fraction(&exponent.abs());
    if base.sign() == Sign::Minus && degree != BigInt::from(1) {
        return Ok(None);
    }
    let negative = base.sign() == Sign::Minus && p.is_odd();
    let (mut n, mut d) = fraction(&base.abs());
    if exponent.sign() == Sign::Minus {
        std::mem::swap(&mut n, &mut d);
    }
    let out = if n == d {
        q(Decimal::from(1))?
    } else if let (Some(p @ 1..=16), Some(degree @ 1..=16)) = (p.to_u32(), degree.to_u32()) {
        q(exact_root(n.pow(p), d.pow(p), degree))?
    } else {
        let inverse = n < d;
        if inverse {
            std::mem::swap(&mut n, &mut d);
        }
        POWER_PRECISIONS
            .into_iter()
            .find_map(|precision| {
                // Above 10^17 all direct results overflow q12 and all reciprocals round to zero.
                power_bounds((&n, &d), (&p, &degree), precision, 17, |bounds, unit, _| {
                    bounds.rounded(inverse, precision, unit)
                })
            })
            .ok_or(Error::NumericFailure)??
    };
    Ok(Some(if negative && !out.is_zero() {
        -out
    } else {
        out
    }))
}

#[cfg(test)]
#[path = "tests/power_tests.rs"]
mod tests;
