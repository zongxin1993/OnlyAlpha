use super::*;
use onlyalpha_broker::{self as broker, AppendIntent, ApplicationReceipt, Record};
use serde_json::json;

#[derive(Default)]
struct Store {
    rows: Vec<Record>,
    unavailable: bool,
}

impl Journal for Store {
    fn records(&self) -> std::result::Result<Vec<Record>, broker::Error> {
        if self.unavailable {
            return Err(broker::Error::new("STORE_UNAVAILABLE"));
        }
        Ok(self.rows.clone())
    }
    fn append(&mut self, intent: &AppendIntent) -> std::result::Result<(), broker::Error> {
        self.rows.push(Record::new(intent));
        Ok(())
    }
}

struct Venue {
    scope: Scope,
    reports: Vec<Fact>,
}

impl TradingPort for Venue {
    fn capabilities(&self) -> broker::Capabilities {
        broker::Capabilities::new(&[]).unwrap()
    }
    fn dispatch(
        &mut self,
        _: &BrokerCommand,
    ) -> std::result::Result<broker::DispatchResult, broker::Error> {
        unreachable!()
    }
}

impl SimulatedTradingPort<Store> for Venue {
    fn scope(&self) -> &Scope {
        &self.scope
    }
    fn prepare_market(&mut self, _: &MarketBar) -> Result<()> {
        unreachable!()
    }
    fn publish(&mut self, broker: &mut Broker, store: &mut Store) -> Result<()> {
        if !self.reports.is_empty() {
            broker.ingest(store, &self.reports).map_err(boundary)?;
            self.reports.clear();
        }
        Ok(())
    }
}

struct Owner {
    scope: Scope,
    binding: TradingBinding,
    applied: Vec<Fact>,
    unavailable: bool,
    receipt_ready: bool,
}

impl EconomicOwner for Owner {
    fn scope(&self) -> &Scope {
        &self.scope
    }
    fn account(&self, _: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        unreachable!()
    }
    fn admit(&mut self, _: &OrderIntent, _: &OnlyTimestamp) -> Result<Admission> {
        unreachable!()
    }
    fn apply_venue(&mut self, fact: &Fact) -> Result<()> {
        if self.unavailable {
            return Err(error("ECONOMIC_UNAVAILABLE"));
        }
        if !self.applied.contains(fact) {
            self.applied.push(fact.clone());
        }
        Ok(())
    }
}

impl RuntimeReader for Owner {
    fn ready_intent(
        &self,
        _: &BrokerCommand,
    ) -> std::result::Result<broker::ReadyIntent, broker::Error> {
        unreachable!()
    }
    fn order_view(
        &self,
        _: &BrokerCommand,
    ) -> std::result::Result<Option<broker::OrderView>, broker::Error> {
        unreachable!()
    }
    fn application_receipt(
        &self,
        fact: &Fact,
    ) -> std::result::Result<Option<ApplicationReceipt>, broker::Error> {
        if self.receipt_ready && self.applied.contains(fact) {
            return ApplicationReceipt::new(
                fact,
                "applied".to_owned(),
                "c".repeat(64),
                broker::ApplicationStatus::Applied,
            )
            .map(Some);
        }
        Ok(None)
    }
}

impl DurableEconomicOwner for Owner {
    fn binding(&self) -> &TradingBinding {
        &self.binding
    }
}

fn report(scope: &Scope, n: u64, state: &str) -> Fact {
    Fact::decode(&json!({"scope":scope.record(), "session":"session", "update_id":format!("update-{n}"), "source_sequence":n, "ts_event":n, "ts_init":n, "correlation":"connection", "causation":"venue", "quality":[], "kind":"CONNECTION", "payload":{"state":state}})).unwrap()
}

fn execution() -> VirtualExecution<Owner, JournaledVirtualVenue<Store, Venue>> {
    let mut config = crate::support::config();
    config["runtime_kind"] = json!("SIM");
    let scope = Scope::decode(&json!({"engine":config["engine"],"runtime":config["runtime"],"gateway":config["gateway"],"account":config["account"],"generation":config["generation"],"runtime_kind":config["runtime_kind"]})).unwrap();
    let binding = TradingBinding::new(
        crate::RunConfiguration::from_record(config).unwrap(),
        &"b".repeat(64),
    )
    .unwrap();
    let reports = vec![report(&scope, 1, "CONNECTED"), report(&scope, 2, "READY")];
    let venue = Venue {
        scope: scope.clone(),
        reports,
    };
    VirtualExecution::new(
        Owner {
            scope,
            binding,
            applied: vec![],
            unavailable: false,
            receipt_ready: true,
        },
        JournaledVirtualVenue::new(Store::default(), venue, 2).unwrap(),
    )
    .unwrap()
}

