use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::{BigDecimal as Decimal, RoundingMode};
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};

use crate::factor_expr::{BoundFactorAsset, DagState, FactorAsset, FactorExpr};

const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/adr-efi/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/adr-efi/outputs.tsv");
type Cell = Option<Decimal>;
type Inputs = BTreeMap<String, Vec<Cell>>;

fn fields(name: &str) -> [&str; 2] {
    if name == "adr" {
        ["high", "low"]
    } else {
        ["close", "volume"]
    }
}

fn bind(
    name: &str,
    period: Option<FactorParameter>,
    fields: &[&str],
) -> crate::Result<BoundFactorAsset> {
    let file = format!("{name}.json");
    let source = match name {
        "adr" => include_str!("../../../../examples/tb-lib/indicator/adr.json"),
        "efi" => include_str!("../../../../examples/tb-lib/indicator/efi.json"),
        _ => panic!("unknown factor {name}"),
    };
    let asset = FactorAsset::from_json(&file, source)?;
    assert!(
        asset
            .description()
            .unwrap()
            .chars()
            .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    );
    let mut request = FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", name);
    if let Some(period) = period {
        request.parameters.insert("period".into(), period);
    }
    let allowed = fields
        .iter()
        .map(|field| (*field).to_owned())
        .collect::<BTreeSet<_>>();
    asset.bind_with_allowed_fields(&request, &[], &allowed)
}

fn rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

fn inputs(name: &str, data: &str) -> Inputs {
    let columns: [&str; 2] = data.split(';').collect::<Vec<_>>().try_into().unwrap();
    fields(name)
        .into_iter()
        .zip(columns)
        .map(|(field, column)| {
            let values: Vec<_> = column
                .split(',')
                .flat_map(|token| {
                    let (text, repeat) = token.split_once('*').unwrap_or((token, "1"));
                    let value = (text != "NaN").then(|| {
                        let decimal: Decimal = text.parse().unwrap();
                        assert_eq!(
                            decimal,
                            Decimal::try_from(text.parse::<f64>().unwrap()).unwrap()
                        );
                        decimal
                    });
                    std::iter::repeat_n(value, repeat.parse().unwrap())
                })
                .collect();
            (field.to_owned(), values)
        })
        .collect()
}

fn official(raw: &str, count: usize) -> Vec<Cell> {
    if count == 0 {
        assert_eq!(raw, "-");
        return Vec::new();
    }
    let values: Vec<_> = raw
        .split(',')
        .map(|entry| {
            let (text, bits) = entry.split_once('@').unwrap();
            let value = f64::from_bits(u64::from_str_radix(bits, 16).unwrap());
            if text == "NaN" {
                assert_eq!(value.to_bits(), f64::NAN.to_bits());
                None
            } else {
                assert!(value.is_finite());
                assert_eq!(value.to_bits(), text.parse::<f64>().unwrap().to_bits());
                Some(Decimal::try_from(value).unwrap())
            }
        })
        .collect();
    assert_eq!(values.len(), count);
    values
}

fn axis(inputs: &Inputs, start: usize, end: usize) -> Inputs {
    inputs
        .iter()
        .map(|(name, values)| (name.clone(), values[start..end].to_vec()))
        .collect()
}

fn event(inputs: &Inputs, index: usize) -> BTreeMap<String, Cell> {
    inputs
        .iter()
        .map(|(name, values)| (name.clone(), values[index].clone()))
        .collect()
}

fn check_modes(expr: &FactorExpr, inputs: &Inputs, lookback: usize, id: &str) -> Vec<Cell> {
    let vector = expr.evaluate_vector(inputs).unwrap();
    assert_eq!(
        vector.len(),
        inputs.values().next().unwrap().len(),
        "{id} output axis"
    );
    assert_eq!(
        expr.evaluate_panel(std::slice::from_ref(inputs))
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&vector),
        "{id}"
    );
    let short = vector.len() < 1000;
    let mut live = expr.event_executor().unwrap();
    let mut restored = Vec::new();
    for (index, expected) in vector.iter().enumerate() {
        let cut = if short {
            index == 1 || index == vector.len() / 2 || index + 1 == vector.len()
        } else {
            index == lookback
        };
        if cut {
            if short {
                assert_eq!(
                    expr.evaluate_vector(&axis(inputs, 0, index)).unwrap(),
                    vector[..index],
                    "{id} prefix"
                );
            }
            let bytes = serde_json::to_vec(&live.capture_state().to_record()).unwrap();
            let state = DagState::from_record(&serde_json::from_slice(&bytes).unwrap()).unwrap();
            let mut resumed = expr.event_executor().unwrap();
            resumed.restore_state(state).unwrap();
            assert_eq!(resumed.step_count(), index as u64);
            restored.push((index, resumed));
        }
        let row = event(inputs, index);
        assert_eq!(&live.step(&row).unwrap(), expected, "{id} at {index}");
        for (cut, resumed) in &mut restored {
            assert_eq!(
                &resumed.step(&row).unwrap(),
                expected,
                "{id} restored at {cut}, output at {index}"
            );
        }
    }
    vector
}

