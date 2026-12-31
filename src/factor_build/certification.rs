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

enum CasePlan {
    Fixed(&'static Golden),
    Step,
    Price(PriceSignal),
}

#[derive(Clone, Copy)]
enum PriceSignal {
    Ema,
    Deviation,
    Momentum,
    Roc,
}

impl PriceSignal {
    fn select(expr: &FactorExpr) -> Option<Self> {
        let n = expr.minimum_observations();
        let lag = n.checked_sub(1)?;
        let formula = expr.canonical();
        if formula == format!("SeededEMA($close, {n}, $close)") {
            Some(Self::Ema)
        } else if n > 1 && formula == format!("Sub($close, exact_rolling_mean($close, {n}))") {
            Some(Self::Deviation)
        } else if lag > 0 && formula == format!("Sub($close, Ref($close, {lag}))") {
            Some(Self::Momentum)
        } else if lag > 0 && formula == format!("lagged_percent_change($close, 0, {lag})") {
            Some(Self::Roc)
        } else {
            None
        }
    }

    // 从阶跃的整值解推导预期，不调用被测算子。两组输入分别验证实例隔离和缺口后重启。
    fn series(self, n: usize, base: usize) -> (String, String) {
        let repeat = |price: usize, count| format!("{price} ").repeat(count);
        let warmup = "_ ".repeat(n - 1);
        match self {
            Self::Ema => {
                // 前 n 项均值为 base+1。与前值差 n+1 或 2(n+1) 时分别上移 2 和 4。
                let b = base + 6;
                (
                    format!(
                        "{} {}{} _ {}{}",
                        base + n,
                        repeat(base, n - 1),
                        base + n + 2,
                        repeat(b, n),
                        b + 2 * (n + 1)
                    ),
                    format!("{warmup}{} {} _ {warmup}{b} {}", base + 1, base + 3, b + 4),
                )
            }
            Self::Deviation => {
                // 一根高出 n 的柱令均值增加 1，回落当根仍在窗口内。缺口后改成向下阶跃。
                let b = base + n;
                (
                    format!(
                        "{}{} {b} _ {}{base}",
                        repeat(b, n - 1),
                        b + n,
                        repeat(b, n - 1)
                    ),
                    format!("{warmup}{} -1 _ {warmup}-{}", n - 1, n - 1),
                )
            }
            Self::Momentum | Self::Roc => {
                // 滞后 n-1 根，分母为零的 ROC 使用声明中的 0。其后分别下跌一半、上涨两倍。
                let p = n - 1;
                let (first, second, last) = if matches!(self, Self::Roc) {
                    (0, 50, 200)
                } else {
                    (base, base / 2, base * 2)
                };
                // ROC 遇缺口重新预热，Ref 只在滞后位置缺失时为空。
                let restart = if matches!(self, Self::Momentum) && p > 1 {
                    format!("{}{} _ ", repeat(0, p - 2), base / 2)
                } else {
                    warmup.clone()
                };
                (
                    format!(
                        "0 {}{} _ {}{}",
                        repeat(base, p),
                        base / 2,
                        repeat(base, p),
                        3 * base
                    ),
                    format!("{warmup}{first} -{second} _ {restart}{last}"),
                )
            }
        }
    }
}

pub(super) struct CaseSuite {
    formula: String,
    primary: (String, String),
    alternate: (String, String),
    minimum: usize,
    prefixes: [usize; 3],
    checkpoints: [usize; 2],
}

impl CaseSuite {
    // 预检和构建按同一份绑定图选择用例。仅在实际构建时按周期展开阶跃序列。
    fn plan(expr: &FactorExpr) -> Option<CasePlan> {
        let n = expr.minimum_observations();
        if let Some(signal) = PriceSignal::select(expr) {
            return (!expr.has_cross_section()
                && expr.inputs().len() == 1
                && expr.inputs().contains("close")
                && expr.vector_work(2 * n + 3, 1)
                    <= onlyalpha_operators::algebra::MAX_WINDOW_WORK)
                .then_some(CasePlan::Price(signal));
        }
        if n > 4 && super::is_close_mean(expr) {
            return (n <= onlyalpha_operators::algebra::MAX_WINDOW
                && expr.vector_work(2 * n + 2, 1)
                    <= onlyalpha_operators::algebra::MAX_WINDOW_WORK)
                .then_some(CasePlan::Step);
        }
        let golden = match expr.canonical() {
            "$close" => &IDENTITY,
            "exact_rolling_mean($close, 2)" | "Mean($close, 2)" => &MEAN_2,
            "exact_rolling_mean($close, 3)" | "Mean($close, 3)" => &MEAN_3,
            "exact_rolling_mean($close, 4)" | "Mean($close, 4)" => &MEAN_4,
            "Sub(exact_rolling_mean($close, 3), $close)" | "Sub(Mean($close, 3), $close)" => {
                &DISTANCE_3
            }
            _ => return None,
        };
        (!expr.has_cross_section()
            && expr.inputs().len() == 1
            && expr.inputs().contains("close")
            && n == golden.minimum_observations
            && expr.vector_work(12, 1) <= 1024)
            .then_some(CasePlan::Fixed(golden))
    }

