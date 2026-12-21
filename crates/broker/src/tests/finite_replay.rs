use super::*;

struct Scenario {
    scope: Scope,
    binding: Value,
    digest: String,
}

impl Scenario {
    fn new() -> Self {
        let scope = Scope::decode(&json!({
            "engine":"engine","runtime":"runtime","gateway":"gateway","account":"account",
            "generation":"a".repeat(64),"runtime_kind":"BACKTEST"
        }))
        .unwrap();
        let binding = json!({"scope":scope.record(),"driver":"controlled"});
        let digest = crate::digest(&binding);
        Self {
            scope,
            binding,
            digest,
        }
    }

    fn broker(&self, capacity: usize) -> MemoryBroker {
        let mut broker =
            MemoryBroker::new(self.scope.clone(), &self.binding, &self.digest, capacity).unwrap();
        broker.set_connection(Connection::Ready);
        broker.set_health(true, true, true);
        broker
    }

    fn command(&self, order: &str) -> BrokerCommand {
        let mut input: Value = serde_json::from_str(include_str!(
            "../../../../test-data/broker/domain-inputs.json"
        ))
        .unwrap();
        input["request"]["request_id"]["value"] = json!(format!("request-{order}"));
        BrokerCommand::decode(&json!({
            "schema_version":1,"scope":self.scope.record(),"operation":"SUBMIT",
            "command_id":format!("submit-{order}"),"client":order,"order":order,"request":input["request"]
        })).unwrap()
    }

    fn fact(&self, sequence: u64, kind: &str, mut payload: Value, command: &BrokerCommand) -> Fact {
        payload["order"] = json!(command.order());
        Fact::decode(&json!({
            "scope":self.scope.record(),"session":"stream","update_id":format!("event-{sequence}"),
            "source_sequence":sequence,"ts_event":sequence,"ts_init":sequence,"correlation":command.order(),
            "causation":command.id(),"quality":[],"kind":kind,"payload":payload
        })).unwrap()
    }

    fn trade(&self, command: &BrokerCommand) -> Fact {
        let id = |value: &str| json!({"schema_version":1,"value":value});
        let time = json!({"schema_version":1,"unix_nanos":2});
        self.fact(2, "TRADE", json!({"fill":{
            "schema_version":1,"order_id":id(command.order()),"trade_id":id("trade"),
            "price":{"schema_version":1,"value":"10.00","precision":2},
            "quantity":{"schema_version":1,"value":"1","precision":0},
            "ts_event":time,"ts_init":time,"venue_trade_id":id("trade"),"venue_order_id":id("venue"),
            "liquidity_side":"TAKER","external_sequence":2,"external_event_id":"event-2",
            "metadata":{},"reference_price":null
        }}), command)
    }
}

struct Venue;
impl TradingPort for Venue {
    fn capabilities(&self) -> Capabilities {
        Capabilities::new(&["SUBMIT_ORDER", "LIMIT_ORDER"]).unwrap()
    }
    fn dispatch(&mut self, _: &BrokerCommand) -> Result<DispatchResult, Error> {
        Ok(DispatchResult::Received)
    }
}
struct Runtime(Option<ApplicationStatus>);
impl FiniteRuntimeReader for Runtime {
    fn simulation_intent(&self, command: &BrokerCommand) -> Result<SimulationIntent, Error> {
        SimulationIntent::new(
            command.clone(),
            format!("admitted-{}", command.order()),
            "b".repeat(64),
            &json!(1),
        )
    }
    fn simulation_receipt(&self, fact: &Fact) -> Result<Option<ApplicationReceipt>, Error> {
        self.0
            .map(|status| {
                ApplicationReceipt::new(fact, "applied-trade".into(), "c".repeat(64), status)
            })
            .transpose()
    }
    fn simulation_order(&self, _: &BrokerCommand) -> Result<Option<OrderView>, Error> {
        Ok(None)
    }
}

