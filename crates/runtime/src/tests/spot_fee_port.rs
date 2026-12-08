use super::*;
use crate::RunBinding;
use crate::trading::{
    ExecutionPort, boundary,
    execution::{ObservationState, VenueFacts, VirtualExecution, VirtualVenue},
};
use onlyalpha_broker::{Capabilities, CommandState, Connection, DispatchResult, TradingPort};
use onlyalpha_domain::{enums::OnlyTimeInForce, value::OnlyMoney};

struct ControlledVenue;

impl TradingPort for ControlledVenue {
    fn capabilities(&self) -> Capabilities {
        Capabilities::new(&["SUBMIT_ORDER", "MARKET_ORDER"]).unwrap()
    }

    fn dispatch(
        &mut self,
        _: &BrokerCommand,
    ) -> std::result::Result<DispatchResult, onlyalpha_broker::Error> {
        Ok(DispatchResult::Received)
    }
}

fn id(value: &str) -> Value {
    json!({"schema_version":1,"value":value})
}

fn amount(code: &str, precision: u8, value: &str) -> Value {
    json!({"schema_version":1,"amount":value,"currency":{
        "schema_version":1,"code":code,"precision":precision,"currency_type":"CRYPTO"
    }})
}

fn fact(
    scope: &Scope,
    command: &BrokerCommand,
    sequence: u64,
    kind: &str,
    mut body: Value,
) -> Fact {
    body["order"] = json!(command.order());
    Fact::decode(&json!({
        "scope":scope.record(),"session":"market","source_sequence":sequence,
        "update_id":format!("fee-port-update-{sequence}"),"correlation":command.order(),
        "causation":if kind=="TRADE"{command.order()}else{command.id()},
        "ts_event":sequence,"ts_init":sequence,"kind":kind,"payload":body,"quality":[]
    }))
    .unwrap()
}

type AdmissionPolicy = Box<dyn FnMut(&OrderIntent, &OnlyTimestamp, &OnlyDecimal) -> Result<Value>>;
type Owner = SpotSessionOwner<AdmissionPolicy>;

struct FeePort {
    configuration: RunConfiguration,
    binding: RunBinding,
    scope: Scope,
    venue_policy: Value,
    source: String,
    rates: BTreeMap<String, OnlyDecimal>,
}

impl FeePort {
    fn new() -> Self {
        let quote = amount("USDT", 2, "200.00");
        let base = amount("BTC", 3, "0.000");
        let bnb = amount("BNB", 3, "1.000");
        let mut config = crate::support::config();
        config["schema_version"] = json!(4);
        config["account_checkpoint_version"] = json!(5);
        config["currency"] = quote["currency"].clone();
        config["initial_cash"] = json!("200.00");
        config["capitals"]["cluster"] = json!("200.00");
        config["instruments"][0]["quantity_precision"] = json!(3);
        config["spot_base_currencies"] = json!({"600000.XSHG":base["currency"]});
        config["spot_balances"] = json!([quote, base, bnb]);
        let configuration = RunConfiguration::from_record(config.clone()).unwrap();
        let scope = Scope::decode(&json!({
            "engine":config["engine"],"runtime":config["runtime"],"account":config["account"],
            "gateway":config["gateway"],"generation":config["generation"],"runtime_kind":"BACKTEST"
        }))
        .unwrap();
        let venue_policy = json!({"scope":scope.record(),"model":"spot-fee-arrivals"});
        let source = onlyalpha_broker::digest(&venue_policy);
        let rates = BTreeMap::from([("BNB".into(), "25".parse().unwrap())]);
        let binding = RunBinding::for_callback(
            &configuration,
            &"a".repeat(64),
            &"b".repeat(64),
            &"c".repeat(64),
            &"d".repeat(64),
            &"e".repeat(64),
        )
        .unwrap()
        .with_execution_fingerprint(&spot_execution_fingerprint(&source, &rates))
        .unwrap();
        Self {
            configuration,
            binding,
            scope,
            venue_policy,
            source,
            rates,
        }
    }

