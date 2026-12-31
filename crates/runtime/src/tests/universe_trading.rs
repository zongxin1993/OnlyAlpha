use super::*;

#[path = "universe_recovery.rs"]
mod recovery;
#[path = "weekly_portfolio_backtest.rs"]
mod weekly_portfolio_backtest;
use crate::trading::backtest::FillQuantum;
use crate::{RunBinding, RunConfiguration, Session, TradingInput, support};
use onlyalpha_broker::{
    BrokerCommand, Capabilities, Connection, DispatchResult, Fact, MemoryBroker, Scope, TradingPort,
};
use onlyalpha_domain::{
    enums::{OnlyOrderType, OnlyTimeInForce},
    fee::OnlyOrderFeePolicyBinding,
    time::OnlyUtcDateTime,
};
use onlyalpha_universe::{Adjustment, AdjustmentRevision, Anchor, Coverage, SourceEvidence};
use serde_json::Value;

fn instant(text: &str) -> OnlyTimestamp {
    OnlyTimestamp::from_datetime(text.parse::<OnlyUtcDateTime>().unwrap())
}

fn calendar() -> OnlyTradingCalendar {
    OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":"test"},
        "venue_id":{"schema_version":1,"value":"XSHG"},
        "timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"regular","opens_at":"09:00:00","closes_at":"15:00:00",
            "session_type":"REGULAR","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],
        "holidays":[],"weekend_days":[5,6],"session_profile_id":null,"special_schedules":[],
        "calendar_version":1,"effective_from":null,"effective_to":null
    })).unwrap()
}

fn departure(a: &OnlyInstrumentId, b: &OnlyInstrumentId, c: &OnlyInstrumentId) -> TradingUniverse {
    let evidence = SourceEvidence {
        source: "test-feed".into(),
        version: "1".into(),
        reference: "archive".into(),
    };
    let start = instant("2026-11-30T00:00:00Z");
    let end = instant("2026-12-03T23:59:59Z");
    let anchor = Anchor {
        pool_id: "pool".into(),
        effective_at: start.clone(),
        available_at: start.clone(),
        members: vec![a.clone(), b.clone()],
        evidence: evidence.clone(),
    };
    let coverage = Coverage {
        effective_from: start.clone(),
        effective_through: end.clone(),
        known_from: start,
        known_through: end,
        evidence: evidence.clone(),
    };
    let change = AdjustmentRevision {
        batch_id: "departure".into(),
        revision_id: "original".into(),
        predecessor: None,
        sequence: None,
        effective_at: instant("2026-12-02T09:00:00Z"),
        available_at: instant("2026-12-01T10:00:00Z"),
        adjustment: Adjustment::Change {
            added: vec![c.clone()],
            removed: vec![a.clone()],
        },
        evidence,
    };
    TradingUniverse::new(
        Arc::new(Universe::historical(anchor, vec![coverage], [change]).unwrap()),
        calendar(),
        "a".repeat(64),
    )
    .unwrap()
}

fn axis() -> [OnlyInstrumentId; 3] {
    ["600000.XSHG", "600001.XSHG", "600002.XSHG"].map(|id| id.parse().unwrap())
}

#[test]
fn admission_rechecks_delayed_buys_and_preserves_verified_closes() {
    let [a, b, c] = axis();
    let universe = departure(&a, &b, &c);
    let decision = instant("2026-12-01T15:00:00Z");
    let opened = instant("2026-12-02T09:00:00Z");
    let unknown = instant("2026-12-04T09:00:00Z");
    let old = universe.resolve(&decision).unwrap().unwrap();
    let intent = |side| {
        OrderIntent::new(
            a.clone(),
            side,
            OnlyOrderType::Market,
            "600".parse().unwrap(),
            None,
            OnlyTimeInForce::Gtc,
            "decision",
        )
        .unwrap()
    };
    let buy = PortfolioIntent::new(
        intent(OnlyOrderSide::Buy),
        universe.clone(),
        &decision,
        &old,
        "binding",
        PortfolioAdmissionTiming::NextObservation,
    );
    let close = PortfolioIntent::new(
        intent(OnlyOrderSide::Sell),
        universe,
        &decision,
        &old,
        "binding",
        PortfolioAdmissionTiming::NextObservation,
    );
    let pos = ReadonlyPosition::new(a.clone(), "1000".parse().unwrap(), None).unwrap();
    let book = |at: &OnlyTimestamp| {
        let account = ReadonlyAccountState::new(
            at.clone(),
            "10000".parse().unwrap(),
            "22000".parse().unwrap(),
            vec![pos.clone()],
        )
        .unwrap();
        PortfolioBook::new(account, vec![], vec![a.clone(), b.clone(), c.clone()]).unwrap()
    };
    assert!(
        buy.check_admission(&decision, &book(&decision))
            .unwrap()
            .is_some()
    );
    assert!(
        buy.check_admission(&opened, &book(&opened))
            .unwrap()
            .is_none()
    );
    let allowed = close
        .check_admission(&opened, &book(&opened))
        .unwrap()
        .unwrap();
    assert_eq!(allowed.decision_at, decision);
    assert_eq!(allowed.admission_at, opened);
    assert_ne!(
        allowed.admission_membership.as_deref(),
        Some(old.proof_fingerprint())
    );
    assert!(
        buy.check_admission(&unknown, &book(&unknown))
            .unwrap()
            .is_none()
    );
    assert!(
        close
            .check_admission(&unknown, &book(&unknown))
            .unwrap()
            .unwrap()
            .admission_membership
            .is_none()
    );
}

#[derive(Default)]
struct ControlledVenue {
    dispatched: Vec<BrokerCommand>,
}

impl TradingPort for ControlledVenue {
    fn capabilities(&self) -> Capabilities {
        Capabilities::new(&[
            "SUBMIT_ORDER",
            "LIMIT_ORDER",
            "MARKET_ORDER",
            "PARTIAL_FILL",
            "CANCEL_ORDER",
        ])
        .unwrap()
    }

    fn dispatch(
        &mut self,
        command: &BrokerCommand,
    ) -> std::result::Result<DispatchResult, onlyalpha_broker::Error> {
        self.dispatched.push(command.clone());
        Ok(DispatchResult::Received)
    }
}

struct CashFixture {
    session: Session,
    journal: MemoryBroker,
    venue: ControlledVenue,
    scope: Scope,
    fill_model: FillQuantum,
}

#[derive(Clone, Copy)]
struct FixtureTime<'a> {
    at: &'a OnlyTimestamp,
    trading_day: &'a str,
    day_index: u64,
}

fn fill_model(configuration: &RunConfiguration) -> FillQuantum {
    FillQuantum::new(
        configuration,
        &"f".repeat(64),
        &onlyalpha_domain::value::OnlyQuantity::new("100".parse().unwrap(), 0).unwrap(),
    )
    .unwrap()
}

