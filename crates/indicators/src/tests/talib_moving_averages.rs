use std::num::NonZeroUsize;

use crate::{
    ComposedIndicator, Decimal, IndicatorError, MovingAverage, Result, bbands, dema, hma, ma, rma,
    tema, trima, wma, zlema,
};

type Constructor = fn(NonZeroUsize) -> Result<ComposedIndicator>;

const DIRECT: [(MovingAverage, Constructor); 7] = [
    (MovingAverage::Wma, wma),
    (MovingAverage::Trima, trima),
    (MovingAverage::Dema, dema),
    (MovingAverage::Tema, tema),
    (MovingAverage::Hma, hma),
    (MovingAverage::Zlema, zlema),
    (MovingAverage::Rma, rma),
];

fn period(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap()
}

fn values(numbers: &[i32]) -> Vec<Option<Decimal>> {
    numbers
        .iter()
        .map(|&number| Some(Decimal::from(number)))
        .collect()
}

fn assert_vector_and_events(
    indicator: &ComposedIndicator,
    input: &[Option<Decimal>],
    expected: &[Option<Decimal>],
) {
    assert_eq!(
        indicator.evaluate_vector(&[input.to_vec()]).unwrap(),
        [expected.to_vec()]
    );
    let mut event = indicator.event_stream().unwrap();
    for (index, (input, expected)) in input.iter().zip(expected).enumerate() {
        assert_eq!(
            event.step(&[input.clone()]).unwrap(),
            [expected.clone()],
            "index {index}",
        );
    }
}

#[test]
fn distinct_weights_and_seeds_have_hand_derived_first_values() {
    let cases: [(Constructor, usize, &[i32], &str); 8] = [
        (wma, 3, &[1, 2, 4], "2.833333333333"),
        (trima, 3, &[1, 2, 4], "2.25"),
        (trima, 4, &[1, 2, 4, 8], "3.5"),
        (dema, 2, &[1, 4, 2], "2"),
        (tema, 2, &[1, 4, 2, 5], "4.629629629630"),
        (hma, 4, &[1, 2, 4, 8, 16], "14.055555555556"),
        (zlema, 3, &[1, 2, 4, 8], "7"),
        (rma, 3, &[1, 4, 7], "4"),
    ];
    for (build, n, prices, first) in cases {
        let indicator = build(period(n)).unwrap();
        assert_eq!(indicator.minimum_observations(), prices.len());
        let mut expected = vec![None; prices.len()];
        *expected.last_mut().unwrap() = Some(first.parse().unwrap());
        assert_vector_and_events(&indicator, &values(prices), &expected);
    }
    assert_vector_and_events(
        &rma(period(3)).unwrap(),
        &values(&[1, 4, 7, 10]),
        &[None, None, Some(4.into()), Some(6.into())],
    );
}

#[test]
fn large_windows_reach_the_first_valid_value_in_both_modes() {
    let n = 10_000;
    let first_observations = [10_000, 10_000, 19_999, 29_998, 10_099, 14_999, 10_000];
    for ((average, build), first) in DIRECT.into_iter().zip(first_observations) {
        let indicator = build(period(n)).unwrap();
        assert_eq!(indicator.minimum_observations(), first, "{average:?}");
        let input = vec![Some(Decimal::from(1)); first + 1];
        let mut expected = vec![None; first + 1];
        expected[first - 1..].fill(Some(Decimal::from(1)));
        assert_vector_and_events(&indicator, &input, &expected);
    }
}

#[test]
fn maximum_period_preserves_event_admission_when_the_batch_exceeds_memory() {
    for (average, build) in DIRECT {
        assert!(build(period(100_000)).is_ok(), "{average:?}");
        assert!(matches!(
            build(period(100_001)),
            Err(IndicatorError::BudgetExceeded)
        ));
    }
    for code in 0..16 {
        let average = MovingAverage::try_from(code).unwrap();
        assert!(ma(period(100_000), average).is_ok(), "{average:?}");
        assert!(matches!(
            ma(period(100_001), average),
            Err(IndicatorError::BudgetExceeded)
        ));
    }
    for (build, first) in [(dema as Constructor, 199_999), (tema, 299_998)] {
        let indicator = build(period(100_000)).unwrap();
        assert_eq!(indicator.minimum_observations(), first);
        assert_eq!(
            indicator.evaluate_vector(&[vec![None; first]]),
            Err(IndicatorError::BudgetExceeded),
        );
        let mut live = indicator.event_stream().unwrap();
        assert_eq!(live.step(&[Some(1.into())]).unwrap(), [None]);
        let mut restored = indicator.event_stream().unwrap();
        restored.restore_state(live.capture_state()).unwrap();
        assert_eq!(restored.step(&[Some(2.into())]).unwrap(), [None]);
    }
}

