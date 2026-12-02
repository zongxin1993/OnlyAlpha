use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::{BigDecimal as Decimal, RoundingMode};
use serde_json::{Value, json};

use crate::factor_expr::{BoundFactorAsset, DagState, FactorAsset, FactorExpr};

const ATR: &str = include_str!("../../../../examples/tb-lib/indicator/atr.json");
const TRANGE: &str = include_str!("../../../../examples/tb-lib/indicator/trange.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/atr/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/atr/outputs.tsv");
const FIELDS: [&str; 3] = ["high", "low", "close"];

type Column = Vec<Option<Decimal>>;
type Inputs = BTreeMap<String, Column>;

fn bind(period: Option<FactorParameter>, dependency: &str) -> crate::Result<BoundFactorAsset> {
    let mut request = FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", "atr");
    if let Some(period) = period {
        request.parameters.insert("period".into(), period);
    }
    let allowed = BTreeSet::from(FIELDS.map(str::to_owned));
    FactorAsset::from_json("atr.json", ATR)?.bind_with_allowed_fields(
        &request,
        &[("trange.json", dependency)],
        &allowed,
    )
}

fn fixture_rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

fn columns(text: &str) -> Inputs {
    let columns: [&str; 3] = text.split(';').collect::<Vec<_>>().try_into().unwrap();
    FIELDS
        .into_iter()
        .zip(columns)
        .map(|(field, cells)| {
            let column = cells
                .split(',')
                .flat_map(|cell| {
                    let (value, repeat) = cell.split_once('*').unwrap_or((cell, "1"));
                    let value = (value != "_").then(|| value.parse().unwrap());
                    std::iter::repeat_n(value, repeat.parse().unwrap())
                })
                .collect();
            (field.to_owned(), column)
        })
        .collect()
}

fn event_at(inputs: &Inputs, index: usize) -> BTreeMap<String, Option<Decimal>> {
    inputs
        .iter()
        .map(|(name, values)| (name.clone(), values[index].clone()))
        .collect()
}

fn check_modes(expr: &FactorExpr, inputs: Inputs, cuts: &[usize], label: &str) -> Column {
    let vector = expr.evaluate_vector(&inputs).unwrap();
    assert_eq!(vector.len(), inputs["close"].len(), "{label}");
    let panel = expr.evaluate_panel(std::slice::from_ref(&inputs)).unwrap();
    assert_eq!(panel.as_slice(), std::slice::from_ref(&vector), "{label}");
    let mut live = expr.event_executor().unwrap();
    let mut restored = None;
    for (index, expected) in vector.iter().enumerate() {
        if cuts.contains(&index) {
            let bytes = serde_json::to_vec(&live.capture_state().to_record()).unwrap();
            let state = DagState::from_record(&serde_json::from_slice(&bytes).unwrap()).unwrap();
            let mut resumed = expr.event_executor().unwrap();
            resumed.restore_state(state).unwrap();
            assert_eq!(resumed.step_count(), index as u64, "{label}");
            restored = Some(resumed);
        }
        let event = event_at(&inputs, index);
        assert_eq!(&live.step(&event).unwrap(), expected, "{label} row {index}");
        if let Some(resumed) = &mut restored {
            assert_eq!(
                &resumed.step(&event).unwrap(),
                expected,
                "{label} restored row {index}"
            );
        }
    }
    vector
}

fn official_value(token: &str) -> Decimal {
    let (text, raw_bits) = token.split_once('@').unwrap();
    let bits = u64::from_str_radix(raw_bits, 16).unwrap();
    assert_eq!(text.parse::<f64>().unwrap().to_bits(), bits);
    Decimal::try_from(f64::from_bits(bits))
        .unwrap()
        .with_scale_round(12, RoundingMode::HalfEven)
}

