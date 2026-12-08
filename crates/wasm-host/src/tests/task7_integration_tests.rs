use super::*;
use crate::{
    WasmPluginManager,
    io::{AuthenticationFields, Method, Route, RouteProtocol, TransportResponse},
};
use onlyalpha_broker::{self as broker, ReadyIntent};
use onlyalpha_domain::{
    enums::{OnlyOrderType, OnlyTimeInForce},
    identifiers::OnlyInstrumentId,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
};
use onlyalpha_runtime::{
    Error as RuntimeError, EventOutcome, MarketBar, MarketSourcePosition, NamedFactorExpr,
    OnlyAlphaRuntime, RunConfiguration, StrategyPort, TradingEvent, TradingEventPort,
    TradingRunState,
    durability::{Record as RuntimeRecord, RecoveryFacts, RuntimeFactPosition, TradingBinding},
    trading::execution::{
        Admission, EconomicOwner, LiveExecution, LiveInputSeal, LiveInputStart, LiveInputState,
    },
};
use std::{
    cell::Cell,
    collections::VecDeque,
    future::{Future, Ready, pending, ready},
    pin::pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

#[path = "broker_subscription_tests.rs"]
mod broker_stream_tests;
#[path = "support/provider_components.rs"]
mod components;

type BrokerResult<T> = std::result::Result<T, broker::Error>;
type RuntimeResult<T> = std::result::Result<T, RuntimeError>;

const CREDENTIAL: &str = "test-credential@1";

#[derive(Default)]
struct JournalFixture(Vec<broker::Record>);

impl Journal for JournalFixture {
    fn records(&self) -> BrokerResult<Vec<broker::Record>> {
        Ok(self.0.clone())
    }

    fn append(&mut self, input: &broker::AppendIntent) -> BrokerResult<()> {
        self.0.push(broker::Record::new(input));
        Ok(())
    }

    fn matches_current_head(&self, expected: &JournalPrefix) -> BrokerResult<bool> {
        Ok(expected.matches_last_record(self.0.last()))
    }
}

#[derive(Default)]
struct Observations {
    rows: Vec<BrokerObservation>,
    unreadable: bool,
}

impl BrokerObservationStore for Observations {
    fn length(&mut self, binding: &str) -> Result<u64> {
        assert!(self.rows.iter().all(|row| row.binding == binding));
        Ok(self.rows.len().try_into().unwrap())
    }

    fn read(&mut self, binding: &str, sequence: u64) -> Result<BrokerObservation> {
        if self.unreadable {
            return Err(failure("FIXTURE_OBSERVATION_UNREADABLE"));
        }
        self.rows
            .iter()
            .find(|row| row.binding == binding && row.receipt.sequence == sequence)
            .cloned()
            .ok_or_else(|| failure("FIXTURE_OBSERVATION_MISSING"))
    }

    fn append(&mut self, row: &BrokerObservation) -> Result<()> {
        assert_eq!(row.receipt.sequence, self.length(&row.binding)? + 1);
        let previous = self
            .rows
            .last()
            .map_or_else(|| "0".repeat(64), |row| row.receipt.sha256.clone());
        assert_eq!(row.previous, previous);
        self.rows.push(row.clone());
        Ok(())
    }
}

struct Owner {
    scope: Scope,
    binding: TradingBinding,
    state: LiveInputState,
    facts: Vec<RuntimeRecord>,
    accepted: Option<Fact>,
    eligibility_reads: Cell<usize>,
    marker_missing: Rc<Cell<bool>>,
}

impl Owner {
    fn recovered(&self) -> RuntimeResult<RecoveryFacts> {
        RecoveryFacts::from_records(
            &self.binding,
            self.binding.fingerprint(),
            self.facts.len().try_into().unwrap(),
            self.facts.clone(),
        )
        .map_err(runtime_error)
    }
}

impl EconomicOwner for Owner {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn account(&self, at: &OnlyTimestamp) -> RuntimeResult<ReadonlyAccountState> {
        ReadonlyAccountState::new(
            at.clone(),
            "1000".parse().unwrap(),
            "1000".parse().unwrap(),
            vec![],
        )
        .map_err(|e| runtime_error(e.to_string()))
    }

    fn admit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> RuntimeResult<Admission> {
        let LiveInputState::Open(start) = &self.state else {
            panic!("admission requires a stored input start")
        };
        if !self.facts.is_empty() {
            return Err(runtime_error("FIXTURE_INTERRUPTED_BEFORE_SECOND_ADMISSION"));
        }
        let data: Value = serde_json::from_str(include_str!(
            "../../../../test-data/execution/domain-inputs.json"
        ))
        .unwrap();
        let mut request = data["request"].clone();
        request["account_id"] = data["fee_contract"]["binding"]["account_id"].clone();
        let order = &data["fee_contract"]["binding"]["order_id"]["value"];
        let command = BrokerCommand::decode(&json!({
            "schema_version": 1, "scope": self.scope.record(), "operation": "SUBMIT",
            "command_id": "submit", "order": order, "client": "runtime-CLIENT-000001", "request": request
        }))
        .unwrap();
        let request = command.submit_request().unwrap();
        assert_eq!(intent.instrument(), request.instrument_id());
        assert_eq!(intent.side(), *request.side());
        assert_eq!(
            intent.quantity(),
            request.quantity().as_ref().map(|quantity| quantity.value())
        );
        assert_eq!(
            intent.limit_price(),
            request.price().as_ref().map(|price| price.value())
        );
        let mut input = self.scope.record();
        let attributes = json!({
            "schema_version": 1, "cluster": "cluster", "revision": "revision",
            "input_id": start.source.input(), "time": i64::try_from(at.unix_nanos()).unwrap(),
            "runtime_sequence": 1,
            "trading_day": "2026-10-19", "day_index": 1, "source_ref": "market-input", "op": "ADMIT",
            "payload": {
                "schema_version": 1, "request": command.record()["request"],
                "fee_contract": data["fee_contract"], "fee_budget": "1.00",
                "market": {
                    "schema_version": 1, "verdict": "ACCEPT", "source_ref": "market-allow",
                    "request_digest": broker::digest(&command.record()["request"]),
                    "notional": data["fee_contract"]["funding"]["principal_reservation"],
                    "rounding": "HALF_EVEN"
                },
                "order": order,
                "collateral": {"schema_version":1,"kind":"NONE","instruction":null,"close_allocation":null}
            }
        });
        input
            .as_object_mut()
            .unwrap()
            .extend(attributes.as_object().unwrap().clone());
        let prepared = self.recovered()?.prepare(&input).map_err(runtime_error)?;
        let row = RuntimeRecord::decode(&json!({
            "schema_version": 1, "prepared": prepared.prepared().record(), "ready": true,
            "delivered": false
        }))?;
        self.facts.push(row);
        Ok(Admission {
            facts: vec![json!({"admission": command.record()})],
            command: Some(command),
        })
    }

    fn apply_venue(&mut self, fact: &Fact) -> RuntimeResult<()> {
        assert!(self.accepted.is_none());
        let row = fact.record();
        let mut input = self.facts[0].prepared().input().clone();
        assert_eq!(row["kind"], "ACCEPTED");
        assert_eq!(row["scope"], self.scope.record());
        assert_eq!(row["payload"]["order"], input["payload"]["order"]);
        input["op"] = json!("ACCEPT");
        input["input_id"] = json!(fact.identity());
        input["time"] = row["ts_event"].clone();
        input["runtime_sequence"] = row["source_sequence"].clone();
        input["source_ref"] = row["update_id"].clone();
        input["payload"] = json!({
            "schema_version":1,
            "order":row["payload"]["order"],
            "venue_order":row["payload"]["venue"]
        });
        let prepared = self.recovered()?.prepare(&input).map_err(runtime_error)?;
        self.facts.push(RuntimeRecord::decode(&json!({
            "schema_version":1, "prepared":prepared.prepared().record(), "ready":true, "delivered":false
        }))?);
        self.accepted = Some(fact.clone());
        Ok(())
    }
}

impl RuntimeReader for Owner {
    fn ready_intent(&self, command: &BrokerCommand) -> BrokerResult<ReadyIntent> {
        let failed = |e: RuntimeError| broker::Error::new(&e.to_string());
        self.recovered()
            .and_then(|facts| facts.ready_broker_intent(command, 0).map_err(runtime_error))
            .map_err(failed)
    }

    fn application_receipt(&self, fact: &Fact) -> BrokerResult<Option<broker::ApplicationReceipt>> {
        if self.accepted.as_ref() != Some(fact) {
            return Ok(None);
        }
        let recovered = self
            .recovered()
            .map_err(|error| broker::Error::new(&error.to_string()))?;
        let applied = recovered.records().last().unwrap().prepared();
        assert_eq!(applied.input()["input_id"], fact.identity());
        broker::ApplicationReceipt::new(
            fact,
            applied.id().into(),
            applied.payload_fingerprint().into(),
            broker::ApplicationStatus::Applied,
        )
        .map(Some)
    }

    fn order_view(&self, command: &BrokerCommand) -> BrokerResult<Option<broker::OrderView>> {
        let Some(fact) = self
            .accepted
            .as_ref()
            .filter(|fact| fact.order() == Some(command.order()))
        else {
            return Ok(None);
        };
        let recovered = self
            .recovered()
            .map_err(|error| broker::Error::new(&error.to_string()))?;
        let admission = recovered.records()[0].prepared().input();
        let applied = recovered.records()[1].prepared().input();
        assert_eq!(admission["payload"]["request"], command.record()["request"]);
        assert_eq!(applied["input_id"], fact.identity());
        broker::OrderView::decode(&json!({
            "scope": self.scope.record(), "order": command.order(), "client": command.client(),
            "request": admission["payload"]["request"], "venue": applied["payload"]["venue_order"],
            "filled": "0", "status": "ACCEPTED"
        }))
        .map(Some)
    }
}

impl DurableEconomicOwner for Owner {
    fn binding(&self) -> &TradingBinding {
        &self.binding
    }

    fn confirmed_fact_position(&self) -> RuntimeResult<RuntimeFactPosition> {
        self.recovered()?
            .confirmed_position()
            .map_err(runtime_error)
    }

    fn confirmed_recovery_facts(&self) -> RuntimeResult<RecoveryFacts> {
        self.eligibility_reads.set(self.eligibility_reads.get() + 1);
        self.recovered()
    }

    fn confirmed_admission_input(
        &self,
        transaction: &str,
        payload_fingerprint: &str,
    ) -> RuntimeResult<Option<LiveInputStart>> {
        let LiveInputState::Open(start) = &self.state else {
            return Ok(None);
        };
        Ok(self
            .facts
            .iter()
            .any(|row| {
                let prepared = row.prepared();
                prepared.id() == transaction
                    && prepared.payload_fingerprint() == payload_fingerprint
                    && prepared.input()["input_id"] == start.source.input()
            })
            .then(|| start.clone()))
    }

    fn matches_dispatch_cut(
        &self,
        expected: &RuntimeFactPosition,
        input: Option<&LiveInputStart>,
    ) -> RuntimeResult<bool> {
        let head = self
            .facts
            .last()
            .filter(|record| record.ready())
            .map(RuntimeRecord::prepared);
        let matches_input = input.is_none_or(|expected| {
            !self.marker_missing.get()
                && matches!(&self.state, LiveInputState::Open(actual) if actual == expected)
        });
        Ok(matches_input
            && expected.binding == self.binding.fingerprint()
            && expected.sequence == self.facts.len() as u64
            && expected.transaction.as_deref() == head.map(|record| record.id())
            && expected.payload_fingerprint.as_deref()
                == head.map(|record| record.payload_fingerprint()))
    }

    fn live_input_state(&self) -> RuntimeResult<LiveInputState> {
        if self.marker_missing.get() {
            return Ok(LiveInputState::Empty);
        }
        Ok(match &self.state {
            LiveInputState::Empty => LiveInputState::Empty,
            LiveInputState::Open(start) => LiveInputState::Open(start.clone()),
            LiveInputState::Sealed(seal) => LiveInputState::Sealed(seal.clone()),
        })
    }

    fn begin_live_input(&mut self, start: &LiveInputStart) -> RuntimeResult<()> {
        assert!(matches!(self.state, LiveInputState::Empty));
        self.state = LiveInputState::Open(start.clone());
        Ok(())
    }

    fn seal_live_input(&mut self, seal: &LiveInputSeal) -> RuntimeResult<()> {
        assert!(matches!(&self.state, LiveInputState::Open(start) if start == &seal.start));
        self.state = LiveInputState::Sealed(seal.clone());
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Authority {
    revoked: Rc<Cell<bool>>,
}

impl BrokerAuthority for Authority {
    fn with_read<T>(
        &mut self,
        scope: &Scope,
        request: &ReadRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        broker_stream_tests::ReadAuthority::default().with_read(scope, request, action)
    }

    fn with_read_transport<T>(
        &mut self,
        scope: &Scope,
        request: &ReadRequest,
        effect: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        broker_stream_tests::ReadAuthority::default()
            .with_read_transport(scope, request, effect, action)
    }

    fn with_synchronization<T>(
        &mut self,
        scope: &Scope,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        broker_stream_tests::ReadAuthority::default().with_synchronization(scope, action)
    }

    fn with_synchronization_transport<T>(
        &mut self,
        scope: &Scope,
        sub: &ActiveSubscription,
        effect: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        broker_stream_tests::ReadAuthority::default()
            .with_synchronization_transport(scope, sub, effect, action)
    }

    fn monotonic_ns(&self) -> Result<u64> {
        Ok(1)
    }
    fn with_current<T>(
        &mut self,
        scope: &Scope,
        command: &BrokerCommand,
        credential: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        assert_eq!(scope, command.scope());
        assert_eq!(credential, CREDENTIAL);
        if self.revoked.get() {
            return Err(failure("FIXTURE_AUTHORITY_REVOKED"));
        }
        action()
    }

    fn with_recovery<T>(
        &mut self,
        scope: &Scope,
        command: &BrokerCommand,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        assert_eq!(scope, command.scope());
        assert_eq!(command.id(), "submit");
        assert_eq!(command.client(), "runtime-CLIENT-000001");
        assert_eq!(command.operation(), Operation::Submit);
        action()
    }

    fn with_recovery_transport<T>(
        &mut self,
        scope: &Scope,
        command: &BrokerCommand,
        effect: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        assert_reconciliation_request(effect);
        self.with_recovery(scope, command, action)
    }
}

struct Clock;

impl IoClock for Clock {
    fn monotonic_ns(&self) -> u64 {
        1
    }

    fn received_at_ns(&self) -> i64 {
        30
    }

    fn until(&self, _: u64) -> impl Future<Output = ()> {
        pending()
    }
}

struct Driver {
    subscription: ActiveSubscription,
    revoked: Option<Rc<Cell<bool>>>,
    marker_missing: Option<Rc<Cell<bool>>>,
    raw: Vec<u8>,
    prepared: usize,
    signed: usize,
    sent: Vec<(HttpRequest, DispatchObservation)>,
    recovery_reads: usize,
    recovery_responses: VecDeque<&'static [u8]>,
}

fn assert_reconciliation_request(effect: &TransportRequest) {
    let TransportRequest::Http(request) = effect else {
        panic!("expected an HTTPS reconciliation request")
    };
    assert_eq!(request.route().purpose, RouteUse::BrokerReconcile);
    assert_eq!(request.route().key, "reconcile");
    assert_eq!(request.route().host, "fixture.invalid");
    assert_eq!(request.route().port, 443);
    assert_eq!(request.route().path, "/v1/reconcile/runtime-CLIENT-000001");
    assert!(request.route().credential.is_none());
    assert_eq!(request.method(), Method::Get);
    assert!(request.query().is_empty());
    assert!(request.body().is_empty());
}

impl TransportDriver for Driver {
    type Response = Ready<TransportResponse>;

    fn start_read(
        &mut self,
        request: &TransportRequest,
        _: u64,
        _: usize,
    ) -> Result<Self::Response> {
        assert_reconciliation_request(request);
        self.recovery_reads += 1;
        let outcome =
            self.recovery_responses
                .pop_front()
                .map_or(TransportResponse::Unavailable, |bytes| {
                    TransportResponse::Http(Response {
                        status: 200,
                        received_at_ns: 30,
                        retry_after_ms: None,
                        bytes: bytes.to_vec(),
                    })
                });
        Ok(ready(outcome))
    }

    fn release_stream(&mut self, _: u64) {}
}

impl BrokerSubscriptionTransport for Driver {
    fn with_active<T>(
        &mut self,
        _: &str,
        expected: &ActiveSubscription,
        action: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        assert_eq!(expected, &self.subscription);
        action(self)
    }
}

impl TradingTransport for Driver {
    type Prepared = HttpRequest;
    type Preparing = Ready<Result<HttpRequest>>;

    fn prepare_trade(
        &mut self,
        request: &HttpRequest,
        _: u64,
        _: usize,
    ) -> Result<Self::Preparing> {
        self.prepared += 1;
        if let Some(revoked) = &self.revoked {
            revoked.set(true);
        }
        if let Some(marker_missing) = &self.marker_missing {
            marker_missing.set(true);
        }
        Ok(ready(Ok(request.clone())))
    }

    fn handoff(
        &mut self,
        checked: CheckedTrade<'_>,
        prepared: HttpRequest,
        _: u64,
        _: usize,
    ) -> Result<Self::Response> {
        let request = checked.request();
        assert_eq!(request.route(), prepared.route());
        assert_eq!(request.method(), prepared.method());
        assert_eq!(request.query(), prepared.query());
        assert_eq!(request.body(), prepared.body());
        assert_eq!(checked.credential_version(), CREDENTIAL);
        self.signed += 1;
        self.sent
            .push((request.clone(), checked.original().clone()));
        Ok(ready(TransportResponse::Http(Response {
            status: 200,
            received_at_ns: 30,
            retry_after_ms: None,
            bytes: self.raw.clone(),
        })))
    }
}

struct Source {
    original: Vec<MarketBar>,
    queued: VecDeque<MarketBar>,
    rejected: Option<MarketSourcePosition>,
    resumed_after: Option<MarketSourcePosition>,
    pulls: usize,
}

impl Source {
    fn new(original: Vec<MarketBar>) -> Self {
        Self {
            queued: original.iter().cloned().collect(),
            original,
            rejected: None,
            resumed_after: None,
            pulls: 0,
        }
    }
}

impl TradingEventPort for Source {
    fn next_event(&mut self) -> RuntimeResult<Option<TradingEvent>> {
        self.pulls += 1;
        Ok(self.queued.pop_front().map(TradingEvent::Market))
    }

    fn verify_market_input(&self, bar: &MarketBar) -> RuntimeResult<()> {
        let position = bar.source_position();
        if self
            .rejected
            .as_ref()
            .is_some_and(|rejected| Some(rejected) == position)
        {
            return Err(runtime_error("FIXTURE_MARKET_EVIDENCE_UNAVAILABLE"));
        }
        let original = self
            .original
            .iter()
            .find(|original| original.source_position() == position)
            .ok_or_else(|| runtime_error("FIXTURE_MARKET_EVIDENCE_UNAVAILABLE"))?;
        assert_eq!(bar.timestamp(), original.timestamp());
        assert_eq!(bar.cohort(), original.cohort());
        Ok(())
    }

    fn resume_after(&mut self, position: &MarketSourcePosition) -> RuntimeResult<()> {
        let exact = self
            .original
            .iter()
            .position(|bar| bar.source_position() == Some(position))
            .ok_or_else(|| runtime_error("FIXTURE_MARKET_EVIDENCE_UNAVAILABLE"))?;
        self.resumed_after = Some(position.clone());
        self.queued = self.original.iter().skip(exact + 1).cloned().collect();
        Ok(())
    }
}

struct Strategy(usize);

impl StrategyPort for Strategy {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        _: &[NamedFactor],
        _: &ReadonlyAccountState,
    ) -> RuntimeResult<Vec<OrderIntent>> {
        let intent = OrderIntent::new(
            instrument.clone(),
            OnlyOrderSide::Buy,
            OnlyOrderType::Limit,
            "4".parse().unwrap(),
            Some("10.00".parse().unwrap()),
            OnlyTimeInForce::Day,
            "fixture",
        )
        .unwrap();
        Ok(vec![intent; self.0])
    }
}

fn installation(guest: &[u8], verifier: &[u8]) -> BrokerInstallation {
    scenario_installation(guest, verifier, false)
}

fn scenario_installation(guest: &[u8], verifier: &[u8], tracked: bool) -> BrokerInstallation {
    let route = |key: &str| Route {
        key: key.into(),
        host: "fixture.invalid".into(),
        port: 443,
        path: "/v1/order".into(),
        purpose: RouteUse::BrokerSubmit,
        protocol: RouteProtocol::Https {
            method: Method::Post,
            query_keys: Vec::new(),
        },
        credential: Some(CREDENTIAL.into()),
        authentication: AuthenticationFields::default(),
    };
    let mut capabilities = vec![wit::Capability::SubmitOrder, wit::Capability::LimitOrder];
    let mut routes = vec![
        route("submit"),
        route("different-submit"),
        Route {
            key: "reconcile".into(),
            host: "fixture.invalid".into(),
            port: 443,
            path: "/v1/reconcile/runtime-CLIENT-000001".into(),
            purpose: RouteUse::BrokerReconcile,
            protocol: RouteProtocol::Https {
                method: Method::Get,
                query_keys: vec![],
            },
            credential: None,
            authentication: AuthenticationFields::default(),
        },
    ];
    if tracked {
        routes.extend(broker_stream_tests::routes(true));
        capabilities.push(wit::Capability::PushOrderUpdates);
    }
    let requests = if tracked { 5 } else { 1 };
    BrokerInstallation {
        artifact_sha256: crate::sha256_hex(guest),
        verifier_sha256: Some(crate::sha256_hex(verifier)),
        declaration: wit::Declaration {
            plugin_id: "integration-broker".into(),
            version: "1".into(),
            implementation: "test-protocol".into(),
            capabilities,
        },
        configuration: wit::Configuration {
            scope: wit::Scope {
                engine: "engine".into(),
                runtime: "runtime".into(),
                gateway: "gateway".into(),
                account: "account".into(),
                generation: "a".repeat(64),
                runtime_kind: wit::RuntimeKind::Live,
            },
            environment: wit::Environment::SpotTestnet,
            venue_account: 7,
            currencies: vec![wit::Currency {
                code: "CNY".into(),
                precision: 2,
                kind: "FIAT".into(),
            }],
            recv_window_ms: 10,
            timeout_ms: 10,
            max_response_bytes: 512,
            max_requests: requests,
        },
        access: BrokerAccess::Trading,
        credential_version: Some(CREDENTIAL.into()),
        routes: Routes::new(routes).unwrap(),
        queue: TransportQueue::new(1, 1).unwrap(),
        io_budget: IoBudget {
            timeout_ns: 10,
            requests,
            request_bytes: 512,
            response_bytes: 512,
            output_bytes: 512,
            streams: u32::from(tracked),
        },
        component_handles: 16,
    }
}

fn binding(scope: &Scope) -> TradingBinding {
    let mut configuration = scope.record();
    configuration["schema_version"] = json!(1);
    configuration["currency"] =
        json!({"schema_version":1,"code":"CNY","precision":2,"currency_type":"FIAT"});
    configuration["initial_cash"] = json!("1000.00");
    configuration["capitals"] = json!({"cluster":"1000.00"});
    configuration["profiles"] = json!({"cluster":{
        "schema_version":1,"revision":"revision","instruments":["600000.XSHG"],"rules":[]
    }});
    configuration["instruments"] = json!([
        {"schema_version":1,"id":"600000.XSHG","price_precision":2,"quantity_precision":0,"multiplier":"1"}
    ]);
    TradingBinding::new(
        RunConfiguration::from_record(configuration).unwrap(),
        &"b".repeat(64),
    )
    .unwrap()
}

fn immediately<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("deterministic test transport unexpectedly waited"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Complete,
    RejectWire,
    RejectResponse,
    RevokeBeforeHandoff,
    LostInputMarker,
    UnreadableResultObservation,
    UnverifiedMarket,
    RestartWithSealedInput,
    RestartWithOpenInput,
    RestartBetweenIntents,
    RecoverDispatchedWithoutObservation,
    RecoverCorruptObservation,
    ResolveWithReceipt,
}

fn scenario(route: &str, body: &str, outcome: Outcome) {
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let tracked = outcome == Outcome::ResolveWithReceipt;
    let verifier = components::build_verifier(tracked);
    let broker = if tracked {
        components::tracked_order_broker
    } else {
        components::broker
    };
    let guest = broker(route, body);
    let session = manager
        .load_broker(
            &guest,
            Some(&verifier),
            scenario_installation(&guest, &verifier, tracked),
            None,
        )
        .unwrap();
    let scope = session.scope().clone();
    let authority = Authority::default();
    let revoked = authority.revoked.clone();
    let mut gateway = session
        .gateway(
            JournalFixture::default(),
            Observations::default(),
            authority,
            4,
        )
        .unwrap();

    // Set the readiness preconditions. Synchronization has its own acceptance cases.
    gateway.broker.set_connection(broker::Connection::Ready);
    gateway.broker.set_health(true, true, true);
    let subscription = ActiveSubscription {
        request: "test-protocol-read-stream".into(),
        subscription: 1,
        epoch: 2,
        evidence: Receipt {
            sequence: 1,
            sha256: "c".repeat(64),
        },
    };
    gateway.synchronized = Some(subscription.clone());

    let binding = binding(&scope);
    let marker_missing = Rc::new(Cell::new(false));
    let owner = Owner {
        scope,
        binding: binding.clone(),
        state: LiveInputState::Empty,
        facts: Vec::new(),
        accepted: None,
        eligibility_reads: Cell::new(0),
        marker_missing: marker_missing.clone(),
    };
    let instrument: OnlyInstrumentId = "600000.XSHG".parse().unwrap();
    let source_position = MarketSourcePosition::new("d".repeat(64), 1, "e".repeat(64)).unwrap();
    let at = OnlyTimestamp::from_unix_nanos(1.into());
    let bar = MarketBar::new(
        at.clone(),
        vec![(
            instrument.clone(),
            [("close".into(), Some("10".parse().unwrap()))].into(),
        )],
    )
    .unwrap()
    .with_source_position(source_position.clone());
    let next_position = MarketSourcePosition::new("d".repeat(64), 2, "f".repeat(64)).unwrap();
    let next_bar = || {
        MarketBar::new(
            OnlyTimestamp::from_unix_nanos(2.into()),
            vec![(
                instrument.clone(),
                [("close".into(), Some("11".parse().unwrap()))].into(),
            )],
        )
        .unwrap()
        .with_source_position(next_position.clone())
    };
    let core = OnlyAlphaRuntime::new().unwrap();
    let assemble = |owner, gateway, source| {
        core.live(
            &binding,
            vec![instrument.clone()],
            vec![NamedFactorExpr::compile("close", "$close").unwrap()],
            source,
            Strategy(if outcome == Outcome::RestartBetweenIntents {
                2
            } else {
                1
            }),
            LiveExecution::new(owner, gateway).unwrap(),
        )
        .unwrap()
    };
    let mut source = Source::new(vec![bar.clone()]);
    if outcome == Outcome::UnverifiedMarket {
        source = Source::new(vec![bar.clone(), next_bar()]);
        source.rejected = Some(source_position.clone());
    }
    let mut runtime = assemble(owner, gateway, source);
    if outcome == Outcome::UnverifiedMarket {
        let failure = runtime
            .run(|_, _| panic!("unverified A must not reach the consumer"))
            .unwrap_err();
        assert!(
            matches!(failure, onlyalpha_runtime::TradingRunError::Source(error)
                if error.to_string() == "FIXTURE_MARKET_EVIDENCE_UNAVAILABLE")
        );
        assert_eq!(runtime.source().pulls, 1);
        assert_eq!(
            runtime.source().queued.front().unwrap().source_position(),
            Some(&next_position)
        );
        assert!(matches!(
            runtime
                .run(|_, _| panic!("source verification failure must pause B"))
                .unwrap(),
            TradingRunState::RecoveryRequired
        ));
        assert_eq!(runtime.source().pulls, 1);
        assert_eq!(runtime.engine().events(), 0);
        let (_, gateway) = runtime.execution_mut().verified_gateway_parts();
        assert!(gateway.journal.0.is_empty());
        return;
    }
    let state = runtime
        .run(|_, _| panic!("uncompleted input must not be consumed"))
        .unwrap();
    let TradingRunState::DispatchPending(original) = state else {
        panic!("expected pending dispatch, got {state:?}")
    };
    assert_eq!(runtime.engine().events(), 0);
    assert_eq!(original.sequence(), 2);

    let mut driver = Driver {
        subscription,
        revoked: (outcome == Outcome::RevokeBeforeHandoff).then_some(revoked),
        marker_missing: (outcome == Outcome::LostInputMarker).then_some(marker_missing),
        raw: if outcome == Outcome::RejectResponse {
            b"accepted:runtime-CLIENT-000002".to_vec()
        } else {
            components::VENUE_RESPONSE.to_vec()
        },
        prepared: 0,
        signed: 0,
        sent: Vec::new(),
        recovery_reads: 0,
        recovery_responses: VecDeque::new(),
    };
    if matches!(
        outcome,
        Outcome::RecoverDispatchedWithoutObservation | Outcome::ResolveWithReceipt
    ) {
        let checkpoint = runtime
            .execution_mut()
            .verified_gateway_parts()
            .1
            .recovery_checkpoint()
            .unwrap();
        assert_eq!(checkpoint.journal_length, original.sequence());
        assert_eq!(checkpoint.observation_length, 0);
        assert_eq!(checkpoint.observation_sha256, "0".repeat(64));

        let (_, _, _, execution) = runtime.into_parts();
        let (owner, old_gateway) = execution.into_parts();
        let wrong_manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let wrong_guest = broker("different-submit", body);
        let wrong_session = wrong_manager
            .load_broker(
                &wrong_guest,
                Some(&verifier),
                scenario_installation(&wrong_guest, &verifier, tracked),
                None,
            )
            .unwrap();
        let mut wrong = wrong_session
            .gateway(
                JournalFixture(old_gateway.journal.0.clone()),
                Observations::default(),
                Authority::default(),
                4,
            )
            .unwrap();
        let wrong_checkpoint = wrong.recovery_checkpoint().unwrap();
        assert_ne!(checkpoint.binding, wrong_checkpoint.binding);
        assert_eq!(checkpoint.journal_sha256, wrong_checkpoint.journal_sha256);
        let error = immediately(wrong.reconcile(
            &owner,
            original.command(),
            &wrong_checkpoint,
            ReconciliationPhase::Discover,
            &mut driver,
            &Clock,
        ))
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("BROKER_EXTERNAL_BINDING_MISMATCH"),
            "{error}"
        );
        assert_eq!(driver.recovery_reads, 0);

        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let session = manager
            .load_broker(
                &guest,
                Some(&verifier),
                scenario_installation(&guest, &verifier, tracked),
                None,
            )
            .unwrap();
        let mut restored = session
            .gateway(
                old_gateway.journal,
                old_gateway.observations,
                Authority::default(),
                4,
            )
            .unwrap();
        assert_eq!(restored.recovery_checkpoint().unwrap(), checkpoint);
        if outcome == Outcome::ResolveWithReceipt {
            driver.recovery_responses.extend([
                components::FIRST_DISCOVERY,
                components::FOLLOWUP_DISCOVERY,
                components::FOLLOWUP_DISCOVERY,
            ]);
            let mut runtime = assemble(owner, restored, Source::new(vec![bar, next_bar()]));
            assert!(matches!(
                runtime
                    .run(|_, _| panic!("an open input must only apply recovery facts"))
                    .unwrap(),
                TradingRunState::RecoveryRequired
            ));
            let command = original.command();
            let (reader, gateway) = runtime.execution_mut().verified_gateway_parts();
            assert_eq!(
                immediately(gateway.reconcile(
                    &reader,
                    command,
                    &checkpoint,
                    ReconciliationPhase::Discover,
                    &mut driver,
                    &Clock
                ))
                .unwrap(),
                CommandState::Reconciling
            );
            let [fact] = gateway.pending_facts().unwrap() else {
                panic!("the first discovery must publish its verified venue acceptance")
            };
            let fact = fact.clone();
            let prefix = gateway.recovery_checkpoint().unwrap();
            let error = immediately(gateway.reconcile(
                &reader,
                command,
                &prefix,
                ReconciliationPhase::Resolve,
                &mut driver,
                &Clock,
            ))
            .unwrap_err();
            assert!(
                error.to_string().contains("BROKER_APPLICATION_NOT_READY"),
                "{error}"
            );
            assert_eq!(
                gateway.broker.command_state(command.id()),
                Some(CommandState::Reconciling)
            );
            assert_eq!(gateway.journal.0.len(), 3);

            runtime.observe_recovery(fact.clone()).unwrap();
            let owner = runtime.execution().owner();
            assert_eq!(owner.confirmed_fact_position().unwrap().sequence, 2);
            assert!(
                owner
                    .application_receipt(&fact)
                    .unwrap()
                    .unwrap()
                    .matches(&fact)
            );
            let (reader, gateway) = runtime.execution_mut().verified_gateway_parts();
            assert_eq!(gateway.journal.0.len(), 4);
            let prefix = gateway.recovery_checkpoint().unwrap();
            assert_eq!(
                immediately(gateway.reconcile(
                    &reader,
                    command,
                    &prefix,
                    ReconciliationPhase::Resolve,
                    &mut driver,
                    &Clock
                ))
                .unwrap(),
                CommandState::Resolved
            );
            let records: Vec<_> = gateway
                .journal
                .0
                .iter()
                .map(broker::Record::record)
                .collect();
            assert_eq!(records[4]["event"]["kind"], "RESOLVE");
            assert_eq!(records[4]["event"]["observations"]["receipts"][0][0], 3);
            assert!(gateway.pending_facts().unwrap().is_empty());
            broker_stream_tests::synchronize_recovered_order(gateway, &reader, &fact);
            assert_eq!(driver.recovery_reads, 3);
            assert_eq!(driver.signed, 0);
            assert!(driver.sent.is_empty());
            assert_eq!(runtime.source().pulls, 0);
            return;
        }
        let error = immediately(restored.reconcile(
            &owner,
            original.command(),
            &checkpoint,
            ReconciliationPhase::Discover,
            &mut driver,
            &Clock,
        ))
        .unwrap_err();
        assert!(
            error.to_string().contains("WASM_BROKER_RECOVERY_STOPPED"),
            "{error}"
        );
        assert_eq!(driver.recovery_reads, 1);
        assert_eq!(driver.prepared, 0);
        assert_eq!(driver.signed, 0);
        assert!(driver.sent.is_empty());
        assert_eq!(restored.recovery_checkpoint().unwrap(), checkpoint);
        assert!(matches!(
            restored.broker.command_state(original.command().id()),
            Some(CommandState::Unknown)
        ));
        return;
    }
    let (owner, gateway) = runtime.execution_mut().verified_gateway_parts();
    assert_eq!(gateway.journal.0[1].record(), original.record());
    let completed = immediately(gateway.drive_pending(&owner, &mut driver, &Clock));

    if matches!(
        outcome,
        Outcome::RejectWire
            | Outcome::RejectResponse
            | Outcome::RevokeBeforeHandoff
            | Outcome::LostInputMarker
    ) {
        let error = completed.unwrap_err().to_string();
        match outcome {
            Outcome::RejectWire => {
                assert!(error.contains("request semantics mismatch"), "{error}");
                assert_eq!(driver.prepared, 0);
            }
            Outcome::RejectResponse => {
                assert!(error.contains("WASM_BROKER_RESULT_RELATION"), "{error}");
                assert_eq!(driver.signed, 1);
                assert_eq!(gateway.observations.rows.len(), 1);
            }
            Outcome::RevokeBeforeHandoff => {
                assert!(error.contains("FIXTURE_AUTHORITY_REVOKED"), "{error}");
                assert_eq!(driver.prepared, 1);
            }
            Outcome::LostInputMarker => {
                assert!(
                    error.contains("TRADING_INPUT_START_NOT_OBSERVABLE"),
                    "{error}"
                );
                assert_eq!(driver.prepared, 1);
            }
            _ => unreachable!(),
        }
        if outcome != Outcome::RejectResponse {
            assert_eq!(driver.signed, 0);
            assert!(driver.sent.is_empty());
            assert!(gateway.observations.rows.is_empty());
        }
        assert_eq!(gateway.journal.0.len(), 2);
        assert_eq!(
            gateway.broker.command_state(original.command().id()),
            Some(CommandState::Unknown)
        );
        let failure = runtime
            .run(|_, _| panic!("unknown dispatch must not consume the market input"))
            .unwrap_err();
        assert!(
            format!("{failure:?}").contains("TRADING_SUBMISSION_RECOVERY_REQUIRED"),
            "{failure:?}"
        );
        assert!(matches!(
            runtime
                .run(|_, _| panic!("recovering Runtime must keep the source paused"))
                .unwrap(),
            TradingRunState::RecoveryRequired
        ));
        return;
    }

    assert_eq!(completed.unwrap(), CommandState::Known);
    assert_eq!(driver.prepared, 1);
    assert_eq!(driver.signed, 1);
    let [(request, handed_off)] = driver.sent.as_slice() else {
        panic!("expected one handoff")
    };
    assert_eq!(request.route().key, "submit");
    assert_eq!(request.body(), body.as_bytes());
    assert_eq!(handed_off.record(), original.record());
    let [observation] = gateway.observations.rows.as_slice() else {
        panic!("expected one observation")
    };
    assert_eq!(
        observation.operation.as_ref().unwrap().record(),
        original.record()
    );
    assert_eq!(observation.journal.sequence(), original.sequence());
    assert_eq!(observation.id, 23);
    let evidence = gateway
        .broker
        .external_result_evidence(&gateway.journal, &original)
        .unwrap();
    assert_eq!(evidence.sequence(), observation.receipt.sequence);
    assert_eq!(evidence.sha256(), observation.receipt.sha256);

    if outcome == Outcome::RecoverCorruptObservation {
        let checkpoint = gateway.recovery_checkpoint().unwrap();
        gateway.observations.rows[0].previous = "a".repeat(64);
        let (_, _, _, execution) = runtime.into_parts();
        let (owner, old_gateway) = execution.into_parts();
        drop(manager);
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let session = manager
            .load_broker(
                &guest,
                Some(&verifier),
                installation(&guest, &verifier),
                None,
            )
            .unwrap();
        let mut restored = session
            .gateway(
                old_gateway.journal,
                old_gateway.observations,
                Authority::default(),
                4,
            )
            .unwrap();
        let error = immediately(restored.reconcile(
            &owner,
            original.command(),
            &checkpoint,
            ReconciliationPhase::Discover,
            &mut driver,
            &Clock,
        ))
        .unwrap_err();
        assert!(
            error.to_string().contains("WASM_BROKER_OBSERVATION_PREFIX"),
            "{error}"
        );
        assert_eq!(driver.recovery_reads, 0);
        assert_eq!(driver.signed, 1);
        assert_eq!(driver.sent.len(), 1);
        assert_eq!(restored.journal.0.len(), 3);
        return;
    }

    if outcome == Outcome::UnreadableResultObservation {
        assert_eq!(gateway.journal.0.len(), 3);
        gateway.observations.unreadable = true;
        let failure = runtime
            .run(|_, _| panic!("RESULT alone must not complete the original input"))
            .unwrap_err();
        assert!(
            matches!(failure, onlyalpha_runtime::TradingRunError::Processing { error, .. }
                if error.to_string().contains("FIXTURE_OBSERVATION_UNREADABLE"))
        );
        assert!(matches!(
            runtime
                .run(|_, _| panic!("unreadable observation must keep Runtime paused"))
                .unwrap(),
            TradingRunState::RecoveryRequired
        ));
        assert_eq!(runtime.engine().events(), 0);
        assert_eq!(runtime.source().pulls, 1);
        assert!(matches!(
            runtime.execution().owner().live_input_state().unwrap(),
            LiveInputState::Open(start) if start.source == source_position
        ));
        return;
    }

    let restore = |execution, source| {
        let (owner, gateway): (
            _,
            WasmBrokerGateway<JournalFixture, Observations, Authority>,
        ) = LiveExecution::into_parts(execution);
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let session = manager
            .load_broker(
                &guest,
                Some(&verifier),
                installation(&guest, &verifier),
                None,
            )
            .unwrap();
        let gateway = session
            .gateway(gateway.journal, gateway.observations, gateway.authority, 4)
            .unwrap();
        assemble(owner, gateway, source)
    };
    if outcome == Outcome::RestartWithOpenInput {
        let (_, _, _, execution) = runtime.into_parts();
        let mut restored = restore(execution, Source::new(vec![bar, next_bar()]));
        assert!(matches!(
            restored
                .run(|_, _| panic!("an open input cannot be consumed across restart"))
                .unwrap(),
            TradingRunState::RecoveryRequired
        ));
        assert_eq!(restored.source().pulls, 0);
        assert!(restored.source().resumed_after.is_none());
        return;
    }

    if outcome == Outcome::RestartBetweenIntents {
        let failure = runtime
            .run(|_, _| panic!("partial bar must stay unconsumed"))
            .unwrap_err();
        assert!(
            failure
                .to_string()
                .contains("FIXTURE_INTERRUPTED_BEFORE_SECOND_ADMISSION")
        );
        assert_eq!(runtime.engine().events(), 0);
        assert_eq!(runtime.execution().owner().facts.len(), 1);
        let (_, _, _, execution) = runtime.into_parts();
        let mut restored = restore(execution, Source::new(vec![bar, next_bar()]));
        assert!(matches!(
            restored
                .run(|_, _| panic!("restart cannot release a partial bar"))
                .unwrap(),
            TradingRunState::RecoveryRequired
        ));
        assert_eq!(restored.source().pulls, 0);
        assert_eq!(restored.execution().owner().facts.len(), 1);
        let (_, gateway) = restored.execution_mut().verified_gateway_parts();
        assert_eq!(gateway.journal.0.len(), 3);
        assert!(gateway.pending.is_none());
        assert_eq!(driver.signed, 1);
        return;
    }

    let mut consumed = 0;
    assert!(matches!(
        runtime
            .run(|event, result| {
                let (TradingEvent::Market(market), EventOutcome::Market(result)) = (event, result)
                else {
                    panic!("expected original market input")
                };
                assert_eq!(market.source_position(), Some(&source_position));
                assert_eq!(result.timestamp(), &at);
                assert_eq!(result.intents().len(), 1);
                assert_eq!(
                    result.facts(),
                    [json!({"admission": original.command().record()})]
                );
                consumed += 1;
                Ok(())
            })
            .unwrap(),
        TradingRunState::Drained
    ));
    assert_eq!(consumed, 1);
    assert_eq!(runtime.engine().events(), 1);
    assert_eq!(runtime.execution().owner().eligibility_reads.get(), 1);
    let LiveInputState::Sealed(seal) = runtime.execution().owner().live_input_state().unwrap()
    else {
        panic!("expected the original input to be sealed")
    };
    assert_eq!(seal.start.source, source_position);
    assert_eq!(seal.broker_prefix.sequence(), 3);
    if outcome == Outcome::RestartWithSealedInput {
        let (_, _, _, execution) = runtime.into_parts();
        let mut restored = restore(execution, Source::new(vec![bar]));
        assert_eq!(
            restored.source().resumed_after.as_ref(),
            Some(&source_position)
        );
        assert_eq!(restored.engine().events(), 1);
        assert_eq!(restored.engine().timestamp(), Some(&at));
        assert!(matches!(
            restored
                .run(|_, _| panic!("sealed input must never be consumed twice"))
                .unwrap(),
            TradingRunState::Drained
        ));
        assert_eq!(restored.source().pulls, 1);
    }
}

#[test]
fn manager_guest_verifier_journal_and_runtime_share_one_dispatch() {
    scenario("submit", components::PUBLIC_BODY, Outcome::Complete);
}

#[test]
fn independently_rejects_same_length_wire_changes_and_wrong_route_before_signing() {
    for (original, wrong) in [
        ("account=7", "account=8"),
        (
            "client=runtime-CLIENT-000001",
            "client=runtime-CLIENT-000002",
        ),
        ("600000.XSHG", "600001.XSHG"),
        ("side=BUY", "side=buy"),
        ("quantity=4", "quantity=5"),
        ("type=LIMIT", "type=MARKT"),
        ("price=10.00", "price=11.00"),
        ("tif=DAY", "tif=IOC"),
    ] {
        scenario(
            "submit",
            &components::PUBLIC_BODY.replace(original, wrong),
            Outcome::RejectWire,
        );
    }
    scenario(
        "different-submit",
        components::PUBLIC_BODY,
        Outcome::RejectWire,
    );
}

#[test]
fn response_for_another_client_cannot_complete_the_original_dispatch() {
    scenario("submit", components::PUBLIC_BODY, Outcome::RejectResponse);
}

#[test]
fn revocation_after_wire_verification_prevents_handoff() {
    scenario(
        "submit",
        components::PUBLIC_BODY,
        Outcome::RevokeBeforeHandoff,
    );
}

#[test]
fn unobservable_input_marker_cannot_authorize_a_verified_request() {
    scenario("submit", components::PUBLIC_BODY, Outcome::LostInputMarker);
}

#[test]
fn unreadable_observation_blocks_result_consumption() {
    scenario(
        "submit",
        components::PUBLIC_BODY,
        Outcome::UnreadableResultObservation,
    );
}

#[test]
fn source_verification_failure_pauses_the_next_ordered_market_input() {
    scenario("submit", components::PUBLIC_BODY, Outcome::UnverifiedMarket);
}

#[test]
fn live_restart_resumes_after_the_exact_sealed_input() {
    scenario(
        "submit",
        components::PUBLIC_BODY,
        Outcome::RestartWithSealedInput,
    );
}

#[test]
fn live_restart_with_a_result_and_an_open_input_never_replays_the_input() {
    scenario(
        "submit",
        components::PUBLIC_BODY,
        Outcome::RestartWithOpenInput,
    );
}

#[test]
fn live_restart_between_two_intents_never_reads_or_admits_the_second() {
    scenario(
        "submit",
        components::PUBLIC_BODY,
        Outcome::RestartBetweenIntents,
    );
}

#[test]
fn reconciliation_restores_original_dispatched_empty_prefix_without_sending_again() {
    scenario(
        "submit",
        components::PUBLIC_BODY,
        Outcome::RecoverDispatchedWithoutObservation,
    );
}

#[test]
fn reconciliation_rejects_a_corrupt_observation_chain_before_transport() {
    scenario(
        "submit",
        components::PUBLIC_BODY,
        Outcome::RecoverCorruptObservation,
    );
}

#[test]
fn resolution_requires_the_original_runtime_application_before_converging() {
    scenario(
        "submit",
        components::PUBLIC_BODY,
        Outcome::ResolveWithReceipt,
    );
}