#[test]
fn ma_and_bbands_use_the_same_average_on_aligned_rows() {
    let part = values(&[
        10, 28, 17, 35, 24, 42, 31, 13, 31, 20, 38, 27, 16, 34, 16, 34, 23, 41, 30, 19, 37, 19, 37,
        26, 15, 33, 22, 40, 22, 11, 29, 18, 36, 25, 43, 25, 14, 32, 21, 39, 28, 17,
    ]);
    let input = [part
        .iter()
        .cloned()
        .chain([None])
        .chain(part.iter().cloned())
        .collect()];
    let n = period(3);
    for (average, build) in DIRECT {
        let direct = build(n).unwrap();
        let selected = ma(n, average).unwrap();
        assert_eq!(
            direct.evaluate_vector(&input),
            selected.evaluate_vector(&input),
            "{average:?}"
        );
    }
    for code in 0..16 {
        let average = MovingAverage::try_from(code).unwrap();
        let selected = ma(n, average).unwrap().evaluate_vector(&input).unwrap();
        let bands = bbands(n, 2.into(), 3.into(), average)
            .unwrap()
            .evaluate_vector(&input)
            .unwrap();
        let mut compared = 0;
        for (row, (average_value, middle)) in selected[0].iter().zip(&bands[1]).enumerate() {
            if middle.is_some() {
                assert_eq!(middle, average_value, "{average:?} row {row}");
                compared += 1;
            }
        }
        assert!(compared > 0, "{average:?}");
    }
}

#[test]
fn identity_passes_the_original_decimal_to_q12() {
    let half_plus: Decimal = "1.0000000000005000000000000001".parse().unwrap();
    let expected = Some("1.000000000001".parse().unwrap());
    for (_, build) in DIRECT {
        assert_vector_and_events(
            &build(period(1)).unwrap(),
            &[Some(half_plus.clone()), None],
            &[expected.clone(), None],
        );
    }
    for code in 0..16 {
        let average = MovingAverage::try_from(code).unwrap();
        let ma = ma(period(1), average).unwrap();
        assert_eq!(ma.minimum_observations(), 1);
        assert_vector_and_events(
            &ma,
            &[Some(half_plus.clone()), None],
            &[expected.clone(), None],
        );
    }
    let input = vec![Some(half_plus); 2];
    let ma = ma(period(2), MovingAverage::Disabled).unwrap();
    assert_vector_and_events(&ma, &input, &[expected.clone(), expected]);
    let bands = bbands(period(2), 2.into(), 3.into(), MovingAverage::Disabled)
        .unwrap()
        .evaluate_vector(&[input])
        .unwrap();
    assert_eq!(bands[1], [None, Some(1.into())]);
}

#[test]
fn large_intermediate_terms_can_cancel_to_a_representable_average() {
    // DEMA forms twice the first EMA, which would overflow a q12 output
    // before it can cancel against the second EMA.
    let price = Some("9000000000000000".parse::<Decimal>().unwrap());
    assert_vector_and_events(
        &dema(period(2)).unwrap(),
        &[price.clone(), price.clone(), price.clone(), price.clone()],
        &[None, None, price.clone(), price],
    );
}

#[test]
fn checkpoints_bind_effective_averages() {
    use MovingAverage::*;
    for (first, second) in [
        ((2, Disabled), (100_000, Disabled)),
        ((2, Mama), (35, Mama)),
        ((3, Default), (3, Sma)),
    ] {
        let a = ma(period(first.0), first.1).unwrap();
        let b = ma(period(second.0), second.1).unwrap();
        let mut live = a.event_stream().unwrap();
        for number in 1..=34 {
            live.step(&[Some(number.into())]).unwrap();
        }
        let mut restored = b.event_stream().unwrap();
        restored.restore_state(live.capture_state()).unwrap();
        for input in [Some(50.into()), None, Some(2.into())] {
            assert_eq!(
                restored.step(&[input.clone()]).unwrap(),
                live.step(&[input]).unwrap(),
            );
        }
    }
    let mut a = wma(period(2)).unwrap().event_stream().unwrap();
    a.step(&[Some(1.into())]).unwrap();
    let mut b = wma(period(3)).unwrap().event_stream().unwrap();
    let original = b.capture_state();
    assert_eq!(
        b.restore_state(a.capture_state()),
        Err(IndicatorError::InvalidInputs)
    );
    assert_eq!(b.capture_state(), original);
}

#[test]
fn invalid_rows_and_unrepresentable_results_leave_event_state_unchanged() {
    let indicator = wma(period(2)).unwrap();
    let too_precise = Some("1e-1025".parse().unwrap());
    let overflow = Some("3e16".parse().unwrap());
    assert_eq!(
        indicator.evaluate_vector(&[]),
        Err(IndicatorError::InvalidInputs)
    );
    assert_eq!(
        indicator.evaluate_vector(&[vec![too_precise.clone()]]),
        Err(IndicatorError::BudgetExceeded),
    );
    assert_eq!(
        indicator.evaluate_vector(&[vec![Some(0.into()), overflow.clone()]]),
        Err(IndicatorError::NumericFailure),
    );
    let mut live = indicator.event_stream().unwrap();
    assert_eq!(live.step(&[Some(0.into())]).unwrap(), [None]);
    let original = live.capture_state();
    assert_eq!(live.step(&[]), Err(IndicatorError::InvalidInputs));
    assert_eq!(
        live.step(&[too_precise]),
        Err(IndicatorError::BudgetExceeded)
    );
    assert_eq!(live.step(&[overflow]), Err(IndicatorError::NumericFailure));
    assert_eq!(live.capture_state(), original);
    assert_eq!(live.step(&[Some(3.into())]).unwrap(), [Some(2.into())]);
}
