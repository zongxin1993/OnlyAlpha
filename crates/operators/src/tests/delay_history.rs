use std::num::NonZeroUsize;

use crate::algebra::{
    Decimal, Error, Kernel, MAX_COMPOSITION_SCALE, MAX_WINDOW, Operator, Parameters, Stream,
};

fn parameters(period: usize) -> Parameters {
    Parameters {
        period: NonZeroUsize::new(period),
        ..Default::default()
    }
}

#[test]
fn composition_delay_preserves_checkpoint_cells_and_commits_only_on_success() {
    let period = 2;
    let kernel = Kernel::for_composition(Operator::Delay, parameters(period)).unwrap();
    let raw = [
        Some("123456789.12345678901234567891".parse::<Decimal>().unwrap()),
        None,
        Some("2.00".parse().unwrap()),
        Some((-1).into()),
        Some("3.0".parse().unwrap()),
    ];
    let vector = kernel.evaluate(&[raw.to_vec()]).unwrap();
    let expected = [None, None, raw[0].clone(), None, raw[2].clone()];
    assert_eq!(vector, expected);
    assert_eq!(
        vector[2].as_ref().unwrap().as_bigint_and_exponent(),
        raw[0].as_ref().unwrap().as_bigint_and_exponent()
    );

    let mut stream = Stream::new(kernel.clone()).unwrap();
    for (index, cell) in raw.iter().enumerate() {
        // The pre-optimization stream retained the last period + 1 original cells.
        let oldest = index.saturating_sub(period + 1);
        let checkpoint = vec![raw[oldest..index].to_vec()];
        let before = stream.checkpoint();
        assert_eq!(before, checkpoint);
        for (observed, original) in before[0].iter().zip(&checkpoint[0]) {
            assert_eq!(
                observed.as_ref().map(Decimal::as_bigint_and_exponent),
                original.as_ref().map(Decimal::as_bigint_and_exponent)
            );
        }
        let prepared = stream.prepare_step(std::slice::from_ref(cell)).unwrap();
        assert_eq!(prepared.output(), &expected[index]);
        drop(prepared);
        assert_eq!(stream.checkpoint(), before);

        let mut restored = Stream::new(kernel.clone()).unwrap();
        restored.restore(checkpoint).unwrap();
        restored.validate_step_count(index as u64).unwrap();
        if index == 1 {
            assert_eq!(restored.validate_step_count(2), Err(Error::InvalidInputs));
        }
        assert_eq!(
            restored.push(std::slice::from_ref(cell)).unwrap(),
            expected[index]
        );
        assert_eq!(
            stream.push(std::slice::from_ref(cell)).unwrap(),
            expected[index]
        );
        assert_eq!(stream.checkpoint(), restored.checkpoint());
    }

    let checkpoint = stream.checkpoint();
    let invalid = Some(Decimal::new(1.into(), MAX_COMPOSITION_SCALE + 1));
    assert_eq!(
        stream.push(std::slice::from_ref(&invalid)),
        Err(Error::BudgetExceeded)
    );
    assert_eq!(
        stream.restore(vec![vec![invalid]]),
        Err(Error::BudgetExceeded)
    );
    assert_eq!(
        stream.restore(vec![raw.to_vec()]),
        Err(Error::InvalidInputs)
    );
    assert_eq!(stream.restore(vec![]), Err(Error::InvalidInputs));
    assert_eq!(stream.checkpoint(), checkpoint);
    assert_eq!(stream.validate_step_count(2), Err(Error::InvalidInputs));
}

#[test]
fn legacy_delay_keeps_quantization_budget_and_restore_shape() {
    let kernel = Kernel::new(Operator::Delay, parameters(1)).unwrap();
    let input = [
        Some("1.0000000000015".parse().unwrap()),
        None,
        Some(2.into()),
    ];
    let expected = [None, Some("1.000000000002".parse().unwrap()), None];
    assert_eq!(kernel.evaluate(&[input.to_vec()]).unwrap(), expected);
    let mut stream = Stream::new(kernel).unwrap();
    stream.restore(vec![vec![input[0].clone()]]).unwrap();
    stream.validate_step_count(1).unwrap();
    for index in 1..input.len() {
        assert_eq!(
            stream.push(std::slice::from_ref(&input[index])).unwrap(),
            expected[index]
        );
    }
    assert_eq!(stream.checkpoint(), vec![input[1..].to_vec()]);

    let legacy = Kernel::new(Operator::Delay, parameters(MAX_WINDOW)).unwrap();
    let composition = Kernel::for_composition(Operator::Delay, parameters(MAX_WINDOW)).unwrap();
    let rows = 501;
    assert_eq!(legacy.vector_work(rows), rows * (MAX_WINDOW + 1));
    assert_eq!(composition.vector_work(rows), rows * 2);
    assert_eq!(composition.vector_work(usize::MAX), usize::MAX);
    assert_eq!(legacy.work_per_row(), composition.work_per_row());
    let data = [vec![None; rows]];
    assert_eq!(legacy.evaluate(&data), Err(Error::BudgetExceeded));
    assert_eq!(composition.evaluate(&data).unwrap(), data[0]);
}