#[test]
fn an_unowned_known_dispatch_cannot_be_exported_or_replayed_as_runtime_history() {
    struct HistoricalReader {
        original: BrokerCommand,
        admitted_at: u64,
    }
    impl FiniteRuntimeReader for HistoricalReader {
        fn simulation_intent(&self, _: &BrokerCommand) -> Result<SimulationIntent, Error> {
            Err(Error::new("TEST_DISPATCH_READINESS_NOT_AVAILABLE"))
        }
        fn simulation_replay_intent(
            &self,
            command: &BrokerCommand,
        ) -> Result<SimulationIntent, Error> {
            if command != &self.original {
                return Err(Error::new("TEST_ORIGINAL_ADMISSION_MISSING"));
            }
            SimulationIntent::new(
                self.original.clone(),
                format!("admitted-{}", self.original.order()),
                "b".repeat(64),
                &json!(self.admitted_at),
            )
        }
        fn simulation_receipt(&self, _: &Fact) -> Result<Option<ApplicationReceipt>, Error> {
            Ok(None)
        }
        fn simulation_order(&self, _: &BrokerCommand) -> Result<Option<OrderView>, Error> {
            Ok(None)
        }
    }

    let scene = Scenario::new();
    let runtime = Runtime(None);
    let owned = scene.command("owned");
    let extra = scene.command("extra");
    let mut broker = scene.broker(2);
    broker.dispatch(&runtime, &mut Venue, &owned).unwrap();
    let (valid_sequence, valid_head) = broker.journal_head();
    let valid_head = valid_head.to_owned();
    let historical = HistoricalReader {
        original: owned.clone(),
        admitted_at: 1,
    };
    broker.verify_replay_intents(&historical).unwrap();
    let wrong_time = HistoricalReader {
        original: owned,
        admitted_at: 2,
    };
    assert_eq!(
        broker
            .verify_replay_intents(&wrong_time)
            .unwrap_err()
            .to_string(),
        "BROKER_FINITE_REPLAY_INTENT"
    );

    assert_eq!(
        broker.dispatch(&runtime, &mut Venue, &extra).unwrap(),
        CommandState::Known
    );
    assert!(broker.pending().is_empty());
    assert_eq!(
        broker
            .verify_replay_intents(&historical)
            .unwrap_err()
            .to_string(),
        "TEST_ORIGINAL_ADMISSION_MISSING"
    );
    let (checkpoint, digest) = broker.checkpoint_record();
    assert_eq!(checkpoint["records"][0]["event"]["admitted_at"], 1);
    let mut replay = MemoryBrokerReplay::new(
        scene.scope,
        &scene.binding,
        &scene.digest,
        2,
        &checkpoint,
        &digest,
    )
    .unwrap();
    replay
        .advance_to(valid_sequence, &valid_head, &historical)
        .unwrap();
    let (sequence, head) = broker.journal_head();
    assert_eq!(
        replay
            .advance_to(sequence, head, &historical)
            .unwrap_err()
            .to_string(),
        "TEST_ORIGINAL_ADMISSION_MISSING"
    );
    assert!(replay.finish().is_err());
}

#[test]
fn a_fee_observed_before_its_trade_cannot_bind_the_venue_order() {
    let scene = Scenario::new();
    let command = scene.command("order");
    let mut broker = scene.broker(2);
    broker
        .dispatch(&Runtime(None), &mut Venue, &command)
        .unwrap();
    let trade = scene.trade(&command);
    let fee = scene.fact(
        1,
        "SPOT_FEE",
        json!({"venue":"another-venue","fill_identity":trade.identity(),"spot_fees":[]}),
        &command,
    );
    let accepted = scene.fact(3, "ACCEPTED", json!({"venue":"venue"}), &command);
    broker.ingest(std::slice::from_ref(&fee)).unwrap();
    broker.ingest(std::slice::from_ref(&trade)).unwrap();
    broker.ingest(std::slice::from_ref(&accepted)).unwrap();
    let original = broker.original();
    assert_eq!(
        original.observed(accepted.identity()).unwrap().fact(),
        &accepted
    );
    assert_eq!(original.observed(trade.identity()).unwrap().fact(), &trade);
    assert!(!original.has_order_conflict(command.order()));
    assert_eq!(
        original
            .spot_trade_fees(trade.identity())
            .unwrap_err()
            .to_string(),
        "BROKER_SPOT_FEE_CONFLICT"
    );
    assert_eq!(broker.pending(), &[fee, trade, accepted]);
}

