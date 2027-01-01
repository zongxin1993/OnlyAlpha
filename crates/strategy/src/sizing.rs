//! 单标的开仓预算。金额按最终委托价换算整手数，资金、保证金和交易规则仍由执行端校验。
use crate::callback::{
    InstrumentContext, InstrumentDecision, StrategyError, StrategyParameter, StrategyResult,
};
use crate::management::Management;
use onlyalpha_domain::{
    enums::OnlyOrderSide,
    market_rules::OnlyStaticLimitRules,
    numeric::{OnlyDecimal, only_divide, only_multiply, only_remainder, only_subtract},
    strategy::OrderIntent,
};
const INVALID: StrategyError = StrategyError::InvalidDefinition("invalid order size");
fn positive(value: &OnlyDecimal) -> bool {
    !value.is_zero() && !value.is_negative()
}

/// 预算换算后，零手或无法按目标精度无损表达的数量不得生成委托。
pub fn opening_hold_reason(quantity: &OnlyDecimal) -> Option<&'static str> {
    if quantity.is_zero() {
        Some("size-below-step")
    } else if crate::callback::canonical_decimal(quantity).is_none() {
        Some("size-out-of-range")
    } else {
        None
    }
}

/// 订单准入前的计划。预算为名义金额或风险金额，固定数量没有金额预算。
#[derive(Debug)]
pub struct AdjustedSize {
    pub budget: Option<OnlyDecimal>,
    pub quantity: OnlyDecimal,
    pub minimum_reason: Option<&'static str>,
}

impl AdjustedSize {
    /// 数量下限优先于目标精度检查，两种模式均返回维持原因。
    pub fn hold_reason(&self) -> Option<&'static str> {
        if self.minimum_reason.is_some() {
            Some("size-reduced-below-minimum")
        } else {
            opening_hold_reason(&self.quantity)
        }
    }
}

impl StrategyParameter {
    /// 固定量按数量折算，其余按金额折算，风险模式仍受原名义上限约束。
    pub fn adjusted_size(
        &self,
        bps: i64,
        equity: &OnlyDecimal,
        price: &OnlyDecimal,
        rules: &OnlyStaticLimitRules,
        policy: Management,
        atr: Option<&OnlyDecimal>,
    ) -> StrategyResult<AdjustedSize> {
        if !self.valid_size() || !(1..=10000).contains(&bps) {
            return Err(INVALID);
        }
        if !positive(price) {
            return Err(StrategyError::InvalidInput("invalid order size basis"));
        }
        let step = rules.quantity_step();
        let multiplier = rules.multiplier();
        let scale = |v: &OnlyDecimal| crate::management::scaled(v, bps, "0.0001");
        let (quantity, budget) = if let Self::Decimal(q) = self {
            let raw = scale(q)?;
            let lots = only_subtract(&raw, &only_remainder(&raw, step)?)?;
            (onlyalpha_domain::numeric::only_quantize(&lots, step)?, None)
        } else {
            let risk = self.risk_budget(equity)?;
            let amount = match &risk {
                Some(v) => scale(v)?,
                None => scale(&self.budget(equity)?.ok_or(INVALID)?)?,
            };
            let quantity = if risk.is_some() {
                Self::from_risk_budget(
                    amount.clone(),
                    equity,
                    price,
                    step,
                    multiplier,
                    policy,
                    atr,
                )?
            } else if amount.is_zero() {
                amount.clone()
            } else {
                Self::Notional(amount.clone()).opening_size(equity, price, step, multiplier)?
            };
            (quantity, Some(amount))
        };
        let notional = only_multiply(&quantity, &only_multiply(price, multiplier)?)?;
        let minimum_reason = if quantity.is_zero() {
            Some("BELOW_STEP")
        } else if rules
            .minimum_quantity()
            .as_ref()
            .is_some_and(|min| &quantity < min)
        {
            Some("MINIMUM_QUANTITY")
        } else if rules
            .minimum_notional()
            .as_ref()
            .is_some_and(|min| &notional < min)
        {
            Some("MINIMUM_NOTIONAL")
        } else {
            None
        };
        Ok(AdjustedSize {
            budget,
            quantity,
            minimum_reason,
        })
    }

    pub fn valid_size(&self) -> bool {
        match self {
            Self::Notional(n) | Self::Decimal(n) => positive(n),
            Self::EquityBps(bps) | Self::RiskBps(bps) => (1..=10000).contains(bps),
            _ => false,
        }
    }

    pub fn dynamic_size(&self) -> bool {
        matches!(
            self,
            Self::Notional(_) | Self::EquityBps(_) | Self::RiskBps(_)
        )
    }

