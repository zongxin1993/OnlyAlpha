use super::*;
use onlyalpha_broker::RuntimeReader;
use onlyalpha_domain::{
    enums::OnlyOrderType,
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_runtime::{
    TradingRunState,
    trading::{ExecutionPort, execution::DurableEconomicOwner},
};
use onlyalpha_wasm_host::broker_plugin::{
    ActiveSubscription, BrokerSubscriptionTransport, CheckedTrade, StreamAttachment,
    TradingTransport, WasmBrokerGateway,
};
use onlyalpha_wasm_host::io::{HttpRequest, Receipt, StreamFrame, TransportDriver};
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
};

struct Permit {
    scope: Scope,
    clock: Arc<Clock>,
    allow: Arc<AtomicBool>,
    in_callback: Arc<AtomicBool>,
}
impl Permit {
    fn scope<T>(&self, s: &Scope, action: impl FnOnce() -> Result<T>) -> Result<T> {
        if s != &self.scope {
            return Err(denied());
        }
        action()
    }
    fn command<T>(
        &self,
        s: &Scope,
        c: &BrokerCommand,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if c.scope() != s
            || c.order() != "runtime-ORDER-000001"
            || c.client() != "runtime-CLIENT-000001"
        {
            return Err(denied());
        }
        self.scope(s, action)
    }
    fn rest<T>(
        &self,
        s: &Scope,
        effect: &TransportRequest,
        roles: &[&str],
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let TransportRequest::Http(req) = effect else {
            return Err(denied());
        };
        let route = req.route();
        if !roles.contains(&route.key.as_str())
            || route.host != "testnet.binance.vision"
            || route.port != 443
            || route.credential.as_deref() != Some(VERSION)
            || req.method() != Method::Get
            || !req.body().is_empty()
        {
            return Err(denied());
        }
        self.scope(s, action)
    }
}
impl BrokerAuthority for Permit {
    fn monotonic_ns(&self) -> Result<u64> {
        Ok(self.clock.monotonic_ns())
    }
    fn with_current<T>(
        &mut self,
        s: &Scope,
        c: &BrokerCommand,
        cred: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if !self.allow.load(Ordering::SeqCst) || cred != VERSION {
            return Err(denied());
        }
        self.command(s, c, || {
            self.in_callback.store(true, Ordering::SeqCst);
            let result = action();
            self.in_callback.store(false, Ordering::SeqCst);
            result
        })
    }
    fn with_read<T>(
        &mut self,
        s: &Scope,
        r: &ReadRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if !matches!(
            r,
            ReadRequest::Subscribe
                | ReadRequest::Poll
                | ReadRequest::Balances
                | ReadRequest::Orders(false)
                | ReadRequest::Trades(None)
                | ReadRequest::FeeEvidence(_)
        ) {
            return Err(denied());
        }
        self.scope(s, action)
    }
    fn with_read_transport<T>(
        &mut self,
        s: &Scope,
        r: &ReadRequest,
        e: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        match (r, e) {
            (
                ReadRequest::Orders(false)
                | ReadRequest::Trades(None)
                | ReadRequest::FeeEvidence(_),
                _,
            ) => self.rest(s, e, &["spot-account", "spot-order", "spot-trades"], action),
            (ReadRequest::Balances, _) => self.rest(s, e, &["spot-account"], action),
            (ReadRequest::Subscribe, TransportRequest::Open { route, subscribe })
                if route.host == "ws-api.testnet.binance.vision"
                    && route.path == "/ws-api/v3"
                    && route.credential.as_deref() == Some(VERSION)
                    && !subscribe.is_empty() =>
            {
                self.scope(s, action)
            }
            (ReadRequest::Subscribe | ReadRequest::Poll, TransportRequest::Receive { stream })
                if *stream > 0 =>
            {
                self.scope(s, action)
            }
            _ => Err(denied()),
        }
    }
    fn with_recovery<T>(
        &mut self,
        s: &Scope,
        c: &BrokerCommand,
        a: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.command(s, c, a)
    }
    fn with_recovery_transport<T>(
        &mut self,
        s: &Scope,
        c: &BrokerCommand,
        e: &TransportRequest,
        a: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.command(s, c, || {
            self.rest(
                s,
                e,
                &["recovery-account", "recovery-order", "recovery-trades"],
                a,
            )
        })
    }
    fn with_synchronization<T>(&mut self, s: &Scope, a: impl FnOnce() -> Result<T>) -> Result<T> {
        self.scope(s, a)
    }
    fn with_synchronization_transport<T>(
        &mut self,
        s: &Scope,
        sub: &ActiveSubscription,
        e: &TransportRequest,
        a: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if sub.epoch == 0 || sub.subscription != 11 {
            return Err(denied());
        }
        self.rest(
            s,
            e,
            &[
                "recovery-account",
                "recovery-open-orders",
                "recovery-order",
                "recovery-trades",
            ],
            a,
        )
    }
}
// Wrap only the test scheduling point: preparation and signing/first socket write remain in SpotTransport.
struct Scheduled<D> {
    inner: D,
    revoke: bool,
    allow: Arc<AtomicBool>,
    in_callback: Arc<AtomicBool>,
    witness: Option<std::sync::mpsc::Receiver<()>>,
}
impl<D: TransportDriver> TransportDriver for Scheduled<D> {
    type Response = D::Response;
    fn start_read(&mut self, r: &TransportRequest, d: u64, l: usize) -> Result<Self::Response> {
        self.inner.start_read(r, d, l)
    }
    fn release_stream(&mut self, s: u64) {
        self.inner.release_stream(s)
    }
}
impl<D: BrokerSubscriptionTransport> BrokerSubscriptionTransport for Scheduled<D> {
    fn with_active<T>(
        &mut self,
        b: &str,
        s: &ActiveSubscription,
        a: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.inner.with_active(b, s, |_| Ok(()))?;
        a(self)
    }
    fn attach(&mut self, s: &ActiveSubscription) -> Result<StreamAttachment> {
        self.inner.attach(s)
    }
    fn subscription_candidate(
        &mut self,
        b: &str,
        h: u64,
        g: u32,
        r: &str,
        receipt: &Receipt,
        f: &StreamFrame,
    ) -> Result<ActiveSubscription> {
        self.inner.subscription_candidate(b, h, g, r, receipt, f)
    }
    fn retain_subscription(
        &mut self,
        b: &str,
        h: u64,
        g: u32,
        s: &ActiveSubscription,
    ) -> Result<()> {
        self.inner.retain_subscription(b, h, g, s)
    }
}
impl<D: TradingTransport> TradingTransport for Scheduled<D>
where
    D::Preparing: 'static,
    D::Prepared: 'static,
{
    type Prepared = D::Prepared;
    type Preparing = Pin<Box<dyn Future<Output = Result<D::Prepared>>>>;
    fn prepare_trade(&mut self, r: &HttpRequest, d: u64, l: usize) -> Result<Self::Preparing> {
        let future = self.inner.prepare_trade(r, d, l)?;
        let revoke = self.revoke;
        let allow = self.allow.clone();
        Ok(Box::pin(async move {
            let prepared = future.await?;
            if revoke {
                allow.store(false, Ordering::SeqCst)
            }
            Ok(prepared)
        }))
    }
    fn handoff(
        &mut self,
        r: CheckedTrade<'_>,
        p: Self::Prepared,
        d: u64,
        l: usize,
    ) -> Result<Self::Response> {
        assert!(self.in_callback.load(Ordering::SeqCst));
        let response = self.inner.handoff(r, p, d, l)?;
        if let Some(witness) = &self.witness {
            witness
                .recv_timeout(Duration::from_secs(5))
                .expect("peer received signed application bytes during the authorization callback");
        }
        assert!(self.in_callback.load(Ordering::SeqCst));
        Ok(response)
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    Ack,
    CancelRejected,
    MarketFill,
    MarketOverFrozen,
    Revoked,
    Lost,
    WrongAck,
    WrongAccount,
    UnavailableUtc,
    Cooldown,
    BetweenIntents,
    Undispatched,
}
fn run(outcome: Outcome, provider: &[u8], verifier: &[u8]) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let sha = sha256_hex(provider);
    let vsha = sha256_hex(verifier);
    let mut conf = config(8);
    conf.scope.runtime_kind = RuntimeKind::Live;
    conf.max_requests = 24;
    let mut budget = limits();
    budget.requests = 24;
    budget.response_bytes = 32_768;
    conf.max_response_bytes = 32_768;
    let load = |m: &WasmPluginManager| {
        install(
            m,
            (provider, &sha),
            (verifier, &vsha),
            SpotBinding {
                config: conf.clone(),
                access: BrokerAccess::Trading,
                credential_version: VERSION,
            },
            budget,
            TransportQueue::new(1, 1).unwrap(),
            ResourceBudget::default(),
        )
        .unwrap()
    };
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let session = load(&manager);
    let observation_reader = session.observation_reader();
    let scope = session.scope().clone();
    let clock = Arc::new(Clock(Instant::now(), Default::default()));
    let allow = Arc::new(AtomicBool::new(true));
    let in_callback = Arc::new(AtomicBool::new(false));
    let authority = || Permit {
        scope: scope.clone(),
        clock: clock.clone(),
        allow: allow.clone(),
        in_callback: in_callback.clone(),
    };
    let root = temp();
    let (journal, store) = storage::open(&session, &root, 512, 256 * 1024, 32).unwrap();
    if outcome == Outcome::Undispatched {
        // Block only the second journal position. REST/WS observation storage stays writable.
        fs::create_dir(root.join("journal").join("00000000000000000002")).unwrap();
    }
    let market = matches!(outcome, Outcome::MarketFill | Outcome::MarketOverFrozen);
    let mut owner = if market {
        runtime_owner::FileOwner::open_for_order(
            &root.join("runtime"),
            scope.clone(),
            journal.clone(),
            runtime_owner::SpotOrder {
                instrument: "BTCUSDT.BINANCE".parse().unwrap(),
                quantity: OnlyQuantity::new("4".parse().unwrap(), 0).unwrap(),
                reference: OnlyPrice::new("10".parse().unwrap(), 2).unwrap(),
                order_type: OnlyOrderType::Market,
                at_ns: 1_000_000_000,
            },
            "1000.00000000",
        )
        .unwrap()
    } else {
        runtime_owner::FileOwner::open(&root.join("runtime"), scope.clone(), journal.clone())
            .unwrap()
    };
    let market_journal = market.then(|| journal.clone());
    let gateway = session.gateway(journal, store, authority(), 32).unwrap();
    owner.interrupt_second_admission = outcome == Outcome::BetweenIntents;
    let count = if matches!(outcome, Outcome::Lost | Outcome::BetweenIntents) {
        2
    } else {
        1
    };
    let mut runtime = runtime_owner::assemble(owner, gateway, count).unwrap();
    let ws = peer::UserStream::new();
    let (venue, witness) = peer::Venue::new_with_witness();
    {
        let mut orders = venue.state.lock().unwrap();
        orders.reject_before_write = outcome == Outcome::Revoked;
        orders.drop_response = outcome == Outcome::Lost;
        if outcome == Outcome::WrongAck {
            orders.response_client = Some("other-order".into())
        }
    }
    let keys = |uid| {
        Arc::new(
            BoundCredentials::new(
                Binding {
                    access: Access::Trading,
                    artifact_sha256: sha.clone(),
                    scope: scope.clone(),
                    environment: onlyalpha_broker_binance::Environment::SpotTestnet,
                    uid,
                    key_slot: "key@1".into(),
                    secret_slot: "secret-slot@1".into(),
                },
                "offline-test-key".into(),
                "offline-test-secret".into(),
            )
            .unwrap(),
        )
    };
    let valid = keys(7);
    let invalid = keys(8);
    let wrong = Rc::new(Cell::new(false));
    let make_transport = |ws_addr| {
        let choose = wrong.clone();
        let valid = valid.clone();
        let invalid = invalid.clone();
        SpotTransport::new(
            SpotBinding {
                config: conf.clone(),
                access: BrokerAccess::Trading,
                credential_version: VERSION,
            },
            &sha,
            &ExplicitTlsRoots::new(vec![CA.into()]).unwrap(),
            clock.clone(),
            move |cred| {
                if cred == VERSION {
                    Ok(if choose.get() {
                        invalid.clone()
                    } else {
                        valid.clone()
                    })
                } else {
                    Err(denied())
                }
            },
            Addresses {
                rest: Some(venue.addr),
                websocket: Some(ws_addr),
            },
        )
        .unwrap()
    };
    let mut driver = Scheduled {
        inner: make_transport(ws.addr),
        revoke: outcome == Outcome::Revoked,
        allow: allow.clone(),
        in_callback: in_callback.clone(),
        witness: Some(witness),
    };
    let subscription = rt.block_on(async {
        let (reader, gateway) = runtime.execution_mut().verified_gateway_parts();
        let sub = gateway.subscribe(&mut driver, &*clock).await.unwrap();
        gateway
            .synchronize(&reader, sub.clone(), &mut driver, &*clock)
            .await
            .unwrap();
        sub
    });
    if outcome == Outcome::Undispatched {
        // The first INTENT is durable. Publication of the DISPATCHED record failed.
        assert!(runtime.run(|_, _| panic!("partial input")).is_err());
        drop(runtime);
        fs::remove_dir(root.join("journal/00000000000000000002")).unwrap();
        drop(manager);
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let session = load(&manager);
        let (journal, store) = storage::open(&session, &root, 512, 256 * 1024, 32).unwrap();
        let mut gateway = session.gateway(journal, store, authority(), 32).unwrap();
        assert_eq!(gateway.recovery_checkpoint().unwrap().journal_length, 1);
        for r in [
            ReadRequest::Orders(false),
            ReadRequest::Trades(None),
            ReadRequest::FeeEvidence("runtime-ORDER-000001".into()),
        ] {
            assert!(rt.block_on(gateway.read(r, &mut driver, &*clock)).is_err());
        }
        assert_eq!(venue.state.lock().unwrap().queries, 0);
        assert_eq!(venue.state.lock().unwrap().writes, 0);
        drop(gateway);
        ws.finish();
        venue.finish();
        fs::remove_dir_all(root).unwrap();
        return;
    }
    let TradingRunState::DispatchPending(dispatch) = runtime
        .run(|_, _| panic!("pending admission must remain open"))
        .unwrap()
    else {
        panic!("expected pending dispatch")
    };
    let command = dispatch.command().clone();
    wrong.set(outcome == Outcome::WrongAccount);
    if outcome == Outcome::UnavailableUtc {
        clock.1.store(true, Ordering::SeqCst);
    }
    if outcome == Outcome::Cooldown {
        venue.state.lock().unwrap().throttle_account = true;
        let (_, gateway) = runtime.execution_mut().verified_gateway_parts();
        assert!(
            rt.block_on(gateway.read(ReadRequest::Balances, &mut driver, &*clock))
                .is_err()
        );
        assert_eq!(venue.state.lock().unwrap().throttled_requests, 1);
    }
    let before_write = runtime
        .execution_mut()
        .verified_gateway_parts()
        .1
        .recovery_checkpoint()
        .unwrap();
    let result = rt.block_on(async {
        let (reader, gateway) = runtime.execution_mut().verified_gateway_parts();
        gateway.drive_pending(&reader, &mut driver, &*clock).await
    });
    if market {
        assert_eq!(result.unwrap(), onlyalpha_broker::CommandState::Known);
        assert_eq!(
            spot_testnet::venue_ack(
                &root,
                market_journal.as_ref().unwrap(),
                &observation_reader,
                &dispatch,
                "BTCUSDT"
            )
            .as_deref(),
            Some("BINANCE:BTCUSDT:71")
        );
        let over_frozen = outcome == Outcome::MarketOverFrozen;
        let price = if over_frozen { "11" } else { "9" };
        let client = {
            let mut state = venue.state.lock().unwrap();
            assert_eq!(state.writes, 1);
            assert_eq!(state.client, command.client());
            assert_eq!(state.quantity, "4");
            assert!(state.price.is_none());
            state.executed_quantity = Some("4".into());
            state.trades = vec![json!({
                "symbol":"BTCUSDT","orderId":71,"id":72,"time":3000,"qty":"4",
                "price":price,"isMaker":false,"isBuyer":true,"commission":"0.01","commissionAsset":"USDT"
            })];
            state.client.clone()
        };
        assert_eq!(subscription.subscription, 11);
        assert_eq!(subscription.epoch, subscription.evidence.sequence);
        ws.frames
            .send(Some(json!({"subscriptionId":11,"event":{
                "e":"executionReport","E":3000,"s":"BTCUSDT","S":"BUY","o":"MARKET","f":"GTC",
                "p":"0","q":"4","c":client,"i":71,"x":"TRADE","X":"FILLED","t":72,
                "T":3000,"l":"4","L":price,"m":false
            }})))
            .unwrap();
        let (_, gateway) = runtime.execution_mut().verified_gateway_parts();
        let fact = rt.block_on(verify_market_observations(
            gateway,
            &subscription,
            &command,
            price,
            &mut driver,
            &clock,
        ));
        let before = gateway.recovery_checkpoint().unwrap();
        let before_facts = runtime
            .execution()
            .owner()
            .confirmed_fact_position()
            .unwrap();
        let result = runtime.execution_mut().observe_venue(&fact);
        if over_frozen {
            assert_eq!(
                runtime
                    .execution()
                    .owner()
                    .confirmed_fact_position()
                    .unwrap(),
                before_facts
            );
        }
        let (reader, gateway) = runtime.execution_mut().verified_gateway_parts();
        let receipt = reader.application_receipt(&fact).unwrap();
        if over_frozen {
            let failure = result.unwrap_err().to_string();
            assert_eq!(failure, "LEDGER_RESERVATION_SCOPE_OR_AMOUNT");
            assert!(receipt.is_none());
            assert_eq!(gateway.recovery_checkpoint().unwrap(), before);
            assert_eq!(gateway.pending_facts().unwrap(), &[fact]);
        } else {
            result.unwrap();
            assert!(receipt.unwrap().matches(&fact));
            assert!(gateway.pending_facts().unwrap().is_empty());
        }
        assert!(
            rt.block_on(gateway.drive_pending(&reader, &mut driver, &*clock))
                .is_err()
        );
        assert_eq!(venue.state.lock().unwrap().writes, 1);
        drop(runtime);
        ws.finish();
        venue.finish();
        fs::remove_dir_all(root).unwrap();
        return;
    }
    match outcome {
        Outcome::Undispatched | Outcome::MarketFill | Outcome::MarketOverFrozen => unreachable!(),
        Outcome::Ack | Outcome::CancelRejected | Outcome::BetweenIntents => {
            assert_eq!(result.unwrap(), onlyalpha_broker::CommandState::Known)
        }
        Outcome::Lost | Outcome::WrongAck => {
            assert!(result.is_err() || result.unwrap() == onlyalpha_broker::CommandState::Unknown)
        }
        Outcome::Revoked | Outcome::WrongAccount | Outcome::UnavailableUtc | Outcome::Cooldown => {
            assert!(result.is_err())
        }
    }
    let written = matches!(
        outcome,
        Outcome::Ack
            | Outcome::CancelRejected
            | Outcome::Lost
            | Outcome::WrongAck
            | Outcome::BetweenIntents
    );
    {
        let state = venue.state.lock().unwrap();
        assert_eq!(state.writes, usize::from(written));
        assert_eq!(state.application_bytes > 0, written);
    }
    let checkpoint = runtime
        .execution_mut()
        .verified_gateway_parts()
        .1
        .recovery_checkpoint()
        .unwrap();
    if matches!(
        outcome,
        Outcome::UnavailableUtc | Outcome::Cooldown | Outcome::Revoked
    ) {
        assert_eq!(checkpoint.journal_sha256, before_write.journal_sha256);
    }
    if written {
        assert!(matches!(
            rt.block_on(async {
                let (reader, gateway) = runtime.execution_mut().verified_gateway_parts();
                gateway.drive_pending(&reader, &mut driver, &*clock).await
            }),
            Err(_)
        ));
    }
    if outcome == Outcome::BetweenIntents {
        let failure = runtime
            .run(|_, _| panic!("partial input must stay open"))
            .unwrap_err();
        assert!(
            failure
                .to_string()
                .contains("INTERRUPTED_BEFORE_SECOND_ADMISSION"),
            "{failure}"
        );
        assert_eq!(runtime.engine().events(), 0);
    }
    let (_, _, _, execution) = runtime.into_parts();
    drop(execution);
    drop(manager);
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let session = load(&manager);
    let (journal, store) = storage::open(&session, &root, 512, 256 * 1024, 32).unwrap();
    let owner =
        runtime_owner::FileOwner::open(&root.join("runtime"), scope.clone(), journal.clone())
            .unwrap();
    let gateway = session.gateway(journal, store, authority(), 32).unwrap();
    let mut reopened = runtime_owner::assemble(owner, gateway, count).unwrap();
    assert_eq!(
        checkpoint,
        reopened
            .execution_mut()
            .verified_gateway_parts()
            .1
            .recovery_checkpoint()
            .unwrap()
    );
    let mut applied = None;
    if written {
        assert!(matches!(
            reopened
                .run(|_, _| panic!("open input must remain in recovery"))
                .unwrap(),
            TradingRunState::RecoveryRequired
        ));
        if outcome == Outcome::BetweenIntents {
            assert!(!reopened.source().has_pulled());
            use onlyalpha_runtime::trading::execution::DurableEconomicOwner;
            let rows = reopened
                .execution()
                .owner()
                .confirmed_recovery_facts()
                .unwrap();
            let admitted: Vec<_> = rows
                .records()
                .iter()
                .map(|r| r.prepared().input())
                .filter(|p| p["op"] == "ADMIT")
                .collect();
            assert_eq!(admitted.len(), 1);
            assert_eq!(admitted[0]["payload"]["order"], command.order());
            assert_eq!(reopened.engine().events(), 0);
        }
        let (reader, gateway) = reopened.execution_mut().verified_gateway_parts();
        let mut other = checkpoint.clone();
        other.observation_sha256 = "c".repeat(64);
        assert!(
            rt.block_on(gateway.reconcile(
                &reader,
                &command,
                &other,
                onlyalpha_wasm_host::broker_plugin::ReconciliationPhase::Discover,
                &mut driver,
                &*clock
            ))
            .is_err()
        );
        let mut other = checkpoint.clone();
        other.journal_sha256 = "c".repeat(64);
        assert!(
            rt.block_on(gateway.reconcile(
                &reader,
                &command,
                &other,
                onlyalpha_wasm_host::broker_plugin::ReconciliationPhase::Discover,
                &mut driver,
                &*clock
            ))
            .is_err()
        );
        rt.block_on(gateway.reconcile(
            &reader,
            &command,
            &checkpoint,
            onlyalpha_wasm_host::broker_plugin::ReconciliationPhase::Discover,
            &mut driver,
            &*clock,
        ))
        .unwrap();
        let pending = gateway.pending_facts().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].record()["kind"], "ACCEPTED");
        let fact = pending[0].clone();
        assert_eq!(venue.state.lock().unwrap().queries, 2);
        let prefix = gateway.recovery_checkpoint().unwrap();
        let missing_receipt = rt
            .block_on(gateway.reconcile(
                &reader,
                &command,
                &prefix,
                onlyalpha_wasm_host::broker_plugin::ReconciliationPhase::Resolve,
                &mut driver,
                &*clock,
            ))
            .unwrap_err();
        assert!(
            missing_receipt
                .to_string()
                .contains("BROKER_APPLICATION_NOT_READY"),
            "{missing_receipt}"
        );
        reopened.observe_recovery(fact.clone()).unwrap();
        let (reader, gateway) = reopened.execution_mut().verified_gateway_parts();
        use onlyalpha_broker::RuntimeReader;
        assert!(
            reader
                .application_receipt(&fact)
                .unwrap()
                .unwrap()
                .matches(&fact)
        );
        let current = gateway.recovery_checkpoint().unwrap();
        let resolved = rt
            .block_on(gateway.reconcile(
                &reader,
                &command,
                &current,
                onlyalpha_wasm_host::broker_plugin::ReconciliationPhase::Resolve,
                &mut driver,
                &*clock,
            ))
            .unwrap();
        assert_eq!(resolved, onlyalpha_broker::CommandState::Resolved);
        if outcome == Outcome::Ack {
            let before = venue.state.lock().unwrap().numbered_queries;
            for r in [
                ReadRequest::Orders(false),
                ReadRequest::Trades(None),
                ReadRequest::FeeEvidence(command.order().into()),
            ] {
                rt.block_on(gateway.read(r, &mut driver, &*clock)).unwrap();
            }
            assert_eq!(venue.state.lock().unwrap().numbered_queries, before + 3);
            let trades_before = venue.state.lock().unwrap().trades_queries;
            venue.state.lock().unwrap().wrong_order_id = true;
            for r in [
                ReadRequest::Orders(false),
                ReadRequest::Trades(None),
                ReadRequest::FeeEvidence(command.order().into()),
            ] {
                assert!(rt.block_on(gateway.read(r, &mut driver, &*clock)).is_err());
            }
            assert_eq!(venue.state.lock().unwrap().numbered_queries, before + 6);
            assert_eq!(venue.state.lock().unwrap().trades_queries, trades_before);
            venue.state.lock().unwrap().wrong_order_id = false;
        }
        if outcome == Outcome::WrongAck {
            let ws_reconnected = peer::UserStream::new();
            driver.inner = make_transport(ws_reconnected.addr);
            let sub = rt
                .block_on(gateway.subscribe(&mut driver, &*clock))
                .unwrap();
            venue.state.lock().unwrap().expire_after_order_read = true;
            assert!(
                rt.block_on(gateway.synchronize(&reader, sub.clone(), &mut driver, &*clock))
                    .is_err()
            );
            assert!(venue.state.lock().unwrap().expired);
            assert!(gateway.pending_facts().unwrap().is_empty());
            assert!(
                rt.block_on(gateway.synchronize(&reader, sub.clone(), &mut driver, &*clock))
                    .is_err()
            );
            let [expired] = gateway.pending_facts().unwrap() else {
                panic!("stable venue expiry must enter the original Broker")
            };
            let expired = expired.clone();
            assert_eq!(expired.record()["kind"], "EXPIRED");
            assert_eq!(expired.order(), Some(command.order()));
            assert!(reader.application_receipt(&expired).unwrap().is_none());
            reopened.observe_recovery(expired.clone()).unwrap();
            let (reader, gateway) = reopened.execution_mut().verified_gateway_parts();
            assert!(
                reader
                    .application_receipt(&expired)
                    .unwrap()
                    .unwrap()
                    .matches(&expired)
            );
            rt.block_on(gateway.synchronize(&reader, sub, &mut driver, &*clock))
                .unwrap();
            assert!(gateway.pending_facts().unwrap().is_empty());
            ws_reconnected.finish();
        }
        applied = Some(fact);
        assert_eq!(venue.state.lock().unwrap().writes, 1);
    }
    drop(reopened);
    drop(manager);
    if let Some(fact) = applied {
        use onlyalpha_broker::RuntimeReader;
        use onlyalpha_runtime::trading::execution::{LiveDispatch, LiveExecution};
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let session = load(&manager);
        let (journal, store) = storage::open(&session, &root, 512, 256 * 1024, 32).unwrap();
        let mut owner =
            runtime_owner::FileOwner::open(&root.join("runtime"), scope.clone(), journal.clone())
                .unwrap();
        assert!(
            owner
                .application_receipt(&fact)
                .unwrap()
                .unwrap()
                .matches(&fact)
        );
        if matches!(outcome, Outcome::Ack | Outcome::CancelRejected) {
            let rejected = outcome == Outcome::CancelRejected;
            venue.state.lock().unwrap().reject_cancel = rejected;
            let cancel = owner.admit_cancel(&command, 2_000_000_000).unwrap();
            let evidence = session.observation_reader();
            let gateway = session
                .gateway(journal.clone(), store, authority(), 32)
                .unwrap();
            let mut execution = LiveExecution::new(owner, gateway).unwrap();
            let (reader, gateway) = execution.verified_gateway_parts();
            let LiveDispatch::Pending(original) = gateway.begin_cancel(&reader, &cancel).unwrap()
            else {
                panic!("expected one fresh cancel dispatch");
            };
            let result = rt
                .block_on(gateway.drive_pending(&reader, &mut driver, &*clock))
                .unwrap();
            assert_eq!(result, onlyalpha_broker::CommandState::Known);
            assert_eq!(venue.state.lock().unwrap().cancels, 1);
            let ack = spot_testnet::venue_ack(&root, &journal, &evidence, &original, "BTCUSDT");
            assert_eq!(ack.as_deref(), (!rejected).then_some("BINANCE:BTCUSDT:71"));
            let queries = venue.state.lock().unwrap().queries;
            let checkpoint = gateway.recovery_checkpoint().unwrap();
            rt.block_on(gateway.reconcile(
                &reader,
                &cancel,
                &checkpoint,
                onlyalpha_wasm_host::broker_plugin::ReconciliationPhase::Discover,
                &mut driver,
                &*clock,
            ))
            .unwrap();
            assert_eq!(
                gateway
                    .pending_facts()
                    .unwrap()
                    .iter()
                    .any(|fact| fact.record()["kind"] == "CANCELLED"),
                !rejected
            );
            if rejected {
                assert!(venue.state.lock().unwrap().queries > queries);
                assert!(gateway.begin_cancel(&reader, &cancel).is_err());
                assert!(
                    rt.block_on(gateway.drive_pending(&reader, &mut driver, &*clock))
                        .is_err()
                );
                let state = venue.state.lock().unwrap();
                assert!(state.cancelled_client.is_none());
                assert_eq!(state.cancels, 1);
            }
        }
    }
    ws.finish();
    venue.finish();
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn live_dispatch_is_scoped_and_reopens_the_original_command() {
    let p = artifact("onlyalpha_broker_binance_component.wasm");
    let v = artifact("onlyalpha_broker_binance_verifier.wasm");
    for outcome in [
        Outcome::Ack,
        Outcome::Lost,
        Outcome::Revoked,
        Outcome::WrongAck,
        Outcome::WrongAccount,
        Outcome::UnavailableUtc,
        Outcome::Cooldown,
    ] {
        run(outcome, &p, &v)
    }
}

