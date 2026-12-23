use super::*;
use crate::{
    EventOutcome, OnlyAlphaRuntime, TradingEvent,
    trading::{
        backtest::{
            BacktestRequest, BoundCallbackBacktest, ExecutionBinding, SingleInstrumentReplay,
            Source,
        },
        callback::FrozenFactor,
    },
};
use onlyalpha_broker_virtual::NextOpenBroker;
use onlyalpha_domain::{
    calendar::OnlyTradingCalendar, instrument::OnlyInstrument, market::OnlyBar,
};
use onlyalpha_strategy::{
    callback::StrategySchedule,
    definition::{FactorBinding, StrategyDefinition},
};
use std::{
    io::Write,
    time::{Duration, Instant},
};

#[path = "finite_cash_isolation.rs"]
mod isolation;

// 让成功用例的计时也能被采集，保留测试入口对标准输出的逐行校验。
fn timing(line: std::fmt::Arguments<'_>) {
    writeln!(std::io::stderr().lock(), "{line}").unwrap();
}

// 受控 UTC 分钟线，起点为 2025-01-06 01:30。预热后首个收盘价为 3，触发下一开盘买入。
// 每周期按 2 买 4 股，按 3 卖 4 股。无滑点，T+0，每笔固定费用 1。最后收盘持平，不再发单。
fn controlled_run(
    trades: usize,
    execute: impl FnOnce(
        BacktestRequest<'_>,
        &SingleInstrumentReplay,
        &NextOpenBroker,
        fixtures::Policy,
    ),
) {
    let fixture = fixtures::parts("10000.00", false, &["3.00", "3.00"]);
    let bars: Vec<_> = (0..trades + 2)
        .map(|i| {
            let price = if i >= 2 && i % 2 == 0 { "2.00" } else { "3.00" };
            let mut bar = bar_support::bar(i as u64 + 1, price).to_record();
            bar["trading_day"] = json!(&bar["bar_start"].as_str().unwrap()[..10]);
            if i == trades + 1 {
                bar["close"]["value"] = json!("2.50");
                bar["low"]["value"] = json!("2.50");
            }
            OnlyBar::from_record(&bar).unwrap()
        })
        .collect();
    let source = Source::new(
        fixture.inputs.records()[0].source(),
        &onlyalpha_execution::digest(format!("controlled-next-open-{trades}").as_bytes()),
        &"2".repeat(64),
        "recorded",
        0,
        bars.len() as u64,
    )
    .unwrap();
    let start = OnlyTimestamp::from_datetime(*bars[1].bar_start());
    let replay = SingleInstrumentReplay::new(source, bars, &start).unwrap();
    let factors = [FrozenFactor {
        revision: onlyalpha_execution::digest(b"controlled-close"),
        expression: crate::NamedFactorExpr::compile("mean", "$close").unwrap(),
    }];
    let strategy = fixtures::Strategy {
        definition: StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "8".repeat(64),
            [(
                "mean".into(),
                FactorBinding {
                    revision: factors[0].revision.clone(),
                    expression_sha256: factors[0].expression_sha256(),
                },
            )]
            .into(),
            Default::default(),
            fixture.strategy.definition.input().clone(),
        )
        .unwrap(),
    };
    let currency = &fixture.spec.configuration.record()["currency"];
    let mut instrument = serde_json::from_str::<Value>(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap()["record"]
        .clone();
    instrument["quote_currency"] = currency.clone();
    instrument["settlement_currency"] = currency.clone();
    let instrument = OnlyInstrument::from_record(&instrument).unwrap();
    let generation = "a".repeat(64);
    let scope = Scope::backtest(
        &"engine".parse().unwrap(),
        &"runtime".parse().unwrap(),
        &"gateway".parse().unwrap(),
        &"account".parse().unwrap(),
        &generation,
    )
    .unwrap();
    let balance = OnlyMoney::new(
        "10000.00".parse().unwrap(),
        OnlyCurrency::from_record(currency).unwrap(),
    )
    .unwrap();
    let broker = NextOpenBroker::new(
        scope,
        &fixture.venue.artifact,
        balance,
        "1".parse().unwrap(),
        "1".parse().unwrap(),
    )
    .unwrap();
    let configuration = RunConfiguration::next_open_cash_backtest(
        broker.scope(),
        &instrument,
        broker.initial_cash(),
        &fixture.spec.cluster.parse().unwrap(),
        broker.initial_cash(),
        &strategy.definition,
    )
    .unwrap();
    assert_eq!(configuration.record()["schema_version"], 5);
    let policy = fixtures::Policy {
        cfg: configuration.record().clone(),
        denied: false,
    };
    let calendar =
        OnlyTradingCalendar::from_record(&fixture.spec.policy_settings["calendar"]).unwrap();
    let bound = BoundCallbackBacktest::new(
        &replay,
        &broker,
        configuration,
        &calendar,
        &OnlyQuantity::new("4".parse().unwrap(), 0).unwrap(),
        &generation,
        &strategy,
        &policy,
    )
    .unwrap();
    execute(bound.request(&factors).unwrap(), &replay, &broker, policy);
}