    pub fn budget(&self, equity: &OnlyDecimal) -> StrategyResult<Option<OnlyDecimal>> {
        if !self.valid_size() {
            return Err(INVALID);
        }
        match self {
            Self::Notional(n) => Ok(Some(n.clone())),
            Self::EquityBps(bps) => {
                if equity.is_negative() || equity.is_zero() {
                    return Ok(Some("0".parse()?));
                }
                let ratio = only_multiply(&bps.to_string().parse()?, &"0.0001".parse()?)?;
                Ok(Some(only_multiply(equity, &ratio)?))
            }
            Self::Decimal(_) => Ok(None),
            _ => Err(INVALID),
        }
    }

    pub fn risk_budget(&self, equity: &OnlyDecimal) -> StrategyResult<Option<OnlyDecimal>> {
        match self {
            Self::RiskBps(n) => Self::EquityBps(*n).budget(equity),
            _ => Ok(None),
        }
    }
    /// 风险手数和名义金额上限分别向下取整。两者取小，不能因反算价格多下单。
    pub fn managed_size(
        &self,
        equity: &OnlyDecimal,
        price: &OnlyDecimal,
        step: &OnlyDecimal,
        multiplier: &OnlyDecimal,
        policy: Management,
        atr: Option<&OnlyDecimal>,
    ) -> StrategyResult<OnlyDecimal> {
        let Some(budget) = self.risk_budget(equity)? else {
            return self.opening_size(equity, price, step, multiplier);
        };
        Self::from_risk_budget(budget, equity, price, step, multiplier, policy, atr)
    }
    fn from_risk_budget(
        budget: OnlyDecimal,
        equity: &OnlyDecimal,
        price: &OnlyDecimal,
        step: &OnlyDecimal,
        multiplier: &OnlyDecimal,
        policy: Management,
        atr: Option<&OnlyDecimal>,
    ) -> StrategyResult<OnlyDecimal> {
        let distance = policy
            .distance(price, atr)?
            .filter(|v| positive(v) && v < price)
            .ok_or(INVALID)?;
        let cap = Self::EquityBps(policy.max_position_bps.unwrap_or(10000))
            .opening_size(equity, price, step, multiplier)?;
        if budget.is_zero() {
            return Ok(budget);
        }
        let quantity = Self::Notional(budget).opening_size(equity, &distance, step, multiplier)?;
        Ok(if quantity < cap { quantity } else { cap })
    }
    /// 先取余数再除，避免临界值四舍五入成多一手。零表示不足一个数量步长。
    pub fn opening_size(
        &self,
        equity: &OnlyDecimal,
        price: &OnlyDecimal,
        step: &OnlyDecimal,
        multiplier: &OnlyDecimal,
    ) -> StrategyResult<OnlyDecimal> {
        let Some(amount) = self.budget(equity)? else {
            return match self {
                Self::Decimal(n) => Ok(n.clone()),
                _ => Err(INVALID),
            };
        };
        if !positive(price) || !positive(step) || !positive(multiplier) {
            return Err(StrategyError::InvalidInput("invalid order size basis"));
        }
        let lot_cost = only_multiply(&only_multiply(price, multiplier)?, step)?;
        let spend = only_subtract(&amount, &only_remainder(&amount, &lot_cost)?)?;
        let lots = only_divide(&spend, &lot_cost)?;
        only_multiply(&lots, step).map_err(Into::into)
    }
}
impl InstrumentContext<'_> {
    /// 只调整已通过策略开仓限制的净多买入。原生作者自定数量时以其原意图为准。
    pub(crate) fn reduce_opening(
        &self,
        decision: &InstrumentDecision,
        bps: i64,
        policy: Management,
        atr: Option<&OnlyDecimal>,
    ) -> StrategyResult<InstrumentDecision> {
        let invalid = StrategyError::InvalidDecision("invalid sized opening");
        let grid = self
            .limit_basis
            .and_then(|b| b.rules)
            .filter(|r| r.instrument_id() == self.instrument)
            .ok_or(INVALID)?;
        let (key, quantity, price) = if let Some(intent) = decision.order_intent() {
            if intent.instrument() != self.instrument || intent.side() != OnlyOrderSide::Buy {
                return Err(invalid);
            }
            (
                "quantity",
                intent.contract_quantity().ok_or(INVALID)?,
                intent.limit_price().ok_or(INVALID)?.clone(),
            )
        } else {
            (
                "target_quantity",
                decision.quantity().ok_or(INVALID)?,
                self.limit_price(OnlyOrderSide::Buy)?,
            )
        };
        let actual = StrategyParameter::Decimal(quantity.clone());
        let equity = self.account.total_equity;
        // 取整后的计划量可能恰好等于作者显式提交的手数，不能据此反推预算来源。
        let plan = if decision.planned_open {
            self.params.get(key).ok_or(INVALID)?
        } else {
            &actual
        };
        let adjusted = plan.adjusted_size(bps, equity, &price, grid, policy, atr)?;
        if let Some(reason) = adjusted.hold_reason() {
            return InstrumentDecision::hold(reason);
        }
        if &adjusted.quantity > quantity {
            return Err(invalid);
        }
        if let Some(intent) = decision.order_intent() {
            InstrumentDecision::contract_order(OrderIntent::contract_limit(
                intent.instrument().clone(),
                intent.execution_intent().ok_or(INVALID)?.clone(),
                adjusted.quantity,
                price,
                intent.time_in_force(),
                intent.reason_code(),
            )?)
        } else {
            InstrumentDecision::target_quantity(adjusted.quantity, decision.reason())
        }
    }

    pub fn opening_block(&self) -> StrategyResult<Option<&'static str>> {
        let policy = Management::parse(self.params)?;
        if !policy.uses_atr() {
            return Ok(None);
        }
        policy.entry_block(
            &self.limit_price(OnlyOrderSide::Buy)?,
            self.factors.get("atr")?,
        )
    }
    pub fn opening_quantity(&self, key: &str) -> StrategyResult<OnlyDecimal> {
        let size = self.params.get(key).ok_or(INVALID)?;
        if let StrategyParameter::Decimal(q) = size
            && positive(q)
        {
            return Ok(q.clone());
        }
        let rules = self
            .limit_basis
            .and_then(|b| b.rules)
            .ok_or(StrategyError::InvalidInput("missing frozen lot rules"))?;
        if rules.instrument_id() != self.instrument {
            return Err(StrategyError::InvalidInput("unrelated lot rules"));
        }
        let policy = Management::parse(self.params)?;
        size.managed_size(
            self.account.total_equity,
            &self.limit_price(OnlyOrderSide::Buy)?,
            rules.quantity_step(),
            rules.multiplier(),
            policy,
            if policy.uses_atr() {
                self.factors.get("atr")?
            } else {
                None
            },
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn risk_distance_multiplier_and_cap_are_independent_limits() {
        let d = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let risk = StrategyParameter::RiskBps(100);
        let fixed = Management {
            stop_loss_bps: Some(250),
            ..Default::default()
        };
        let atr = Management {
            stop_atr_milli: Some(1500),
            ..Default::default()
        };
        let size = |rules, vol| {
            risk.managed_size(&d("1000"), &d("100"), &d("0.3"), &d("2"), rules, vol)
                .unwrap()
        };
        assert_eq!(size(fixed, None), d("1.8"));
        let vol = d("2");
        assert_eq!(size(atr, Some(&vol)), d("1.5"));
        assert_eq!(
            size(
                Management {
                    max_position_bps: Some(1000),
                    ..fixed
                },
                None
            ),
            d("0.3")
        );
        assert_eq!(
            size(
                Management {
                    stop_loss_bps: Some(1),
                    ..fixed
                },
                None
            ),
            d("4.8")
        );
        assert_eq!(
            atr.entry_block(&d("100"), None).unwrap(),
            Some("atr-not-ready")
        );
        assert_eq!(
            atr.entry_block(&d("100"), Some(&d("0"))).unwrap(),
            Some("atr-not-ready")
        );
        assert_eq!(
            atr.entry_block(&d("100"), Some(&d("70"))).unwrap(),
            Some("invalid-stop-distance")
        );
        assert!(
            risk.managed_size(&d("10"), &d("100"), &d("1"), &d("1"), atr, None)
                .is_err()
        );
    }
    #[test]
    fn budget_and_target_have_separate_precision_limits() {
        let n = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let quantity = StrategyParameter::Notional(n("9999999999999999999999999999"))
            .opening_size(&n("1000"), &n("60000"), &n("0.00001"), &n("1"))
            .unwrap();
        assert_eq!(opening_hold_reason(&quantity), Some("size-out-of-range"));
        assert_eq!(
            opening_hold_reason(&n("99999999999999999999999.99999")),
            None
        );
        assert_eq!(opening_hold_reason(&n("0")), Some("size-below-step"));
    }

    #[test]
    fn lots_are_floored_after_multiplier_and_equity_is_read_each_time() {
        let n = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let size = |q: StrategyParameter, equity: &str| {
            q.opening_size(&n(equity), &n("12.5"), &n("0.3"), &n("2"))
                .unwrap()
        };
        assert_eq!(
            size(StrategyParameter::Notional(n("14.999999999999")), "100"),
            n("0.3")
        );
        assert_eq!(size(StrategyParameter::Notional(n("15")), "100"), n("0.6"));
        assert_eq!(size(StrategyParameter::EquityBps(2000), "100"), n("0.6"));
        assert_eq!(size(StrategyParameter::EquityBps(2000), "120"), n("0.9"));
        assert_eq!(size(StrategyParameter::EquityBps(2000), "1"), n("0"));
        assert_eq!(size(StrategyParameter::EquityBps(10000), "-1"), n("0"));
        for bps in [0, -1, 10001] {
            assert!(!StrategyParameter::EquityBps(bps).valid_size());
        }
    }
}
