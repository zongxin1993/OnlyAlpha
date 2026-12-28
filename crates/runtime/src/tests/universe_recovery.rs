use super::*;
#[derive(Clone, Default)]
struct SimSealJournal(Vec<onlyalpha_broker::Record>);

impl onlyalpha_broker::Journal for SimSealJournal {
    fn records(
        &self,
    ) -> std::result::Result<Vec<onlyalpha_broker::Record>, onlyalpha_broker::Error> {
        Ok(self.0.clone())
    }

    fn append(
        &mut self,
        intent: &onlyalpha_broker::AppendIntent,
    ) -> std::result::Result<(), onlyalpha_broker::Error> {
        self.0.push(onlyalpha_broker::Record::new(intent));
        Ok(())
    }
}

struct SimSealVenue {
    scope: Scope,
    report: Option<Fact>,
}

impl TradingPort for SimSealVenue {
    fn capabilities(&self) -> Capabilities {
        Capabilities::new(&[]).unwrap()
    }

    fn dispatch(
        &mut self,
        _: &BrokerCommand,
    ) -> std::result::Result<DispatchResult, onlyalpha_broker::Error> {
        panic!("the recovery fixture must not dispatch a command")
    }
}

impl crate::trading::execution::SimulatedTradingPort<SimSealJournal> for SimSealVenue {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn prepare_market(&mut self, _: &MarketBar) -> Result<()> {
        Ok(())
    }

