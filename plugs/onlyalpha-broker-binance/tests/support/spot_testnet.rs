//! 专用 Spot Testnet 账户的人工授权专项。
use super::*;
use bigdecimal::BigDecimal;
use onlyalpha_broker::{
    Broker, CommandState, DispatchObservation, Fact, Journal, Operation, RuntimeReader,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::OnlyOrderType,
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_runtime::{
    TradingRunState,
    trading::{
        ExecutionPort,
        execution::{LiveDispatch, LiveExecution},
    },
};
use onlyalpha_wasm_host::{
    broker_plugin::{
        ActiveSubscription, BrokerObservationBody, BrokerObservationReader, ReconciliationPhase,
        TradingTransport, WasmBrokerGateway,
    },
    io::RouteUse,
};
use runtime_owner::{FileOwner, Source, SpotOrder, Strategy};
use serde_json::Value;
use std::path::Path;

const REST: &str = "testnet.binance.vision";
const WS: &str = "ws-api.testnet.binance.vision";
const MAX_RECORD: usize = 2 * 1024 * 1024;

struct TestnetClock(Instant);
impl IoClock for TestnetClock {
    fn monotonic_ns(&self) -> u64 {
        self.0.elapsed().as_nanos().try_into().unwrap()
    }
    fn received_at_ns(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|t| t.as_nanos().try_into().ok())
            .unwrap_or(-1)
    }
    async fn until(&self, deadline: u64) {
        tokio::time::sleep_until((self.0 + Duration::from_nanos(deadline)).into()).await
    }
}

struct TestnetGrant {
    scope: Scope,
    runtime: String,
    version: String,
    clock: Arc<TestnetClock>,
    approved: ApprovedLimit,
}
impl TestnetGrant {
    fn exact_command(&self, scope: &Scope, command: &BrokerCommand) -> bool {
        let order = format!("{}-ORDER-000001", self.runtime);
        let op = match command.operation() {
            Operation::Submit => "submit",
            Operation::Cancel => "cancel",
        };
        let original = scope == &self.scope
            && command.scope() == scope
            && command.order() == order
            && command.client() == format!("{}-CLIENT-000001", self.runtime)
            && command.id() == format!("{op}-{order}");
        if !original {
            return false;
        }
        let record = command.record();
        let request = &record["request"];
        match command.operation() {
            Operation::Submit => {
                let limit = &self.approved.order;
                request["instrument_id"] == limit.instrument.to_record()
                    && request["side"] == "BUY"
                    && request["order_type"] == "LIMIT"
                    && request["time_in_force"] == "GTC"
                    && request["quantity"] == limit.quantity.to_record()
                    && request["price"] == limit.reference.to_record()
            }
            Operation::Cancel => {
                request["order_id"]["value"] == order
                    && request["request_id"]["value"] == format!("cancel-{order}")
            }
        }
    }
    fn with_approved_trade<T>(
        &self,
        authorized: bool,
        scope: &Scope,
        command: &BrokerCommand,
        version: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if authorized && version == self.version && self.exact_command(scope, command) {
            return action();
        }
        Err(denied())
    }
    fn allowed_http(&self, request: &TransportRequest, purpose: RouteUse, paths: &[&str]) -> bool {
        matches!(request, TransportRequest::Http(req)
        if req.method() == Method::Get
            && req.route().purpose == purpose
            && req.route().host == REST
            && req.route().port == 443
            && paths.contains(&req.route().path.as_str())
            && req.body().is_empty()
            && if req.route().path == "/api/v3/ping" {
                req.route().credential.is_none()
            } else {
                req.route().credential.as_deref() == Some(&self.version)
            })
    }
}
impl BrokerAuthority for TestnetGrant {
    fn monotonic_ns(&self) -> Result<u64> {
        Ok(self.clock.monotonic_ns())
    }
    fn with_current<T>(
        &mut self,
        scope: &Scope,
        command: &BrokerCommand,
        version: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.with_approved_trade(
            env::var("ONLYALPHA_BINANCE_TESTNET_AUTHORIZED").as_deref() == Ok("1"),
            scope,
            command,
            version,
            action,
        )
    }
    fn with_read<T>(
        &mut self,
        scope: &Scope,
        input: &ReadRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if scope == &self.scope
            && matches!(
                input,
                ReadRequest::Connect
                    | ReadRequest::Authenticate
                    | ReadRequest::Disconnect
                    | ReadRequest::Balances
                    | ReadRequest::Subscribe
                    | ReadRequest::Orders(false)
            )
        {
            return action();
        }
        Err(denied())
    }
    fn with_read_transport<T>(
        &mut self,
        scope: &Scope,
        input: &ReadRequest,
        request: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let stream = match (input, request) {
            (ReadRequest::Subscribe, TransportRequest::Open { route, subscribe }) =>
                route.host == WS && route.port == 443 && route.path == "/ws-api/v3"
                    && route.credential.as_deref() == Some(&self.version)
                    && subscribe.as_slice() == br#"{"id":"spot-user-stream","method":"userDataStream.subscribe.signature"}"#,
            (ReadRequest::Subscribe, TransportRequest::Receive { stream }) =>
                *stream > 0,
            _ => false,
        };
        let paths: &[&str] = match input {
            ReadRequest::Connect => &["/api/v3/ping"],
            ReadRequest::Authenticate | ReadRequest::Balances => &["/api/v3/account"],
            ReadRequest::Orders(false) => &["/api/v3/account", "/api/v3/order"],
            _ => &[],
        };
        if stream || self.allowed_http(request, RouteUse::BrokerRead, paths) {
            return self.with_read(scope, input, action);
        }
        Err(denied())
    }
    fn with_recovery<T>(
        &mut self,
        scope: &Scope,
        command: &BrokerCommand,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if self.exact_command(scope, command) {
            return action();
        }
        Err(denied())
    }
    fn with_recovery_transport<T>(
        &mut self,
        scope: &Scope,
        command: &BrokerCommand,
        request: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if self.allowed_http(
            request,
            RouteUse::BrokerReconcile,
            &["/api/v3/account", "/api/v3/order", "/api/v3/myTrades"],
        ) {
            return self.with_recovery(scope, command, action);
        }
        Err(denied())
    }
    fn with_synchronization<T>(
        &mut self,
        scope: &Scope,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if scope == &self.scope {
            return action();
        }
        Err(denied())
    }
    fn with_synchronization_transport<T>(
        &mut self,
        scope: &Scope,
        sub: &ActiveSubscription,
        request: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if sub.epoch > 0
            && sub.epoch == sub.evidence.sequence
            && self.allowed_http(
                request,
                RouteUse::BrokerReconcile,
                &["/api/v3/account", "/api/v3/openOrders"],
            )
        {
            return self.with_synchronization(scope, action);
        }
        Err(denied())
    }
}