fn assert_flat(account: &Value, trades: usize) {
    let cash = format!("{}.00", 10_000 + trades);
    assert_eq!(account["cash"], cash);
    assert_eq!(account["equity"], cash);
    assert_eq!(account["realized_pnl"], format!("{}.00", 2 * trades));
    assert_eq!(account["fees"], format!("{trades}.00"));
    for key in ["reserved", "market_value", "unrealized_pnl"] {
        assert_eq!(account[key], "0.00", "{key}");
    }
    assert_eq!(account["flags"], json!([]));
}

fn assert_filled_prefix(session: &Session, trades: usize) -> Value {
    let facts = session.retained_facts();
    // 每个开平周期有九条事实。单独一次买入还包含收盘估值。
    assert_eq!(facts.len(), trades / 2 * 9 + trades % 2 * 5);
    assert_eq!(session.sequence(), facts.len() as u64);
    assert!(session.pending_events().unwrap().is_empty());
    assert!(session.reconciling_venue_facts().next().is_none());
    for (index, event) in facts.iter().enumerate() {
        assert_eq!(event.sequence(), index as u64 + 1);
    }
    let mut events = facts.iter().map(|event| event.input());
    for n in 1..=trades {
        let buy = n % 2 == 1;
        let id = format!("runtime-ORDER-{n:06}");
        let venue = format!("virtual-order-{n:08}");
        let order = session.order("cluster", &id).unwrap();
        assert_eq!(order["order_id"]["value"], id);
        assert_eq!(
            order["client_order_id"]["value"],
            format!("runtime-CLIENT-{n:06}")
        );
        assert_eq!(order["venue_order_id"]["value"], venue);
        assert_eq!(order["status"], "FILLED");
        assert_eq!(order["filled_quantity"]["value"], "4");
        let admit = events.next().unwrap();
        let submit = events.next().unwrap();
        let accept = events.next().unwrap();
        let fill = events.next().unwrap();
        for (event, op) in [
            (admit, "ADMIT"),
            (submit, "SUBMISSION"),
            (accept, "ACCEPT"),
            (fill, "FILL"),
        ] {
            assert_eq!(event["op"], op);
            assert_eq!(event["payload"]["order"], id);
            assert_eq!(event["time"], admit["time"]);
        }
        assert_eq!(
            admit["payload"]["request"]["side"],
            if buy { "BUY" } else { "SELL" }
        );
        assert_eq!(submit["payload"]["outcome"], "DISPATCHED");
        for (event, kind, seq) in [(accept, "ACCEPTED", 2 * n - 1), (fill, "TRADE", 2 * n)] {
            let record = &event["broker_record"];
            assert_eq!(record["kind"], kind);
            assert_eq!(record["source_sequence"], seq);
            assert_eq!(record["update_id"], format!("virtual-update-{seq:08}"));
            assert_eq!(record["ts_event"], admit["time"]);
        }
        assert_eq!(accept["payload"]["venue_order"], venue);
        let payload = &fill["payload"];
        let original = &fill["broker_record"]["payload"]["fill"];
        assert_eq!(payload["trade"], format!("virtual-trade-{n:08}"));
        assert_eq!(
            payload["venue_trade"],
            format!("virtual-venue-trade-{n:08}")
        );
        assert_eq!(payload["venue_order"], venue);
        for field in ["trade", "order", "venue_order", "venue_trade"] {
            assert_eq!(payload[field], original[format!("{field}_id")]["value"]);
        }
        assert_eq!(payload["quantity"], "4");
        assert_eq!(original["quantity"]["value"], payload["quantity"]);
        assert_eq!(original["price"]["value"], payload["price"]);
        assert_eq!(
            decimal(&payload["price"]).unwrap(),
            if buy { "2" } else { "3" }.parse().unwrap()
        );
        assert_eq!(payload["fees"]["charge_target"], "1.00");
        assert_eq!(payload["fees"]["rebate_target"], "0.00");
        assert_eq!(
            payload["settlement"]["gross_notional"]["amount"],
            if buy { "8.00" } else { "12.00" }
        );
        if buy {
            let valuation = events.next().unwrap();
            assert_eq!(valuation["op"], "VALUATION");
            assert_eq!(valuation["payload"]["marks"][0]["mark"], "2.00");
            assert!(valuation["time"].as_u64().unwrap() > admit["time"].as_u64().unwrap());
        }
    }
    assert!(events.next().is_none());
    let book = session.position_order_view().unwrap();
    assert_eq!(book["orders"].as_object().unwrap().len(), trades);
    assert_eq!(book["active_order_ids"], json!([]));
    book
}

