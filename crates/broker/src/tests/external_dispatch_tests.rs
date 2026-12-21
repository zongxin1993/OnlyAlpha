use super::*;

#[derive(Default)]
struct JournalFixture {
    records: Vec<Record>,
    lose_dispatch_confirmation: bool,
}

impl Journal for JournalFixture {
    fn records(&self) -> Result<Vec<Record>, Error> {
        Ok(self.records.clone())
    }

    fn append(&mut self, intent: &AppendIntent) -> Result<(), Error> {
        let record = Record::new(intent);
        let dispatched = record.0["event"]["kind"] == "DISPATCHED";
        self.records.push(record);
        if dispatched && self.lose_dispatch_confirmation {
            return Err(err("STORE_UNKNOWN"));
        }
        Ok(())
    }

    fn matches_current_head(&self, expected: &JournalPrefix) -> Result<bool, Error> {
        Ok(expected.matches_last_record(self.records.last()))
    }
}

struct RuntimeFixture {
    eligible: bool,
}

impl RuntimeReader for RuntimeFixture {
    fn ready_intent(&self, command: &BrokerCommand) -> Result<ReadyIntent, Error> {
        ReadyIntent::new(command.clone(), "admission".to_owned(), "b".repeat(64))
    }

    fn application_receipt(&self, _: &Fact) -> Result<Option<ApplicationReceipt>, Error> {
        Ok(None)
    }

    fn order_view(&self, _: &BrokerCommand) -> Result<Option<OrderView>, Error> {
        Ok(None)
    }
}

struct Fixture {
    journal: JournalFixture,
    broker: Broker,
    runtime: RuntimeFixture,
    command: BrokerCommand,
    binding: ExternalDispatchBinding,
    capabilities: Capabilities,
}

fn binding(artifact: &str) -> ExternalDispatchBinding {
    ExternalDispatchBinding::new(
        artifact.repeat(64),
        "d".repeat(64),
        "e".repeat(64),
        "f".repeat(64),
    )
    .unwrap()
}

impl Fixture {
    fn new() -> Self {
        let scope = Scope::decode(&json!({
            "engine": "engine", "runtime": "runtime", "gateway": "gateway", "account": "account",
            "generation": "a".repeat(64), "runtime_kind": "LIVE",
        }))
        .unwrap();
        let inputs: Value = serde_json::from_str(include_str!(
            "../../../../test-data/broker/domain-inputs.json"
        ))
        .unwrap();
        let command = BrokerCommand::decode(&json!({
            "schema_version": 1, "scope": scope.record(), "operation": "SUBMIT",
            "command_id": "submit", "order": "order", "client": "client", "request": inputs["request"],
        })).unwrap();
        let journal = JournalFixture::default();
        let mut broker = Broker::recover(scope, &journal, 4).unwrap();
        broker.set_connection(Connection::Ready);
        broker.set_health(true, true, true);
        Self {
            journal,
            broker,
            command,
            runtime: RuntimeFixture { eligible: true },
            binding: binding("c"),
            capabilities: Capabilities::new(&["SUBMIT_ORDER", "LIMIT_ORDER"]).unwrap(),
        }
    }

    fn begin(&mut self) -> Result<ExternalDispatchStart, Error> {
        self.broker.begin_external_dispatch(
            &mut self.journal,
            &self.runtime,
            &self.command,
            &self.capabilities,
            &self.binding,
            |_| Ok(()),
        )
    }

    fn fresh(&mut self) -> FreshExternalDispatch {
        let ExternalDispatchStart::Started(fresh) = self.begin().unwrap() else {
            panic!("expected a new dispatch");
        };
        fresh
    }

    fn consume(
        &self,
        fresh: FreshExternalDispatch,
        checked: CheckedExternalDispatch,
    ) -> Result<DispatchObservation, Error> {
        self.broker
            .consume_external_dispatch(&self.journal, checked, fresh, |original| {
                if !self.runtime.eligible {
                    return Err(err("ELIGIBILITY_UNAVAILABLE"));
                }
                self.runtime.ready_intent(original.command())
            })
    }
}

