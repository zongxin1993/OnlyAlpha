use std::num::NonZeroUsize;

use super::Error;
use crate::{MovingAverage, bbands, macd, wma};

#[test]
fn restore_rejects_truncation_step_tampering_and_mixed_operator_states() {
    let period = |n| NonZeroUsize::new(n).unwrap();
    let indicator = macd(period(2), period(3), period(1)).unwrap();
    let mut continuous = indicator.event_stream().unwrap();
    let mut interrupted = indicator.event_stream().unwrap();
    for value in [Some(10.into()), Some(20.into()), Some(13.into())] {
        continuous.step(&[value]).unwrap();
    }
    for value in [Some(10.into()), Some(20.into()), None] {
        interrupted.step(&[value]).unwrap();
    }
    let checkpoint = continuous.capture_state();
    let gap_checkpoint = interrupted.capture_state();
    let mut truncated = checkpoint.clone();
    truncated.operator_states[0][0].pop();
    let mut wrong_step = checkpoint.clone();
    wrong_step.step_count += 1;
    let mut mixed = checkpoint.clone();
    mixed.operator_states[0] = gap_checkpoint.operator_states[0].clone();
    assert_ne!(mixed.operator_states, checkpoint.operator_states);

    for invalid in [truncated, wrong_step, mixed] {
        assert_eq!(
            interrupted.restore_state(invalid),
            Err(Error::InvalidInputs)
        );
        assert_eq!(interrupted.capture_state(), gap_checkpoint);
    }
    interrupted.restore_state(checkpoint).unwrap();
    assert_eq!(
        interrupted.step(&[Some(10.into())]).unwrap(),
        continuous.step(&[Some(10.into())]).unwrap()
    );
}

#[test]
fn moving_average_rejects_a_truncated_window_without_losing_its_state() {
    let indicator = wma(NonZeroUsize::new(2).unwrap()).unwrap();
    let mut stream = indicator.event_stream().unwrap();
    assert_eq!(stream.step(&[Some(1.into())]).unwrap(), [None]);
    let checkpoint = stream.capture_state();
    let mut truncated = checkpoint.clone();
    truncated.operator_states[0][0].pop();
    assert_eq!(stream.restore_state(truncated), Err(Error::InvalidInputs));
    assert_eq!(stream.capture_state(), checkpoint);
    assert_eq!(stream.step(&[Some(4.into())]).unwrap(), [Some(3.into())]);
}

#[test]
fn failed_late_operator_does_not_advance_any_node() {
    let indicator = bbands(
        NonZeroUsize::new(2).unwrap(),
        "1e17".parse().unwrap(),
        0.into(),
        MovingAverage::Sma,
    )
    .unwrap();
    let mut stream = indicator.event_stream().unwrap();
    assert_eq!(stream.step(&[Some(0.into())]).unwrap(), vec![None; 3]);
    let checkpoint = stream.capture_state();

    assert_eq!(stream.step(&[]), Err(Error::InvalidInputs));
    assert_eq!(stream.step(&[Some(2.into())]), Err(Error::NumericFailure));
    assert_eq!(stream.capture_state(), checkpoint);
    assert_eq!(
        stream.step(&[Some(0.into())]).unwrap(),
        vec![Some(0.into()); 3]
    );
}