#[test]
fn rejected_cancel_is_known_without_ack_and_only_queries_the_original() {
    run(
        Outcome::CancelRejected,
        &artifact("onlyalpha_broker_binance_component.wasm"),
        &artifact("onlyalpha_broker_binance_verifier.wasm"),
    );
}

async fn verify_market_observations(
    gateway: &mut WasmBrokerGateway<storage::FileJournal, storage::FileObservations, Permit>,
    subscription: &ActiveSubscription,
    command: &BrokerCommand,
    price: &str,
    driver: &mut impl TradingTransport,
    clock: &Clock,
) -> onlyalpha_broker::Fact {
    assert_eq!(
        gateway
            .poll_subscription(subscription, driver, clock)
            .await
            .unwrap(),
        1
    );
    let [stream_fact] = gateway.pending_facts().unwrap() else {
        panic!("expected exactly one verified market fill");
    };
    let stream_fact = stream_fact.clone();
    let wire = stream_fact.record();
    assert_eq!(wire["kind"], "TRADE");
    assert_eq!(wire["ts_event"], 3_000_000_000i64);
    let fill = &wire["payload"]["fill"];
    assert_eq!(fill["order_id"]["value"], command.order());
    assert_eq!(fill["venue_order_id"]["value"], "BINANCE:BTCUSDT:71");
    assert_eq!(fill["venue_trade_id"]["value"], "BINANCE:BTCUSDT:72");
    assert_eq!(fill["price"]["value"], price);
    assert_eq!(fill["quantity"]["value"], "4");
    assert_eq!(fill["liquidity_side"], "TAKER");

    let ReadResult::Orders(orders) = gateway
        .read(ReadRequest::Orders(false), driver, clock)
        .await
        .unwrap()
    else {
        panic!("missing original filled order")
    };
    let [order] = orders.as_slice() else {
        panic!("expected one original order")
    };
    assert_eq!(order.order, command.order());
    assert_eq!(order.client, command.client());
    assert_eq!(order.venue_order, "BINANCE:BTCUSDT:71");
    assert_eq!(serde_json::to_value(order.status).unwrap(), "Filled");
    assert!(order.original.price.is_none());

    let ReadResult::TradeQuery(trades) = gateway
        .read(ReadRequest::Trades(None), driver, clock)
        .await
        .unwrap()
    else {
        panic!("missing reconciled trade query")
    };
    let [rest] = trades.as_slice() else {
        panic!("expected one REST trade")
    };
    assert_eq!(rest.event_ns, "3000000000");
    let body = serde_json::to_value(&rest.body).unwrap();
    let trade = &body["Trade"];
    assert_eq!(trade["venue_trade"], fill["venue_trade_id"]["value"]);
    assert_eq!(trade["venue_order"], fill["venue_order_id"]["value"]);
    assert_eq!(trade["order"], fill["order_id"]["value"]);
    assert_eq!(trade["price"][0], fill["price"]["value"]);
    assert_eq!(trade["quantity"][0], fill["quantity"]["value"]);
    assert_eq!(trade["liquidity"], fill["liquidity_side"]);
    let ReadResult::Fees(fees) = gateway
        .read(
            ReadRequest::FeeEvidence(command.order().into()),
            driver,
            clock,
        )
        .await
        .unwrap()
    else {
        panic!("missing verified commission")
    };
    let [fee] = fees.as_slice() else {
        panic!("expected one venue commission")
    };
    assert_eq!(fee.venue_trade, "BINANCE:BTCUSDT:72");
    assert_eq!(fee.account, "account");
    assert_eq!(fee.broker, "gateway");
    assert_eq!(fee.revision, 1);
    assert_eq!(fee.total_commission.value, "0.01");
    assert_eq!(fee.total_commission.currency.code, "USDT");
    stream_fact
}

#[test]
fn market_fill_matches_subscription_rest_and_commission_within_frozen_authority() {
    let provider = artifact("onlyalpha_broker_binance_component.wasm");
    let verifier = artifact("onlyalpha_broker_binance_verifier.wasm");
    run(Outcome::MarketFill, &provider, &verifier);
    run(Outcome::MarketOverFrozen, &provider, &verifier);
}

#[test]
fn restart_before_second_admission_preserves_the_original_open_input() {
    run(
        Outcome::BetweenIntents,
        &artifact("onlyalpha_broker_binance_component.wasm"),
        &artifact("onlyalpha_broker_binance_verifier.wasm"),
    );
}

#[test]
fn undispatched_journal_submit_prevents_certifying_empty_reads() {
    run(
        Outcome::Undispatched,
        &artifact("onlyalpha_broker_binance_component.wasm"),
        &artifact("onlyalpha_broker_binance_verifier.wasm"),
    );
}
#[path = "live/capacity.rs"]
pub(super) mod capacity;
