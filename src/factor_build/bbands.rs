//! 布林带三个原始标量成员。按组清单绑定声明的全部均线依赖。
use super::*;
use onlyalpha_calculation::factor_expr::{BoundFactorGroup, FactorGroup, Instruction};
use onlyalpha_operators::algebra::{Decimal, Operator};
const GROUP: &str = include_str!("../../examples/tb-lib/indicator/bbands.group.json");
pub(crate) const MEMBERS: [(&str, &str); 3] = [
    (
        "bbands_upper.json",
        include_str!("../../examples/tb-lib/indicator/bbands_upper.json"),
    ),
    (
        "bbands_middle.json",
        include_str!("../../examples/tb-lib/indicator/bbands_middle.json"),
    ),
    (
        "bbands_lower.json",
        include_str!("../../examples/tb-lib/indicator/bbands_lower.json"),
    ),
];
pub(crate) const DEPENDENCIES: [(&str, &str); 10] = [
    (
        "ma.json",
        include_str!("../../examples/tb-lib/indicator/ma.json"),
    ),
    (
        "sma.json",
        include_str!("../../examples/tb-lib/indicator/sma.json"),
    ),
    (
        "ema.json",
        include_str!("../../examples/tb-lib/indicator/ema.json"),
    ),
    (
        "wma.json",
        include_str!("../../examples/tb-lib/indicator/wma.json"),
    ),
    (
        "trima.json",
        include_str!("../../examples/tb-lib/indicator/trima.json"),
    ),
    (
        "dema.json",
        include_str!("../../examples/tb-lib/indicator/dema.json"),
    ),
    (
        "tema.json",
        include_str!("../../examples/tb-lib/indicator/tema.json"),
    ),
    (
        "hma.json",
        include_str!("../../examples/tb-lib/indicator/hma.json"),
    ),
    (
        "zlema.json",
        include_str!("../../examples/tb-lib/indicator/zlema.json"),
    ),
    (
        "rma.json",
        include_str!("../../examples/tb-lib/indicator/rma.json"),
    ),
];
pub(super) fn declaration(name: &str, raw: &str) -> Result<Option<Value>, BuildError> {
    group_declaration(name, raw, GROUP, &MEMBERS)
}
pub(crate) fn group(
    allowed: &BTreeSet<String>,
    overrides: &BTreeMap<String, FactorParameter>,
) -> Result<BoundFactorGroup, BuildError> {
    if overrides
        .get("ma_type")
        .is_some_and(|value| value != &FactorParameter::Integer(0))
    {
        return Err(BuildError::InvalidParameters);
    }
    let group = FactorGroup::from_json("bbands.group.json", GROUP, &MEMBERS)
        .map_err(|_| BuildError::Corrupt)?;
    let request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "bbands")
        .with_parameters(overrides.clone());
    group
        .bind_with_dependencies(&request, &DEPENDENCIES, Some(allowed))
        .map_err(|_| BuildError::InvalidParameters)
}

/// 只从候选图提取周期和实际参与计算的倍率，两个方向分别与官方成员完整对照。
pub(crate) fn parameters(
    period: u64,
    factor: Option<Decimal>,
) -> BTreeMap<String, FactorParameter> {
    let mut params = BTreeMap::from([("period".to_owned(), FactorParameter::Integer(period))]);
    if let Some(scale) = factor {
        for key in ["upper_multiplier", "lower_multiplier"] {
            params.insert(key.to_owned(), FactorParameter::Decimal(scale.clone()));
        }
    }
    params
}
pub(super) fn reference(expr: &FactorExpr) -> Option<Decimal> {
    let mut period = None;
    let mut multiplier = None;
    for step in expr.instructions() {
        if let Instruction::Op {
            kernel, parameters, ..
        } = step
        {
            match kernel.operator() {
                Operator::ExactRollingStd => period = Some(parameters.period?.get() as u64),
                Operator::Scale => multiplier = parameters.factor.clone(),
                _ => {}
            }
        }
    }
    let period = period?;
    if expr.vector_work(expr.minimum_observations().checked_add(4)?, 1)
        > onlyalpha_operators::algebra::MAX_WINDOW_WORK
    {
        return None;
    }
    let bound = group(expr.inputs(), &parameters(period, multiplier.clone())).ok()?;
    let m = bound.members().iter().find(|m| {
        m.expr().instructions() == expr.instructions() && m.expr().canonical() == expr.canonical()
    })?;
    match m.name() {
        "bbands_middle" => Some(Decimal::from(0)),
        "bbands_upper" => multiplier,
        "bbands_lower" => multiplier.map(|x| -x),
        _ => None,
    }
}