fn assert_history(session: &Session, trades: usize) {
    assert_eq!(trades % 2, 0);
    let book = assert_filled_prefix(session, trades);
    for allocation in book["position_allocations"].as_array().unwrap() {
        assert!(
            decimal(&allocation["snapshot"]["quantity"])
                .unwrap()
                .is_zero()
        );
    }
    let account = session.account_snapshot().unwrap();
    assert_flat(&account, trades);
    assert_eq!(account["status"], "ACTIVE");
    assert_eq!(account["trade_available"], account["cash"]);
    assert_eq!(account["withdrawable"], account["cash"]);
    for key in ["reserved_margin", "unsettled"] {
        assert_eq!(account[key], "0.00");
    }
}

fn assert_completed(session: &CompletedSession, trades: usize) {
    assert_eq!(session.account_checkpoint()["schema_version"], 6);
    let result = session.economic_result();
    assert_eq!(result["run"]["status"], "COMPLETED");
    assert_eq!(result["closure"]["complete"], true);
    assert_eq!(result["reconciliation"]["status"], "MATCHED");
    assert_eq!(result["diagnostics"], json!([]));
    assert_eq!(result["execution"]["trade_count"], trades);
    assert_eq!(result["execution"]["order_count"], trades);
    assert_eq!(result["orders"].as_array().unwrap().len(), trades);
    assert_eq!(result["trades"].as_array().unwrap().len(), trades);
    assert_flat(&result["final_account"], trades);
    let ledgers = result["final_ledgers"].as_array().unwrap();
    assert_eq!(ledgers.len(), 1);
    assert_flat(&ledgers[0], trades);
    assert_eq!(ledgers[0]["net_pnl"], format!("{trades}.00"));
}

#[test]
fn callback_keeps_500_then_513_closed_cycles_in_one_session() {
    const TRADES: usize = 1_026;
    let start = Instant::now();
    controlled_run(TRADES, |request, _, _, policy| {
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_callback(request, Box::new(policy))
            .unwrap();
        let prepared = start.elapsed();
        let mut active = None;
        let mut trades = 0usize;
        let mut bars = 0usize;
        let running = Instant::now();
        task.run(|event, outcome| {
            match (event, outcome) {
                (TradingEvent::Venue(fact), EventOutcome::VenueObserved) => {
                    let id = fact.order().unwrap();
                    match fact.record()["kind"].as_str() {
                        Some("ACCEPTED") => {
                            assert!(active.replace(id.to_owned()).is_none());
                        }
                        Some("TRADE") => {
                            assert_eq!(active.take().as_deref(), Some(id));
                            trades += 1;
                        }
                        kind => panic!("未预期的场所回报 {kind:?}"),
                    }
                }
                (TradingEvent::Market(_), EventOutcome::Market(_)) => {
                    assert!(active.is_none());
                    assert_eq!(trades, bars.saturating_sub(1));
                    bars += 1;
                }
                _ => panic!("受控交易出现未决派发"),
            }
            Ok(())
        })
        .unwrap();
        let elapsed = running.elapsed();
        assert_eq!(trades, TRADES);
        assert_eq!(bars, TRADES + 2);
        let check = Instant::now();
        assert_history(task.session(), TRADES);
        let history = check.elapsed();
        let finish = Instant::now();
        let run = task.finish().unwrap();
        let replay = finish.elapsed();
        let check = Instant::now();
        assert_completed(run.session(), TRADES);
        let mut closes = run
            .execution_facts()
            .iter()
            .filter(|v| v["family"] == "BAR")
            .map(|v| &v["body"]);
        assert_eq!(closes.next().unwrap()["policy"]["status"], "WARMUP");
        // 第 1,000 笔后继续交易，不结束或重建会话。逐个收盘独立核算现金和权益。
        for n in 0..=TRADES {
            let bar = closes.next().unwrap();
            let input = &bar["raw_signal"]["input"];
            let holding = n % 2 == 1;
            let cash = 10_000 + 2 * (n / 2) - if holding { 9 } else { 0 };
            let equity = cash + if holding { 8 } else { 0 };
            assert_eq!(bar["source_sequence"], n + 2);
            assert_eq!(
                decimal(&input["account"]["cash_available"]).unwrap(),
                cash.to_string().parse().unwrap()
            );
            assert_eq!(
                decimal(&input["account"]["total_equity"]).unwrap(),
                equity.to_string().parse().unwrap()
            );
            assert_eq!(input["open_orders"], json!([]));
            if holding {
                assert_eq!(input["position"]["quantity"], "4");
            } else {
                assert!(input["position"].is_null());
            }
            if n == TRADES {
                assert_eq!(bar["policy"]["status"], "HOLD");
            } else {
                assert_eq!(
                    bar["policy"]["signal"]["side"],
                    if holding { "SELL" } else { "BUY" }
                );
            }
            if matches!(n, 1_000 | TRADES) {
                timing(format_args!(
                    "controlled_callback trades={n} cycles={} cash={cash} equity={equity}",
                    n / 2
                ));
            }
        }
        assert!(closes.next().is_none());
        timing(format_args!(
            "controlled_callback trades={TRADES} prepare={prepared:?} run={elapsed:?} history={history:?} finish_and_replay={replay:?} check={:?} total={:?}",
            check.elapsed(),
            start.elapsed()
        ));
    });
}

