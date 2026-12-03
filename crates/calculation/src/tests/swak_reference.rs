use crate::factor_expr::FactorBindingRequest;
use crate::factor_expr::FactorParameter::Integer;
use std::num::NonZeroU64;

use bigdecimal::{BigDecimal as Decimal, RoundingMode};

use crate::factor_expr::{FactorAsset, FactorExpr};
use crate::talib_case_support::{Cell, Inputs, check_modes, inputs, official, row, rows};

const BUTTER: &str = include_str!("../../../../examples/tb-lib/indicator/swak_butter.json");
const GAUSS: &str = include_str!("../../../../examples/tb-lib/indicator/swak_gauss.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/swak/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/swak/outputs.tsv");

fn expected(bars: &[Cell], period: i32, butter: bool) -> Vec<Cell> {
    let gain: Decimal = match period {
        2 => "0.91359643429097479970293937141352385569551693719602165460859215069349633067501",
        8 => "0.67649814604578938774853183144255664071010553027405019378205872354255938122471",
        20 => "0.38216926639562178809627401060006903948145572049146195162242269253093796890391",
        10000 => {
            "0.00097594737659730712009902604476100645790864163306048351698303439128065305956768"
        }
        _ => panic!("reference period {period}"),
    }
    .parse()
    .unwrap();
    let round = |value: Decimal| {
        value.with_precision_round(NonZeroU64::new(56).unwrap(), RoundingMode::HalfEven)
    };
    let mut state: Option<(Decimal, Decimal, Decimal, Decimal)> = None;
    bars.iter()
        .map(|close| {
            let Some(close) = close else {
                state = None;
                return None;
            };
            let (last, older, first, last_output) = state
                .take()
                .unwrap_or_else(|| (close.clone(), close.clone(), close.clone(), close.clone()));
            let input = if butter {
                (close + &last * 2 + &older) / 4
            } else {
                close.clone()
            };
            let first = round(&first + &gain * (&input - &first));
            let output = round(&last_output + &gain * (&first - &last_output));
            let q12 = output.with_scale_round(12, RoundingMode::HalfEven);
            state = Some((close.clone(), last, first, output));
            Some(q12)
        })
        .collect()
}

fn check_overflow(expr: &FactorExpr, input: &Inputs, reference: &[Cell], butter: bool) {
    let error = "FACTOR_EXPR_NUMERIC_FAILURE";
    assert_eq!(reference[0], Some(1.into()));
    assert!(*reference[1].as_ref().unwrap() >= 10_000_000_000_000_000_i64);
    assert_eq!(expr.evaluate_vector(input).unwrap_err().to_string(), error);
    assert_eq!(
        expr.evaluate_panel(std::slice::from_ref(input))
            .unwrap_err()
            .to_string(),
        error
    );

    let mut event = expr.event_executor().unwrap();
    assert_eq!(event.step(&row(input, 0)).unwrap(), Some(1.into()));
    let checkpoint = event.capture_state().to_record();
    assert_eq!(event.step(&row(input, 1)).unwrap_err().to_string(), error);
    assert_eq!(event.capture_state().to_record(), checkpoint);

    let retry = inputs(&["close"], "1,2", 0);
    let expected = expected(&retry["close"], 2, butter);
    assert_eq!(event.step(&row(&retry, 1)).unwrap(), expected[1]);
}

#[test]
fn double_pole_filters_match_rust_references() {
    assert_eq!(rows(OUTPUTS).count(), 11);
    assert_eq!(rows(CASES).count(), 11);
    for (case, output) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, period, start, butter, gauss]: [&str; 5] =
            output.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let [input_id, input_period, input_start, input_data]: [&str; 4] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        assert_eq!((id, period, start), (input_id, input_period, input_start));
        let period: i32 = period.parse().unwrap();
        let start = start.parse().unwrap();
        let default = period == i32::MIN;
        let input = inputs(&["close"], input_data, start);
        for (data, doc, name) in [
            (butter, BUTTER, "swak_butter"),
            (gauss, GAUSS, "swak_gauss"),
        ] {
            let asset = FactorAsset::from_json(&format!("{name}.json"), doc).unwrap();
            let mut request = FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", name);
            if !default {
                request
                    .parameters
                    .insert("period".into(), Integer(u64::try_from(period).unwrap()));
            }
            let fields = ["close".to_owned()].into_iter().collect();
            let bound = asset.bind_with_allowed_fields(&request, &[], &fields);
            if data == "BadParam" {
                assert!(bound.is_err(), "{id} {name}");
                continue;
            }
            let [lookback, begin, count, data]: [&str; 4] =
                data.split(';').collect::<Vec<_>>().try_into().unwrap();
            let lookback: usize = lookback.parse().unwrap();
            assert_eq!(lookback, 0, "{id} {name}");
            assert_eq!(begin.parse::<usize>().unwrap(), start, "{id} {name}");
            let count: usize = count.parse().unwrap();
            assert_eq!(count, input["close"].len(), "{id} {name}");

            let bound = bound.unwrap();
            if default {
                request.parameters.insert("period".into(), Integer(20));
                let explicit = asset
                    .bind_with_allowed_fields(&request, &[], &fields)
                    .unwrap();
                assert_eq!(bound.expr().fingerprint(), explicit.expr().fingerprint());
            }
            assert_eq!(bound.expr().minimum_observations(), 1);
            let period = if default { 20 } else { period };
            let butter = name == "swak_butter";
            let reference = official(data, count);
            if id == "overflow" {
                assert_eq!(period, 2);
                check_overflow(bound.expr(), &input, &reference, butter);
                continue;
            }
            let decimal = expected(&input["close"], period, butter);
            let tolerance: Decimal = if id == "long_max_period" {
                "4e-8"
            } else {
                "2e-12"
            }
            .parse()
            .unwrap();
            for (index, (wire, value)) in reference.into_iter().zip(&decimal).enumerate() {
                if id == "missing" && index >= 2 {
                    assert!(wire.is_none());
                    assert_eq!(value.is_none(), index == 2);
                } else {
                    let wire = wire.unwrap();
                    let limit = if id == "long_max_period" { 24 } else { 11 };
                    assert!(wire.abs() <= limit, "{id} {name} at {index}");
                    assert!(
                        (wire - value.as_ref().unwrap()).abs() <= tolerance,
                        "{id} {name} at {index}"
                    );
                }
            }
            check_modes(bound.expr(), id, &input, &decimal, lookback);
        }
    }
}