fn check_overflow(expr: &FactorExpr, inputs: &Inputs, index: usize) {
    let error = "FACTOR_EXPR_NUMERIC_FAILURE";
    assert_eq!(expr.evaluate_vector(inputs).unwrap_err().to_string(), error);
    assert_eq!(
        expr.evaluate_panel(std::slice::from_ref(inputs))
            .unwrap_err()
            .to_string(),
        error
    );
    let mut live = expr.event_executor().unwrap();
    for i in 0..index {
        assert_eq!(live.step(&event(inputs, i)).unwrap(), None);
    }
    let checkpoint = live.capture_state().to_record();
    let mut restored = expr.event_executor().unwrap();
    restored
        .restore_state(DagState::from_record(&checkpoint).unwrap())
        .unwrap();
    for executor in [&mut live, &mut restored] {
        assert_eq!(
            executor
                .step(&event(inputs, index))
                .unwrap_err()
                .to_string(),
            error
        );
        assert_eq!(executor.step_count(), index as u64);
        assert_eq!(executor.capture_state().to_record(), checkpoint);
    }
}

fn expected(name: &str, inputs: &Inputs, period: usize) -> Vec<Cell> {
    let [left, right] = fields(name);
    let left = &inputs[left];
    let right = &inputs[right];
    let raw: Vec<_> = (0..left.len())
        .map(|i| {
            let current = left[i].as_ref()?;
            let other = right[i].as_ref()?;
            if name == "adr" {
                Some(current - other)
            } else {
                let previous = left.get(i.checked_sub(1)?)?.as_ref()?;
                Some((current - previous) * other)
            }
        })
        .collect();
    let n = Decimal::from(period as u64);
    let mut prior: Cell = None;
    raw.iter()
        .enumerate()
        .map(|(i, value)| {
            if value.is_none() {
                prior = None;
                return None;
            }
            let result = if name == "efi"
                && let Some(previous) = &prior
            {
                ((&n - 1) * previous + value.as_ref().unwrap() * 2) / (&n + 1)
            } else {
                let start = (i + 1).checked_sub(period)?;
                raw[start..=i]
                    .iter()
                    .try_fold(Decimal::from(0), |total, value| {
                        Some(total + value.as_ref()?)
                    })?
                    / &n
            };
            let output = result.with_scale_round(12, RoundingMode::HalfEven);
            prior = Some(result);
            Some(output)
        })
        .collect()
}

fn decimal(text: &str) -> Decimal {
    text.parse().unwrap()
}

