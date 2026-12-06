use super::*;
use crate::numeric::output_ratio;

#[test]
fn position_amount_limits_magnitude_and_fractional_precision_independently() {
    let at_both_limits = format!("{}.{}", "9".repeat(28), "9".repeat(64));
    for value in [at_both_limits.as_str(), "1e-64", "-1e-64"] {
        assert_eq!(
            bounded_position_amount(&value.parse().unwrap()).unwrap(),
            value.parse::<BigDecimal>().unwrap()
        );
    }
    for value in ["1e28", "-1e28", "1e-65", "1e1000000000"] {
        assert!(matches!(
            bounded_position_amount(&value.parse().unwrap()),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
}

#[test]
fn ratio_of_supported_trade_totals_can_round_to_zero() {
    let profit = "1e-64".parse().unwrap();
    let aggregate_loss = "1e33".parse().unwrap();
    assert_eq!(
        output_ratio(&profit, &aggregate_loss).unwrap(),
        "0".parse::<OnlyDecimal>().unwrap()
    );
}
