//! 单标的开仓预算。金额按最终委托价换算整手数，资金、保证金和交易规则仍由执行端校验。
use crate::callback::{InstrumentContext, StrategyError, StrategyParameter, StrategyResult};
use crate::management::Management;
use onlyalpha_domain::{
    enums::OnlyOrderSide,
    numeric::{OnlyDecimal, only_divide, only_multiply, only_remainder, only_subtract},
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

impl StrategyParameter {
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