    fn owner(&self, session: Session, now: u64) -> Owner {
        let mut request = crate::support::fixture()["request"].clone();
        request["account_id"] = id("account");
        request["schema_version"] = json!(2);
        request["quantity"] = Value::Null;
        request["base_quantity_precision"] = json!(3);
        request["order_type"] = json!("MARKET");
        request["price"] = Value::Null;
        let admission: AdmissionPolicy = Box::new(move |intent, _, _| {
            let principal = intent.quote_budget().unwrap().to_record();
            let suffix = format!(
                "quote-{}",
                principal["amount"].as_str().unwrap().replace('.', "-")
            );
            let mut request = request.clone();
            request["request_id"] = id(&suffix);
            request["quote_budget"] = principal.clone();
            let request = OnlyOrderRequest::from_record(&request).unwrap().to_record();
            Ok(
                json!({"schema_version":1,"request":request,"principal":principal,
                "fee_budget":[{"maximum":amount("BNB",3,"0.003"),"from_credit":false}],
                "market":{"schema_version":1,"verdict":"ACCEPT","source_ref":format!("market-{suffix}"),
                "request_digest":fingerprint(&request)}}),
            )
        });
        let mut owner = SpotSessionOwner::new(
            session,
            self.scope.clone(),
            &self.source,
            self.rates.clone(),
            admission,
        )
        .unwrap();
        owner
            .prepare_market(
                &MarketBar::new(
                    stamp(now),
                    vec![(
                        "600000.XSHG".parse().unwrap(),
                        BTreeMap::from([("close".into(), Some("100".parse().unwrap()))]),
                    )],
                )
                .unwrap(),
            )
            .unwrap();
        owner
    }

    fn start(&self) -> (Owner, MemoryBroker, BrokerCommand) {
        let mut owner = self.owner(Session::new(&self.configuration, &self.binding).unwrap(), 1);
        let mut broker =
            MemoryBroker::new(self.scope.clone(), &self.venue_policy, &self.source, 16).unwrap();
        broker.set_connection(Connection::Ready);
        broker.set_health(true, true, true);
        let command = owner
            .admit(&buy("100.00"), &stamp(1))
            .unwrap()
            .command
            .unwrap();
        broker
            .dispatch(&owner, &mut ControlledVenue, &command)
            .unwrap();
        let accepted = fact(
            &self.scope,
            &command,
            2,
            "ACCEPTED",
            json!({"venue":"venue-order"}),
        );
        broker.ingest(std::slice::from_ref(&accepted)).unwrap();
        owner.apply_finite_venue(&accepted, &broker, 2).unwrap();
        broker.acknowledge(&owner, accepted.identity()).unwrap();
        (owner, broker, command)
    }

    fn trade(
        &self,
        command: &BrokerCommand,
        sequence: u64,
        quantity: &str,
        fee: Option<&str>,
    ) -> Fact {
        let time = json!({"schema_version":1,"unix_nanos":sequence});
        let mut body = json!({"fill":{
            "schema_version":1,"order_id":id(command.order()),"venue_order_id":id("venue-order"),
            "trade_id":id(&format!("spot-fee-trade-{sequence}")),
            "venue_trade_id":id(&format!("spot-fee-venue-trade-{sequence}")),
            "quantity":{"schema_version":1,"value":quantity,"precision":3},
            "price":{"schema_version":1,"value":"100.00","precision":2},"reference_price":null,
            "ts_event":time,"ts_init":time,"liquidity_side":"TAKER",
            "external_event_id":format!("fill-{sequence}"),"external_sequence":sequence,"metadata":{}
        }});
        if let Some(fee) = fee {
            body["spot_fees"] = json!([{"amount":amount("BNB",3,fee),"from_credit":false}]);
        }
        fact(&self.scope, command, sequence, "TRADE", body)
    }

    fn supplemental(
        &self,
        command: &BrokerCommand,
        sequence: u64,
        trade: &Fact,
        fee: &str,
    ) -> Fact {
        fact(
            &self.scope,
            command,
            sequence,
            "SPOT_FEE",
            json!({
                "venue":"venue-order","fill_identity":trade.identity(),
                "spot_fees":[{"amount":amount("BNB",3,fee),"from_credit":false}]
            }),
        )
    }
}