#[test]
fn first_observation_binds_only_a_prior_dispatch_even_after_duplicates() {
    let scene = Scenario::new();
    let command = scene.command("order");
    let trade = scene.trade(&command);
    let initial = Runtime(None);
    let mut unowned = scene.broker(2);
    unowned.ingest(std::slice::from_ref(&trade)).unwrap();
    let assert_unowned = |broker: &MemoryBroker| {
        assert_eq!(
            broker
                .original()
                .observed(trade.identity())
                .err()
                .unwrap()
                .to_string(),
            "BROKER_ORIGINAL_DISPATCH_MISSING"
        );
    };
    assert_unowned(&unowned);
    unowned.dispatch(&initial, &mut Venue, &command).unwrap();
    unowned.ingest(std::slice::from_ref(&trade)).unwrap();
    assert_unowned(&unowned);
    let mut broker = scene.broker(2);
    broker.dispatch(&initial, &mut Venue, &command).unwrap();
    broker.ingest(std::slice::from_ref(&trade)).unwrap();
    let (sequence, head) = broker.journal_head();
    let source = json!({"sequence":sequence,"hash":head});
    broker.ingest(std::slice::from_ref(&trade)).unwrap();
    let original = broker.original().observed(trade.identity()).unwrap();
    assert_eq!(original.source(), &source);
    assert_eq!(original.fact().record(), trade.record());
    assert_eq!(&original.intent().command, &command);
    let (checkpoint, digest) = broker.checkpoint_record();
    let (sequence, head) = broker.journal_head();
    let mut replay = MemoryBrokerReplay::new(
        scene.scope.clone(),
        &scene.binding,
        &scene.digest,
        2,
        &checkpoint,
        &digest,
    )
    .unwrap();
    replay.advance_to(sequence, head, &initial).unwrap();
    let replay = replay.finish().unwrap();
    let recovered = replay.original().observed(trade.identity()).unwrap();
    assert_eq!(recovered.source(), &source);
    assert_eq!(recovered.fact().record(), trade.record());
    assert_eq!(recovered.intent(), original.intent());
}