    pub(super) fn supports(expr: &FactorExpr) -> bool {
        Self::plan(expr).is_some()
    }

    pub(super) fn for_expression(expr: &FactorExpr) -> Result<Self, BuildError> {
        let plan = Self::plan(expr).ok_or(BuildError::UnsupportedCertification)?;
        if let CasePlan::Price(signal) = plan {
            let n = expr.minimum_observations();
            return Ok(Self {
                formula: expr.canonical().to_owned(),
                primary: signal.series(n, 10),
                alternate: signal.series(n, 48),
                minimum: n,
                prefixes: [1, n + 1, n + 2],
                checkpoints: [n, n + 2],
            });
        }
        // 独立构造阶跃与缺口。首项比基线多 n，首个完整均值必为基线 + 1，
        // 下一步异常值滚出，缺口后的第 n 根才重新得到新基线。
        let CasePlan::Fixed(golden) = plan else {
            let n = expr.minimum_observations();
            let series = |base: usize| {
                let input = format!(
                    "{} {}_ {}",
                    base + n,
                    format!("{base} ").repeat(n),
                    format!("{} ", base + 6).repeat(n)
                );
                let expected = format!(
                    "{}{} {} {}{}",
                    "_ ".repeat(n - 1),
                    base + 1,
                    base,
                    "_ ".repeat(n),
                    base + 6
                );
                (input.trim_end().to_owned(), expected)
            };
            return Ok(Self {
                formula: expr.canonical().to_owned(),
                primary: series(3),
                alternate: series(27),
                minimum: n,
                prefixes: [n - 1, n + 1, n + 2],
                checkpoints: [n - 1, n + 2],
            });
        };
        Ok(Self {
            formula: expr.canonical().to_owned(),
            primary: (INPUT.into(), golden.output.into()),
            alternate: (ALTERNATE_INPUT.into(), golden.alternate_output.into()),
            minimum: golden.minimum_observations,
            prefixes: PREFIXES,
            checkpoints: CHECKPOINTS,
        })
    }

    pub(super) fn record(&self) -> Value {
        json!({
            "contract": "ONLYALPHA_FACTOR_GOLDEN_CASES_V1",
            "formula": self.formula,
            "field": "close",
            "primary": { "input": self.primary.0, "golden": self.primary.1 },
            "independent": { "input": self.alternate.0, "golden": self.alternate.1 },
            "minimum_observations": self.minimum,
            "checks": ["GOLDEN", "VECTOR_EVENT_EQUIVALENCE", "PREFIX", "NULL_AND_WARMUP", "CHECKPOINT", "INDEPENDENT_INSTANCES"],
            "prefix_forks": self.prefixes,
            "checkpoint_splits": self.checkpoints,
        })
    }

