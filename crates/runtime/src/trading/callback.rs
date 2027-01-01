use super::{NamedFactorExpr, Result, TradingEngine, boundary, error};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyOrderSide, OnlyOrderStatus, OnlyOrderType, OnlyTimeInForce},
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_subtract},
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState, ReadonlyPosition},
    trading::OnlyPositionSide,
    value::OnlyQuantity,
};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, DecisionTime, InstrumentContext, InstrumentDecision, MissingFactor,
        OpenOrder, OpenOrderStatus, StrategyFactor, StrategyFactors, StrategySchedule,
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
            return Self::bound_expression_sha256(self.expression.expr());
        }
        onlyalpha_execution::digest(self.expression.expr().canonical().as_bytes())
    }

    /// 为已绑定的独立资产生成策略输入摘要，供认证结果和实际回调共用。
    pub fn bound_expression_sha256(
        expr: &onlyalpha_calculation::factor_expr::FactorExpr,
    ) -> String {
        let binding = serde_json::json!({
            "domain": "onlyalpha.runtime.bound_factor_asset",
            "schema_version": 1,
            "asset_fingerprint": expr.fingerprint(),
        });
        onlyalpha_execution::digest(&onlyalpha_json::compact_bytes(&binding))
    }
}

struct PreviousMinute {
    instrument: OnlyInstrumentId,
    time: onlyalpha_domain::time::OnlyTimestamp,
    factors: Option<StrategyFactors>,
}

// 两个分钟模型按整单撮合。单标的每次回调至多提出一张委托，下一次决策前处理受理回报。
// 原生策略可继续提出新的减仓。提案被拒时，已受理的其他订单仍需按原订单号跟踪。
struct Reduction {
    reason: &'static str,
    quantity: OnlyDecimal,
}

#[derive(Default)]
struct Reductions {
    proposed: Option<Reduction>,
    accepted: BTreeMap<String, Reduction>,
    last_fill: Option<onlyalpha_strategy::reentry::ClosingFill>,
}

