use super::*;
use onlyalpha_broker::RuntimeReader;
use onlyalpha_wasm_host::broker_plugin::ReconciliationPhase;
use serde_json::{Value, json};

/// Materialize the actual Execution input for a venue fill using the original admission.
pub(crate) fn fill_input(
    scope: &Scope,
    records: &[onlyalpha_execution::Record],
    fact: &onlyalpha_broker::Fact,
) -> std::result::Result<Value, onlyalpha_runtime::Error> {
    use onlyalpha_domain::{base::OnlyDomainModel, calendar::OnlyTradingCalendar};
    let bad = |s: &str| onlyalpha_runtime::Error(s.into());
    let raw = fact.record();
    let body = &raw["payload"];
    let fill = &body["fill"];
    let order = &body["order"];
    let admit = records
        .iter()
        .map(|r| r.prepared().input())
        .find(|v| v["op"] == "ADMIT" && v["payload"]["order"] == *order)
        .ok_or_else(|| bad("MISSING_ORIGINAL_ADMISSION"))?;
    let spec = &admit["payload"];
    let req = &spec["request"];
    let instrument = &req["instrument_id"];
    let trade = &fill["trade_id"]["value"];
    let number = |v: &Value| {
        v.as_str()
            .and_then(|x| x.parse::<bigdecimal::BigDecimal>().ok())
            .ok_or_else(|| bad("INVALID_VENUE_DECIMAL"))
    };
    let gross = number(&fill["quantity"]["value"])? * number(&fill["price"]["value"])?;
    let currency = json!({"schema_version":1,"code":"USDT","precision":8,"currency_type":"CRYPTO"});
    let mut proof = scope.record();
    let instrument_key = onlyalpha_domain::identifiers::OnlyInstrumentId::from_record(instrument)
        .map_err(|_| bad("SETTLEMENT_INSTRUMENT"))?
        .to_string();
    proof.as_object_mut().unwrap().extend(json!({"schema_version":1,"cluster":"cluster","revision":"revision","instrument":instrument_key,"request":req["request_id"]["value"]}).as_object().unwrap().clone());
    let settlement: Value = serde_json::from_str(include_str!(
        "../../../../../test-data/settlement/common-v1.json"
    ))
    .unwrap();
    let calendar=OnlyTradingCalendar::from_record(&json!({"schema_version":1,"calendar_id":{"schema_version":1,"value":"controlled-spot-continuous"},"venue_id":instrument["venue"],"timezone":{"schema_version":1,"name":"UTC"},"sessions":[{"schema_version":1,"name":"continuous","opens_at":"00:00:00","closes_at":"00:00:00","session_type":"CONTINUOUS","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],"holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],"calendar_version":1,"effective_from":null,"effective_to":null})).map_err(|_|bad("SETTLEMENT_CALENDAR"))?;
    let mut p = json!({"schema_version":1,"order":order,"trade":trade,"venue_trade":fill["venue_trade_id"]["value"],"venue_order":fill["venue_order_id"]["value"],"quantity":fill["quantity"]["value"],"price":fill["price"]["value"],
                "fees":{"schema_version":1,"instruction":"controlled-fee","source_ref":"controlled-fee-source","policy":spec["fee_contract"]["binding"]["fingerprint"],"order":order,"trade":trade,"currency":currency,"charge_target":"0.00000000","rebate_target":"0.00000000"},
                "settlement":{"schema_version":1,"instruction":"controlled-settlement","source_ref":"controlled-settlement-source","order":order,"trade":trade,"currency":currency,"model":"CASH_SETTLEMENT","gross_notional":{"schema_version":1,"amount":gross.with_scale(8).to_plain_string(),"currency":currency},"rounding":"HALF_EVEN","calendar":calendar.to_record(),"policy":settlement["policy"]},
                "valuation":{"schema_version":1,"source_ref":"controlled-valuation-source","currency":currency,"mark":fill["price"]["value"]},
                "collateral":{"schema_version":1,"kind":"NONE","instruction":null,"close_allocation":null}});
    if req["order_type"] == "MARKET" {
        p["price_precision"] = fill["price"]["precision"].clone();
    }
    let sequence = records.len() as u64 + 1;
    for (field, family) in [
        ("fees", "ORDER_FEE_ACCRUAL"),
        ("settlement", "SETTLEMENT"),
        ("valuation", "VALUATION"),
    ] {
        let item = &mut p[field];
        item["source_ref"] = json!(format!("{family}/{}", fact.identity()));
        if field != "valuation" {
            item["instruction"] = json!(format!("{field}/{}", fact.identity()));
        }
        item["scope"] = proof.clone();
        item["family"] = json!(family);
        item["version"] = json!(sequence);
        item["as_of_sequence"] = json!(sequence);
        item["source_digest"] = json!(onlyalpha_broker::digest(item));
    }
    Ok(p)
}

#[test]
fn capacity_one_delivers_two_confirmed_fills_across_ack_and_reopen() {
    run_capacity(Scenario::Rest);
}

#[test]
fn capacity_one_replays_an_unacknowledged_websocket_fill_before_newer_raw_input() {
    run_capacity(Scenario::Stream);
}

#[test]
fn synchronization_recovers_an_orderless_balance_after_journal_append_failed() {
    run_capacity(Scenario::Balance);
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Rest,
    Stream,
    Balance,
}

struct JournalFailure {
    inner: storage::FileJournal,
    fail_next: Rc<Cell<bool>>,
}
impl onlyalpha_broker::Journal for JournalFailure {
    fn records(
        &self,
    ) -> std::result::Result<Vec<onlyalpha_broker::Record>, onlyalpha_broker::Error> {
        self.inner.records()
    }
    fn append(
        &mut self,
        intent: &onlyalpha_broker::AppendIntent,
    ) -> std::result::Result<(), onlyalpha_broker::Error> {
        if self.fail_next.replace(false) {
            return Err(onlyalpha_broker::Error::new(
                "CONTROLLED_JOURNAL_APPEND_FAILURE",
            ));
        }
        self.inner.append(intent)
    }
    fn matches_current_head(
        &self,
        head: &onlyalpha_broker::JournalPrefix,
    ) -> std::result::Result<bool, onlyalpha_broker::Error> {
        self.inner.matches_current_head(head)
    }
}
fn run_capacity(scenario: Scenario) {
    let p = artifact("onlyalpha_broker_binance_component.wasm");
    let v = artifact("onlyalpha_broker_binance_verifier.wasm");
    let sha = sha256_hex(&p);
    let vsha = sha256_hex(&v);
    let mut conf = config(8);
    conf.scope.runtime_kind = RuntimeKind::Live;
    conf.max_requests = 24;
    conf.max_response_bytes = 32768;
    let mut budget = limits();
    budget.requests = 24;
    budget.response_bytes = 32768;
    let session = |m: &WasmPluginManager| {
        install(
            m,
            (&p, &sha),
            (&v, &vsha),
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
    let root = temp();
    let clock = Arc::new(Clock(Instant::now(), Default::default()));
    let fail_next = Rc::new(Cell::new(false));
    let open = |m: &WasmPluginManager| {
        let s = session(m);
        let scope = s.scope().clone();
        let (journal, store) = storage::open(&s, &root, 512, 256 * 1024, 32).unwrap();
        let owner =
            runtime_owner::FileOwner::open(&root.join("runtime"), scope.clone(), journal.clone())
                .unwrap();
        let permit = Permit {
            scope,
            clock: clock.clone(),
            allow: Arc::new(AtomicBool::new(true)),
            in_callback: Arc::new(AtomicBool::new(false)),
        };
        let gateway = s
            .gateway(
                JournalFailure {
                    inner: journal,
                    fail_next: fail_next.clone(),
                },
                store,
                permit,
                1,
            )
            .unwrap();
        runtime_owner::assemble(owner, gateway, 2).unwrap()
    };
    let ws = peer::UserStream::new();
    let (venue, _witness) = peer::Venue::new_with_witness();
    venue.state.lock().unwrap().drop_response = true;
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let mut task = open(&manager);
    let mut scope_record = super::super::scope().record();
    scope_record["runtime_kind"] = json!("LIVE");
    let scope = Scope::decode(&scope_record).unwrap();
    let keys = Arc::new(
        BoundCredentials::new(
            Binding {
                access: Access::Trading,
                artifact_sha256: sha.clone(),
                scope,
                environment: onlyalpha_broker_binance::Environment::SpotTestnet,
                uid: 7,
                key_slot: "key@1".into(),
                secret_slot: "secret@1".into(),
            },
            "offline-test-key".into(),
            "offline-test-secret".into(),
        )
        .unwrap(),
    );
    let connect = |addr| {
        let keys = keys.clone();
        SpotTransport::new(
            SpotBinding {
                config: conf.clone(),
                access: BrokerAccess::Trading,
                credential_version: VERSION,
            },
            &sha,
            &ExplicitTlsRoots::new(vec![CA.into()]).unwrap(),
            clock.clone(),
            move |credential| {
                if credential == VERSION {
                    Ok(keys.clone())
                } else {
                    Err(denied())
                }
            },
            Addresses {
                rest: Some(venue.addr),
                websocket: Some(addr),
            },
        )
        .unwrap()
    };
    let mut driver = connect(ws.addr);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let sub = rt.block_on(async {
        let (reader, g) = task.execution_mut().verified_gateway_parts();
        let sub = g.subscribe(&mut driver, &*clock).await.unwrap();
        g.synchronize(&reader, sub.clone(), &mut driver, &*clock)
            .await
            .unwrap();
        sub
    });
    if scenario == Scenario::Balance {
        let (_, g) = task.execution_mut().verified_gateway_parts();
        let before = g.recovery_checkpoint().unwrap();
        ws.frames.send(Some(json!({"subscriptionId":sub.subscription,"event":{"e":"outboundAccountPosition","E":900,"B":[{"a":"USDT","f":"8.00","l":"2.00"}]}}))).unwrap();
        fail_next.set(true);
        assert!(
            rt.block_on(g.poll_subscription(&sub, &mut driver, &*clock))
                .unwrap_err()
                .to_string()
                .contains("CONTROLLED_JOURNAL_APPEND_FAILURE")
        );
        let after = g.recovery_checkpoint().unwrap();
        assert_eq!(before.journal_length, after.journal_length);
        assert_eq!(after.observation_length, before.observation_length + 1);
        assert!(g.pending_facts().unwrap().is_empty());
        drop(task);
        drop(manager);
        drop(driver);
        ws.finish();
        let ws = peer::UserStream::new();
        let mut driver = connect(ws.addr);
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let mut task = open(&manager);
        let (reader, g) = task.execution_mut().verified_gateway_parts();
        assert!(g.pending_facts().unwrap().is_empty());
        let next = rt.block_on(g.subscribe(&mut driver, &*clock)).unwrap();
        assert!(next.epoch > sub.epoch);
        let changed = rt
            .block_on(g.synchronize(&reader, next.clone(), &mut driver, &*clock))
            .unwrap_err();
        assert!(
            changed
                .to_string()
                .contains("WASM_BROKER_SYNCHRONIZATION_CHANGED"),
            "{changed}"
        );
        let waiting = rt
            .block_on(g.synchronize(&reader, next, &mut driver, &*clock))
            .unwrap_err();
        assert!(
            waiting
                .to_string()
                .contains("WASM_BROKER_SYNCHRONIZATION_PENDING"),
            "{waiting}"
        );
        let pending = g.pending_facts().unwrap();
        assert_eq!(pending.len(), 1);
        let row = pending[0].record();
        assert_eq!(row["kind"], "BALANCES");
        assert_eq!(row["payload"][0]["payload"]["ledger_cash"]["amount"], "10");
        assert_eq!(venue.state.lock().unwrap().writes, 0);
        ws.finish();
        venue.finish();
        fs::remove_dir_all(root).unwrap();
        return;
    }
    let TradingRunState::DispatchPending(dispatched) =
        task.run(|_, _| panic!("pending dispatch")).unwrap()
    else {
        panic!("missing dispatch")
    };
    let command = dispatched.command().clone();
    let (reader, g) = task.execution_mut().verified_gateway_parts();
    let state = rt.block_on(g.drive_pending(&reader, &mut driver, &*clock));
    assert!(state.is_err() || state.unwrap() == onlyalpha_broker::CommandState::Unknown);
    let fill = |id, qty| json!({"symbol":"BTCUSDT","orderId":71,"id":id,"time":3000,"qty":qty,"price":"10.00","isMaker":true,"isBuyer":true,"commission":"0","commissionAsset":"USDT"});
    {
        let mut orders = venue.state.lock().unwrap();
        assert_eq!(orders.writes, 1);
        orders.executed_quantity = Some("4".into());
        orders.trades = vec![fill(70, "1"), fill(71, "3")];
    }
    if scenario == Scenario::Stream {
        let client = venue.state.lock().unwrap().client.clone();
        for (id, qty, status) in [(70, "1", "PARTIALLY_FILLED"), (71, "3", "FILLED")] {
            ws.frames.send(Some(json!({"subscriptionId":sub.subscription,"event":{"e":"executionReport","E":3000,"s":"BTCUSDT","S":"BUY","o":"LIMIT","f":"GTC","p":"10.00","q":"4","c":client,"i":71,"x":"TRADE","X":status,"t":id,"T":3000,"l":qty,"L":"10.00","m":true}}))).unwrap();
            let polled = rt.block_on(g.poll_subscription(&sub, &mut driver, &*clock));
            if id == 70 {
                assert_eq!(polled.unwrap(), 1);
            } else {
                assert!(
                    polled
                        .unwrap_err()
                        .to_string()
                        .contains("BROKER_INBOUND_OVERFLOW")
                );
            }
        }
    }
    drop(task);
    drop(manager);
    let mut applied = vec![];
    for trade_id in ["BINANCE:BTCUSDT:70", "BINANCE:BTCUSDT:71"] {
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let mut task = open(&manager);
        assert!(matches!(
            task.run(|_, _| panic!("unsealed input")).unwrap(),
            TradingRunState::RecoveryRequired
        ));
        let (reader, g) = task.execution_mut().verified_gateway_parts();
        for prior in &applied {
            assert!(
                reader
                    .application_receipt(prior)
                    .unwrap()
                    .unwrap()
                    .matches(prior)
            );
        }
        if scenario == Scenario::Stream && applied.is_empty() {
            let head = g.pending_facts().unwrap();
            assert_eq!(head.len(), 1);
            assert_eq!(
                head[0].record()["payload"]["fill"]["venue_trade_id"]["value"],
                "BINANCE:BTCUSDT:70"
            );
        }
        let cut = g.recovery_checkpoint().unwrap();
        let discovered = rt.block_on(g.reconcile(
            &reader,
            &command,
            &cut,
            ReconciliationPhase::Discover,
            &mut driver,
            &*clock,
        ));
        if trade_id.ends_with(":71") {
            discovered.unwrap();
        } else {
            assert!(
                discovered
                    .unwrap_err()
                    .to_string()
                    .contains("BROKER_INBOUND_OVERFLOW")
            );
        }
        let pending = g.pending_facts().unwrap();
        assert_eq!(pending.len(), 1);
        let fact = pending[0].clone();
        assert_eq!(
            fact.record()["payload"]["fill"]["venue_trade_id"]["value"],
            trade_id
        );
        assert!(reader.application_receipt(&fact).unwrap().is_none());
        task.observe_recovery(fact.clone()).unwrap();
        let (reader, g) = task.execution_mut().verified_gateway_parts();
        assert!(
            reader
                .application_receipt(&fact)
                .unwrap()
                .unwrap()
                .matches(&fact)
        );
        let mut other = fact.record();
        other["session"] = json!("wrong-occurrence");
        let other = onlyalpha_broker::Fact::decode(&other).unwrap();
        assert_eq!(other.identity(), fact.identity());
        assert!(reader.application_receipt(&other).is_err());
        let first_journal = root.join("journal").join("00000000000000000001");
        let held = root.join("held-journal-record");
        fs::rename(&first_journal, &held).unwrap();
        let missing = reader.application_receipt(&fact);
        fs::rename(&held, &first_journal).unwrap();
        assert!(missing.is_err());
        assert!(
            reader
                .application_receipt(&fact)
                .unwrap()
                .unwrap()
                .matches(&fact)
        );
        assert!(g.pending_facts().unwrap().is_empty());
        applied.push(fact);
    }
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let mut task = open(&manager);
    let (reader, g) = task.execution_mut().verified_gateway_parts();
    for fact in &applied {
        assert!(
            reader
                .application_receipt(fact)
                .unwrap()
                .unwrap()
                .matches(fact)
        );
    }
    let cut = g.recovery_checkpoint().unwrap();
    assert_eq!(
        rt.block_on(g.reconcile(
            &reader,
            &command,
            &cut,
            ReconciliationPhase::Resolve,
            &mut driver,
            &*clock
        ))
        .unwrap(),
        onlyalpha_broker::CommandState::Resolved
    );
    drop(driver);
    ws.finish();
    let ws = peer::UserStream::new();
    let mut driver = connect(ws.addr);
    let next = rt.block_on(g.subscribe(&mut driver, &*clock)).unwrap();
    assert!(next.epoch > sub.epoch);
    rt.block_on(g.synchronize(&reader, next, &mut driver, &*clock))
        .unwrap();
    assert!(g.pending_facts().unwrap().is_empty());
    assert_eq!(venue.state.lock().unwrap().writes, 1);
    ws.finish();
    venue.finish();
    fs::remove_dir_all(root).unwrap();
}