#[test]
fn only_original_published_reports_apply_in_order_and_acknowledged_replays_are_inert() {
    let mut execution = execution();
    let first = report(execution.scope(), 1, "CONNECTED");
    let second = report(execution.scope(), 2, "READY");
    let forged = report(execution.scope(), 3, "FAILED");
    assert_eq!(
        execution.observe_venue(&forged).unwrap_err().to_string(),
        "TRADING_VENUE_UNOBSERVED"
    );
    assert_eq!(
        execution.observe_venue(&second).unwrap_err().to_string(),
        "TRADING_VENUE_OUT_OF_ORDER"
    );
    let mut raw = first.record();
    raw["ts_init"] = json!(9);
    let reordered = Fact::decode(&raw).unwrap();
    assert_eq!(first.fingerprint(), reordered.fingerprint());
    assert_eq!(
        execution.observe_venue(&reordered).unwrap_err().to_string(),
        "BROKER_FACT_PROVENANCE"
    );
    assert!(execution.owner.applied.is_empty());
    assert_eq!(execution.pending_venue().unwrap(), Some(first.clone()));
    execution.observe_venue(&first).unwrap();
    execution.owner.unavailable = true;
    assert_eq!(
        execution.observe_venue(&reordered).unwrap_err().to_string(),
        "BROKER_FACT_PROVENANCE"
    );
    execution.observe_venue(&first).unwrap();
    execution.owner.unavailable = false;
    assert_eq!(execution.pending_venue().unwrap(), Some(second.clone()));
    execution.observe_venue(&second).unwrap();
    assert_eq!(execution.pending_venue().unwrap(), None);
    let (owner, venue) = execution.into_parts();
    assert_eq!(owner.applied, [first.clone(), second]);
    assert_eq!(venue.journal.rows.len(), 3);
    let recovered = Broker::recover(owner.scope, &venue.journal, 2).unwrap();
    assert_eq!(
        ObservationState::from_broker(&recovered, &first).unwrap(),
        Some(ObservationState::Acknowledged)
    );
    assert_eq!(
        ObservationState::from_broker(&recovered, &reordered)
            .unwrap_err()
            .to_string(),
        "BROKER_FACT_PROVENANCE"
    );
    assert!(!recovered.has_observed(&forged).unwrap());
}

#[test]
fn journal_read_economic_apply_and_missing_receipt_failures_preserve_the_original_head() {
    let mut execution = execution();
    let first = execution.pending_venue().unwrap().unwrap();
    execution.venue.journal.unavailable = true;
    assert_eq!(
        execution.observe_venue(&first).unwrap_err().to_string(),
        "STORE_UNAVAILABLE"
    );
    execution.venue.journal.unavailable = false;
    execution.owner.unavailable = true;
    assert_eq!(
        execution.observe_venue(&first).unwrap_err().to_string(),
        "ECONOMIC_UNAVAILABLE"
    );
    assert!(execution.owner.applied.is_empty());
    execution.owner.unavailable = false;
    execution.owner.receipt_ready = false;
    assert_eq!(
        execution.observe_venue(&first).unwrap_err().to_string(),
        "BROKER_APPLICATION_NOT_READY"
    );
    assert_eq!(execution.pending_venue().unwrap(), Some(first.clone()));
    assert_eq!(execution.venue.journal.rows.len(), 1);
    execution.owner.receipt_ready = true;
    execution.observe_venue(&first).unwrap();
    assert_eq!(execution.owner.applied, [first]);
    assert_eq!(execution.venue.journal.rows.len(), 2);
}

#[test]
fn prefix_query_rejects_foreign_scope_changed_payload_and_a_conflicted_journal() {
    let mut execution = execution();
    let first = execution.pending_venue().unwrap().unwrap();
    let changed = report(execution.scope(), 1, "FAILED");
    let mut raw = first.record();
    raw["scope"]["generation"] = json!("e".repeat(64));
    let foreign = Fact::decode(&raw).unwrap();
    let (broker, journal, _) = execution.venue.parts_mut();
    assert_eq!(
        broker.has_observed(&foreign).unwrap_err().to_string(),
        "BROKER_FACT_SCOPE"
    );
    assert_eq!(
        broker.has_observed(&changed).unwrap_err().to_string(),
        "BROKER_FACT_CONFLICT"
    );
    assert!(broker.has_observed(&first).unwrap());
    assert_eq!(
        broker.ingest(journal, &[changed]).unwrap_err().to_string(),
        "BROKER_FACT_CONFLICT"
    );
    assert_eq!(
        broker.has_observed(&first).unwrap_err().to_string(),
        "BROKER_FACT_CONFLICT"
    );
}