#[test]
fn command_budget_applies_to_the_requested_journal_prefix() {
    let mut fixture = Fixture::new();
    let original = fixture.fresh();
    let broker = &mut fixture.broker;
    let journal = &fixture.journal;
    let empty = broker.journal_prefix(journal, Some(0)).unwrap();
    assert!(broker.commands_at(journal, &empty, 0).unwrap().is_empty());
    let intent = broker.journal_prefix(journal, Some(1)).unwrap();
    assert_eq!(
        broker.commands_at(journal, &intent, 1).unwrap(),
        vec![(fixture.command.clone(), None)]
    );
    let current = broker.journal_prefix(journal, None).unwrap();
    assert_eq!(
        broker
            .commands_at(journal, &current, 0)
            .unwrap_err()
            .to_string(),
        "BROKER_COMMAND_LIMIT"
    );
    assert_eq!(
        broker.commands_at(journal, &current, 1).unwrap(),
        vec![(fixture.command, Some(original.observation().sequence()))]
    );
}

#[test]
fn venue_order_is_visible_only_after_its_first_confirmed_fact() {
    let mut f = Fixture::new();
    let _issued = f.fresh();
    let before = f.broker.journal_prefix(&f.journal, None).unwrap();
    let fact = Fact::decode(&json!({
        "scope":f.command.scope().record(),"session":"stream","update_id":"accepted",
        "source_sequence":1,"ts_event":1,"ts_init":2,"correlation":"feed","causation":"feed",
        "quality":[],"kind":"ACCEPTED","payload":{"order":f.command.order(),"venue":"venue-71"}
    }))
    .unwrap();
    f.broker
        .ingest(&mut f.journal, std::slice::from_ref(&fact))
        .unwrap();
    let after = f.broker.journal_prefix(&f.journal, None).unwrap();
    f.broker.ingest(&mut f.journal, &[fact]).unwrap();
    let reopened = Broker::recover(f.command.scope().clone(), &f.journal, 4).unwrap();
    assert_eq!(
        reopened.venue_order_at(&before, f.command.order()).unwrap(),
        None
    );
    assert_eq!(
        reopened.venue_order_at(&after, f.command.order()).unwrap(),
        Some("venue-71")
    );
    assert_eq!(reopened.venue_order_at(&after, "other").unwrap(), None);
}

#[test]
fn closure_waits_for_missing_trade_and_replays_exact_originals() {
    let mut f = Fixture::new();
    let _issued = f.fresh();
    let first = f.trade(2, "1", "20.00");
    let late = f.trade(3, "1", "36.00");
    let terminal = f.observation(
        "EXPIRED",
        4,
        json!({"order":f.command.order(),"venue":"venue",
        "reason":"","filled":"2","filled_quote":"56.00"}),
    );
    let impossible = f.trade(5, "1", "10.00");
    f.broker
        .ingest(&mut f.journal, &[first.clone(), terminal.clone()])
        .unwrap();
    let fresh = |fixture: &Fixture| {
        Broker::recover(fixture.command.scope().clone(), &fixture.journal, 4).unwrap()
    };
    let pending = fresh(&f);
    let error = pending.terminal_closure(terminal.identity()).err().unwrap();
    assert_eq!(error.to_string(), "BROKER_TERMINAL_PREFIX_UNPROVEN");
    f.broker.ingest(&mut f.journal, &[late.clone()]).unwrap();
    let expected = fresh(&f);
    let closure = expected.terminal_closure(terminal.identity()).unwrap();
    assert_eq!(closure.trades().len(), 2);
    assert_eq!(closure.trades()[first.identity()], digest(&first.record()));
    assert_eq!(closure.trades()[late.identity()], digest(&late.record()));
    f.broker
        .ingest(&mut f.journal, &[late, impossible])
        .unwrap();
    let changed = fresh(&f);
    let error = changed.terminal_closure(terminal.identity()).err().unwrap();
    assert_eq!(error.to_string(), "BROKER_TERMINAL_PREFIX_MISMATCH");
}

