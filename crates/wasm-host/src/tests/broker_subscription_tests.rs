//! Live subscription and synchronization through the generated Broker guest.
use super::*;
use components::{
    ACCOUNT, ACCOUNT_PATH, ACCOUNT_ROUTE, ACK, ORDERS, ORDERS_PATH, ORDERS_ROUTE, PollBehavior,
    TOPIC, UPDATE,
};

const HANDLE: u64 = 72;
const ROUTE: &str = "events";

fn assert_read_effect(request: &TransportRequest) {
    match request {
        TransportRequest::Open { route, subscribe } => {
            assert_eq!(route.purpose, RouteUse::BrokerRead);
            assert_eq!(route.key, ROUTE);
            assert_eq!(route.host, "fixture.invalid");
            assert_eq!(route.port, 443);
            assert_eq!(route.path, "/v1/events");
            assert_eq!(subscribe, TOPIC);
        }
        TransportRequest::Receive { stream } => assert_eq!(*stream, HANDLE),
        _ => panic!("unexpected stream transport request"),
    }
}

#[derive(Default)]
pub(super) struct ReadAuthority {
    deny_poll: bool,
    deny_sync: bool,
    trading: Option<Authority>,
}

fn assert_synchronization_request(effect: &TransportRequest) {
    let TransportRequest::Http(request) = effect else {
        panic!("synchronization needs a read-only HTTP request")
    };
    assert_eq!(request.route().purpose, RouteUse::BrokerReconcile);
    assert_eq!(request.route().host, "fixture.invalid");
    assert_eq!(request.route().port, 443);
    assert!(components::TRACKED_READS.iter().any(|(route, path, _)| {
        request.route().key == *route && request.route().path == *path
    }));
    assert_eq!(request.method(), Method::Get);
    assert!(request.query().is_empty());
    assert!(request.body().is_empty());
}

impl BrokerAuthority for ReadAuthority {
    fn monotonic_ns(&self) -> Result<u64> {
        Ok(Clock.monotonic_ns())
    }

    fn with_current<T>(
        &mut self,
        scope: &Scope,
        command: &BrokerCommand,
        credential: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.trading
            .as_mut()
            .ok_or_else(|| failure("FIXTURE_SIGNING_DENIED"))?
            .with_current(scope, command, credential, action)
    }

    fn with_read<T>(
        &mut self,
        scope: &Scope,
        input: &ReadRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        assert_eq!(scope.record()["account"], "account");
        assert!(matches!(input, ReadRequest::Subscribe | ReadRequest::Poll));
        if self.deny_poll && *input == ReadRequest::Poll {
            return Err(failure("FIXTURE_POLL_DENIED"));
        }
        action()
    }

    fn with_read_transport<T>(
        &mut self,
        scope: &Scope,
        input: &ReadRequest,
        request: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        assert_read_effect(request);
        if matches!(request, TransportRequest::Open { .. }) {
            assert_eq!(*input, ReadRequest::Subscribe);
        }
        self.with_read(scope, input, action)
    }

    fn with_synchronization<T>(
        &mut self,
        scope: &Scope,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        assert_eq!(scope.record()["account"], "account");
        if self.deny_sync {
            return Err(failure("FIXTURE_SYNC_DENIED"));
        }
        action()
    }

    fn with_synchronization_transport<T>(
        &mut self,
        scope: &Scope,
        subscription: &ActiveSubscription,
        effect: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        assert_eq!(subscription.subscription, HANDLE);
        assert_eq!(subscription.epoch, subscription.evidence.sequence);
        assert_synchronization_request(effect);
        self.with_synchronization(scope, action)
    }
}

#[derive(Default)]
struct StreamDriver {
    active: Option<(String, ActiveSubscription)>,
    replies: VecDeque<TransportResponse>,
    opens: usize,
    reads: usize,
    http: usize,
    released: usize,
    receive_ready: Option<Rc<Cell<bool>>>,
}

impl TransportDriver for StreamDriver {
    type Response = std::pin::Pin<Box<dyn Future<Output = TransportResponse>>>;