fn controlled_binding(
    request: &BacktestRequest<'_>,
    replay: &SingleInstrumentReplay,
    policy: &fixtures::Policy,
) -> (ExecutionBinding, NextOpenModel) {
    let spec = request.spec;
    let frozen = ExecutionBinding::new(
        &spec.configuration,
        &spec.policy_settings,
        spec.initial_ns,
        &spec.cluster,
        &policy.binding(),
        request.venue,
        replay.panel(),
    )
    .unwrap();
    let model = NextOpenModel::new(
        &spec.policy_settings,
        policy.binding(),
        spec.initial_ns.into(),
        &spec.cluster,
    )
    .unwrap();
    (frozen, model)
}

#[test]
fn next_open_rejects_resealed_incomplete_execution_binding() {
    controlled_run(2, |request, replay, _, policy| {
        let spec = request.spec;
        let (frozen, model) = controlled_binding(&request, replay, &policy);
        let pin = request.inputs.fingerprint();
        let open = |run: &Value, record: &Value| {
            onlyalpha_execution::WorkingState::for_next_open(
                spec.configuration.record().clone(),
                run,
                record,
                &pin,
                &model.binding(),
            )
        };
        let original = spec.binding.record();
        let check = |record: &Value| {
            let mut resealed = original.clone();
            resealed["execution"] = json!(crate::session::fingerprint(record));
            assert_ne!(&resealed, original);
            assert!(open(&resealed, record).is_err());
        };
        assert_eq!(open(original, frozen.record()).unwrap().sequence(), 0);
        for (path, key) in [
            ("", "initial_ns"),
            ("", "panel"),
            ("/panel", "content"),
            ("/panel", "snapshot"),
            ("/panel", "warmup"),
            ("/policy_settings", "instrument"),
            ("/policy_settings", "calendar"),
            ("/policy_settings/policy", "quantity"),
            ("/policy_settings/policy", "end_ns"),
            ("/venue", "source"),
        ] {
            let mut record = frozen.record().clone();
            let parent = record.pointer_mut(path).unwrap().as_object_mut().unwrap();
            assert!(parent.remove(key).is_some());
            check(&record);
        }
        for key in ["buy_multiplier", "sell_multiplier"] {
            let mut record = frozen.record().clone();
            for path in ["/venue/settings/matching", "/policy_settings/policy"] {
                let parent = record.pointer_mut(path).unwrap().as_object_mut().unwrap();
                assert!(parent.remove(key).is_some());
            }
            let venue = crate::trading::backtest::FrozenVenue {
                artifact: request.venue.artifact.clone(),
                source: request.venue.source.clone(),
                settings: record["venue"]["settings"].clone(),
            };
            let error = ExecutionBinding::new(
                &spec.configuration,
                &record["policy_settings"],
                spec.initial_ns,
                &spec.cluster,
                &policy.binding(),
                &venue,
                replay.panel(),
            )
            .unwrap_err();
            assert_eq!(error.0, "BACKTEST_REPLAY_MEMORY_VENUE_MODEL");
            check(&record);
            for invalid in [Value::Null, json!("0"), json!(1)] {
                record["venue"]["settings"]["matching"][key] = invalid.clone();
                record["policy_settings"]["policy"][key] = invalid;
                check(&record);
            }
        }
        for (path, value) in [
            ("/initial_ns", json!("01")),
            ("/initial_ns", json!("-1")),
            (
                "/initial_ns",
                frozen.record()["policy_settings"]["policy"]["end_ns"].clone(),
            ),
            ("/panel/content", json!("bad")),
            ("/panel/warmup", json!(-1)),
            ("/panel/warmup", json!(65_536)),
            ("/policy_settings/policy/quantity/value", json!("0")),
            ("/policy_settings/policy/quantity/precision", json!(1)),
        ] {
            let mut record = frozen.record().clone();
            *record.pointer_mut(path).unwrap() = value;
            check(&record);
        }
        for path in ["", "/panel", "/policy_settings", "/venue/settings/matching"] {
            let mut record = frozen.record().clone();
            record.pointer_mut(path).unwrap()["unexpected"] = Value::Null;
            check(&record);
        }
        let mut wrong = original.clone();
        wrong["strategy_definition"] = json!("6".repeat(64));
        assert!(open(&wrong, frozen.record()).is_err());
        let mut extra = original.clone();
        extra["unexpected"] = Value::Null;
        assert!(open(&extra, frozen.record()).is_err());
        assert_eq!(open(original, frozen.record()).unwrap().sequence(), 0);
    });
}

fn controlled_owner(
    request: &BacktestRequest<'_>,
    replay: &SingleInstrumentReplay,
    broker: &NextOpenBroker,
    policy: fixtures::Policy,
) -> FiniteSessionOwner {
    let spec = request.spec;
    let (frozen, model) = controlled_binding(request, replay, &policy);
    let session = Session::for_next_open(
        &spec.configuration,
        &spec.binding,
        frozen.record(),
        &request.inputs.fingerprint(),
        &model.binding(),
    )
    .unwrap();
    FiniteSessionOwner::new(session, broker.scope().clone(), model, Box::new(policy)).unwrap()
}

