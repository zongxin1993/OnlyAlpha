use super::*;
use crate::trading::{
    BarOutcome, EventOutcome,
    backtest::{FillQuantum, FrozenReplay},
    execution::{
        Admission, BacktestVenue, EconomicOwner, FiniteEconomicOwner, ObservationState, VenueFacts,
        VirtualExecution, VirtualVenue,
    },
};
use crate::{OnlyAlphaRuntime, ResearchPanel};
use onlyalpha_broker::{CommandState, FiniteRuntimeReader, ObservedFact};
use onlyalpha_domain::{
    fee::OnlyOrderFeeApplicabilityScopeIdentity,
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_strategy::{
    callback::{
        NativePortfolioEntry, NativePortfolioRegistry, PortfolioStrategy, StrategyParameter,
    },
    definition::{FactorBinding, StrategyDefinition},
    weekly_momentum_top10::WeeklyMomentumTop10,
};
use std::{cell::OnceCell, sync::OnceLock};

const INSTRUMENTS: usize = 12;
const J: usize = 9;
const K: usize = 10;
const L: usize = 11;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SecondWeek {
    Rotate,
    BuyTooExpensive,
    TooFewScores,
    DropoutRotation,
    HeldEligibilityUnconfirmed,
    HeldMemberDeparted,
}

struct Cut {
    at: OnlyTimestamp,
    day: &'static str,
    day_index: u64,
    close: [Option<&'static str>; INSTRUMENTS],
}

impl Cut {
    fn nanos(&self) -> u64 {
        u64::try_from(self.at.unix_nanos().clone()).unwrap()
    }

    fn input(&self, mut input: Value, revision: &Value) -> TradingInput {
        input["revision"] = revision.clone();
        CashFixture::input(input, &self.at, self.day, self.day_index)
    }
}

struct Tape {
    axis: Vec<OnlyInstrumentId>,
    cuts: Vec<Cut>,
    second: SecondWeek,
}

impl Tape {
    fn new(second: SecondWeek) -> Self {
        let axis = (0..INSTRUMENTS)
            .map(|index| format!("600{index:03}.XSHG").parse().unwrap())
            .collect();
        // Two independent ranking windows. Every decision uses a close of 100.
        let mut first_prior = [Some("80.00"); INSTRUMENTS];
        first_prior[J] = Some("90.00");
        first_prior[K] = Some("90.00");
        first_prior[L] = None;
        let mut second_prior = first_prior;
        second_prior[J] = (second != SecondWeek::TooFewScores).then_some("91.00");
        second_prior[K] = (second != SecondWeek::TooFewScores).then_some("90.00");
        if matches!(
            second,
            SecondWeek::DropoutRotation
                | SecondWeek::HeldEligibilityUnconfirmed
                | SecondWeek::HeldMemberDeparted
        ) {
            // A 至 J 先建仓。第二周 K、L 得分最高，J 得分最低。
            second_prior = [
                Some("80.00"),
                Some("81.00"),
                Some("82.00"),
                Some("83.00"),
                Some("84.00"),
                Some("85.00"),
                Some("86.00"),
                Some("87.00"),
                Some("88.00"),
                Some("91.00"),
                Some("74.00"),
                Some("75.00"),
            ];
        }
        let close = [Some("100.00"); INSTRUMENTS];
        let mut next_quote = close;
        if second == SecondWeek::BuyTooExpensive {
            next_quote[K] = Some("101.00");
        }
        let cuts = [
            ("2026-11-26", "15:00:00Z", first_prior),
            ("2026-11-27", "15:00:00Z", close),
            ("2026-11-30", "09:00:00Z", close),
            ("2026-12-03", "15:00:00Z", second_prior),
            ("2026-12-04", "15:00:00Z", close),
            ("2026-12-07", "09:00:00Z", next_quote),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (day, time, close))| Cut {
            at: instant(&format!("{day}T{time}")),
            day,
            day_index: index as u64 + 1,
            close,
        })
        .collect();
        Self { axis, cuts, second }
    }

    fn pool(&self) -> Universe {
        if self.second != SecondWeek::HeldMemberDeparted {
            return Universe::fixed(self.axis.clone());
        }

        let start = &self.cuts[0].at;
        let end = &self.cuts[5].at;
        let evidence = SourceEvidence {
            source: "weekly-membership".into(),
            version: "1".into(),
            reference: "weekly-cash".into(),
        };
        Universe::historical(
            Anchor {
                pool_id: "weekly-pool".into(),
                effective_at: start.clone(),
                available_at: start.clone(),
                members: self.axis.clone(),
                evidence: evidence.clone(),
            },
            vec![Coverage {
                effective_from: start.clone(),
                effective_through: end.clone(),
                known_from: start.clone(),
                known_through: end.clone(),
                evidence: evidence.clone(),
            }],
            [AdjustmentRevision {
                batch_id: "second-week-departure".into(),
                revision_id: "original".into(),
                predecessor: None,
                sequence: None,
                effective_at: self.cuts[4].at.clone(),
                available_at: self.cuts[3].at.clone(),
                adjustment: Adjustment::Change {
                    added: Vec::new(),
                    removed: vec![self.axis[J].clone()],
                },
                evidence,
            }],
        )
        .unwrap()
    }

    fn eligibility(&self, at: &OnlyTimestamp) -> Vec<OnlyInstrumentId> {
        let mut eligible = self.axis.clone();
        if self.second == SecondWeek::HeldEligibilityUnconfirmed && at >= &self.cuts[4].at {
            eligible.remove(J);
        }
        eligible
    }

    fn cut(&self, at: &OnlyTimestamp) -> Result<&Cut> {
        self.cuts
            .iter()
            .find(|cut| &cut.at == at)
            .ok_or_else(|| error("FIXTURE_MARKET_CUT"))
    }

    fn price(&self, cut: &Cut, instrument: &OnlyInstrumentId) -> Result<&'static str> {
        let index = self
            .axis
            .binary_search_by_key(&instrument.to_string(), ToString::to_string)
            .map_err(|_| error("FIXTURE_INSTRUMENT"))?;
        cut.close[index].ok_or_else(|| error("FIXTURE_MARKET_PRICE_MISSING"))
    }

    fn panel(&self, pool: &Universe, trading: &TradingUniverse) -> ResearchPanel {
        let time: Vec<_> = self.cuts.iter().map(|cut| cut.at.clone()).collect();
        let snapshot = digest(&json!([
            self.axis
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            self.cuts
                .iter()
                .map(|cut| (cut.at.to_record(), cut.close))
                .collect::<Vec<_>>()
        ]));
        let rows = self
            .axis
            .iter()
            .enumerate()
            .map(|(index, instrument)| {
                let prices = self
                    .cuts
                    .iter()
                    .map(|cut| cut.close[index].map(|price| price.parse().unwrap()))
                    .collect();
                (
                    instrument.clone(),
                    time.clone(),
                    [("close".into(), prices)].into(),
                )
            })
            .collect();
        ResearchPanel::new(&snapshot, rows, 1)
            .unwrap()
            .with_universe(
                pool,
                &time,
                &trading.input().calendar_version,
                &trading.input().visibility_policy_sha256,
            )
            .unwrap()
    }
}