impl Fixture {
    fn observation(&self, kind: &str, seq: u64, payload: Value) -> Fact {
        Fact::decode(&json!({
            "scope":self.command.scope().record(),"session":"stream","update_id":format!("u-{seq}"),
            "source_sequence":seq,"ts_event":seq,"ts_init":seq,"correlation":"feed","causation":"feed",
            "quality":[],"kind":kind,"payload":payload,
        }))
        .unwrap()
    }

    fn trade(&self, seq: u64, quantity: &str, price: &str) -> Fact {
        let at = json!({"schema_version":1,"unix_nanos":seq});
        let id = |value: String| json!({"schema_version":1,"value":value});
        let trade_id = format!("trade-{seq}");
        self.observation(
            "TRADE",
            seq,
            json!({
                "order":self.command.order(),"fill":{
                    "schema_version":1,"trade_id":id(trade_id.clone()),"order_id":id(self.command.order().into()),
                    "price":{"schema_version":1,"value":price,"precision":2},
                    "quantity":{"schema_version":1,"value":quantity,"precision":0},
                    "ts_event":at,"ts_init":at,"venue_trade_id":id(trade_id),"venue_order_id":id("venue".into()),
                    "liquidity_side":"TAKER","external_sequence":seq,"external_event_id":null,"metadata":{},
                    "reference_price":null
                }
            }),
        )
    }
}

#[test]
fn rejection_requires_explicit_zero_totals_to_close_without_a_venue_order() {
    for explicit_totals in [false, true] {
        let mut f = Fixture::new();
        let _issued = f.fresh();
        let mut payload =
            json!({"order":f.command.order(),"venue":null,"reason":"INSUFFICIENT_BALANCE"});
        if explicit_totals {
            payload["filled"] = json!("0");
            payload["filled_quote"] = json!("0.00");
        }
        let rejection = Fact::decode(&json!({
            "scope":f.command.scope().record(),"session":"stream","update_id":"rejected",
            "source_sequence":2,"ts_event":2,"ts_init":2,"correlation":"feed","causation":"feed",
            "quality":[],"kind":"REJECTED","payload":payload,
        }))
        .unwrap();
        f.broker
            .ingest(&mut f.journal, std::slice::from_ref(&rejection))
            .unwrap();
        let recovered = Broker::recover(f.command.scope().clone(), &f.journal, 4).unwrap();
        let result = recovered.terminal_closure(rejection.identity());
        if explicit_totals {
            let proof = result.unwrap();
            assert!(proof.trades().is_empty());
            assert_eq!(proof.record()["venue"], Value::Null);
            assert_eq!(proof.record()["filled"], "0");
            assert_eq!(proof.record()["filled_quote"], "0.00");
            let accepted = f.observation(
                "ACCEPTED",
                3,
                json!({"order":f.command.order(),"venue":"venue"}),
            );
            f.broker.ingest(&mut f.journal, &[accepted]).unwrap();
            let recovered = Broker::recover(f.command.scope().clone(), &f.journal, 4).unwrap();
            assert_eq!(
                recovered
                    .terminal_closure(rejection.identity())
                    .unwrap_err()
                    .to_string(),
                "BROKER_TERMINAL_PREFIX_MISMATCH"
            );
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                "BROKER_TERMINAL_PREFIX_UNPROVEN"
            );
        }
    }
}

