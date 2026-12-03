use crate::factor_expr::FactorBindingRequest;
use crate::factor_expr::FactorParameter::Integer;
use bigdecimal::{BigDecimal as Decimal, RoundingMode, Zero};

use crate::factor_expr::FactorAsset;
use crate::talib_case_support::{Cell, Inputs, check_modes, inputs, official, rows};

const ASSET: &str = include_str!("../../../../examples/tb-lib/indicator/imi.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/imi/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/imi/outputs.tsv");

fn expected(input: &Inputs, period: usize) -> Vec<Cell> {
    let open = &input["open"];
    let close = &input["close"];
    (0..open.len())
        .map(|index| {
            let begin = (index + 1).checked_sub(period)?;
            let mut up = Decimal::zero();
            let mut total = Decimal::zero();
            for (open, close) in open[begin..=index].iter().zip(&close[begin..=index]) {
                let body = close.as_ref()? - open.as_ref()?;
                if body > 0 {
                    up += &body;
                }
                total += body.abs();
            }
            let answer: Decimal = if total.is_zero() {
                50.into()
            } else {
                up * 100 / total
            };
            Some(answer.with_scale_round(12, RoundingMode::HalfEven))
        })
        .collect()
}

fn check_cases(maximum: bool) {
    assert_eq!(rows(CASES).count(), 8);
    assert_eq!(rows(OUTPUTS).count(), 8);
    let fields = ["open".to_owned(), "close".to_owned()]
        .into_iter()
        .collect();
    let asset = FactorAsset::from_json("imi.json", ASSET).unwrap();
    for (case, result) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, period, start, open, close]: [&str; 5] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let output: Vec<_> = result.split('\t').collect();
        assert_eq!(output[0], id);
        if (id == "max") != maximum {
            continue;
        }
        let mut request = FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", "imi");
        let period = period.parse::<usize>().ok();
        if let Some(period) = period {
            request
                .parameters
                .insert("period".into(), Integer(period as u64));
        }
        let bound = asset.bind_with_allowed_fields(&request, &[], &fields);
        if output[1] == "BadParam" {
            assert!(bound.is_err(), "{id}");
            continue;
        }
        let bound = bound.unwrap();
        let expr = bound.expr();
        let period = period.unwrap_or(14);
        let lookback = period - 1;
        let start = start.parse::<usize>().unwrap();
        let count = output[3].parse::<usize>().unwrap();
        let input = inputs(
            &["open", "close"],
            &format!("{open};{close}"),
            start.saturating_sub(lookback),
        );
        assert_eq!(count, input["open"].len().saturating_sub(lookback));
        assert_eq!(
            output[2].parse::<usize>().unwrap(),
            if count == 0 { 0 } else { start.max(lookback) }
        );
        assert_eq!(output[1].parse::<usize>().unwrap(), lookback);
        assert_eq!(expr.minimum_observations(), lookback + 1);
        let expected = expected(&input, period);
        let tolerance: Decimal = "6e-13".parse().unwrap();
        for (i, (wire, value)) in official(output[4], count)
            .iter()
            .zip(expected.iter().skip(lookback))
            .enumerate()
        {
            match (wire, value) {
                (None, None) => assert_eq!(id, "gap"),
                (Some(wire), Some(value)) => {
                    assert!((wire - value).abs() <= tolerance, "{id} index {i}")
                }
                _ => panic!("unexpected null at {id} index {i}"),
            }
        }
        check_modes(expr, id, &input, &expected, lookback);
    }
}

#[test]
fn imi_matches_official_up_body_ratio_and_neutral_flat_window() {
    check_cases(false);
}

#[test]
fn imi_supports_a_nonzero_maximum_period_window() {
    check_cases(true);
}
