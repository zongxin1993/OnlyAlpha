//! 线性净仓有限回测的经济端口，沿 Session 应用原始市场和场所事实。
use super::{
    MarketBar, Result, boundary, error,
    execution::{Admission, EconomicOwner, FiniteEconomicOwner},
    task::check_scope,
};
use crate::{CompletedSession, RunConfiguration, Session, TradingInput, session::fingerprint};
use onlyalpha_broker::{
    ApplicationReceipt, BrokerCommand, Error as BrokerError, Fact, FiniteRuntimeReader,
    MemoryBroker, OrderView, Scope, SimulationIntent, source::SourceHistory,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyOffset, OnlyOrderSide, OnlyOrderStatus, OnlyOrderType, OnlyTimeInForce},
    execution::{
        OnlyCancelOrderRequest, OnlyCancelOrderRequestInput, OnlyOrderRequest,
        OnlyOrderRequestInput, OnlyOrderSnapshot,
    },
    identifiers::{OnlyAccountId, OnlyInstrumentId},
    market_rules::OnlyStaticLimitRules,
    numeric::OnlyDecimal,
    strategy::{OrderIntent, ReadonlyAccountState, ReadonlyPosition},
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_execution::MarketSourceCut;
use onlyalpha_strategy::callback::OpenOrder;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const DAY_NS: u64 = 86_400_000_000_000;

enum LimitOrigin<'a> {
    Strategy(&'a OrderIntent),
    Reduction(BTreeMap<String, String>),
}

pub struct PerpetualSessionOwner {
    session: Session,
    scope: Scope,
    account: OnlyAccountId,
    cluster: String,
    instrument: OnlyInstrumentId,
    venue_source: String,
    cut: MarketSourceCut,
    rules: OnlyStaticLimitRules,
    compile_day: u64,
    price_precision: u8,
    quantity_precision: u8,
    market: Option<OnlyTimestamp>,
    funding_pending: bool,
    applied_source_facts: BTreeMap<String, usize>,
}

