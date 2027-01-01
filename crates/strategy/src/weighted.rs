//! 单因子阈值、独立开平信号与组合策略的净多决策。组合按别名冻结 Q18 权重。
use crate::callback::{
    InstrumentContext, InstrumentDecision, StrategyError, StrategyFactor, StrategyParameter,
    StrategyResult, canonical_decimal,
};
use onlyalpha_domain::numeric::OnlyDecimal;
use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyTimeInForce},
    strategy::OrderIntent,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
};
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
    CancelEntry,
    Close(OnlyDecimal),
    Hold,
}

impl LongAction {
    /// 净多现货按目标总量表达，平仓目标为零。
    pub fn spot_decision(
        self,
        ctx: &InstrumentContext<'_>,
        [open, close, hold]: [&str; 3],
    ) -> StrategyResult<InstrumentDecision> {
        match self {
            LongAction::Open => {
                if let Some(reason) = ctx.opening_block()? {
                    return InstrumentDecision::hold(reason);
                }
                let q = ctx.opening_quantity("target_quantity")?;
                if let Some(reason) = crate::sizing::opening_hold_reason(&q) {
                    return InstrumentDecision::hold(reason);
                }
                let mut decision = InstrumentDecision::target_quantity(q, open)?;
                decision.planned_open = true;
                Ok(decision)
            }
            LongAction::Close(_) => InstrumentDecision::target_quantity("0".parse()?, close),
            LongAction::Hold => InstrumentDecision::hold(hold),
            LongAction::CancelEntry => Ok(InstrumentDecision::cancel_entry()),
        }
    }
    /// 单向净仓合约使用限价，按已持有数量只减仓。
    pub fn contract_decision(
        self,
        ctx: &InstrumentContext<'_>,
        [open, close, hold]: [&str; 3],
    ) -> StrategyResult<InstrumentDecision> {
        if matches!(self, LongAction::Open)
            && let Some(reason) = ctx.opening_block()?
        {
            return InstrumentDecision::hold(reason);
        }
        let (side, effect, constraint, quantity, price, reason) = match self {
            LongAction::Open => (
                OnlyOrderSide::Buy,
                OnlyPositionEffect::Open,
                OnlyExposureConstraint::None,
                ctx.opening_quantity("quantity")?,
                ctx.limit_price(OnlyOrderSide::Buy)?,
                open,
            ),
            LongAction::Close(actual) => (
                OnlyOrderSide::Sell,
                OnlyPositionEffect::Close,
                OnlyExposureConstraint::ReduceOnly,
                actual,
                ctx.limit_price(OnlyOrderSide::Sell)?,
                close,
            ),
            LongAction::Hold => return InstrumentDecision::hold(hold),
            LongAction::CancelEntry => return Ok(InstrumentDecision::cancel_entry()),
        };
        if side == OnlyOrderSide::Buy
            && let Some(reason) = crate::sizing::opening_hold_reason(&quantity)
        {
            return InstrumentDecision::hold(reason);
        }
        let execution = OnlyExecutionIntent::new(
            side,
            OnlyPositionSide::Long,
            effect,
            OnlyCloseScope::Any,
            constraint,
            OnlyPositionMode::Netting,
        )?;
        let mut decision = InstrumentDecision::contract_order(OrderIntent::contract_limit(
            ctx.instrument.clone(),
            execution,
            quantity,
            price,
            OnlyTimeInForce::Gtc,
            reason,
        )?)?;
        decision.planned_open = side == OnlyOrderSide::Buy;
        Ok(decision)
    }
}