    fn start_read(
        &mut self,
        request: &TransportRequest,
        _: u64,
        _: usize,
    ) -> Result<Self::Response> {
        if matches!(request, TransportRequest::Http(_)) {
            assert_synchronization_request(request);
            self.http += 1;
            return Ok(Box::pin(ready(
                self.replies
                    .pop_front()
                    .expect("unexpected extra HTTP request"),
            )));
        }
        assert_read_effect(request);
        let reply = match request {
            TransportRequest::Open { .. } => {
                self.opens += 1;
                TransportResponse::Opened(HANDLE)
            }
            TransportRequest::Receive { .. } => {
                self.reads += 1;
                let reply = self
                    .replies
                    .pop_front()
                    .expect("unexpected extra stream read");
                if let Some(release) = self.receive_ready.take() {
                    return Ok(Box::pin(async move {
                        std::future::poll_fn(|_| {
                            if release.get() {
                                Poll::Ready(())
                            } else {
                                Poll::Pending
                            }
                        })
                        .await;
                        reply
                    }));
                }
                reply
            }
            _ => unreachable!(),
        };
        Ok(Box::pin(ready(reply)))
    }

    fn release_stream(&mut self, handle: u64) {
        assert_eq!(handle, HANDLE);
        self.released += 1;
    }
}

impl BrokerSubscriptionTransport for StreamDriver {
    fn with_active<T>(
        &mut self,
        binding: &str,
        expected: &ActiveSubscription,
        action: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        if !self
            .active
            .as_ref()
            .is_some_and(|(id, sub)| id == binding && sub == expected)
        {
            return Err(failure("FIXTURE_STREAM_EPOCH"));
        }
        action(self)
    }

    fn attach(&mut self, _: &ActiveSubscription) -> Result<StreamAttachment> {
        Ok(StreamAttachment {
            guest_id: 0,
            handle: HANDLE,
            route: ROUTE.into(),
        })
    }

    fn subscription_candidate(
        &mut self,
        _: &str,
        handle: u64,
        guest: u32,
        request: &str,
        receipt: &Receipt,
        frame: &crate::io::StreamFrame,
    ) -> Result<ActiveSubscription> {
        assert_eq!(handle, HANDLE);
        assert_eq!(guest, 0);
        assert_eq!(frame.bytes, ACK);
        Ok(ActiveSubscription {
            request: request.into(),
            subscription: HANDLE,
            epoch: receipt.sequence,
            evidence: receipt.clone(),
        })
    }

    fn retain_subscription(
        &mut self,
        binding: &str,
        handle: u64,
        guest: u32,
        subscription: &ActiveSubscription,
    ) -> Result<()> {
        assert_eq!(handle, HANDLE);
        assert_eq!(guest, 0);
        self.active = Some((binding.into(), subscription.clone()));
        Ok(())
    }
}

fn frame(bytes: &[u8]) -> TransportResponse {
    TransportResponse::Message(crate::io::StreamFrame {
        kind: crate::io::FrameKind::Text,
        received_at_ns: 20,
        bytes: bytes.to_vec(),
    })
}

pub(super) fn routes(tracked: bool) -> Vec<Route> {
    let http = |key: &str, path: &str| Route {
        key: key.into(),
        host: "fixture.invalid".into(),
        port: 443,
        path: path.into(),
        purpose: RouteUse::BrokerReconcile,
        protocol: RouteProtocol::Https {
            method: Method::Get,
            query_keys: vec![],
        },
        credential: None,
        authentication: AuthenticationFields::default(),
    };
    let mut routes = vec![
        Route {
            key: ROUTE.into(),
            host: "fixture.invalid".into(),
            port: 443,
            path: "/v1/events".into(),
            purpose: RouteUse::BrokerRead,
            protocol: RouteProtocol::Wss {
                subscribe: TOPIC.to_vec(),
                control: None,
            },
            credential: None,
            authentication: AuthenticationFields::default(),
        },
        http(ACCOUNT_ROUTE, ACCOUNT_PATH),
        http(ORDERS_ROUTE, ORDERS_PATH),
    ];
    if tracked {
        for (key, path, _) in components::TRACKED_READS {
            if !routes.iter().any(|route| route.key == *key) {
                routes.push(http(key, path));
            }
        }
    }
    routes
}

fn boot(behavior: PollBehavior) -> WasmBrokerGateway<JournalFixture, Observations, ReadAuthority> {
    let guest = components::subscription_broker(behavior);
    let verifier = components::verifier();
    let mut installation = installation(&guest, &verifier);
    installation
        .declaration
        .capabilities
        .push(wit::Capability::PushOrderUpdates);
    installation.configuration.max_requests = 4;
    installation.io_budget.requests = 4;
    installation.io_budget.streams = 1;
    installation.routes = Routes::new(routes(false)).unwrap();
    WasmPluginManager::new(ResourceBudget::default())
        .unwrap()
        .load_broker(&guest, Some(&verifier), installation, None)
        .unwrap()
        .gateway(
            JournalFixture::default(),
            Observations::default(),
            ReadAuthority::default(),
            4,
        )
        .unwrap()
}

