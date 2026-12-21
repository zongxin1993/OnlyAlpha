use super::*;
use crate::TradingRunError;
use onlyalpha_broker::{AccountPort, CommandState, Connection, ConnectionPort, MemoryBroker};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_execution::Error;

#[test]
fn next_open_cash_rejects_a_partial_observation_without_changing_the_accepted_prefix() {
    controlled_run(2, |request, replay, broker, policy| {
        let mut owner = controlled_owner(&request, replay, broker, policy);
        let mut venue = VirtualBroker::new(
            broker.scope().clone(),
            &request.venue.artifact,
            broker.initial_cash().clone(),
            &request.venue.settings,
        )
        .unwrap();
        let mut journal = MemoryBroker::new(
            broker.scope().clone(),
            venue.source_binding(),
            &request.venue.source,
            16,
        )
        .unwrap();
        journal.set_connection(venue.connect().unwrap());
        let ready = venue.authenticate().unwrap();
        assert_eq!(ready, Connection::Ready);
        venue.account(broker.scope()).unwrap();
        journal.set_connection(ready);
        journal.set_health(true, true, true);
        let bars = request.inputs.records();
        for (i, bar) in bars[..3].iter().enumerate() {
            let opening = bar.opening();
            venue
                .on_open(
                    bar.sequence(),
                    opening.event_ns().try_into().unwrap(),
                    opening.instrument_id(),
                    opening.price(),
                )
                .unwrap();
            if i < 2 {
                venue.on_bar(bar.sequence(), bar.bar()).unwrap();
            }
        }
        let opening = bars[2].opening();
        let (signal, intent) = signal_and_intent(&bars[1], &opening, OnlyOrderSide::Buy);
        owner.prepare_open(&opening, &signal).unwrap();
        let command = owner
            .admit(&intent, &OnlyTimestamp::from_unix_nanos(opening.event_ns()))
            .unwrap()
            .command
            .unwrap();
        assert_eq!(
            journal.dispatch(&owner, &mut venue, &command).unwrap(),
            CommandState::Known
        );
        let mut facts = venue.checkpoint()["facts"].take();
        assert_eq!(facts.as_array().unwrap().len(), 2);
        assert_eq!(facts[0]["kind"], "ACCEPTED");
        let accepted = Fact::decode(&facts[0]).unwrap();
        journal.ingest(std::slice::from_ref(&accepted)).unwrap();
        let observed = journal.original().observed(accepted.identity()).unwrap();
        owner.apply_observed(&observed).unwrap();
        journal.acknowledge(&owner, accepted.identity()).unwrap();

        // 在原派发和受理之后，只给 Broker 注入数量改成 1 的受控错误回报。
        assert_eq!(facts[1]["kind"], "TRADE");
        let quantity = &mut facts[1]["payload"]["fill"]["quantity"]["value"];
        assert_eq!(*quantity, "4");
        *quantity = json!("1");
        let partial = Fact::decode(&facts[1]).unwrap();
        journal.ingest(std::slice::from_ref(&partial)).unwrap();
        let observed = journal.original().observed(partial.identity()).unwrap();
        let before = owner.session().state().unwrap();
        let order = owner.session().order("cluster", command.order()).unwrap();
        assert_eq!(order["status"], "ACCEPTED");
        assert_eq!(order["filled_quantity"]["value"], "0");
        assert_eq!(owner.session().sequence(), 3);
        assert_eq!(
            owner.apply_observed(&observed).unwrap_err().0,
            "FINITE_FILL_TERMS"
        );
        assert_eq!(owner.session().sequence(), 3);
        assert_eq!(owner.session().state().unwrap(), before);
        assert_eq!(
            owner.session().order("cluster", command.order()).unwrap(),
            order
        );
        assert!(owner.simulation_receipt(&partial).unwrap().is_none());
        assert_eq!(journal.pending(), &[partial]);
        assert_eq!(
            owner.take_open_result().unwrap_err().0,
            "FINITE_OBSERVATION_FAILED"
        );
        let end = bars.last().unwrap().event_ns().try_into().unwrap();
        assert!(
            matches!(owner.finish(request.spec.initial_ns, end), Err(error) if error.0 == "FINITE_OBSERVATION_FAILED")
        );
    });
}