fn assert_reference(
    name: &str,
    default: usize,
    upper_bound: &str,
    counts_expected: (usize, usize, usize, usize),
) {
    let mut counts = (0, 0, 0, 0);
    let mut reference = rows(OUTPUTS);
    for case in rows(CASES) {
        let [id, function, period, start, data]: [&str; 5] = case.try_into().unwrap();
        let result = reference.next().unwrap();
        assert_eq!(result[0], id);
        if function != name {
            continue;
        }
        counts.0 += 1;
        let period = (period != "-").then(|| period.parse::<usize>().unwrap());
        let bound = bind(
            name,
            period.map(|period| Integer(period as u64)),
            &fields(name),
        );
        if result.as_slice() == [id, "BadParam"] {
            let code = if period == Some(100_001) {
                "FACTOR_COMPOSITION_PARAMETER_INTEGER"
            } else {
                "FACTOR_COMPOSITION_PARAMETER_BOUNDS"
            };
            assert_eq!(bound.unwrap_err().to_string(), code, "{id}");
            counts.1 += 1;
            continue;
        }
        let [_, lookback, begin, count, raw]: [&str; 5] = result.try_into().unwrap();
        let [lookback, begin, count, start] =
            [lookback, begin, count, start].map(|v| v.parse::<usize>().unwrap());
        let golden = official(raw, count);
        if id.contains("_missing") {
            counts.3 += count;
        } else {
            counts.2 += count;
        }
        let period = period.unwrap_or(default);
        let asset = bound.unwrap();
        let expr = asset.expr();
        assert_eq!(asset.record()["parameters"]["period"], period);
        assert_eq!(lookback, period - usize::from(name == "adr"));
        assert_eq!(expr.minimum_observations(), lookback + 1);
        let complete = inputs(name, data);
        let len = complete.values().next().unwrap().len();
        let requested = lookback.max(start);
        assert_eq!(count, len.saturating_sub(requested));
        assert_eq!(begin, if count == 0 { 0 } else { requested });
        let anchor = if name == "efi" {
            requested - lookback
        } else {
            0
        };
        let inputs = if anchor > 0 {
            axis(&complete, anchor, len)
        } else {
            complete
        };
        if id.ends_with("_q12_overflow") {
            assert_eq!(golden, [Some(decimal("2e16"))]);
            check_overflow(expr, &inputs, begin - anchor);
            continue;
        }
        let actual = check_modes(expr, &inputs, lookback, id);
        assert!(
            actual[..lookback.min(actual.len())]
                .iter()
                .all(Option::is_none)
        );
        if count == 0 {
            assert!(actual.iter().all(Option::is_none));
            continue;
        }
        let aligned = &actual[begin - anchor..];
        match id {
            "adr_maximum" | "efi_maximum" => {
                assert_eq!(len, lookback + 2);
                assert!(expr.resource_budget().max_state_cells < MAX_CELLS);
                assert!(expr.vector_work(len, 1) < MAX_WINDOW_WORK);
                assert_eq!(aligned, [Some(1.into()), Some(3.into())]);
                assert_eq!(golden[0], Some(1.into()));
                if name == "adr" {
                    assert_eq!(aligned, golden);
                } else {
                    assert!(
                        (golden[1].as_ref().unwrap() - Decimal::from(3)).abs() <= decimal("7e-12")
                    );
                }
                continue;
            }
            "adr_cancellation" | "efi_cancellation" => {
                assert!(raw.ends_with("@0000000000000000"));
                assert_eq!(golden, [Some(0.into())]);
                let value = aligned[0].as_ref().unwrap();
                assert_eq!(*value, decimal("0.333333333333"));
                assert!(value * Decimal::from(3) <= Decimal::from(1));
                continue;
            }
            "adr_large_range_valid_average" | "efi_large_force_valid_ema" => {
                assert_eq!(aligned, [Some(decimal("5e15"))]);
                assert_eq!(aligned, golden);
                let raw = bind(name, Some(Integer(1)), &fields(name)).unwrap();
                check_overflow(raw.expr(), &inputs, usize::from(name == "efi"));
                continue;
            }
            "efi_signed_zero" => {
                assert_eq!(
                    raw.split(',')
                        .map(|v| v.split_once('@').unwrap().1)
                        .collect::<Vec<_>>(),
                    ["8000000000000000", "0000000000000000"]
                );
                assert!(
                    aligned
                        .iter()
                        .all(|value| value.as_ref().unwrap().to_plain_string() == "0.000000000000")
                );
            }
            "adr_missing" => assert_eq!(actual[6], Some(decimal("1.666666666667"))),
            "efi_missing_volume" => assert_eq!(actual[5], Some(decimal("4.5"))),
            "efi_missing_close" => assert_eq!(actual[6], Some(decimal("5.5"))),
            "efi_zero_volume_decay" => assert_eq!(
                aligned,
                [Some(2.into()), Some(1.into()), Some(decimal("0.5"))]
            ),
            "efi_nonzero_start" => assert_eq!(aligned[0], Some(decimal("7.333333333333"))),
            "efi_same_history_full" => assert_eq!(actual[5], Some(decimal("7.833333333333"))),
            _ => {}
        }
        assert_eq!(actual, expected(name, &inputs, period), "{id}");
        let limit = decimal(upper_bound);
        for (offset, (actual, golden)) in aligned.iter().zip(&golden).enumerate() {
            let upstream_missing = id.contains("_missing") && begin + offset >= 3;
            if upstream_missing {
                assert!(golden.is_none(), "{id} offset {offset}");
            } else {
                let error = (actual.as_ref().unwrap() - golden.as_ref().unwrap()).abs();
                assert!(error <= limit, "{id} offset {offset}: {error}");
            }
        }
    }
    assert!(reference.next().is_none());
    assert_eq!(counts, counts_expected);
}

#[test]
fn adr_matches_official_range_averaging() {
    assert_reference("adr", 14, "6e-13", (11, 2, 44, 7));
}

#[test]
fn efi_matches_official_volume_weighted_momentum() {
    assert_reference("efi", 13, "5e-12", (16, 2, 55, 12));
}

#[test]
fn range_and_force_keep_binding_and_resource_limits() {
    for (name, default) in [("adr", 14), ("efi", 13)] {
        let fields = fields(name);
        let implicit = bind(name, None, &fields).unwrap();
        let explicit = bind(name, Some(Integer(default as u64)), &fields).unwrap();
        let changed = bind(name, Some(Integer(3)), &fields).unwrap();
        assert_eq!(implicit.fingerprint(), explicit.fingerprint());
        assert_ne!(implicit.fingerprint(), changed.fingerprint());
        let state = implicit.expr().event_executor().unwrap().capture_state();
        assert!(
            changed
                .expr()
                .event_executor()
                .unwrap()
                .restore_state(state)
                .is_err()
        );
        assert_eq!(
            bind(name, Some(ExactDecimal("1.5".parse().unwrap())), &fields)
                .unwrap_err()
                .to_string(),
            "FACTOR_COMPOSITION_PARAMETER_TYPE"
        );
        assert!(bind(name, None, &fields[..1]).is_err());
        assert!(bind(name, None, &fields[1..]).is_err());
        let oversized: Inputs = fields
            .into_iter()
            .map(|field| (field.to_owned(), vec![None; MAX_CELLS / 2 + 1]))
            .collect();
        let error = "FACTOR_EXPR_RESOURCE_BUDGET";
        assert_eq!(
            changed
                .expr()
                .evaluate_vector(&oversized)
                .unwrap_err()
                .to_string(),
            error
        );
        assert_eq!(
            changed
                .expr()
                .evaluate_panel(&[oversized])
                .unwrap_err()
                .to_string(),
            error
        );
    }
}