/// 从空仓开多或按实际仓位平多。首档减仓在途时透传清仓信号，由订单时钟先撤单。
pub fn long_when(
    ctx: &InstrumentContext<'_>,
    open: bool,
    close: bool,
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
    if close
        && matches!(
            ctx.params.get("cancel_on_reverse"),
            Some(StrategyParameter::Integer(1))
        )
        && matches!(ctx.open_orders,[order] if order.side==OnlyOrderSide::Buy)
    {
        return Ok(LongAction::CancelEntry);
    }
    if open && close {
        return Err(StrategyError::InvalidInput("conflicting long signals"));
    }
    if !ctx.open_orders.is_empty() && !(close && ctx.should_observe_exit()) {
        return Ok(LongAction::Hold);
    }
    Ok(match position {
        None if open => LongAction::Open,
        Some(p) if close => LongAction::Close(p.quantity().clone()),
        _ => LongAction::Hold,
    })
}

/// 使用信号本身的单位。正向在上阈值开多，反向在下阈值开多。
pub struct SignalThresholds<'a> {
    pub open: &'a OnlyDecimal,
    pub close: &'a OnlyDecimal,
    pub reverse: bool,
}

impl SignalThresholds<'_> {
    fn compare(&self, value: &OnlyDecimal) -> (bool, bool) {
        if self.reverse {
            (value < self.open, value > self.close)
        } else {
            (value > self.open, value < self.close)
        }
    }
}

pub fn thresholds(
    params: &BTreeMap<String, StrategyParameter>,
) -> StrategyResult<SignalThresholds<'_>> {
    let invalid = StrategyError::InvalidDefinition("invalid thresholds or signal direction");
    let (Some(StrategyParameter::Decimal(open)), Some(StrategyParameter::Decimal(close))) =
        (params.get("open_threshold"), params.get("close_threshold"))
    else {
        return Err(invalid);
    };
    let reverse = match params.get("signal_direction") {
        None | Some(StrategyParameter::Integer(1)) if open >= close => false,
        Some(StrategyParameter::Integer(-1)) if open <= close => true,
        _ => return Err(invalid),
    };
    Ok(SignalThresholds {
        open,
        close,
        reverse,
    })
}

/// 组合可省略整组参数，此时按零轴决策。
pub fn blend_thresholds(
    params: &BTreeMap<String, StrategyParameter>,
) -> StrategyResult<Option<SignalThresholds<'_>>> {
    if params.contains_key("signal_direction") {
        thresholds(params).map(Some)
    } else if params.contains_key("open_threshold") || params.contains_key("close_threshold") {
        Err(StrategyError::InvalidDefinition("missing blend direction"))
    } else {
        Ok(None)
    }
}

