use crate::factor_expr::FactorBindingRequest;
use crate::factor_expr::FactorParameter::Integer;
use std::collections::BTreeSet;

use bigdecimal::{BigDecimal as Decimal, RoundingMode};

use crate::factor_expr::{BoundFactorGroup, FactorAsset, FactorGroup};
use crate::talib_case_support::{Cell, Inputs, check_modes, inputs, official, rows};

const GROUP: &str = include_str!("../../../../examples/tb-lib/indicator/aroon.group.json");
const MEMBERS: [(&str, &str); 2] = [
    (
        "aroon_down.json",
        include_str!("../../../../examples/tb-lib/indicator/aroon_down.json"),
    ),
    (
        "aroon_up.json",
        include_str!("../../../../examples/tb-lib/indicator/aroon_up.json"),
    ),
];
const OSC: &str = include_str!("../../../../examples/tb-lib/indicator/aroonosc.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/aroon/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/aroon/outputs.tsv");

fn bind_group(fields: &BTreeSet<String>, period: Option<i32>) -> crate::Result<BoundFactorGroup> {
    let mut request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "aroon");
    if let Some(p) = period {
        request
            .parameters
            .insert("period".into(), Integer(u64::try_from(p).unwrap()));
    }
    FactorGroup::from_json("aroon.group.json", GROUP, &MEMBERS)?.bind_with_dependencies(
        &request,
        &[],
        Some(fields),
    )
}

fn expected(inputs: &Inputs, p: usize) -> [Vec<Cell>; 3] {
    let age = |column: &[Cell], i: usize, maximum| {
        let input = column.get(i.checked_sub(p)?..=i)?;
        let mut best = (0, input[0].as_ref()?);
        for (j, x) in input.iter().enumerate().skip(1) {
            let value = x.as_ref()?;
            if (maximum && value >= best.1) || (!maximum && value <= best.1) {
                best = (j, value);
            }
        }
        Some(p - best.0)
    };
    let score = |numerator: i64| {
        (Decimal::from(100 * numerator) / Decimal::from(p as u64))
            .with_scale_round(12, RoundingMode::HalfEven)
    };
    let mut all = std::array::from_fn(|_| Vec::with_capacity(inputs["high"].len()));
    for i in 0..inputs["high"].len() {
        let up = age(&inputs["high"], i, true);
        let down = age(&inputs["low"], i, false);
        all[0].push(down.map(|age| score((p - age) as i64)));
        all[1].push(up.map(|age| score((p - age) as i64)));
        all[2].push(
            up.zip(down)
                .map(|(up, down)| score(down as i64 - up as i64)),
        );
    }
    all
}

fn check_cases(maximum: bool) {
    assert_eq!(rows(CASES).count(), 8);
    assert_eq!(rows(OUTPUTS).count(), 8);
    let fields = ["high".to_owned(), "low".to_owned()].into_iter().collect();
    let osc = FactorAsset::from_json("aroonosc.json", OSC).unwrap();
    for (case, result) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, p, start, high, low]: [&str; 5] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let [ref_id, ref_p, ref_start, lookback, down, up, osc_values]: [&str; 7] =
            result.split('\t').collect::<Vec<_>>().try_into().unwrap();
        assert_eq!((id, p, start), (ref_id, ref_p, ref_start));
        if (id == "aroon_max_period") != maximum {
            continue;
        }
        let p = p.parse::<i32>().unwrap();
        let param = (p != i32::MIN).then_some(p);
        let group = bind_group(&fields, param);
        let mut request =
            FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", "aroonosc");
        if let Some(p) = param {
            request
                .parameters
                .insert("period".into(), Integer(u64::try_from(p).unwrap()));
        }
        let bound_osc = osc.bind_with_allowed_fields(&request, &[], &fields);
        if lookback == "Err(BadParam)" {
            assert!(group.is_err() && bound_osc.is_err(), "{id}");
            assert_eq!([down, up, osc_values], ["BadParam"; 3]);
            continue;
        }
        let p = param.unwrap_or(14) as usize;
        assert_eq!(lookback, format!("Ok({p})"));
        let start = start.parse::<usize>().unwrap();
        let input = inputs(
            &["high", "low"],
            &format!("{high};{low}"),
            start.saturating_sub(p),
        );
        let expected = expected(&input, p);
        let group = group.unwrap();
        assert_eq!(
            group.members().iter().map(|m| m.name()).collect::<Vec<_>>(),
            ["aroon_down", "aroon_up"],
        );
        let osc = bound_osc.unwrap();
        let expressions = [
            group.members()[0].expr(),
            group.members()[1].expr(),
            osc.expr(),
        ];
        for ((expr, expected), reference) in expressions
            .into_iter()
            .zip(expected)
            .zip([down, up, osc_values])
        {
            assert_eq!(expr.minimum_observations(), p + 1);
            let [begin, count, result]: [&str; 3] =
                reference.split(';').collect::<Vec<_>>().try_into().unwrap();
            let count = count.parse::<usize>().unwrap();
            assert_eq!(count, expected.len().saturating_sub(p));
            assert_eq!(
                begin.parse::<usize>().unwrap(),
                if count == 0 { 0 } else { start.max(p) }
            );
            let reference = official(
                if count == 0 {
                    assert!(result.is_empty());
                    "-"
                } else {
                    result
                },
                count,
            );
            let tolerance: Decimal = "6e-13".parse().unwrap();
            for (i, (wire, d)) in reference.iter().zip(expected.iter().skip(p)).enumerate() {
                if id == "aroon_gaps" && d.is_none() {
                    assert!(wire.is_some(), "{id} {i}");
                } else {
                    assert!(
                        (wire.as_ref().unwrap() - d.as_ref().unwrap()).abs() <= tolerance,
                        "{id} {i}"
                    );
                }
            }
            check_modes(expr, id, &input, &expected, p);
        }
    }
}

#[test]
fn aroon_matches_rightmost_extrema_on_the_official_axes() {
    check_cases(false);
}

#[test]
fn aroon_matches_at_the_maximum_lookback() {
    check_cases(true);
}