#[derive(Default)]
struct Stage {
    calls: usize,
    total: Duration,
    slowest: Duration,
    bar: u64,
}

impl Stage {
    fn observe(&mut self, elapsed: Duration, bar: u64) {
        self.calls += 1;
        self.total += elapsed;
        if self.calls == 1 || elapsed > self.slowest {
            self.slowest = elapsed;
            self.bar = bar;
        }
    }
}

// 独立测量受控交易内核，不产生正式单日 Worker 请求、回放正文或发布证据。
// 由原受信构造绑定的同一会话持续执行，耗时分开记录，不把中途历史核对计入事件处理。
#[test]
fn finite_cash_kernel_measures_1000_2000_4000_trades_in_one_session() {
    let start = Instant::now();
    controlled_run(4_000, |request, replay, broker, policy| {
        let spec = request.spec;
        let mut owner = controlled_owner(&request, replay, broker, policy);
        let mut venue = MemoryVirtualActor::new(
            broker.scope().clone(),
            &request.venue.artifact,
            broker.initial_cash().clone(),
            &request.venue.settings,
            &request.venue.source,
        )
        .unwrap();
        venue.connect().unwrap();
        venue.authenticate().unwrap();
        let binding = json!({
            "policy":spec.policy_settings,
            "strategy":{"cluster":spec.cluster,"revision":spec.configuration.record()["profiles"][&spec.cluster]["revision"]},
            "opening_profile":{"schema_version":1,"kind":"OPEN_CLOSE_V1"},
        });
        let bars = request.inputs.records();
        let prepared = start.elapsed();
        let mut elapsed = Duration::ZERO;
        let mut slowest = (Duration::ZERO, 0);
        let mut trades = 0usize;
        let mut previous_trades = 0;
        let mut previous_facts = 0;
        let mut interval = Duration::ZERO;
        let mut active_checks = Duration::ZERO;
        let mut interval_slowest = (Duration::ZERO, 0);
        let mut stages = std::collections::BTreeMap::<&str, Stage>::new();
        for (i, bar) in bars.iter().enumerate() {
            let mut active_check = Duration::ZERO;
            let tick = Instant::now();
            let mut last = tick;
            let mut mark = |name: &'static str| {
                if i >= 2 {
                    let now = Instant::now();
                    stages
                        .entry(name)
                        .or_default()
                        .observe(now - last, bar.sequence());
                    last = Instant::now();
                }
            };
            let opening = bar.opening();
            venue
                .on_open(
                    bar.sequence(),
                    opening.event_ns().try_into().unwrap(),
                    opening.instrument_id(),
                    opening.price(),
                )
                .unwrap();
            if i >= 2 {
                mark("open");
                let prior = &bars[i - 1];
                let side = if prior.bar().close().value() > &"2.5".parse().unwrap() {
                    OnlyOrderSide::Buy
                } else {
                    OnlyOrderSide::Sell
                };
                let (signal, intent) = signal_and_intent(prior, &opening, side);
                owner.prepare_open(&opening, &signal).unwrap();
                mark("prepare");
                let admission = owner
                    .admit(&intent, &OnlyTimestamp::from_unix_nanos(opening.event_ns()))
                    .unwrap();
                let Some(command) = admission.command else {
                    panic!("第 {} 笔未获受理 {:?}", i - 1, owner.take_open_result());
                };
                mark("admit");
                let check = Instant::now();
                assert_eq!(
                    owner.session().current_exposure_book().unwrap()["active_order_ids"],
                    json!([format!("runtime-ORDER-{:06}", i - 1)])
                );
                active_check = check.elapsed();
                mark("active_check");
                apply_command(&mut owner, &mut venue, &command, &mut mark);
                assert_eq!(owner.take_open_result().unwrap()["status"], "FILLED");
                trades += 1;
            }
            mark("result");
            venue.on_bar(bar.sequence(), bar.bar()).unwrap();
            mark("bar");
            owner.valuation(&binding, bar).unwrap();
            mark("valuation");
            let drained = owner.drain_events().unwrap().len();
            mark("drain");
            let step = tick.elapsed();
            elapsed += step;
            if step > slowest.0 {
                slowest = (step, bar.sequence());
            }
            assert_eq!(trades, i.saturating_sub(1));
            if trades == 0 {
                assert_eq!(drained, 0);
                if i == 1 {
                    timing(format_args!(
                        "controlled_kernel pretrade_bars=2 run={elapsed:?}"
                    ));
                }
                continue;
            }
            assert_eq!(drained, 4 + trades % 2);
            // 原累计计时保留活动订单断言。区间只扣除这次测试侧查询和断言。
            let net = step
                .checked_sub(active_check)
                .expect("计时异常，活动订单断言耗时超过单根行情耗时");
            interval += net;
            active_checks += active_check;
            if net > interval_slowest.0 {
                interval_slowest = (net, bar.sequence());
            }
            if matches!(trades, 2 | 1_000 | 1_026 | 2_000 | 4_000) {
                let check = Instant::now();
                assert!(venue.pending().is_empty());
                assert_history(owner.session(), trades);
                timing(format_args!(
                    "controlled_kernel trades={trades} bars={} facts={} prepare={prepared:?} run={elapsed:?} ns_per_trade={} slowest_bar={} slowest={:?} history={:?}",
                    i + 1,
                    owner.session().sequence(),
                    elapsed.as_nanos() / trades as u128,
                    slowest.1,
                    slowest.0,
                    check.elapsed()
                ));
            }
            if matches!(trades, 1_000 | 2_000 | 4_000) {
                // 与 Session 执行输入字节预算同口径。只在区间结束后量取新增原件。
                let measure = Instant::now();
                let count = trades - previous_trades;
                let facts = owner.session().retained_facts();
                let added = &facts[previous_facts..];
                assert_eq!(added.len(), count / 2 * 9);
                let input_bytes: usize = added
                    .iter()
                    .map(|event| onlyalpha_json::compact_len(event.input()))
                    .sum();
                timing(format_args!(
                    "controlled_kernel_interval first_trade={} last_trade={trades} trades={count} facts={} input_bytes={input_bytes} net={interval:?} ns_per_trade={} slowest_bar={} slowest={:?} active_checks={active_checks:?} measure={:?}",
                    previous_trades + 1,
                    added.len(),
                    interval.as_nanos() / count as u128,
                    interval_slowest.1,
                    interval_slowest.0,
                    measure.elapsed()
                ));
                // 各阶段互斥。原区间净值已扣除活动订单断言，余量包括计时操作本身。
                let mut accounted = Duration::ZERO;
                for (name, stage) in &stages {
                    assert_eq!(stage.calls, count, "{name}");
                    accounted += stage.total;
                    timing(format_args!(
                        "kernel_stage end={trades} name={name} calls={} ns={} ns_per_trade={} slowest_bar={} max_ns={}",
                        stage.calls,
                        stage.total.as_nanos(),
                        stage.total.as_nanos() / count as u128,
                        stage.bar,
                        stage.slowest.as_nanos()
                    ));
                }
                timing(format_args!(
                    "kernel_stage end={trades} remainder_ns={}",
                    (interval + active_checks)
                        .checked_sub(accounted)
                        .expect("计时异常，阶段累计耗时超过区间总耗时")
                        .as_nanos()
                ));
                stages.clear();
                previous_trades = trades;
                previous_facts = facts.len();
                interval = Duration::ZERO;
                active_checks = Duration::ZERO;
                interval_slowest = (Duration::ZERO, 0);
            }
        }
        assert_eq!(trades, 4_000);
        let finish = Instant::now();
        let end = bars.last().unwrap().event_ns().try_into().unwrap();
        venue.advance(end).unwrap();
        let closed = venue.finish().unwrap();
        let venue_head = closed.source_fingerprint().to_owned();
        let protocol = crate::session::fingerprint(closed.protocol());
        drop(closed);
        let venue_elapsed = finish.elapsed();
        let (completed, _) = owner.finish(spec.initial_ns, end).unwrap();
        let finished = finish.elapsed();
        let check = Instant::now();
        assert_completed(&completed, 4_000);
        timing(format_args!(
            "controlled_kernel trades=4000 finish={finished:?} check={:?} total={:?}",
            check.elapsed(),
            start.elapsed()
        ));
        timing(format_args!(
            "kernel_finish venue={venue_elapsed:?} session={:?} source={venue_head} protocol={protocol} binding={} reconciliation={}",
            finished - venue_elapsed,
            completed.binding().fingerprint(),
            crate::session::fingerprint(&completed.economic_result()["reconciliation"])
        ));
    });
}

