use super::{NamedFactorExpr, Result, TradingEngine, boundary, error};
use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyOrderType, OnlyTimeInForce},
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_subtract},
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState, ReadonlyPosition},
    trading::OnlyPositionSide,
    value::OnlyQuantity,
};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, DecisionTime, InstrumentContext, InstrumentDecision, MissingFactor,
        OpenOrder, StrategyFactor, StrategyFactors, StrategySchedule,
    },
    definition::StrategyDefinition,
};
use std::collections::BTreeMap;

pub struct FrozenFactor {
    pub revision: String,
    pub expression: NamedFactorExpr,
}

impl FrozenFactor {
    pub fn expression_sha256(&self) -> String {
        if let Some(group) = self.expression.group_fingerprint() {
            let binding = serde_json::json!({
                "schema_version": 1,
                "factor_group": group,
                "expression_fingerprint": self.expression.expr().fingerprint(),
            });
            return onlyalpha_execution::digest(&onlyalpha_json::compact_bytes(&binding));
        }
        if self.expression.bound_asset {
            let binding = serde_json::json!({
                "domain": "onlyalpha.runtime.bound_factor_asset",
                "schema_version": 1,
                "asset_fingerprint": self.expression.expr().fingerprint(),
            });
            return onlyalpha_execution::digest(&onlyalpha_json::compact_bytes(&binding));
        }
        onlyalpha_execution::digest(self.expression.expr().canonical().as_bytes())
    }
}

/// 在统一事件因子引擎与冻结的单标的策略端口之间装配同一份输入契约。
pub struct InstrumentCallback<'a> {
    strategy: &'a dyn CallbackStrategy,
    factors: BTreeMap<&'a str, &'a FrozenFactor>,
}

impl<'a> InstrumentCallback<'a> {
    pub fn new(strategy: &'a dyn CallbackStrategy, factors: &'a [FrozenFactor]) -> Result<Self> {
        Self::new_with_schedule(strategy, factors, StrategySchedule::InstrumentBarClose)
    }

    pub(super) fn new_with_schedule(
        strategy: &'a dyn CallbackStrategy,
        factors: &'a [FrozenFactor],
        schedule: StrategySchedule,
    ) -> Result<Self> {
        let definition = strategy.definition();
        if definition.schedule() != schedule {
            return Err(error("CALLBACK_SCHEDULE"));
        }
        let mut bound = BTreeMap::new();
        for factor in factors {
            let alias = factor.expression.name();
            let expected = definition
                .factors()
                .get(alias)
                .ok_or_else(|| error("CALLBACK_FACTOR_BINDING"))?;
            if expected.revision != factor.revision
                || expected.expression_sha256 != factor.expression_sha256()
                || bound.insert(alias, factor).is_some()
            {
                return Err(error("CALLBACK_FACTOR_BINDING"));
            }
        }
        if bound.len() != definition.factors().len() {
            return Err(error("CALLBACK_FACTOR_BINDING"));
        }
        Ok(Self {
            strategy,
            factors: bound,
        })
    }

    pub(super) fn strategy(&self) -> &dyn CallbackStrategy {
        self.strategy
    }

    pub(super) fn bound_factors(&self) -> Vec<NamedFactorExpr> {
        self.factors
            .values()
            .map(|factor| factor.expression.clone())
            .collect()
    }

    pub fn definition(&self) -> &StrategyDefinition {
        self.strategy.definition()
    }

    pub fn engine(&self, instruments: Vec<OnlyInstrumentId>) -> Result<TradingEngine> {
        TradingEngine::with_factors(instruments, self.bound_factors())
    }

    /// An absent result after warmup does not identify which operator or observation caused it.
    pub fn factor_values(
        &self,
        values: &[NamedFactor],
        observations: usize,
    ) -> Result<StrategyFactors> {
        let mut factors = BTreeMap::new();
        for value in values {
            let factor = self
                .factors
                .get(value.name())
                .ok_or_else(|| error("CALLBACK_FACTOR_BINDING"))?;
            let value_kind = match value.value() {
                Some(value) => StrategyFactor::Value(value.clone()),
                None if observations < factor.expression.expr().minimum_observations() => {
                    StrategyFactor::Missing(MissingFactor::Warmup)
                }
                None => StrategyFactor::Missing(MissingFactor::MissingObservation),
            };
            if factors
                .insert(value.name().to_owned(), value_kind)
                .is_some()
            {
                return Err(error("CALLBACK_FACTOR_BINDING"));
            }
        }
        let factors = StrategyFactors::new(factors);
        self.definition()
            .validate_factors(&factors)
            .map_err(boundary)?;
        Ok(factors)
    }

