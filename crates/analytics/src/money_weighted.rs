use std::cmp::Ordering;

use bigdecimal::BigDecimal;
use num_bigint::{BigInt, Sign};
use onlyalpha_domain::numeric::OnlyDecimal;

use crate::{Metric, UnavailableReason, numeric::output};

const MAX_BISECTIONS: usize = 128;
const SIGN_SCALES: [u32; 3] = [48, 96, 192];
const DAYS_PER_YEAR: u32 = 365;
const CASH_SCALE: u32 = 18;

/// The input is the merged, nonzero investor cash flows in increasing UTC day order.
pub(crate) fn money_weighted(polynomial: &[(u32, BigDecimal)]) -> Metric<OnlyDecimal> {
    let Some((_, first)) = polynomial.first() else {
        return Metric::Unavailable(UnavailableReason::Indeterminate);
    };
    let mut last_sign = first.sign();
    let mut changes = 0;
    for (_, amount) in &polynomial[1..] {
        let sign = amount.sign();
        if sign != last_sign {
            changes += 1;
            last_sign = sign;
        }
    }
    match changes {
        0 => return Metric::Unavailable(UnavailableReason::NoRoot),
        1 => {}
        _ => return Metric::Unavailable(UnavailableReason::UniquenessUnproven),
    }

    // A common positive scale preserves the polynomial's roots. The cash
    // flow caller bounds original amounts to 18 decimal places before merging.
    let Some(terms) = polynomial
        .iter()
        .map(|(day, amount)| {
            let (coefficient, scale) = amount.as_bigint_and_exponent();
            let shift = i64::from(CASH_SCALE).checked_sub(scale)?;
            let shift = u32::try_from(shift).ok().filter(|shift| *shift <= 50)?;
            Some((*day, coefficient * decimal_scale(shift)))
        })
        .collect::<Option<Vec<_>>>()
    else {
        return Metric::Unavailable(UnavailableReason::NumericUncertain);
    };

    // Fix the search grid at a dyadic scale so bisection points and their
    // annualized values are exact rationals, independent of the sign budget.
    let grid = BigInt::from(1u8) << (MAX_BISECTIONS + 2);
    let mut lower = &grid >> 1_u8;
    let mut upper = &grid << 1_u8;
    let grid_power = grid.pow(DAYS_PER_YEAR);

    let at_one: BigInt = terms.iter().map(|(_, coefficient)| coefficient).sum();
    if at_one.sign() == Sign::NoSign {
        return output(BigDecimal::from(0)).map_or(
            Metric::Unavailable(UnavailableReason::NumericUncertain),
            Metric::Value,
        );
    }
    // At x=1/2, multiply through by 2^max_day. At x=2, the
    // polynomial is already integral. These endpoint signs are exact.
    let last_day = terms.last().expect("one sign change requires terms").0;
    let at_lower: BigInt = terms
        .iter()
        .map(|(day, coefficient)| coefficient << (last_day - *day))
        .sum();
    let at_upper: BigInt = terms
        .iter()
        .map(|(day, coefficient)| coefficient << *day)
        .sum();

    let lower_sign = at_lower.sign();
    let upper_sign = at_upper.sign();
    if lower_sign == Sign::NoSign {
        return publish_bracket(&lower, &lower, &grid_power)
            .unwrap_or(Metric::Unavailable(UnavailableReason::NumericUncertain));
    }
    if upper_sign == Sign::NoSign {
        return publish_bracket(&upper, &upper, &grid_power)
            .unwrap_or(Metric::Unavailable(UnavailableReason::NumericUncertain));
    }
    // One sign change proves there is precisely one positive root. Equal
    // endpoint signs therefore place that root outside this search interval.
    if lower_sign == upper_sign {
        return Metric::Unavailable(UnavailableReason::RootOutsideRange);
    }

    for iteration in 0..MAX_BISECTIONS {
        if iteration % 8 == 0
            && let Some(metric) = publish_bracket(&lower, &upper, &grid_power)
        {
            return metric;
        }
        let middle = (&lower + &upper) >> 1_u8;
        if let Some(sign) = polynomial_sign(&terms, &grid, &middle) {
            if sign == Sign::NoSign {
                return publish_bracket(&middle, &middle, &grid_power)
                    .unwrap_or(Metric::Unavailable(UnavailableReason::NumericUncertain));
            }
            if sign == lower_sign {
                lower = middle;
            } else {
                upper = middle;
            }
        } else {
            // An enclosure containing zero proves neither a sign nor a root.
            // Check interior points on both sides and keep the proven bracket.
            let left = (&lower + &middle) >> 1_u8;
            let right = (&middle + &upper) >> 1_u8;
            let mut contracted = false;
            for point in [left, right] {
                if point <= lower || point >= upper {
                    continue;
                }
                if let Some(sign) = polynomial_sign(&terms, &grid, &point) {
                    if sign == Sign::NoSign {
                        return publish_bracket(&point, &point, &grid_power)
                            .unwrap_or(Metric::Unavailable(UnavailableReason::NumericUncertain));
                    }
                    contracted = true;
                    if sign == lower_sign {
                        lower = point;
                    } else {
                        upper = point;
                    }
                }
            }
            if !contracted {
                break;
            }
        }
    }
    publish_bracket(&lower, &upper, &grid_power)
        .unwrap_or(Metric::Unavailable(UnavailableReason::NumericUncertain))
}