    pub(super) fn certify(&self, expr: &FactorExpr) -> Result<(), BuildError> {
        require(expr.canonical() == self.formula)?;
        let input = cells(&self.primary.0)?;
        let alternate = cells(&self.alternate.0)?;
        let golden = cells(&self.primary.1)?;
        let alternate_golden = cells(&self.alternate.1)?;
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

        for split in self.prefixes {
            let fork = [input[..split].to_vec(), alternate[split..].to_vec()].concat();
            require(evaluate(expr, &input[..split])? == golden[..split])?;
            let fork_vector = evaluate(expr, &fork)?;
            require(fork_vector[..split] == golden[..split])?;
            let mut instance = calculate(expr.event_executor())?;
            for (value, expected) in fork.iter().zip(fork_vector) {
                require(calculate(instance.step(&row(value)))? == expected)?;
            }
        }

        for split in self.checkpoints {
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

#[cfg(test)]
#[test]
fn price_assets_certify_exact_bindings_and_reject_uncovered_graphs() {
    use crate::factor_confirmation::PublishedFactor;
    let fields = std::collections::BTreeSet::from(["close".to_string()]);
    for (name, source, lag) in super::PRICE_ASSETS {
        let published = PublishedFactor::test_publication(name, source);
        for period in [1, 2, 5, 20, 30] {
            let values = BTreeMap::from([(
                "period".to_string(),
                super::FactorParameter::Integer(period),
            )]);
            if period == 1 && name == "close_deviation" {
                assert!(super::preview_parameters(&published, &values).is_err());
                continue;
            }
            let preview = super::preview_parameters(&published, &values).unwrap();
            let formula = preview.expression.canonical();
            assert!(
                preview.certification_supported(),
                "{name} {period}: {formula}"
            );
            assert_eq!(preview.warmup_rows as u64, period + lag - 1);
            let plan =
                super::PreparedBuild::new(&"a".repeat(64), &published, source, &values).unwrap();
            assert_eq!(
                plan.expression().fingerprint(),
                preview.expression.fingerprint()
            );
            assert_eq!(
                plan.binding().expression_sha256(),
                preview.expression_sha256
            );
            plan.certify()
                .unwrap_or_else(|error| panic!("{formula}: {error}"));
        }
        if name == "roc" {
            let other = source.replace("$close, 0,", "$close, 1,");
            let asset = super::FactorAsset::from_json("roc.json", &other).unwrap();
            let bound = super::bind_parameterized(&asset, &fields, &BTreeMap::new()).unwrap();
            assert!(!CaseSuite::supports(bound.expr()));
        }
    }
}

#[cfg(test)]
#[test]
fn minute_mean_certifies_bound_periods_and_rejects_other_formulas() {
    for window in [2, 3, 4, 5, 20, 129] {
        let expr = FactorExpr::compile(&format!("Mean($close, {window})")).unwrap();
        let suite = CaseSuite::for_expression(&expr).unwrap();
        suite.certify(&expr).unwrap();
        assert_eq!(suite.record()["minimum_observations"], window);
    }
    let source = include_str!("../../examples/tb-lib/indicator/sma.json");
    let asset = super::FactorAsset::from_json("sma.json", source).unwrap();
    let fields = std::collections::BTreeSet::from(["close".to_string()]);
    let raw = onlyalpha_json::parse_record(source.as_bytes(), 4096).unwrap();
    let bind = |n| {
        super::bind(
            &asset,
            &raw,
            &fields,
            &BTreeMap::from([("period".to_owned(), super::FactorParameter::Integer(n))]),
        )
    };
    for n in [5, 20, 30] {
        let (expr, _) = bind(n).unwrap();
        assert_eq!(expr.minimum_observations(), n as usize);
        let asset_binding = super::bind_parameterized(
            &asset,
            &fields,
            &BTreeMap::from([("period".to_owned(), super::FactorParameter::Integer(n))]),
        )
        .unwrap();
        let frozen = onlyalpha_runtime::trading::callback::FrozenFactor {
            expression: onlyalpha_runtime::trading::NamedFactorExpr::from_bound_asset_as(
                "fast",
                &asset_binding,
            )
            .unwrap(),
            revision: "a".repeat(64),
        };
        assert_eq!(
            super::strategy_digest(&expr, true),
            frozen.expression_sha256()
        );
        assert_ne!(
            super::strategy_digest(&expr, false),
            frozen.expression_sha256()
        );
        CaseSuite::for_expression(&expr)
            .unwrap()
            .certify(&expr)
            .unwrap();
    }
    assert!(matches!(bind(0), Err(BuildError::InvalidParameters)));
    for expr in ["Mean($open, 5)", "Sub(Mean($close, 5), $close)"] {
        let factor = FactorExpr::compile(expr).unwrap();
        assert!(matches!(
            CaseSuite::for_expression(&factor),
            Err(BuildError::UnsupportedCertification)
        ));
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