#[test]
fn poll_requires_a_real_frame_even_if_guest_claims_finished() {
    let mut gateway = boot(PollBehavior::FinishWithoutReading);
    let mut driver = StreamDriver::default();
    driver.replies.push_back(frame(ACK));
    let subscription = immediately(gateway.subscribe(&mut driver, &Clock)).unwrap();
    let error =
        immediately(gateway.poll_subscription(&subscription, &mut driver, &Clock)).unwrap_err();
    assert!(
        error.to_string().contains("WASM_BROKER_INGRESS_RECEIPT"),
        "{error}"
    );
    assert_eq!(driver.reads, 1);
    assert_eq!(gateway.observations.rows.len(), 1);
}

#[test]
fn frame_is_recorded_but_eof_closes_current_epoch_and_old_epoch_cannot_read() {
    let mut gateway = boot(PollBehavior::Receive);
    let mut driver = StreamDriver::default();
    driver.replies.extend([
        frame(ACK),
        frame(UPDATE),
        TransportResponse::Ended,
        frame(ACK),
    ]);
    let subscription = immediately(gateway.subscribe(&mut driver, &Clock)).unwrap();
    assert_eq!(driver.opens, 1);
    assert_eq!(
        immediately(gateway.poll_subscription(&subscription, &mut driver, &Clock)).unwrap(),
        0
    );
    assert_eq!(gateway.observations.rows.len(), 2);
    assert!(
        matches!(&gateway.observations.rows[1].body, BrokerObservationBody::Frame {
        subscription: active, frame,
    } if active == &subscription && frame.bytes == UPDATE)
    );
    let error =
        immediately(gateway.poll_subscription(&subscription, &mut driver, &Clock)).unwrap_err();
    assert!(
        error.to_string().contains("WASM_BROKER_SUBSCRIPTION_ENDED"),
        "{error}"
    );
    assert_eq!(driver.released, 0, "polling only borrows the stream");
    assert_eq!(gateway.observations.rows.len(), 2);
    let renewed = immediately(gateway.subscribe(&mut driver, &Clock)).unwrap();
    assert!(renewed.epoch > subscription.epoch);
    assert!(immediately(gateway.poll_subscription(&subscription, &mut driver, &Clock)).is_err());
    assert_eq!(driver.reads, 4);
    assert_eq!(driver.opens, 2);
}

fn response(bytes: &[u8]) -> TransportResponse {
    TransportResponse::Http(Response {
        status: 200,
        received_at_ns: 30,
        retry_after_ms: None,
        bytes: bytes.to_vec(),
    })
}

type SubscriptionGateway = WasmBrokerGateway<JournalFixture, Observations, ReadAuthority>;

fn subscription_owner(gateway: &SubscriptionGateway) -> Owner {
    let scope = gateway.session.scope().clone();
    Owner {
        binding: binding(&scope),
        scope,
        state: LiveInputState::Empty,
        facts: Vec::new(),
        accepted: None,
        eligibility_reads: Cell::new(0),
        marker_missing: Rc::new(Cell::new(false)),
    }
}

fn synchronize_active(
    gateway: &mut SubscriptionGateway,
    owner: &Owner,
    subscription: &ActiveSubscription,
    driver: &mut StreamDriver,
) {
    driver.replies.extend([response(ACCOUNT), response(ORDERS)]);
    immediately(gateway.synchronize(owner, subscription.clone(), driver, &Clock)).unwrap();
    assert!(gateway.broker.ready());
    assert_eq!(gateway.synchronized.as_ref(), Some(subscription));
}

fn assert_new_submit_blocked(gateway: &mut SubscriptionGateway, owner: &Owner) {
    let data: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/domain-inputs.json"
    ))
    .unwrap();
    let mut request = data["request"].clone();
    request["account_id"] = data["fee_contract"]["binding"]["account_id"].clone();
    let command = BrokerCommand::decode(&json!({
        "schema_version": 1, "scope": owner.scope.record(), "operation": "SUBMIT",
        "command_id": "submit", "order": data["fee_contract"]["binding"]["order_id"]["value"],
        "client": "runtime-CLIENT-000001", "request": request,
    }))
    .unwrap();
    gateway.authority.trading = Some(Authority::default());
    let error = gateway
        .dispatch_authorized(owner, &command)
        .err()
        .expect("new submit blocked");
    assert!(error.to_string().contains("BROKER_NOT_READY"), "{error}");
    assert!(gateway.pending.is_none());
    assert!(gateway.journal.0.is_empty());
}