fn stamp(ns: u64) -> OnlyTimestamp {
    OnlyTimestamp::from_unix_nanos(ns.into())
}

fn buy(principal: &str) -> OrderIntent {
    OrderIntent::quote_market_buy(
        "600000.XSHG".parse().unwrap(),
        OnlyMoney::from_record(&amount("USDT", 2, principal)).unwrap(),
        OnlyTimeInForce::Day,
        "spot-fee",
    )
    .unwrap()
}

fn assert_buy_is_blocked(owner: &mut Owner, now: u64) {
    let result = owner.admit(&buy("50.00"), &stamp(now)).unwrap();
    assert!(result.command.is_none());
    assert_eq!(
        result.facts[0]["reason"],
        "MEMORY_VENUE_RECONCILIATION_REQUIRED"
    );
}

// Supply the original recovered Broker to the production execution loop.
struct RecoveredFeeVenue {
    scope: Scope,
    broker: MemoryBroker,
    deferred: Option<(String, u64)>,
}

impl VenueFacts<Owner> for RecoveredFeeVenue {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn stage(&mut self, fact: &Fact) -> Result<ObservationState> {
        assert!(
            self.broker
                .original()
                .has_observed(fact)
                .map_err(boundary)?
        );
        if self.broker.pending().contains(fact) {
            Ok(ObservationState::Pending)
        } else {
            Ok(ObservationState::Acknowledged)
        }
    }

    fn acknowledge(&mut self, owner: &Owner, fact: &Fact) -> Result<()> {
        self.broker
            .acknowledge(owner, fact.identity())
            .map_err(boundary)
    }

    fn finite_broker(&self) -> Option<(&MemoryBroker, i64)> {
        Some((&self.broker, 4))
    }

    fn defer_reconciling_fact(&mut self, fact: &Fact) -> Result<bool> {
        self.deferred = Some((fact.identity().into(), self.broker.journal_head().0));
        Ok(true)
    }
}

impl VirtualVenue<Owner> for RecoveredFeeVenue {
    fn prepare_market(&mut self, _: &MarketBar) -> Result<()> {
        unreachable!("the recovery fixture only delivers existing venue observations")
    }

    fn pending_venue(&mut self) -> Result<Option<Fact>> {
        let sequence = self.broker.journal_head().0;
        Ok(self
            .broker
            .pending()
            .iter()
            .find(|fact| {
                self.deferred
                    .as_ref()
                    .is_none_or(|(id, head)| id != fact.identity() || *head != sequence)
            })
            .cloned())
    }

    fn dispatch_simulated(&mut self, _: &Owner, _: &BrokerCommand) -> Result<CommandState> {
        unreachable!("the recovery fixture only delivers existing venue observations")
    }
}

