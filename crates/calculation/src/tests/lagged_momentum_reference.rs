use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::{BigDecimal as Decimal, RoundingMode};
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};
use serde_json::json;

use crate::factor_expr::{BoundFactorAsset, DagState, FactorAsset, FactorExpr};

const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/lagged-momentum/cases.tsv");
const OUTPUTS: &str =
    include_str!("../../../../test-data/ta-lib-0.8.3/lagged-momentum/outputs.tsv");

type Cell = Option<Decimal>;
type Inputs = BTreeMap<String, Vec<Cell>>;

fn asset(name: &str) -> FactorAsset {
    let source = match name {
        "mom" => include_str!("../../../../examples/tb-lib/indicator/mom.json"),
        "rocp" => include_str!("../../../../examples/tb-lib/indicator/rocp.json"),
        "rocr" => include_str!("../../../../examples/tb-lib/indicator/rocr.json"),
        "rocr100" => include_str!("../../../../examples/tb-lib/indicator/rocr100.json"),
        _ => panic!("unknown reference factor {name}"),
    };
    FactorAsset::from_json(&format!("{name}.json"), source).unwrap()
}

fn request(name: &str, period: Option<FactorParameter>) -> FactorBindingRequest<'_> {
    let mut request = FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", name);
    if let Some(period) = period {
        request.parameters.insert("period".into(), period);
    }
    request
}

fn bind(name: &str, period: Option<FactorParameter>) -> crate::Result<BoundFactorAsset> {
    asset(name).bind_with_allowed_fields(
        &request(name, period),
        &[],
        &BTreeSet::from(["close".to_owned()]),
    )
}

fn fixture_rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

fn close_values(prices: &str) -> Vec<Cell> {
    prices
        .split(',')
        .flat_map(|token| {
            let (value, repeat) = token.split_once('*').unwrap_or((token, "1"));
            let cell = (value != "NaN").then(|| {
                let decimal = value.parse::<Decimal>().unwrap();
                assert_eq!(
                    decimal,
                    Decimal::try_from(value.parse::<f64>().unwrap()).unwrap()
                );
                decimal
            });
            std::iter::repeat_n(cell, repeat.parse().unwrap())
        })
        .collect()
}

fn row(value: Cell) -> BTreeMap<String, Cell> {
    BTreeMap::from([("close".to_owned(), value)])
}

fn official_value(token: &str) -> Cell {
    let (text, bits) = token.split_once('@').unwrap();
    let wire = f64::from_bits(u64::from_str_radix(bits, 16).unwrap());
    if text == "NaN" {
        assert!(wire.is_nan());
        return None;
    }
    assert_eq!(text.parse::<f64>().unwrap().to_bits(), wire.to_bits());
    assert!(wire.is_finite());
    Some(
        Decimal::try_from(wire)
            .unwrap()
            .with_scale_round(12, RoundingMode::HalfEven),
    )
}

fn check_execution(expr: &FactorExpr, inputs: Inputs, long_axis: bool, id: &str) -> Vec<Cell> {
    let actual = expr.evaluate_vector(&inputs).unwrap();
    assert_eq!(
        expr.evaluate_panel(std::slice::from_ref(&inputs))
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&actual),
        "{id} panel"
    );
    let close = &inputs["close"];
    assert_eq!(actual.len(), close.len(), "{id}");
    let cuts = if long_axis {
        vec![expr.minimum_observations() - 2]
    } else {
        (0..close.len()).collect()
    };
    let mut live = expr.event_executor().unwrap();
    let mut restored = None;
    for (index, expected) in actual.iter().enumerate() {
        if cuts.contains(&index) {
            if !long_axis && index > 0 {
                let prefix = BTreeMap::from([("close".to_owned(), close[..index].to_vec())]);
                assert_eq!(
                    expr.evaluate_vector(&prefix).unwrap(),
                    actual[..index],
                    "{id} prefix"
                );
            }
            let bytes = serde_json::to_vec(&live.capture_state().to_record()).unwrap();
            let state = DagState::from_record(&serde_json::from_slice(&bytes).unwrap()).unwrap();
            let mut next = expr.event_executor().unwrap();
            next.restore_state(state).unwrap();
            assert_eq!(next.step_count(), index as u64);
            restored = Some(next);
        }
        let row = row(close[index].clone());
        assert_eq!(&live.step(&row).unwrap(), expected, "{id} event {index}");
        if let Some(next) = &mut restored {
            assert_eq!(&next.step(&row).unwrap(), expected, "{id} restored {index}");
        }
    }
    actual
}