    fn publish(
        &mut self,
        broker: &mut onlyalpha_broker::Broker,
        journal: &mut SimSealJournal,
    ) -> Result<()> {
        if let Some(report) = self.report.take() {
            broker.ingest(journal, &[report]).map_err(boundary)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct SimSealOwner {
    scope: Scope,
    binding: crate::durability::TradingBinding,
    applied: Vec<Fact>,
    opened: Option<crate::trading::execution::LiveInputStart>,
    sealed: Option<crate::trading::execution::LiveInputSeal>,
}

impl crate::trading::execution::EconomicOwner for SimSealOwner {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn portfolio_binding(&self) -> Option<&str> {
        self.binding.portfolio()
    }

    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        ReadonlyAccountState::new(
            at.clone(),
            "1000".parse().unwrap(),
            "1000".parse().unwrap(),
            vec![],
        )
        .map_err(boundary)
    }

    fn portfolio_book(&self, at: &OnlyTimestamp) -> Result<PortfolioBook> {
        PortfolioBook::new(self.account(at)?, vec![], axis().to_vec())
    }

    fn value_portfolio_market(&mut self, bar: &MarketBar) -> Result<Vec<Value>> {
        assert!(self.account(bar.timestamp())?.positions().is_empty());
        Ok(Vec::new())
    }

    fn admit(
        &mut self,
        _: &OrderIntent,
        _: &OnlyTimestamp,
    ) -> Result<crate::trading::execution::Admission> {
        panic!("these observations are outside the strategy's rebalance point")
    }

    fn apply_venue(&mut self, fact: &Fact) -> Result<()> {
        assert!(
            !self.applied.contains(fact),
            "already acknowledged fact reapplied"
        );
        self.applied.push(fact.clone());
        Ok(())
    }
}

impl onlyalpha_broker::RuntimeReader for SimSealOwner {
    fn ready_intent(
        &self,
        _: &BrokerCommand,
    ) -> std::result::Result<onlyalpha_broker::ReadyIntent, onlyalpha_broker::Error> {
        panic!("the recovery fixture must not admit a command")
    }

    fn application_receipt(
        &self,
        fact: &Fact,
    ) -> std::result::Result<Option<onlyalpha_broker::ApplicationReceipt>, onlyalpha_broker::Error>
    {
        self.applied
            .iter()
            .find(|original| *original == fact)
            .map(|original| {
                onlyalpha_broker::ApplicationReceipt::new(
                    original,
                    "fixture-application".into(),
                    original.fingerprint().into(),
                    onlyalpha_broker::ApplicationStatus::Applied,
                )
            })
            .transpose()
    }

    fn order_view(
        &self,
        _: &BrokerCommand,
    ) -> std::result::Result<Option<onlyalpha_broker::OrderView>, onlyalpha_broker::Error> {
        Ok(None)
    }
}

impl crate::trading::execution::DurableEconomicOwner for SimSealOwner {
    fn binding(&self) -> &crate::durability::TradingBinding {
        &self.binding
    }

    fn confirmed_fact_position(&self) -> Result<crate::durability::RuntimeFactPosition> {
        let mut economic = self
            .applied
            .iter()
            .filter(|fact| fact.record()["kind"] != "ACCOUNT");
        let count = economic.clone().count();
        let last = economic.next_back();
        Ok(crate::durability::RuntimeFactPosition {
            binding: self.binding.fingerprint().into(),
            sequence: count as u64,
            transaction: last.map(|_| "fixture-application".into()),
            payload_fingerprint: last.map(|fact| fact.fingerprint().into()),
        })
    }

    fn live_input_state(&self) -> Result<crate::trading::execution::LiveInputState> {
        use crate::trading::execution::LiveInputState;
        Ok(if let Some(opened) = &self.opened {
            LiveInputState::Open(opened.clone())
        } else if let Some(sealed) = &self.sealed {
            LiveInputState::Sealed(sealed.clone())
        } else {
            LiveInputState::Empty
        })
    }

    fn begin_live_input(
        &mut self,
        opened: &crate::trading::execution::LiveInputStart,
    ) -> Result<()> {
        assert!(self.opened.is_none());
        self.opened = Some(opened.clone());
        Ok(())
    }

    fn seal_live_input(&mut self, sealed: &crate::trading::execution::LiveInputSeal) -> Result<()> {
        assert_eq!(self.opened.as_ref(), Some(&sealed.start));
        self.opened = None;
        self.sealed = Some(sealed.clone());
        Ok(())
    }
}

struct SimSealSource<'a> {
    bars: &'a [MarketBar],
    cursor: usize,
    duplicate: Option<Fact>,
}

impl crate::trading::TradingEventPort for SimSealSource<'_> {
    fn next_event(&mut self) -> Result<Option<crate::trading::TradingEvent>> {
        use crate::trading::TradingEvent;
        if self.cursor > 0
            && let Some(duplicate) = self.duplicate.take()
        {
            return Ok(Some(TradingEvent::Venue(duplicate)));
        }
        let Some(bar) = self.bars.get(self.cursor) else {
            return Ok(None);
        };
        self.cursor += 1;
        Ok(Some(TradingEvent::Market(bar.clone())))
    }

    fn verify_market_input(&self, supplied: &MarketBar) -> Result<()> {
        let original = &self.bars[self.cursor - 1];
        assert_eq!(supplied.source_position(), original.source_position());
        assert_eq!(supplied.timestamp(), original.timestamp());
        assert_eq!(supplied.instruments(), original.instruments());
        assert_eq!(supplied.cohort(), original.cohort());
        Ok(())
    }

    fn resume_after(&mut self, position: &crate::trading::MarketSourcePosition) -> Result<()> {
        self.cursor = self
            .bars
            .iter()
            .position(|bar| bar.source_position() == Some(position))
            .ok_or_else(|| error("SIM_FIXTURE_SOURCE_CUT"))?
            + 1;
        Ok(())
    }
}