fn pin_fill_model(input: &mut Value, model: &FillQuantum) {
    let payload = &mut input["payload"];
    payload["schema_version"] = json!(2);
    payload["request"]["metadata"]["replay_policy"] = json!(model.policy());
    payload["settlement_fill_contract"] = model
        .contract(
            payload["fee_contract"]["estimate"]["assumptions_fingerprint"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
}

impl CashFixture {
    fn new() -> Self {
        let pin = "c".repeat(64);
        Self::with_pins("revision", &pin, &pin, &pin)
    }

    fn with_pins(revision: &str, input_pin: &str, definition: &str, execution: &str) -> Self {
        let mut record = support::config();
        record["profiles"]["cluster"]["revision"] = json!(revision);
        record["initial_cash"] = json!("20001.00");
        record["capitals"]["cluster"] = json!("20001.00");
        let instruments = record["instruments"].as_array_mut().unwrap();
        let template = instruments[0].clone();
        for id in &axis()[1..] {
            let mut item = template.clone();
            item["id"] = json!(id.to_string());
            instruments.push(item);
        }
        record["profiles"]["cluster"]["instruments"] =
            json!(axis().iter().map(ToString::to_string).collect::<Vec<_>>());
        let config = RunConfiguration::from_record(record.clone()).unwrap();
        let pin = "c".repeat(64);
        let fill_model = fill_model(&config);
        let frozen_revision = if crate::session::sha(revision) {
            revision
        } else {
            &pin
        };
        let binding = RunBinding::for_callback(
            &config,
            &pin,
            input_pin,
            frozen_revision,
            definition,
            execution,
        )
        .unwrap()
        .with_execution_fingerprint(fill_model.fingerprint())
        .unwrap();
        let scope = Scope::decode(&json!({
            "engine":record["engine"],"runtime":record["runtime"],"account":record["account"],
            "gateway":record["gateway"],"generation":record["generation"],"runtime_kind":record["runtime_kind"]
        })).unwrap();
        let source = json!({"scope":scope.record(),"fixture":"cash-partial-original"});
        let mut journal = MemoryBroker::new(scope.clone(), &source, &digest(&source), 256).unwrap();
        journal.set_connection(Connection::Ready);
        journal.set_health(true, true, true);
        Self {
            session: Session::new(&config, &binding).unwrap(),
            journal,
            venue: ControlledVenue::default(),
            scope,
            fill_model,
        }
    }

    fn next(&self) -> u64 {
        self.session.sequence() + 1
    }

    fn normalize_execution_scope(session: &Session, input: &mut Value) {
        let revision = session.configuration().record()["profiles"]["cluster"]["revision"].clone();
        input["revision"] = revision.clone();
        for family in ["fees", "settlement", "valuation"] {
            let Some(proof) = input["payload"].get_mut(family) else {
                continue;
            };
            if let Some(p) = proof.as_object_mut()
                && p.get("scope").is_some_and(Value::is_object)
            {
                p.get_mut("scope").expect("validated scope")["revision"] = revision.clone();
                p.remove("source_digest");
                let witness = digest(proof);
                proof["source_digest"] = json!(witness);
            }
        }
    }

    fn input(
        mut record: Value,
        at: &OnlyTimestamp,
        trading_day: &str,
        day_index: u64,
    ) -> TradingInput {
        record["time"] = json!(u64::try_from(at.unix_nanos().clone()).unwrap());
        record["day_index"] = json!(day_index);
        record["trading_day"] = json!(trading_day);
        TradingInput::from_record(record).unwrap()
    }

    fn admit(&mut self, ordinal: u64, time: FixtureTime<'_>) -> BrokerCommand {
        let FixtureTime {
            at,
            trading_day,
            day_index,
        } = time;
        let mut input = support::open(self.next(), if ordinal == 1 { "BUY" } else { "SELL" });
        pin_fill_model(&mut input, &self.fill_model);
        let price = if ordinal == 1 { "10.00" } else { "11.00" };
        let order = support::order(ordinal);
        let request = &mut input["payload"]["request"];
        request["account_id"] = json!({"schema_version":1,"value":"account"});
        request["quantity"]["value"] = json!("1000");
        request["price"]["value"] = json!(price);
        request["time_in_force"] = json!("GTC");
        let request = request.clone();
        support::refresh_market(&mut input);
        let amount = if ordinal == 1 { "10000.00" } else { "11000.00" };
        let fee = &mut input["payload"]["fee_contract"];
        let mut binding = OnlyOrderFeePolicyBinding::from_record(&fee["binding"])
            .unwrap()
            .input();
        binding.bound_at = at.clone();
        binding.fingerprint.clear();
        let binding = OnlyOrderFeePolicyBinding::create(binding).unwrap();
        fee["binding"] = binding.to_record();
        fee["estimate"]["expected"]["binding"] = binding.to_record();
        fee["estimate"]["maximum"]["binding"] = binding.to_record();
        let funding = &mut fee["funding"];
        funding["binding_fingerprint"] = json!(binding.fingerprint());
        funding["principal_reservation"]["amount"] = json!(amount);
        funding["total_reservation"]["amount"] = json!(amount);
        Self::normalize_execution_scope(&self.session, &mut input);
        let input = Self::input(input, at, trading_day, day_index);
        self.session.apply(&input).unwrap();
        let order_state = self.session.order("cluster", &order).unwrap();
        let command = BrokerCommand::decode(&json!({
            "schema_version":1,"scope":self.scope.record(),"operation":"SUBMIT","command_id":format!("submit-{ordinal}"),
            "order":order,"client":order_state["client_order_id"]["value"],"request":request
        })).unwrap();
        self.journal
            .dispatch(&self.session, &mut self.venue, &command)
            .unwrap();
        let mut stage = support::stage(self.next(), ordinal, "DISPATCHED");
        Self::normalize_execution_scope(&self.session, &mut stage);
        self.session
            .apply(&Self::input(stage, at, trading_day, day_index))
            .unwrap();
        command
    }

    fn observation(
        &mut self,
        command: &BrokerCommand,
        source_sequence: u64,
        kind: &str,
        payload: Value,
        economic: Value,
        time: FixtureTime<'_>,
    ) {
        let FixtureTime {
            at,
            trading_day,
            day_index,
        } = time;
        let time = u64::try_from(at.unix_nanos().clone()).unwrap();
        let fact = Fact::decode(&json!({
            "scope":self.scope.record(),"session":"controlled-cash","source_sequence":source_sequence,
            "update_id":format!("update-{source_sequence}"),"correlation":command.order(),
            "causation":command.id(),"ts_event":time,"ts_init":time,"kind":kind,
            "payload":payload,"quality":[]
        })).unwrap();
        self.journal.ingest(std::slice::from_ref(&fact)).unwrap();
        let observed = self.journal.original().observed(fact.identity()).unwrap();
        let mut economic = economic;
        economic["broker_record"] = fact.record();
        Self::normalize_execution_scope(&self.session, &mut economic);
        let input = Self::input(economic, at, trading_day, day_index);
        let original = self.session.apply_cash_venue(&input, &observed).unwrap();
        assert_eq!(
            self.session
                .apply_cash_venue(&input, &observed)
                .unwrap()
                .sequence(),
            original.sequence()
        );
        assert_eq!(self.session.sequence(), original.sequence());
        self.journal
            .acknowledge(&self.session, fact.identity())
            .unwrap();
    }

    fn accept(
        &mut self,
        command: &BrokerCommand,
        ordinal: u64,
        source_sequence: u64,
        time: FixtureTime<'_>,
    ) {
        let venue = format!("venue-{ordinal}");
        let economic = support::input(
            self.next(),
            "ACCEPT",
            json!({"schema_version":1,"order":command.order(),"venue_order":venue}),
        );
        self.observation(
            command,
            source_sequence,
            "ACCEPTED",
            json!({"order":command.order(),"venue":venue}),
            economic,
            time,
        );
    }

    fn fill(
        &mut self,
        command: &BrokerCommand,
        ordinal: u64,
        source_sequence: u64,
        qty: &str,
        price: &str,
        time: FixtureTime<'_>,
    ) {
        let mut input = support::fill(self.next(), ordinal, qty, price, "1.00");
        let order = self.session.order("cluster", command.order()).unwrap();
        let fee = &mut input["payload"]["fees"];
        fee["policy"] = order["fee_policy_binding"]["fingerprint"].clone();
        fee.as_object_mut().unwrap().remove("source_digest");
        fee["source_digest"] = json!(digest(fee));
        let econ = &input["payload"];
        let timestamp = time.at.to_record();
        let update = format!("update-{source_sequence}");
        let fill = json!({
            "schema_version":1,
            "trade_id":{"schema_version":1,"value":econ["trade"]},
            "order_id":{"schema_version":1,"value":command.order()},
            "price":{"schema_version":1,"value":price,"precision":2},
            "quantity":{"schema_version":1,"value":qty,"precision":0},
            "ts_event":timestamp,"ts_init":timestamp,
            "venue_trade_id":{"schema_version":1,"value":econ["venue_trade"]},
            "venue_order_id":{"schema_version":1,"value":econ["venue_order"]},
            "liquidity_side":"UNKNOWN","external_sequence":source_sequence,
            "external_event_id":update,"metadata":{},"reference_price":null
        });
        self.observation(
            command,
            source_sequence,
            "TRADE",
            json!({"order":command.order(),"fill":fill}),
            input,
            time,
        );
    }

    fn value(
        session: &mut Session,
        id: &OnlyInstrumentId,
        price: &str,
        at: &OnlyTimestamp,
    ) -> Result<Value> {
        let sequence = session.sequence() + 1;
        let time = u64::try_from(at.unix_nanos().clone()).unwrap();
        let book = session.position_order_view()?;
        let mut input = support::input(
            sequence,
            "VALUATION",
            json!({"schema_version":1,
                "valuation":"universe-close","version":sequence,"position_evidence":book["position_checkpoint_fingerprint"],
                "economic_version":book["economic_version"],"marks":[{"schema_version":1,
                    "instrument":id.to_string(),"mark":price,"source_ref":"universe-close-source",
                    "family":"CLOSED_BAR","version":sequence,"time":time,"as_of_sequence":sequence
                }]
            }),
        );
        input["payload"]["valuation"] = json!(format!("universe-close-{sequence}"));
        input["payload"]["marks"][0]["source_ref"] =
            json!(format!("universe-close-source-{sequence}"));
        Self::normalize_execution_scope(session, &mut input);
        session
            .apply(&Self::input(input, at, "2026-12-02", 3))
            .map(|fact| fact.record())
    }
}

#[test]
fn either_real_exposure_or_unresolved_order_preserves_retention() {
    let [a, b, _] = axis();
    let position = ReadonlyPosition::new(a.clone(), "400".parse().unwrap(), None).unwrap();
    let order = OpenOrder {
        request_id: "original-sell".parse().unwrap(),
        instrument: a.clone(),
        side: OnlyOrderSide::Sell,
        reduces_exposure: true,
        status: OpenOrderStatus::Unknown,
        filled_quantity: "600".parse().unwrap(),
        remaining_quantity: None,
    };
    let selected = [b];
    assert_eq!(
        retained_instruments(
            &selected,
            std::slice::from_ref(&position),
            std::slice::from_ref(&order)
        ),
        vec![a.clone()]
    );
    assert_eq!(
        retained_instruments(&selected, &[position], &[]),
        vec![a.clone()]
    );
    assert_eq!(
        retained_instruments(&selected, &[], std::slice::from_ref(&order)),
        vec![a.clone()]
    );
    assert!(retained_instruments(&selected, &[], &[]).is_empty());
    assert!(retained_instruments(&[a], &[], &[order]).is_empty());
}

struct WeeklyTarget {
    definition: onlyalpha_strategy::definition::StrategyDefinition,
    calls: std::cell::RefCell<Vec<Vec<OnlyInstrumentId>>>,
}

impl CallbackStrategy for WeeklyTarget {
    fn definition(&self) -> &onlyalpha_strategy::definition::StrategyDefinition {
        &self.definition
    }

    fn execution_fingerprint(&self) -> &str {
        self.definition.artifact_sha256()
    }

    fn on_bar(
        &self,
        _: &onlyalpha_strategy::callback::InstrumentContext<'_>,
    ) -> onlyalpha_strategy::callback::StrategyResult<InstrumentDecision> {
        panic!("portfolio selection must be called for the whole cohort")
    }

    fn on_rebalance(
        &self,
        context: &PortfolioContext<'_>,
    ) -> onlyalpha_strategy::callback::StrategyResult<onlyalpha_strategy::callback::PortfolioDecision>
    {
        use onlyalpha_strategy::callback::{PortfolioDecision, TargetWeight};
        self.calls.borrow_mut().push(
            context
                .universe
                .rows()
                .iter()
                .map(|row| row.instrument.clone())
                .collect(),
        );
        PortfolioDecision::target_weights_unlisted_zero(
            context.universe,
            vec![TargetWeight {
                instrument: axis()[0].clone(),
                weight: "0.5".parse().unwrap(),
            }],
            "first portfolio allocation",
        )
    }
}

struct CashReplayOwner {
    session: Session,
    scope: Scope,
    binding: String,
    expect_admission: bool,
    valuation_available: bool,
    fill_model: FillQuantum,
}

impl super::super::execution::EconomicOwner for CashReplayOwner {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn portfolio_binding(&self) -> Option<&str> {
        Some(&self.binding)
    }

    fn portfolio_book(&self, at: &OnlyTimestamp) -> Result<PortfolioBook> {
        self.session.portfolio_book(at, axis().to_vec())
    }

    fn value_portfolio_market(&mut self, bar: &MarketBar) -> Result<Vec<Value>> {
        if !self.valuation_available
            || !self
                .portfolio_book(bar.timestamp())?
                .account()
                .positions()
                .is_empty()
        {
            return Err(error("TRADING_PORTFOLIO_VALUATION_UNAVAILABLE"));
        }
        Ok(Vec::new())
    }

    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        self.portfolio_book(at).map(|book| book.account().clone())
    }

    fn admit(
        &mut self,
        _: &OrderIntent,
        _: &OnlyTimestamp,
    ) -> Result<super::super::execution::Admission> {
        panic!("expired selection must be blocked before risk admission")
    }

    fn admit_portfolio(
        &mut self,
        intent: &OrderIntent,
        evidence: &PortfolioAdmission,
    ) -> Result<super::super::execution::Admission> {
        assert!(
            self.expect_admission,
            "an exited instrument must never reach risk admission"
        );
        assert_eq!(evidence.binding, self.binding);
        assert_eq!(intent.instrument(), &axis()[0]);
        assert_eq!(intent.side(), OnlyOrderSide::Buy);
        assert_eq!(intent.order_type(), OnlyOrderType::Market);
        let quantity = intent.quantity().unwrap();
        assert_eq!(quantity, &"1000".parse::<OnlyDecimal>().unwrap());
        assert_eq!(evidence.decision_at, instant("2024-12-01T15:00:00Z"));
        assert_eq!(evidence.admission_at, instant("2024-12-02T09:00:00Z"));

        let mut input = support::open(self.session.sequence() + 1, "BUY");
        let order = support::order(1);
        input["revision"] =
            self.session.configuration().record()["profiles"]["cluster"]["revision"].clone();
        let request = &mut input["payload"]["request"];
        let price = std::mem::replace(&mut request["price"], Value::Null);
        request["order_type"] = json!(intent.order_type().as_str());
        request["time_in_force"] = json!(intent.time_in_force().as_str());
        request["quantity"]["value"] = json!(quantity.to_string());
        request["account_id"] = json!({"schema_version":1,"value":"account"});
        // Bind the source cut to the immutable ADMIT and to the Broker command.
        request["metadata"] = json!({
            "decision": intent.reason_code(),
            "portfolio_binding": evidence.binding,
            "replay_policy": self.fill_model.policy(),
            "decision_membership": evidence.decision_membership,
            "decision_at_ns": evidence.decision_at.unix_nanos().to_string(),
            "admission_at_ns": evidence.admission_at.unix_nanos().to_string(),
            "admission_membership": evidence.admission_membership.as_ref().expect("known BUY membership"),
        });
        let request = request.clone();
        let market = &mut input["payload"]["market"];
        market["reference_price"] = price;
        market["notional"] = support::settlement_money("10.00", "1000");
        market["request_digest"] = json!(digest(&request));
        let fee = &mut input["payload"]["fee_contract"];
        let mut binding = OnlyOrderFeePolicyBinding::from_record(&fee["binding"])
            .map_err(boundary)?
            .input();
        binding.bound_at = evidence.admission_at.clone();
        binding.fingerprint.clear();
        let binding = OnlyOrderFeePolicyBinding::create(binding).map_err(boundary)?;
        fee["binding"] = binding.to_record();
        fee["estimate"]["expected"]["binding"] = binding.to_record();
        fee["estimate"]["maximum"]["binding"] = binding.to_record();
        fee["funding"]["binding_fingerprint"] = json!(binding.fingerprint());
        fee["funding"]["principal_reservation"]["amount"] = json!("10000.00");
        fee["funding"]["total_reservation"]["amount"] = json!("10000.00");
        pin_fill_model(&mut input, &self.fill_model);

        let input = CashFixture::input(input, &evidence.admission_at, "2024-12-02", 2);
        let committed = self.session.apply(&input)?;
        let snapshot = self.session.order("cluster", &order)?;
        let command = BrokerCommand::decode(&json!({
            "schema_version":1,"scope":self.scope.record(),"operation":"SUBMIT",
            "command_id":intent.reason_code(),"order":order,"client":snapshot["client_order_id"]["value"],
            "request":committed.input()["payload"]["request"],
        })).map_err(boundary)?;
        Ok(super::super::execution::Admission {
            facts: vec![committed.record()],
            command: Some(command),
        })
    }

    fn apply_venue(&mut self, _: &Fact) -> Result<()> {
        panic!("no order was dispatched")
    }
}

impl onlyalpha_broker::FiniteRuntimeReader for CashReplayOwner {
    fn simulation_intent(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<onlyalpha_broker::SimulationIntent, onlyalpha_broker::Error> {
        self.session.simulation_intent(command)
    }

    fn simulation_order(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<Option<onlyalpha_broker::OrderView>, onlyalpha_broker::Error> {
        self.session.simulation_order(command)
    }

    fn simulation_receipt(
        &self,
        fact: &Fact,
    ) -> std::result::Result<Option<onlyalpha_broker::ApplicationReceipt>, onlyalpha_broker::Error>
    {
        self.session.simulation_receipt(fact)
    }
}

impl super::super::execution::FiniteEconomicOwner for CashReplayOwner {
    fn configuration(&self) -> &RunConfiguration {
        self.session.configuration()
    }
}

struct DeferredVenue {
    scope: Scope,
    market_input: String,
    journal: MemoryBroker,
    controls: ControlledVenue,
    expect_dispatch: bool,
}

impl super::super::execution::VenueFacts<CashReplayOwner> for DeferredVenue {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn stage(&mut self, _: &Fact) -> Result<super::super::execution::ObservationState> {
        panic!("no order was dispatched")
    }

    fn acknowledge(&mut self, _: &CashReplayOwner, _: &Fact) -> Result<()> {
        panic!("no order was dispatched")
    }
}

impl super::super::execution::VirtualVenue<CashReplayOwner> for DeferredVenue {
    fn prepare_market(&mut self, _: &MarketBar) -> Result<()> {
        Ok(())
    }

    fn pending_venue(&mut self) -> Result<Option<Fact>> {
        Ok(None)
    }

    fn dispatch_simulated(
        &mut self,
        owner: &CashReplayOwner,
        command: &BrokerCommand,
    ) -> Result<onlyalpha_broker::CommandState> {
        assert!(self.expect_dispatch, "no order should have been admitted");
        self.journal
            .dispatch(&owner.session, &mut self.controls, command)
            .map_err(boundary)
    }
}

impl super::super::execution::BacktestVenue<CashReplayOwner> for DeferredVenue {
    fn verify_inputs(&self, _: &RunConfiguration, panel: &crate::ResearchPanel) -> Result<()> {
        panel.verify_content(&self.market_input)
    }
}

fn frozen_backtest_with_member_at_admission(
    expect_admission: bool,
    coverage_gap: bool,
    valuation_available: bool,
) {
    use crate::{
        EventOutcome, OnlyAlphaRuntime, ResearchPanel,
        trading::{backtest::FrozenReplay, execution::VirtualExecution},
    };
    use onlyalpha_strategy::definition::{FactorBinding, StrategyDefinition};

    let [a, b, c] = axis();
    let close = instant("2024-12-01T15:00:00Z");
    let next_open = instant("2024-12-02T09:00:00Z");
    let after_open = instant("2024-12-02T09:01:00Z");
    let effective = if expect_admission {
        &after_open
    } else {
        &next_open
    };
    let authority = SourceEvidence {
        source: "archive".into(),
        version: "1".into(),
        reference: "december".into(),
    };
    let mut coverage = vec![Coverage {
        effective_from: close.clone(),
        effective_through: after_open.clone(),
        known_from: close.clone(),
        known_through: after_open.clone(),
        evidence: authority.clone(),
    }];
    if coverage_gap {
        let mut resumed = coverage[0].clone();
        resumed.known_from = after_open.clone();
        coverage[0].known_through = close.clone();
        coverage.push(resumed);
    }
    let history = Arc::new(
        Universe::historical(
            Anchor {
                pool_id: "pool".into(),
                effective_at: close.clone(),
                available_at: close.clone(),
                members: vec![a.clone(), b.clone()],
                evidence: authority.clone(),
            },
            coverage,
            [AdjustmentRevision {
                batch_id: "next-open".into(),
                revision_id: "first".into(),
                predecessor: None,
                sequence: None,
                effective_at: effective.clone(),
                available_at: close.clone(),
                adjustment: Adjustment::Change {
                    added: vec![c.clone()],
                    removed: vec![a.clone()],
                },
                evidence: authority,
            }],
        )
        .unwrap(),
    );
    let mut schedule = calendar().to_record();
    schedule["weekend_days"] = json!([4, 5]);
    let universe = TradingUniverse::new(
        history.clone(),
        OnlyTradingCalendar::from_record(&schedule).unwrap(),
        "a".repeat(64),
    )
    .unwrap();
    let calendar_digest = universe.input().calendar_version.clone();
    let visibility = universe.input().visibility_policy_sha256.clone();
    let factors = [FrozenFactor {
        revision: "e".repeat(64),
        expression: NamedFactorExpr::compile("relative", "CSDemean($close)").unwrap(),
    }];
    let definition = StrategyDefinition::new(
        StrategySchedule::PortfolioWeeklyClose,
        "b".repeat(64),
        BTreeMap::from([(
            "relative".into(),
            FactorBinding {
                revision: factors[0].revision.clone(),
                expression_sha256: factors[0].expression_sha256(),
            },
        )]),
        BTreeMap::new(),
        universe.input().clone(),
    )
    .unwrap();
    let strategy = WeeklyTarget {
        definition,
        calls: Default::default(),
    };
    let fixture = CashFixture::new();
    let mut config_record = fixture.session.configuration().record().clone();
    config_record["profiles"]["cluster"]["revision"] = json!(strategy.definition.fingerprint());
    let configuration = RunConfiguration::from_record(config_record).unwrap();
    let template: Value = serde_json::from_str(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let specs = axis()
        .into_iter()
        .map(|id| {
            let mut record = template["record"].clone();
            record["instrument_id"] = id.to_record();
            record["quote_currency"] = configuration.record()["currency"].clone();
            record["settlement_currency"] = record["quote_currency"].clone();
            OnlyInstrumentSpecification::from_record(&record).unwrap()
        })
        .collect::<Vec<_>>();
    let callback = PortfolioCallback::new(
        &strategy,
        &factors,
        universe,
        specs,
        PortfolioAdmissionTiming::NextObservation,
    )
    .unwrap();
    let checksum = "d".repeat(64);
    let times = [close, next_open, after_open];
    let panel = ResearchPanel::new(
        &checksum,
        axis()
            .into_iter()
            .zip(["10", "20", "22"])
            .map(|(id, price)| {
                (
                    id,
                    times.to_vec(),
                    BTreeMap::from([(
                        "close".into(),
                        vec![Some(price.parse().unwrap()); times.len()],
                    )]),
                )
            })
            .collect(),
        0,
    )
    .unwrap();
    let panel = if coverage_gap {
        panel
    } else {
        panel
            .with_universe(&history, &times, &calendar_digest, &visibility)
            .unwrap()
    };
    let fill_model = fill_model(&configuration);
    let binding = RunBinding::for_callback(
        &configuration,
        &checksum,
        panel.content_digest(),
        strategy.definition.fingerprint(),
        strategy.definition.fingerprint(),
        strategy.execution_fingerprint(),
    )
    .unwrap()
    .with_execution_fingerprint(fill_model.fingerprint())
    .unwrap();
    let owner = CashReplayOwner {
        session: Session::new(&configuration, &binding).unwrap(),
        scope: fixture.scope.clone(),
        binding: callback.fingerprint().into(),
        expect_admission,
        valuation_available,
        fill_model,
    };
    let execution = VirtualExecution::new(
        owner,
        DeferredVenue {
            scope: fixture.scope,
            market_input: panel.content_digest().into(),
            journal: fixture.journal,
            controls: fixture.venue,
            expect_dispatch: expect_admission,
        },
    )
    .unwrap();
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime
        .backtest_with_ports(
            FrozenReplay::new(&panel, &checksum, panel.content_digest()).unwrap(),
            &configuration,
            callback.factors(),
            callback,
            execution,
        )
        .unwrap();
    let mut rows = Vec::new();
    task.run(|_, event| {
        if let EventOutcome::Market(outcome) = event {
            rows.push(outcome);
        }
        Ok(())
    })
    .unwrap();
    if !valuation_available {
        assert!(strategy.calls.borrow().is_empty());
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row.intents().is_empty()
            && row.portfolio().unwrap().decision_block.as_deref()
                == Some("TRADING_PORTFOLIO_VALUATION_UNAVAILABLE")));
        assert_eq!(task.execution().owner().session.sequence(), 0);
        assert!(task.execution().venue().controls.dispatched.is_empty());
        return;
    }
    assert_eq!(*strategy.calls.borrow(), vec![vec![a.clone(), b.clone()]]);
    assert_eq!(rows[0].intents()[0].instrument(), &a);
    assert_eq!(rows[0].facts()[0]["kind"], "PORTFOLIO_ADMISSION_DEFERRED");
    if expect_admission {
        let fact = &rows[1].facts()[0];
        let command = &task.execution().venue().controls.dispatched[0];
        assert_eq!(task.execution().venue().controls.dispatched.len(), 1);
        assert_eq!(fact["input"]["op"], "ADMIT");
        assert_eq!(
            fact["input"]["payload"]["request"],
            command.record()["request"]
        );
        assert_eq!(command.id(), rows[0].intents()[0].intent().reason_code());
        assert_eq!(task.execution().owner().session.sequence(), 1);
        assert_eq!(
            rows[1]
                .portfolio()
                .unwrap()
                .membership
                .as_ref()
                .unwrap()
                .members(),
            &[a.clone(), b.clone()]
        );
        assert_eq!(rows[2].portfolio().unwrap().retained, Some(vec![a.clone()]));
    } else {
        assert_eq!(rows[1].facts()[0]["kind"], "PORTFOLIO_ADMISSION_REJECTED");
        assert_eq!(
            rows[1].facts()[0]["decision"],
            rows[0].intents()[0].intent().reason_code()
        );
        assert!(task.execution().venue().controls.dispatched.is_empty());
        assert_eq!(task.execution().owner().session.sequence(), 0);
    }
    if coverage_gap {
        let gap = rows[1].portfolio().unwrap();
        assert!(gap.membership.is_none());
        assert_eq!(
            gap.decision_block.as_deref(),
            Some("TRADING_PORTFOLIO_MEMBERSHIP_UNKNOWN")
        );
        assert_eq!(rows[1].values(), &[vec![None], vec![None], vec![None]]);
        assert!(rows[2].portfolio().unwrap().decision_block.is_none());
    }
    assert_eq!(
        rows[2]
            .portfolio()
            .unwrap()
            .membership
            .as_ref()
            .unwrap()
            .members(),
        &[b, c]
    );
    assert_eq!(
        rows[2].values(),
        &[
            vec![None],
            vec![Some("-1".parse().unwrap())],
            vec![Some("1".parse().unwrap())]
        ]
    );
    let saved = task.engine().checkpoint().unwrap();
    let mut restored = task.engine().clone();
    let position = task.engine().checkpoint_position();
    restored
        .restore_checkpoint_record(&saved, Some(&position))
        .unwrap();
    assert_eq!(restored.checkpoint().unwrap(), saved);
    let mut foreign = saved;
    foreign["portfolio"]["last_membership"] = json!("a".repeat(64));
    assert!(
        restored
            .restore_checkpoint_record(&foreign, Some(&position))
            .is_err()
    );
}

#[test]
fn frozen_backtest_rechecks_a_weekly_buy_at_the_next_open() {
    frozen_backtest_with_member_at_admission(false, false, true);
}

#[test]
fn frozen_backtest_admits_and_dispatches_the_verified_weekly_buy_before_departure() {
    frozen_backtest_with_member_at_admission(true, false, true);
}

#[test]
fn frozen_backtest_resumes_section_when_coverage_returns() {
    frozen_backtest_with_member_at_admission(false, true, true);
}

#[test]
fn unproved_market_valuation_blocks_decisions_even_with_a_readable_portfolio_book() {
    frozen_backtest_with_member_at_admission(false, false, false);
}

struct HoldExitPortfolio {
    definition: onlyalpha_strategy::definition::StrategyDefinition,
    calls: std::cell::Cell<u64>,
    equity: OnlyDecimal,
}

impl CallbackStrategy for HoldExitPortfolio {
    fn definition(&self) -> &onlyalpha_strategy::definition::StrategyDefinition {
        &self.definition
    }

    fn execution_fingerprint(&self) -> &str {
        self.definition.artifact_sha256()
    }

    fn on_bar(
        &self,
        _: &onlyalpha_strategy::callback::InstrumentContext<'_>,
    ) -> onlyalpha_strategy::callback::StrategyResult<InstrumentDecision> {
        panic!("expected the portfolio callback")
    }

    fn on_rebalance(
        &self,
        context: &PortfolioContext<'_>,
    ) -> onlyalpha_strategy::callback::StrategyResult<onlyalpha_strategy::callback::PortfolioDecision>
    {
        self.calls.set(self.calls.get() + 1);
        assert_eq!(
            context.account.cash_available,
            &"16599".parse::<OnlyDecimal>().unwrap()
        );
        assert_eq!(context.account.total_equity, &self.equity);
        let [a, b, c] = axis();
        assert_eq!(
            context
                .universe
                .rows()
                .iter()
                .map(|row| row.instrument.clone())
                .collect::<Vec<_>>(),
            vec![b, c]
        );
        assert_eq!(context.positions.len(), 1);
        assert_eq!(context.positions[0].instrument(), &a);
        assert_eq!(
            context.positions[0].quantity(),
            &"400".parse::<OnlyDecimal>().unwrap()
        );
        assert_eq!(context.open_orders.len(), 1);
        assert_eq!(context.open_orders[0].instrument, a);
        assert_eq!(
            context.open_orders[0].filled_quantity,
            "600".parse::<OnlyDecimal>().unwrap()
        );
        assert_eq!(
            context.open_orders[0].remaining_quantity,
            Some("400".parse::<OnlyDecimal>().unwrap())
        );
        onlyalpha_strategy::callback::PortfolioDecision::hold("保留原持仓和未终结订单")
    }
}

struct OriginalExitOwner {
    session: Session,
    scope: Scope,
    binding: String,
    partial: TradingInput,
    terminal: TradingInput,
}

impl super::super::execution::EconomicOwner for OriginalExitOwner {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn portfolio_binding(&self) -> Option<&str> {
        Some(&self.binding)
    }

    fn portfolio_book(&self, at: &OnlyTimestamp) -> Result<PortfolioBook> {
        self.session.portfolio_book(at, axis().to_vec())
    }

    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        self.portfolio_book(at).map(|book| book.account().clone())
    }

    fn admit(
        &mut self,
        _: &OrderIntent,
        _: &OnlyTimestamp,
    ) -> Result<super::super::execution::Admission> {
        panic!("hold must not submit a new order")
    }

    fn apply_venue(&mut self, _: &Fact) -> Result<()> {
        panic!("venue event must be applied against the original broker observation")
    }

    fn apply_original_venue(&mut self, observed: &onlyalpha_broker::ObservedFact) -> Result<()> {
        let raw = observed.fact().record();
        let input = match raw["kind"].as_str() {
            Some("TRADE") => &self.partial,
            Some("CANCELLED") => &self.terminal,
            _ => panic!("unexpected original venue observation"),
        };
        let applied = self.session.apply_cash_venue(input, observed)?;
        assert_eq!(
            self.session.apply_cash_venue(input, observed)?.sequence(),
            applied.sequence()
        );
        Ok(())
    }

    fn value_portfolio_market(&mut self, bar: &MarketBar) -> Result<Vec<Value>> {
        let [a, _, _] = axis();
        let index = bar
            .instruments()
            .iter()
            .position(|id| id == &a)
            .expect("retained leg");
        let mark = bar.cohort()[index]["close"]
            .as_ref()
            .expect("present retained mark")
            .with_scale(2)
            .to_plain_string();
        CashFixture::value(&mut self.session, &a, &mark, bar.timestamp()).map(|fact| vec![fact])
    }
}

impl onlyalpha_broker::FiniteRuntimeReader for OriginalExitOwner {
    fn simulation_intent(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<onlyalpha_broker::SimulationIntent, onlyalpha_broker::Error> {
        self.session.simulation_intent(command)
    }
    fn simulation_order(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<Option<onlyalpha_broker::OrderView>, onlyalpha_broker::Error> {
        self.session.simulation_order(command)
    }
    fn simulation_receipt(
        &self,
        fact: &Fact,
    ) -> std::result::Result<Option<onlyalpha_broker::ApplicationReceipt>, onlyalpha_broker::Error>
    {
        self.session.simulation_receipt(fact)
    }
}

impl super::super::execution::FiniteEconomicOwner for OriginalExitOwner {
    fn configuration(&self) -> &RunConfiguration {
        self.session.configuration()
    }
}

struct OriginalExitVenue {
    scope: Scope,
    market_input: String,
    journal: MemoryBroker,
    partial: Option<Fact>,
    terminal: Option<Fact>,
}

impl super::super::execution::VenueFacts<OriginalExitOwner> for OriginalExitVenue {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn stage(&mut self, fact: &Fact) -> Result<super::super::execution::ObservationState> {
        super::super::execution::ObservationState::from_broker(self.journal.original(), fact)?
            .ok_or_else(|| error("TRADING_VENUE_UNOBSERVED"))
    }

    fn original_observation(&self, fact: &Fact) -> Result<Option<onlyalpha_broker::ObservedFact>> {
        self.journal
            .original()
            .observed(fact.identity())
            .map(Some)
            .map_err(boundary)
    }

    fn acknowledge(&mut self, owner: &OriginalExitOwner, fact: &Fact) -> Result<()> {
        self.journal
            .acknowledge(&owner.session, fact.identity())
            .map_err(boundary)
    }
}

impl super::super::execution::VirtualVenue<OriginalExitOwner> for OriginalExitVenue {
    fn prepare_market(&mut self, bar: &MarketBar) -> Result<()> {
        if let Some(fact) = &self.partial {
            let at = u64::try_from(bar.timestamp().unix_nanos().clone()).map_err(boundary)?;
            if fact.record()["ts_event"]
                .as_u64()
                .expect("fixture event time")
                <= at
            {
                let fact = self.partial.take().expect("scheduled partial");
                self.journal.ingest(&[fact]).map_err(boundary)?;
            }
        }
        Ok(())
    }

    fn pending_venue(&mut self) -> Result<Option<Fact>> {
        Ok(self.journal.pending().first().cloned())
    }

    fn finish_market_input(&mut self) -> Result<()> {
        assert!(self.partial.is_none());
        let fact = self.terminal.take().expect("scheduled terminal");
        self.journal.ingest(&[fact]).map_err(boundary)
    }

    fn dispatch_simulated(
        &mut self,
        _: &OriginalExitOwner,
        _: &BrokerCommand,
    ) -> Result<onlyalpha_broker::CommandState> {
        panic!("hold must not dispatch a new order")
    }
}

impl super::super::execution::BacktestVenue<OriginalExitOwner> for OriginalExitVenue {
    fn verify_inputs(&self, _: &RunConfiguration, panel: &crate::ResearchPanel) -> Result<()> {
        panel.verify_content(&self.market_input)
    }
}

fn original_exit_fact(
    scope: &Scope,
    command: &BrokerCommand,
    source_sequence: u64,
    kind: &str,
    payload: Value,
    at: &OnlyTimestamp,
) -> Fact {
    let time = u64::try_from(at.unix_nanos().clone()).unwrap();
    Fact::decode(&json!({
        "scope":scope.record(),"session":"controlled-cash","source_sequence":source_sequence,
        "update_id":format!("update-{source_sequence}"),"correlation":command.order(),
        "causation":command.id(),"ts_event":time,"ts_init":time,"kind":kind,"payload":payload,"quality":[]
    })).unwrap()
}

fn backtest_original_partial_exit(
    mark: &str,
) -> (String, String, Vec<Option<bigdecimal::BigDecimal>>) {
    use crate::{
        EventOutcome, OnlyAlphaRuntime, ResearchPanel, TradingEvent,
        trading::{backtest::FrozenReplay, execution::VirtualExecution},
    };
    use onlyalpha_strategy::definition::{FactorBinding, StrategyDefinition};

    let [a, b, c] = axis();
    let base_universe = departure(&a, &b, &c);
    let mut schedule = calendar().to_record();
    // In this frozen calendar Dec 2 is the week's last session.
    schedule["holidays"] = json!(["2026-12-03", "2026-12-04"]);
    let pool = TradingUniverse::new(
        base_universe.universe.clone(),
        OnlyTradingCalendar::from_record(&schedule).unwrap(),
        "a".repeat(64),
    )
    .unwrap();
    let factors = [FrozenFactor {
        revision: "e".repeat(64),
        expression: NamedFactorExpr::compile("relative", "CSDemean($close)").unwrap(),
    }];
    let definition = StrategyDefinition::new(
        StrategySchedule::PortfolioWeeklyClose,
        "b".repeat(64),
        BTreeMap::from([(
            "relative".into(),
            FactorBinding {
                revision: factors[0].revision.clone(),
                expression_sha256: factors[0].expression_sha256(),
            },
        )]),
        BTreeMap::new(),
        pool.input().clone(),
    )
    .unwrap();
    let strategy = HoldExitPortfolio {
        definition,
        calls: Default::default(),
        equity: if mark == "12.00" { "21399" } else { "61399" }
            .parse()
            .unwrap(),
    };
    let close_at = instant("2026-12-02T15:00:00Z");
    let cancel_at = instant("2026-12-02T15:01:00Z");
    let fill_at = instant("2026-12-02T10:00:00Z");
    let buy_at = instant("2026-11-30T14:00:00Z");
    let sell_at = instant("2026-12-01T14:00:00Z");
    let cancel_requested_at = instant("2026-12-02T09:15:00Z");
    let checksum = "d".repeat(64);
    let times = [close_at.clone()];
    let panel = ResearchPanel::new(
        &checksum,
        axis()
            .into_iter()
            .zip([mark, "20", "22"])
            .map(|(id, price)| {
                (
                    id,
                    times.to_vec(),
                    BTreeMap::from([("close".into(), vec![Some(price.parse().unwrap())])]),
                )
            })
            .collect(),
        0,
    )
    .unwrap()
    .with_universe(
        &pool.universe,
        &times,
        &pool.input().calendar_version,
        &pool.input().visibility_policy_sha256,
    )
    .unwrap();
    let mut fixture = CashFixture::with_pins(
        strategy.definition.fingerprint(),
        panel.content_digest(),
        strategy.definition.fingerprint(),
        strategy.execution_fingerprint(),
    );
    let configuration = fixture.session.configuration().clone();
    let template: Value = serde_json::from_str(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let specs = axis().into_iter().map(|id| {
        let mut record = template["record"].clone();
        record["instrument_id"] = id.to_record();
        record["quote_currency"] = configuration.record()["currency"].clone();
        record["settlement_currency"] = record["quote_currency"].clone();
        OnlyInstrumentSpecification::from_record(&record).unwrap()
    });
    let callback = PortfolioCallback::new(
        &strategy,
        &factors,
        pool,
        specs,
        PortfolioAdmissionTiming::AtDecision,
    )
    .unwrap();

    // Establish the already-settled starting position and original submitted order via
    // their actual owners. This prefix predates the membership transition.
    let buy_time = FixtureTime {
        at: &buy_at,
        trading_day: "2026-11-30",
        day_index: 1,
    };
    let buy = fixture.admit(1, buy_time);
    fixture.accept(&buy, 1, 1, buy_time);
    fixture.fill(&buy, 1, 2, "1000", "10.00", buy_time);
    assert_eq!(
        fixture.session.account_snapshot().unwrap()["cash"],
        "10000.00"
    );
    let sell_time = FixtureTime {
        at: &sell_at,
        trading_day: "2026-12-01",
        day_index: 2,
    };
    let sell = fixture.admit(2, sell_time);
    fixture.accept(&sell, 2, 3, sell_time);
    let mut request = support::input(
        fixture.next(),
        "CANCEL",
        json!({
            "schema_version":1,"order":sell.order(),"request_id":"cancel-original-sell","reason":"explicit risk reduction"
        }),
    );
    CashFixture::normalize_execution_scope(&fixture.session, &mut request);
    fixture
        .session
        .apply(&CashFixture::input(
            request,
            &cancel_requested_at,
            "2026-12-02",
            3,
        ))
        .unwrap();
    let cancel = fixture
        .session
        .cash_cancel_command(&fixture.scope, &"cancel-original-sell".parse().unwrap())
        .unwrap();
    fixture
        .journal
        .dispatch(&fixture.session, &mut fixture.venue, &cancel)
        .unwrap();

    let mut partial = support::fill(fixture.next(), 2, "600", "11.00", "1.00");
    partial["payload"]["fees"]["policy"] = fixture.session.order("cluster", sell.order()).unwrap()
        ["fee_policy_binding"]["fingerprint"]
        .clone();
    CashFixture::normalize_execution_scope(&fixture.session, &mut partial);
    let timestamp = fill_at.to_record();
    let fill = json!({
        "schema_version":1,"trade_id":{"schema_version":1,"value":partial["payload"]["trade"]},
        "order_id":{"schema_version":1,"value":sell.order()},
        "price":{"schema_version":1,"value":"11.00","precision":2},
        "quantity":{"schema_version":1,"value":"600","precision":0},
        "ts_event":timestamp,"ts_init":timestamp,
        "venue_trade_id":{"schema_version":1,"value":partial["payload"]["venue_trade"]},
        "venue_order_id":{"schema_version":1,"value":"venue-2"},
        "liquidity_side":"UNKNOWN","external_sequence":4,"external_event_id":"update-4",
        "metadata":{},"reference_price":null
    });
    let partial_fact = original_exit_fact(
        &fixture.scope,
        &sell,
        4,
        "TRADE",
        json!({"order":sell.order(),"fill":fill}),
        &fill_at,
    );
    partial["broker_record"] = partial_fact.record();
    let partial_input = CashFixture::input(partial, &fill_at, "2026-12-02", 3);

    // One fill and the at-close valuation precede terminal acknowledgement.
    let mut terminal = support::terminal(fixture.next() + 2, 2, "CANCELLED");
    CashFixture::normalize_execution_scope(&fixture.session, &mut terminal);
    let terminal_fact = original_exit_fact(
        &fixture.scope,
        &cancel,
        5,
        "CANCELLED",
        json!({"order":sell.order(),"venue":"venue-2","reason":""}),
        &cancel_at,
    );
    terminal["broker_record"] = terminal_fact.record();
    let terminal_input = CashFixture::input(terminal, &cancel_at, "2026-12-02", 3);

    let execution = VirtualExecution::new(
        OriginalExitOwner {
            session: fixture.session,
            scope: fixture.scope.clone(),
            binding: callback.fingerprint().into(),
            partial: partial_input,
            terminal: terminal_input,
        },
        OriginalExitVenue {
            scope: fixture.scope,
            market_input: panel.content_digest().into(),
            journal: fixture.journal,
            partial: Some(partial_fact),
            terminal: Some(terminal_fact),
        },
    )
    .unwrap();
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime
        .backtest_with_ports(
            FrozenReplay::new(&panel, &checksum, panel.content_digest()).unwrap(),
            &configuration,
            callback.factors(),
            callback,
            execution,
        )
        .unwrap();
    let mut order = Vec::new();
    let mut values = Vec::new();
    task.run(|event, outcome| {
        match (event, outcome) {
            (TradingEvent::Venue(fact), EventOutcome::VenueObserved) => {
                order.push(fact.record()["kind"].as_str().unwrap().to_owned());
            }
            (TradingEvent::Market(_), EventOutcome::Market(row)) => {
                order.push("MARKET".to_owned());
                assert_eq!(
                    row.portfolio().unwrap().retained.as_deref(),
                    Some(std::slice::from_ref(&a))
                );
                assert_eq!(
                    row.portfolio()
                        .unwrap()
                        .membership
                        .as_ref()
                        .unwrap()
                        .members(),
                    &[b.clone(), c.clone()]
                );
                assert!(row.intents().is_empty());
                assert_eq!(row.facts()[0]["input"]["op"], "VALUATION");
                values = row.values().iter().map(|v| v[0].clone()).collect();
            }
            _ => panic!("unexpected event outcome"),
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(order, ["TRADE", "MARKET", "CANCELLED"]);
    assert_eq!(strategy.calls.get(), 1);
    let session = &task.execution().owner().session;
    assert_eq!(
        session
            .portfolio_book(&sell_at, axis().to_vec())
            .unwrap_err(),
        error("TRADING_PORTFOLIO_BOOK_FUTURE_FACT")
    );
    let account = session.account_snapshot().unwrap();
    assert_eq!(account["cash"], "16599.00");
    assert_eq!(account["fees"], "2.00");
    let book = session.portfolio_book(&cancel_at, axis().to_vec()).unwrap();
    assert!(book.open_orders().is_empty());
    assert_eq!(
        book.account().positions()[0].quantity(),
        &"400".parse::<OnlyDecimal>().unwrap()
    );
    assert_eq!(
        retained_instruments(&[b, c], book.account().positions(), book.open_orders()),
        vec![a]
    );
    assert_eq!(
        session.order("cluster", sell.order()).unwrap()["status"],
        "CANCELLED"
    );
    assert!(task.execution().venue().journal.pending().is_empty());
    (
        account["market_value"].as_str().unwrap().into(),
        account["equity"].as_str().unwrap().into(),
        values,
    )
}

#[test]
fn original_partial_exit_runs_through_the_normal_frozen_portfolio_backtest() {
    let (market_value, equity, factors) = backtest_original_partial_exit("12.00");
    assert_eq!(
        (market_value.as_str(), equity.as_str()),
        ("4800.00", "21399.00")
    );
    assert_eq!(
        factors,
        vec![
            None,
            Some("-1".parse().unwrap()),
            Some("1".parse().unwrap())
        ]
    );
    let (market_value, equity, stress_factors) = backtest_original_partial_exit("112.00");
    assert_eq!(
        (market_value.as_str(), equity.as_str()),
        ("44800.00", "61399.00")
    );
    assert_eq!(factors, stress_factors);
}
