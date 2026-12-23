use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::BTreeSet;

use bigdecimal::{BigDecimal as Decimal, RoundingMode};

use crate::factor_expr::{BoundFactorAsset, FactorAsset};
use crate::talib_case_support::{
    Cell, FIELDS, Inputs, check_description, check_modes, inputs, official, row, rows,
};

const ASSET: &str = include_str!("../../../../examples/tb-lib/indicator/adosc.json");
const AD: &str = include_str!("../../../../examples/tb-lib/indicator/ad.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/adosc/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/adosc/outputs.tsv");

fn bind(
    fast: Option<FactorParameter>,
    slow: Option<FactorParameter>,
) -> crate::Result<BoundFactorAsset> {
    let asset = FactorAsset::from_json("adosc.json", ASSET)?;
    check_description(ASSET, asset.description().unwrap());
    let request = FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", "adosc")
        .with_parameters(
            [("fast_period", fast), ("slow_period", slow)]
                .into_iter()
                .filter_map(|(name, value)| Some((name.to_owned(), value?)))
                .collect(),
        );
    asset.bind_with_allowed_fields(
        &request,
        &[("ad.json", AD)],
        &BTreeSet::from(FIELDS.map(str::to_owned)),
    )
}

fn decimal_expected(inputs: &Inputs, fast: usize, slow: usize) -> Vec<Cell> {
    let mut sum = Decimal::from(0);
    let mut filters: Option<(Decimal, Decimal)> = None;
    let mut ready = 0;
    let warmup = fast.max(slow);
    let fast = Decimal::from(fast as u64 + 1);
    let slow = Decimal::from(slow as u64 + 1);
    (0..inputs["high"].len())
        .map(|i| {
            let increment = (|| {
                let high = inputs["high"][i].as_ref()?;
                let low = inputs["low"][i].as_ref()?;
                if high <= low {
                    return Some(Decimal::from(0));
                }
                let close = inputs["close"][i].as_ref()?;
                let volume = inputs["volume"][i].as_ref()?;
                Some(((2 * close - high - low) * volume) / (high - low))
            })();
            let Some(increment) = increment else {
                filters = None;
                ready = 0;
                return None;
            };
            sum += increment;
            ready += 1;
            let (f, s) = if let Some((f, s)) = &filters {
                if *f == sum && *s == sum {
                    (sum.clone(), sum.clone())
                } else {
                    (
                        ((&fast - 2) * f + 2 * &sum) / &fast,
                        ((&slow - 2) * s + 2 * &sum) / &slow,
                    )
                }
            } else {
                (sum.clone(), sum.clone())
            };
            let output =
                (ready >= warmup).then(|| (&f - &s).with_scale_round(12, RoundingMode::HalfEven));
            filters = Some((f, s));
            output
        })
        .collect()
}

#[test]
fn adosc_matches_official_and_decimal_across_modes() {
    let cases: Vec<_> = rows(CASES).collect();
    let outputs: Vec<_> = rows(OUTPUTS).collect();
    assert_eq!(cases.len(), 15);
    assert_eq!(outputs.len(), cases.len());
    for (case, output) in cases.into_iter().zip(outputs) {
        let [id, fast, slow, start, input_data]: [&str; 5] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(fields[0], id);
        let fast = fast.parse::<usize>().ok();
        let slow = slow.parse::<usize>().ok();
        let bound = bind(
            fast.map(|period| Integer(period as u64)),
            slow.map(|period| Integer(period as u64)),
        );
        if fields[1] == "BadParam" {
            assert!(bound.is_err(), "{id}");
            continue;
        }
        let bound = bound.unwrap();
        let expr = bound.expr();
        let (fast, slow) = (fast.unwrap_or(3), slow.unwrap_or(10));
        let lookback = fast.max(slow) - 1;
        let start: usize = start.parse().unwrap();
        assert_eq!(expr.minimum_observations(), lookback + 1);
        assert_eq!(fields[1].parse::<usize>().unwrap(), lookback);
        let count: usize = fields[3].parse().unwrap();
        let begin: usize = fields[2].parse().unwrap();
        assert_eq!(
            begin,
            if count == 0 { 0 } else { start.max(lookback) },
            "{id}"
        );
        let input = inputs(&FIELDS, input_data, start.saturating_sub(lookback));
        let expected = decimal_expected(&input, fast, slow);
        assert_eq!(count, expected.len().saturating_sub(lookback), "{id}");
        let official = official(fields[4], count);
        match id {
            "adosc_missing" => {
                assert_eq!(official, vec![None; count]);
                assert_eq!(expected[5], Some("-0.555555555556".parse().unwrap()));
                assert_eq!(expected[6], Some("1.648148148148".parse().unwrap()));
            }
            "adosc_public_overflow" => {
                assert!(
                    official
                        .iter()
                        .flatten()
                        .all(|value| *value > 10_000_000_000_000_000_i64)
                );
                for error in [
                    expr.evaluate_vector(&input).unwrap_err(),
                    expr.evaluate_panel(std::slice::from_ref(&input))
                        .unwrap_err(),
                ] {
                    assert_eq!(error.to_string(), "FACTOR_EXPR_NUMERIC_FAILURE");
                }
                let mut live = expr.event_executor().unwrap();
                assert_eq!(live.step(&row(&input, 0)).unwrap(), None);
                assert_eq!(live.step(&row(&input, 1)).unwrap(), None);
                let before = live.capture_state().to_record();
                assert_eq!(
                    live.step(&row(&input, 2)).unwrap_err().to_string(),
                    "FACTOR_EXPR_NUMERIC_FAILURE"
                );
                assert_eq!(live.step_count(), 2);
                assert_eq!(live.capture_state().to_record(), before);
                let mut retry = row(&input, 2);
                retry.insert("volume".to_owned(), Some(60.into()));
                assert_eq!(live.step(&retry).unwrap(), Some(10.into()));
                continue;
            }
            _ => {
                let tolerance: Decimal = match id {
                    "adosc_default" => "8e-13",
                    "adosc_maximum" => "2e-11",
                    _ => "5e-13",
                }
                .parse()
                .unwrap();
                for (i, (official, internal)) in official
                    .iter()
                    .zip(expected.iter().skip(lookback))
                    .enumerate()
                {
                    let (official, internal) =
                        (official.as_ref().unwrap(), internal.as_ref().unwrap());
                    assert!(
                        (official - internal).abs() <= tolerance,
                        "{id} index {}",
                        i + lookback
                    );
                }
            }
        }
        check_modes(expr, id, &input, &expected, lookback);
    }
}

#[test]
fn adosc_defaults_parameters_and_frozen_identity() {
    let default = bind(None, None).unwrap();
    assert_eq!(
        default.fingerprint(),
        bind(Some(Integer(3)), Some(Integer(10)))
            .unwrap()
            .fingerprint()
    );
    let reversed = bind(Some(Integer(10)), Some(Integer(3))).unwrap();
    assert_ne!(default.fingerprint(), reversed.fingerprint());
    let saved = default.expr().event_executor().unwrap().capture_state();
    assert!(
        reversed
            .expr()
            .event_executor()
            .unwrap()
            .restore_state(saved)
            .is_err()
    );
    assert!(bind(Some(ExactDecimal("3.5".parse().unwrap())), None).is_err());
    assert!(bind(None, Some(ExactDecimal("10".parse().unwrap()))).is_err());
}