#[test]
fn finite_indexes_preserve_first_observations_and_discard_overflowing_batches() {
    let scene = Scenario::new();
    let runtime = Runtime(Some(ApplicationStatus::Applied));
    let mut broker = scene.broker(1);
    let mut originals = vec![];
    for i in (1..=65).rev() {
        let command = scene.command(&format!("order-{i:03}"));
        broker.dispatch(&runtime, &mut Venue, &command).unwrap();
        let accepted = scene.fact(
            68 - i,
            "ACCEPTED",
            json!({"venue":format!("venue-{i:03}")}),
            &command,
        );
        broker.ingest(std::slice::from_ref(&accepted)).unwrap();
        let source = broker.original().observed(accepted.identity()).unwrap();
        broker.acknowledge(&runtime, accepted.identity()).unwrap();
        originals.push(source);
    }
    let first = originals[0].fact();
    let mut delayed = first.record();
    delayed["ts_init"] = json!(100);
    broker.ingest(&[Fact::decode(&delayed).unwrap()]).unwrap();
    assert!(broker.pending().is_empty());

    let rejected = scene.command("rejected");
    let next = scene.command("next");
    broker.dispatch(&runtime, &mut Venue, &rejected).unwrap();
    broker.dispatch(&runtime, &mut Venue, &next).unwrap();
    let before = broker.checkpoint_record();
    let trade = scene.trade(&rejected);
    let second = scene.fact(101, "ACCEPTED", json!({"venue":"other-venue"}), &next);
    assert_eq!(
        broker
            .ingest(&[trade.clone(), second.clone()])
            .unwrap_err()
            .to_string(),
        "BROKER_INBOUND_OVERFLOW"
    );
    assert_eq!(broker.checkpoint_record(), before);
    assert!(!broker.original().ready());
    assert!(broker.pending().is_empty());
    assert!(!broker.original().has_observed(&trade).unwrap());
    assert!(!broker.original().has_observed(&second).unwrap());
    // 两条失败观察都不能占用场所号、订单关联或任一成交别名。
    let valid = scene.trade(&next);
    broker.ingest(std::slice::from_ref(&valid)).unwrap();
    broker.acknowledge(&runtime, valid.identity()).unwrap();
    let (checkpoint, digest) = broker.checkpoint_record();
    let (sequence, head) = broker.journal_head();
    let mut replay = MemoryBrokerReplay::new(
        scene.scope,
        &scene.binding,
        &scene.digest,
        1,
        &checkpoint,
        &digest,
    )
    .unwrap();
    replay.advance_to(sequence, head, &runtime).unwrap();
    let restored = replay.finish().unwrap();
    assert_eq!(restored.checkpoint_record(), (checkpoint, digest));
    for saved in originals {
        let observed = restored
            .original()
            .observed(saved.fact().identity())
            .unwrap();
        assert_eq!(observed.source(), saved.source());
        assert_eq!(observed.intent(), saved.intent());
        assert_eq!(observed.fact(), saved.fact());
    }
}

#[test]
fn finite_replay_requires_historical_receipts_and_retains_undrained_observations() {
    let scene = Scenario::new();
    let command = scene.command("order");
    let mut broker = scene.broker(2);
    let initial = Runtime(None);
    let applied = Runtime(Some(ApplicationStatus::Applied));
    broker.dispatch(&initial, &mut Venue, &command).unwrap();
    let trade = scene.trade(&command);
    let terminal = scene.fact(
        3,
        "CANCELLED",
        json!({"reason":"","venue":"venue","filled":"2","filled_quote":"20"}),
        &command,
    );
    let fee = scene.fact(
        4,
        "SPOT_FEE",
        json!({"venue":"venue","fill_identity":trade.identity(),"spot_fees":[]}),
        &command,
    );
    broker
        .ingest(&[trade.clone(), terminal.clone(), fee.clone()])
        .unwrap();
    let (before_ack, head) = broker.journal_head();
    let head = head.to_owned();
    broker.acknowledge(&applied, trade.identity()).unwrap();
    broker.acknowledge(&applied, fee.identity()).unwrap();
    let (final_sequence, final_head) = broker.journal_head();
    let (record, digest) = broker.checkpoint_record();
    let restore = || {
        MemoryBrokerReplay::new(
            scene.scope.clone(),
            &scene.binding,
            &scene.digest,
            2,
            &record,
            &digest,
        )
    };
    let mut missing = restore().unwrap();
    assert_eq!(
        missing
            .advance_to(final_sequence, final_head, &initial)
            .unwrap_err()
            .to_string(),
        "BROKER_FINITE_REPLAY_RECEIPT"
    );
    assert!(missing.broker().is_err());

    // 重放历史 ACK 时，即使应用事务和正文都一致，状态也须与原回执完全相同。
    let mut changed = restore().unwrap();
    let duplicate = Runtime(Some(ApplicationStatus::Duplicate));
    assert_eq!(
        changed
            .advance_to(final_sequence, final_head, &duplicate)
            .unwrap_err()
            .to_string(),
        "BROKER_FINITE_REPLAY_RECEIPT"
    );
    assert!(changed.broker().is_err());

    let mut replay = restore().unwrap();
    assert!(replay.advance_to(before_ack, final_head, &initial).is_err());
    replay.advance_to(before_ack, &head, &initial).unwrap();
    let pending = replay.broker().unwrap();
    assert!(pending.contains_journal_cut(before_ack, &head));
    assert_eq!(pending.pending(), &[trade, terminal.clone(), fee]);
    replay
        .advance_to(final_sequence, final_head, &applied)
        .unwrap();
    let restored = replay.finish().unwrap();
    assert_eq!(restored.checkpoint_record(), (record, digest));
    assert_eq!(restored.pending(), std::slice::from_ref(&terminal));
    assert!(!restored.original().ready());
    assert_eq!(
        restored
            .original()
            .terminal_closure(terminal.identity())
            .unwrap_err()
            .to_string(),
        "BROKER_TERMINAL_PREFIX_UNPROVEN"
    );
    assert!(
        MemoryBrokerReplay::new(
            scene.scope.clone(),
            &scene.binding,
            &scene.digest,
            3,
            &restored.checkpoint_record().0,
            &restored.checkpoint_record().1
        )
        .is_err()
    );
}