impl PerpetualSessionOwner {
    /// Bind a fresh Session to the same finite scope and frozen product source.
    pub fn new(session: Session, scope: Scope) -> Result<Self> {
        check_scope(session.configuration(), "BACKTEST", &scope)?;
        let config = session.configuration().record();
        let terms = &config["perpetual"];
        let invalid = || error("MEMORY_PERPETUAL_OWNER_CONFIGURATION");
        if config["schema_version"] != 3
            || session.sequence() != 0
            || config["instruments"].as_array().map(Vec::len) != Some(1)
            || config["profiles"]
                .as_object()
                .map(|profiles| profiles.len())
                != Some(1)
        {
            return Err(invalid());
        }
        let spec = &config["instruments"][0];
        let cluster = terms["cluster"].as_str().ok_or_else(invalid)?.to_owned();
        if config["profiles"].get(&cluster).is_none() || terms["instrument"] != spec["id"] {
            return Err(invalid());
        }
        let instrument = terms["instrument"]
            .as_str()
            .ok_or_else(invalid)?
            .parse()
            .map_err(boundary)?;
        let account = config["account"]
            .as_str()
            .ok_or_else(invalid)?
            .parse()
            .map_err(boundary)?;
        let cut = MarketSourceCut::read_record(
            &terms["source_rows"],
            terms["source_cut_sha256"].as_str().ok_or_else(invalid)?,
        )
        .map_err(boundary)?;
        let compiled = OnlyStaticLimitRules::read_compiled_policy(
            terms["compiled_policy_json"].as_str().ok_or_else(invalid)?,
            terms["policy_fingerprint"].as_str().ok_or_else(invalid)?,
        )
        .map_err(boundary)?;
        let compile_day =
            u64::try_from(OnlyTimestamp::from_datetime(compiled.compiled_at).unix_nanos())
                .map_err(boundary)?
                / DAY_NS;
        let precision = |name: &str| {
            spec[name]
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(invalid)
        };
        let price_precision = precision("price_precision")?;
        let quantity_precision = precision("quantity_precision")?;
        let venue_source = terms["execution_source_binding"]
            .as_str()
            .ok_or_else(invalid)?
            .to_owned();
        Ok(Self {
            session,
            scope,
            account,
            cluster,
            instrument,
            venue_source,
            cut,
            rules: compiled.rules,
            compile_day,
            price_precision,
            quantity_precision,
            market: None,
            funding_pending: false,
            applied_source_facts: BTreeMap::new(),
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn finish(self) -> Result<CompletedSession> {
        self.finish_with_broker_source(None, None, None)
    }

    pub(super) fn finish_with_broker_source(
        mut self,
        broker_head: Option<&str>,
        initial_at: Option<i64>,
        terminal_at: Option<i64>,
    ) -> Result<CompletedSession> {
        if self.funding_pending {
            return Err(error("MEMORY_PERPETUAL_FUNDING_UNRESOLVED"));
        }
        for sequence in 1..=self.session.sequence() {
            self.session.acknowledge(sequence)?;
        }
        self.session
            .finish_with_broker_source(broker_head, initial_at, terminal_at)
    }

    /// Stage a verified host cancellation and return its original finite command.
    pub(super) fn cancel_command(
        &mut self,
        request: &OnlyCancelOrderRequest,
        at: &OnlyTimestamp,
    ) -> Result<BrokerCommand> {
        if !request.metadata().is_empty() {
            return Err(error("MEMORY_PERPETUAL_CANCEL_METADATA"));
        }
        let retained = self.session.retained_facts().iter().any(|event| {
            event.input()["op"] == "CANCEL"
                && event.input()["payload"]["request_id"] == request.request_id().value()
        });
        if !retained {
            if request.reason().is_empty() || request.reason().len() > 256 {
                return Err(error("MEMORY_PERPETUAL_CANCEL_REASON"));
            }
            let order = self
                .session
                .order(&self.cluster, request.order_id().value())?;
            let order = OnlyOrderSnapshot::from_record(&order).map_err(boundary)?;
            if !matches!(
                order.status(),
                OnlyOrderStatus::Submitted
                    | OnlyOrderStatus::Accepted
                    | OnlyOrderStatus::PartiallyFilled
            ) {
                return Err(error("MEMORY_PERPETUAL_CANCEL_STATE"));
            }
            if at < order.updated_at() {
                return Err(error("MEMORY_PERPETUAL_CANCEL_TIME"));
            }
            let source_ref = format!("PERP-CANCEL-{}", fingerprint(&request.to_record()));
            let now = u64::try_from(at.unix_nanos()).map_err(boundary)?;
            let input = self.input(
                now,
                "CANCEL",
                &source_ref,
                json!({"schema_version":1,"order":request.order_id().value(),
                    "request_id":request.request_id().value(),"reason":request.reason()}),
            )?;
            self.session.apply(&input)?;
        }
        let command = self
            .session
            .cash_cancel_command(&self.scope, request.request_id())
            .map_err(boundary)?;
        if command.cancel_request().as_ref() != Some(request) {
            return Err(error("MEMORY_PERPETUAL_CANCEL_CONFLICT"));
        }
        Ok(command)
    }

    fn input(&self, now: u64, op: &str, source_ref: &str, payload: Value) -> Result<TradingInput> {
        let seq = self.session.sequence() + 1;
        let day_index = (now / DAY_NS)
            .checked_sub(self.compile_day)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| error("EXECUTION_PERPETUAL_TRADING_DAY"))?;
        let day = OnlyTimestamp::from_unix_nanos(now.into())
            .to_datetime()
            .map_err(boundary)?
            .date()
            .to_string();
        let scope = self.scope.record();
        TradingInput::from_record(json!({
            "schema_version":1,"engine":scope["engine"],"runtime":scope["runtime"],
            "gateway":scope["gateway"],"account":scope["account"],"generation":scope["generation"],
            "runtime_kind":scope["runtime_kind"],"cluster":self.cluster,
            "revision":self.session.configuration().record()["profiles"][&self.cluster]["revision"],
            "input_id":format!("perpetual-{seq}"),"source_ref":source_ref,
            "time":now,"runtime_sequence":seq,"trading_day":day,"day_index":day_index,
            "op":op,"payload":payload,
        }))
    }

    fn admit_limit(
        &mut self,
        at: &OnlyTimestamp,
        execution: OnlyExecutionIntent,
        quantity: OnlyQuantity,
        price: OnlyPrice,
        origin: LimitOrigin<'_>,
    ) -> Result<Admission> {
        let now = u64::try_from(at.unix_nanos()).map_err(boundary)?;
        let sequence = self.session.sequence() + 1;
        let strategy_order = matches!(origin, LimitOrigin::Strategy(_));
        let (source_ref, time_in_force, metadata) = match origin {
            LimitOrigin::Strategy(intent) => (
                format!("PERP-ADMIT-{sequence}"),
                intent.time_in_force(),
                BTreeMap::from([("reason_code".into(), intent.reason_code().into())]),
            ),
            LimitOrigin::Reduction(metadata) => (
                format!("SYSTEM-REDUCE-{sequence}"),
                OnlyTimeInForce::Gtc,
                metadata,
            ),
        };
        let request = OnlyOrderRequest::new(OnlyOrderRequestInput {
            request_id: source_ref.parse().map_err(boundary)?,
            instrument_id: self.instrument.clone(),
            side: execution.side(),
            order_type: OnlyOrderType::Limit,
            quantity: Some(quantity),
            quote_budget: None,
            base_quantity_precision: None,
            time_in_force,
            account_id: Some(self.account.clone()),
            offset: if execution.reduces_exposure() {
                OnlyOffset::Close
            } else {
                OnlyOffset::Open
            },
            price: Some(price),
            stop_price: None,
            expire_time: None,
            tags: Vec::new(),
            metadata,
            execution_intent: Some(execution),
        })
        .map_err(boundary)?
        .to_record();
        let preview = self
            .session
            .fee_order_preview(&self.cluster, &request, now)?;
        let order = &preview["order_id"]["value"];
        let input = self.input(
            now,
            "ADMIT",
            &source_ref,
            json!({"schema_version":3,"order":order,"request":request,"policy_fingerprint":self.rules.policy()}),
        )?;
        let command = BrokerCommand::decode(&json!({
            "schema_version":1,"scope":self.scope.record(),"operation":"SUBMIT",
            "command_id":format!("SUBMIT-{}",fingerprint(input.record())),
            "order":order,"client":preview["client_order_id"]["value"],"request":request,
        }))
        .map_err(boundary)?;
        let applied = match self.session.apply(&input) {
            Ok(applied) => applied,
            Err(e)
                if strategy_order
                    && (e.is_admission_rejection()
                        || e.0 == "MEMORY_VENUE_RECONCILIATION_REQUIRED") =>
            {
                return Ok(rejected(&e.0));
            }
            Err(e) => return Err(e),
        };
        Ok(Admission {
            facts: vec![applied.record()],
            command: Some(command),
        })
    }

    fn check_broker(&self, broker: &MemoryBroker) -> Result<()> {
        if broker.source_binding() != self.venue_source {
            return Err(error("TRADING_TASK_VENUE_BINDING_MISMATCH"));
        }
        Ok(())
    }

    fn apply_reference(
        &mut self,
        op: &str,
        payload: Value,
        broker: &MemoryBroker,
        visible_ns: u64,
        history: Option<&SourceHistory>,
    ) -> Result<()> {
        self.check_broker(broker)?;
        let fact = &payload["fact"];
        let identity = fact["fact_id"]
            .as_str()
            .filter(|_| self.cut.contains(fact))
            .ok_or_else(|| error("EXECUTION_SOURCE_ORIGINAL"))?;
        if let Some(index) = self.applied_source_facts.get(identity) {
            let original = self.session.retained_facts()[*index].input();
            if original["op"] == op
                && original["payload"]["fact"] == *fact
                && original["payload"]["mark_fact_id"] == payload["mark_fact_id"]
                && original["time"]
                    .as_u64()
                    .is_some_and(|time| time <= visible_ns)
            {
                return Ok(());
            }
            return Err(error("MEMORY_PERPETUAL_REFERENCE_CONFLICT"));
        }
        let source_ref = format!("PERP-{op}-{}", fingerprint(&json!(identity)));
        let identity = identity.to_owned();
        let input = self.input(visible_ns, op, &source_ref, payload)?;
        let index = self.session.retained_facts().len();
        self.session
            .apply_original(&input, &self.cut, broker, history)?;
        self.applied_source_facts.insert(identity, index);
        Ok(())
    }

    pub(super) fn apply_mark(
        &mut self,
        fact: &Value,
        broker: &MemoryBroker,
        visible_ns: u64,
    ) -> Result<()> {
        self.apply_reference(
            "MARK",
            json!({"schema_version":1,"fact":fact}),
            broker,
            visible_ns,
            None,
        )
    }

    pub(super) fn apply_funding(
        &mut self,
        fact: &Value,
        mark: &Value,
        broker: &MemoryBroker,
        visible_ns: u64,
        history: &SourceHistory,
    ) -> Result<()> {
        let mark_id = mark["fact_id"]
            .as_str()
            .filter(|_| self.cut.contains(mark))
            .ok_or_else(|| error("EXECUTION_SOURCE_ORIGINAL"))?;
        let mut payload = json!({"schema_version":1,"fact":fact,"mark_fact_id":mark_id});
        if !self.applied_source_facts.contains_key(mark_id) {
            payload["mark_fact"] = mark.clone();
        }
        self.apply_reference("FUNDING", payload, broker, visible_ns, Some(history))
    }
}

fn value_decimal(value: &Value) -> Result<OnlyDecimal> {
    value
        .as_str()
        .ok_or_else(|| error("MEMORY_PERPETUAL_BALANCE"))?
        .parse()
        .map_err(boundary)
}

fn rejected(reason: &str) -> Admission {
    Admission {
        facts: vec![json!({"kind":"PERPETUAL_ADMISSION_REJECTED","reason":reason})],
        command: None,
    }
}

impl EconomicOwner for PerpetualSessionOwner {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn prepare_market(&mut self, bar: &MarketBar) -> Result<()> {
        if bar.instruments() != std::slice::from_ref(&self.instrument) {
            return Err(error("MEMORY_PERPETUAL_MARKET_SCOPE"));
        }
        self.market = Some(bar.timestamp().clone());
        Ok(())
    }

    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        let now = u64::try_from(at.unix_nanos()).map_err(boundary)?;
        if self
            .session
            .retained_facts()
            .last()
            .is_some_and(|event| event.input()["time"].as_u64().is_none_or(|time| time > now))
        {
            return Err(error("MEMORY_PERPETUAL_ACCOUNT_FUTURE"));
        }
        let account = self.session.account_snapshot()?;
        let state = self.session.position_order_view()?;
        let mut positions = Vec::new();
        let instrument = self.instrument.to_string();
        for row in state["position_allocations"]
            .as_array()
            .ok_or_else(|| error("MEMORY_PERPETUAL_POSITION"))?
        {
            if row["cluster"] != self.cluster || row["instrument"] != instrument {
                return Err(error("MEMORY_PERPETUAL_POSITION_SCOPE"));
            }
            let snapshot = &row["snapshot"];
            let quantity = value_decimal(&snapshot["quantity"])?;
            if quantity.is_zero() {
                continue;
            }
            // The Position checkpoint omits the long side and explicitly records SHORT.
            let side = match snapshot.get("position_side") {
                None => OnlyPositionSide::Long,
                Some(side) => side
                    .as_str()
                    .ok_or_else(|| error("MEMORY_PERPETUAL_POSITION"))?
                    .parse()
                    .map_err(boundary)?,
            };
            let average = (!snapshot["average"].is_null())
                .then(|| value_decimal(&snapshot["average"]))
                .transpose()?;
            positions.push(
                ReadonlyPosition::with_side(self.instrument.clone(), side, quantity, average)
                    .map_err(boundary)?,
            );
        }
        ReadonlyAccountState::new(
            at.clone(),
            value_decimal(&account["trade_available"])?,
            value_decimal(&account["equity"])?,
            positions,
        )
        .map_err(boundary)
    }

    fn instrument_open_orders(
        &self,
        at: &OnlyTimestamp,
        instrument: &OnlyInstrumentId,
    ) -> Result<Vec<OpenOrder>> {
        if instrument != &self.instrument {
            return Err(error("MEMORY_PERPETUAL_MARKET_SCOPE"));
        }
        let book = self.session.portfolio_book(at, vec![instrument.clone()])?;
        Ok(book.open_orders().to_vec())
    }

    fn set_funding_pending(&mut self, pending: bool) {
        self.funding_pending = pending;
    }

    fn admit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<Admission> {
        let (Some(execution), Some(quantity), Some(price)) = (
            intent.execution_intent(),
            intent.contract_quantity(),
            intent.limit_price(),
        ) else {
            return Ok(rejected("MEMORY_PERPETUAL_INTENT"));
        };
        if intent.instrument() != &self.instrument
            || intent.order_type() != OnlyOrderType::Limit
            || !matches!(
                intent.time_in_force(),
                OnlyTimeInForce::Gtc | OnlyTimeInForce::Day
            )
            || execution.position_mode() != OnlyPositionMode::Netting
            || execution.close_scope() != OnlyCloseScope::Any
            || (execution.reduces_exposure()
                && execution.exposure_constraint() != OnlyExposureConstraint::ReduceOnly)
        {
            return Ok(rejected("MEMORY_PERPETUAL_INTENT"));
        }
        if self.market.as_ref() != Some(at) {
            return Err(error("MEMORY_PERPETUAL_MARKET_TIME"));
        }
        let (Ok(quantity), Ok(price)) = (
            OnlyQuantity::new(quantity.clone(), self.quantity_precision),
            OnlyPrice::new(price.clone(), self.price_precision),
        ) else {
            return Ok(rejected("EXECUTION_MARKET_LIMIT_RULES"));
        };
        if !self
            .rules
            .validates_at(&price, &quantity, at.to_datetime().map_err(boundary)?)
            .map_err(boundary)?
        {
            return Ok(rejected("EXECUTION_MARKET_LIMIT_RULES"));
        }
        if !execution.reduces_exposure() && self.funding_pending {
            return Ok(rejected("MEMORY_PERPETUAL_FUNDING_UNRESOLVED"));
        }
        self.admit_limit(
            at,
            execution.clone(),
            quantity,
            price,
            LimitOrigin::Strategy(intent),
        )
    }

    fn apply_venue(&mut self, _: &Fact) -> Result<()> {
        Err(error("MEMORY_ORIGINAL_VENUE_REQUIRED"))
    }

    fn apply_finite_venue(
        &mut self,
        fact: &Fact,
        broker: &MemoryBroker,
        visible_ns: i64,
    ) -> Result<()> {
        self.check_broker(broker)?;
        if self.simulation_receipt(fact).map_err(boundary)?.is_some() {
            return Ok(());
        }
        let raw = fact.record();
        let op = match raw["kind"].as_str() {
            Some("ACCEPTED") => "ACCEPT",
            Some("TRADE") => "FILL",
            Some("CANCELLED" | "REJECTED" | "EXPIRED") => "TERMINAL",
            _ => return Err(error("MEMORY_PERPETUAL_VENUE_KIND")),
        };
        let source_ref = fact.identity();
        let input = self.input(
            u64::try_from(visible_ns).map_err(boundary)?,
            op,
            source_ref,
            json!({"schema_version":2,"order":raw["payload"]["order"],
                "broker":{"id":source_ref,"fingerprint":fact.fingerprint(),"record":raw}}),
        )?;
        self.session
            .apply_original(&input, &self.cut, broker, None)?;
        Ok(())
    }

    fn apply_finite_reference(
        &mut self,
        fact: &Value,
        broker: &MemoryBroker,
        visible_ns: u64,
        funding: Option<(&Value, &SourceHistory)>,
    ) -> Result<()> {
        match funding {
            Some((mark, history)) => self.apply_funding(fact, mark, broker, visible_ns, history),
            None if fact["kind"] == "INDEX" => self.apply_reference(
                "INDEX",
                json!({"schema_version":1,"fact":fact}),
                broker,
                visible_ns,
                None,
            ),
            None => self.apply_mark(fact, broker, visible_ns),
        }
    }
}

impl FiniteRuntimeReader for PerpetualSessionOwner {
    fn simulation_replay_intent(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<SimulationIntent, BrokerError> {
        self.session.simulation_replay_intent(command)
    }

    fn simulation_intent(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<SimulationIntent, BrokerError> {
        self.session.simulation_intent(command)
    }

    fn simulation_order(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<Option<OrderView>, BrokerError> {
        self.session.simulation_order(command)
    }

    fn simulation_receipt(
        &self,
        fact: &Fact,
    ) -> std::result::Result<Option<ApplicationReceipt>, BrokerError> {
        self.session.simulation_receipt(fact)
    }
}

impl FiniteEconomicOwner for PerpetualSessionOwner {
    fn configuration(&self) -> &RunConfiguration {
        self.session.configuration()
    }

    fn reduction_command(&mut self, at: &OnlyTimestamp) -> Result<Option<BrokerCommand>> {
        let Some(reduction) = self.session.pending_reduction()? else {
            return Ok(None);
        };
        if self.funding_pending {
            return Err(error("MEMORY_PERPETUAL_FUNDING_UNRESOLVED"));
        }
        // 逐笔撤销原订单。只在下一轮已应用其终态之后，才重新检查触发条件与净仓。
        let book = self.session.current_exposure_book()?;
        if let Some(order) = book["active_order_ids"]
            .as_array()
            .ok_or_else(|| error("TRADING_PORTFOLIO_OPEN_ORDER"))?
            .first()
        {
            let request = OnlyCancelOrderRequest::new(OnlyCancelOrderRequestInput {
                request_id: format!("SYSTEM-CANCEL-{}", self.session.sequence() + 1)
                    .parse()
                    .map_err(boundary)?,
                order_id: order
                    .as_str()
                    .ok_or_else(|| error("TRADING_PORTFOLIO_OPEN_ORDER"))?
                    .parse()
                    .map_err(boundary)?,
                reason: "FORCED_REDUCTION".into(),
                metadata: BTreeMap::new(),
            })
            .map_err(boundary)?;
            return self.cancel_command(&request, at).map(Some);
        }
        let (side, position) = match reduction.side.as_str() {
            "LONG" => (OnlyOrderSide::Sell, OnlyPositionSide::Long),
            "SHORT" => (OnlyOrderSide::Buy, OnlyPositionSide::Short),
            _ => return Err(error("MEMORY_PERPETUAL_REDUCTION_SIDE")),
        };
        let execution = OnlyExecutionIntent::new(
            side,
            position,
            OnlyPositionEffect::Close,
            OnlyCloseScope::Any,
            OnlyExposureConstraint::ReduceOnly,
            OnlyPositionMode::Netting,
        )
        .map_err(boundary)?;
        let quantity = OnlyQuantity::new(
            reduction.quantity.parse().map_err(boundary)?,
            self.quantity_precision,
        )
        .map_err(boundary)?;
        let price = OnlyPrice::new(
            reduction.price.parse().map_err(boundary)?,
            reduction.price_precision,
        )
        .map_err(boundary)?;
        let admitted = self.admit_limit(
            at,
            execution,
            quantity,
            price,
            LimitOrigin::Reduction(reduction.metadata),
        )?;
        let command = admitted
            .command
            .ok_or_else(|| error("MEMORY_PERPETUAL_REDUCTION_REJECTED"))?;
        Ok(Some(command))
    }

    fn finite_application_inputs(&self) -> Option<(&str, &[std::sync::Arc<crate::AppliedEvent>])> {
        Some((
            self.session.binding().record()["input_pin"].as_str()?,
            self.session.retained_facts(),
        ))
    }
}

#[cfg(test)]
#[path = "../tests/perpetual_owner.rs"]
mod tests;