/// 两个信号可以有不同量纲，方向 1 为严格大于，-1 为严格小于。
pub struct DualSignals<'a> {
    entry: (&'a OnlyDecimal, i64),
    exit: (&'a OnlyDecimal, i64),
}

impl<'a> DualSignals<'a> {
    pub fn new(params: &'a BTreeMap<String, StrategyParameter>) -> StrategyResult<Self> {
        let condition =
            |threshold: &str, direction: &str| match (params.get(threshold), params.get(direction))
            {
                (
                    Some(StrategyParameter::Decimal(value)),
                    Some(StrategyParameter::Integer(sign @ (-1 | 1))),
                ) => Ok((value, *sign)),
                _ => Err(StrategyError::InvalidDefinition(
                    "invalid dual signal condition",
                )),
            };
        Ok(Self {
            entry: condition("open_threshold", "entry_direction")?,
            exit: condition("close_threshold", "exit_direction")?,
        })
    }

    pub fn triggers(
        &self,
        entry: Option<&OnlyDecimal>,
        exit: Option<&OnlyDecimal>,
    ) -> (bool, bool) {
        let hit = |value: Option<&OnlyDecimal>, (threshold, sign): (&OnlyDecimal, i64)| {
            value.is_some_and(|v| {
                if sign == 1 {
                    v > threshold
                } else {
                    v < threshold
                }
            })
        };
        (
            exit.is_some() && hit(entry, self.entry),
            hit(exit, self.exit),
        )
    }
}

/// 开仓前等待两项预热。持仓后独立判断退出，入场信号缺失不会阻止退出。
pub fn dual_action(ctx: &InstrumentContext<'_>) -> StrategyResult<LongAction> {
    let conditions = DualSignals::new(ctx.params)?;
    let (enter, leave) = conditions.triggers(
        ctx.factors.get("entry_signal")?,
        ctx.factors.get("exit_signal")?,
    );
    let holding = ctx
        .position
        .is_some_and(|p| p.side() == OnlyPositionSide::Long);
    long_when(
        ctx,
        !holding && ctx.open_orders.is_empty() && enter,
        (holding || !ctx.open_orders.is_empty()) && leave,
    )
}

#[cfg(test)]
#[test]
fn dual_thresholds_are_independent_and_skip_missing_values() {
    use StrategyParameter::{Decimal, Integer};
    let mut params = BTreeMap::from([
        ("entry_direction".into(), Integer(-1)),
        ("exit_direction".into(), Integer(1)),
        ("open_threshold".into(), Decimal("-5".parse().unwrap())),
        ("close_threshold".into(), Decimal("2".parse().unwrap())),
    ]);
    let d = DualSignals::new(&params).unwrap();
    let low = "-6".parse().unwrap();
    let high = "3".parse().unwrap();
    assert_eq!(d.triggers(Some(&low), Some(&high)), (true, true));
    assert_eq!(d.triggers(None, Some(&high)), (false, true));
    assert_eq!(d.triggers(Some(&low), None), (false, false));
    assert_eq!(d.triggers(Some(d.entry.0), Some(d.exit.0)), (false, false));
    params.insert("entry_direction".into(), Integer(0));
    assert!(DualSignals::new(&params).is_err());
    params.remove("exit_direction");
    assert!(DualSignals::new(&params).is_err());
}

pub fn threshold_action(ctx: &InstrumentContext<'_>) -> StrategyResult<LongAction> {
    let bounds = thresholds(ctx.params)?;
    let (open, close) = ctx
        .factors
        .get("signal")?
        .map(|v| bounds.compare(v))
        .unwrap_or_default();
    long_when(ctx, open, close)
}

/// 只使用当前可见值。组合计算失败不能作为零值处理。
pub fn long_action<E>(
    ctx: &InstrumentContext<'_>,
    combine: impl FnOnce(&[(String, String)]) -> Result<String, E>,
) -> StrategyResult<LongAction> {
    let bounds = blend_thresholds(ctx.params)?;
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
    let Some(inputs) = inputs.filter(|_| {
        ctx.open_orders.is_empty()
            || ctx.should_observe_exit()
            || matches!(
                ctx.params.get("cancel_on_reverse"),
                Some(StrategyParameter::Integer(1))
            )
    }) else {
        return long_when(ctx, false, false);
    };
    let signal: OnlyDecimal = combine(&inputs)
        .map_err(|_| StrategyError::InvalidInput("invalid weighted signal"))?
        .parse()?;
    let (open, close) = match bounds {
        Some(b) => b.compare(&signal),
        None => (
            !signal.is_zero() && !signal.is_negative(),
            signal.is_negative(),
        ),
    };
    long_when(ctx, open, close)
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
            reduces_exposure: true,
            status: OpenOrderStatus::Unknown,
            filled_quantity: "0".parse().unwrap(),
            remaining_quantity: None,
        }];
        let mut ctx = InstrumentContext {
            previous_factors: None,
            condition_triggers: None,
            limit_basis: None,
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
        let mut custom = params.clone();
        custom.insert("signal_direction".into(), Integer(-1));
        assert!(blend_thresholds(&custom).is_err());
        custom.insert(
            "open_threshold".into(),
            StrategyParameter::Decimal("-2".parse().unwrap()),
        );
        custom.insert(
            "close_threshold".into(),
            StrategyParameter::Decimal("1".parse().unwrap()),
        );
        ctx.params = &custom;
        ctx.position = None;
        ctx.open_orders = &[];
        assert!(matches!(action(&ctx, "-2"), Ok(LongAction::Hold)));
        assert!(matches!(action(&ctx, "-2.1"), Ok(LongAction::Open)));
        ctx.position = Some(&position);
        assert!(matches!(action(&ctx, "1"), Ok(LongAction::Hold)));
        assert!(matches!(action(&ctx, "1.01"), Ok(LongAction::Close(_))));
        custom.insert("signal_direction".into(), Integer(1));
        assert!(blend_thresholds(&custom).is_err());
    }

    #[test]
    fn thresholds_respect_boundaries_missing_values_and_pending_orders() {
        use crate::callback::{
            AccountSummary, DecisionTime, MissingFactor, OpenOrder, OpenOrderStatus,
            StrategyFactors,
        };
        use onlyalpha_domain::{
            identifiers::OnlyInstrumentId, strategy::ReadonlyPosition, time::OnlyTimestamp,
        };
        let at = OnlyTimestamp::from_unix_nanos(60_000_000_000_i64.into());
        let cash: OnlyDecimal = "100".parse().unwrap();
        let instrument: OnlyInstrumentId = "A.X".parse().unwrap();
        let position =
            ReadonlyPosition::new(instrument.clone(), "0.07".parse().unwrap(), None).unwrap();
        let params = BTreeMap::from([
            (
                "open_threshold".into(),
                StrategyParameter::Decimal("2".parse().unwrap()),
            ),
            (
                "close_threshold".into(),
                StrategyParameter::Decimal("-1".parse().unwrap()),
            ),
        ]);
        let pending = [OpenOrder {
            request_id: "previous".parse().unwrap(),
            instrument: instrument.clone(),
            side: OnlyOrderSide::Sell,
            reduces_exposure: true,
            status: OpenOrderStatus::Unknown,
            filled_quantity: "0".parse().unwrap(),
            remaining_quantity: None,
        }];
        let decide = |raw: Option<&str>, long: bool, blocked: bool| {
            let value = raw.map_or(StrategyFactor::Missing(MissingFactor::Warmup), |s| {
                StrategyFactor::Value(s.parse().unwrap())
            });
            let factors = StrategyFactors::new(BTreeMap::from([("signal".into(), value)]));
            threshold_action(&InstrumentContext {
                previous_factors: None,
                condition_triggers: None,
                limit_basis: None,
                time: DecisionTime {
                    as_of: &at,
                    visible_until: &at,
                    calendar_version: "controlled",
                },
                instrument: &instrument,
                factors: &factors,
                position: long.then_some(&position),
                open_orders: if blocked { &pending } else { &[] },
                account: AccountSummary {
                    timestamp: &at,
                    cash_available: &cash,
                    total_equity: &cash,
                },
                params: &params,
            })
            .unwrap()
        };
        for raw in [None, Some("2"), Some("0"), Some("-1")] {
            for long in [false, true] {
                assert!(matches!(decide(raw, long, false), LongAction::Hold));
            }
        }
        assert!(matches!(
            decide(Some("2.000000000001"), false, false),
            LongAction::Open
        ));
        assert!(
            matches!(decide(Some("-1.000000000001"),true,false),LongAction::Close(q) if &q==position.quantity())
        );
        assert!(matches!(decide(Some("3"), false, true), LongAction::Hold));
        assert!(matches!(decide(Some("-2"), true, true), LongAction::Hold));
        let mut inverse = params.clone();
        inverse.insert("signal_direction".into(), StrategyParameter::Integer(-1));
        assert!(thresholds(&inverse).is_err());
        inverse.insert(
            "open_threshold".into(),
            StrategyParameter::Decimal("-2".parse().unwrap()),
        );
        let low = thresholds(&inverse).unwrap();
        for (v, expected) in [
            ("-3", (true, false)),
            ("-2", (false, false)),
            ("-1", (false, false)),
            ("0", (false, true)),
        ] {
            assert_eq!(low.compare(&v.parse().unwrap()), expected);
        }
    }
}
