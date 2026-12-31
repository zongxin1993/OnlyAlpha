//! 组合策略按每个别名冻结一个 Q18 整数权重，统一解析声明和净多决策。
use crate::callback::{
    InstrumentContext, StrategyError, StrategyFactor, StrategyParameter, StrategyResult,
    canonical_decimal,
};
use onlyalpha_domain::{numeric::OnlyDecimal, trading::OnlyPositionSide};
use std::collections::BTreeMap;

const PREFIX: &str = "weight_q18_";
const UNIT: u64 = 1_000_000_000_000_000_000;

/// 原组合别名，区分大小写。可安全地添加权重参数前缀后用于冻结策略定义。
pub fn valid_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= 32
        && !alias.as_bytes()[0].is_ascii_digit()
        && alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// 严格按冻结的权重参数声明 2 至 8 个别名，返回规范十进制权重，不修正或重分配。
pub fn weights(
    params: &BTreeMap<String, StrategyParameter>,
) -> StrategyResult<BTreeMap<&str, String>> {
    let invalid = StrategyError::InvalidDefinition("invalid Q18 factor weights");
    let mut result = BTreeMap::new();
    let mut gross = 0u64;
    for (key, value) in params {
        let Some(alias) = key.strip_prefix(PREFIX) else {
            continue;
        };
        let StrategyParameter::Integer(n) = value else {
            return Err(invalid);
        };
        let magnitude = n.unsigned_abs();
        if !valid_alias(alias) || magnitude == 0 || magnitude >= UNIT || result.len() == 8 {
            return Err(invalid);
        }
        gross += magnitude;
        let sign = if *n < 0 { "-" } else { "" };
        let text = format!("{sign}0.{magnitude:018}");
        result.insert(alias, text.trim_end_matches('0').to_owned());
    }
    if result.len() < 2 || gross != UNIT {
        return Err(invalid);
    }
    Ok(result)
}

/// 按冻结参数声明别名。原生装载器还要把声明和绑定表逐一核对。
pub fn aliases(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<Vec<&str>> {
    Ok(weights(params)?.into_keys().collect())
}

/// 用同一别名连接精确权重与当前信号。任一信号缺失时整组缺值，缺少声明或绑定则报错。
pub fn signal_inputs<'a>(
    params: &BTreeMap<String, StrategyParameter>,
    values: impl ExactSizeIterator<Item = (&'a str, Option<&'a OnlyDecimal>)>,
) -> StrategyResult<Option<Vec<(String, String)>>> {
    let mut frozen = weights(params)?;
    let invalid = StrategyError::InvalidInput("factor aliases do not match weights");
    if frozen.len() != values.len() {
        return Err(invalid);
    }
    let expected = values.len();
    let mut inputs = Vec::with_capacity(expected);
    for (name, value) in values {
        let weight = frozen.remove(name).ok_or_else(|| invalid.clone())?;
        if let Some(x) = value {
            let text = canonical_decimal(x)
                .ok_or(StrategyError::InvalidInput("factor exceeds decimal limits"))?;
            inputs.push((text, weight));
        }
    }
    Ok((inputs.len() == expected).then_some(inputs))
}

/// 净多策略在当前已知仓位下的动作。平仓量来自只读状态。
pub enum LongAction {
    Open,
    Close(OnlyDecimal),
    Hold,
}

