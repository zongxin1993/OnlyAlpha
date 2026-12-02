use crate::factor_expr::FactorBindingRequest;
use crate::factor_expr::FactorParameter::Integer;
use std::{collections::BTreeSet, num::NonZeroU64};

use bigdecimal::{BigDecimal as Decimal, RoundingMode};

use crate::factor_expr::{BoundFactorGroup, FactorGroup};
use crate::talib_case_support::{Cell, check_modes, inputs, official, row, rows};

const GROUP: &str = include_str!("../../../../examples/tb-lib/indicator/macdfix.group.json");
const MEMBERS: [(&str, &str); 3] = [
    (
        "macdfix_dif.json",
        include_str!("../../../../examples/tb-lib/indicator/macdfix_dif.json"),
    ),
    (
        "macdfix_dea.json",
        include_str!("../../../../examples/tb-lib/indicator/macdfix_dea.json"),
    ),
    (
        "macdfix_bar.json",
        include_str!("../../../../examples/tb-lib/indicator/macdfix_bar.json"),
    ),
];
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/macdfix/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/macdfix/outputs.tsv");

fn bind(period: Option<usize>) -> crate::Result<BoundFactorGroup> {
    let mut request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "macdfix");
    if let Some(p) = period {
        request
            .parameters
            .insert("signal_period".into(), Integer(p as u64));
    }
    let fields: BTreeSet<_> = ["close".to_owned()].into_iter().collect();
    FactorGroup::from_json("macdfix.group.json", GROUP, &MEMBERS)?.bind_with_dependencies(
        &request,
        &[],
        Some(&fields),
    )
}

fn expected(values: &[Cell], period: usize) -> [Vec<Cell>; 3] {
    let round = |value: Decimal| {
        value
            .with_precision_round(NonZeroU64::new(56).unwrap(), RoundingMode::HalfEven)
            .normalized()
    };
    let divide = |values: &[Cell]| {
        values
            .iter()
            .map(|value| value.as_ref().unwrap())
            .sum::<Decimal>()
            / Decimal::from(values.len() as u64)
    };
    let mut prices_ready = 0;
    let mut state: Option<(Decimal, Decimal)> = None;
    let fast_retained: Decimal = "0.85".parse().unwrap();
    let slow_retained: Decimal = "0.925".parse().unwrap();
    let fast_gain: Decimal = "0.15".parse().unwrap();
    let slow_gain: Decimal = "0.075".parse().unwrap();
    let dif: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(i, price)| {
            let Some(price) = price else {
                prices_ready = 0;
                state = None;
                return None;
            };
            prices_ready += 1;
            if prices_ready < 26 {
                return None;
            }
            let (f, s) = match state.take() {
                None => (
                    divide(&values[i + 1 - 12..=i]),
                    divide(&values[i + 1 - 26..=i]),
                ),
                Some((f, s)) => (
                    round(f * &fast_retained + price * &fast_gain),
                    round(s * &slow_retained + price * &slow_gain),
                ),
            };
            let value = &f - &s;
            state = Some((f, s));
            Some(value)
        })
        .collect();
    let mut outputs = std::array::from_fn(|_| Vec::with_capacity(values.len()));
    let mut dif_ready = 0;
    let mut last_signal = None;
    let period_decimal = Decimal::from(period as u64);
    for (i, value) in dif.iter().enumerate() {
        dif_ready = if value.is_some() { dif_ready + 1 } else { 0 };
        if dif_ready < period {
            last_signal = None;
            for out in &mut outputs {
                out.push(None);
            }
            continue;
        }
        let dif_value = value.as_ref().unwrap();
        let signal = match last_signal.take() {
            Some(previous) => {
                round(((&period_decimal - 1) * previous + 2 * dif_value) / (&period_decimal + 1))
            }
            None => divide(&dif[i + 1 - period..=i]),
        };
        for (out, v) in
            outputs
                .iter_mut()
                .zip([dif_value.clone(), signal.clone(), dif_value - &signal])
        {
            out.push(Some(v.with_scale_round(12, RoundingMode::HalfEven)));
        }
        last_signal = Some(signal);
    }
    outputs
}