/// 在统一事件因子引擎与冻结的单标的策略端口之间装配同一份输入契约。
pub struct InstrumentCallback<'a> {
    closing: std::cell::RefCell<Reductions>,
    previous: std::cell::RefCell<Option<PreviousMinute>>,
    condition_clock: std::cell::RefCell<onlyalpha_strategy::conditions::ConditionClock>,
    management: Option<(
        onlyalpha_strategy::management::Management,
        std::cell::RefCell<onlyalpha_strategy::management::OrderClock>,
    )>,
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
            closing: Default::default(),
            factors: bound,
            previous: Default::default(),
            condition_clock: Default::default(),
            management: None,
        })
    }

    pub(super) fn with_order_management(
        mut self,
        mode: onlyalpha_strategy::management::ExitMode,
    ) -> Result<Self> {
        let rules = onlyalpha_strategy::management::Management::parse(self.definition().params())
            .map_err(boundary)?;
        if rules != Default::default() {
            self.management = Some((
                rules,
                std::cell::RefCell::new(onlyalpha_strategy::management::OrderClock::new(mode)),
            ));
        }
        Ok(self)
    }

    pub(super) fn strategy(&self) -> &dyn CallbackStrategy {
        self.strategy
    }

    pub(super) fn track_exit(
        &self,
        intent: Option<&OrderIntent>,
        position: Option<&ReadonlyPosition>,
    ) {
        let Some((_, clock)) = self
            .management
            .as_ref()
            .filter(|(r, _)| r.reentry.tracks_exit())
        else {
            return;
        };
        let mut pending = self.closing.borrow_mut();
        pending.proposed = intent.zip(position).and_then(|(order, p)| {
            let reduces = if let Some(execution) = order.execution_intent() {
                execution.reduces_exposure()
            } else {
                order.side() == OnlyOrderSide::Sell
            };
            if !reduces || p.instrument() != order.instrument() {
                return None;
            }
            Some(Reduction {
                reason: clock.borrow().managed_exit().unwrap_or("signal-exit"),
                quantity: order.quantity().or(order.contract_quantity())?.clone(),
            })
        });
    }

    pub(super) fn observe_applied_venue(&self, fact: &onlyalpha_broker::Fact) -> Result<()> {
        let mut pending = self.closing.borrow_mut();
        if pending.proposed.is_none() && pending.accepted.is_empty() {
            return Ok(());
        }
        let raw = fact.record();
        let payload = &raw["payload"];
        let Some(id) = payload["order"].as_str() else {
            return Ok(());
        };
        match raw["kind"].as_str() {
            Some("ACCEPTED") => {
                if let Some(sell) = pending.proposed.take() {
                    pending.accepted.insert(id.to_owned(), sell);
                }
            }
            Some("TRADE") => {
                if let Some(sell) = pending.accepted.remove(id) {
                    let fill =
                        onlyalpha_domain::execution::OnlyOrderFill::from_record(&payload["fill"])
                            .map_err(boundary)?;
                    if fill.quantity().value() != &sell.quantity {
                        return Err(error("CALLBACK_CLOSING_QUANTITY"));
                    }
                    pending.last_fill = Some(onlyalpha_strategy::reentry::ClosingFill {
                        price: fill.price().value().clone(),
                        reason: sell.reason.to_owned(),
                    });
                }
            }
            Some("REJECTED" | "CANCELLED" | "EXPIRED") => {
                pending.accepted.remove(id);
            }
            _ => {}
        }
        Ok(())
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
        self.on_bar_with_limits(time, instrument, factors, account, open_orders, None)
    }

    pub fn on_bar_with_limits(
        &self,
        time: DecisionTime<'_>,
        instrument: &OnlyInstrumentId,
        factors: &StrategyFactors,
        account: &ReadonlyAccountState,
        open_orders: &[OpenOrder],
        limit_basis: Option<onlyalpha_strategy::limits::LimitBasis<'_>>,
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
        let mut previous = self.previous.borrow_mut();
        let adjacent = previous.as_ref().filter(|p| {
            &p.instrument == instrument
                && time.as_of.unix_nanos() - p.time.unix_nanos() == 60_000_000_000i64.into()
        });
        let previous_factors = adjacent.and_then(|p| p.factors.as_ref());
        let plan = match definition.params().get("conditions") {
            Some(onlyalpha_strategy::callback::StrategyParameter::Conditions(c)) => Some(c),
            _ => None,
        };
        let position = account
            .positions()
            .iter()
            .find(|p| p.instrument() == instrument);
        let mut management = self
            .management
            .as_ref()
            .map(|(rules, clock)| (*rules, clock.borrow_mut()));
        let reentry = if let Some((rules, clock)) = &mut management
            && rules.reentry.tracks_exit()
        {
            // 仍有余仓的减仓成交不跨柱保留。同柱多笔减仓以实际归零的最后一笔为准。
            let exit = self
                .closing
                .borrow_mut()
                .last_fill
                .take()
                .filter(|_| position.is_none());
            let cost = position
                .map(|p| {
                    p.average_cost()
                        .ok_or_else(|| error("CALLBACK_POSITION_COST"))
                })
                .transpose()?;
            clock
                .prepare_reentry(
                    *rules,
                    i64::try_from(time.as_of.unix_nanos()).map_err(boundary)?,
                    limit_basis
                        .as_ref()
                        .ok_or_else(|| error("CALLBACK_REENTRY_CLOSE"))?
                        .close,
                    cost,
                    exit,
                )
                .map_err(boundary)?
        } else {
            None
        };
        let condition_triggers = if let Some(rules) = plan {
            let mut clock = self.condition_clock.borrow_mut();
            if adjacent.is_none() {
                if previous
                    .as_ref()
                    .is_some_and(|p| &p.instrument == instrument)
                {
                    clock.interrupt_sequence();
                } else {
                    *clock = Default::default();
                }
            }
            Some(
                clock
                    .advance_for_entry(
                        rules,
                        factors,
                        previous_factors,
                        position.is_some(),
                        false,
                        reentry,
                    )
                    .map_err(boundary)?
                    .triggers,
            )
        } else {
            None
        };
        let context = InstrumentContext {
            condition_triggers,
            previous_factors,
            limit_basis,
            time,
            instrument,
            factors,
            position,
            open_orders,
            account: account.into(),
            params: definition.params(),
        };
        let decision = self.strategy.on_bar(&context).map_err(boundary)?;
        let decision = if let Some((rules, mut clock)) = management {
            clock.apply(rules, &context, decision).map_err(boundary)?
        } else if decision.cancel_reason().is_some() {
            return Err(error("TRADING_CANCEL_UNAVAILABLE"));
        } else {
            decision
        };
        if let Some(plan) = plan {
            *previous = Some(PreviousMinute {
                instrument: instrument.clone(),
                time: context.time.as_of.clone(),
                factors: plan.needs_previous().then(|| factors.clone()),
            });
        }
        Ok(decision)
    }
}

