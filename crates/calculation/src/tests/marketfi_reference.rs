use crate::factor_expr::FactorBindingRequest;
use std::collections::BTreeSet;

use bigdecimal::{BigDecimal as Decimal, RoundingMode};

use crate::factor_expr::FactorAsset;
use crate::talib_case_support::{check_modes, inputs, official, row, rows};

const ASSET: &str = include_str!("../../../../examples/tb-lib/indicator/marketfi.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/marketfi/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/marketfi/outputs.tsv");
const FIELDS: &[&str] = &["high", "low", "volume"];

#[test]
fn marketfi_matches_official_and_decimal_across_modes() {
    let asset = FactorAsset::from_json("marketfi.json", ASSET).unwrap();
    assert!(
        asset
            .description()
            .unwrap()
            .contains("威廉姆斯市场促进指数")
    );
    let request = FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", "marketfi");
    let allowed: BTreeSet<_> = FIELDS.iter().copied().map(str::to_owned).collect();
    let bound = asset
        .bind_with_allowed_fields(&request, &[], &allowed)
        .unwrap();
    let expr = bound.expr();
    assert_eq!(expr.minimum_observations(), 1);
    let cases: Vec<_> = rows(CASES).collect();
    let outputs: Vec<_> = rows(OUTPUTS).collect();
    assert_eq!(cases.len(), 9);
    assert_eq!(outputs.len(), cases.len());
    for (case, output) in cases.into_iter().zip(outputs) {
        let [id, start, data]: [&str; 3] = case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let [output_id, lookback, begin, count, values]: [&str; 5] =
            output.split('\t').collect::<Vec<_>>().try_into().unwrap();
        assert_eq!(output_id, id);
        assert_eq!(lookback, "0");
        assert_eq!(begin, start);
        let input = inputs(FIELDS, data, start.parse().unwrap());
        let count: usize = count.parse().unwrap();
        assert_eq!(input["high"].len(), count);
        let expected: Vec<_> = (0..count)
            .map(|i| {
                let volume = input["volume"][i].as_ref()?;
                if *volume == 0 {
                    return Some(Decimal::from(0));
                }
                let high = input["high"][i].as_ref()?;
                let low = input["low"][i].as_ref()?;
                Some(((high - low) / volume).with_scale_round(12, RoundingMode::HalfEven))
            })
            .collect();
        let observed: Vec<_> = official(values, count)
            .into_iter()
            .map(|cell| cell.map(|x| x.with_scale_round(12, RoundingMode::HalfEven)))
            .collect();
        assert_eq!(observed, expected, "{id}");
        if id == "marketfi_public_overflow" {
            assert_eq!(
                expr.evaluate_vector(&input).unwrap_err().to_string(),
                "FACTOR_EXPR_NUMERIC_FAILURE"
            );
            assert_eq!(
                expr.evaluate_panel(std::slice::from_ref(&input))
                    .unwrap_err()
                    .to_string(),
                "FACTOR_EXPR_NUMERIC_FAILURE"
            );
            let mut event = expr.event_executor().unwrap();
            assert_eq!(event.step(&row(&input, 0)).unwrap(), Some(2.into()));
            let checkpoint = event.capture_state().to_record();
            assert_eq!(
                event.step(&row(&input, 1)).unwrap_err().to_string(),
                "FACTOR_EXPR_NUMERIC_FAILURE"
            );
            assert_eq!(event.step_count(), 1);
            assert_eq!(event.capture_state().to_record(), checkpoint);
            assert_eq!(event.step(&row(&input, 2)).unwrap(), Some(1.into()));
        } else {
            check_modes(expr, id, &input, &expected, 0);
        }
    }
}
