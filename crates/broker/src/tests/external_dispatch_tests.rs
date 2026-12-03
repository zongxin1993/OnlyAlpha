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