#[test]
fn recovery_drains_fee_queued_before_an_applied_but_unacknowledged_trade() {
    let setup = FeePort::new();
    let (mut owner, mut broker, command) = setup.start();
    let sequence = owner.session().sequence();
    let fill = setup.trade(&command, 4, "1.000", None);
    let fee = setup.supplemental(&command, 3, &fill, "0.003");
    broker.ingest(std::slice::from_ref(&fee)).unwrap();
    assert_eq!(
        owner.apply_finite_venue(&fee, &broker, 3).unwrap_err().0,
        "EXECUTION_SPOT_RECONCILING"
    );
    broker.ingest(std::slice::from_ref(&fill)).unwrap();
    owner.apply_finite_venue(&fill, &broker, 4).unwrap();
    let (checkpoint, digest) = owner.session().spot_replay_checkpoint(&broker).unwrap();
    let (restored, broker) = Session::restore_spot_prefix(
        &setup.configuration,
        &setup.binding,
        &setup.venue_policy,
        &setup.source,
        16,
        &checkpoint,
        &digest,
    )
    .unwrap();
    assert_eq!(broker.pending(), &[fee.clone(), fill.clone()]);
    let account = restored.account_snapshot().unwrap();
    assert_eq!(restored.sequence(), sequence + 1);
    assert_eq!(account["asset_balances"]["USDT"]["available"], "100.00");
    assert_eq!(account["asset_balances"]["BTC"]["available"], "1.000");
    assert_eq!(account["asset_balances"]["BNB"]["available"], "0.997");
    assert_eq!(account["fees_by_asset"]["BNB"], "0.003");

    let venue = RecoveredFeeVenue {
        scope: setup.scope.clone(),
        broker,
        deferred: None,
    };
    let mut execution = VirtualExecution::new(setup.owner(restored, 4), venue).unwrap();
    let first = execution.pending_venue().unwrap().unwrap();
    assert_eq!(first, fee);
    execution.observe_venue(&first).unwrap();
    assert_eq!(
        execution
            .owner()
            .session()
            .reconciling_venue_facts()
            .collect::<Vec<_>>(),
        [fee.identity()]
    );
    for expected in [&fill, &fee] {
        let fact = execution.pending_venue().unwrap().unwrap();
        assert_eq!(&fact, expected);
        execution.observe_venue(&fact).unwrap();
    }
    assert!(execution.pending_venue().unwrap().is_none());
    assert_eq!(
        execution
            .owner()
            .session()
            .reconciling_venue_facts()
            .count(),
        0
    );

    execution
        .venue_mut()
        .broker
        .ingest(&[fee.clone(), fill.clone()])
        .unwrap();
    for fact in [&fee, &fill] {
        execution.observe_venue(fact).unwrap();
    }
    let session = execution.owner().session();
    assert_eq!(session.sequence(), sequence + 1);
    assert_eq!(session.account_snapshot().unwrap(), account);
    let (checkpoint, digest) = session
        .spot_replay_checkpoint(&execution.venue().broker)
        .unwrap();
    let (replayed, broker) = Session::restore_spot_prefix(
        &setup.configuration,
        &setup.binding,
        &setup.venue_policy,
        &setup.source,
        16,
        &checkpoint,
        &digest,
    )
    .unwrap();
    assert!(broker.pending().is_empty());
    assert_eq!(replayed.reconciling_venue_facts().count(), 0);
    assert_eq!(replayed.sequence(), sequence + 1);
    assert_eq!(replayed.account_snapshot().unwrap(), account);
}

#[test]
fn supplemental_fee_before_trade_survives_restart_and_acknowledges_the_trade_once() {
    let setup = FeePort::new();
    let (mut owner, mut broker, command) = setup.start();
    let fill = setup.trade(&command, 4, "1.000", None);
    let supplemental = setup.supplemental(&command, 3, &fill, "0.003");
    broker.ingest(std::slice::from_ref(&supplemental)).unwrap();
    let sequence = owner.session().sequence();
    assert_eq!(
        owner
            .apply_finite_venue(&supplemental, &broker, 3)
            .unwrap_err()
            .0,
        "EXECUTION_SPOT_RECONCILING",
    );
    assert!(owner.simulation_receipt(&supplemental).unwrap().is_none());
    assert!(broker.acknowledge(&owner, supplemental.identity()).is_err());
    assert_eq!(broker.pending(), std::slice::from_ref(&supplemental));
    assert_eq!(owner.session().sequence(), sequence);
    assert_eq!(
        owner.session().account_snapshot().unwrap()["asset_balances"]["USDT"]["available"],
        "100.00"
    );
    assert_eq!(
        owner
            .session()
            .reconciling_venue_facts()
            .collect::<Vec<_>>(),
        [supplemental.identity()]
    );
    assert_buy_is_blocked(&mut owner, 1);

    let (checkpoint, digest) = owner.session().spot_replay_checkpoint(&broker).unwrap();
    let (restored, mut broker) = Session::restore_spot_prefix(
        &setup.configuration,
        &setup.binding,
        &setup.venue_policy,
        &setup.source,
        16,
        &checkpoint,
        &digest,
    )
    .unwrap();
    assert_eq!(broker.pending(), std::slice::from_ref(&supplemental));
    assert_eq!(
        restored.reconciling_venue_facts().collect::<Vec<_>>(),
        [supplemental.identity()]
    );
    let mut owner = setup.owner(restored, 3);
    assert_buy_is_blocked(&mut owner, 3);
    assert_eq!(owner.session().sequence(), sequence);

    broker.ingest(std::slice::from_ref(&fill)).unwrap();
    owner.apply_finite_venue(&fill, &broker, 4).unwrap();
    broker.acknowledge(&owner, fill.identity()).unwrap();
    owner.apply_finite_venue(&supplemental, &broker, 4).unwrap();
    let paid = owner.simulation_receipt(&supplemental).unwrap().unwrap();
    let trade = owner.simulation_receipt(&fill).unwrap().unwrap();
    assert_eq!(paid.transaction(), trade.transaction());
    assert_eq!(paid.payload_fingerprint(), trade.payload_fingerprint());
    broker.acknowledge(&owner, supplemental.identity()).unwrap();
    assert!(broker.pending().is_empty());
    assert_eq!(owner.session().reconciling_venue_facts().count(), 0);
    assert_eq!(owner.session().sequence(), sequence + 1);
    let account = owner.session().account_snapshot().unwrap();
    assert_eq!(account["asset_balances"]["USDT"]["available"], "100.00");
    assert_eq!(account["asset_balances"]["BTC"]["available"], "1.000");
    assert_eq!(account["asset_balances"]["BNB"]["available"], "0.997");
    assert_eq!(account["fees_by_asset"]["BNB"], "0.003");
}