#[test]
fn lagged_momentum_matches_official_rust_up_to_the_maximum_period() {
    let mut outputs = fixture_rows(OUTPUTS);
    let mut counts = (0, 0, 0);
    for case in fixture_rows(CASES) {
        let [id, name, period, start, prices] = <[&str; 5]>::try_from(case).unwrap();
        let period = (period != "-").then(|| period.parse::<usize>().unwrap());
        let factor = bind(name, period.map(|period| Integer(period as u64)));
        let output = outputs.next().unwrap();
        assert_eq!(output[0], id);
        counts.0 += 1;
        if output.as_slice() == [id, "BadParam"] {
            let error = factor.unwrap_err().to_string();
            assert!(
                matches!(
                    error.as_str(),
                    "FACTOR_COMPOSITION_PARAMETER_BOUNDS" | "FACTOR_COMPOSITION_PARAMETER_INTEGER"
                ),
                "{id} {error}"
            );
            counts.1 += 1;
            continue;
        }
        let [_, lookback, begin, count, values] = <[&str; 5]>::try_from(output).unwrap();
        let [lookback, begin, count, start] =
            [lookback, begin, count, start].map(|value| value.parse::<usize>().unwrap());
        let period = period.unwrap_or(10);
        assert_eq!(lookback, period, "{id}");
        let factor = factor.unwrap();
        let expr = factor.expr();
        assert_eq!(factor.record()["parameters"]["period"], period, "{id}");
        assert_eq!(expr.minimum_observations(), period + 1, "{id}");
        let close = close_values(prices);
        let rows = close.len();
        let long_axis = period == 100_000;
        if long_axis {
            assert_eq!(rows, 100_002);
            assert!(expr.vector_work(rows, 1) < MAX_WINDOW_WORK);
        }
        let actual = check_execution(
            expr,
            BTreeMap::from([("close".to_owned(), close)]),
            long_axis,
            id,
        );
        assert!(
            actual[..period.min(rows)].iter().all(Option::is_none),
            "{id}"
        );
        let first = start.max(period);
        assert_eq!(count, rows.saturating_sub(first), "{id}");
        if count == 0 {
            assert_eq!((begin, values), (0, "-"), "{id}");
            continue;
        }
        assert_eq!(begin, first, "{id}");
        let expected: Vec<_> = values.split(',').map(official_value).collect();
        assert_eq!(expected.len(), count, "{id}");
        assert_eq!(actual[begin..], expected, "{id}");
        if long_axis {
            let last = match name {
                "mom" => ["2", "8"],
                "rocp" => ["0.5", "0"],
                "rocr" => ["1.5", "0"],
                "rocr100" => ["150", "0"],
                _ => unreachable!("validated factor name"),
            };
            assert_eq!(
                actual[period..],
                last.map(|value| Some(value.parse().unwrap())),
                "{id}"
            );
        }
        counts.2 += count;
    }
    assert!(outputs.next().is_none());
    assert_eq!(counts, (36, 8, 72));
}

#[test]
fn lagged_momentum_rejects_bad_parameters_and_preserves_resource_limits() {
    for name in ["mom", "rocp", "rocr", "rocr100"] {
        assert!(bind(name, Some(ExactDecimal("2".parse().unwrap()))).is_err());
        assert!(bind(name, Some(ExactDecimal("1.5".parse().unwrap()))).is_err());
        assert_eq!(
            asset(name)
                .bind_with_allowed_fields(&request(name, None), &[], &BTreeSet::new())
                .unwrap_err()
                .to_string(),
            "FACTOR_EXPR_UNDECLARED_INPUT"
        );
    }
    let factor = bind("mom", Some(Integer(100_000))).unwrap();
    let expr = factor.expr();
    let input = BTreeMap::from([("close".to_owned(), vec![None; MAX_CELLS / 2 + 1])]);
    assert!(expr.vector_work(input["close"].len(), 1) < MAX_WINDOW_WORK);
    assert_eq!(
        expr.evaluate_vector(&input).unwrap_err().to_string(),
        "FACTOR_EXPR_RESOURCE_BUDGET"
    );
}

#[test]
fn composition_delay_is_counted_in_the_aggregate_vector_work_limit() {
    let source = json!({
        "factor_set": "onlyalpha.talib.indicators",
        "factor_set_version": "1",
        "name": "work_budget_probe",
        "description": "验证滞后与希尔伯特相位变化的向量计算工作量。",
        "precision": "q28",
        "expression": "Ref($close, 1) + HilbertPhaseDelta($close)"
    });
    let bound = FactorAsset::from_json("work_budget_probe.json", &source.to_string())
        .unwrap()
        .bind(&request("work_budget_probe", None), &[])
        .unwrap();
    let expr = bound.expr();
    let rows = 127_100;
    let copies = 2 * rows;
    let budget = expr.resource_budget();
    assert!(rows * expr.node_count() + copies + budget.max_state_cells < MAX_CELLS);
    for instruction in expr.instructions() {
        if let crate::factor_expr::Instruction::Op { kernel, .. } = instruction {
            assert!(kernel.vector_work(rows) < MAX_WINDOW_WORK);
        }
    }
    let work = expr.vector_work(rows, 1);
    assert_eq!(work, 50_077_400);
    assert!(work > MAX_WINDOW_WORK);
    // Omitting even one input copy (or the larger Delay charge) must
    // move this fixture back below the aggregate limit.
    assert!(work - rows < MAX_WINDOW_WORK);
    let inputs = BTreeMap::from([("close".to_owned(), vec![None; rows])]);
    assert_eq!(
        expr.evaluate_vector(&inputs).unwrap_err().to_string(),
        "FACTOR_EXPR_RESOURCE_BUDGET"
    );
    assert_eq!(
        expr.evaluate_panel(&[inputs]).unwrap_err().to_string(),
        "FACTOR_EXPR_RESOURCE_BUDGET"
    );
}

#[test]
fn lagged_momentum_does_not_advance_delay_when_output_quantization_fails() {
    let factor = bind("rocr", Some(Integer(1))).unwrap();
    let mut events = factor.expr().event_executor().unwrap();
    assert_eq!(events.step(&row(Some(1.into()))).unwrap(), None);
    let before = events.capture_state();
    let overflow = "1e16".parse().unwrap();
    assert_eq!(
        events.step(&row(Some(overflow))).unwrap_err().to_string(),
        "FACTOR_EXPR_NUMERIC_FAILURE"
    );
    assert_eq!(events.capture_state(), before);
    assert_eq!(events.step_count(), 1);
    assert_eq!(events.step(&row(Some(2.into()))).unwrap(), Some(2.into()));
}