/// 只使用当前可见值。组合计算由调用方提供与研究相同的定点函数，计算失败不能作为零值处理。
pub fn long_action<E>(
    ctx: &InstrumentContext<'_>,
    combine: impl FnOnce(&[(String, String)]) -> Result<String, E>,
) -> StrategyResult<LongAction> {
    if ctx.time.as_of != ctx.time.visible_until || ctx.account.timestamp != ctx.time.as_of {
        return Err(StrategyError::InvalidInput("decision time mismatch"));
    }
    if ctx
        .position
        .is_some_and(|p| p.instrument() != ctx.instrument || p.side() == OnlyPositionSide::Short)
    {
        return Err(StrategyError::InvalidInput("expected net long position"));
    }
    let position = ctx.position.filter(|p| p.side() == OnlyPositionSide::Long);
    let inputs = signal_inputs(
        ctx.params,
        ctx.factors.iter().map(|(name, value)| {
            (
                name,
                match value {
                    StrategyFactor::Value(x) => Some(x),
                    StrategyFactor::Missing(_) => None,
                },
            )
        }),
    )?;
    let Some(inputs) = inputs.filter(|_| ctx.open_orders.is_empty()) else {
        return Ok(LongAction::Hold);
    };
    let signal: OnlyDecimal = combine(&inputs)
        .map_err(|_| StrategyError::InvalidInput("invalid weighted signal"))?
        .parse()?;
    Ok(match position {
        None if !signal.is_negative() && !signal.is_zero() => LongAction::Open,
        Some(p) if signal.is_negative() && !signal.is_zero() => {
            LongAction::Close(p.quantity().clone())
        }
        _ => LongAction::Hold,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::callback::StrategyParameter::Integer;
    #[test]
    fn declaration_preserves_aliases_and_exact_weights() {
        let mut params = BTreeMap::from([
            ("weight_q18_A".into(), Integer(-1)),
            ("weight_q18__2".into(), Integer(999_999_999_999_999_999)),
        ]);
        assert_eq!(aliases(&params).unwrap(), ["A", "_2"]);
        let x: OnlyDecimal = "2".parse().unwrap();
        let rows = signal_inputs(&params, [("_2", Some(&x)), ("A", Some(&x))].into_iter())
            .unwrap()
            .unwrap();
        assert_eq!(rows[0].1, "0.999999999999999999");
        assert_eq!(rows[1].1, "-0.000000000000000001");
        assert!(
            signal_inputs(&params, [("_2", None), ("A", Some(&x))].into_iter())
                .unwrap()
                .is_none()
        );
        assert!(signal_inputs(&params, [("_2", None), ("_2", Some(&x))].into_iter()).is_err());
        for value in [0, 2, i64::MIN] {
            params.insert("weight_q18_A".into(), Integer(value));
            assert!(weights(&params).is_err());
        }
        assert!(!valid_alias("3x"));
        assert!(!valid_alias("two-words"));
        assert!(!valid_alias(&"a".repeat(33)));
    }

    #[test]
    fn weighted_long_action_uses_actual_position_and_holds_while_unresolved() {
        use crate::callback::{
            AccountSummary, DecisionTime, OpenOrder, OpenOrderStatus, StrategyFactors,
        };
        use onlyalpha_domain::{
            enums::OnlyOrderSide, identifiers::OnlyInstrumentId, strategy::ReadonlyPosition,
            time::OnlyTimestamp,
        };
        let instrument: OnlyInstrumentId = "A.X".parse().unwrap();
        let time = OnlyTimestamp::from_unix_nanos(60_000_000_000_i64.into());
        let cash: OnlyDecimal = "100".parse().unwrap();
        let params = ["a", "b"]
            .map(|name| {
                (
                    format!("weight_q18_{name}"),
                    Integer(500_000_000_000_000_000),
                )
            })
            .into();
        let values = StrategyFactors::new(
            ["a", "b"]
                .map(|name| (name.to_owned(), StrategyFactor::Value(cash.clone())))
                .into(),
        );
        let position =
            ReadonlyPosition::new(instrument.clone(), "0.07".parse().unwrap(), None).unwrap();
        let unrelated =
            ReadonlyPosition::new("B.X".parse().unwrap(), "0".parse().unwrap(), None).unwrap();
        let pending = [OpenOrder {
            request_id: "previous".parse().unwrap(),
            instrument: instrument.clone(),
            side: OnlyOrderSide::Sell,
            status: OpenOrderStatus::Unknown,
            filled_quantity: "0".parse().unwrap(),
            remaining_quantity: None,
        }];
        let mut ctx = InstrumentContext {
            time: DecisionTime {
                as_of: &time,
                visible_until: &time,
                calendar_version: "test",
            },
            instrument: &instrument,
            factors: &values,
            position: None,
            open_orders: &[],
            account: AccountSummary {
                timestamp: &time,
                cash_available: &cash,
                total_equity: &cash,
            },
            params: &params,
        };
        let action = |ctx: &InstrumentContext<'_>, signal: &str| {
            long_action(ctx, |_| Ok::<_, ()>(signal.to_owned()))
        };
        assert!(matches!(action(&ctx, "0"), Ok(LongAction::Hold)));
        assert!(matches!(action(&ctx, "-1"), Ok(LongAction::Hold)));
        assert!(matches!(
            action(&ctx, "0.000000000000000001"),
            Ok(LongAction::Open)
        ));
        ctx.position = Some(&position);
        assert!(matches!(action(&ctx, "1"), Ok(LongAction::Hold)));
        assert!(matches!(action(&ctx,"-1"),Ok(LongAction::Close(q)) if &q==position.quantity()));
        ctx.open_orders = &pending;
        assert!(matches!(action(&ctx, "-1"), Ok(LongAction::Hold)));
        ctx.position = Some(&unrelated);
        assert!(action(&ctx, "1").is_err());
    }
}