pub fn long_target_intent(
    decision: &InstrumentDecision,
    instrument: &OnlyInstrumentId,
    position: Option<&ReadonlyPosition>,
    quantity_precision: u8,
    decision_identity: &str,
) -> Result<Option<OrderIntent>> {
    let (side, quantity) =
        match long_target_gap(decision, instrument, position, quantity_precision, &[])? {
            CashTarget::Unchanged => return Ok(None),
            CashTarget::Blocked(reason) => return Err(error(reason)),
            CashTarget::Change(side, quantity) => (side, quantity),
        };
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

#[derive(Debug, PartialEq)]
pub(super) enum CashTarget {
    Unchanged,
    Blocked(&'static str),
    Change(OnlyOrderSide, OnlyQuantity),
}

/// 已成交的部分已计入持仓。只扣除同向、仍能确认的未成交量。
pub(super) fn long_target_gap(
    decision: &InstrumentDecision,
    instrument: &OnlyInstrumentId,
    position: Option<&ReadonlyPosition>,
    quantity_precision: u8,
    open_orders: &[OpenOrder],
) -> Result<CashTarget> {
    if decision.order_intent().is_some() {
        return Err(error("CALLBACK_CONTRACT_ORDER_UNSUPPORTED"));
    }
    let Some(target) = decision.quantity() else {
        return Ok(CashTarget::Unchanged);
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
    let (side, delta) = if target == held && open_orders.is_empty() {
        return Ok(CashTarget::Unchanged);
    } else if target > held {
        (OnlyOrderSide::Buy, only_subtract(target, held))
    } else {
        (OnlyOrderSide::Sell, only_subtract(held, target))
    };
    let mut quantity =
        OnlyQuantity::new(delta.map_err(boundary)?, quantity_precision).map_err(boundary)?;
    for order in open_orders {
        let (
            OpenOrderStatus::Known(OnlyOrderStatus::Accepted | OnlyOrderStatus::PartiallyFilled),
            Some(remaining),
        ) = (order.status, order.remaining_quantity.as_ref())
        else {
            return Ok(CashTarget::Blocked("CALLBACK_OPEN_ORDER_UNRESOLVED"));
        };
        if order.instrument != *instrument
            || order.side != side
            || remaining.is_zero()
            || remaining.is_negative()
            || remaining > quantity.value()
        {
            return Ok(CashTarget::Blocked("CALLBACK_OPEN_ORDER_CONFLICT"));
        }
        let pending = OnlyQuantity::new(remaining.clone(), quantity_precision).map_err(boundary)?;
        quantity = quantity.checked_subtract(&pending).map_err(boundary)?;
    }
    Ok(if quantity.value().is_zero() {
        CashTarget::Unchanged
    } else {
        CashTarget::Change(side, quantity)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode,
    };

    fn order(side: OnlyOrderSide, remaining: &str) -> OpenOrder {
        OpenOrder {
            request_id: "target-order".parse().unwrap(),
            instrument: "BTCUSDT.X".parse().unwrap(),
            side,
            reduces_exposure: side == OnlyOrderSide::Sell,
            status: OpenOrderStatus::Known(OnlyOrderStatus::Accepted),
            filled_quantity: "0".parse().unwrap(),
            remaining_quantity: Some(remaining.parse().unwrap()),
        }
    }

    fn gap(target: &str, orders: &[OpenOrder]) -> Result<CashTarget> {
        let instrument: OnlyInstrumentId = "BTCUSDT.X".parse().unwrap();
        let position =
            ReadonlyPosition::new(instrument.clone(), "6".parse().unwrap(), None).unwrap();
        let decision =
            InstrumentDecision::target_quantity(target.parse().unwrap(), "resize").unwrap();
        long_target_gap(&decision, &instrument, Some(&position), 2, orders)
    }

    #[test]
    fn cash_targets_deduct_only_unfilled_same_side_quantity() {
        use OnlyOrderSide::{Buy, Sell};
        let qty = |s: &str| OnlyQuantity::new(s.parse().unwrap(), 2).unwrap();
        assert_eq!(
            gap("10", &[order(Buy, "4")]).unwrap(),
            CashTarget::Unchanged
        );
        let partial = OpenOrder {
            status: OpenOrderStatus::Known(OnlyOrderStatus::PartiallyFilled),
            filled_quantity: "2".parse().unwrap(),
            ..order(Buy, "2")
        };
        assert_eq!(
            gap("10", &[partial]).unwrap(),
            CashTarget::Change(Buy, qty("2"))
        );
        assert_eq!(
            gap("2", &[order(Sell, "1")]).unwrap(),
            CashTarget::Change(Sell, qty("3"))
        );
        assert_eq!(gap("0", &[]).unwrap(), CashTarget::Change(Sell, qty("6")));
        assert!(gap("6.001", &[]).is_err());
    }

    #[test]
    fn conflicting_or_unconfirmed_orders_block_the_target_until_reconciled() {
        use OnlyOrderSide::{Buy, Sell};
        for order in [
            OpenOrder {
                status: OpenOrderStatus::Unknown,
                ..order(Buy, "1")
            },
            OpenOrder {
                status: OpenOrderStatus::Known(OnlyOrderStatus::PendingCancel),
                ..order(Buy, "1")
            },
            OpenOrder {
                remaining_quantity: None,
                ..order(Buy, "1")
            },
        ] {
            assert_eq!(
                gap("8", &[order]).unwrap(),
                CashTarget::Blocked("CALLBACK_OPEN_ORDER_UNRESOLVED")
            );
        }
        for (target, order) in [
            ("6", order(Buy, "1")),
            ("7", order(Sell, "1")),
            ("7", order(Buy, "2")),
            ("7", order(Buy, "0")),
            (
                "7",
                OpenOrder {
                    instrument: "OTHER.X".parse().unwrap(),
                    ..order(Buy, "1")
                },
            ),
        ] {
            assert_eq!(
                gap(target, &[order]).unwrap(),
                CashTarget::Blocked("CALLBACK_OPEN_ORDER_CONFLICT")
            );
        }
        let hold = InstrumentDecision::hold("pending").unwrap();
        let unknown = OpenOrder {
            status: OpenOrderStatus::Unknown,
            ..order(Buy, "1")
        };
        let instrument = unknown.instrument.clone();
        assert_eq!(
            long_target_gap(&hold, &instrument, None, 2, &[unknown]).unwrap(),
            CashTarget::Unchanged
        );
    }

    #[test]
    fn cash_target_without_frozen_limit_remains_a_market_order() {
        let decision = InstrumentDecision::target_quantity("2".parse().unwrap(), "buy").unwrap();
        let intent = long_target_intent(&decision, &"BTCUSDT.X".parse().unwrap(), None, 2, "test")
            .unwrap()
            .unwrap();
        assert_eq!(intent.side(), OnlyOrderSide::Buy);
        assert_eq!(intent.order_type(), OnlyOrderType::Market);
        assert_eq!(intent.limit_price(), None);
        assert_eq!(intent.quantity(), Some(&"2".parse().unwrap()));
    }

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