#[test]
fn sim_resumes_only_the_verified_portfolio_prefix_and_replays_acknowledged_fact_inertly() {
    use crate::trading::{
        MarketSourcePosition,
        execution::{JournaledVirtualVenue, VirtualExecution},
    };
    use crate::{EventOutcome, OnlyAlphaRuntime, TradingRunState};
    use onlyalpha_strategy::definition::{FactorBinding, StrategyDefinition};

    let [a, b, c] = axis();
    let universe = departure(&a, &b, &c);
    let frozen = [FrozenFactor {
        revision: "e".repeat(64),
        expression: NamedFactorExpr::compile("relative", "Mean(CSDemean($close), 2)").unwrap(),
    }];
    let definition = StrategyDefinition::new(
        StrategySchedule::PortfolioWeeklyClose,
        "b".repeat(64),
        BTreeMap::from([(
            "relative".into(),
            FactorBinding {
                revision: frozen[0].revision.clone(),
                expression_sha256: frozen[0].expression_sha256(),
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
    let mut config = fixture.session.configuration().record().clone();
    config["runtime_kind"] = json!("SIM");
    config["profiles"]["cluster"]["revision"] = json!(strategy.definition.fingerprint());
    let configuration = RunConfiguration::from_record(config.clone()).unwrap();
    let scope = Scope::decode(&json!({
        "engine":config["engine"], "runtime":config["runtime"], "account":config["account"],
        "gateway":config["gateway"], "generation":config["generation"], "runtime_kind":"SIM",
    }))
    .unwrap();
    let template: Value = serde_json::from_str(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let specs: Vec<_> = axis()
        .into_iter()
        .map(|id| {
            let mut spec = template["record"].clone();
            spec["instrument_id"] = id.to_record();
            spec["quote_currency"] = config["currency"].clone();
            spec["settlement_currency"] = config["currency"].clone();
            OnlyInstrumentSpecification::from_record(&spec).unwrap()
        })
        .collect();
    let callback = || {
        PortfolioCallback::new(
            &strategy,
            &frozen,
            universe.clone(),
            specs.clone(),
            PortfolioAdmissionTiming::AtDecision,
        )
        .unwrap()
    };
    let binding = crate::durability::TradingBinding::new(configuration, &"d".repeat(64))
        .unwrap()
        .with_portfolio(callback().fingerprint())
        .unwrap();
    let fresh_owner = || SimSealOwner {
        scope: scope.clone(),
        binding: binding.clone(),
        applied: Vec::new(),
        opened: None,
        sealed: None,
    };
    let execution = |owner, journal, report| {
        let venue = JournaledVirtualVenue::new(
            journal,
            SimSealVenue {
                scope: scope.clone(),
                report,
            },
            8,
        )
        .unwrap();
        VirtualExecution::new(owner, venue).unwrap()
    };
    let original = Fact::decode(&json!({
        "scope":scope.record(), "session":"session", "update_id":"first-report", "source_sequence":1,
        "ts_event":1, "ts_init":1, "correlation":"connection", "causation":"venue", "quality":[],
        "kind":"CONNECTION", "payload":{"state":"CONNECTED"},
    })).unwrap();
    let bars: Vec<_> = [
        "2026-12-01T12:00:00Z",
        "2026-12-02T09:00:00Z",
        "2026-12-02T12:00:00Z",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, at)| {
        let legs = axis()
            .into_iter()
            .zip(["10", "20", "22"])
            .map(|(id, price)| {
                (
                    id,
                    BTreeMap::from([("close".into(), Some(price.parse().unwrap()))]),
                )
            })
            .collect();
        MarketBar::new(instant(at), legs)
            .unwrap()
            .with_source_position(
                MarketSourcePosition::new(
                    "1".repeat(64),
                    index as u64 + 1,
                    format!("{:064x}", index),
                )
                .unwrap(),
            )
    })
    .collect();
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut full = runtime
        .sim(
            &binding,
            axis().to_vec(),
            callback().factors(),
            SimSealSource {
                bars: &bars,
                cursor: 0,
                duplicate: None,
            },
            callback(),
            execution(
                fresh_owner(),
                SimSealJournal::default(),
                Some(original.clone()),
            ),
        )
        .unwrap();
    let mut full_rows = Vec::new();
    let capture = |rows: &mut Vec<_>, outcome| {
        if let EventOutcome::Market(row) = outcome {
            rows.push((
                row.values().to_vec(),
                row.portfolio()
                    .unwrap()
                    .membership
                    .as_ref()
                    .unwrap()
                    .proof_fingerprint()
                    .to_owned(),
            ));
        }
        Ok(())
    };
    assert!(matches!(
        full.run(|_, outcome| capture(&mut full_rows, outcome))
            .unwrap(),
        TradingRunState::Drained
    ));

    let mut first = runtime
        .sim(
            &binding,
            axis().to_vec(),
            callback().factors(),
            SimSealSource {
                bars: &bars[..1],
                cursor: 0,
                duplicate: None,
            },
            callback(),
            execution(
                fresh_owner(),
                SimSealJournal::default(),
                Some(original.clone()),
            ),
        )
        .unwrap();
    assert!(matches!(
        first.run(|_, _| Ok(())).unwrap(),
        TradingRunState::Drained
    ));
    let (_, _, _, exec) = first.into_parts();
    let (owner, mut venue) = exec.into_parts();
    let journal = venue.parts_mut().1.clone();
    assert_eq!(owner.applied, std::slice::from_ref(&original));
    assert_eq!(owner.sealed.as_ref().unwrap().position.events, 1);

    let mut resumed = runtime
        .sim(
            &binding,
            axis().to_vec(),
            callback().factors(),
            SimSealSource {
                bars: &bars,
                cursor: 0,
                duplicate: Some(original.clone()),
            },
            callback(),
            execution(owner.clone(), journal.clone(), None),
        )
        .unwrap();
    assert_eq!(resumed.engine().events(), 1);
    let mut suffix = Vec::new();
    assert!(matches!(
        resumed
            .run(|_, outcome| capture(&mut suffix, outcome))
            .unwrap(),
        TradingRunState::Drained
    ));
    assert_eq!(suffix, full_rows[1..]);
    assert_eq!(
        suffix[0].0,
        vec![vec![None], vec![Some("2".parse().unwrap())], vec![None]]
    );
    assert_eq!(
        suffix[1].0,
        vec![
            vec![None],
            vec![Some("-1".parse().unwrap())],
            vec![Some("1".parse().unwrap())]
        ]
    );
    assert_eq!(
        resumed.engine().checkpoint().unwrap(),
        full.engine().checkpoint().unwrap()
    );
    assert_eq!(resumed.execution().owner().applied, [original]);

    let mut wrong_owner = owner.clone();
    wrong_owner.applied.clear();
    let mut missing_seal = owner.clone();
    missing_seal.sealed = None;
    let mut wrong_bars = bars.clone();
    wrong_bars[0] = wrong_bars[0].clone().with_source_position(
        MarketSourcePosition::new("1".repeat(64), 1, "f".repeat(64)).unwrap(),
    );
    for (owner, journal, source) in [
        (wrong_owner, journal.clone(), bars.as_slice()),
        (missing_seal, journal.clone(), bars.as_slice()),
        (owner.clone(), SimSealJournal::default(), bars.as_slice()),
        (owner, journal, wrong_bars.as_slice()),
    ] {
        let mut blocked = runtime
            .sim(
                &binding,
                axis().to_vec(),
                callback().factors(),
                SimSealSource {
                    bars: source,
                    cursor: 0,
                    duplicate: None,
                },
                callback(),
                execution(owner, journal, None),
            )
            .unwrap();
        assert!(matches!(
            blocked
                .run(|_, _| panic!("a mismatched prefix must not be consumed"))
                .unwrap(),
            TradingRunState::RecoveryRequired
        ));
        assert_eq!(blocked.engine().events(), 0);
        assert_eq!(blocked.source().source().cursor, 0);
    }
}

struct LiveSealGateway {
    scope: Scope,
    broker: onlyalpha_broker::Broker,
    journal: SimSealJournal,
    original: Option<Fact>,
}

impl crate::trading::execution::VenueFacts<SimSealOwner> for LiveSealGateway {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn stage(&mut self, fact: &Fact) -> Result<crate::trading::execution::ObservationState> {
        use crate::trading::execution::ObservationState;
        self.broker.refresh(&self.journal).map_err(boundary)?;
        if let Some(state) = ObservationState::from_broker(&self.broker, fact)? {
            return Ok(state);
        }
        if self.original.as_ref() != Some(fact) {
            return Err(error("LIVE_FIXTURE_UNOBSERVED"));
        }
        let evidence = onlyalpha_broker::ExternalFactEvidence::new(
            "d".repeat(64),
            vec![(1, fact.fingerprint().into())],
        )
        .map_err(boundary)?;
        self.broker
            .ingest_external(&mut self.journal, std::slice::from_ref(fact), &evidence)
            .map_err(boundary)?;
        self.original = None;
        Ok(ObservationState::Pending)
    }

    fn acknowledge(&mut self, owner: &SimSealOwner, fact: &Fact) -> Result<()> {
        self.broker
            .acknowledge(&mut self.journal, owner, fact.identity())
            .map_err(boundary)
    }
}

impl crate::trading::execution::AuthorizedLiveGateway<SimSealOwner> for LiveSealGateway {
    fn dispatch_authorized(
        &mut self,
        _: &SimSealOwner,
        _: &BrokerCommand,
    ) -> Result<crate::trading::execution::LiveDispatch> {
        panic!("an original account read must not create a command or require a dispatch permit")
    }

    fn requires_durable_input(&self) -> bool {
        true
    }

    fn seal_input_prefix(&mut self, _: &SimSealOwner) -> Result<onlyalpha_broker::JournalPrefix> {
        self.broker
            .journal_prefix(&self.journal, None)
            .map_err(boundary)
    }

    fn verify_input_prefix(
        &mut self,
        owner: &SimSealOwner,
        expected: Option<&onlyalpha_broker::JournalPrefix>,
    ) -> Result<()> {
        let actual = self.seal_input_prefix(owner)?;
        if !expected.map_or_else(|| actual.sequence() == 0, |prefix| prefix == &actual) {
            return Err(error("LIVE_FIXTURE_BROKER_PREFIX"));
        }
        Ok(())
    }

    fn broker_observation_suffix(
        &mut self,
        _: &SimSealOwner,
        expected: &onlyalpha_broker::JournalPrefix,
    ) -> Result<Vec<(Fact, onlyalpha_broker::ApplicationReceipt)>> {
        self.broker
            .acknowledged_observation_suffix(&self.journal, expected)
            .map_err(boundary)
    }
}

#[test]
fn live_portfolio_restarts_from_the_original_account_observation_and_sealed_input() {
    use crate::trading::{MarketSourcePosition, execution::LiveExecution};
    use crate::{EventOutcome, OnlyAlphaRuntime, TradingRunState};
    use onlyalpha_strategy::definition::{FactorBinding, StrategyDefinition};

    let [a, b, c] = axis();
    let universe = departure(&a, &b, &c);
    let frozen = [FrozenFactor {
        revision: "e".repeat(64),
        expression: NamedFactorExpr::compile("relative", "Mean(CSDemean($close), 2)").unwrap(),
    }];
    let definition = StrategyDefinition::new(
        StrategySchedule::PortfolioWeeklyClose,
        "b".repeat(64),
        BTreeMap::from([(
            "relative".into(),
            FactorBinding {
                revision: frozen[0].revision.clone(),
                expression_sha256: frozen[0].expression_sha256(),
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
    let mut config = fixture.session.configuration().record().clone();
    config["runtime_kind"] = json!("LIVE");
    config["profiles"]["cluster"]["revision"] = json!(strategy.definition.fingerprint());
    let configuration = RunConfiguration::from_record(config.clone()).unwrap();
    let scope = Scope::decode(&json!({
        "engine":config["engine"], "runtime":config["runtime"], "account":config["account"],
        "gateway":config["gateway"], "generation":config["generation"], "runtime_kind":"LIVE",
    }))
    .unwrap();
    let template: Value = serde_json::from_str(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let specs: Vec<_> = axis()
        .into_iter()
        .map(|id| {
            let mut spec = template["record"].clone();
            spec["instrument_id"] = id.to_record();
            spec["quote_currency"] = config["currency"].clone();
            spec["settlement_currency"] = config["currency"].clone();
            OnlyInstrumentSpecification::from_record(&spec).unwrap()
        })
        .collect();
    let callback = || {
        PortfolioCallback::new(
            &strategy,
            &frozen,
            universe.clone(),
            specs.clone(),
            PortfolioAdmissionTiming::AtDecision,
        )
        .unwrap()
    };
    let binding = crate::durability::TradingBinding::new(configuration, &"d".repeat(64))
        .unwrap()
        .with_portfolio(callback().fingerprint())
        .unwrap();
    let fresh_owner = || SimSealOwner {
        scope: scope.clone(),
        binding: binding.clone(),
        applied: Vec::new(),
        opened: None,
        sealed: None,
    };
    let execution = |owner, journal, original| {
        let broker = onlyalpha_broker::Broker::recover(scope.clone(), &journal, 8).unwrap();
        LiveExecution::new(
            owner,
            LiveSealGateway {
                scope: scope.clone(),
                broker,
                journal,
                original,
            },
        )
        .unwrap()
    };
    // 规范账户查询的原始观察只进入证据链，无成交、资金变更或委托回报。
    let account_at = u64::try_from(instant("2026-12-01T12:05:00Z").unix_nanos()).unwrap();
    let balance = json!({"schema_version":1,"currency":config["currency"],"amount":"1000.00"});
    let zero = json!({"schema_version":1,"currency":config["currency"],"amount":"0.00"});
    let original = Fact::decode(&json!({
        "scope":scope.record(), "session":"session", "update_id":"first-account-query", "source_sequence":1,
        "ts_event":account_at, "ts_init":account_at, "correlation":"account-query", "causation":"venue", "quality":[],
        "kind":"ACCOUNT", "payload":{
            "scope":scope.record(), "kind":"ACCOUNT", "source_sequence":1, "snapshot_time":account_at,
            "payload":{"currency":config["currency"],"ledger_cash":balance,"trade_available_cash":balance,
                "order_reserved_cash":zero,"equity":balance}
        },
    })).unwrap();
    let bars: Vec<_> = [
        "2026-12-01T12:00:00Z",
        "2026-12-02T09:00:00Z",
        "2026-12-02T12:00:00Z",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, at)| {
        let legs = axis()
            .into_iter()
            .zip(["10", "20", "22"])
            .map(|(id, price)| {
                (
                    id,
                    BTreeMap::from([("close".into(), Some(price.parse().unwrap()))]),
                )
            })
            .collect();
        MarketBar::new(instant(at), legs)
            .unwrap()
            .with_source_position(
                MarketSourcePosition::new(
                    "1".repeat(64),
                    index as u64 + 1,
                    format!("{:064x}", index),
                )
                .unwrap(),
            )
    })
    .collect();
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut full = runtime
        .live(
            &binding,
            axis().to_vec(),
            callback().factors(),
            SimSealSource {
                bars: &bars,
                cursor: 0,
                duplicate: Some(original.clone()),
            },
            callback(),
            execution(
                fresh_owner(),
                SimSealJournal::default(),
                Some(original.clone()),
            ),
        )
        .unwrap();
    let mut full_rows = Vec::new();
    let capture = |rows: &mut Vec<_>, outcome| {
        if let EventOutcome::Market(row) = outcome {
            rows.push((
                row.values().to_vec(),
                row.portfolio()
                    .unwrap()
                    .membership
                    .as_ref()
                    .unwrap()
                    .proof_fingerprint()
                    .to_owned(),
            ));
        }
        Ok(())
    };
    assert!(matches!(
        full.run(|_, outcome| capture(&mut full_rows, outcome))
            .unwrap(),
        TradingRunState::Drained
    ));

    let mut first = runtime
        .live(
            &binding,
            axis().to_vec(),
            callback().factors(),
            SimSealSource {
                bars: &bars[..1],
                cursor: 0,
                duplicate: Some(original.clone()),
            },
            callback(),
            execution(
                fresh_owner(),
                SimSealJournal::default(),
                Some(original.clone()),
            ),
        )
        .unwrap();
    assert!(matches!(
        first.run(|_, _| Ok(())).unwrap(),
        TradingRunState::Drained
    ));
    let (_, _, _, exec) = first.into_parts();
    let (owner, gateway) = exec.into_parts();
    let journal = gateway.journal;
    assert_eq!(owner.applied, std::slice::from_ref(&original));
    let seal = owner.sealed.as_ref().unwrap();
    assert_eq!(seal.position.events, 1);
    assert_eq!(seal.broker_prefix.sequence(), 0);
    assert_eq!(journal.0.len(), 2);

    let mut resumed = runtime
        .live(
            &binding,
            axis().to_vec(),
            callback().factors(),
            SimSealSource {
                bars: &bars,
                cursor: 0,
                duplicate: Some(original.clone()),
            },
            callback(),
            execution(owner.clone(), journal.clone(), None),
        )
        .unwrap();
    assert_eq!(resumed.engine().events(), 1);
    let mut suffix = Vec::new();
    assert!(matches!(
        resumed
            .run(|_, outcome| capture(&mut suffix, outcome))
            .unwrap(),
        TradingRunState::Drained
    ));
    assert_eq!(suffix, full_rows[1..]);
    assert_eq!(
        suffix[0].0,
        vec![vec![None], vec![Some("2".parse().unwrap())], vec![None]]
    );
    assert_eq!(
        suffix[1].0,
        vec![
            vec![None],
            vec![Some("-1".parse().unwrap())],
            vec![Some("1".parse().unwrap())]
        ]
    );
    assert_eq!(
        resumed.engine().checkpoint().unwrap(),
        full.engine().checkpoint().unwrap()
    );
    assert_eq!(resumed.execution().owner().applied, [original]);
    assert_eq!(
        resumed
            .execution()
            .owner()
            .sealed
            .as_ref()
            .unwrap()
            .broker_prefix
            .sequence(),
        2
    );

    let mut wrong_owner = owner.clone();
    wrong_owner.applied.clear();
    let mut missing_seal = owner.clone();
    missing_seal.sealed = None;
    let mut wrong_bars = bars.clone();
    wrong_bars[0] = wrong_bars[0].clone().with_source_position(
        MarketSourcePosition::new("1".repeat(64), 1, "f".repeat(64)).unwrap(),
    );
    let mut waiting_for_ack = journal.clone();
    waiting_for_ack.0.pop().unwrap();
    for (owner, journal, source) in [
        (wrong_owner, journal.clone(), bars.as_slice()),
        (missing_seal, journal.clone(), bars.as_slice()),
        (owner.clone(), waiting_for_ack, bars.as_slice()),
        (owner, journal, wrong_bars.as_slice()),
    ] {
        let mut blocked = runtime
            .live(
                &binding,
                axis().to_vec(),
                callback().factors(),
                SimSealSource {
                    bars: source,
                    cursor: 0,
                    duplicate: None,
                },
                callback(),
                execution(owner, journal, None),
            )
            .unwrap();
        assert!(matches!(
            blocked
                .run(|_, _| panic!("a mismatched prefix must not be consumed"))
                .unwrap(),
            TradingRunState::RecoveryRequired
        ));
        assert_eq!(blocked.engine().events(), 0);
        assert_eq!(blocked.source().cursor, 0);
    }
}
