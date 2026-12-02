use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::{BigDecimal as Decimal, RoundingMode};
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};

use crate::factor_expr::{
    BoundFactorAsset, BoundFactorGroup, DagState, FactorAsset, FactorExpr, FactorGroup,
};

const SMA: (&str, &str) = (
    "sma.json",
    include_str!("../../../../examples/tb-lib/indicator/sma.json"),
);
const EMA: (&str, &str) = (
    "ema.json",
    include_str!("../../../../examples/tb-lib/indicator/ema.json"),
);
const DPO: &str = include_str!("../../../../examples/tb-lib/indicator/dpo.json");
const ERI: &str = include_str!("../../../../examples/tb-lib/indicator/eri.group.json");
const ERI_MEMBERS: [(&str, &str); 2] = [
    (
        "eri_bull_power.json",
        include_str!("../../../../examples/tb-lib/indicator/eri_bull_power.json"),
    ),
    (
        "eri_bear_power.json",
        include_str!("../../../../examples/tb-lib/indicator/eri_bear_power.json"),
    ),
];
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/dpo-eri/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/dpo-eri/outputs.tsv");
type Cell = Option<Decimal>;
type Inputs = BTreeMap<String, Vec<Cell>>;

fn request(name: &str, period: Option<FactorParameter>) -> FactorBindingRequest<'_> {
    let mut request = if name == "eri" {
        FactorBindingRequest::group("onlyalpha.talib.indicators", "1", name)
    } else {
        FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", name)
    };
    if let Some(period) = period {
        request.parameters.insert("period".into(), period);
    }
    request
}

fn bind_dpo(
    period: Option<FactorParameter>,
    dependencies: &[(&str, &str)],
    fields: &[&str],
) -> crate::Result<BoundFactorAsset> {
    let dpo = FactorAsset::from_json("dpo.json", DPO)?;
    check_description(dpo.description().unwrap());
    dpo.bind_with_allowed_fields(&request("dpo", period), dependencies, &allowed(fields))
}

fn bind_eri(
    period: Option<FactorParameter>,
    dependencies: &[(&str, &str)],
    fields: &[&str],
) -> crate::Result<BoundFactorGroup> {
    FactorGroup::from_json("eri.group.json", ERI, &ERI_MEMBERS)?.bind_with_dependencies(
        &request("eri", period),
        dependencies,
        Some(&allowed(fields)),
    )
}

fn check_description(text: &str) {
    assert!(text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)));
}

fn allowed(fields: &[&str]) -> BTreeSet<String> {
    fields.iter().map(|field| (*field).to_owned()).collect()
}

fn fields(name: &str) -> &'static [&'static str] {
    if name == "dpo" {
        &["close"]
    } else {
        &["high", "low", "close"]
    }
}

fn bind(name: &str, period: Option<FactorParameter>) -> crate::Result<(usize, Vec<FactorExpr>)> {
    if name == "dpo" {
        let dpo = bind_dpo(period, &[SMA], fields(name))?;
        Ok((
            dpo.record()["parameters"]["period"].as_u64().unwrap() as usize,
            vec![dpo.expr().clone()],
        ))
    } else {
        let eri = bind_eri(period, &[EMA], fields(name))?;
        let members = eri.members();
        assert_eq!(
            members
                .iter()
                .map(|member| member.name())
                .collect::<Vec<_>>(),
            ["eri_bull_power", "eri_bear_power"]
        );
        for (member, field) in members.iter().zip(["high", "low"]) {
            check_description(member.description());
            assert_eq!(member.expr().inputs(), &allowed(&[field, "close"]));
        }
        Ok((
            eri.parameters()["period"] as usize,
            members.iter().map(|member| member.expr().clone()).collect(),
        ))
    }
}

fn fixture_rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

fn inputs(name: &str, text: &str) -> Inputs {
    let columns: Vec<_> = text.split(';').collect();
    assert_eq!(columns.len(), fields(name).len());
    fields(name)
        .iter()
        .zip(columns)
        .map(|(&field, text)| {
            let column = text
                .split(',')
                .flat_map(|token| {
                    let (value, count) = token.split_once('*').unwrap_or((token, "1"));
                    let cell = (value != "NaN" && value != "_").then(|| {
                        let value_decimal: Decimal = value.parse().unwrap();
                        assert_eq!(
                            value_decimal,
                            Decimal::try_from(value.parse::<f64>().unwrap()).unwrap()
                        );
                        value_decimal
                    });
                    std::iter::repeat_n(cell, count.parse().unwrap())
                })
                .collect();
            (field.to_owned(), column)
        })
        .collect()
}

