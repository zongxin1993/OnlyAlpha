//! 单标的净多限价策略的可选退出条件。按可见回报计数，不从委托推断成交。
use crate::{
    callback::{
        InstrumentContext, InstrumentDecision, OpenOrderStatus, StrategyError, StrategyParameter,
        StrategyResult,
    },
    weighted::LongAction,
};
use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyOrderStatus},
    identifiers::OnlyOrderRequestId,
    numeric::{OnlyDecimal, only_multiply},
    trading::OnlyPositionSide,
};
use std::collections::BTreeMap;

pub const PARAMETERS: [&str; 7] = [
    "cooldown_bars",
    "trailing_stop_bps",
    "max_pending_bars",
    "cancel_on_reverse",
    "take_profit_bps",
    "stop_loss_bps",
    "max_holding_bars",
];

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Management {
    pub cooldown_bars: Option<i64>,
    pub trailing_stop_bps: Option<i64>,
    pub max_pending_bars: Option<i64>,
    pub cancel_on_reverse: bool,
    pub take_profit_bps: Option<i64>,
    pub stop_loss_bps: Option<i64>,
    pub max_holding_bars: Option<i64>,
}
impl Management {
    /// 解析可选的订单管理参数。未配置的限制保持关闭。
    ///
    /// ```standalone_crate
    /// use onlyalpha_strategy::{callback::StrategyParameter, management::Management};
    /// use std::collections::BTreeMap;
    /// let mut params = BTreeMap::from([("max_pending_bars".into(), StrategyParameter::Integer(2))]);
    /// let rules = Management::parse(&params).unwrap();
    /// assert_eq!(rules.max_pending_bars, Some(2));
    /// assert!(!rules.cancel_on_reverse);
    /// params.insert("max_pending_bars".into(), StrategyParameter::Integer(0));
    /// assert!(Management::parse(&params).is_err());
    /// ```
    pub fn parse(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<Self> {
        let read = |name: &str| match params.get(name) {
            None => Ok(None),
            Some(StrategyParameter::Integer(value))
                if match name {
                    "cancel_on_reverse" => matches!(value, 0 | 1),
                    "stop_loss_bps" | "trailing_stop_bps" => (1..10000).contains(value),
                    _ => *value > 0,
                } =>
            {
                Ok(Some(*value))
            }
            _ => Err(StrategyError::InvalidDefinition(
                "invalid order management parameter",
            )),
        };
        Ok(Self {
            cooldown_bars: read("cooldown_bars")?,
            trailing_stop_bps: read("trailing_stop_bps")?,
            max_pending_bars: read("max_pending_bars")?,
            cancel_on_reverse: read("cancel_on_reverse")? == Some(1),
            take_profit_bps: read("take_profit_bps")?,
            stop_loss_bps: read("stop_loss_bps")?,
            max_holding_bars: read("max_holding_bars")?,
        })
    }
    pub fn count(params: &BTreeMap<String, StrategyParameter>) -> usize {
        PARAMETERS
            .iter()
            .filter(|k| params.contains_key(**k))
            .count()
    }
    pub fn needs_price(self) -> bool {
        self.take_profit_bps.is_some()
            || self.stop_loss_bps.is_some()
            || self.trailing_stop_bps.is_some()
    }

    /// 成交可见当根为 0，后续完整的收盘回调每根加 1。
    pub fn exit_reason(
        self,
        held: i64,
        prices: Option<(&OnlyDecimal, &OnlyDecimal)>,
        peak: Option<&OnlyDecimal>,
    ) -> StrategyResult<Option<&'static str>> {
        if self.needs_price() {
            let (cost, close) = prices.ok_or(StrategyError::InvalidInput(
                "missing execution cost or close",
            ))?;
            if cost.is_zero() || cost.is_negative() || close.is_zero() || close.is_negative() {
                return Err(StrategyError::InvalidInput(
                    "invalid execution cost or close",
                ));
            }
            let last = only_multiply(close, &"10000".parse()?)?;
            let level = |change: i128| -> StrategyResult<_> {
                Ok(only_multiply(cost, &(10000 + change).to_string().parse()?)?)
            };
            if let Some(stop) = self.stop_loss_bps
                && last <= level(-i128::from(stop))?
            {
                return Ok(Some("stop-loss"));
            }
            if let Some(stop) = self.trailing_stop_bps {
                let peak = peak
                    .filter(|p| *p >= close)
                    .ok_or(StrategyError::InvalidInput(
                        "missing or inconsistent peak close",
                    ))?;
                if last <= only_multiply(peak, &(10000 - stop).to_string().parse()?)? {
                    return Ok(Some("trailing-stop"));
                }
            }
            if let Some(take) = self.take_profit_bps
                && last >= level(i128::from(take))?
            {
                return Ok(Some("take-profit"));
            }
        }
        Ok(self
            .max_holding_bars
            .filter(|n| held >= *n)
            .map(|_| "max-holding"))
    }
}