fn decimal_scale(decimal_places: u32) -> BigInt {
    BigInt::from(10u8).pow(decimal_places)
}

fn published_units(point: &BigInt, grid_power: &BigInt) -> BigInt {
    let point_power = point.pow(DAYS_PER_YEAR);
    let numerator = (grid_power - &point_power) * decimal_scale(CASH_SCALE);
    let units = &numerator / &point_power;
    let remainder = &numerator - &units * &point_power;
    let twice = remainder.magnitude() << 1_u8;
    let odd = units.magnitude().bit(0);
    match twice.cmp(point_power.magnitude()) {
        Ordering::Greater => {}
        Ordering::Equal if odd => {}
        _ => return units,
    }
    match numerator.sign() {
        Sign::Minus => units - 1u8,
        _ => units + 1u8,
    }
}

fn publish_bracket(
    lower: &BigInt,
    upper: &BigInt,
    grid_power: &BigInt,
) -> Option<Metric<OnlyDecimal>> {
    // x^(-365)-1 decreases on the positive axis. Round the two endpoint
    // annual returns directly from their exact quotients to the output scale.
    let low_rate = published_units(upper, grid_power);
    let high_rate = published_units(lower, grid_power);
    if high_rate <= -decimal_scale(CASH_SCALE) || low_rate >= decimal_scale(CASH_SCALE + 16) {
        return Some(Metric::Unavailable(UnavailableReason::RootOutsideRange));
    }
    if low_rate != high_rate {
        return None;
    }
    output(BigDecimal::new(low_rate, i64::from(CASH_SCALE)))
        .ok()
        .map(Metric::Value)
}

fn polynomial_sign(terms: &[(u32, BigInt)], grid: &BigInt, point: &BigInt) -> Option<Sign> {
    for scale in SIGN_SCALES {
        let unit = decimal_scale(scale);
        let sign = if point > grid {
            // Dividing the polynomial by x^last_day changes no signs and
            // gives reversed exponents with 1/x <= 1.
            horner(terms.iter(), &unit, grid, point)
        } else {
            horner(terms.iter().rev(), &unit, point, grid)
        };
        if sign.is_some() {
            return sign;
        }
    }
    None
}

fn horner<'a>(
    mut terms: impl Iterator<Item = &'a (u32, BigInt)>,
    unit: &BigInt,
    numerator: &BigInt,
    denominator: &BigInt,
) -> Option<Sign> {
    let (first_day, coefficient) = terms.next()?;
    let mut previous_day = *first_day;
    let mut total = Interval::exact(coefficient * unit);
    let mut powers = vec![Interval {
        lower: (numerator * unit) / denominator,
        upper: divide_up(numerator * unit, denominator),
    }];
    for (day, coefficient) in terms {
        let gap = day.abs_diff(previous_day);
        let factor = bounded_power(gap, &mut powers, unit);
        total = total.times_nonnegative(&factor, unit);
        let scaled = coefficient * unit;
        total.lower += &scaled;
        total.upper += scaled;
        previous_day = *day;
    }
    // The last day encountered may exceed zero. Its remaining positive
    // common factor affects magnitude only, so the sign is already known.
    match (total.lower.sign(), total.upper.sign()) {
        (Sign::Plus, _) => Some(Sign::Plus),
        (_, Sign::Minus) => Some(Sign::Minus),
        (Sign::NoSign, Sign::NoSign) => Some(Sign::NoSign),
        _ => None,
    }
}