fn read_official(text: &str, count: usize) -> Vec<Cell> {
    if count == 0 {
        assert_eq!(text, "-");
        return Vec::new();
    }
    let column: Vec<_> = text
        .split(',')
        .map(|token| {
            let (text, hex) = token.split_once('@').unwrap();
            let bits = u64::from_str_radix(hex, 16).unwrap();
            if text == "NaN" {
                assert_eq!(bits, f64::NAN.to_bits());
                None
            } else {
                let value = f64::from_bits(bits);
                assert!(value.is_finite());
                assert_eq!(text.parse::<f64>().unwrap().to_bits(), bits);
                Some(Decimal::try_from(value).unwrap())
            }
        })
        .collect();
    assert_eq!(column.len(), count);
    column
}

fn subaxis(inputs: &Inputs, start: usize, end: usize) -> Inputs {
    inputs
        .iter()
        .map(|(key, column)| (key.clone(), column[start..end].to_vec()))
        .collect()
}

fn row(inputs: &Inputs, index: usize) -> BTreeMap<String, Cell> {
    inputs
        .iter()
        .map(|(key, column)| (key.clone(), column[index].clone()))
        .collect()
}

fn check_modes(expr: &FactorExpr, inputs: &Inputs, lookback: usize, id: &str) -> Vec<Cell> {
    let vector = expr.evaluate_vector(inputs).unwrap();
    assert_eq!(vector.len(), inputs["close"].len(), "{id} output axis");
    assert_eq!(
        expr.evaluate_panel(std::slice::from_ref(inputs))
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&vector),
        "{id}"
    );
    let short = vector.len() < 1000;
    let mut live = expr.event_executor().unwrap();
    let mut restored = None;
    for (index, expected) in vector.iter().enumerate() {
        let cut = if short {
            index == 1 || index == vector.len() / 2 || index + 1 == vector.len()
        } else {
            index == lookback
        };
        if cut {
            if short {
                assert_eq!(
                    expr.evaluate_vector(&subaxis(inputs, 0, index)).unwrap(),
                    vector[..index],
                    "{id}"
                );
            }
            let bytes = serde_json::to_vec(&live.capture_state().to_record()).unwrap();
            let state = DagState::from_record(&serde_json::from_slice(&bytes).unwrap()).unwrap();
            let mut resumed = expr.event_executor().unwrap();
            resumed.restore_state(state).unwrap();
            assert_eq!(resumed.step_count(), index as u64);
            restored = Some(resumed);
        }
        let row = row(inputs, index);
        assert_eq!(&live.step(&row).unwrap(), expected, "{id} at {index}");
        if let Some(resumed) = &mut restored {
            assert_eq!(
                &resumed.step(&row).unwrap(),
                expected,
                "{id} restored at {index}"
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
        assert_eq!(live.step(&row(inputs, i)).unwrap(), None);
    }
    let checkpoint = live.capture_state().to_record();
    let mut restored = expr.event_executor().unwrap();
    restored
        .restore_state(DagState::from_record(&checkpoint).unwrap())
        .unwrap();
    for executor in [&mut live, &mut restored] {
        assert_eq!(
            executor.step(&row(inputs, index)).unwrap_err().to_string(),
            error
        );
        assert_eq!(executor.step_count(), index as u64);
        assert_eq!(executor.capture_state().to_record(), checkpoint);
    }
}

fn exact(text: &[&str]) -> Vec<Cell> {
    text.iter()
        .map(|&value| (value != "_").then(|| value.parse().unwrap()))
        .collect()
}

fn dpo_oracle(close: &[Cell], period: usize) -> Vec<Cell> {
    let lag = period / 2 + 1;
    (0..close.len())
        .map(|i| {
            let previous = close.get(i.checked_sub(lag)?)?.as_ref()?;
            let window = close.get((i + 1).checked_sub(period)?..=i)?;
            let sum = window
                .iter()
                .try_fold(Decimal::from(0), |sum, price| Some(sum + price.as_ref()?))?;
            let period = Decimal::from(period as u64);
            Some(((previous * &period - sum) / period).with_scale_round(12, RoundingMode::HalfEven))
        })
        .collect()
}

fn eri_oracle(inputs: &Inputs, period: usize, side: usize) -> Vec<Cell> {
    let range = &inputs[if side == 0 { "high" } else { "low" }];
    let close = &inputs["close"];
    let mut previous: Cell = None;
    let mut length = 0;
    let period_decimal = Decimal::from(period as u64);
    let weight = &period_decimal - Decimal::from(1);
    let divisor = &period_decimal + Decimal::from(1);
    close
        .iter()
        .zip(range)
        .enumerate()
        .map(|(i, (price, extreme))| {
            let Some(price) = price else {
                length = 0;
                previous = None;
                return None;
            };
            length += 1;
            if length < period {
                return None;
            }
            let average = if let Some(prior) = previous.as_ref() {
                (&weight * prior + price * Decimal::from(2)) / &divisor
            } else {
                let sum: Decimal = close[i + 1 - period..=i]
                    .iter()
                    .map(|value| value.as_ref().unwrap())
                    .sum();
                sum / &period_decimal
            };
            let result = extreme
                .as_ref()
                .map(|value| (value - &average).with_scale_round(12, RoundingMode::HalfEven));
            previous = Some(average);
            result
        })
        .collect()
}

fn check_boundary(id: &str, side: usize, actual: &[Cell], official: &[Cell], text: &str) -> bool {
    let (expected, upstream): (&[&str], &[&str]) = match (id, side) {
        ("dpo_maximum", _) => (&["-1", "-3"], &["-1", "-3"]),
        ("eri_maximum", 0) => (&["2", "3"], &["2", "3"]),
        ("eri_maximum", 1) => (&["-2", "-3"], &["-2", "-3"]),
        ("dpo_binary64_rounding", _) => (&["-1"], &["0"]),
        ("eri_binary64_rounding", 0) => (&["1"], &["2"]),
        ("eri_binary64_rounding", 1) => (&["-1"], &["0"]),
        ("eri_unquantized_ema", 0)
        | ("eri_q12_overflow_bear", 0)
        | ("eri_q12_overflow_bull", 1) => (&["0"], &["0"]),
        ("eri_unquantized_ema", 1) => (&["-4"], &["-4"]),
        ("eri_signed_zero", _) => {
            let bits: Vec<_> = text
                .split(',')
                .map(|value| value.split_once('@').unwrap().1)
                .collect();
            assert_eq!(bits, ["8000000000000000", "0000000000000000"]);
            assert!(
                actual
                    .iter()
                    .all(|value| value.as_ref().unwrap().to_plain_string() == "0.000000000000")
            );
            (&["0", "0"], &["0", "0"])
        }
        _ => return false,
    };
    assert_eq!(actual, exact(expected), "{id} member {side}");
    assert_eq!(official, exact(upstream), "{id} member {side}");
    if id.ends_with("_binary64_rounding") {
        assert_eq!(
            (actual[0].as_ref().unwrap() - official[0].as_ref().unwrap()).abs(),
            Decimal::from(1)
        );
    }
    true
}

#[test]
fn dpo_and_eri_match_official_rust_and_independent_decimal_results() {
    let mut references = fixture_rows(OUTPUTS);
    let mut counts = (0, 0, 0, 0);
    for case in fixture_rows(CASES) {
        let [id, name, period, start, data]: [&str; 5] = case.try_into().unwrap();
        let period = (period != "-").then(|| period.parse::<usize>().unwrap());
        let start = start.parse::<usize>().unwrap();
        let bound = bind(name, period.map(|period| Integer(period as u64)));
        let reference = references.next().unwrap();
        assert_eq!(reference[0], id);
        counts.0 += 1;
        if reference.as_slice() == [id, "BadParam"] {
            let code = if period == Some(100_001) {
                "FACTOR_COMPOSITION_PARAMETER_INTEGER"
            } else {
                "FACTOR_COMPOSITION_PARAMETER_BOUNDS"
            };
            assert_eq!(bound.unwrap_err().to_string(), code, "{id}");
            counts.1 += 1;
            continue;
        }
        let [_, lookback, begin, count, text]: [&str; 5] = reference.try_into().unwrap();
        let [lookback, begin, count] =
            [lookback, begin, count].map(|value| value.parse::<usize>().unwrap());
        let (effective, factors) = bound.unwrap();
        assert_eq!(
            effective,
            period.unwrap_or(if name == "dpo" { 20 } else { 13 })
        );
        let expected_lookback = if name == "dpo" {
            (effective - 1).max(effective / 2 + 1)
        } else {
            effective - 1
        };
        assert_eq!(lookback, expected_lookback, "{id}");
        let raw_inputs = inputs(name, data);
        let len = raw_inputs["close"].len();
        let requested = start.max(lookback);
        assert_eq!(count, len.saturating_sub(requested), "{id}");
        assert_eq!(begin, if count == 0 { 0 } else { requested }, "{id}");
        let anchor = if name == "eri" && count > 0 {
            begin - lookback
        } else {
            0
        };
        let axis = subaxis(&raw_inputs, anchor, len);
        let columns: Vec<_> = text.split(';').collect();
        assert_eq!(columns.len(), factors.len());
        for (side, (expr, text)) in factors.iter().zip(columns).enumerate() {
            assert_eq!(expr.minimum_observations(), lookback + 1, "{id}");
            let official = read_official(text, count);
            let gap = id.ends_with("_missing");
            if gap {
                counts.3 += count;
            } else {
                counts.2 += count;
            }
            if matches!(
                (id, side),
                ("dpo_q12_overflow", _)
                    | ("eri_q12_overflow_bull", 0)
                    | ("eri_q12_overflow_bear", 1)
            ) {
                let expected: i64 = if id == "eri_q12_overflow_bear" {
                    -20_000_000_000_000_000
                } else {
                    20_000_000_000_000_000
                };
                assert_eq!(official, [Some(expected.into())]);
                check_overflow(expr, &axis, begin - anchor);
                continue;
            }
            let actual = check_modes(expr, &axis, lookback, id);
            assert!(
                actual[..lookback.min(actual.len())]
                    .iter()
                    .all(Option::is_none),
                "{id}"
            );
            if count == 0 {
                assert!(actual.iter().all(Option::is_none), "{id}");
                continue;
            }
            if id.ends_with("_maximum") {
                assert_eq!((len, begin), (100_001, 99_999));
                assert!(expr.resource_budget().max_state_cells < MAX_CELLS);
                assert!(expr.vector_work(len, 1) < MAX_WINDOW_WORK);
            }
            let aligned = &actual[begin - anchor..];
            if check_boundary(id, side, aligned, &official, text) {
                if id == "eri_unquantized_ema" && side == 0 {
                    let ema = FactorAsset::from_json(EMA.0, EMA.1)
                        .unwrap()
                        .bind_with_allowed_fields(
                            &request("ema", Some(Integer(2))),
                            &[],
                            &allowed(&["close"]),
                        )
                        .unwrap();
                    check_overflow(ema.expr(), &axis, 1);
                }
                continue;
            }
            let expected = if name == "dpo" {
                dpo_oracle(&axis["close"], effective)
            } else {
                eri_oracle(&axis, effective, side)
            };
            assert_eq!(actual, expected, "{id} member {side}");
            match (id, side) {
                ("eri_nonzero_start", 0) => assert_eq!(aligned, exact(&["3", "3", "3"])),
                ("eri_nonzero_start", 1) => assert_eq!(aligned, exact(&["1", "1", "1"])),
                ("eri_same_history_full", 0) => {
                    assert_eq!(actual[4], Some("2.833333333333".parse().unwrap()))
                }
                ("eri_same_history_full", 1) => {
                    assert_eq!(actual[4], Some("0.833333333333".parse().unwrap()))
                }
                ("dpo_missing", _) => assert_eq!(actual[4..8], exact(&["_", "_", "_", "-2"])),
                ("eri_missing", 0) => assert_eq!(actual[7..11], exact(&["_", "_", "_", "2"])),
                ("eri_missing", 1) => assert_eq!(actual[7..11], exact(&["_", "_", "_", "-2"])),
                _ => {}
            }
            let tolerance: Decimal = if name == "dpo" { "6e-13" } else { "2e-12" }
                .parse()
                .unwrap();
            for (idx, (value, reference)) in aligned.iter().zip(&official).enumerate() {
                let index = begin + idx;
                let upstream_gap = match (id, side) {
                    ("dpo_missing", _) => index >= 4,
                    ("eri_missing", 0) => index == 4 || index >= 7,
                    ("eri_missing", 1) => index >= 6,
                    _ => false,
                };
                if upstream_gap {
                    assert!(reference.is_none(), "{id} member {side} at {index}");
                } else {
                    let error = (value.as_ref().unwrap() - reference.as_ref().unwrap()).abs();
                    assert!(error <= tolerance, "{id} member {side} at {index}: {error}");
                }
            }
        }
    }
    assert!(references.next().is_none());
    assert_eq!(counts, (26, 4, 172, 30));
}

#[test]
fn eri_keeps_the_close_ema_through_independent_high_and_low_gaps() {
    let (_, signals) = bind("eri", Some(Integer(3))).unwrap();
    let axis = inputs("eri", "11,13,15,_,19,21;5,7,9,11,_,15;8,10,12,14,16,18");
    for (expr, expected) in signals.iter().zip([
        exact(&["_", "_", "5", "_", "5", "5"]),
        exact(&["_", "_", "-1", "-1", "_", "-1"]),
    ]) {
        assert_eq!(
            check_modes(expr, &axis, 2, "ERI independent gaps"),
            expected
        );
    }
}

#[test]
fn factor_bindings_check_identity_imports_and_authorized_inputs() {
    let dpo = bind_dpo(None, &[SMA], fields("dpo")).unwrap();
    let dpo_default = bind_dpo(Some(Integer(20)), &[SMA], fields("dpo")).unwrap();
    let dpo_changed = bind_dpo(Some(Integer(3)), &[SMA], fields("dpo")).unwrap();
    assert_eq!(dpo.fingerprint(), dpo_default.fingerprint());
    assert_ne!(dpo.fingerprint(), dpo_changed.fingerprint());
    let prior = dpo.expr().event_executor().unwrap().capture_state();
    assert!(
        dpo_changed
            .expr()
            .event_executor()
            .unwrap()
            .restore_state(prior)
            .is_err()
    );
    assert!(bind_dpo(None, &[], fields("dpo")).is_err());
    assert!(bind_dpo(None, &[EMA], fields("dpo")).is_err());
    assert!(bind_dpo(None, &[SMA], &[]).is_err());

    let eri = bind_eri(None, &[EMA], fields("eri")).unwrap();
    let eri_default = bind_eri(Some(Integer(13)), &[EMA], fields("eri")).unwrap();
    let eri_changed = bind_eri(Some(Integer(3)), &[EMA], fields("eri")).unwrap();
    assert_eq!(eri.fingerprint(), eri_default.fingerprint());
    assert_ne!(eri.fingerprint(), eri_changed.fingerprint());
    for (original, changed) in eri.members().iter().zip(eri_changed.members()) {
        let prior = original.expr().event_executor().unwrap().capture_state();
        assert!(
            changed
                .expr()
                .event_executor()
                .unwrap()
                .restore_state(prior)
                .is_err()
        );
    }
    assert!(bind_eri(None, &[], fields("eri")).is_err());
    assert!(bind_eri(None, &[SMA], fields("eri")).is_err());
    for missing in fields("eri") {
        let available: Vec<_> = fields("eri")
            .iter()
            .copied()
            .filter(|field| field != missing)
            .collect();
        assert!(bind_eri(None, &[EMA], &available).is_err());
    }
    for name in ["dpo", "eri"] {
        assert_eq!(
            bind(name, Some(ExactDecimal("2.5".parse().unwrap())))
                .unwrap_err()
                .to_string(),
            "FACTOR_COMPOSITION_PARAMETER_TYPE"
        );
    }
}

#[test]
fn dpo_and_eri_use_existing_vector_admission_limits() {
    for name in ["dpo", "eri"] {
        let (_, factors) = bind(name, Some(Integer(2))).unwrap();
        let oversized: Inputs = fields(name)
            .iter()
            .map(|field| ((*field).to_owned(), vec![None; MAX_CELLS / 2 + 1]))
            .collect();
        for expr in factors {
            assert_eq!(
                expr.evaluate_vector(&oversized).unwrap_err().to_string(),
                "FACTOR_EXPR_RESOURCE_BUDGET"
            );
            assert_eq!(
                expr.evaluate_panel(std::slice::from_ref(&oversized))
                    .unwrap_err()
                    .to_string(),
                "FACTOR_EXPR_RESOURCE_BUDGET"
            );
        }
    }
}