#[test]
fn next_open_plain_entry_rejections_preserve_the_applied_prefix() {
    controlled_run(2, |request, replay, broker, policy| {
        let spec = request.spec;
        let (frozen, model) = controlled_binding(&request, replay, &policy);
        let mut work = onlyalpha_execution::WorkingState::for_next_open(
            spec.configuration.record().clone(),
            spec.binding.record(),
            frozen.record(),
            &request.inputs.fingerprint(),
            &model.binding(),
        )
        .unwrap();
        let mut owner = controlled_owner(&request, replay, broker, policy);
        let bars = request.inputs.records();
        let opening = bars[2].opening();
        let (signal, intent) = signal_and_intent(&bars[1], &opening, OnlyOrderSide::Buy);
        owner.prepare_open(&opening, &signal).unwrap();
        let command = owner
            .admit(&intent, &OnlyTimestamp::from_unix_nanos(opening.event_ns()))
            .unwrap()
            .command
            .unwrap();
        let session = &mut owner.session;
        let admit = session.retained_facts()[0].input().clone();
        assert_eq!(work.apply(&admit).unwrap().sequence(), 1);
        let peak = (1, onlyalpha_json::compact_len(&admit));
        assert_eq!(session.execution_preflight_peak(), peak);
        let commands: Vec<_> = session
            .recorded_order_commands()
            .unwrap()
            .cloned()
            .collect();
        assert!(commands.iter().map(|c| c["op"].as_str().unwrap()).eq([
            "CREATE",
            "FEE",
            "BEGIN_SUBMIT"
        ]));
        assert!(work.recorded_order_commands().unwrap().eq(&commands));
        let before = session.state().unwrap();
        assert_eq!(work.state().unwrap(), before);
        // 复用已受理的输入编号，证明被排除的入口不能触发编号冲突或覆盖原事实。
        let mut reject = |raw: Value, expected: &str| {
            let input = TradingInput::from_record(raw).unwrap();
            assert_eq!(session.apply(&input).unwrap_err().0, expected);
            assert_eq!(work.apply(input.record()).unwrap_err().0, expected);
            assert_eq!(session.sequence(), 1);
            assert_eq!(work.sequence(), 1);
            assert_eq!(session.pending_events().unwrap().len(), 1);
            assert_eq!(session.retained_facts()[0].input(), &admit);
            assert_eq!(work.admission(command.order()).unwrap().input(), &admit);
            assert_eq!(session.execution_preflight_peak(), peak);
            assert!(session.recorded_order_commands().unwrap().eq(&commands));
            assert!(work.recorded_order_commands().unwrap().eq(&commands));
            assert_eq!(session.state().unwrap(), before);
            assert_eq!(work.state().unwrap(), before);
        };
        let mut legacy = admit.clone();
        legacy["payload"]["schema_version"] = json!(1);
        legacy["payload"]
            .as_object_mut()
            .unwrap()
            .remove("settlement_fill_contract");
        reject(legacy, "EXECUTION_WHOLE_FILL_CONTRACT");
        let mut quantum = admit.clone();
        let contract = &mut quantum["payload"]["settlement_fill_contract"];
        contract["kind"] = json!("BACKTEST_FILL_QUANTUM");
        contract["model_fingerprint"] = spec.binding.record()["execution"].clone();
        reject(quantum, "EXECUTION_WHOLE_FILL_CONTRACT");
        for op in ["ACCEPT", "FILL", "TERMINAL"] {
            let mut raw = admit.clone();
            raw["op"] = json!(op);
            reject(raw, "EXECUTION_ORIGINAL_EVIDENCE_REQUIRED");
        }
        for op in ["MARK", "INDEX", "FUNDING", "SPOT_VALUATION"] {
            let mut raw = admit.clone();
            raw["op"] = json!(op);
            reject(raw, "EXECUTION_OPERATION");
        }
        let original = TradingInput::from_record(admit.clone()).unwrap();
        assert_eq!(session.apply(&original).unwrap().sequence(), 1);
        assert_eq!(session.retained_facts().len(), 1);
        assert_eq!(session.execution_preflight_peak(), peak);
        assert!(session.recorded_order_commands().unwrap().eq(&commands));

        // 进入受支持的执行路径后，非法序号仍使该会话失效。
        let mut invalid = admit;
        invalid["op"] = json!("SUBMISSION");
        invalid["payload"] =
            json!({"schema_version":1,"order":command.order(),"outcome":"DISPATCHED"});
        invalid["input_id"] = json!("broken-sequence");
        invalid["source_ref"] = json!("broken-source");
        invalid["runtime_sequence"] = json!(0);
        let input = TradingInput::from_record(invalid).unwrap();
        assert_eq!(
            session.apply(&input).unwrap_err().0,
            "EXECUTION_RUNTIME_SEQUENCE"
        );
        assert_eq!(
            work.apply(input.record()).unwrap_err().0,
            "EXECUTION_RUNTIME_SEQUENCE"
        );
        assert_eq!(session.state().unwrap_err().0, "MEMORY_SESSION_FAILED");
        assert_eq!(work.state().unwrap_err().0, "MEMORY_SESSION_FAILED");
        assert!(session.recorded_order_commands().is_err());
        assert!(work.recorded_order_commands().is_err());
    });
}