fn ordinal(order: &str) -> u64 {
    order
        .strip_prefix("runtime-ORDER-")
        .unwrap()
        .parse()
        .unwrap()
}

fn rebind_fee(
    contract: &mut Value,
    order: &str,
    intent: &OrderIntent,
    cut: &Cut,
    principal: &Value,
) {
    let mut binding = OnlyOrderFeePolicyBinding::from_record(&contract["binding"])
        .unwrap()
        .input();
    let mut scope = binding.applicability_scope.input();
    scope.instrument_id = intent.instrument().clone();
    scope.fingerprint.clear();
    binding.applicability_scope = OnlyOrderFeeApplicabilityScopeIdentity::create(scope).unwrap();
    binding.order_id = order.parse().unwrap();
    binding.instrument_id = intent.instrument().clone();
    binding.bound_at = cut.at.clone();
    binding.fingerprint.clear();
    let binding = OnlyOrderFeePolicyBinding::create(binding).unwrap();
    contract["binding"] = binding.to_record();
    for bound in ["expected", "maximum"] {
        let assessment = &mut contract["estimate"][bound];
        assessment["binding"] = binding.to_record();
        assessment["subject"]["order_id"] = binding.order_id().to_record();
        assessment["subject"]["instrument_id"] = binding.instrument_id().to_record();
    }
    let funding = &mut contract["funding"];
    funding["order_id"] = binding.order_id().to_record();
    funding["binding_fingerprint"] = json!(binding.fingerprint());
    funding["principal_reservation"] = principal.clone();
    funding["total_reservation"] = principal.clone();
}

struct PortfolioOwner<'a> {
    tape: &'a Tape,
    scope: Scope,
    session: Session,
    binding: String,
    fill_model: FillQuantum,
    admitted: u64,
    second_week_book: OnceCell<PortfolioBook>,
}

impl PortfolioOwner<'_> {
    fn revision(&self) -> &Value {
        &self.session.configuration().record()["profiles"]["cluster"]["revision"]
    }

    fn apply_observation_input(
        &mut self,
        mut input: Value,
        cut: &Cut,
        observation: &ObservedFact,
    ) -> Result<()> {
        input["broker_record"] = observation.fact().record();
        let input = cut.input(input, self.revision());
        self.session.apply_cash_venue(&input, observation)?;
        Ok(())
    }
}