#[derive(Default)]
pub struct OrderClock {
    pending: Option<(OnlyOrderRequestId, i64)>,
    held: Option<i64>,
    peak: Option<OnlyDecimal>,
    cooldown: i64,
    cancelling: Option<OnlyOrderRequestId>,
}
impl OrderClock {
    pub fn apply(
        &mut self,
        rules: Management,
        ctx: &InstrumentContext<'_>,
        decision: InstrumentDecision,
    ) -> StrategyResult<InstrumentDecision> {
        let long = ctx.position.filter(|p| p.side() == OnlyPositionSide::Long);
        // 只跟随可见持仓变化。卖出意图、撤单和未确认委托都不能启动冷却。
        if long.is_none() {
            if self.held.is_some() {
                self.cooldown = rules.cooldown_bars.unwrap_or_default();
            }
            self.peak = None;
        } else if rules.trailing_stop_bps.is_some() {
            let close = ctx
                .limit_basis
                .ok_or(StrategyError::InvalidInput("missing close"))?
                .close;
            if close.is_zero() || close.is_negative() {
                return Err(StrategyError::InvalidInput("invalid close"));
            }
            if self.peak.as_ref().is_none_or(|p| close > p) {
                self.peak = Some(close.clone());
            }
        }
        self.held = long.map(|_| self.held.map_or(0, |n| n.saturating_add(1)));
        let order = match ctx.open_orders {
            [] => {
                self.pending = None;
                self.cancelling = None;
                None
            }
            [order]
                if matches!(
                    order.status,
                    OpenOrderStatus::Known(
                        OnlyOrderStatus::Accepted | OnlyOrderStatus::PartiallyFilled
                    )
                ) =>
            {
                Some(order)
            }
            _ => return InstrumentDecision::hold("order-unconfirmed"),
        };
        if let Some(order) = order {
            if self.cancelling.is_some() {
                return InstrumentDecision::hold("cancel-pending");
            }
            if decision.cancel_reason().is_some()
                && (!rules.cancel_on_reverse || order.side != OnlyOrderSide::Buy)
            {
                return Err(StrategyError::InvalidDecision(
                    "entry cancellation requires a pending buy",
                ));
            }
            let waited = self
                .pending
                .as_ref()
                .filter(|(id, _)| *id == order.request_id)
                .map_or(1, |(_, n)| n.saturating_add(1));
            self.pending = Some((order.request_id.clone(), waited));
            if rules.max_pending_bars.is_some_and(|n| waited >= n) {
                self.cancelling = Some(order.request_id.clone());
                return Ok(InstrumentDecision::cancel_timeout());
            }
            if order.side == OnlyOrderSide::Buy
                && rules.cancel_on_reverse
                && (decision.cancel_reason().is_some()
                    || decision.quantity().is_some_and(OnlyDecimal::is_zero))
            {
                self.cancelling = Some(order.request_id.clone());
                return Ok(InstrumentDecision::cancel_entry());
            }
            return Ok(decision);
        }
        if decision.cancel_reason().is_some() {
            return Err(StrategyError::InvalidDecision("no pending entry"));
        }
        if self.cooldown > 0 && long.is_none() {
            self.cooldown -= 1;
            return InstrumentDecision::hold("cooldown");
        }
        if let Some(p) = long
            && let Some(reason) = rules.exit_reason(
                self.held.unwrap_or_default(),
                p.average_cost().zip(ctx.limit_basis.map(|b| b.close)),
                self.peak.as_ref(),
            )?
        {
            let action = LongAction::Close(p.quantity().clone());
            return if ctx.params.contains_key("target_quantity") {
                action.spot_decision(ctx, [reason; 3])
            } else {
                action.contract_decision(ctx, [reason; 3])
            };
        }
        Ok(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_waits_for_confirmation_and_rechecks_the_actual_position() {
        use crate::callback::{AccountSummary, DecisionTime, OpenOrder, StrategyFactors};
        use onlyalpha_domain::{
            identifiers::OnlyInstrumentId, strategy::ReadonlyPosition, time::OnlyTimestamp,
        };
        let instrument: OnlyInstrumentId = "A.X".parse().unwrap();
        let now = OnlyTimestamp::from_unix_nanos(60_000_000_000_i64.into());
        let cash: OnlyDecimal = "100".parse().unwrap();
        let params = BTreeMap::from([(
            "target_quantity".into(),
            StrategyParameter::Decimal(cash.clone()),
        )]);
        let position = ReadonlyPosition::new(
            instrument.clone(),
            "0.12".parse().unwrap(),
            Some(cash.clone()),
        )
        .unwrap();
        let order = OpenOrder {
            request_id: "buy".parse().unwrap(),
            instrument: instrument.clone(),
            side: OnlyOrderSide::Buy,
            status: OpenOrderStatus::Known(OnlyOrderStatus::PartiallyFilled),
            filled_quantity: "0.12".parse().unwrap(),
            remaining_quantity: Some("0.88".parse().unwrap()),
        };
        let mut unknown = order.clone();
        unknown.status = OpenOrderStatus::Unknown;
        unknown.remaining_quantity = None;
        let factors = StrategyFactors::new(BTreeMap::new());
        let mut ctx = InstrumentContext {
            previous_factors: None,
            condition_triggers: None,
            time: DecisionTime {
                as_of: &now,
                visible_until: &now,
                calendar_version: "test",
            },
            account: AccountSummary {
                timestamp: &now,
                cash_available: &cash,
                total_equity: &cash,
            },
            instrument: &instrument,
            open_orders: std::slice::from_ref(&unknown),
            factors: &factors,
            position: Some(&position),
            params: &params,
            limit_basis: None,
        };
        let mut clock = OrderClock::default();
        let policy = Management {
            cancel_on_reverse: true,
            max_holding_bars: Some(1),
            ..Management::default()
        };
        assert_eq!(
            clock
                .apply(policy, &ctx, InstrumentDecision::cancel_entry())
                .unwrap()
                .reason(),
            "order-unconfirmed"
        );
        ctx.open_orders = std::slice::from_ref(&order);
        assert_eq!(
            clock
                .apply(policy, &ctx, InstrumentDecision::cancel_entry())
                .unwrap()
                .cancel_reason(),
            Some("reverse-entry")
        );
        assert_eq!(
            clock
                .apply(policy, &ctx, InstrumentDecision::cancel_entry())
                .unwrap()
                .reason(),
            "cancel-pending"
        );
        ctx.open_orders = &[];
        let sell = clock
            .apply(policy, &ctx, InstrumentDecision::hold("hold").unwrap())
            .unwrap();
        assert_eq!(sell.reason(), "max-holding");
        assert!(sell.quantity().unwrap().is_zero());
        let cooling = Management {
            cooldown_bars: Some(2),
            ..policy
        };
        let buy = || InstrumentDecision::target_quantity("1".parse().unwrap(), "open").unwrap();
        // 已请求平仓，仓位仍在时不得启动计时。
        assert_eq!(
            clock.apply(cooling, &ctx, buy()).unwrap().reason(),
            "max-holding"
        );
        ctx.position = None;
        for reason in ["cooldown", "cooldown", "open"] {
            assert_eq!(clock.apply(cooling, &ctx, buy()).unwrap().reason(), reason);
        }
        let trailing = Management {
            trailing_stop_bps: Some(100),
            ..Default::default()
        };
        let peak = "120".parse().unwrap();
        let normal = "100".parse().unwrap();
        let tick = "0.01".parse().unwrap();
        for (held, price, reason) in [
            (true, &peak, "hold"),
            (true, &normal, "trailing-stop"),
            (false, &normal, "hold"),
            (true, &normal, "hold"),
        ] {
            ctx.position = held.then_some(&position);
            ctx.limit_basis = Some(crate::limits::LimitBasis {
                close: price,
                tick: &tick,
                rules: None,
            });
            let decision = clock
                .apply(trailing, &ctx, InstrumentDecision::hold("hold").unwrap())
                .unwrap();
            assert_eq!(decision.reason(), reason);
        }
    }
    #[test]
    fn trailing_stop_uses_exact_peak_and_fixed_stop_has_precedence() {
        let policy = Management {
            trailing_stop_bps: Some(250),
            stop_loss_bps: Some(100),
            take_profit_bps: Some(1),
            ..Default::default()
        };
        let peak = "120".parse().unwrap();
        let cost = "100".parse().unwrap();
        for (close, reason) in [
            ("117.000000000001", "take-profit"),
            ("117", "trailing-stop"),
            ("99", "stop-loss"),
        ] {
            assert_eq!(
                policy
                    .exit_reason(0, Some((&cost, &close.parse().unwrap())), Some(&peak))
                    .unwrap(),
                Some(reason)
            );
        }
        assert!(policy.exit_reason(1, Some((&cost, &peak)), None).is_err());
    }
    #[test]
    fn exact_cost_boundaries_and_exit_precedence() {
        let policy = Management {
            take_profit_bps: Some(125),
            stop_loss_bps: Some(250),
            max_holding_bars: Some(2),
            ..Management::default()
        };
        let cost = "80".parse().unwrap();
        for (close, age, expected) in [
            ("78", 2, Some("stop-loss")),
            ("81", 0, Some("take-profit")),
            ("78.0001", 1, None),
            ("80.9999", 2, Some("max-holding")),
        ] {
            assert_eq!(
                policy
                    .exit_reason(age, Some((&cost, &close.parse().unwrap())), None)
                    .unwrap(),
                expected
            );
        }
        assert!(policy.exit_reason(0, None, None).is_err());
        for (key, value) in [
            ("cancel_on_reverse", 2),
            ("max_pending_bars", 0),
            ("stop_loss_bps", 10000),
            ("trailing_stop_bps", 10000),
            ("cooldown_bars", 0),
            ("take_profit_bps", -1),
            ("max_holding_bars", 0),
        ] {
            assert!(
                Management::parse(&BTreeMap::from([(
                    key.to_string(),
                    StrategyParameter::Integer(value)
                )]))
                .is_err()
            );
        }
    }
}
