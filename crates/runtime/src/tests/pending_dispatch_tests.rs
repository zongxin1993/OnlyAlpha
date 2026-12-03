use super::*;
use broker::{
    ApplicationReceipt, Broker, BrokerCommand, Capabilities, DispatchObservation, Fact, Journal,
    ReadyIntent, Scope,
};
use onlyalpha_broker as broker;

#[derive(Default)]
struct Log(Vec<broker::Record>);
impl Journal for Log {
    fn records(&self) -> std::result::Result<Vec<broker::Record>, broker::Error> {
        Ok(self.0.clone())
    }
    fn append(&mut self, intent: &broker::AppendIntent) -> std::result::Result<(), broker::Error> {
        self.0.push(broker::Record::new(intent));
        Ok(())
    }
}

struct Owner;
impl broker::RuntimeReader for Owner {
    fn ready_intent(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<ReadyIntent, broker::Error> {
        ReadyIntent::new(command.clone(), "admission".into(), "b".repeat(64))
    }
    fn application_receipt(
        &self,
        _: &Fact,
    ) -> std::result::Result<Option<ApplicationReceipt>, broker::Error> {
        Ok(None)
    }
    fn order_view(
        &self,
        _: &BrokerCommand,
    ) -> std::result::Result<Option<broker::OrderView>, broker::Error> {
        Ok(None)
    }
}

fn dispatch(gateway: &str) -> DispatchObservation {
    let scope = Scope::decode(
        &json!({"engine": "engine", "runtime": "runtime", "gateway": gateway,
        "account": "account", "generation": "a".repeat(64), "runtime_kind": "LIVE"}),
    )
    .unwrap();
    let data: Value = serde_json::from_str(include_str!(
        "../../../../test-data/broker/domain-inputs.json"
    ))
    .unwrap();
    let command = BrokerCommand::decode(
        &json!({"schema_version": 1, "scope": scope.record(), "operation": "SUBMIT",
        "command_id": "submit", "order": "order", "client": "client", "request": data["request"]}),
    )
    .unwrap();
    let mut journal = Log::default();
    let mut broker = Broker::recover(scope, &journal, 4).unwrap();
    broker.set_connection(broker::Connection::Ready);
    broker.set_health(true, true, true);
    let binding = broker::ExternalDispatchBinding::new(
        "c".repeat(64),
        "d".repeat(64),
        "e".repeat(64),
        "f".repeat(64),
    )
    .unwrap();
    let capabilities = Capabilities::new(&["SUBMIT_ORDER", "LIMIT_ORDER"]).unwrap();
    let broker::ExternalDispatchStart::Started(fresh) = broker
        .begin_external_dispatch(
            &mut journal,
            &Owner,
            &command,
            &capabilities,
            &binding,
            |_| Ok(()),
        )
        .unwrap()
    else {
        panic!("expected dispatch")
    };
    fresh.observation().clone()
}

struct Deferred {
    book: RecordingBook,
    pending: Option<DispatchObservation>,
    completed: bool,
}

impl ExecutionPort for Deferred {
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        self.book.account(at)
    }
    fn submit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<Submission> {
        let Submission::Completed(facts) = self.book.submit(intent, at)? else {
            unreachable!()
        };
        Ok(match self.pending.take() {
            Some(original) => Submission::Pending { original, facts },
            None => Submission::Completed(facts),
        })
    }
    fn dispatch_completed(&mut self, _: &DispatchObservation) -> Result<bool> {
        Ok(self.completed)
    }
    fn observe_venue(&mut self, fact: &Fact) -> Result<()> {
        self.book.observe_venue(fact)
    }
}

#[test]
fn pending_dispatch_keeps_original_bar_and_preserves_later_event_order() {
    let mut engine = trading_engine("$close");
    let mut input = two_instrument_bars().into_iter();
    let first = input.next().unwrap();
    let second = input.next().unwrap();
    let mut source = LiveStream {
        events: [
            TradingEvent::Market(first.clone()),
            TradingEvent::Market(second.clone()),
            TradingEvent::Venue(accepted_event("gateway")),
        ]
        .into(),
    };
    let original = dispatch("gateway");
    let mut execution = Deferred {
        book: RecordingBook::new("gateway", true),
        pending: Some(original.clone()),
        completed: false,
    };
    let strategy = Momentum {
        threshold: dom("0"),
    };
    let status = engine
        .run(&mut source, &strategy, &mut execution, |_, _| {
            panic!("incomplete result escaped")
        })
        .unwrap();
    assert!(
        matches!(status, TradingRunState::DispatchPending(ref pending) if pending.record() == original.record())
    );
    assert_eq!(source.events.len(), 2);
    assert_eq!(engine.events(), 0);
    assert!(engine.checkpoint().is_err());
    assert!(
        engine
            .resume_dispatch(&dispatch("other"), &mut execution)
            .is_err()
    );
    assert_eq!(execution.book.submissions.len(), 1);
    execution.completed = true;
    let mut sequence = Vec::new();
    let result = engine
        .run(&mut source, &strategy, &mut execution, |event, outcome| {
            match (event, outcome) {
                (TradingEvent::Market(input), EventOutcome::Market(outcome)) => {
                    assert_eq!(input.timestamp(), outcome.timestamp());
                    assert_eq!(outcome.intents().len(), 2);
                    sequence.push(Some(input.timestamp().clone()));
                }
                (TradingEvent::Venue(_), EventOutcome::VenueObserved) => sequence.push(None),
                _ => panic!("event/outcome mismatch"),
            }
            Ok(())
        })
        .unwrap();
    assert!(matches!(result, TradingRunState::Drained));
    assert_eq!(
        sequence,
        [
            Some(first.timestamp().clone()),
            Some(second.timestamp().clone()),
            None
        ]
    );
    assert_eq!(execution.book.submissions.len(), 4);
    assert!(
        engine
            .resume_dispatch(&original, &mut execution)
            .unwrap()
            .is_none()
    );
}