struct TradeSuffixOwner {
    scope: Scope,
    facts: crate::durability::RecoveryFacts,
    observed: Vec<(Fact, ApplicationReceipt)>,
}

impl TradeSuffixOwner {
    fn remember_application(&mut self, fact: Fact) {
        let prepared = self.facts.records().last().unwrap().prepared();
        let receipt = ApplicationReceipt::new(
            &fact,
            prepared.id().into(),
            prepared.payload_fingerprint().into(),
            broker::ApplicationStatus::Applied,
        )
        .unwrap();
        self.observed.push((fact, receipt));
    }
}

impl EconomicOwner for TradeSuffixOwner {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn account(&self, _: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        panic!("the suffix reads the verified committed facts")
    }

    fn admit(&mut self, _: &OrderIntent, _: &OnlyTimestamp) -> Result<Admission> {
        panic!("the order was admitted before the recovery cut")
    }

    fn apply_venue(&mut self, _: &Fact) -> Result<()> {
        panic!("already acknowledged venue observations cannot be reapplied")
    }
}

impl DurableEconomicOwner for TradeSuffixOwner {
    fn binding(&self) -> &TradingBinding {
        self.facts.binding()
    }

    fn confirmed_fact_position(&self) -> Result<crate::durability::RuntimeFactPosition> {
        self.facts.confirmed_position().map_err(boundary)
    }

    fn confirmed_recovery_facts(&self) -> Result<crate::durability::RecoveryFacts> {
        crate::durability::RecoveryFacts::from_records(
            self.binding(),
            self.binding().fingerprint(),
            self.facts.records().len() as u64,
            self.facts.records().to_vec(),
        )
        .map_err(boundary)
    }
}

impl RuntimeReader for TradeSuffixOwner {
    fn ready_intent(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<broker::ReadyIntent, broker::Error> {
        self.facts
            .ready_broker_intent(command, 0)
            .map_err(|failure| broker::Error::new(&failure.to_string()))
    }

    fn application_receipt(
        &self,
        original: &Fact,
    ) -> std::result::Result<Option<ApplicationReceipt>, broker::Error> {
        Ok(self
            .observed
            .iter()
            .find(|(fact, _)| fact == original)
            .map(|(_, receipt)| receipt.clone()))
    }

    fn order_view(
        &self,
        _: &BrokerCommand,
    ) -> std::result::Result<Option<broker::OrderView>, broker::Error> {
        Ok(None)
    }
}

struct OriginalSubmit<'a>(&'a BrokerCommand);

impl TradingPort for OriginalSubmit<'_> {
    fn capabilities(&self) -> broker::Capabilities {
        broker::Capabilities::new(&["SUBMIT_ORDER", "LIMIT_ORDER"]).unwrap()
    }

    fn dispatch(
        &mut self,
        command: &BrokerCommand,
    ) -> std::result::Result<broker::DispatchResult, broker::Error> {
        assert_eq!(command, self.0);
        Ok(broker::DispatchResult::Received)
    }
}