type Gateway = WasmBrokerGateway<storage::FileJournal, storage::FileObservations, TestnetGrant>;
type Task = onlyalpha_runtime::TradingTask<Source, Strategy, LiveExecution<FileOwner, Gateway>>;

fn input(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("缺少 {name}"))
}

/// 从有界的实际余额原件提取后，只用本轮明确授权的额度建立 Runtime 初始资金。
fn account_cash(
    root: &Path,
    journal: &storage::FileJournal,
    reader: &BrokerObservationReader,
    scope: &Scope,
    sequence: u64,
    uid: u64,
    cash_cap: &BigDecimal,
) -> BigDecimal {
    let row = observation(root, journal, reader, scope, sequence);
    let BrokerObservationBody::Http { request, response } = row.body else {
        panic!("缺少已核验的账户原件");
    };
    assert_eq!(request.route().path, "/api/v3/account");
    let account: Value = serde_json::from_slice(&response.bytes).unwrap();
    assert_eq!(account["uid"].as_u64(), Some(uid));
    assert_eq!(account["accountType"], "SPOT");
    assert_eq!(account["canTrade"], true);
    let usdt = account["balances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["asset"] == "USDT")
        .expect("专用账户需要 USDT");
    let free: BigDecimal = usdt["free"].as_str().unwrap().parse().unwrap();
    free.min(cash_cap.clone())
}

fn observation(
    root: &Path,
    journal: &storage::FileJournal,
    reader: &BrokerObservationReader,
    scope: &Scope,
    sequence: u64,
) -> onlyalpha_wasm_host::broker_plugin::BrokerObservation {
    let mut broker = Broker::recover(scope.clone(), journal, 256).unwrap();
    let path = root.join("observations").join(format!("{sequence:020}"));
    reader
        .decode(&fs::read(path).unwrap(), MAX_RECORD, &mut broker, journal)
        .unwrap()
}

/// 只有原 Journal 的 RECEIVED 结果和同一请求的原件能证明场所 ACK。
pub(super) fn venue_ack(
    root: &Path,
    journal: &storage::FileJournal,
    reader: &BrokerObservationReader,
    original: &DispatchObservation,
    symbol: &str,
) -> Option<String> {
    let command = original.command();
    let mut broker = Broker::recover(command.scope().clone(), journal, 256).unwrap();
    let (persisted, state) = broker
        .recover_external_dispatch(journal, command, original.binding().unwrap())
        .unwrap();
    assert_eq!(persisted.record(), original.record());
    if state == CommandState::Unknown {
        return None;
    }
    let proof = broker.external_result_evidence(journal, original).unwrap();
    let result = journal
        .records()
        .unwrap()
        .into_iter()
        .map(|row| row.record())
        .map(|r| r["event"].clone())
        .find(|r| r["kind"] == "RESULT" && r["command_id"] == command.id())
        .expect("缺少原命令派发结果");
    let row = observation(root, journal, reader, command.scope(), proof.sequence());
    assert_eq!(row.receipt.sha256, proof.sha256());
    assert_eq!(row.id, proof.request());
    let observed = row.operation.as_ref().unwrap();
    assert_eq!(observed.command(), command);
    assert_eq!(observed.record(), original.record());
    assert_eq!(observed.binding(), original.binding());
    if result["result"] == "REJECTED" {
        return None;
    }
    assert_eq!(result["result"], "RECEIVED");
    let BrokerObservationBody::Http { request, response } = row.body else {
        panic!("ACK 需要原 HTTP 响应");
    };
    let ack: Value = serde_json::from_slice(&response.bytes).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(ack["symbol"], symbol);
    match command.operation() {
        Operation::Submit => {
            assert_eq!(request.method(), Method::Post);
            assert_eq!(ack["clientOrderId"], command.client());
        }
        Operation::Cancel => {
            assert_eq!(request.method(), Method::Delete);
            assert_eq!(ack["status"], "CANCELED");
            assert_eq!(ack["origClientOrderId"], command.client());
            assert_eq!(
                ack["clientOrderId"],
                format!("oc_{}", &onlyalpha_broker::digest(&command.record())[..32])
            );
        }
    }
    Some(format!(
        "BINANCE:{symbol}:{}",
        ack["orderId"].as_u64().unwrap()
    ))
}

async fn discover(
    task: &mut Task,
    command: &BrokerCommand,
    driver: &mut impl TradingTransport,
    clock: &TestnetClock,
) -> Result<Vec<Fact>> {
    let (reader, gateway) = task.execution_mut().verified_gateway_parts();
    let checkpoint = gateway.recovery_checkpoint()?;
    gateway
        .reconcile(
            &reader,
            command,
            &checkpoint,
            ReconciliationPhase::Discover,
            driver,
            clock,
        )
        .await?;
    Ok(gateway
        .pending_facts()?
        .iter()
        .filter(|fact| fact.order() == Some(command.order()))
        .cloned()
        .collect())
}

async fn resolve(
    task: &mut Task,
    command: &BrokerCommand,
    facts: Vec<Fact>,
    driver: &mut impl TradingTransport,
    clock: &TestnetClock,
) {
    for fact in facts {
        task.execution_mut().observe_venue(&fact).unwrap();
        let (reader, _) = task.execution_mut().verified_gateway_parts();
        assert!(
            reader
                .application_receipt(&fact)
                .unwrap()
                .unwrap()
                .matches(&fact)
        );
    }
    let (reader, gateway) = task.execution_mut().verified_gateway_parts();
    let checkpoint = gateway.recovery_checkpoint().unwrap();
    assert_eq!(
        gateway
            .reconcile(
                &reader,
                command,
                &checkpoint,
                ReconciliationPhase::Resolve,
                driver,
                clock
            )
            .await
            .unwrap(),
        CommandState::Resolved
    );
}

struct Testnet {
    root: PathBuf,
    run: String,
    uid: u64,
    version: String,
    trust: ExplicitTlsRoots,
    currencies: Vec<Currency>,
    cash_cap: BigDecimal,
    execution: Vec<u8>,
    execution_sha: String,
    verification: Vec<u8>,
    verification_sha: String,
}

#[derive(Clone)]
struct ApprovedLimit {
    leg: &'static str,
    symbol: &'static str,
    order: SpotOrder,
}

fn principal(order: &SpotOrder) -> BigDecimal {
    order
        .reference
        .value()
        .to_string()
        .parse::<BigDecimal>()
        .unwrap()
        * order
            .quantity
            .value()
            .to_string()
            .parse::<BigDecimal>()
            .unwrap()
}

fn approve_limits(
    limits: [(&'static str, &'static str, SpotOrder); 2],
    cap: &BigDecimal,
) -> Result<[ApprovedLimit; 2]> {
    if *cap <= 0
        || limits.iter().any(|(_, symbol, order)| {
            order.order_type != OnlyOrderType::Limit
                || order.instrument.to_string() != format!("{symbol}.BINANCE")
                || principal(order) <= 0
        })
        || limits
            .iter()
            .map(|(_, _, order)| principal(order))
            .sum::<BigDecimal>()
            > *cap
    {
        return Err(denied());
    }
    Ok(limits.map(|(leg, symbol, order)| ApprovedLimit { leg, symbol, order }))
}

impl Testnet {
    async fn run_order(&self, approved: ApprovedLimit) {
        let leg = approved.leg;
        let symbol = approved.symbol;
        let order = approved.order.clone();
        let root = self.root.join(leg);
        fs::create_dir(&root).unwrap();
        let runtime = format!("tn-{}-{leg}", self.run);
        let clock = Arc::new(TestnetClock(Instant::now()));
        let mut config = config(8);
        config.scope.runtime = runtime.clone();
        config.scope.runtime_kind = RuntimeKind::Live;
        config.scope.gateway = "binance-spot-testnet".into();
        config.scope.generation = sha256_hex(runtime.as_bytes());
        config.venue_account = self.uid;
        config.currencies = self.currencies.clone();
        config.timeout_ms = 15_000;
        config.max_requests = 64;
        config.max_response_bytes = 1024 * 1024;
        let mut budget = limits();
        budget.timeout_ns = 15_000_000_000;
        budget.requests = config.max_requests;
        budget.response_bytes = config.max_response_bytes as usize;
        budget.output_bytes = 1024 * 1024;
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let session = install(
            &manager,
            (&self.execution, &self.execution_sha),
            (&self.verification, &self.verification_sha),
            SpotBinding {
                config: config.clone(),
                access: BrokerAccess::Trading,
                credential_version: &self.version,
            },
            budget,
            TransportQueue::new(1, 1).unwrap(),
            ResourceBudget::default(),
        )
        .unwrap();
        let scope = session.scope().clone();
        let reader = session.observation_reader();
        let (journal, store) = storage::open(&session, &root, 1024, MAX_RECORD, 256).unwrap();
        let mut gateway = session
            .gateway(
                journal.clone(),
                store,
                TestnetGrant {
                    scope: scope.clone(),
                    runtime,
                    version: self.version.clone(),
                    clock: clock.clone(),
                    approved,
                },
                256,
            )
            .unwrap();
        let keys = Arc::new(
            BoundCredentials::new(
                Binding {
                    access: Access::Trading,
                    artifact_sha256: self.execution_sha.clone(),
                    scope: scope.clone(),
                    environment: onlyalpha_broker_binance::Environment::SpotTestnet,
                    uid: self.uid,
                    key_slot: format!("key@{}", self.version),
                    secret_slot: format!("secret@{}", self.version),
                },
                input("ONLYALPHA_BINANCE_TESTNET_API_KEY"),
                input("ONLYALPHA_BINANCE_TESTNET_API_SECRET"),
            )
            .unwrap(),
        );
        let mut driver = SpotTransport::new(
            SpotBinding {
                config,
                access: BrokerAccess::Trading,
                credential_version: &self.version,
            },
            &self.execution_sha,
            &self.trust,
            clock.clone(),
            |version| {
                if version == self.version {
                    Ok(keys.clone())
                } else {
                    Err(denied())
                }
            },
            Addresses::default(),
        )
        .unwrap();
        assert!(matches!(
            gateway
                .read(ReadRequest::Connect, &mut driver, &*clock)
                .await
                .unwrap(),
            ReadResult::Connection(Connection::Connected)
        ));
        assert!(
            matches!(gateway.read(ReadRequest::Balances, &mut driver, &*clock).await.unwrap(), ReadResult::Snapshots(rows) if !rows.is_empty())
        );
        let checkpoint = gateway.recovery_checkpoint().unwrap();
        let cash = account_cash(
            &root,
            &journal,
            &reader,
            &scope,
            checkpoint.observation_length,
            self.uid,
            &self.cash_cap,
        );
        let notional = principal(&order);
        assert!(notional <= cash, "原限价本金超过已核验可用余额");
        let sub = gateway.subscribe(&mut driver, &*clock).await.unwrap();
        assert_eq!(sub.epoch, sub.evidence.sequence);
        let owner = FileOwner::open_for_order(
            &root.join("runtime"),
            scope,
            journal.clone(),
            SpotOrder {
                at_ns: clock.received_at_ns(),
                ..order
            },
            &cash.with_scale(8).to_plain_string(),
        )
        .unwrap();
        let mut task = runtime_owner::assemble(owner, gateway, 1).unwrap();
        let (runtime, gateway) = task.execution_mut().verified_gateway_parts();
        gateway
            .synchronize(&runtime, sub.clone(), &mut driver, &*clock)
            .await
            .unwrap();
        let TradingRunState::DispatchPending(dispatch) =
            task.run(|_, _| panic!("应保留原 Runtime 输入")).unwrap()
        else {
            panic!("未形成原 Runtime 准入");
        };
        let command = dispatch.command();
        println!(
            "Spot Testnet {leg} 原 client={}，证据目录 {}",
            command.client(),
            root.display()
        );
        let (runtime, gateway) = task.execution_mut().verified_gateway_parts();
        let _ = gateway.drive_pending(&runtime, &mut driver, &*clock).await;
        let mut order_venue = venue_ack(&root, &journal, &reader, &dispatch, symbol);
        let first_read = gateway
            .read(ReadRequest::Orders(false), &mut driver, &*clock)
            .await;
        let facts = discover(&mut task, command, &mut driver, &*clock)
            .await
            .expect("原单结果待核对，保留 Journal，禁止再次提交");
        resolve(&mut task, command, facts, &mut driver, &*clock).await;
        let (_, _, _, execution) = task.into_parts();
        let (mut owner, gateway) = execution.into_parts();
        let local = owner
            .order_view(command)
            .unwrap()
            .expect("Runtime 未确认原限价单");
        let local = local.record();
        let venue = local["venue"].as_str().unwrap();
        if let Some(original_ack) = &order_venue {
            assert_eq!(original_ack, venue);
        }
        if matches!(
            local["status"].as_str(),
            Some("ACCEPTED" | "PARTIALLY_FILLED")
        ) {
            let cancel = owner.admit_cancel(command, clock.received_at_ns()).unwrap();
            let mut task = runtime_owner::assemble(owner, gateway, 1).unwrap();
            let (runtime, gateway) = task.execution_mut().verified_gateway_parts();
            let LiveDispatch::Pending(original) = gateway.begin_cancel(&runtime, &cancel).unwrap()
            else {
                panic!("撤单必须绑定新鲜的原始派发");
            };
            let _ = gateway.drive_pending(&runtime, &mut driver, &*clock).await;
            let cancel_ack = venue_ack(&root, &journal, &reader, &original, symbol);
            let facts = discover(&mut task, &cancel, &mut driver, &*clock)
                .await
                .expect("撤单结果待核对，禁止重发原撤单");
            assert!(
                facts
                    .iter()
                    .any(|fact| fact.record()["kind"] == "CANCELLED")
            );
            resolve(&mut task, &cancel, facts, &mut driver, &*clock).await;
            let (_, gateway) = task.execution_mut().verified_gateway_parts();
            assert_eq!(
                order_view(gateway, command, venue, &mut driver, &clock).await,
                "Cancelled"
            );
            assert_eq!(cancel_ack.as_deref(), Some(venue));
            gateway
                .read(ReadRequest::Disconnect, &mut driver, &*clock)
                .await
                .unwrap();
        } else {
            panic!(
                "限价单未保持在可撤销状态，原身份 {venue}，状态 {}",
                local["status"]
            );
        }
        let ReadResult::Orders(orders) = first_read.expect("原限价单查询失败，撤单已确认")
        else {
            panic!("缺少限价原单查询");
        };
        let [view] = orders.as_slice() else {
            panic!("缺少唯一限价原单")
        };
        assert_eq!(
            view.original.id,
            command.record()["request"]["request_id"]["value"]
                .as_str()
                .unwrap()
        );
        assert_eq!(
            view.venue_order,
            order_venue.take().expect("限价原单独立 ACK 缺失")
        );
    }
}

async fn order_view(
    gateway: &mut Gateway,
    command: &BrokerCommand,
    venue: &str,
    driver: &mut impl TradingTransport,
    clock: &TestnetClock,
) -> String {
    let ReadResult::Orders(orders) = gateway
        .read(ReadRequest::Orders(false), driver, clock)
        .await
        .unwrap()
    else {
        panic!("缺少原单查询");
    };
    let [view] = orders.as_slice() else {
        panic!("缺少唯一原单")
    };
    assert_eq!(view.order, command.order());
    assert_eq!(view.client, command.client());
    assert_eq!(view.venue_order, venue);
    serde_json::to_value(view.status)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

fn limit_order(symbol: &str, quantity: &str, reference: &str) -> SpotOrder {
    let precision = |value: &str| {
        assert!(
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'.')
        );
        let scale = value.split_once('.').map_or(0, |(_, tail)| tail.len());
        assert!(scale <= 8);
        u8::try_from(scale).unwrap()
    };
    let quantity = OnlyQuantity::new(quantity.parse().unwrap(), precision(quantity)).unwrap();
    let reference = OnlyPrice::new(reference.parse().unwrap(), precision(reference)).unwrap();
    assert!(!quantity.value().is_zero() && !reference.value().is_zero());
    SpotOrder {
        instrument: format!("{symbol}.BINANCE").parse().unwrap(),
        quantity,
        reference,
        order_type: OnlyOrderType::Limit,
        at_ns: 0,
    }
}

fn order_input(name: &str, symbol: &str) -> SpotOrder {
    let value = input(name);
    let (quantity, price) = value
        .split_once('@')
        .expect("需提供人工按场所规则确认的 数量@限价");
    limit_order(symbol, quantity, price)
}

#[test]
fn testnet_limits_freeze_total_and_original_terms_before_any_write() {
    let mut scoped = scope().record();
    scoped["runtime_kind"] = json!("LIVE");
    scoped["runtime"] = json!("tn-offline-btc-l");
    scoped["gateway"] = json!("binance-spot-testnet");
    let scope = Scope::decode(&scoped).unwrap();
    let btc = limit_order("BTCUSDT", "3", "20.00");
    let eth = limit_order("ETHUSDT", "2", "20.00");
    let data: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/domain-inputs.json"
    ))
    .unwrap();
    let mut request = data["request"].clone();
    request["account_id"] = json!({"schema_version":1,"value":scoped["account"]});
    request["instrument_id"] = btc.instrument.to_record();
    request["quantity"] = btc.quantity.to_record();
    request["price"] = btc.reference.to_record();
    request["time_in_force"] = json!("GTC");
    let original = json!({"schema_version":1,"scope":scoped,"operation":"SUBMIT",
        "command_id":"submit-tn-offline-btc-l-ORDER-000001","order":"tn-offline-btc-l-ORDER-000001",
        "client":"tn-offline-btc-l-CLIENT-000001","request":request});
    let mut changed_price = original.clone();
    changed_price["request"]["price"] = limit_order("BTCUSDT", "3", "19.00").reference.to_record();
    let mut changed_quantity = original.clone();
    changed_quantity["request"]["quantity"] =
        limit_order("BTCUSDT", "2", "20.00").quantity.to_record();
    let mut market = original.clone();
    market["request"]["order_type"] = json!("MARKET");
    market["request"]["price"] = Value::Null;
    let writes = Cell::new(0);
    let invoke = |cap: &str, data: &Value| {
        let [approved, _] = approve_limits(
            [
                ("btc-l", "BTCUSDT", btc.clone()),
                ("eth-l", "ETHUSDT", eth.clone()),
            ],
            &cap.parse().unwrap(),
        )?;
        let grant = TestnetGrant {
            scope: scope.clone(),
            runtime: "tn-offline-btc-l".into(),
            version: "approved-v1".into(),
            clock: Arc::new(TestnetClock(Instant::now())),
            approved,
        };
        let command = BrokerCommand::decode(data).unwrap();
        grant.with_approved_trade(true, &scope, &command, "approved-v1", || {
            writes.set(writes.get() + 1);
            Ok(())
        })
    };
    for (cap, command) in [
        ("99.99", &original),
        ("100", &market),
        ("100", &changed_price),
        ("100", &changed_quantity),
    ] {
        assert!(invoke(cap, command).is_err());
        assert_eq!(writes.get(), 0);
    }
    invoke("100", &original).unwrap();
    assert_eq!(writes.get(), 1);
}