#[test]
fn matching_fee_with_bad_quality_remains_pending_while_a_later_valid_trade_applies() {
    assert_suspect_fee_allows_an_independent_trade(|report| {
        report["quality"] = json!(["UNVERIFIED"])
    });
}

#[test]
fn fee_with_wrong_venue_remains_pending_while_a_later_valid_trade_applies() {
    assert_suspect_fee_allows_an_independent_trade(|report| {
        report["payload"]["venue"] = json!("another-venue");
    });
}

fn assert_suspect_fee_allows_an_independent_trade(change: impl FnOnce(&mut Value)) {
    let setup = FeePort::new();
    let (mut owner, mut broker, command) = setup.start();
    let first = setup.trade(&command, 3, "0.200", Some("0.001"));
    broker.ingest(std::slice::from_ref(&first)).unwrap();
    owner.apply_finite_venue(&first, &broker, 3).unwrap();
    broker.acknowledge(&owner, first.identity()).unwrap();
    let sequence = owner.session().sequence();
    let before = owner.session().account_snapshot().unwrap();

    let mut report = setup.supplemental(&command, 4, &first, "0.001").record();
    change(&mut report);
    let supplemental = Fact::decode(&report).unwrap();
    broker.ingest(std::slice::from_ref(&supplemental)).unwrap();
    assert_eq!(
        owner
            .apply_finite_venue(&supplemental, &broker, 4)
            .unwrap_err()
            .0,
        "EXECUTION_SPOT_RECONCILING",
    );
    assert!(
        !owner
            .simulation_receipt(&supplemental)
            .is_ok_and(|receipt| receipt.is_some())
    );
    assert!(broker.acknowledge(&owner, supplemental.identity()).is_err());
    assert_eq!(broker.pending(), std::slice::from_ref(&supplemental));
    assert_eq!(owner.session().sequence(), sequence);
    assert_eq!(owner.session().account_snapshot().unwrap(), before);
    assert_buy_is_blocked(&mut owner, 4);
    assert_eq!(
        owner
            .session()
            .reconciling_venue_facts()
            .collect::<Vec<_>>(),
        [supplemental.identity()]
    );

    let later = setup.trade(&command, 5, "0.300", Some("0.002"));
    broker.ingest(std::slice::from_ref(&later)).unwrap();
    owner.apply_finite_venue(&later, &broker, 5).unwrap();
    broker.acknowledge(&owner, later.identity()).unwrap();
    assert_eq!(broker.pending(), std::slice::from_ref(&supplemental));
    assert_eq!(
        owner
            .session()
            .reconciling_venue_facts()
            .collect::<Vec<_>>(),
        [supplemental.identity()]
    );
    assert_eq!(owner.session().sequence(), sequence + 1);
    let account = owner.session().account_snapshot().unwrap();
    assert_eq!(account["asset_balances"]["USDT"]["frozen"], "50.00");
    assert_eq!(account["asset_balances"]["BTC"]["available"], "0.500");
    assert_eq!(account["fees_by_asset"]["BNB"], "0.003");
}