#[test]
fn conflicting_original_is_retained_while_an_unrelated_dispatch_remains_queryable() {
    let scene = Scenario::new();
    let command = scene.command("order");
    let other = scene.command("other");
    let runtime = Runtime(None);
    let applied = Runtime(Some(ApplicationStatus::Applied));
    let mut broker = scene.broker(4);
    broker.dispatch(&runtime, &mut Venue, &command).unwrap();
    broker.dispatch(&runtime, &mut Venue, &other).unwrap();
    let trade = scene.trade(&command);
    let unaffected = scene.fact(3, "ACCEPTED", json!({"venue":"other-venue"}), &other);
    let accepted = scene.fact(4, "ACCEPTED", json!({"venue":"venue"}), &command);
    let terminal = scene.fact(
        5,
        "CANCELLED",
        json!({"venue":"venue","reason":"","filled":"1","filled_quote":"10"}),
        &command,
    );
    broker
        .ingest(&[
            trade.clone(),
            unaffected.clone(),
            accepted.clone(),
            terminal.clone(),
        ])
        .unwrap();
    let mut contradictory = trade.record();
    contradictory["payload"]["fill"]["price"]["value"] = json!("11.00");
    let mismatch = Fact::decode(&contradictory).unwrap();
    assert_eq!(
        broker
            .ingest(std::slice::from_ref(&mismatch))
            .unwrap_err()
            .to_string(),
        "BROKER_FACT_CONFLICT"
    );
    assert_eq!(
        broker.pending(),
        &[
            trade,
            unaffected.clone(),
            accepted.clone(),
            terminal.clone()
        ]
    );
    broker.acknowledge(&applied, unaffected.identity()).unwrap();
    let (record, digest) = broker.checkpoint_record();
    let (sequence, head) = broker.journal_head();
    let mut replay = MemoryBrokerReplay::new(
        scene.scope.clone(),
        &scene.binding,
        &scene.digest,
        4,
        &record,
        &digest,
    )
    .unwrap();
    replay.advance_to(sequence, head, &applied).unwrap();
    let restored = replay.finish().unwrap();
    let original = restored.original();
    assert!(original.has_order_conflict(command.order()));
    assert!(!original.has_order_conflict(other.order()));
    assert!(original.observed(mismatch.identity()).is_err());
    assert_eq!(
        original.observed(accepted.identity()).unwrap().fact(),
        &accepted
    );
    assert_eq!(
        original
            .terminal_closure(terminal.identity())
            .unwrap_err()
            .to_string(),
        "BROKER_FACT_CONFLICT"
    );
    assert!(!original.ready());
    assert_eq!(
        original.conflict_records().next().unwrap().record()["event"]["attempt"]["facts"][0],
        contradictory
    );
    assert_eq!(
        original.observed(unaffected.identity()).unwrap().fact(),
        &unaffected
    );
}
