use crate::factor_expr::FactorBindingRequest;
use crate::factor_expr::FactorParameter::Integer;
use std::collections::BTreeSet;

use bigdecimal::{BigDecimal as Decimal, RoundingMode, Zero};

use crate::factor_expr::FactorAsset;
use crate::talib_case_support::{Cell, check_modes, inputs, official, rows};

const ASSET: &str = include_str!("../../../../examples/tb-lib/indicator/vhf.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/vhf/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/vhf/outputs.tsv");

fn expected(prices: &[Cell], period: usize) -> Vec<Cell> {
    let mut result = vec![None; period.min(prices.len())];
    result.extend(prices.windows(period + 1).map(|window| {
        let prices: Vec<&Decimal> = window.iter().map(Option::as_ref).collect::<Option<_>>()?;
        let movement: Decimal = prices
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .sum();
        if movement.is_zero() {
            return Some(Decimal::zero());
        }
        let closes = &prices[1..];
        let span = *closes.iter().max().unwrap() - *closes.iter().min().unwrap();
        Some((span / movement).with_scale_round(12, RoundingMode::HalfEven))
    }));
    result
}

fn check_cases(maximum: bool) {
    let asset = FactorAsset::from_json("vhf.json", ASSET).unwrap();
    let allowed: BTreeSet<_> = ["close".to_owned()].into_iter().collect();
    assert_eq!(rows(CASES).count(), 9);
    assert_eq!(rows(OUTPUTS).count(), 9);
    for (case, output) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, period, start, prices]: [&str; 4] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(fields[0], id);
        if (id == "max") != maximum {
            continue;
        }
        let mut request = FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", "vhf");
        let period = if period == "-" {
            28
        } else {
            let period = period.parse::<usize>().unwrap();
            request
                .parameters
                .insert("period".into(), Integer(period as u64));
            period
        };
        let bound = asset.bind_with_allowed_fields(&request, &[], &allowed);
        if fields[1] == "BadParam" {
            assert_eq!(fields.len(), 2, "{id}");
            assert!(bound.is_err(), "{id}");
            continue;
        }
        let [_, lookback, begin, count, data]: [&str; 5] = fields.try_into().unwrap();
        let bound = bound.unwrap();
        let expr = bound.expr();
        let start = start.parse::<usize>().unwrap();
        let input = inputs(&["close"], prices, start.saturating_sub(period));
        let count = count.parse::<usize>().unwrap();
        assert_eq!(lookback.parse::<usize>().unwrap(), period, "{id}");
        assert_eq!(expr.minimum_observations(), period + 1, "{id}");
        assert_eq!(count, input["close"].len().saturating_sub(period), "{id}");
        assert_eq!(
            begin.parse::<usize>().unwrap(),
            if count == 0 { 0 } else { start.max(period) },
            "{id}"
        );
        let values = expected(&input["close"], period);
        let reference = official(data, count);
        let tolerance: Decimal = "6e-13".parse().unwrap();
        for (i, (reference, value)) in reference
            .iter()
            .zip(&values[period.min(values.len())..])
            .enumerate()
        {
            if id == "gap" && (1..=3).contains(&i) {
                assert_eq!(reference.as_ref().unwrap(), &Decimal::zero(), "{id} {i}");
                assert!(value.is_none(), "{id} {i}");
            } else {
                assert!(
                    (reference.as_ref().unwrap() - value.as_ref().unwrap()).abs() <= tolerance,
                    "{id} {i}"
                );
            }
        }
        check_modes(expr, id, &input, &values, period);
    }
}

#[test]
fn vhf_uses_one_more_price_for_movement_than_for_extrema() {
    check_cases(false);
}

#[test]
fn vhf_accepts_the_maximum_period() {
    check_cases(true);
}