impl EconomicOwner for PortfolioOwner<'_> {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn portfolio_binding(&self) -> Option<&str> {
        Some(&self.binding)
    }

    fn portfolio_book(&self, at: &OnlyTimestamp) -> Result<PortfolioBook> {
        let book = self.session.portfolio_book(at, self.tape.eligibility(at))?;
        if at == &self.tape.cuts[4].at {
            self.second_week_book.get_or_init(|| book.clone());
        }
        Ok(book)
    }

    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        self.portfolio_book(at).map(|book| book.account().clone())
    }

    fn value_portfolio_market(&mut self, bar: &MarketBar) -> Result<Vec<Value>> {
        let cut = self.tape.cut(bar.timestamp())?;
        let book = self.session.position_order_view()?;
        let accounts = book["position_accounts"].as_array().unwrap();
        if accounts.is_empty() {
            return Ok(Vec::new());
        }
        let sequence = self.session.sequence() + 1;
        let marks = accounts
            .iter()
            .map(|account| {
                let instrument = account["instrument"].as_str().unwrap().parse().unwrap();
                let close = self.tape.price(cut, &instrument)?;
                Ok(json!({
                    "schema_version":1, "instrument":instrument.to_string(), "mark":close,
                    "source_ref":format!("momentum-mark-{sequence}-{instrument}"),
                    "family":"CLOSED_BAR", "version":sequence, "time":cut.nanos(), "as_of_sequence":sequence
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let input = support::input(
            sequence,
            "VALUATION",
            json!({
                "schema_version":1, "valuation":format!("momentum-value-{sequence}"), "version":sequence,
                "position_evidence":book["position_checkpoint_fingerprint"], "economic_version":book["economic_version"],
                "marks":marks
            }),
        );
        let input = cut.input(input, self.revision());
        Ok(vec![self.session.apply(&input)?.record()])
    }

    fn admit(&mut self, _: &OrderIntent, _: &OnlyTimestamp) -> Result<Admission> {
        panic!("expected portfolio admission evidence")
    }

    fn admit_portfolio(
        &mut self,
        intent: &OrderIntent,
        evidence: &PortfolioAdmission,
    ) -> Result<Admission> {
        let cut = self.tape.cut(&evidence.admission_at)?;
        let price = self.tape.price(cut, intent.instrument())?;
        let sequence = self.session.sequence() + 1;
        let order = support::order(self.admitted + 1);
        let mut input = support::open(sequence, intent.side().as_str());
        input["payload"]["order"] = json!(order);
        input["payload"]["fee_budget"] = json!("0.00");
        let request = &mut input["payload"]["request"];
        request["request_id"]["value"] = json!(format!("request-{}", self.admitted + 1));
        request["instrument_id"] = intent.instrument().to_record();
        request["account_id"] = json!({"schema_version":1,"value":"account"});
        let quantity = intent.quantity().unwrap();
        request["quantity"] = OnlyQuantity::new(quantity.clone(), 0)
            .map_err(boundary)?
            .to_record();
        request["time_in_force"] = json!(intent.time_in_force().as_str());
        request["order_type"] = json!(intent.order_type().as_str());
        request["price"] = Value::Null;
        request["offset"] = json!(if intent.side() == OnlyOrderSide::Buy {
            "NONE"
        } else {
            "CLOSE"
        });
        request["metadata"] = json!({
            "decision":intent.reason_code(), "portfolio_binding":evidence.binding,
            "decision_at_ns":evidence.decision_at.unix_nanos().to_string(),
            "admission_at_ns":evidence.admission_at.unix_nanos().to_string(),
            "decision_membership":evidence.decision_membership, "admission_membership":evidence.admission_membership,
        });
        let notional = support::settlement_money(price, &quantity.to_string());
        rebind_fee(
            &mut input["payload"]["fee_contract"],
            &order,
            intent,
            cut,
            &notional,
        );
        pin_fill_model(&mut input, &self.fill_model);
        let request = input["payload"]["request"].clone();
        let market = &mut input["payload"]["market"];
        market["reference_price"] = OnlyPrice::new(price.parse().unwrap(), 2)
            .map_err(boundary)?
            .to_record();
        market["notional"] = notional.clone();
        market["request_digest"] = json!(digest(&request));

        let input = cut.input(input, self.revision());
        let admitted = match self.session.apply(&input) {
            Ok(admitted) => admitted,
            Err(fault) if fault.0 == "EXECUTION_RISK_DENIED" => {
                let cash = self.account(&cut.at)?.cash_available().to_string();
                return Ok(Admission {
                    facts: vec![json!({
                        "kind":"RISK_DENIED", "code":fault.0, "decision":intent.reason_code(),
                        "instrument":intent.instrument().to_string(), "requested":notional["amount"],
                        "cash_available":cash, "at":cut.at.to_record(),
                    })],
                    command: None,
                });
            }
            Err(fault) => return Err(fault),
        };
        self.admitted += 1;
        let snapshot = self.session.order("cluster", &order)?;
        let command = BrokerCommand::decode(&json!({
            "schema_version":1, "scope":self.scope.record(), "operation":"SUBMIT",
            "command_id":intent.reason_code(), "order":order, "client":snapshot["client_order_id"]["value"],
            "request":request,
        })).map_err(boundary)?;
        Ok(Admission {
            facts: vec![admitted.record()],
            command: Some(command),
        })
    }

    fn apply_venue(&mut self, _: &Fact) -> Result<()> {
        panic!("expected an original Broker observation")
    }

    fn apply_original_venue(&mut self, observed: &ObservedFact) -> Result<()> {
        let record = observed.fact().record();
        let at = OnlyTimestamp::from_unix_nanos(record["ts_event"].as_u64().unwrap().into());
        let tape = self.tape;
        let cut = tape.cut(&at)?;
        let order = record["payload"]["order"].as_str().unwrap();
        let index = ordinal(order);
        if record["kind"] == "ACCEPTED" {
            let stage = support::stage(self.session.sequence() + 1, index, "DISPATCHED");
            let stage = cut.input(stage, self.revision());
            self.session.apply(&stage)?;
            let input = support::input(
                self.session.sequence() + 1,
                "ACCEPT",
                json!({
                    "schema_version":1, "order":order, "venue_order":record["payload"]["venue"],
                }),
            );
            return self.apply_observation_input(input, cut, observed);
        }
        assert_eq!(record["kind"], "TRADE");
        let fill = &record["payload"]["fill"];
        let trade = &fill["trade_id"]["value"];
        let snapshot = self.session.order("cluster", order)?;
        let request = observed.intent().record()["command"]["request"].clone();
        let instrument =
            OnlyInstrumentId::from_record(&request["instrument_id"]).map_err(boundary)?;
        let mut input = support::fill(
            self.session.sequence() + 1,
            index,
            fill["quantity"]["value"].as_str().unwrap(),
            fill["price"]["value"].as_str().unwrap(),
            "0.00",
        );
        let payload = &mut input["payload"];
        payload["trade"] = trade.clone();
        payload["venue_trade"] = fill["venue_trade_id"]["value"].clone();
        payload["venue_order"] = fill["venue_order_id"]["value"].clone();
        payload["price_precision"] = fill["price"]["precision"].clone();
        payload["fees"]["policy"] = snapshot["fee_policy_binding"]["fingerprint"].clone();
        payload["fees"]["trade"] = trade.clone();
        payload["settlement"]["trade"] = trade.clone();
        for family in ["fees", "settlement", "valuation"] {
            let proof = &mut payload[family];
            proof["scope"]["instrument"] = json!(instrument.to_string());
            proof["scope"]["request"] = request["request_id"]["value"].clone();
        }
        CashFixture::normalize_execution_scope(&self.session, &mut input);
        self.apply_observation_input(input, cut, observed)
    }
}

impl FiniteRuntimeReader for PortfolioOwner<'_> {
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

impl FiniteEconomicOwner for PortfolioOwner<'_> {
    fn configuration(&self) -> &RunConfiguration {
        self.session.configuration()
    }
}

struct PortfolioVenue<'a> {
    tape: &'a Tape,
    scope: Scope,
    market_pin: String,
    current: Option<&'a Cut>,
    journal: MemoryBroker,
    port: ControlledVenue,
}

impl PortfolioVenue<'_> {
    fn fact(
        &self,
        command: &BrokerCommand,
        cut: &Cut,
        sequence: u64,
        kind: &str,
        payload: Value,
    ) -> Result<Fact> {
        Fact::decode(&json!({
            "scope":self.scope.record(), "session":"controlled-weekly-cash", "source_sequence":sequence,
            "update_id":format!("weekly-{sequence}"), "correlation":command.order(), "causation":command.id(),
            "ts_event":cut.nanos(), "ts_init":cut.nanos(), "kind":kind, "payload":payload, "quality":[]
        })).map_err(boundary)
    }
}

impl VenueFacts<PortfolioOwner<'_>> for PortfolioVenue<'_> {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn stage(&mut self, fact: &Fact) -> Result<ObservationState> {
        ObservationState::from_broker(self.journal.original(), fact)?
            .ok_or_else(|| error("FIXTURE_UNOBSERVED"))
    }

    fn original_observation(&self, fact: &Fact) -> Result<Option<ObservedFact>> {
        self.journal
            .original()
            .observed(fact.identity())
            .map(Some)
            .map_err(boundary)
    }

    fn acknowledge(&mut self, owner: &PortfolioOwner<'_>, fact: &Fact) -> Result<()> {
        self.journal
            .acknowledge(&owner.session, fact.identity())
            .map_err(boundary)
    }
}

impl VirtualVenue<PortfolioOwner<'_>> for PortfolioVenue<'_> {
    fn prepare_market(&mut self, market: &MarketBar) -> Result<()> {
        self.current = Some(self.tape.cut(market.timestamp())?);
        Ok(())
    }

    fn pending_venue(&mut self) -> Result<Option<Fact>> {
        Ok(self.journal.pending().first().cloned())
    }

    fn dispatch_simulated(
        &mut self,
        owner: &PortfolioOwner<'_>,
        command: &BrokerCommand,
    ) -> Result<CommandState> {
        let cut = self.current.ok_or_else(|| error("FIXTURE_MARKET_CUT"))?;
        assert!(self.journal.pending().is_empty());
        let request = command.record()["request"].clone();
        let instrument =
            OnlyInstrumentId::from_record(&request["instrument_id"]).map_err(boundary)?;
        let price = self.tape.price(cut, &instrument)?;
        let price = OnlyPrice::new(price.parse().unwrap(), 2)
            .map_err(boundary)?
            .to_record();
        let result = self
            .journal
            .dispatch(&owner.session, &mut self.port, command)
            .map_err(boundary)?;
        let index = ordinal(command.order());
        let sequence = index * 2;
        let venue = format!("venue-{index}");
        let accepted = self.fact(
            command,
            cut,
            sequence - 1,
            "ACCEPTED",
            json!({
                "order":command.order(), "venue":venue,
            }),
        )?;
        let filled = self.fact(command, cut, sequence, "TRADE", json!({
            "order":command.order(), "fill":{
                "schema_version":1,
                "trade_id":{"schema_version":1,"value":format!("trade-{index}")},
                "order_id":{"schema_version":1,"value":command.order()},
                "price":price, "quantity":request["quantity"],
                "ts_event":cut.at.to_record(), "ts_init":cut.at.to_record(),
                "venue_trade_id":{"schema_version":1,"value":format!("venue-trade-{index}")},
                "venue_order_id":{"schema_version":1,"value":venue},
                "liquidity_side":"UNKNOWN", "external_sequence":sequence,
                "external_event_id":format!("weekly-{sequence}"), "metadata":{}, "reference_price":null,
            }
        }))?;
        self.journal.ingest(&[accepted, filled]).map_err(boundary)?;
        Ok(result)
    }
}

impl BacktestVenue<PortfolioOwner<'_>> for PortfolioVenue<'_> {
    fn verify_inputs(&self, _: &RunConfiguration, panel: &ResearchPanel) -> Result<()> {
        panel.verify_content(&self.market_pin)
    }
}

fn verified_artifact() -> &'static str {
    static ARTIFACT: OnceLock<String> = OnceLock::new();
    ARTIFACT.get_or_init(|| {
        let executable = std::env::current_exe().unwrap();
        onlyalpha_execution::digest(&std::fs::read(executable).unwrap())
    })
}