fn check_cases(maximum: bool) {
    assert_eq!(rows(CASES).count(), 10);
    assert_eq!(rows(OUTPUTS).count(), 10);
    for (case, output) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, period, start, values]: [&str; 4] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(id, fields[0]);
        if (id == "maximum") != maximum {
            continue;
        }
        let period = period.parse::<usize>().ok();
        let group = bind(period);
        if fields[1] == "BadParam" {
            assert_eq!(fields.len(), 2, "{id}");
            assert!(group.is_err(), "{id}");
            continue;
        }
        let group = group.unwrap();
        assert_eq!(fields.len(), 5, "{id}");
        assert_eq!(group.members().len(), MEMBERS.len(), "{id}");
        let columns: [&str; MEMBERS.len()] = fields[4]
            .split(';')
            .collect::<Vec<_>>()
            .try_into()
            .unwrap_or_else(|_| panic!("{id}: expected three official output columns"));
        let period = period.unwrap_or(9);
        let lookback = 25 + period - 1;
        let start = start.parse::<usize>().unwrap();
        let input = inputs(&["close"], values, start.saturating_sub(lookback));
        let count = fields[3].parse::<usize>().unwrap();
        assert_eq!(fields[1].parse::<usize>().unwrap(), lookback);
        assert_eq!(
            fields[2].parse::<usize>().unwrap(),
            if count == 0 { 0 } else { start.max(lookback) }
        );
        assert_eq!(count, input["close"].len().saturating_sub(lookback));
        let expected = expected(&input["close"], period);
        for (i, ((member, reference), expected)) in group
            .members()
            .iter()
            .zip(columns)
            .zip(expected)
            .enumerate()
        {
            let expr = member.expr();
            assert_eq!(member.name(), MEMBERS[i].0.trim_end_matches(".json"));
            assert_eq!(expr.minimum_observations(), lookback + 1);
            let reference = official(reference, count);
            if id == "overflow" {
                let error = "FACTOR_EXPR_NUMERIC_FAILURE";
                assert!(reference[1].as_ref().unwrap().abs() >= 10_000_000_000_000_000_i64);
                assert_eq!(expr.evaluate_vector(&input).unwrap_err().to_string(), error);
                assert_eq!(
                    expr.evaluate_panel(std::slice::from_ref(&input))
                        .unwrap_err()
                        .to_string(),
                    error
                );
                let mut event = expr.event_executor().unwrap();
                for j in 0..=lookback {
                    assert_eq!(
                        event.step(&row(&input, j)).unwrap(),
                        if j < lookback { None } else { Some(0.into()) }
                    );
                }
                let saved = event.capture_state().to_record();
                assert_eq!(
                    event
                        .step(&row(&input, lookback + 1))
                        .unwrap_err()
                        .to_string(),
                    error
                );
                assert_eq!(event.capture_state().to_record(), saved);
                let retry = inputs(&["close"], "4", 0);
                let expected = ["0.15", "0.1", "0.05"][i].parse().unwrap();
                assert_eq!(event.step(&row(&retry, 0)).unwrap(), Some(expected));
                continue;
            }
            let tolerance: Decimal = "2e-12".parse().unwrap();
            for (j, (wire, value)) in reference
                .iter()
                .zip(expected.iter().skip(lookback))
                .enumerate()
            {
                if id == "missing" && j + lookback >= 30 {
                    assert!(wire.is_none());
                } else {
                    assert!(
                        (wire.as_ref().unwrap() - value.as_ref().unwrap()).abs() <= tolerance,
                        "{id} {i} {j}"
                    );
                }
            }
            if period == 1 && i == 2 {
                assert!(expected.iter().flatten().all(|item| *item == 0));
            }
            check_modes(expr, id, &input, &expected, lookback);
        }
    }
}

#[test]
fn macdfix_uses_fixed_smoothing_and_common_seed() {
    check_cases(false);
}

#[test]
fn macdfix_accepts_maximum_signal_period() {
    check_cases(true);
}