#[test]
#[ignore = "真实 Spot Testnet 专用账户协议认证，必须显式授权并使用新的 run id"]
fn authorized_spot_testnet_limits_and_cancels() {
    assert_eq!(input("ONLYALPHA_BINANCE_TESTNET_AUTHORIZED"), "1");
    for (name, expected) in [
        (
            "ONLYALPHA_BINANCE_TESTNET_REST_BASE_URL",
            format!("https://{REST}"),
        ),
        (
            "ONLYALPHA_BINANCE_TESTNET_WS_BASE_URL",
            format!("wss://{WS}/ws-api/v3"),
        ),
    ] {
        if let Some(value) = env::var_os(name) {
            assert_eq!(
                value.to_str(),
                Some(expected.as_str()),
                "专项使用固定 Spot Testnet"
            );
        }
    }
    let run = input("ONLYALPHA_BINANCE_TESTNET_RUN_ID");
    assert!((1..=8).contains(&run.len()) && run.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    let uid = input("ONLYALPHA_BINANCE_TESTNET_UID")
        .parse::<u64>()
        .unwrap();
    assert!(uid > 0);
    let version = input("ONLYALPHA_BINANCE_TESTNET_CREDENTIAL_VERSION");
    assert!(
        (1..=32).contains(&version.len())
            && version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    );
    let trust = ExplicitTlsRoots::new(vec![
        fs::read(input("ONLYALPHA_BINANCE_TESTNET_CA_PEM")).unwrap(),
    ])
    .unwrap();
    let currencies = input("ONLYALPHA_BINANCE_TESTNET_CURRENCIES")
        .split(',')
        .map(|entry| {
            let (code, precision) = entry.split_once(':').expect("币种格式 CODE:precision");
            Currency {
                code: code.into(),
                precision: precision.parse().unwrap(),
                kind: "CRYPTO".into(),
            }
        })
        .collect();
    let cash_cap = input("ONLYALPHA_BINANCE_TESTNET_MAX_USDT")
        .parse::<BigDecimal>()
        .unwrap();
    assert!(cash_cap > 0);
    let execution = artifact("onlyalpha_broker_binance_component.wasm");
    let verification = artifact("onlyalpha_broker_binance_verifier.wasm");
    let execution_sha = input("ONLYALPHA_BINANCE_TESTNET_EXECUTION_SHA256");
    let verification_sha = input("ONLYALPHA_BINANCE_TESTNET_VERIFIER_SHA256");
    assert_eq!(sha256_hex(&execution), execution_sha);
    assert_eq!(sha256_hex(&verification), verification_sha);
    let orders = approve_limits(
        [
            (
                "btc-l",
                "BTCUSDT",
                order_input("ONLYALPHA_BINANCE_TESTNET_BTC_LIMIT", "BTCUSDT"),
            ),
            (
                "eth-l",
                "ETHUSDT",
                order_input("ONLYALPHA_BINANCE_TESTNET_ETH_LIMIT", "ETHUSDT"),
            ),
        ],
        &cash_cap,
    )
    .expect("整次 Spot Testnet 限价本金超过人工授权总上限");
    let evidence = PathBuf::from(input("ONLYALPHA_BINANCE_TESTNET_EVIDENCE_DIR"))
        .canonicalize()
        .unwrap();
    let root = evidence.join(format!("spot-testnet-{run}"));
    fs::create_dir(&root).expect("run id 只能使用一次，原证据目录必须保留");
    let testnet = Testnet {
        root,
        run,
        uid,
        version,
        trust,
        currencies,
        cash_cap,
        execution,
        execution_sha,
        verification,
        verification_sha,
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for order in orders {
                testnet.run_order(order).await;
            }
        });
}