// 两条受控分钟线序列的前两次撮合相同。A 在第二次成交后的收盘结束，
// B 从这次收盘继续下一轮。完整输入绑定不同，只比较在此之前已知的经济字段。
fn completed(trades: usize) -> (Vec<u8>, Vec<Value>) {
    let mut result = None;
    let start = Instant::now();
    controlled_run(trades, |request, _, _, policy| {
        let prepared = start.elapsed();
        let create = Instant::now();
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_callback(request, Box::new(policy))
            .unwrap();
        let created = create.elapsed();
        assert_eq!(task.session().sequence(), 0);
        let running = Instant::now();
        task.run(|_, _| Ok(())).unwrap();
        let elapsed = running.elapsed();
        assert_history(task.session(), trades);
        let before = task.session().state().unwrap();
        let finish = Instant::now();
        let run = task.finish().unwrap();
        let finished = finish.elapsed();
        assert_completed(run.session(), trades);
        assert_eq!(run.session().state(), &before);
        assert_eq!(
            run.session().account_checkpoint()["state"],
            before["account"]
        );
        let prefix = run
            .execution_facts()
            .iter()
            .filter(|row| row["family"] == "OPEN" && row["body"]["status"] == "FILLED")
            .take(2)
            .map(|row| {
                let open = &row["body"];
                let fill = &open["venue_facts"][1]["payload"]["fill"];
                assert_eq!(open["execution_price"], fill["price"]);
                json!([
                    open["signal"]["source_sequence"],
                    open["signal"]["side"],
                    open["execution_price"]["value"],
                    fill["order_id"]["value"],
                    fill["trade_id"]["value"],
                    fill["quantity"]["value"]
                ])
            })
            .collect::<Vec<_>>();
        let encode = Instant::now();
        let bytes = run.completion_bytes().unwrap();
        timing(format_args!(
            "controlled_isolation_run trades={trades} prepare={prepared:?} create={created:?} run={elapsed:?} finish_and_replay={finished:?} encode={:?}",
            encode.elapsed()
        ));
        result = Some((bytes, prefix));
    });
    result.unwrap()
}

fn stopped_prefix(session: &Session) -> Vec<Value> {
    let book = assert_filled_prefix(session, 1);
    assert_eq!(book["position_accounts"][0]["snapshot"]["quantity"], "4");
    let account = session.account_snapshot().unwrap();
    assert_eq!(account["cash"], "9991.00");
    assert_eq!(account["fees"], "1.00");
    assert_eq!(account["market_value"], "8.00");
    assert_eq!(account["equity"], "9999.00");
    assert_eq!(account["reserved"], "0.00");
    session
        .retained_facts()
        .iter()
        .map(|event| event.record())
        .collect()
}

