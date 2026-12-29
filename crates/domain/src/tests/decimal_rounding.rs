use super::{
    OnlyDecimal, OnlyDomainError, only_add, only_divide, only_divide_rounded, only_multiply,
    only_sqrt, only_subtract,
};

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

#[test]
fn borrowed_number_preserves_the_scale_of_the_factor_input() {
    for raw in [
        "-0.000", "0E-8", "45100.00", "6.0E-7", "1.02E+5", "-3.12500",
    ] {
        let value = decimal(raw);
        let parsed: bigdecimal::BigDecimal = value.to_string().parse().unwrap();
        assert_eq!(
            value.as_big_decimal().as_bigint_and_exponent(),
            parsed.as_bigint_and_exponent()
        );
        assert_eq!(value.to_string(), raw);
    }
}

#[test]
fn sqrt_distinguishes_values_on_both_sides_of_the_even_midpoint() {
    let midpoint = decimal("1.0000000000000000000000000005");
    let squared = only_multiply(&midpoint, &midpoint).unwrap();
    let offset = decimal("1e-70");
    let below = only_subtract(&squared, &offset).unwrap();
    let above = only_add(&squared, &offset).unwrap();

    assert_eq!(only_sqrt(&below).unwrap(), decimal("1"));
    assert_eq!(only_sqrt(&squared).unwrap(), decimal("1"));
    assert_eq!(
        only_sqrt(&above).unwrap(),
        decimal("1.000000000000000000000000001")
    );
}

#[test]
fn sqrt_rounds_an_odd_midpoint_up_including_carry() {
    for (midpoint, expected) in [
        (
            "1.0000000000000000000000000015",
            "1.000000000000000000000000002",
        ),
        ("9.9999999999999999999999999995", "10"),
    ] {
        let midpoint = decimal(midpoint);
        let squared = only_multiply(&midpoint, &midpoint).unwrap();
        assert_eq!(only_sqrt(&squared).unwrap(), decimal(expected));
    }
}

#[test]
fn sqrt_handles_canonical_zero_negative_inputs_and_decimal_exponents() {
    for zero in ["0.000", "-0.000"] {
        assert_eq!(only_sqrt(&decimal(zero)).unwrap().to_string(), "0");
    }
    assert!(matches!(
        only_sqrt(&decimal("-1")),
        Err(OnlyDomainError::Validation(_))
    ));
    for (value, expected) in [
        ("0.000400", "0.02"),
        ("4e-999999999999999998", "2e-499999999999999999"),
        ("9e999999999999999998", "3e499999999999999999"),
        ("2", "1.414213562373095048801688724"),
    ] {
        assert_eq!(only_sqrt(&decimal(value)).unwrap(), decimal(expected));
    }
}

#[test]
fn rounded_division_applies_half_even_to_terminating_quotients() {
    let two = decimal("2");
    let numerator = decimal("2.000000000000000000000000001");
    assert_eq!(
        only_divide(&numerator, &two).unwrap(),
        decimal("1.0000000000000000000000000005")
    );
    assert_eq!(only_divide_rounded(&numerator, &two).unwrap(), decimal("1"));
    assert_eq!(
        only_divide_rounded(&two, &decimal("3")).unwrap(),
        decimal("0.6666666666666666666666666667")
    );
}

#[test]
fn rounded_division_validates_the_final_scale_after_rounding() {
    let two = decimal("2");
    let numerator = decimal("10000000000000000000000000001e-1999999999999999997");
    let scale_error =
        OnlyDomainError::Validation("decimal result outside the canonical range".into());
    assert_eq!(only_divide(&numerator, &two), Err(scale_error.clone()));
    assert_eq!(
        only_divide_rounded(&numerator, &two).unwrap(),
        decimal("5e-1999999999999999970")
    );
    assert_eq!(
        only_divide_rounded(&decimal("2e-1999999999999999997"), &two).unwrap(),
        decimal("1e-1999999999999999997")
    );
    assert_eq!(
        only_divide_rounded(&decimal("1e-1999999999999999997"), &two),
        Err(scale_error)
    );
    assert_eq!(
        only_divide_rounded(&decimal("-0.00"), &two)
            .unwrap()
            .to_string(),
        "0"
    );
}