fn bounded_power(mut exponent: u32, powers: &mut Vec<Interval>, unit: &BigInt) -> Interval {
    let mut result = Interval::exact(unit.clone());
    let mut bit = 0;
    while exponent != 0 {
        if bit == powers.len() {
            let last = &powers[bit - 1];
            powers.push(last.times_nonnegative(last, unit));
        }
        if exponent & 1 == 1 {
            result = result.times_nonnegative(&powers[bit], unit);
        }
        exponent >>= 1;
        bit += 1;
    }
    result
}

/// Directed bounds represented as integer multiples of a shared decimal unit.
struct Interval {
    lower: BigInt,
    upper: BigInt,
}

impl Interval {
    fn exact(value: BigInt) -> Self {
        Self {
            lower: value.clone(),
            upper: value,
        }
    }

    fn times_nonnegative(&self, other: &Self, unit: &BigInt) -> Self {
        let lower_factor = if self.lower.sign() == Sign::Minus {
            &other.upper
        } else {
            &other.lower
        };
        let upper_factor = if self.upper.sign() == Sign::Minus {
            &other.lower
        } else {
            &other.upper
        };
        Self {
            lower: -divide_up(-&self.lower * lower_factor, unit),
            upper: divide_up(&self.upper * upper_factor, unit),
        }
    }
}

fn divide_up(numerator: BigInt, positive_denominator: &BigInt) -> BigInt {
    let quotient = &numerator / positive_denominator;
    if numerator.sign() == Sign::Plus && &quotient * positive_denominator != numerator {
        quotient + 1u8
    } else {
        quotient
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solve(flows: &[(u32, &str)]) -> Metric<OnlyDecimal> {
        let terms: Vec<_> = flows
            .iter()
            .map(|&(day, amount)| (day, amount.parse().expect("test decimal")))
            .collect();
        money_weighted(&terms)
    }

    #[test]
    fn publishes_certified_positive_zero_and_negative_rates() {
        for (day, amount, expected) in [
            (365, "110", "0.1"),
            (365, "100", "0"),
            (365, "80", "-0.2"),
            (73, "110", "0.61051"),
        ] {
            assert_eq!(
                solve(&[(0, "-100"), (day, amount)]),
                Metric::Value(expected.parse().expect("expected rate")),
            );
        }
    }

    #[test]
    fn distinguishes_no_root_ambiguity_and_range() {
        assert_eq!(
            solve(&[]),
            Metric::Unavailable(UnavailableReason::Indeterminate)
        );
        assert_eq!(
            solve(&[(0, "-100")]),
            Metric::Unavailable(UnavailableReason::NoRoot)
        );
        assert_eq!(
            solve(&[(0, "-100"), (365, "230"), (730, "-132")]),
            Metric::Unavailable(UnavailableReason::UniquenessUnproven),
        );
        for (invested, returned) in [
            ("-100", "200"),
            ("-200", "100"),
            ("-100", "300"),
            ("-300", "100"),
        ] {
            assert_eq!(
                solve(&[(0, invested), (1, returned)]),
                Metric::Unavailable(UnavailableReason::RootOutsideRange),
            );
        }
    }

    #[test]
    fn proves_the_final_rounded_unit_on_either_side_of_a_midpoint() {
        for (end, expected) in [
            ("3.000000000000000004", "0.000000000000000001"),
            ("3.000000000000000005", "0.000000000000000002"),
            ("2.999999999999999996", "-0.000000000000000001"),
            ("2.999999999999999995", "-0.000000000000000002"),
        ] {
            assert_eq!(
                solve(&[(0, "-3"), (365, end)]),
                Metric::Value(expected.parse().expect("expected rate")),
            );
        }
    }
}
