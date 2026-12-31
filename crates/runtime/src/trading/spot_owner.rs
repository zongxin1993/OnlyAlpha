//! 现金现货接入 Backtest 的统一事件循环。经济事实仍由 Session 应用。
use super::{
    MarketBar, Result,
    backtest::Inputs,
    boundary, error,
    execution::{Admission, EconomicOwner, FiniteEconomicOwner},
    finite_owner::account_at,
    task::check_scope,
};
use crate::{CompletedSession, RunConfiguration, Session, TradingInput, session::fingerprint};
use onlyalpha_broker::{
    ApplicationReceipt, BrokerCommand, Fact, FiniteRuntimeReader, MemoryBroker, OrderView, Scope,
    SimulationIntent,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    execution::OnlyOrderRequest,
    identifiers::OnlyInstrumentId,
    numeric::OnlyDecimal,
    strategy::{OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

/// Original closed bars tied to the finite venue's complete frozen input pin.
pub struct SpotMarketCut {
    header: Value,
    pub(crate) fingerprint: String,
    pub(crate) inputs: Inputs,
}

impl SpotMarketCut {
    pub(crate) fn new(snapshot: &str, content: &str, terminal_at: i64, inputs: &Inputs) -> Self {
        let fingerprint =
            super::backtest::virtual_input_fingerprint(snapshot, content, terminal_at, inputs);
        let header = json!({"schema_version":1,"snapshot":snapshot,"content":content,"terminal_at":terminal_at});
        Self {
            header,
            fingerprint,
            inputs: inputs.clone(),
        }
    }

    pub(crate) fn minute_binding(&self) -> Value {
        json!({"schema_version":2,"input_pin":self.fingerprint,
            "terminal_at":self.header["terminal_at"],"rows":self.inputs.records().len()})
    }

    pub(crate) fn record(&self) -> Value {
        let mut record = self.header.clone();
        record["inputs"] = self.inputs.record();
        record
    }

    pub(crate) fn from_record(record: &Value) -> Result<Self> {
        let invalid = || error("MEMORY_SPOT_MARKET_CUT");
        let snapshot = record["snapshot"]
            .as_str()
            .filter(|s| crate::session::sha(s))
            .ok_or_else(invalid)?;
        let content = record["content"]
            .as_str()
            .filter(|s| crate::session::sha(s))
            .ok_or_else(invalid)?;
        let input = Inputs::from_record(&record["inputs"])?;
        let cut = Self::new(
            snapshot,
            content,
            record["terminal_at"].as_i64().ok_or_else(invalid)?,
            &input,
        );
        // Inputs 已逐行验证规范表示与完整性。只比较外层字段，避免再展开整窗。
        if record.as_object().map(|v| v.len()) != Some(5)
            || record["schema_version"] != 1
            || !cut.inputs.matches_snapshot(snapshot)
        {
            return Err(invalid());
        }
        Ok(cut)
    }

    pub(crate) fn performance_window(&self) -> Result<(i64, i64)> {
        let invalid = || error("MEMORY_SPOT_MARKET_CUT");
        let first = self.inputs.records().first().ok_or_else(invalid)?.bar();
        let initial = i64::try_from(OnlyTimestamp::from_datetime(*first.bar_start()).unix_nanos())
            .map_err(boundary)?;
        let terminal = self.header["terminal_at"].as_i64().ok_or_else(invalid)?;
        Ok((initial, terminal))
    }
}

pub use onlyalpha_execution::spot_execution_fingerprint;

pub struct SpotSessionOwner<P> {
    session: Session,
    scope: Scope,
    cluster: String,
    instrument: OnlyInstrumentId,
    venue_source: String,
    valuation_rates: BTreeMap<String, OnlyDecimal>,
    market: Option<(OnlyTimestamp, OnlyDecimal)>,
    day_index: u64,
    admission: P,
}

impl<P> SpotSessionOwner<P>
where
    P: FnMut(&OrderIntent, &OnlyTimestamp, &OnlyDecimal) -> Result<Value>,
{
    /// `admission` 根据冻结的市场与费用政策产生现货 ADMIT payload。
    /// Order 身份、交易输入和派发条件由本会话生成。
    pub fn new(
        session: Session,
        scope: Scope,
        venue_source: &str,
        valuation_rates: BTreeMap<String, OnlyDecimal>,
        admission: P,
    ) -> Result<Self> {
        if session
            .binding()
            .record()
            .get("spot_limit_policy")
            .is_some()
        {
            return Err(error("MEMORY_SPOT_LIMIT_CALLBACK_REQUIRED"));
        }
        Self::assemble(session, scope, venue_source, valuation_rates, admission)
    }

    pub(super) fn assemble(
        session: Session,
        scope: Scope,
        venue_source: &str,
        valuation_rates: BTreeMap<String, OnlyDecimal>,
        admission: P,
    ) -> Result<Self> {
        check_scope(session.configuration(), "BACKTEST", &scope)?;
        let config = session.configuration().record();
        let invalid = || error("MEMORY_SPOT_OWNER_CONFIGURATION");
        if config["schema_version"] != 4
            || config["instruments"].as_array().map(Vec::len) != Some(1)
        {
            return Err(invalid());
        }
        let profiles = config["profiles"]
            .as_object()
            .filter(|p| p.len() == 1)
            .ok_or_else(invalid)?;
        let cluster = profiles.keys().next().ok_or_else(invalid)?.clone();
        let symbol = config["instruments"][0]["id"]
            .as_str()
            .ok_or_else(invalid)?;
        let instrument = symbol.parse().map_err(boundary)?;
        let base = config["spot_base_currencies"][symbol]["code"]
            .as_str()
            .ok_or_else(invalid)?;
        let quote = config["currency"]["code"].as_str().ok_or_else(invalid)?;
        let balances = session.account_snapshot()?;
        if !crate::session::sha(venue_source)
            || session.binding().record()["execution"]
                != spot_execution_fingerprint(venue_source, &valuation_rates)
            || valuation_rates.iter().any(|(code, rate)| {
                code == base
                    || code == quote
                    || rate.is_zero()
                    || rate.is_negative()
                    || balances["asset_balances"].get(code).is_none()
            })
        {
            return Err(error("MEMORY_SPOT_VALUATION_BINDING"));
        }
        Ok(Self {
            session,
            scope,
            cluster,
            instrument,
            venue_source: venue_source.to_owned(),
            valuation_rates,
            market: None,
            day_index: 0,
            admission,
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Finish a frozen spot run against the completed original virtual venue.
    pub fn finish_with_venue(
        self,
        venue: &onlyalpha_broker_virtual::CompletedMemoryVenue,
    ) -> Result<CompletedSession> {
        let (source, digest) = venue.spot_source_trace().map_err(boundary)?;
        let protocol_head = venue.protocol()["head"]
            .as_str()
            .ok_or_else(|| error("MEMORY_SPOT_VENUE_COMPLETION_REQUIRED"))?;
        self.finish_with_trace(protocol_head, &source, &digest)
    }

    pub(super) fn finish_with_trace(
        mut self,
        protocol_head: &str,
        source: &[u8],
        digest: &str,
    ) -> Result<CompletedSession> {
        for sequence in 1..=self.session.sequence() {
            self.session.acknowledge(sequence)?;
        }
        self.session
            .finish_spot_source(&self.venue_source, protocol_head, source, digest)
    }

    fn input(&self, at: &OnlyTimestamp, op: &str, payload: Value) -> Result<Value> {
        let sequence = self.session.sequence() + 1;
        let at_ns = u64::try_from(at.unix_nanos()).map_err(boundary)?;
        let day = at.to_datetime().map_err(boundary)?.date().to_string();
        let mut record = self.scope.record();
        let Value::Object(fields) = json!({
            "schema_version":1,"cluster":self.cluster,"revision":self.session.configuration().record()["profiles"][&self.cluster]["revision"],
            "input_id":format!("spot-{sequence}"),"source_ref":format!("spot-source-{sequence}"),
            "time":at_ns,"runtime_sequence":sequence,"trading_day":day,"day_index":self.day_index,
            "op":op,
        }) else {
            unreachable!("input fields")
        };
        record
            .as_object_mut()
            .expect("canonical scope")
            .extend(fields);
        record["payload"] = payload;
        Ok(record)
    }
}

impl<P> EconomicOwner for SpotSessionOwner<P>
where
    P: FnMut(&OrderIntent, &OnlyTimestamp, &OnlyDecimal) -> Result<Value>,
{
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn prepare_market(&mut self, market: &MarketBar) -> Result<()> {
        if market.instruments() != std::slice::from_ref(&self.instrument) {
            return Err(error("MEMORY_SPOT_MARKET_SCOPE"));
        }
        let price: OnlyDecimal = market.cohort()[0]
            .get("close")
            .and_then(Option::as_ref)
            .ok_or_else(|| error("MEMORY_SPOT_MARK_MISSING"))?
            .to_string()
            .parse()
            .map_err(boundary)?;
        if price.is_negative() || price.is_zero() {
            return Err(error("MEMORY_SPOT_MARK_MISSING"));
        }
        let day = market.timestamp().to_datetime().map_err(boundary)?.date();
        if self
            .market
            .as_ref()
            .is_none_or(|(previous, _)| previous.to_datetime().is_ok_and(|time| time.date() != day))
        {
            self.day_index += 1;
        }
        self.market = Some((market.timestamp().clone(), price));
        Ok(())
    }

    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        self.strategy_account(at)?
            .ok_or_else(|| error("MEMORY_SPOT_EQUITY_UNAVAILABLE"))
    }

    fn instrument_open_orders(
        &self,
        at: &OnlyTimestamp,
        instrument: &OnlyInstrumentId,
    ) -> Result<Vec<onlyalpha_strategy::callback::OpenOrder>> {
        if instrument != &self.instrument || !self.session.has_frozen_spot_valuation_at(at) {
            return Err(error("MEMORY_SPOT_ORDER_VIEW"));
        }
        if self.session.no_active_orders_at(at)? {
            return Ok(Vec::new());
        }
        let book = self.session.portfolio_book(at, vec![instrument.clone()])?;
        Ok(book.open_orders().to_vec())
    }

    fn strategy_account(&self, at: &OnlyTimestamp) -> Result<Option<ReadonlyAccountState>> {
        if !self.session.has_frozen_spot_valuation_at(at) {
            return Err(error("MEMORY_SPOT_VALUATION_TIME"));
        }
        let account = self.session.account_snapshot()?;
        if account.get("equity") == Some(&Value::Null)
            && account["valuation_status"] == "UNAVAILABLE"
        {
            return Ok(None);
        }
        account_at(
            &self.cluster,
            at,
            &account,
            self.session.position_order_book()?,
        )
        .map(Some)
    }

    fn cancel_open(
        &mut self,
        order: &onlyalpha_strategy::callback::OpenOrder,
        reason: &'static str,
        at: &OnlyTimestamp,
    ) -> Result<BrokerCommand> {
        let request = self.session.strategy_cancel_request(order, reason, at)?;
        let payload = json!({"schema_version":1,"order":request.order_id().value(),
            "request_id":request.request_id().value(),"reason":request.reason()});
        self.session.apply(&TradingInput::from_record(
            self.input(at, "CANCEL", payload)?,
        )?)?;
        let command = self
            .session
            .cash_cancel_command(&self.scope, request.request_id())
            .map_err(boundary)?;
        if command.cancel_request().as_ref() != Some(&request) {
            return Err(error("MEMORY_SPOT_CANCEL_CONFLICT"));
        }
        Ok(command)
    }

    fn admit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<Admission> {
        if self.session.reconciling_venue_facts().next().is_some()
            && intent.side().as_str() == "BUY"
        {
            return Ok(Admission {
                facts: vec![
                    json!({"kind":"SPOT_ADMISSION_REJECTED","reason":"MEMORY_VENUE_RECONCILIATION_REQUIRED"}),
                ],
                command: None,
            });
        }
        let price = self
            .market
            .as_ref()
            .filter(|(time, _)| time == at)
            .map(|(_, price)| price)
            .ok_or_else(|| error("MEMORY_SPOT_MARK_MISSING"))?;
        let mut payload = (self.admission)(intent, at, price)?;
        let request = OnlyOrderRequest::from_record(&payload["request"]).map_err(boundary)?;
        if request.instrument_id() != &self.instrument
            || request.instrument_id() != intent.instrument()
            || request.side() != &intent.side()
            || request.order_type() != &intent.order_type()
            || request.time_in_force() != &intent.time_in_force()
            || request.quantity().as_ref().map(|qty| qty.value()) != intent.quantity()
            || request.quote_budget().as_ref() != intent.quote_budget()
            || request.price().as_ref().map(|price| price.value()) != intent.limit_price()
        {
            return Err(error("MEMORY_SPOT_INTENT_MISMATCH"));
        }
        let now = u64::try_from(at.unix_nanos()).map_err(boundary)?;
        let order = self
            .session
            .fee_order_preview(&self.cluster, &payload["request"], now)?["order_id"]["value"]
            .clone();
        payload["order"] = order.clone();
        let input = TradingInput::from_record(self.input(at, "ADMIT", payload)?)?;
        let applied = match self.session.apply(&input) {
            Ok(applied) => applied,
            Err(err)
                if matches!(
                    err.0.as_str(),
                    "EXECUTION_RISK_DENIED"
                        | "EXECUTION_ACCOUNT_CAPACITY_DENIED"
                        | "MEMORY_VENUE_RECONCILIATION_REQUIRED"
                ) =>
            {
                return Ok(Admission {
                    facts: vec![json!({"kind":"SPOT_ADMISSION_REJECTED","reason":err.0})],
                    command: None,
                });
            }
            Err(err) => return Err(err),
        };
        let snapshot = self.session.order(
            &self.cluster,
            order.as_str().ok_or_else(|| error("MEMORY_SPOT_ORDER"))?,
        )?;
        let command = BrokerCommand::decode(&json!({"schema_version":1,"scope":self.scope.record(),
            "operation":"SUBMIT","command_id":format!("SUBMIT-{}",fingerprint(input.record())),
            "order":order,"client":snapshot["client_order_id"]["value"],"request":request.to_record(),
        })).map_err(boundary)?;
        Ok(Admission {
            facts: vec![applied.record()],
            command: Some(command),
        })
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
        if broker.source_binding() != self.venue_source {
            return Err(error("TRADING_TASK_VENUE_BINDING_MISMATCH"));
        }
        let raw = fact.record();
        if raw["kind"] == "SPOT_FEE" {
            return self.session.observe_spot_fee(fact, broker);
        }
        if self.simulation_receipt(fact).map_err(boundary)?.is_some() {
            return Ok(());
        }
        let order = &raw["payload"]["order"];
        let (op, payload) = match raw["kind"].as_str() {
            Some("ACCEPTED") => (
                "ACCEPT",
                json!({"schema_version":1,"order":order,"venue_order":raw["payload"]["venue"]}),
            ),
            Some("TRADE") => ("FILL", json!({"schema_version":1,"order":order})),
            Some(kind @ ("EXPIRED" | "CANCELLED" | "FILLED" | "REJECTED")) => (
                "TERMINAL",
                json!({"schema_version":1,"order":order,"outcome":kind}),
            ),
            _ => return Err(error("MEMORY_SPOT_OBSERVATION_KIND")),
        };
        let at = OnlyTimestamp::from_unix_nanos(visible_ns.into());
        let mut input = self.input(&at, op, payload)?;
        input["broker_record"] = raw;
        self.session
            .apply_spot_venue(&TradingInput::from_record(input)?, broker)?;
        Ok(())
    }
}

impl<P> FiniteRuntimeReader for SpotSessionOwner<P> {
    fn simulation_replay_intent(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<SimulationIntent, onlyalpha_broker::Error> {
        self.session.simulation_replay_intent(command)
    }
    fn simulation_intent(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<SimulationIntent, onlyalpha_broker::Error> {
        self.session.simulation_intent(command)
    }
    fn simulation_order(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<Option<OrderView>, onlyalpha_broker::Error> {
        self.session.simulation_order(command)
    }
    fn simulation_receipt(
        &self,
        fact: &Fact,
    ) -> std::result::Result<Option<ApplicationReceipt>, onlyalpha_broker::Error> {
        self.session.simulation_receipt(fact)
    }
}

impl<P> FiniteEconomicOwner for SpotSessionOwner<P>
where
    P: FnMut(&OrderIntent, &OnlyTimestamp, &OnlyDecimal) -> Result<Value>,
{
    fn configuration(&self) -> &RunConfiguration {
        self.session.configuration()
    }

    fn finite_application_inputs(&self) -> Option<(&str, &[Arc<crate::AppliedEvent>])> {
        Some((
            self.session.binding().record()["input_pin"].as_str()?,
            self.session.retained_facts(),
        ))
    }

    fn apply_frozen_spot_market(
        &mut self,
        broker: &MemoryBroker,
        cut: &Arc<SpotMarketCut>,
        index: usize,
        market: &MarketBar,
    ) -> Result<()> {
        let observation = cut
            .inputs
            .records()
            .get(index)
            .ok_or_else(|| error("MEMORY_SPOT_MARKET_CUT"))?;
        let bar = observation.bar();
        if market.instruments() != std::slice::from_ref(bar.instrument_id())
            || market.timestamp().unix_nanos() != &observation.visible_ns()
        {
            return Err(error("MEMORY_SPOT_MARKET_SCOPE"));
        }
        let rates = self
            .valuation_rates
            .iter()
            .map(|(asset, rate)| (asset.clone(), rate.to_string()))
            .collect::<BTreeMap<_, _>>();
        let mut payload =
            json!({"schema_version":1,"venue_source":self.venue_source,"strategy_rates":rates});
        payload["market_input"] = if self
            .session
            .configuration()
            .record()
            .get("minute_input_pin")
            .is_some()
        {
            onlyalpha_execution::minute_bar_reference(index, bar)
        } else {
            observation.record()
        };
        let input = TradingInput::from_record(self.input(
            market.timestamp(),
            "SPOT_VALUATION",
            payload,
        )?)?;
        self.session.apply_spot_market_input(&input, cut, broker)
    }

    fn frozen_venue_binding(&self) -> Option<(&str, &str)> {
        Some((
            &self.venue_source,
            self.session.binding().record()["input_pin"].as_str()?,
        ))
    }
}

#[cfg(test)]
#[path = "../tests/spot_backtest_port.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/spot_fee_port.rs"]
mod fee_tests;