#[test]
fn spot_fee_acknowledgment_requires_the_applied_original_trade_receipt() {
    struct Receipts {
        transaction: &'static str,
    }
    impl RuntimeReader for Receipts {
        fn ready_intent(&self, _: &BrokerCommand) -> Result<ReadyIntent, Error> {
            unreachable!()
        }
        fn application_receipt(&self, fact: &Fact) -> Result<Option<ApplicationReceipt>, Error> {
            ApplicationReceipt::new(
                fact,
                self.transaction.into(),
                "b".repeat(64),
                ApplicationStatus::Applied,
            )
            .map(Some)
        }
        fn order_view(&self, _: &BrokerCommand) -> Result<Option<OrderView>, Error> {
            unreachable!()
        }
    }

    let mut f = Fixture::new();
    f.broker = Broker::recover(f.command.scope().clone(), &f.journal, 1).unwrap();
    f.broker.set_connection(Connection::Ready);
    f.broker.set_health(true, true, true);
    let fresh = f.fresh();
    let checked = f
        .broker
        .check_external_dispatch(&f.journal, fresh.observation())
        .unwrap();
    let dispatch = f.consume(fresh, checked).unwrap();
    let evidence = ExternalResultEvidence::new(1, "1".repeat(64), 7).unwrap();
    f.broker
        .finish_external_dispatch(
            &mut f.journal,
            &dispatch,
            DispatchResult::Received,
            &evidence,
        )
        .unwrap();
    let prefix = f.broker.journal_prefix(&f.journal, None).unwrap();
    let trade = f.trade(2, "1", "20.00");
    let fee = f.observation("SPOT_FEE", 3, json!({
        "order":f.command.order(),"venue":"venue","fill_identity":trade.identity(),"spot_fees":[],
    }));
    f.broker
        .ingest(&mut f.journal, &[trade.clone(), fee.clone()])
        .unwrap();
    assert!(
        f.broker
            .spot_trade_fees(trade.identity())
            .unwrap()
            .is_empty()
    );
    let correct = Receipts {
        transaction: "original",
    };
    assert_eq!(
        f.broker
            .acknowledge(&mut f.journal, &correct, fee.identity())
            .unwrap_err()
            .to_string(),
        "BROKER_APPLICATION_NOT_READY"
    );
    f.broker
        .acknowledge(&mut f.journal, &correct, trade.identity())
        .unwrap();
    // 对账读回的同一笔应用允许报告 DUPLICATE，但不能改事务或负载。
    let mut candidate = f.broker.state.clone();
    let mut repeated = correct.application_receipt(&trade).unwrap().unwrap();
    repeated.status = ApplicationStatus::Duplicate;
    record_application(&mut candidate, repeated.clone()).unwrap();
    for field in ["transaction", "payload_hash", "fingerprint"] {
        let mut changed = repeated.record();
        changed[field] = json!("d".repeat(64));
        assert_eq!(
            record_application(
                &mut candidate,
                ApplicationReceipt::decode(&changed).unwrap()
            )
            .unwrap_err()
            .to_string(),
            "BROKER_RECEIPT_RELATION"
        );
    }
    check_spot_fee_application(
        &candidate,
        &fee,
        &correct.application_receipt(&fee).unwrap().unwrap(),
    )
    .unwrap();
    let incorrect = Receipts {
        transaction: "unrelated",
    };
    assert_eq!(
        f.broker
            .acknowledge(&mut f.journal, &incorrect, fee.identity())
            .unwrap_err()
            .to_string(),
        "BROKER_RECEIPT_RELATION"
    );
    let mut revived = Broker::recover(f.command.scope().clone(), &f.journal, 1).unwrap();
    assert_eq!(revived.pending(), &[fee.clone()]);
    revived
        .acknowledge(&mut f.journal, &correct, fee.identity())
        .unwrap();
    assert!(revived.pending().is_empty());
    assert!(revived.has_observed(&fee).unwrap());
    let applied = revived
        .acknowledged_observation_suffix(&f.journal, &prefix)
        .unwrap();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].0, trade);
}