#[test]
fn dropping_an_authorized_poll_invalidates_the_epoch_and_requires_new_convergence() {
    let mut gateway = boot(PollBehavior::Receive);
    let owner = subscription_owner(&gateway);
    let mut driver = StreamDriver::default();
    driver.replies.push_back(frame(ACK));
    let original = immediately(gateway.subscribe(&mut driver, &Clock)).unwrap();
    synchronize_active(&mut gateway, &owner, &original, &mut driver);

    gateway.authority.deny_poll = true;
    let denied =
        immediately(gateway.poll_subscription(&original, &mut driver, &Clock)).unwrap_err();
    assert!(
        denied.to_string().contains("FIXTURE_POLL_DENIED"),
        "{denied}"
    );
    assert_eq!(gateway.synchronized.as_ref(), Some(&original));
    assert!(gateway.broker.ready());
    gateway.authority.deny_poll = false;
    driver.replies.push_back(frame(UPDATE));
    assert_eq!(
        immediately(gateway.poll_subscription(&original, &mut driver, &Clock)).unwrap(),
        0
    );
    assert!(gateway.broker.ready());
    let prefix = gateway.recovery_checkpoint().unwrap();
    assert_eq!(prefix.observation_length, 4);

    let release = Rc::new(Cell::new(false));
    driver.receive_ready = Some(Rc::clone(&release));
    driver.replies.push_back(frame(UPDATE));
    {
        let mut poll = pin!(gateway.poll_subscription(&original, &mut driver, &Clock));
        assert!(
            poll.as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert_eq!(driver.reads, 3);
    assert!(driver.replies.is_empty());
    assert_eq!(Rc::strong_count(&release), 1);
    release.set(true);
    assert_eq!(gateway.recovery_checkpoint().unwrap(), prefix);
    assert!(gateway.subscribed.is_none());
    assert!(gateway.synchronized.is_none());
    assert!(!gateway.broker.ready());
    assert_new_submit_blocked(&mut gateway, &owner);

    assert!(immediately(gateway.poll_subscription(&original, &mut driver, &Clock)).is_err());
    assert!(
        immediately(gateway.synchronize(&owner, original.clone(), &mut driver, &Clock)).is_err()
    );
    assert_eq!(driver.reads, 3);
    driver.replies.push_back(frame(ACK));
    let renewed = immediately(gateway.subscribe(&mut driver, &Clock)).unwrap();
    assert_eq!(renewed.subscription, original.subscription);
    assert!(renewed.epoch > original.epoch);
    assert_new_submit_blocked(&mut gateway, &owner);
    synchronize_active(&mut gateway, &owner, &renewed, &mut driver);
}

#[test]
fn authorized_resynchronization_withdraws_ready_before_reading_durable_or_active_evidence() {
    let mut gateway = boot(PollBehavior::Receive);
    let owner = subscription_owner(&gateway);
    let mut driver = StreamDriver::default();
    driver.replies.push_back(frame(ACK));
    let current = immediately(gateway.subscribe(&mut driver, &Clock)).unwrap();
    synchronize_active(&mut gateway, &owner, &current, &mut driver);
    let prefix = gateway.recovery_checkpoint().unwrap();

    gateway.observations.unreadable = true;
    gateway.authority.deny_sync = true;
    let denied =
        immediately(gateway.synchronize(&owner, current.clone(), &mut driver, &Clock)).unwrap_err();
    assert!(
        denied.to_string().contains("FIXTURE_SYNC_DENIED"),
        "{denied}"
    );
    gateway.authority.deny_sync = false;
    let mut stale = current.clone();
    stale.epoch += 1;
    let rejected =
        immediately(gateway.synchronize(&owner, stale, &mut driver, &Clock)).unwrap_err();
    assert!(
        rejected
            .to_string()
            .contains("WASM_BROKER_SUBSCRIPTION_RELATION"),
        "{rejected}"
    );
    assert!(gateway.broker.ready());
    assert_eq!(gateway.synchronized.as_ref(), Some(&current));

    let failed =
        immediately(gateway.synchronize(&owner, current.clone(), &mut driver, &Clock)).unwrap_err();
    assert!(
        failed
            .to_string()
            .contains("FIXTURE_OBSERVATION_UNREADABLE"),
        "{failed}"
    );
    assert!(!gateway.broker.ready());
    assert!(gateway.synchronized.is_none());
    assert_new_submit_blocked(&mut gateway, &owner);
    assert_eq!(driver.http, 2);
    gateway.observations.unreadable = false;
    assert_eq!(gateway.recovery_checkpoint().unwrap(), prefix);
    synchronize_active(&mut gateway, &owner, &current, &mut driver);

    driver.active = None;
    let inactive =
        immediately(gateway.synchronize(&owner, current, &mut driver, &Clock)).unwrap_err();
    assert!(
        inactive.to_string().contains("FIXTURE_STREAM_EPOCH"),
        "{inactive}"
    );
    assert!(!gateway.broker.ready());
    assert!(gateway.synchronized.is_none());
    assert_new_submit_blocked(&mut gateway, &owner);
    assert_eq!(driver.http, 4);
}

#[test]
fn synchronization_requires_complete_independently_verified_account_and_open_orders() {
    let mut gateway = boot(PollBehavior::Receive);
    let owner = subscription_owner(&gateway);
    let mut driver = StreamDriver::default();
    driver.replies.extend([
        frame(ACK),
        response(ACCOUNT),
        response(br#"{"page":[],"complete":false}"#),
        response(ACCOUNT),
        response(ORDERS),
    ]);
    let subscription = immediately(gateway.subscribe(&mut driver, &Clock)).unwrap();
    assert!(!gateway.broker.ready());

    let error = immediately(gateway.synchronize(&owner, subscription.clone(), &mut driver, &Clock))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("independent Broker synchronization mismatch"),
        "{error}"
    );
    assert!(!gateway.broker.ready());
    assert!(gateway.synchronized.is_none());
    assert_eq!(driver.http, 2);
    assert_eq!(gateway.observations.rows.len(), 3);

    immediately(gateway.synchronize(&owner, subscription.clone(), &mut driver, &Clock)).unwrap();
    assert!(gateway.broker.ready());
    assert_eq!(gateway.synchronized.as_ref(), Some(&subscription));
    assert_eq!(driver.http, 4);
    assert_eq!(gateway.observations.rows.len(), 5);
    assert!(gateway.journal.0.is_empty());
}

pub(super) fn synchronize_recovered_order(
    gateway: &mut WasmBrokerGateway<JournalFixture, Observations, Authority>,
    owner: &impl RuntimeReader,
    accepted: &Fact,
) {
    struct MissingApplication<'a, R> {
        owner: &'a R,
        accepted: &'a Fact,
        reads: Cell<usize>,
    }

    impl<R: RuntimeReader> RuntimeReader for MissingApplication<'_, R> {
        fn ready_intent(&self, command: &BrokerCommand) -> BrokerResult<ReadyIntent> {
            self.owner.ready_intent(command)
        }
        fn order_view(&self, command: &BrokerCommand) -> BrokerResult<Option<broker::OrderView>> {
            self.owner.order_view(command)
        }
        fn application_receipt(
            &self,
            fact: &Fact,
        ) -> BrokerResult<Option<broker::ApplicationReceipt>> {
            assert_eq!(fact, self.accepted);
            self.reads.set(self.reads.get() + 1);
            Ok(None)
        }
    }

    let mut driver = StreamDriver::default();
    driver.replies.push_back(frame(ACK));
    let subscription = immediately(gateway.subscribe(&mut driver, &Clock)).unwrap();
    assert!(!gateway.broker.ready());
    let journal = gateway
        .broker
        .journal_prefix(&gateway.journal, None)
        .unwrap();
    let initial = gateway.observations.rows.len();

    let missing = MissingApplication {
        owner,
        accepted,
        reads: Cell::new(0),
    };
    for trades in [
        b"incomplete".as_slice(),
        components::TRACKED_TRADES,
        components::TRACKED_TRADES,
    ] {
        driver.replies.extend(
            [
                ACCOUNT,
                components::TRACKED_ORDERS,
                components::TRACKED_ORDER,
                trades,
                components::TRACKED_ORDER,
            ]
            .map(response),
        );
    }
    let error = immediately(gateway.synchronize(owner, subscription.clone(), &mut driver, &Clock))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("independent Broker synchronization mismatch"),
        "{error}"
    );
    assert!(!gateway.broker.ready());
    let error =
        immediately(gateway.synchronize(&missing, subscription.clone(), &mut driver, &Clock))
            .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("WASM_BROKER_SYNCHRONIZATION_CHANGED"),
        "{error}"
    );
    assert_eq!(missing.reads.get(), 1);
    assert!(!gateway.broker.ready());
    immediately(gateway.synchronize(owner, subscription.clone(), &mut driver, &Clock)).unwrap();
    assert!(gateway.broker.ready());
    assert_eq!(gateway.synchronized.as_ref(), Some(&subscription));
    assert_eq!(driver.http, 15);
    assert!(driver.replies.is_empty());
    assert_eq!(gateway.observations.rows.len() - initial, 15);
    assert_eq!(
        gateway
            .broker
            .journal_prefix(&gateway.journal, None)
            .unwrap(),
        journal
    );
}