    pub fn on_bar(
        &self,
        time: DecisionTime<'_>,
        instrument: &OnlyInstrumentId,
        factors: &StrategyFactors,
        account: &ReadonlyAccountState,
        open_orders: &[OpenOrder],
    ) -> Result<InstrumentDecision> {
        let definition = self.definition();
        definition
            .validate_context(
                StrategySchedule::InstrumentBarClose,
                &time,
                definition.params(),
            )
            .map_err(boundary)?;
        definition.validate_factors(factors).map_err(boundary)?;
        if account.timestamp() > time.visible_until
            || open_orders
                .iter()
                .any(|order| &order.instrument != instrument)
        {
            return Err(error("CALLBACK_CONTEXT"));
        }
        let context = InstrumentContext {
            time,
            instrument,
            factors,
            position: account
                .positions()
                .iter()
                .find(|position| position.instrument() == instrument),
            open_orders,
            account: account.into(),
            params: definition.params(),
        };
        self.strategy.on_bar(&context).map_err(boundary)
    }
}

pub fn long_target_intent(
    decision: &InstrumentDecision,
    instrument: &OnlyInstrumentId,
    position: Option<&ReadonlyPosition>,
    quantity_precision: u8,
    decision_identity: &str,
) -> Result<Option<OrderIntent>> {
    if decision.order_intent().is_some() {
        return Err(error("CALLBACK_CONTRACT_ORDER_UNSUPPORTED"));
    }
    let Some(target) = decision.quantity() else {
        return Ok(None);
    };
    OnlyQuantity::new(target.clone(), quantity_precision).map_err(boundary)?;
    let zero = "0".parse::<OnlyDecimal>().map_err(boundary)?;
    let held = match position {
        None => &zero,
        Some(position)
            if position.instrument() == instrument
                && position.side() != OnlyPositionSide::Short =>
        {
            position.quantity()
        }
        Some(_) => return Err(error("CALLBACK_POSITION")),
    };
    let (side, delta) = if target == held {
        return Ok(None);
    } else if target > held {
        (OnlyOrderSide::Buy, only_subtract(target, held))
    } else {
        (OnlyOrderSide::Sell, only_subtract(held, target))
    };
    let quantity =
        OnlyQuantity::new(delta.map_err(boundary)?, quantity_precision).map_err(boundary)?;
    OrderIntent::new(
        instrument.clone(),
        side,
        OnlyOrderType::Market,
        quantity.value().clone(),
        None,
        OnlyTimeInForce::Gtc,
        decision_identity,
    )
    .map(Some)
    .map_err(boundary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode,
    };

    #[test]
    fn cash_callback_rejects_an_explicit_contract_order() {
        let instrument: OnlyInstrumentId = "BTCUSDT.X".parse().unwrap();
        let execution = OnlyExecutionIntent::new(
            OnlyOrderSide::Sell,
            OnlyPositionSide::Short,
            OnlyPositionEffect::Open,
            OnlyCloseScope::Any,
            OnlyExposureConstraint::None,
            OnlyPositionMode::Netting,
        )
        .unwrap();
        let order = OrderIntent::contract_limit(
            instrument.clone(),
            execution,
            "1".parse().unwrap(),
            "100".parse().unwrap(),
            OnlyTimeInForce::Gtc,
            "short",
        )
        .unwrap();
        let decision = InstrumentDecision::contract_order(order).unwrap();
        let error = long_target_intent(&decision, &instrument, None, 0, "test").unwrap_err();
        assert_eq!(error.0, "CALLBACK_CONTRACT_ORDER_UNSUPPORTED");
    }
}
