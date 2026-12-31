//! 使用发行组清单和五个原成员绑定单一信号。每个发布仍只对应一个标量。
use super::*;
use onlyalpha_calculation::factor_expr::{BoundFactorGroup, FactorGroup, Instruction};
use onlyalpha_operators::algebra::Operator;
const GROUP: &str = include_str!("../../examples/tb-lib/indicator/macd.group.json");
pub(crate) const MEMBERS: [(&str, &str); 5] = [
    (
        "macd_dif.json",
        include_str!("../../examples/tb-lib/indicator/macd_dif.json"),
    ),
    (
        "macd_dea.json",
        include_str!("../../examples/tb-lib/indicator/macd_dea.json"),
    ),
    (
        "macd_bar.json",
        include_str!("../../examples/tb-lib/indicator/macd_bar.json"),
    ),
    (
        "macd_gold_cross.json",
        include_str!("../../examples/tb-lib/indicator/macd_gold_cross.json"),
    ),
    (
        "macd_dead_cross.json",
        include_str!("../../examples/tb-lib/indicator/macd_dead_cross.json"),
    ),
];

pub(super) fn declaration(name: &str, raw: &str) -> Result<Option<Value>, BuildError> {
    let Some((_, source)) = MEMBERS
        .iter()
        .find(|(file, _)| file.strip_suffix(".json") == Some(name))
    else {
        return Ok(None);
    };
    let read = |s: &str| parse_record(s.as_bytes(), SOURCE_LIMIT).map_err(|_| BuildError::Corrupt);
    let mut input = read(raw)?;
    if input.get("group").is_none() {
        return Ok(None);
    }
    if input != read(source)? {
        return Err(BuildError::Corrupt);
    }
    let meta = read(GROUP)?;
    for k in ["parameters", "precision"] {
        input[k] = meta[k].clone();
    }
    Ok(Some(input))
}

pub(crate) fn group(
    allowed: &BTreeSet<String>,
    overrides: &BTreeMap<String, FactorParameter>,
) -> Result<BoundFactorGroup, BuildError> {
    let group = FactorGroup::from_json("macd.group.json", GROUP, &MEMBERS)
        .map_err(|_| BuildError::Corrupt)?;
    let request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "macd")
        .with_parameters(overrides.clone());
    group
        .bind_with_allowed_fields(&request, allowed)
        .map_err(|_| BuildError::InvalidParameters)
}

pub(super) fn bind_member(
    name: &str,
    allowed: &BTreeSet<String>,
    overrides: &BTreeMap<String, FactorParameter>,
) -> Result<BoundFactorAsset, BuildError> {
    BoundFactorAsset::from_group_member(&group(allowed, overrides)?, name)
        .map_err(|_| BuildError::Corrupt)
}

pub(super) struct Reference {
    pub name: String,
    pub fast: usize,
    pub slow: usize,
    pub signal: usize,
}

pub(super) fn reference(expr: &FactorExpr) -> Option<Reference> {
    let mut periods = BTreeMap::new();
    for step in expr.instructions() {
        if let Instruction::Op {
            kernel,
            parameters,
            inputs,
        } = step
            && kernel.operator() == Operator::ExponentialFilter
        {
            let key = if !matches!(expr.instructions().get(*inputs.first()?),Some(Instruction::Input(f)) if f=="close")
            {
                "signal_period"
            } else if inputs.first() == inputs.get(1) {
                "slow_period"
            } else {
                "fast_period"
            };
            periods.insert(
                key.to_owned(),
                FactorParameter::Integer(parameters.period?.get() as u64),
            );
        }
    }
    if periods.len() != 3 {
        return None;
    }
    let bound = group(expr.inputs(), &periods).ok()?;
    let member = bound.members().iter().find(|m| {
        m.expr().instructions() == expr.instructions() && m.expr().canonical() == expr.canonical()
    })?;
    let p = bound.parameters();
    let size = expr.minimum_observations().checked_add(4)?;
    if expr.vector_work(size, 1) > onlyalpha_operators::algebra::MAX_WINDOW_WORK {
        return None;
    }
    Some(Reference {
        name: member.name().into(),
        fast: p["fast_period"] as usize,
        slow: p["slow_period"] as usize,
        signal: p["signal_period"] as usize,
    })
}