#[test]
fn next_open_observation_rejects_partial_fill_before_execution() {
    use onlyalpha_broker::{AccountPort, ConnectionPort, MemoryBroker, MemoryBrokerReplay};
    use onlyalpha_broker_virtual::VirtualBroker;
    use onlyalpha_execution::{MarketSourceCut, WorkingState, digest};

    controlled_run(2, |request, replay, broker, policy| {
        let spec = request.spec;
        let (frozen, model) = controlled_binding(&request, replay, &policy);
        let pin = request.inputs.fingerprint();
        let mut session = Session::for_next_open(
            &spec.configuration,
            &spec.binding,
            frozen.record(),
            &pin,
            &model.binding(),
        )
        .unwrap();
        let mut work = WorkingState::for_next_open(
            spec.configuration.record().clone(),
            spec.binding.record(),
            frozen.record(),
            &pin,
            &model.binding(),
        )
        .unwrap();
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
        journal.set_connection(venue.authenticate().unwrap());
        venue.account(broker.scope()).unwrap();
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
        journal.dispatch(&owner, &mut venue, &command).unwrap();
        let facts = venue.checkpoint()["facts"].take();
        let accepted = Fact::decode(&facts[0]).unwrap();
        journal.ingest(std::slice::from_ref(&accepted)).unwrap();
        let original = journal.original().observed(accepted.identity()).unwrap();
        owner.apply_observed(&original).unwrap();
        journal.acknowledge(&owner, accepted.identity()).unwrap();
        let prefix = owner.session().retained_facts();
        for event in &prefix[..2] {
            let input = TradingInput::from_record(event.input().clone()).unwrap();
            session.apply(&input).unwrap();
            work.apply(input.record()).unwrap();
        }
        let input = TradingInput::from_record(prefix[2].input().clone()).unwrap();
        let cut = MarketSourceCut::read(b"[]", &digest(b"[]")).unwrap();
        assert_eq!(
            session.apply(&input).unwrap_err().0,
            "MEMORY_ORIGINAL_VENUE_REQUIRED"
        );
        assert_eq!(
            work.apply(input.record()).unwrap_err().0,
            "EXECUTION_ORIGINAL_EVIDENCE_REQUIRED"
        );
        assert_eq!(
            session
                .apply_original(&input, &cut, &journal, None)
                .unwrap_err()
                .0,
            "EXECUTION_MEMORY_ORIGINAL_BINDING"
        );
        assert_eq!(
            work.check_original_input(input.record(), &cut, &journal, None)
                .err()
                .unwrap()
                .0,
            "EXECUTION_MEMORY_ORIGINAL_BINDING"
        );
        session.apply_cash_venue(&input, &original).unwrap();
        let proof = work
            .check_cash_observation(input.record(), &original)
            .unwrap();
        work.apply_verified(input.record(), proof).unwrap();
        let before = owner.session().state().unwrap();
        assert_eq!(session.state().unwrap(), before);
        assert_eq!(work.state().unwrap(), before);

        // 从同一已受理的派发原件分出受控回报，保证数量 1 确实来自 Broker。
        let (checkpoint, fingerprint) = journal.checkpoint_record();
        let mut branch = MemoryBrokerReplay::new(
            broker.scope().clone(),
            venue.source_binding(),
            &request.venue.source,
            16,
            &checkpoint,
            &fingerprint,
        )
        .unwrap();
        let (sequence, head) = journal.journal_head();
        branch.advance_to(sequence, head, owner.session()).unwrap();
        let mut partial_journal = branch.finish().unwrap();
        let mut partial_record = facts[1].clone();
        let quantity = &mut partial_record["payload"]["fill"]["quantity"]["value"];
        assert_eq!(*quantity, "4");
        *quantity = json!("1");
        let partial = Fact::decode(&partial_record).unwrap();
        partial_journal
            .ingest(std::slice::from_ref(&partial))
            .unwrap();
        let observed = partial_journal
            .original()
            .observed(partial.identity())
            .unwrap();
        let whole = Fact::decode(&facts[1]).unwrap();
        journal.ingest(std::slice::from_ref(&whole)).unwrap();
        let original = journal.original().observed(whole.identity()).unwrap();
        owner.apply_observed(&original).unwrap();
        let fill = owner.session().retained_facts()[3].input().clone();
        let mut changed = fill.clone();
        changed["payload"]["quantity"] = json!("1");
        let mismatch = TradingInput::from_record(changed.clone()).unwrap();
        assert_eq!(
            session
                .apply_cash_venue(&mismatch, &original)
                .unwrap_err()
                .0,
            "EXECUTION_CASH_BROKER_FILL"
        );
        assert_eq!(
            work.check_cash_observation(&changed, &original)
                .err()
                .unwrap()
                .0,
            "EXECUTION_CASH_BROKER_FILL"
        );
        changed["broker_record"] = partial_record;
        let input = TradingInput::from_record(changed).unwrap();
        assert_eq!(
            session.apply_cash_venue(&input, &observed).unwrap_err().0,
            "EXECUTION_WHOLE_FILL_QUANTITY_OR_COUNT"
        );
        assert_eq!(
            work.check_cash_observation(input.record(), &observed)
                .err()
                .unwrap()
                .0,
            "EXECUTION_WHOLE_FILL_QUANTITY_OR_COUNT"
        );
        assert_eq!(session.sequence(), 3);
        assert_eq!(work.sequence(), 3);
        assert_eq!(session.pending_events().unwrap().len(), 3);
        assert_eq!(session.state().unwrap(), before);
        assert_eq!(work.state().unwrap(), before);

        let input = TradingInput::from_record(fill).unwrap();
        session.apply_cash_venue(&input, &original).unwrap();
        let proof = work
            .check_cash_observation(input.record(), &original)
            .unwrap();
        work.apply_verified(input.record(), proof).unwrap();
        assert_eq!(session.sequence(), 4);
        assert_eq!(work.sequence(), 4);
        assert_eq!(session.state().unwrap(), owner.session().state().unwrap());
        assert_eq!(work.state().unwrap(), owner.session().state().unwrap());
    });
}