#[test]
fn external_batch_overflow_commits_only_a_verified_prefix_and_blocks_new_submissions() {
    let mut f = Fixture::new();
    let scope = f.command.scope().clone();
    f.broker = Broker::recover(scope.clone(), &f.journal, 1).unwrap();
    f.broker.set_connection(Connection::Ready);
    f.broker.set_health(true, true, true);
    let evidence = ExternalFactEvidence::new("e".repeat(64), vec![(1, "b".repeat(64))]).unwrap();
    let message = |id, state| {
        Fact::decode(
            &json!({"scope":scope.record(),"session":"stream","update_id":id,
        "source_sequence":1,"ts_event":1,"ts_init":1,"correlation":"feed","causation":"feed",
        "quality":[],"kind":"CONNECTION","payload":{"state":state}}),
        )
        .unwrap()
    };
    let a = message("1", "CONNECTED");
    let b = message("2", "READY");
    assert_eq!(
        f.broker
            .ingest_external_prefix(&mut f.journal, &[a.clone(), b.clone()], &evidence)
            .unwrap_err()
            .to_string(),
        "BROKER_INBOUND_OVERFLOW"
    );
    let mut reopened = Broker::recover(scope.clone(), &f.journal, 1).unwrap();
    assert_eq!(reopened.pending(), std::slice::from_ref(&a));
    assert_eq!(
        reopened.external_fact_evidence(&a).unwrap().receipts(),
        evidence.receipts()
    );
    reopened.set_connection(Connection::Ready);
    reopened.set_health(true, true, true);
    f.broker = reopened;
    assert!(matches!(f.begin(), Err(error) if error.to_string()=="BROKER_NOT_READY"));
    let mut other = JournalFixture::default();
    let mut broker = Broker::recover(scope.clone(), &other, 1).unwrap();
    assert_eq!(
        broker
            .ingest_external_prefix(&mut other, &[a, b, message("2", "FAILED")], &evidence)
            .unwrap_err()
            .to_string(),
        "BROKER_FACT_CONFLICT"
    );
    assert!(broker.pending().is_empty());
}

#[test]
fn own_unknown_permits_one_fresh_send_and_one_confirmed_result() {
    let mut fixture = Fixture::new();
    let fresh = fixture.fresh();
    assert!(!fixture.broker.ready());
    assert_eq!(
        fixture.broker.command_state(fixture.command.id()),
        Some(CommandState::Unknown)
    );
    let checked = fixture
        .broker
        .check_external_dispatch(&fixture.journal, fresh.observation())
        .unwrap();
    let original = fixture.consume(fresh, checked).unwrap();
    assert_eq!(original.command(), &fixture.command);
    assert_eq!(original.binding(), Some(&fixture.binding));
    let evidence = ExternalResultEvidence::new(1, "1".repeat(64), 7).unwrap();
    assert_eq!(
        fixture
            .broker
            .finish_external_dispatch(
                &mut fixture.journal,
                &original,
                DispatchResult::Received,
                &evidence
            )
            .unwrap(),
        CommandState::Known
    );
    assert!(
        fixture
            .broker
            .finish_external_dispatch(
                &mut fixture.journal,
                &original,
                DispatchResult::Rejected,
                &evidence
            )
            .is_err()
    );
    assert!(matches!(
        fixture.begin().unwrap(),
        ExternalDispatchStart::Existing(CommandState::Known)
    ));
    assert_eq!(fixture.journal.records.len(), 3);
    let mut recovered =
        Broker::recover(fixture.command.scope().clone(), &fixture.journal, 4).unwrap();
    assert_eq!(
        recovered
            .external_result_evidence(&fixture.journal, &original)
            .unwrap(),
        evidence
    );
}

