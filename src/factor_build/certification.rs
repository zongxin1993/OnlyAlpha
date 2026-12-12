use std::collections::BTreeMap;

use onlyalpha_calculation::factor_expr::{DagState, FactorExpr};
use onlyalpha_json::{Value, json};
use onlyalpha_operators::algebra::Decimal;

use super::BuildError;

const INPUT: &str = "3 6 13 15 _ 9 3 0 6 12 24 6";
const ALTERNATE_INPUT: &str = "27 30 37 39 _ 33 27 24 30 36 48 30";
const PREFIXES: [usize; 3] = [2, 5, 9];
const CHECKPOINTS: [usize; 2] = [3, 8];

// Independent golden values for the deliberately bounded single-series corpus.
// The gap invalidates windows that include it. The 3-period case also checks
// the 12-place normalization of a nonterminating decimal.
struct Golden {
    output: &'static str,
    alternate_output: &'static str,
    minimum_observations: usize,
}

const IDENTITY: Golden = Golden {
    output: INPUT,
    alternate_output: ALTERNATE_INPUT,
    minimum_observations: 1,
};
const MEAN_2: Golden = Golden {
    output: "_ 4.5 9.5 14 _ _ 6 1.5 3 9 18 15",
    alternate_output: "_ 28.5 33.5 38 _ _ 30 25.5 27 33 42 39",
    minimum_observations: 2,
};
const MEAN_3: Golden = Golden {
    output: "_ _ 7.333333333333 11.333333333333 _ _ _ 4 3 6 14 14",
    alternate_output: "_ _ 31.333333333333 35.333333333333 _ _ _ 28 27 30 38 38",
    minimum_observations: 3,
};
const MEAN_4: Golden = Golden {
    output: "_ _ _ 9.25 _ _ _ _ 4.5 5.25 10.5 12",
    alternate_output: "_ _ _ 33.25 _ _ _ _ 28.5 29.25 34.5 36",
    minimum_observations: 4,
};
const DISTANCE_3: Golden = Golden {
    output: "_ _ -5.666666666667 -3.666666666667 _ _ _ 4 -3 -6 -10 8",
    alternate_output: "_ _ -5.666666666667 -3.666666666667 _ _ _ 4 -3 -6 -10 8",
    minimum_observations: 3,
};

pub(super) struct CaseSuite {
    formula: String,
    golden: &'static Golden,
}

impl CaseSuite {
    pub(super) fn for_expression(expr: &FactorExpr) -> Result<Self, BuildError> {
        let golden = match expr.canonical() {
            "$close" => &IDENTITY,
            "exact_rolling_mean($close, 2)" | "Mean($close, 2)" => &MEAN_2,
            "exact_rolling_mean($close, 3)" | "Mean($close, 3)" => &MEAN_3,
            "exact_rolling_mean($close, 4)" | "Mean($close, 4)" => &MEAN_4,
            "Sub(exact_rolling_mean($close, 3), $close)" | "Sub(Mean($close, 3), $close)" => {
                &DISTANCE_3
            }
            _ => return Err(BuildError::UnsupportedCertification),
        };
        if expr.has_cross_section()
            || expr.inputs().len() != 1
            || !expr.inputs().contains("close")
            || expr.minimum_observations() != golden.minimum_observations
            || expr.vector_work(12, 1) > 1024
        {
            return Err(BuildError::UnsupportedCertification);
        }
        Ok(Self {
            formula: expr.canonical().to_owned(),
            golden,
        })
    }

    pub(super) fn record(&self) -> Value {
        json!({
            "contract": "ONLYALPHA_FACTOR_GOLDEN_CASES_V1",
            "formula": self.formula,
            "field": "close",
            "primary": { "input": INPUT, "golden": self.golden.output },
            "independent": { "input": ALTERNATE_INPUT, "golden": self.golden.alternate_output },
            "minimum_observations": self.golden.minimum_observations,
            "checks": ["GOLDEN", "VECTOR_EVENT_EQUIVALENCE", "PREFIX", "NULL_AND_WARMUP", "CHECKPOINT", "INDEPENDENT_INSTANCES"],
            "prefix_forks": PREFIXES,
            "checkpoint_splits": CHECKPOINTS,
        })
    }

    pub(super) fn certify(&self, expr: &FactorExpr) -> Result<(), BuildError> {
        let input = cells(INPUT)?;
        let alternate = cells(ALTERNATE_INPUT)?;
        let golden = cells(self.golden.output)?;
        let alternate_golden = cells(self.golden.alternate_output)?;
        let vector = evaluate(expr, &input)?;
        let alternate_vector = evaluate(expr, &alternate)?;
        require(vector == golden && alternate_vector == alternate_golden)?;

        let mut primary = calculate(expr.event_executor())?;
        let mut independent = calculate(expr.event_executor())?;
        for (index, (left, right)) in input.iter().zip(&alternate).enumerate() {
            require(calculate(primary.step(&row(left)))? == vector[index])?;
            require(calculate(independent.step(&row(right)))? == alternate_vector[index])?;
        }
        require(primary.step_count() == input.len() as u64)?;
        require(independent.step_count() == alternate.len() as u64)?;

        for split in PREFIXES {
            let fork = [input[..split].to_vec(), alternate[split..].to_vec()].concat();
            require(evaluate(expr, &input[..split])? == golden[..split])?;
            let fork_vector = evaluate(expr, &fork)?;
            require(fork_vector[..split] == golden[..split])?;
            let mut instance = calculate(expr.event_executor())?;
            for (value, expected) in fork.iter().zip(fork_vector) {
                require(calculate(instance.step(&row(value)))? == expected)?;
            }
        }

        for split in CHECKPOINTS {
            let mut source = calculate(expr.event_executor())?;
            for value in &input[..split] {
                calculate(source.step(&row(value)))?;
            }
            let mut restored = calculate(expr.event_executor())?;
            let checkpoint = source.capture_state().to_record();
            calculate(restored.restore_state(calculate(DagState::from_record(&checkpoint))?))?;
            require(restored.step_count() == split as u64)?;
            for (value, expected) in input[split..].iter().zip(&golden[split..]) {
                require(calculate(restored.step(&row(value)))?.as_ref() == expected.as_ref())?;
            }
        }
        Ok(())
    }
}

fn cells(values: &str) -> Result<Vec<Option<Decimal>>, BuildError> {
    values
        .split_whitespace()
        .map(|cell| {
            if cell == "_" {
                return Ok(None);
            }
            cell.parse().map(Some).map_err(|_| BuildError::Corrupt)
        })
        .collect()
}

fn evaluate(
    expr: &FactorExpr,
    input: &[Option<Decimal>],
) -> Result<Vec<Option<Decimal>>, BuildError> {
    calculate(expr.evaluate_vector(&BTreeMap::from([("close".to_owned(), input.to_vec())])))
}

fn row(value: &Option<Decimal>) -> BTreeMap<String, Option<Decimal>> {
    BTreeMap::from([("close".to_owned(), value.clone())])
}

fn calculate<T>(result: onlyalpha_calculation::Result<T>) -> Result<T, BuildError> {
    result.map_err(|_| BuildError::CertificationFailed)
}

fn require(condition: bool) -> Result<(), BuildError> {
    if !condition {
        return Err(BuildError::CertificationFailed);
    }
    Ok(())
}