#[test]
fn fresh_callbacks_preserve_prefix_and_restart_identifiers_after_other_runs_and_failure() {
    // B → A → B → A 同时覆盖两个方向。每次都重新构造配置 5、输入、券商、策略及会话。
    let (b, extended) = completed(4);
    let (a, prefix) = completed(2);
    assert!(a != b);
    assert_eq!(
        prefix,
        [
            json!([
                2,
                "BUY",
                "2.00",
                "runtime-ORDER-000001",
                "virtual-trade-00000001",
                "4"
            ]),
            json!([
                3,
                "SELL",
                "3.00",
                "runtime-ORDER-000002",
                "virtual-trade-00000002",
                "4"
            ]),
        ]
    );
    assert_eq!(extended, prefix);
    assert!(completed(4).0 == b);
    assert!(completed(2).0 == a);

    controlled_run(2, |request, _, _, policy| {
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_callback(request, Box::new(policy))
            .unwrap();
        let mut bars = 0;
        let stopped = task.run(|_, outcome| {
            if matches!(outcome, EventOutcome::Market(_)) {
                bars += 1;
                if bars == 3 {
                    return Err(Error("STOP_AFTER_FIRST_BUY".into()));
                }
            }
            Ok(())
        });
        assert!(matches!(
            stopped, Err(TradingRunError::Consumption { error, event })
                if error.0 == "STOP_AFTER_FIRST_BUY" && matches!(event.as_ref(), TradingEvent::Market(_))
        ));
        assert_eq!(bars, 3);
        let before = stopped_prefix(task.session());
        let retry = task.run(|_, _| panic!("消费失败后不应再次派发事件"));
        let Err(TradingRunError::Source(error)) = retry else {
            panic!("消费失败后重跑应返回事件源错误，实际为 {retry:?}");
        };
        assert_eq!(error.0, "BACKTEST_REPLAY_MEMORY_NOT_RUNNING");
        assert_eq!(stopped_prefix(task.session()), before);
        let error = task.finish().err().expect("中途停止的回放不能完成");
        assert_eq!(error.0, "BACKTEST_REPLAY_MEMORY_INCOMPLETE");
    });
    assert!(completed(2).0 == a);

    // A 已买入并在第三根收盘产生卖出意图。在消费回调返回前，让独立的 B 完整运行。
    controlled_run(2, |request, _, _, policy| {
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_callback(request, Box::new(policy))
            .unwrap();
        let mut bars = 0;
        task.run(|_, outcome| {
            if matches!(outcome, EventOutcome::Market(_)) {
                bars += 1;
                if bars == 3 {
                    assert!(completed(4).0 == b);
                }
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(bars, 4);
        assert_history(task.session(), 2);
        let run = task.finish().unwrap();
        assert_completed(run.session(), 2);
        assert!(run.completion_bytes().unwrap() == a);
    });
    timing(format_args!(
        "controlled_isolation a_sha256={} b_sha256={} pid={}",
        onlyalpha_execution::digest(&a),
        onlyalpha_execution::digest(&b),
        std::process::id()
    ));
}

// 受控策略只改写本次返回的一处证据。下单、撮合、成交回报和记账均走原链路。
struct ChangedEvidence {
    policy: Box<dyn NextOpenPolicy>,
    admission: fn(&mut Value),
    fill: fn(&mut Value),
}

impl NextOpenPolicy for ChangedEvidence {
    fn binding(&self) -> Value {
        self.policy.binding()
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        size: &OnlyQuantity,
        ctx: &Value,
    ) -> Result<Value> {
        self.policy.analytical_entry_quote(price, size, ctx)
    }

    fn admission(&self, order: &Value, price: &OnlyPrice, ctx: &Value) -> Result<Value> {
        let mut result = self.policy.admission(order, price, ctx)?;
        (self.admission)(&mut result);
        Ok(result)
    }

    fn fill(
        &self,
        order: &Value,
        price: &OnlyPrice,
        size: &OnlyQuantity,
        ctx: &Value,
    ) -> Result<Value> {
        let mut result = self.policy.fill(order, price, size, ctx)?;
        (self.fill)(&mut result);
        Ok(result)
    }
}

#[test]
fn conflicting_market_evidence_stops_before_order_or_reservation() {
    // 与现货组件的成功响应一致，准入时明确返回空拒因。
    controlled_run(2, |request, _, _, policy| {
        let accepted = ChangedEvidence {
            policy: Box::new(policy),
            admission: |v| {
                let gross = v["notional"]["amount"].clone();
                let market = &mut v["market_provenance"];
                market["schema_version"] = json!(1);
                market["reason"] = Value::Null;
                // 受控两笔的 2.00 × 4 和 3.00 × 4 均无需舍入。
                market["exact_notional"] = gross;
            },
            fill: |_| {},
        };
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_callback(request, Box::new(accepted))
            .unwrap();
        task.run(|_, _| Ok(())).unwrap();
        assert_completed(task.finish().unwrap().session(), 2);
    });
    let changes: [fn(&mut Value); 8] = [
        |v| v["market_provenance"]["exact_notional"] = json!("8.001"),
        |v| v["market_provenance"]["schema_version"] = json!(2),
        |v| v["market_provenance"]["rules_snapshot"] = json!({"rule":"unbound"}),
        |v| v["market_provenance"]["reason"] = json!("REJECTED"),
        |v| v["reason"] = json!("REJECTED"),
        |v| v["market_provenance"]["time"] = json!(0),
        |v| v["market_provenance"]["cause"] = json!("other-signal"),
        |v| v["market_provenance"]["reference_price"] = json!(null),
    ];
    for change in changes {
        controlled_run(2, |request, _, _, policy| {
            let changed = ChangedEvidence {
                policy: Box::new(policy),
                admission: change,
                fill: |_| {},
            };
            let mut task = OnlyAlphaRuntime::new()
                .unwrap()
                .backtest_callback(request, Box::new(changed))
                .unwrap();
            let before = task.session().state().unwrap();
            let result = task.run(|_, _| Ok(()));
            assert!(
                matches!(result, Err(TradingRunError::Source(ref e))
                if e.0 == "BACKTEST_REPLAY_FINITE_ADMISSION"),
                "{result:?}"
            );
            assert_eq!(task.session().sequence(), 0);
            assert_eq!(task.session().state().unwrap(), before);
            assert!(task.finish().is_err());
        });
    }
}

#[test]
fn rejected_open_requires_the_bound_rules_and_unrounded_notional() {
    controlled_run(2, |request, _, _, policy| {
        let spec = request.spec;
        let mut binding = policy.binding();
        let snapshot = json!({"rule":"controlled","revision":1});
        binding["rules_snapshot"] = snapshot.clone();
        let model = NextOpenModel::new(
            &spec.policy_settings,
            binding,
            spec.initial_ns.into(),
            &spec.cluster,
        )
        .unwrap();
        let price = OnlyPrice::new("100.020000".parse().unwrap(), 6).unwrap();
        let quantity = OnlyQuantity::new("0.01000".parse().unwrap(), 5).unwrap();
        let ctx = json!({"cause":"signal","time":123});
        let admission = json!({
            "schema_version":1,"accepted":false,"reason":"MIN_NOTIONAL",
            "market_provenance":{
                "schema_version":1,"kind":"MODEL_RULE_DECISION","verdict":"MODEL_REJECT",
                "reference_policy":"MODEL_NEXT_OPEN","venue_acceptance_proven":false,
                "reference_price":price.to_record(),"exact_notional":"1.00020000000",
                "time":123,"cause":"signal","rules_snapshot":snapshot,"reason":"MIN_NOTIONAL"
            }
        });
        let check = |v: &Value| {
            model
                .market_rejection(&price, &quantity, &ctx, v)
                .map(|r| r == Some("MIN_NOTIONAL"))
        };
        assert!(check(&admission).unwrap());
        for incorrect in [
            "1.00",
            "1.0002.",
            "1.0002E+999999999",
            "1.0002.0",
            "01.0002",
        ] {
            let mut changed = admission.clone();
            changed["market_provenance"]["exact_notional"] = json!(incorrect);
            assert!(check(&changed).is_err(), "{incorrect}");
        }
        let mut foreign = admission.clone();
        foreign["market_provenance"]["rules_snapshot"]["revision"] = json!(2);
        assert!(check(&foreign).is_err());
        for key in [
            "rules_snapshot",
            "exact_notional",
            "time",
            "cause",
            "reference_price",
            "schema_version",
            "reason",
        ] {
            let mut incomplete = admission.clone();
            incomplete["market_provenance"]
                .as_object_mut()
                .unwrap()
                .remove(key)
                .unwrap();
            assert!(check(&incomplete).is_err(), "{key}");
        }
    });
}

#[test]
fn contradictory_rejection_cannot_be_recorded_as_a_market_decision() {
    let original = fixtures::parts("100.00", true, &["1.00", "5.00", "8.00"]);
    let completed = original.run().unwrap();
    let rejected = completed
        .execution_facts()
        .iter()
        .find(|row| row["family"] == "OPEN" && row["body"]["status"] == "REJECTED")
        .unwrap();
    assert_eq!(rejected["body"]["reason"], "CONTROLLED_MODEL_REJECTION");
    assert_eq!(
        completed.session().economic_result()["execution"]["trade_count"],
        0
    );
    let changed = ChangedEvidence {
        policy: original.policy(),
        admission: |v| v["market_provenance"]["reason"] = json!("OTHER_REASON"),
        fill: |_| {},
    };
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_callback(original.request(), Box::new(changed))
        .unwrap();
    let result = task.run(|_, _| Ok(()));
    assert!(
        matches!(result, Err(TradingRunError::Source(ref e))
        if e.0 == "BACKTEST_REPLAY_FINITE_ADMISSION"),
        "{result:?}"
    );
    assert_eq!(task.session().sequence(), 0);
    assert!(task.finish().is_err());
}

#[test]
fn invalid_fill_version_preserves_only_the_accepted_order() {
    controlled_run(2, |request, _, _, policy| {
        let changed = ChangedEvidence {
            policy: Box::new(policy),
            admission: |_| {},
            fill: |v| v["schema_version"] = json!(2),
        };
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_callback(request, Box::new(changed))
            .unwrap();
        let result = task.run(|_, _| Ok(()));
        assert!(
            matches!(result, Err(TradingRunError::Processing { ref error, .. })
            if error.0 == "BACKTEST_REPLAY_FINITE_FILL_EVIDENCE"),
            "{result:?}"
        );
        let session = task.session();
        assert_eq!(session.sequence(), 3);
        let order = session.order("cluster", "runtime-ORDER-000001").unwrap();
        assert_eq!(order["status"], "ACCEPTED");
        assert_eq!(order["filled_quantity"]["value"], "0");
        assert_eq!(session.account_snapshot().unwrap()["cash"], "10000.00");
        assert!(task.finish().is_err());
    });
}

struct CountedQuotes {
    policy: Box<dyn NextOpenPolicy>,
    calls: std::rc::Rc<std::cell::Cell<usize>>,
}

impl NextOpenPolicy for CountedQuotes {
    fn binding(&self) -> Value {
        self.policy.binding()
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value> {
        self.calls.set(self.calls.get() + 1);
        self.policy.analytical_entry_quote(price, quantity, context)
    }

    fn admission(&self, order: &Value, price: &OnlyPrice, context: &Value) -> Result<Value> {
        self.policy.admission(order, price, context)
    }

    fn fill(
        &self,
        order: &Value,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value> {
        self.policy.fill(order, price, quantity, context)
    }
}

#[test]
fn next_open_rejects_analysis_before_baseline_quote() {
    use crate::trading::backtest::BacktestAttributionSelection;

    let original = fixtures::parts(
        "100.00",
        false,
        &["1.00", "5.00", "8.00", "1.00", "1.00", "4.00"],
    );
    assert_eq!(original.spec.configuration.record()["schema_version"], 2);
    for attribution in [true, false] {
        let finish = |request: BacktestRequest<'_>, policy: Box<dyn NextOpenPolicy>| {
            let bars = request.inputs.records();
            let calls = std::rc::Rc::new(std::cell::Cell::new(0));
            let counted = CountedQuotes {
                policy,
                calls: calls.clone(),
            };
            let mut task = OnlyAlphaRuntime::new()
                .unwrap()
                .backtest_callback(request, Box::new(counted))
                .unwrap();
            task.run(|_, _| Ok(())).unwrap();
            assert_eq!(calls.get(), 0);
            let result = if attribution {
                let selection = BacktestAttributionSelection::new(
                    bars[1].identity(),
                    bars.last().unwrap().identity(),
                )
                .unwrap();
                task.finish_with_attribution(selection)
            } else {
                task.finish_with_position_cycles()
            };
            (result, calls.get())
        };
        controlled_run(2, |request, _, _, policy| {
            let (result, calls) = finish(request, Box::new(policy));
            assert_eq!(
                result.err().unwrap().0,
                "BACKTEST_REPLAY_EXECUTION_NEXT_OPEN_ATTRIBUTION_UNSUPPORTED"
            );
            assert_eq!(calls, 0);
        });
        let (result, calls) = finish(original.request(), original.policy());
        let completed = result.unwrap();
        // 默认的 required_baseline_quote 和独立复核各调用一次 analytical_entry_quote。
        assert_eq!(calls, 2);
        assert_eq!(completed.attribution_window().is_some(), attribution);
        assert_eq!(completed.position_cycles().is_some(), !attribution);
    }
}