#[test]
fn consumed_send_requires_current_runtime_and_health() {
    let mut fixture = Fixture::new();
    let fresh = fixture.fresh();
    let checked = fixture
        .broker
        .check_external_dispatch(&fixture.journal, fresh.observation())
        .unwrap();
    fixture.runtime.eligible = false;
    let result = fixture.consume(fresh, checked);
    assert_eq!(result.unwrap_err().to_string(), "ELIGIBILITY_UNAVAILABLE");
    assert_eq!(fixture.journal.records.len(), 2);

    let mut fixture = Fixture::new();
    let fresh = fixture.fresh();
    let checked = fixture
        .broker
        .check_external_dispatch(&fixture.journal, fresh.observation())
        .unwrap();
    fixture.broker.set_health(true, true, false);
    let result = fixture.consume(fresh, checked);
    assert_eq!(result.unwrap_err().to_string(), "BROKER_NOT_READY");
    assert_eq!(fixture.journal.records.len(), 2);
}

#[test]
fn committed_unknown_with_no_observation_recovers_only_the_original_installation() {
    let mut fixture = Fixture::new();
    fixture.journal.lose_dispatch_confirmation = true;
    assert!(fixture.begin().is_err());
    fixture.broker = Broker::recover(fixture.command.scope().clone(), &fixture.journal, 4).unwrap();
    assert!(matches!(
        fixture.begin().unwrap(),
        ExternalDispatchStart::Existing(CommandState::Unknown)
    ));
    assert!(
        fixture
            .broker
            .recover_external_dispatch(&fixture.journal, &fixture.command, &binding("9"))
            .is_err()
    );
    let (observed, state) = fixture
        .broker
        .recover_external_dispatch(&fixture.journal, &fixture.command, &fixture.binding)
        .unwrap();
    assert_eq!(state, CommandState::Unknown);
    assert_eq!(observed.record(), fixture.journal.records[1].record());
    assert_eq!(
        fixture
            .broker
            .journal_prefix(&fixture.journal, Some(0))
            .unwrap()
            .sequence(),
        0
    );
    assert_eq!(
        fixture
            .broker
            .begin_reconciliation(&fixture.journal, fixture.command.id())
            .unwrap(),
        fixture.command
    );
    assert_eq!(fixture.journal.records.len(), 2);
}

#[test]
fn reconciled_unknown_cannot_supply_the_original_dispatch_result() {
    let mut fixture = Fixture::new();
    let original = fixture.fresh().observation().clone();
    let discovery = Discovery::new(
        fixture.command.clone(),
        "discovery-1".into(),
        1,
        Presence::AbsentProven,
        None,
        Vec::new(),
    )
    .unwrap();
    let observations =
        ExternalFactEvidence::new("f".repeat(64), vec![(1, "1".repeat(64))]).unwrap();
    fixture
        .broker
        .record_external_discovery(
            &mut fixture.journal,
            &fixture.command,
            &discovery,
            &observations,
        )
        .unwrap();
    let fresh = Discovery::new(
        fixture.command.clone(),
        "discovery-2".into(),
        2,
        Presence::AbsentProven,
        None,
        Vec::new(),
    )
    .unwrap();
    assert!(
        fixture
            .broker
            .resolve_external_observed(
                &mut fixture.journal,
                &fixture.runtime,
                &fresh,
                &observations
            )
            .is_err()
    );
    fixture
        .broker
        .resolve_external_observed(
            &mut fixture.journal,
            &fixture.runtime,
            &fresh,
            &ExternalFactEvidence::new("f".repeat(64), vec![(2, "2".repeat(64))]).unwrap(),
        )
        .unwrap();
    assert_eq!(
        fixture.broker.command_state(fixture.command.id()),
        Some(CommandState::Resolved)
    );
    assert!(
        fixture
            .broker
            .external_result_evidence(&fixture.journal, &original)
            .is_err()
    );
    let recovered = Broker::recover(fixture.command.scope().clone(), &fixture.journal, 4).unwrap();
    let sequences = recovered
        .external_reconciliation_evidence()
        .map(|evidence| evidence.receipts()[0].0)
        .collect::<Vec<_>>();
    assert_eq!(sequences, [1, 2]);
}