#[test]
fn portfolio_economic_suffix_requires_the_acknowledged_trade_at_both_recovered_heads() {
    use crate::{RunConfiguration, durability::RecoveryFacts, support};

    let mut config = support::config();
    config["runtime_kind"] = json!("SIM");
    let binding = TradingBinding::new(
        RunConfiguration::from_record(config.clone()).unwrap(),
        &"b".repeat(64),
    )
    .unwrap()
    .with_portfolio(&"e".repeat(64))
    .unwrap();
    let scope = Scope::decode(&json!({
        "engine":config["engine"], "runtime":config["runtime"], "gateway":config["gateway"],
        "account":config["account"], "generation":config["generation"], "runtime_kind":"SIM",
    }))
    .unwrap();
    let read = |records: Vec<onlyalpha_execution::Record>| {
        RecoveryFacts::from_records(
            &binding,
            binding.fingerprint(),
            records.len() as u64,
            records,
        )
        .unwrap()
    };
    let append = |facts: &RecoveryFacts, mut input: Value| {
        input["runtime_kind"] = json!("SIM");
        let transaction = facts.prepare(&input).unwrap();
        let mut records = facts.records().to_vec();
        records.push(onlyalpha_execution::Record::decode(&json!({
            "schema_version":1, "prepared":transaction.prepared().record(), "ready":true, "delivered":false,
        })).unwrap());
        read(records)
    };

    let order = support::order(1);
    let mut admit = support::open(1, "BUY");
    admit["payload"]["request"]["account_id"] =
        admit["payload"]["fee_contract"]["binding"]["account_id"].clone();
    support::refresh_market(&mut admit);
    let command = BrokerCommand::decode(&json!({
        "schema_version":1,"scope":scope.record(),"operation":"SUBMIT","command_id":"original-submit",
        "order":order,"client":"runtime-CLIENT-000001","request":admit["payload"]["request"],
    })).unwrap();
    let mut owner = TradeSuffixOwner {
        scope: scope.clone(),
        facts: append(&read(vec![]), admit),
        observed: vec![],
    };
    let mut journal = Store::default();
    let mut broker = Broker::recover(scope.clone(), &journal, 16).unwrap();
    broker.set_connection(broker::Connection::Ready);
    broker.set_health(true, true, true);
    assert_eq!(
        broker
            .dispatch(
                &mut journal,
                &owner,
                &mut OriginalSubmit(&command),
                &command
            )
            .unwrap(),
        broker::CommandState::Known,
    );
    owner.facts = append(&owner.facts, support::stage(2, 1, "DISPATCHED"));

    let fact = |sequence: u64, at: u64, kind: &str, payload: Value| {
        Fact::decode(&json!({
            "scope":scope.record(),"session":"session","update_id":format!("source-{at}"),
            "source_sequence":sequence,"ts_event":at,"ts_init":at,"correlation":order,
            "causation":"original-submit","quality":[],"kind":kind,"payload":payload,
        }))
        .unwrap()
    };
    let accepted = fact(1, 3, "ACCEPTED", json!({"order":order,"venue":"venue-1"}));
    broker
        .ingest(&mut journal, std::slice::from_ref(&accepted))
        .unwrap();
    owner.facts = append(
        &owner.facts,
        support::input(
            3,
            "ACCEPT",
            json!({"schema_version":1,"order":order,"venue_order":"venue-1"}),
        ),
    );
    owner.remember_application(accepted.clone());
    broker
        .acknowledge(&mut journal, &owner, accepted.identity())
        .unwrap();

    let prefix = broker.journal_prefix(&journal, None).unwrap();
    let before = owner.confirmed_fact_position().unwrap();
    let before_records = owner.facts.records().to_vec();
    assert_eq!(before.sequence, 3);
    assert_eq!(
        owner.facts.state().unwrap()["account"]["snapshot"]["cash"],
        "1000.00"
    );

    let at = json!({"schema_version":1,"unix_nanos":4});
    let trade = fact(
        2,
        4,
        "TRADE",
        json!({
            "order":order,"fill":{
                "schema_version":1,"trade_id":{"schema_version":1,"value":"trade-4"},
                "order_id":{"schema_version":1,"value":order},
                "price":{"schema_version":1,"value":"10.00","precision":2},
                "quantity":{"schema_version":1,"value":"4","precision":0},
                "ts_event":at,"ts_init":at,"venue_trade_id":{"schema_version":1,"value":"venue-trade-4"},
                "venue_order_id":{"schema_version":1,"value":"venue-1"},"liquidity_side":"UNKNOWN",
                "external_sequence":2,"external_event_id":"source-4","metadata":{},"reference_price":null
            },
        }),
    );
    broker
        .ingest(&mut journal, std::slice::from_ref(&trade))
        .unwrap();
    assert!(
        broker
            .acknowledged_observation_suffix(&journal, &prefix)
            .is_err()
    );

    // Normalize the controlled venue observation onto the cash owner's typed economic input.
    // The fees, settlement and valuation evidence comes from the repository fixture.
    let original = trade.record();
    let fill = &original["payload"]["fill"];
    let mut economic = support::fill(
        original["ts_event"].as_u64().unwrap(),
        1,
        fill["quantity"]["value"].as_str().unwrap(),
        fill["price"]["value"].as_str().unwrap(),
        "1.00",
    );
    for (field, original) in [
        ("order", &original["payload"]["order"]),
        ("trade", &fill["trade_id"]["value"]),
        ("venue_trade", &fill["venue_trade_id"]["value"]),
        ("venue_order", &fill["venue_order_id"]["value"]),
    ] {
        assert_eq!(&economic["payload"][field], original);
    }
    for family in ["fees", "settlement", "valuation"] {
        let proof = &mut economic["payload"][family];
        proof["scope"]["runtime_kind"] = json!("SIM");
        proof.as_object_mut().unwrap().remove("source_digest");
        proof["source_digest"] = json!(onlyalpha_execution::digest(
            &onlyalpha_json::compact_bytes(proof)
        ));
    }
    owner.facts = append(&owner.facts, economic);
    owner.remember_application(trade.clone());
    broker
        .acknowledge(&mut journal, &owner, trade.identity())
        .unwrap();
    let after = owner.confirmed_fact_position().unwrap();
    assert_eq!(after.sequence, 4);
    assert_ne!(before.transaction, after.transaction);
    assert_eq!(owner.facts.position_at(before.sequence).unwrap(), before);
    let state = owner.facts.state().unwrap();
    let account = &state["account"]["snapshot"];
    assert_eq!(account["cash"], "959.00");
    assert_eq!(account["market_value"], "40.00");

    let mut recovered = Broker::recover(scope, &journal, 16).unwrap();
    recovered
        .ingest(&mut journal, std::slice::from_ref(&trade))
        .unwrap();
    assert!(recovered.pending().is_empty());
    let suffix = recovered
        .acknowledged_observation_suffix(&journal, &prefix)
        .unwrap();
    assert_eq!(suffix.len(), 1);
    assert_eq!(suffix[0].0, trade);
    assert_eq!(
        suffix[0].1.transaction(),
        after.transaction.as_deref().unwrap()
    );
    assert_eq!(
        suffix[0].1.payload_fingerprint(),
        after.payload_fingerprint.as_deref().unwrap()
    );
    verify_portfolio_observations(&owner, &before, &after, &suffix).unwrap();
    let lagging = TradeSuffixOwner {
        scope: owner.scope.clone(),
        facts: read(before_records),
        observed: owner.observed.clone(),
    };
    assert_eq!(
        lagging.application_receipt(&trade).unwrap().as_ref(),
        Some(&suffix[0].1)
    );
    assert!(verify_portfolio_observations(&lagging, &before, &before, &suffix).is_err());
    // An ACK may have arrived after the seal for a transaction already in the sealed prefix.
    let accepted_receipt = lagging.application_receipt(&accepted).unwrap().unwrap();
    verify_portfolio_observations(
        &lagging,
        &before,
        &before,
        &[(accepted.clone(), accepted_receipt)],
    )
    .unwrap();

    let dispatched = read(lagging.facts.records()[..2].to_vec());
    let dispatched_head = dispatched.confirmed_position().unwrap();
    let mut mismatched_accept = support::input(
        3,
        "ACCEPT",
        json!({
            "schema_version":1,"order":order,"venue_order":"venue-1",
        }),
    );
    mismatched_accept["time"] = json!(4);
    let mut wrong_time = TradeSuffixOwner {
        scope: owner.scope.clone(),
        facts: append(&dispatched, mismatched_accept),
        observed: Vec::new(),
    };
    wrong_time.remember_application(accepted.clone());
    let wrong_receipt = wrong_time.application_receipt(&accepted).unwrap().unwrap();
    assert_eq!(
        wrong_receipt.transaction(),
        wrong_time.facts.records()[2].prepared().id()
    );
    assert!(
        verify_portfolio_observations(
            &wrong_time,
            &dispatched_head,
            &wrong_time.confirmed_fact_position().unwrap(),
            &[(accepted, wrong_receipt)],
        )
        .is_err()
    );

    let wrong = ApplicationReceipt::new(
        &trade,
        before.transaction.clone().unwrap(),
        before.payload_fingerprint.clone().unwrap(),
        broker::ApplicationStatus::Applied,
    )
    .unwrap();
    assert!(verify_portfolio_observations(&owner, &before, &after, &[]).is_err());
    assert!(verify_portfolio_observations(&owner, &before, &after, &[(trade, wrong)]).is_err());
    let mut wrong_head = after.clone();
    wrong_head.payload_fingerprint = Some("9".repeat(64));
    assert!(verify_portfolio_observations(&owner, &before, &wrong_head, &suffix).is_err());
    assert_eq!(owner.facts.state().unwrap(), state);
}
