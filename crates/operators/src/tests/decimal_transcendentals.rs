use super::{angle_degrees, exp_negative};
use crate::algebra::{Decimal, Error, q};

fn decimal(value: &str) -> Decimal {
    value.parse().unwrap()
}

#[test]
fn arctangent_is_continuous_at_range_reduction_and_rejects_zero_denominator() {
    let one = Decimal::from(1);
    let reference = decimal("26.565051177078");
    for ratio in ["0.499999999999999", "0.5", "0.500000000000001"] {
        let angle = angle_degrees(&decimal(ratio), &one).unwrap();
        assert_eq!(q(angle).unwrap(), reference, "{ratio}");
    }
    assert_eq!(
        angle_degrees(&one, &Decimal::from(-1)),
        Ok(Decimal::from(-45))
    );
    assert_eq!(
        angle_degrees(&one, &Decimal::from(0)),
        Err(Error::NumericFailure)
    );
    let tiny = angle_degrees(&decimal("1e-80"), &one).unwrap();
    assert!(tiny > decimal("5.729e-79") && tiny < decimal("5.730e-79"));
}

#[test]
fn exponential_preserves_relative_precision_across_range_reduction() {
    for input in ["-0.124999999999999", "-0.125", "-0.125000000000001"] {
        assert_eq!(
            q(exp_negative(&decimal(input))).unwrap(),
            decimal("0.882496902585")
        );
    }
    let tiny = exp_negative(&Decimal::from(-5000));
    assert!(tiny > decimal("3e-2172") && tiny < decimal("4e-2172"));
}