#[test]
fn atr_matches_official_rust_including_the_maximum_period() {
    let mut references = fixture_rows(OUTPUTS);
    let mut counts = (0, 0, 0);
    for case in fixture_rows(CASES) {
        let [id, function, period, start, prices] = <[&str; 5]>::try_from(case).unwrap();
        assert_eq!((function, start), ("atr", "0"));
        let period = (period != "-").then(|| period.parse::<usize>().unwrap());
        let reference = references.next().unwrap();
        assert_eq!(reference[0], id);
        let factor = bind(period.map(|period| Integer(period as u64)), TRANGE);
        counts.0 += 1;
        if reference.as_slice() == [id, "BadParam"] {
            let error = factor.unwrap_err().to_string();
            assert!(matches!(
                error.as_str(),
                "FACTOR_COMPOSITION_PARAMETER_BOUNDS" | "FACTOR_COMPOSITION_PARAMETER_INTEGER"
            ));
            counts.1 += 1;
            continue;
        }
        let [_, lookback, begin, count, values] = <[&str; 5]>::try_from(reference).unwrap();
        let [lookback, begin, count] =
            [lookback, begin, count].map(|field| field.parse::<usize>().unwrap());
        let factor = factor.unwrap();
        let period = period.unwrap_or(14);
        assert_eq!(lookback, period, "{id}");
        assert_eq!(factor.record()["parameters"]["period"], period, "{id}");
        let expr = factor.expr();
        assert_eq!(expr.minimum_observations(), lookback + 1, "{id}");
        let inputs = columns(prices);
        let len = inputs["close"].len();
        assert_eq!(count, len.saturating_sub(lookback), "{id}");
        let cuts = [lookback.saturating_sub(1)];
        let actual = check_modes(expr, inputs, &cuts, id);
        assert!(
            actual[..lookback.min(len)].iter().all(Option::is_none),
            "{id}"
        );
        if count == 0 {
            assert_eq!((begin, values), (0, "-"), "{id}");
            continue;
        }
        assert_eq!(begin, lookback, "{id}");
        let expected: Column = values
            .split(',')
            .map(|value| Some(official_value(value)))
            .collect();
        assert_eq!(expected.len(), count, "{id}");
        assert_eq!(actual[begin..], expected, "{id}");
        if id == "atr_maximum_period" {
            assert_eq!(len, 100_002);
            assert_eq!(
                actual[100_000..],
                [Some(1.into()), Some("1.00001".parse().unwrap())]
            );
        }
        if id == "atr_unquantized_trange" {
            // Rounding each TRANGE early would average 0 and 1e-12
            // to a half-even tie that rounds to zero.
            assert_eq!(actual[2], Some("1e-12".parse().unwrap()));
        }
        counts.2 += count;
    }
    assert!(references.next().is_none());
    assert_eq!(counts, (8, 2, 16));
}

#[test]
fn atr_reseeds_after_a_true_range_gap() {
    let factor = bind(Some(Integer(2)), TRANGE).unwrap();
    let inputs = columns("2*3,_,2*3;1*7;1*7");
    let expected = [
        None,
        None,
        Some(1.into()),
        None,
        None,
        Some(1.into()),
        Some(1.into()),
    ];
    assert_eq!(
        check_modes(factor.expr(), inputs, &[1, 3, 5], "TRANGE gap"),
        expected
    );
}

#[test]
fn atr_freezes_the_effective_period_and_import_source() {
    let defaults = bind(None, TRANGE).unwrap();
    assert_eq!(
        defaults.fingerprint(),
        bind(Some(Integer(14)), TRANGE).unwrap().fingerprint()
    );
    assert_ne!(
        defaults.fingerprint(),
        bind(Some(Integer(2)), TRANGE).unwrap().fingerprint()
    );
    let dependency_hash = defaults.record()["imports"]["trange"].as_str().unwrap();
    assert_eq!(dependency_hash.len(), 64);
    let mut dependency: Value = serde_json::from_str(TRANGE).unwrap();
    dependency["expression"] = json!("$high - $low");
    let changed = bind(None, &dependency.to_string()).unwrap();
    assert_ne!(defaults.fingerprint(), changed.fingerprint());
    assert_ne!(defaults.record()["imports"], changed.record()["imports"]);
    assert!(bind(Some(ExactDecimal("14".parse().unwrap())), TRANGE).is_err());
}
