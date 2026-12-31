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
    Bar(&'static str),
    Macd(super::macd::Reference),
    Bands(Decimal),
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

type Sample = (BTreeMap<&'static str, String>, String);

fn close_sample((input, output): (String, String)) -> Sample {
    (BTreeMap::from([("close", input)]), output)
}

fn bar_samples(name: &str, n: usize) -> Result<[Sample; 2], BuildError> {
    // 整数行情由测试定义。上涨、下跌、平价、向两侧跳空和缺口后重启分别给出独立答案。
    let fixed = |columns: &[(&'static str, &str)], expected: &str| {
        (
            columns.iter().map(|&(k, v)| (k, v.to_owned())).collect(),
            expected.to_owned(),
        )
    };
    let channel = |base: usize| {
        // 首个极值在第 n+1 根滚出。缺口之后必须重新累积 n 根。
        let high = format!(
            "{} {}_ {}",
            base + 10,
            format!("{} ", base + 4).repeat(n),
            format!("{} ", base + 6).repeat(n)
        );
        let low = format!(
            "{}{} {} {}",
            format!("{base} ").repeat(n),
            base - 2,
            if name == "donchian_lower" {
                "_".to_owned()
            } else {
                base.to_string()
            },
            format!("{base} ").repeat(n)
        );
        let (inputs, first, second, last) = match name {
            "donchian_upper" => (
                BTreeMap::from([("high", high)]),
                base + 10,
                base + 4,
                base + 6,
            ),
            "donchian_lower" => (BTreeMap::from([("low", low)]), base, base - 2, base),
            _ => (
                BTreeMap::from([("high", high), ("low", low)]),
                base + 5,
                base + 1,
                base + 3,
            ),
        };
        (
            inputs,
            format!(
                "{}{first} {second} {}{last}",
                "_ ".repeat(n - 1),
                "_ ".repeat(n)
            ),
        )
    };
    // period 个真实波幅中只有末根比基准高 period，首个均值为基准加一。
    // 下一根再取基准加一加 period，Wilder 递推必为基准加二。
    let atr = |base: usize| {
        let period = n - 1;
        let high = format!(
            "{}{} {} _ {}{}",
            format!("{} ", base + 10).repeat(period),
            base + 10 + period,
            base + 11 + period,
            format!("{} ", base + 10).repeat(period),
            base + 10
        );
        let floor = format!("{}_ {}", "10 ".repeat(n + 1), "10 ".repeat(n));
        let golden = format!(
            "{}{} {} {}{}",
            "_ ".repeat(period),
            base + 1,
            base + 2,
            "_ ".repeat(n),
            base
        );
        (
            BTreeMap::from([("high", high), ("low", floor.clone()), ("close", floor)]),
            golden,
        )
    };
    match name {
        "atr" => Ok([atr(10), atr(23)]),
        "obv" => Ok([
            fixed(
                &[("close", "8 9 9 5 _ 6 7 4"), ("volume", "3 2 9 8 1 7 0 3")],
                "3 5 5 -3 _ 7 7 4",
            ),
            fixed(
                &[("close", "9 4 5 5 7 6 5 8"), ("volume", "4 7 1 2 _ 0 3 4")],
                "4 -3 -2 -2 _ 0 -3 1",
            ),
        ]),
        // CumSum 缺值当根为空，后续从缺值前的累计值继续。
        "ad" => Ok([
            fixed(
                &[
                    ("high", "10 10 9 10 10 10 10 10"),
                    ("low", "6 6 9 6 6 6 6 6"),
                    ("close", "10 7 9 8 6 7 9 6"),
                    ("volume", "3 2 9 8 _ 6 4 2"),
                ],
                "3 2 2 2 _ -1 1 -1",
            ),
            fixed(
                &[
                    ("high", "8 8 8 8 8 8 8 8"),
                    ("low", "4 4 4 4 4 4 4 4"),
                    ("close", "4 7 6 8 _ 6 5 8"),
                    ("volume", "2 6 4 0 9 4 6 4"),
                ],
                "-2 1 1 1 _ 1 -2 2",
            ),
        ]),
        "volume" => Ok([
            fixed(&[("volume", "0 4.25 9 _ 1 0 2 3")], "0 4.25 9 _ 1 0 2 3"),
            fixed(&[("volume", "5 2 _ 0 0 9.5 2 1")], "5 2 _ 0 0 9.5 2 1"),
        ]),
        "bop" => Ok([
            fixed(
                &[
                    ("open", "9 11 8 10 _ 12 8 3"),
                    ("high", "12 12 8 13 12 16 10 8"),
                    ("low", "8 8 8 7 6 8 6 2"),
                    ("close", "11 9 8 10 8 14 6 6"),
                ],
                "0.5 -0.5 0 0 _ 0.25 -0.5 0.5",
            ),
            fixed(
                &[
                    ("open", "11 9 7 15 9 8 8 4"),
                    ("high", "12 12 8 15 _ 8 12 8"),
                    ("low", "8 8 4 7 6 8 4 2"),
                    ("close", "9 11 4 7 7 8 10 7"),
                ],
                "-0.5 0.5 -0.75 -1 _ 0 0.25 0.5",
            ),
        ]),
        "trange" => Ok([
            fixed(
                &[
                    ("high", "12 17 13 10 _ 10 7 7"),
                    ("low", "8 14 11 10 _ 8 4 7"),
                    ("close", "10 15 12 10 _ 9 6 7"),
                ],
                "_ 7 4 2 _ _ 5 1",
            ),
            fixed(
                &[
                    ("high", "20 10 11 15 _ 18 21 16"),
                    ("low", "16 6 8 11 _ 14 19 16"),
                    ("close", "18 7 10 12 _ 16 20 16"),
                ],
                "_ 12 4 5 _ _ 5 4",
            ),
        ]),
        "midprice" | "donchian_upper" | "donchian_lower" => Ok([channel(10), channel(48)]),
        _ => Err(BuildError::Corrupt),
    }
}

pub(super) struct CaseSuite {
    formula: String,
    primary: Sample,
    alternate: Sample,
    minimum: usize,
    prefixes: [usize; 3],
    checkpoints: [usize; 2],
}

impl CaseSuite {
    // 预检和构建按同一份绑定图选择用例。仅在实际构建时按周期展开阶跃序列。
    fn plan(expr: &FactorExpr) -> Option<CasePlan> {
        let n = expr.minimum_observations();
        if expr.canonical() == "$volume"
            && expr.inputs().len() == 1
            && expr.inputs().contains("volume")
            && n == 1
        {
            return Some(CasePlan::Bar("volume"));
        }
        if expr.inputs().len() > 1
            || expr.inputs().contains("high")
            || expr.inputs().contains("low")
        {
            let (name, reference) = super::bar_reference(expr.inputs(),n,expr.instructions().iter().any(|i|matches!(i,onlyalpha_calculation::factor_expr::Instruction::Op{kernel,..} if kernel.operator()==onlyalpha_operators::algebra::Operator::WilderFilter)))?;
            return (!expr.has_cross_section()
                && expr.canonical() == reference.expr().canonical()
                // 同一规范式可绑定不同精度和滚动内核。逐条核对指令，允许资产名不同。
                && expr.instructions() == reference.expr().instructions()
                && expr.vector_work((2 * n + 2).max(8), 1)
                    <= onlyalpha_operators::algebra::MAX_WINDOW_WORK)
                .then_some(CasePlan::Bar(name));
        }
        if let Some(scale) = super::bbands::reference(expr) {
            return Some(CasePlan::Bands(scale));
        }
        if let Some(reference) = super::macd::reference(expr) {
            return Some(CasePlan::Macd(reference));
        }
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

    pub(super) fn is_atr(expr: &FactorExpr) -> bool {
        // 周期 1 的 Where 在编译时折叠为已认证的真实波幅。
        matches!(Self::plan(expr), Some(CasePlan::Bar("atr" | "trange")))
    }
    pub(super) fn supports(expr: &FactorExpr) -> bool {
        Self::plan(expr).is_some()
    }

    pub(super) fn for_expression(expr: &FactorExpr) -> Result<Self, BuildError> {
        let plan = Self::plan(expr).ok_or(BuildError::UnsupportedCertification)?;
        if let CasePlan::Bands(scale) = plan {
            use bigdecimal::RoundingMode::HalfEven;
            let n = expr.minimum_observations();
            // 首窗恒定，随后一个样本偏移 ±n，均值变化 ±1，总体方差恰为 n-1。
            let round = |x: Decimal| {
                x.with_precision_round(std::num::NonZeroU64::new(28).unwrap(), HalfEven)
            };
            let sigma = round(
                Decimal::from((n - 1) as u64)
                    .sqrt()
                    .ok_or(BuildError::Corrupt)?,
            );
            let spread = round(sigma * scale);
            let sample = |sign: i64| {
                let base = (3 + sign) * n as i64;
                let value =
                    round(Decimal::from(base + sign) + &spread).with_scale_round(12, HalfEven);
                close_sample((
                    format!(
                        "{}{} _ _",
                        format!("{base} ").repeat(n),
                        base + sign * n as i64
                    ),
                    format!(
                        "{}{base} {} _ _",
                        "_ ".repeat(n - 1),
                        value.to_plain_string()
                    ),
                ))
            };
            return Ok(Self {
                formula: expr.canonical().to_string(),
                minimum: n,
                primary: sample(1),
                alternate: sample(-1),
                prefixes: [1, n, n + 1],
                checkpoints: [n, n + 1],
            });
        }
        if let CasePlan::Macd(reference) = plan {
            let n = expr.minimum_observations();
            // 先以常数预热到柱值为零。阶跃幅度消去三个 EMA 分母，独立算出首拍变化。
            let f = reference.fast as i128;
            let s = reference.slow as i128;
            let t = reference.signal as i128;
            let warm = reference.slow + reference.signal - 1;
            let sample = |sign: i128| -> Result<Sample, BuildError> {
                let step = (f + 1) * (s + 1) * (t + 1);
                let base = 2 * step;
                let dif = sign * 2 * (s - f) * (t + 1);
                let dea = sign * 4 * (s - f);
                let bar = dif - dea;
                let v = match reference.name.as_str() {
                    "macd_dif" => dif,
                    "macd_dea" => dea,
                    "macd_bar" => bar,
                    "macd_gold_cross" => i128::from(bar > 0),
                    "macd_dead_cross" => i128::from(bar < 0),
                    _ => return Err(BuildError::UnsupportedCertification),
                };
                let zeroes = if n == warm { "0 " } else { "" };
                let input = format!(
                    "{}{} _ _",
                    format!("{base} ").repeat(warm),
                    base + sign * step
                );
                let output = format!("{}{zeroes}{v} _ _", "_ ".repeat(n - 1));
                Ok(close_sample((input, output)))
            };
            return Ok(Self {
                formula: expr.canonical().to_owned(),
                primary: sample(1)?,
                alternate: sample(-1)?,
                minimum: n,
                prefixes: [1, warm, warm + 1],
                checkpoints: [warm, warm + 1],
            });
        }
        if let CasePlan::Bar(name) = plan {
            let n = expr.minimum_observations();
            let [primary, alternate] = bar_samples(name, n)?;
            return Ok(Self {
                formula: expr.canonical().to_owned(),
                primary,
                alternate,
                minimum: n,
                prefixes: [1, n + 1, n + 2],
                checkpoints: [n, n + 2],
            });
        }
        if let CasePlan::Price(signal) = plan {
            let n = expr.minimum_observations();
            return Ok(Self {
                formula: expr.canonical().to_owned(),
                primary: close_sample(signal.series(n, 10)),
                alternate: close_sample(signal.series(n, 48)),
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
                primary: close_sample(series(3)),
                alternate: close_sample(series(27)),
                minimum: n,
                prefixes: [n - 1, n + 1, n + 2],
                checkpoints: [n - 1, n + 2],
            });
        };
        Ok(Self {
            formula: expr.canonical().to_owned(),
            primary: close_sample((INPUT.into(), golden.output.into())),
            alternate: close_sample((ALTERNATE_INPUT.into(), golden.alternate_output.into())),
            minimum: golden.minimum_observations,
            prefixes: PREFIXES,
            checkpoints: CHECKPOINTS,
        })
    }

    pub(super) fn record(&self) -> Value {
        let mut record = json!({
            "formula":self.formula,"minimum_observations":self.minimum,
            "checks":["GOLDEN","VECTOR_EVENT_EQUIVALENCE","PREFIX","NULL_AND_WARMUP","CHECKPOINT","INDEPENDENT_INSTANCES"],
            "prefix_forks":self.prefixes,"checkpoint_splits":self.checkpoints,
        });
        if self.primary.0.len() == 1 && self.primary.0.contains_key("close") {
            record["contract"] = json!("ONLYALPHA_FACTOR_GOLDEN_CASES_V1");
            record["field"] = json!("close");
            record["primary"] = json!({"input":self.primary.0["close"],"golden":self.primary.1});
            record["independent"] =
                json!({"input":self.alternate.0["close"],"golden":self.alternate.1});
        } else {
            record["contract"] = json!("ONLYALPHA_BAR_FACTOR_GOLDEN_CASES_V1");
            record["primary"] = json!({"columns":self.primary.0,"golden":self.primary.1});
            record["independent"] = json!({"columns":self.alternate.0,"golden":self.alternate.1});
        }
        record
    }

    pub(super) fn certify(&self, expr: &FactorExpr) -> Result<(), BuildError> {
        require(expr.canonical() == self.formula && expr.minimum_observations() == self.minimum)?;
        let (input, golden) = verified_vector(expr, &self.primary)?;
        let (alternate, other) = verified_vector(expr, &self.alternate)?;
        require(golden.len() == other.len())?;
        let len = golden.len();
        let mut primary = calculate(expr.event_executor())?;
        let mut independent = calculate(expr.event_executor())?;
        for index in 0..len {
            require(calculate(primary.step(&row(&input, index)))? == golden[index])?;
            require(calculate(independent.step(&row(&alternate, index)))? == other[index])?;
        }
        require(primary.step_count() == len as u64 && independent.step_count() == len as u64)?;
        for split in self.prefixes {
            require(split <= len)?;
            let mut prefix = Columns::new();
            let mut fork = input.clone();
            for (name, column) in &mut fork {
                prefix.insert(name.clone(), column[..split].to_vec());
                column[split..].clone_from_slice(&alternate[name][split..]);
            }
            require(certificate_vector(expr, &prefix)? == golden[..split])?;
            let fork_vector = certificate_vector(expr, &fork)?;
            require(fork_vector.len() == len && fork_vector[..split] == golden[..split])?;
            let mut instance = calculate(expr.event_executor())?;
            for (index, expected) in fork_vector.into_iter().enumerate() {
                require(calculate(instance.step(&row(&fork, index)))? == expected)?;
            }
        }
        for split in self.checkpoints {
            require(split <= len)?;
            let mut source = calculate(expr.event_executor())?;
            for i in 0..split {
                calculate(source.step(&row(&input, i)))?;
            }
            let mut restored = calculate(expr.event_executor())?;
            let checkpoint = source.capture_state().to_record();
            calculate(restored.restore_state(calculate(DagState::from_record(&checkpoint))?))?;
            require(restored.step_count() == split as u64)?;
            for (index, expected) in golden.iter().enumerate().skip(split) {
                require(
                    calculate(restored.step(&row(&input, index)))?.as_ref() == expected.as_ref(),
                )?;
            }
        }
        Ok(())
    }
}

#[test]
fn volume_uses_the_traded_base_quantity_and_preserves_zeroes() {
    let source = include_str!("../../examples/factor/onlyalpha/price/volume.json");
    let published = crate::factor_confirmation::PublishedFactor::test_publication("volume", source);
    let build = super::PreparedBuild::new(&"a".repeat(64), &published, source, &Default::default())
        .unwrap();
    build.certify().unwrap();
    let expr = build.expression();
    let suite = CaseSuite::for_expression(expr).unwrap();
    assert_eq!(
        crate::worker::research::research_fields(expr),
        ["close", "volume"]
    );
    assert!(suite.record()["primary"]["columns"]["volume"].is_string());
}

#[test]
fn atr_long_sample_and_prefix_keep_the_original_seed_across_pages() {
    let fields = ["high", "low", "close"].map(str::to_owned).into();
    let (_, asset) = super::bar_reference(&fields, 1441, true).unwrap();
    let expr = asset.expr();
    let suite = CaseSuite::for_expression(expr).unwrap();
    let (columns, expected) = verified_vector(expr, &suite.primary).unwrap();
    assert_eq!(expected[1440], Some(11.into()));
    assert_eq!(expected, expr.evaluate_vector(&columns).unwrap());
}

#[test]
fn macd_cross_carries_the_long_seed_and_previous_bar_over_pages() {
    let overrides = [(
        "slow_period".to_owned(),
        super::FactorParameter::Integer(1440),
    )]
    .into();
    let group = super::macd::group(&["close".into()].into(), &overrides).unwrap();
    for m in group
        .members()
        .iter()
        .filter(|m| m.name().ends_with("_cross"))
    {
        let expr = m.expr();
        let suite = CaseSuite::for_expression(expr).unwrap();
        let (columns, expected) = verified_vector(expr, &suite.primary).unwrap();
        assert_eq!(expected, expr.evaluate_vector(&columns).unwrap());
        assert_eq!(
            expected[1448],
            Some(if m.name() == "macd_gold_cross" {
                1.into()
            } else {
                0.into()
            })
        );
    }
}

#[test]
fn bands_certify_distinct_members_periods_and_multipliers() {
    use super::{
        FactorParameter::{Decimal as Param, Integer},
        PreparedBuild, bbands,
    };
    use crate::factor_confirmation::PublishedFactor;
    for (file, source) in bbands::MEMBERS {
        let name = file.strip_suffix(".json").unwrap();
        let published = PublishedFactor::test_publication(name, source);
        for params in [
            BTreeMap::new(),
            BTreeMap::from([
                ("period".into(), Integer(3)),
                ("ma_type".into(), Integer(0)),
                ("upper_multiplier".into(), Param("1.25".parse().unwrap())),
                ("lower_multiplier".into(), Param("2.5".parse().unwrap())),
            ]),
        ] {
            let build = PreparedBuild::new(&"a".repeat(64), &published, source, &params).unwrap();
            build.certify().unwrap_or_else(|e| panic!("{name} {e:?}"));
            let expr = build.expression();
            let mut pages = expr.vector_pages().unwrap();
            let suite = CaseSuite::for_expression(expr).unwrap();
            let (columns, expected) = verified_vector(expr, &suite.primary).unwrap();
            let mut values = Vec::new();
            for v in &columns["close"] {
                values.extend(
                    pages
                        .evaluate(&BTreeMap::from([("close".into(), vec![v.clone()])]))
                        .unwrap(),
                );
            }
            assert_eq!(values, expected);
        }
        assert!(
            PreparedBuild::new(
                &"a".repeat(64),
                &published,
                source,
                &BTreeMap::from([("ma_type".into(), Integer(1))])
            )
            .is_err()
        );
        let mut bad: Value =
            onlyalpha_json::parse_record(source.as_bytes(), super::SOURCE_LIMIT).unwrap();
        bad["expression"] = json!("$close");
        assert!(super::DeclaredAsset::read(name, &onlyalpha_json::compact_text(&bad)).is_err());
    }
}

#[test]
fn macd_members_certify_reopen_and_resume_across_the_signal_boundary() {
    use crate::factor_confirmation::PublishedFactor;
    for (file, source) in super::macd::MEMBERS {
        let name = file.strip_suffix(".json").unwrap();
        let published = PublishedFactor::test_publication(name, source);
        for overrides in [
            json!({}),
            json!({"fast_period":3,"slow_period":7,"signal_period":4}),
            json!({"fast_period":6,"slow_period":4,"signal_period":1}),
        ] {
            let params = overrides
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        super::FactorParameter::Integer(v.as_u64().unwrap()),
                    )
                })
                .collect();
            let build = super::PreparedBuild::new(&"a".repeat(64), &published, source, &params)
                .unwrap_or_else(|e| panic!("{name} {overrides} {e:?}"));
            build
                .certify()
                .unwrap_or_else(|e| panic!("{name} {overrides} {e:?}"));
            let expr = build.expression();
            let frozen = json!({"signal":{"asset":{"name":name,"source":source,"parameters":overrides},
                "revision":published.revision_fingerprint(),"expression":expr.canonical()}});
            let reopened = crate::admission::minute_factors(
                crate::admission::USDM_THRESHOLD_ENTRY,
                &frozen,
                4320,
            )
            .unwrap();
            assert_eq!(
                reopened[0].expression.expr().fingerprint(),
                expr.fingerprint()
            );
            let suite = CaseSuite::for_expression(expr).unwrap();
            let (columns, expected) = verified_vector(expr, &suite.primary).unwrap();
            let mut pages = expr.vector_pages().unwrap();
            let mut values = Vec::new();
            for v in &columns["close"] {
                values.extend(
                    pages
                        .evaluate(&BTreeMap::from([("close".into(), vec![v.clone()])]))
                        .unwrap(),
                );
            }
            assert_eq!(values, expected);
        }
        let mut bad: Value =
            onlyalpha_json::parse_record(source.as_bytes(), super::SOURCE_LIMIT).unwrap();
        bad["expression"] = json!("$close");
        assert!(super::DeclaredAsset::read(name, &onlyalpha_json::compact_text(&bad)).is_err());
    }
}

#[test]
fn volume_assets_certify_dependencies_and_resume_each_vector_page() {
    use crate::factor_confirmation::PublishedFactor;
    for (name, source) in super::VOLUME_ASSETS {
        let published = PublishedFactor::test_publication(name, source);
        for period in if name == "atr" {
            &[0, 1, 5][..]
        } else {
            &[0][..]
        } {
            let mut params = BTreeMap::new();
            if *period != 0 {
                params.insert("period".into(), super::FactorParameter::Integer(*period));
            }
            let build = super::PreparedBuild::new(&"a".repeat(64), &published, source, &params)
                .unwrap_or_else(|e| panic!("{name} {period} {e:?}"));
            build
                .certify()
                .unwrap_or_else(|e| panic!("{name} {period} {e:?}"));
            let expr = build.expression();
            assert_eq!(super::is_atr(expr), name == "atr");
            let request = json!({"signal":{"revision":published.revision_fingerprint(),
                "asset":{"name":name,"source":source,"parameters":if *period==0{json!({})}else{json!({"period":period})}},
                "expression":expr.canonical()}});
            let reopened = crate::admission::minute_factors(
                crate::admission::SPOT_THRESHOLD_ENTRY,
                &request,
                4320,
            )
            .unwrap_or_else(|e| panic!("{name} {period}, {} bytes {e:?}", expr.canonical().len()));
            assert_eq!(
                reopened[0].expression.expr().fingerprint(),
                expr.fingerprint()
            );
            let suite = CaseSuite::for_expression(expr).unwrap();
            let (columns, expected) = verified_vector(expr, &suite.primary).unwrap();
            let mut pages = expr.vector_pages().unwrap();
            for (index, item) in expected.iter().enumerate() {
                let page = columns
                    .iter()
                    .map(|(k, v)| (k.clone(), vec![v[index].clone()]))
                    .collect();
                assert_eq!(
                    pages.evaluate(&page).unwrap(),
                    std::slice::from_ref(item),
                    "{name} {period} {index}"
                );
            }
        }
    }
}

#[test]
fn midprice_requires_the_certified_rolling_kernels() {
    let plain = FactorExpr::compile("(Max($high, 512) + Min($low, 512)) / 2").unwrap();
    let (_, reference) = super::bar_reference(plain.inputs(), 512, false).unwrap();
    let certified = reference.expr();
    assert_eq!(plain.canonical(), certified.canonical());
    assert_ne!(plain.instructions(), certified.instructions());
    assert!(plain.vector_work(4320, 1) > 4320 * 1024);
    assert!(certified.vector_work(4320, 1) <= 4320 * 1024);
    assert!(!CaseSuite::supports(&plain));
    let suite = CaseSuite::for_expression(certified).unwrap();
    suite.certify(certified).unwrap();
}

#[test]
fn bar_graphs_certify_all_fields_gaps_and_checkpoints() {
    use crate::factor_confirmation::PublishedFactor;
    for (name, source) in super::BAR_ASSETS {
        let published = PublishedFactor::test_publication(name, source);
        let plan = super::PreparedBuild::new(&"a".repeat(64), &published, source, &BTreeMap::new())
            .unwrap();
        let expr = plan.expression();
        assert!(expr.inputs().len() >= 2);
        plan.certify().unwrap_or_else(|e| panic!("{name} {e:?}"));
        let mut suite = CaseSuite::for_expression(expr).unwrap();
        suite.primary.0.remove("high");
        assert!(suite.certify(expr).is_err());
        let changed = source.replace("$high", "$open");
        let other = PublishedFactor::test_publication(name, &changed);
        assert!(
            super::PreparedBuild::new(&"a".repeat(64), &other, &changed, &BTreeMap::new()).is_err()
        );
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
    let (asset, raw) = super::DeclaredAsset::read("sma", source).unwrap();
    let fields = std::collections::BTreeSet::from(["close".to_string()]);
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
        let asset_binding = asset
            .bound(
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

type Columns = BTreeMap<String, Vec<Option<Decimal>>>;
// 长周期 ATR 和 MACD 等递推信号按页计算整段、前缀与分叉，保持同一向量预算。
fn certificate_vector(
    expr: &FactorExpr,
    columns: &Columns,
) -> Result<Vec<Option<Decimal>>, BuildError> {
    let len = columns.values().next().ok_or(BuildError::Corrupt)?.len();
    const PAGE: usize = 1440;
    use onlyalpha_calculation::factor_expr::Instruction;
    use onlyalpha_operators::algebra::Operator;
    let recursive = expr.instructions().iter().any(|step| {
        matches!(step,Instruction::Op{kernel,..}
        if matches!(kernel.operator(), Operator::WilderFilter|Operator::ExponentialFilter|Operator::ExactRollingStd))
    });
    if len <= PAGE || !recursive {
        return calculate(expr.evaluate_vector(columns));
    }
    let mut values = Vec::with_capacity(len);
    let mut pages = calculate(expr.vector_pages())?;
    for start in (0..len).step_by(PAGE) {
        let end = (start + PAGE).min(len);
        let input = columns
            .iter()
            .map(|(k, v)| {
                Ok((
                    k.clone(),
                    v.get(start..end).ok_or(BuildError::Corrupt)?.to_vec(),
                ))
            })
            .collect::<Result<Columns, BuildError>>()?;
        values.extend(calculate(pages.evaluate(&input))?);
    }
    Ok(values)
}

fn verified_vector(
    expr: &FactorExpr,
    sample: &Sample,
) -> Result<(Columns, Vec<Option<Decimal>>), BuildError> {
    let golden = cells(&sample.1)?;
    let mut columns = Columns::new();
    for (&field, raw) in &sample.0 {
        let values = cells(raw)?;
        require(values.len() == golden.len())?;
        columns.insert(field.to_owned(), values);
    }
    require(columns.keys().eq(expr.inputs().iter()))?;
    require(certificate_vector(expr, &columns)? == golden)?;
    Ok((columns, golden))
}

fn row(columns: &Columns, index: usize) -> BTreeMap<String, Option<Decimal>> {
    columns
        .iter()
        .map(|(key, values)| (key.clone(), values[index].clone()))
        .collect()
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