fn native_registry() -> &'static NativePortfolioRegistry {
    static ENTRIES: [NativePortfolioEntry; 1] = [NativePortfolioEntry::of::<WeeklyMomentumTop10>()];
    static REGISTRY: OnceLock<&'static NativePortfolioRegistry> = OnceLock::new();
    *REGISTRY
        .get_or_init(|| NativePortfolioRegistry::install(verified_artifact(), &ENTRIES).unwrap())
}

fn replay_weekly_momentum(second: SecondWeek, max_replacements: Option<i64>) {
    let tape = Tape::new(second);
    let pool = Arc::new(tape.pool());
    let universe =
        TradingUniverse::new(pool.clone(), calendar(), digest(&json!("TEST_CLOSE"))).unwrap();
    let panel = tape.panel(&pool, &universe);

    let entry = WeeklyMomentumTop10::ENTRY_POINT;
    let registry = native_registry();
    let manifest = registry.artifact_manifest(entry).unwrap();
    let expression = NamedFactorExpr::compile("momentum", "Delta($close,1)").unwrap();
    let factors = [FrozenFactor {
        revision: digest(&json!(["TEST_WEEKLY_MOMENTUM", "Delta($close,1)"])),
        expression,
    }];
    let definition = StrategyDefinition::new(
        StrategySchedule::PortfolioWeeklyClose,
        onlyalpha_execution::digest(&manifest),
        [(
            "momentum".into(),
            FactorBinding {
                revision: factors[0].revision.clone(),
                expression_sha256: factors[0].expression_sha256(),
            },
        )]
        .into(),
        max_replacements
            .map(|limit| ("max_replacements".into(), StrategyParameter::Integer(limit)))
            .into_iter()
            .collect(),
        universe.input().clone(),
    )
    .unwrap();
    let strategy = registry.load(entry, definition).unwrap();
    let revision = strategy.definition().fingerprint();

    let mut config = support::config();
    config["initial_cash"] = json!("10000.00");
    config["capitals"]["cluster"] = config["initial_cash"].clone();
    config["profiles"]["cluster"]["revision"] = json!(revision);
    config["profiles"]["cluster"]["instruments"] = json!(
        tape.axis
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    let template = config["instruments"][0].clone();
    config["instruments"] = Value::Array(
        tape.axis
            .iter()
            .map(|instrument| {
                let mut spec = template.clone();
                spec["id"] = json!(instrument.to_string());
                spec
            })
            .collect(),
    );
    let scope = Scope::decode(&json!({
        "engine":config["engine"], "runtime":config["runtime"], "account":config["account"],
        "gateway":config["gateway"], "generation":config["generation"], "runtime_kind":config["runtime_kind"],
    })).unwrap();
    let configuration = RunConfiguration::from_record(config).unwrap();
    let template: Value = serde_json::from_str(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let specs: Vec<_> = tape
        .axis
        .iter()
        .map(|instrument| {
            let mut record = template["record"].clone();
            record["instrument_id"] = instrument.to_record();
            record["quote_currency"] = configuration.record()["currency"].clone();
            record["settlement_currency"] = record["quote_currency"].clone();
            OnlyInstrumentSpecification::from_record(&record).unwrap()
        })
        .collect();
    let callback = PortfolioCallback::new(
        &strategy,
        &factors,
        universe,
        specs,
        PortfolioAdmissionTiming::NextObservation,
    )
    .unwrap();
    let fill_model = FillQuantum::new(
        &configuration,
        &digest(&json!(["TEST_WEEKLY_FULL_FILL", panel.content_digest()])),
        &OnlyQuantity::new("10".parse().unwrap(), 0).unwrap(),
    )
    .unwrap();
    let binding = RunBinding::for_callback(
        &configuration,
        verified_artifact(),
        panel.content_digest(),
        revision,
        revision,
        strategy.execution_fingerprint(),
    )
    .unwrap()
    .with_execution_fingerprint(fill_model.fingerprint())
    .unwrap();
    let owner = PortfolioOwner {
        tape: &tape,
        scope: scope.clone(),
        session: Session::new(&configuration, &binding).unwrap(),
        binding: callback.fingerprint().into(),
        fill_model,
        admitted: 0,
        second_week_book: OnceCell::new(),
    };
    let source =
        json!({"scope":scope.record(),"panel":panel.content_digest(),"fixture":"weekly-cash"});
    let mut journal = MemoryBroker::new(scope.clone(), &source, &digest(&source), 256).unwrap();
    journal.set_connection(Connection::Ready);
    journal.set_health(true, true, true);
    let venue = PortfolioVenue {
        tape: &tape,
        scope,
        market_pin: panel.content_digest().into(),
        current: None,
        journal,
        port: ControlledVenue::default(),
    };
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime
        .backtest_with_ports(
            FrozenReplay::new(&panel, panel.snapshot(), panel.content_digest()).unwrap(),
            &configuration,
            callback.factors(),
            callback,
            VirtualExecution::new(owner, venue).unwrap(),
        )
        .unwrap();
    let mut outcomes = Vec::<BarOutcome>::new();
    task.run(|_, event| {
        if let EventOutcome::Market(outcome) = event {
            outcomes.push(outcome);
        }
        Ok(())
    })
    .unwrap();

    assert_eq!(outcomes.len(), tape.cuts.len());
    let intents = |index: usize| {
        outcomes[index]
            .intents()
            .iter()
            .map(|decision| {
                let intent = decision.intent();
                assert_eq!(
                    intent.quantity(),
                    Some(&"10".parse::<OnlyDecimal>().unwrap())
                );
                let proof = decision.portfolio().unwrap();
                assert_eq!(proof.decision_at(), outcomes[index].timestamp());
                assert!(!proof.decision_membership().is_empty());
                (intent.instrument().clone(), intent.side())
            })
            .collect::<Vec<_>>()
    };
    for index in [0, 2, 3, 5] {
        assert!(outcomes[index].intents().is_empty());
    }
    assert_eq!(
        intents(1),
        tape.axis[..10]
            .iter()
            .cloned()
            .map(|id| (id, OnlyOrderSide::Buy))
            .collect::<Vec<_>>()
    );
    assert_eq!(outcomes[1].values()[J], vec![Some("10".parse().unwrap())]);
    assert_eq!(outcomes[1].values()[K], outcomes[1].values()[J]);
    assert_eq!(outcomes[1].values()[L], vec![None]);
    assert!(outcomes[1].portfolio().unwrap().decision_block.is_none());
    assert!(outcomes[4].portfolio().unwrap().decision_block.is_none());

    let (_, _, _, execution) = task.into_parts();
    let (mut owner, venue) = execution.into_parts();
    let mut expected_positions = tape.axis[..10].to_vec();
    let expected_admitted = match second {
        SecondWeek::Rotate | SecondWeek::DropoutRotation => {
            expected_positions[J] = tape.axis[K].clone();
            12
        }
        SecondWeek::BuyTooExpensive => {
            expected_positions.pop();
            11
        }
        SecondWeek::TooFewScores
        | SecondWeek::HeldEligibilityUnconfirmed
        | SecondWeek::HeldMemberDeparted => 10,
    };
    match second {
        SecondWeek::TooFewScores => {
            assert!(outcomes[4].intents().is_empty());
            assert!(
                outcomes[4].values()[J..]
                    .iter()
                    .all(|row| row.as_slice() == [None])
            );
        }
        SecondWeek::HeldEligibilityUnconfirmed | SecondWeek::HeldMemberDeparted => {
            assert!(outcomes[4].intents().is_empty());
            let membership = outcomes[4]
                .portfolio()
                .unwrap()
                .membership
                .as_ref()
                .unwrap();
            let book = owner.second_week_book.get().unwrap();
            assert_eq!(book.account().timestamp(), outcomes[4].timestamp());
            assert_eq!(book.account().positions().len(), 10);
            assert_eq!(book.account().positions()[J].instrument(), &tape.axis[J]);
            assert_eq!(
                book.account().positions()[J].quantity(),
                &"10".parse::<OnlyDecimal>().unwrap()
            );
            assert!(book.open_orders().is_empty());
            assert_eq!(
                membership.members().contains(&tape.axis[J]),
                second == SecondWeek::HeldEligibilityUnconfirmed
            );
            assert_eq!(
                book.is_eligible(&tape.axis[J]),
                second == SecondWeek::HeldMemberDeparted
            );
            assert_eq!(
                tape.axis
                    .iter()
                    .zip(outcomes[4].values())
                    .filter(|(id, values)| {
                        membership.members().contains(id)
                            && book.is_eligible(id)
                            && values[0].is_some()
                    })
                    .count(),
                11
            );
            let instrument = tape.axis[J].to_string();
            let valuation = outcomes[4]
                .facts()
                .iter()
                .find(|fact| fact["input"]["op"] == "VALUATION")
                .unwrap();
            let marks = valuation["input"]["payload"]["marks"].as_array().unwrap();
            assert!(marks.iter().any(|mark| {
                mark["instrument"].as_str() == Some(instrument.as_str()) && mark["mark"] == "100.00"
            }));
        }
        SecondWeek::Rotate | SecondWeek::BuyTooExpensive | SecondWeek::DropoutRotation => {
            assert_eq!(
                intents(4),
                vec![
                    (tape.axis[J].clone(), OnlyOrderSide::Sell),
                    (tape.axis[K].clone(), OnlyOrderSide::Buy)
                ]
            );
        }
    }
    if second == SecondWeek::DropoutRotation {
        let expected_scores = [
            "20", "19", "18", "17", "16", "15", "14", "13", "12", "9", "26", "25",
        ];
        for (values, score) in outcomes[4].values().iter().zip(expected_scores) {
            assert_eq!(values.as_slice(), &[Some(score.parse().unwrap())]);
        }
    }
    assert_eq!(owner.admitted, expected_admitted);
    assert_eq!(venue.port.dispatched.len(), expected_admitted as usize);
    assert!(venue.journal.pending().is_empty());
    let cash = if second == SecondWeek::BuyTooExpensive {
        "1000.00"
    } else {
        "0.00"
    };
    let account = owner.account(&tape.cuts[5].at).unwrap();
    assert_eq!(
        account.cash_available(),
        &cash.parse::<OnlyDecimal>().unwrap()
    );
    assert_eq!(
        account.total_equity(),
        &"10000.00".parse::<OnlyDecimal>().unwrap()
    );
    assert_eq!(
        account
            .positions()
            .iter()
            .map(|position| {
                assert_eq!(position.quantity(), &"10".parse::<OnlyDecimal>().unwrap());
                position.instrument().clone()
            })
            .collect::<Vec<_>>(),
        expected_positions
    );
    let state = owner.session.state().unwrap();
    assert_eq!(
        state["ledger"]["ledgers"]["cluster"]["snapshot"]["available"]
            .as_str()
            .unwrap()
            .parse::<OnlyDecimal>()
            .unwrap(),
        cash.parse::<OnlyDecimal>().unwrap()
    );

    let committed: Vec<_> = owner
        .session
        .retained_facts()
        .iter()
        .map(|event| event.input())
        .collect();
    let admits: Vec<_> = committed
        .iter()
        .filter(|input| input["op"] == "ADMIT")
        .collect();
    let trades: Vec<_> = committed
        .iter()
        .filter(|input| input["op"] == "FILL")
        .collect();
    assert_eq!(admits.len(), expected_admitted as usize);
    assert_eq!(trades.len(), expected_admitted as usize);
    for (index, (admit, fill)) in admits.iter().zip(&trades).enumerate() {
        let command = &venue.port.dispatched[index];
        assert_eq!(admit["payload"]["request"], command.record()["request"]);
        assert_eq!(fill["broker_record"]["kind"], "TRADE");
        assert_eq!(fill["broker_record"]["causation"], command.id());
        assert_eq!(fill["payload"]["price"], "100.00");
        assert_eq!(fill["payload"]["quantity"], "10");
    }
    for (admit, fill) in admits[..10].iter().zip(&trades[..10]) {
        assert_eq!(admit["time"], tape.cuts[2].nanos());
        assert_eq!(fill["time"], tape.cuts[2].nanos());
    }
    if matches!(second, SecondWeek::Rotate | SecondWeek::DropoutRotation) {
        assert_eq!(
            admits[10]["payload"]["request"]["instrument_id"],
            tape.axis[J].to_record()
        );
        assert_eq!(
            admits[11]["payload"]["request"]["instrument_id"],
            tape.axis[K].to_record()
        );
        assert!(trades[10]["runtime_sequence"].as_u64() < admits[11]["runtime_sequence"].as_u64());
    }
    let denied: Vec<_> = outcomes[5]
        .facts()
        .iter()
        .filter(|fact| fact["kind"] == "RISK_DENIED")
        .collect();
    if second == SecondWeek::BuyTooExpensive {
        assert_eq!(denied.len(), 1);
        assert_eq!(denied[0]["code"], "EXECUTION_RISK_DENIED");
        assert_eq!(denied[0]["instrument"], tape.axis[K].to_string());
        assert_eq!(
            denied[0]["decision"],
            outcomes[4].intents()[1].intent().reason_code()
        );
        assert_eq!(
            denied[0]["cash_available"]
                .as_str()
                .unwrap()
                .parse::<OnlyDecimal>()
                .unwrap(),
            "1000".parse::<OnlyDecimal>().unwrap()
        );
        assert_eq!(denied[0]["requested"], "1010.00");
        assert!(venue.port.dispatched.iter().all(
            |command| command.record()["request"]["instrument_id"] != tape.axis[K].to_record()
        ));
    } else {
        assert!(denied.is_empty());
    }
    for sequence in 1..=owner.session.sequence() {
        owner.session.acknowledge(sequence).unwrap();
    }
    owner.session.finish().unwrap();
    venue.journal.finish().unwrap();
}

#[test]
fn native_weekly_momentum_buys_ten_and_rotates_after_the_sell_fill() {
    replay_weekly_momentum(SecondWeek::Rotate, None);
}

#[test]
fn native_weekly_momentum_rejects_an_unfunded_buy_after_the_confirmed_sell() {
    replay_weekly_momentum(SecondWeek::BuyTooExpensive, None);
}

#[test]
fn native_weekly_momentum_preserves_existing_positions_when_too_few_scores_are_available() {
    replay_weekly_momentum(SecondWeek::TooFewScores, None);
}

#[test]
fn native_weekly_momentum_dropout_uses_only_one_of_two_stronger_candidates() {
    replay_weekly_momentum(SecondWeek::DropoutRotation, Some(1));
}

#[test]
fn native_weekly_momentum_dropout_holds_when_held_eligibility_is_unconfirmed() {
    for limit in [0, 1] {
        replay_weekly_momentum(SecondWeek::HeldEligibilityUnconfirmed, Some(limit));
    }
}

#[test]
fn native_weekly_momentum_dropout_holds_when_a_current_position_leaves_the_universe() {
    for limit in [0, 1] {
        replay_weekly_momentum(SecondWeek::HeldMemberDeparted, Some(limit));
    }
}
