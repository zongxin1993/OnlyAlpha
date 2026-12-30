use super::*;
use onlyalpha_domain::time::OnlyTimestamp;

fn scope(kind: &str) -> Scope {
    Scope::decode(&json!({"engine":"engine", "runtime":"runtime", "gateway":"virtual", "account":"account", "generation":"a".repeat(64), "runtime_kind":kind})).unwrap()
}

fn cash() -> OnlyMoney {
    OnlyMoney::from_record(&json!({"schema_version":1, "amount":"1000.00", "currency":{"schema_version":1,"code":"CNY","precision":2,"currency_type":"FIAT"}})).unwrap()
}

fn matching() -> Value {
    json!({"matching":{"type":"NEXT_OPEN_LONG_ONLY_V1", "buy_multiplier":"1.0002", "sell_multiplier":"0.9998"}})
}

fn venue(config: &Value) -> VirtualBroker {
    let mut venue = VirtualBroker::new(scope("BACKTEST"), &"b".repeat(64), cash(), config).unwrap();
    venue.connect().unwrap();
    venue.authenticate().unwrap();
    venue
}

fn actor() -> MemoryVirtualActor {
    let config = matching();
    let binding = digest(venue(&config).source_binding());
    let mut actor = MemoryVirtualActor::new(
        scope("BACKTEST"),
        &"b".repeat(64),
        cash(),
        &config,
        &binding,
    )
    .unwrap();
    actor.connect().unwrap();
    actor.authenticate().unwrap();
    actor
}

fn bar(minute: u8, open: &str) -> OnlyBar {
    let mut record = include_str!("../../../../test-data/domain/fact-records-v1.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|row| row["id"] == "bar")
        .unwrap()["record"]
        .clone();
    record["open"]["value"] = json!(open);
    record["bar_start"] = json!(format!("2025-01-06T01:{minute:02}:00Z"));
    for field in ["bar_end", "ts_event", "ts_init"] {
        record[field] = json!(format!("2025-01-06T01:{:02}:00Z", minute + 1));
    }
    OnlyBar::from_record(&record).unwrap()
}

#[test]
fn typed_bar_keeps_venue_decimal_bounds_without_consuming_sequence() {
    let mut simulated = venue(&json!({}));
    let mut raw = bar(30, "10.00").to_record();
    for price in ["9".repeat(129), "1E+128".to_owned()] {
        for field in ["open", "high", "low", "close"] {
            raw[field]["value"] = json!(price);
        }
        let large = OnlyBar::from_record(&raw).unwrap();
        assert_eq!(simulated.on_bar(1, &large), Err(err("VIRTUAL_DECIMAL")));
    }
    simulated.on_bar(1, &bar(30, "10.00")).unwrap();
}

fn start(bar: &OnlyBar) -> i64 {
    OnlyTimestamp::from_datetime(*bar.bar_start())
        .to_unix_nanos()
        .try_into()
        .unwrap()
}

fn submit(id: &str, side: &str, instrument: &OnlyInstrumentId) -> BrokerCommand {
    let mut request = serde_json::from_str::<Value>(include_str!(
        "../../../../test-data/broker/domain-inputs.json"
    ))
    .unwrap()["request"]
        .clone();
    request["request_id"]["value"] = json!(id);
    request["instrument_id"] = instrument.to_record();
    request["order_type"] = json!("MARKET");
    request["price"] = Value::Null;
    request["side"] = json!(side);
    request["execution_intent"]["side"] = json!(side);
    if side == "SELL" {
        request["offset"] = json!("CLOSE");
        request["execution_intent"]["position_effect"] = json!("CLOSE");
    }
    BrokerCommand::decode(&json!({"schema_version":1,"scope":scope("BACKTEST").record(),"operation":"SUBMIT","command_id":id,"order":format!("order-{id}"),"client":format!("client-{id}"),"request":request})).unwrap()
}

fn limit_open(id: &str, side: &str, bar: &OnlyBar, quantity: &str) -> BrokerCommand {
    let mut command = submit(id, "BUY", bar.instrument_id()).record();
    let request = &mut command["request"];
    request["quantity"]["value"] = json!(quantity);
    request["order_type"] = json!("LIMIT");
    request["price"] = bar.open().to_record();
    if side == "SHORT" {
        request["side"] = json!("SELL");
        request["execution_intent"]["side"] = json!("SELL");
        request["execution_intent"]["position_side"] = json!("SHORT");
    }
    BrokerCommand::decode(&command).unwrap()
}

#[test]
fn linear_perpetual_open_matches_when_cash_is_below_contract_notional() {
    let cfg = json!({"matching": {"type": "NEXT_BAR_LINEAR_PERPETUAL"}});
    let regular = json!({});
    let bar = bar(30, "10.00");
    for side in ["LONG", "SHORT"] {
        let command = limit_open("open", side, &bar, "200");
        let mut simulated = venue(&cfg);
        assert_eq!(
            simulated.dispatch(&command).unwrap(),
            DispatchResult::Received
        );
        simulated.on_bar(1, &bar).unwrap();
        let records = simulated.checkpoint();
        assert_eq!(records["facts"][0]["kind"], "ACCEPTED");
        assert_eq!(records["facts"][1]["kind"], "TRADE");
        let fill = &records["facts"][1]["payload"]["fill"];
        assert_eq!(
            crate::plan::number(&fill["quantity"]["value"]).unwrap(),
            "200".parse::<bigdecimal::BigDecimal>().unwrap()
        );
        assert_eq!(fill["price"], bar.open().to_record());
        assert_eq!(
            VirtualBroker::restore(
                scope("BACKTEST"),
                &"b".repeat(64),
                cash(),
                &cfg,
                &records,
                &digest(&records)
            )
            .unwrap()
            .checkpoint(),
            records
        );
        if side == "LONG" {
            let mut cash_venue = venue(&regular);
            cash_venue.dispatch(&command).unwrap();
            cash_venue.on_bar(1, &bar).unwrap();
            assert_eq!(cash_venue.checkpoint()["facts"][0]["kind"], "REJECTED");
        }
    }
}

#[test]
fn netting_distinguishes_active_orders_from_positions_after_a_full_fill() {
    let cfg = json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL","maximum_fill_quantity":"2"}});
    let first = bar(30, "10.00");
    for (side, opposite) in [("LONG", "SHORT"), ("SHORT", "LONG")] {
        let mut simulated = venue(&cfg);
        simulated.advance(start(&first)).unwrap();
        let original = limit_open("original", side, &first, "4");
        assert_eq!(
            simulated.dispatch(&original).unwrap(),
            DispatchResult::Received
        );
        simulated.advance(simulated.now()).unwrap();

        let check = |owner: &mut VirtualBroker, status: &str, filled: &str, reason: &str| {
            let before = owner.state.orders[0].record();
            assert_eq!(before["status"], status);
            assert_eq!(before["filled"], filled);
            let order = limit_open(&format!("against-{status}"), opposite, &first, "4");
            let next = owner.state.facts.len();
            assert_eq!(owner.dispatch(&order).unwrap(), DispatchResult::Received);
            owner.advance(owner.now()).unwrap();
            assert_eq!(owner.state.orders[0].record(), before);
            assert_eq!(owner.state.facts.len(), next + 1);
            let rejected = owner.state.facts[next].record();
            assert_eq!(rejected["kind"], "REJECTED");
            assert_eq!(rejected["causation"], order.id());
            assert_eq!(
                rejected["payload"],
                json!({"order":order.order(),"venue":null,"reason":json!(reason).to_string(),
                       "filled":"0","filled_quote":"0"})
            );
            assert_eq!(
                owner.state.orders.last().unwrap().record()["detail"],
                reason
            );
        };
        check(&mut simulated, "ACCEPTED", "0", "NETTING_POSITION_CONFLICT");
        simulated.on_bar(1, &first).unwrap();
        check(
            &mut simulated,
            "PARTIALLY_FILLED",
            "2",
            "NETTING_POSITION_CONFLICT",
        );
        simulated.on_bar(2, &bar(31, "10.00")).unwrap();
        // 全成订单退出活动检查，实际持仓仍阻止反向开仓。
        check(&mut simulated, "FILLED", "4", "INSUFFICIENT_VENUE_CAPACITY");
    }
}

#[test]
fn netting_checks_active_orders_past_terminal_orders_by_instrument_and_side() {
    let cfg = json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL"},
        "simulation":{"submissions":[{"submission_index":1,"action":"ACCEPT_THEN_EXPIRE"}]}});
    let first = bar(30, "10.00");
    let pending = limit_open("pending", "SHORT", &first, "4");
    let cancel = BrokerCommand::decode(&json!({
        "schema_version":1,"scope":scope("BACKTEST").record(),"operation":"CANCEL","command_id":"cancel",
        "order":pending.order(),"client":pending.client(),
        "request":{"schema_version":1,"request_id":{"schema_version":1,"value":"cancel-request"},
                   "order_id":{"schema_version":1,"value":pending.order()},"reason":"user","metadata":{}}
    })).unwrap();
    let mut other = limit_open("other", "SHORT", &first, "4").record();
    other["request"]["instrument_id"]["symbol"]["value"] = json!("B");
    let mut simulated = venue(&cfg);
    simulated.advance(start(&first)).unwrap();
    // 同刻按派发顺序受理，后续尚未受理的订单不能阻止前一笔。
    for command in [
        limit_open("expired", "SHORT", &first, "4"),
        pending,
        cancel,
        limit_open("long", "LONG", &first, "4"),
        limit_open("opposite", "SHORT", &first, "4"),
        limit_open("same", "LONG", &first, "4"),
        BrokerCommand::decode(&other).unwrap(),
    ] {
        assert_eq!(
            simulated.dispatch(&command).unwrap(),
            DispatchResult::Received
        );
    }
    simulated.advance(simulated.now()).unwrap();
    let cut = simulated.checkpoint();
    assert_eq!(cut["orders"][0]["status"], "EXPIRED");
    assert_eq!(cut["orders"][1]["status"], "CANCELLED");
    assert_eq!(cut["orders"][3]["detail"], "NETTING_POSITION_CONFLICT");
    let facts = cut["facts"].as_array().unwrap();
    let expected = [
        ("ACCEPTED", "expired"),
        ("EXPIRED", "expired"),
        ("ACCEPTED", "pending"),
        ("CANCELLED", "cancel"),
        ("ACCEPTED", "long"),
        ("REJECTED", "opposite"),
        ("ACCEPTED", "same"),
        ("ACCEPTED", "other"),
    ];
    assert_eq!(facts.len(), expected.len());
    for (fact, (kind, command)) in facts.iter().zip(expected) {
        assert_eq!(fact["kind"], kind);
        assert_eq!(fact["causation"], command);
    }
}

#[test]
fn quote_spot_uses_frozen_fill_quantities_and_expires_the_unspent_budget() {
    let config = json!({"matching":{"type":"NEXT_BAR_CASH_SPOT","partial_fill":{
        "mode":"SCHEDULE","steps":[
            {"bar_offset":1,"quantity":"0.2"},
            {"bar_offset":2,"quantity":"0.3"}
        ]
    }}});
    let subsequent_bar = |minute, price| {
        let mut record = bar(minute, "10.00").to_record();
        for key in ["open", "high", "low", "close"] {
            record[key]["value"] = json!(price);
        }
        OnlyBar::from_record(&record).unwrap()
    };
    let first = subsequent_bar(30, "100.00");
    let mut command = submit("quote", "BUY", first.instrument_id()).record();
    let mut budget = cash().to_record();
    budget["amount"] = json!("100.00");
    command["request"]["schema_version"] = json!(2);
    command["request"]["quote_budget"] = budget;
    command["request"]["quantity"] = Value::Null;
    command["request"]["base_quantity_precision"] = json!(1);
    let command = BrokerCommand::decode(&command).unwrap();
    let mut simulated = venue(&config);
    simulated.on_bar(1, &first).unwrap();
    simulated.dispatch(&command).unwrap();
    simulated.on_bar(2, &subsequent_bar(31, "100.00")).unwrap();
    let checkpoint = simulated.checkpoint();
    let mut restored = VirtualBroker::restore(
        scope("BACKTEST"),
        &"b".repeat(64),
        cash(),
        &config,
        &checkpoint,
        &digest(&checkpoint),
    )
    .unwrap();
    for owner in [&mut simulated, &mut restored] {
        owner.on_bar(3, &subsequent_bar(32, "120.00")).unwrap();
        let facts = owner.checkpoint()["facts"].as_array().unwrap().to_vec();
        assert_eq!(
            facts
                .iter()
                .map(|f| f["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["ACCEPTED", "TRADE", "TRADE", "EXPIRED"]
        );
        assert_eq!(facts[1]["payload"]["fill"]["quantity"]["value"], "0.2");
        assert_eq!(facts[2]["payload"]["fill"]["quantity"]["value"], "0.3");
        assert_eq!(facts[3]["payload"]["filled"], "0.5");
        assert_eq!(facts[3]["payload"]["filled_quote"], "56");
        let order = owner.state.orders[0].view().unwrap().unwrap().record();
        assert_eq!(order["request"]["quantity"], Value::Null);
        assert_eq!(order["request"]["quote_budget"]["amount"], "100.00");
    }
    assert_eq!(restored.checkpoint(), simulated.checkpoint());
}

#[test]
fn next_open_fills_each_side_in_full_at_the_open_and_replays_the_original_facts() {
    let cfg = matching();
    let mut venue = venue(&cfg);
    for (index, (minute, side, open, expected)) in [
        (30, "BUY", "10.00", "10.002000"),
        (31, "SELL", "10.25", "10.247950"),
    ]
    .into_iter()
    .enumerate()
    {
        let bar = bar(minute, open);
        let seq = index as u64 + 1;
        let at = start(&bar);
        let command = submit(side, side, bar.instrument_id());
        venue
            .on_open(seq, at, bar.instrument_id(), bar.open())
            .unwrap();
        assert_eq!(venue.state.facts.len(), 2 * index);
        assert_eq!(venue.dispatch(&command).unwrap(), DispatchResult::Received);
        let cut = venue.checkpoint();
        let facts = cut["facts"].as_array().unwrap();
        assert_eq!(facts.len(), 2 * index + 2);
        let accepted = &facts[2 * index];
        let trade = &facts[2 * index + 1];
        assert_eq!(accepted["kind"], "ACCEPTED");
        assert_eq!(trade["kind"], "TRADE");
        for fact in [accepted, trade] {
            assert_eq!(fact["payload"]["order"], command.order());
            assert_eq!(fact["ts_event"], at);
            assert_eq!(fact["ts_init"], at);
        }
        let fill = &trade["payload"]["fill"];
        assert_eq!(fill["reference_price"], bar.open().to_record());
        assert_eq!(
            fill["price"],
            json!({"schema_version":1,"value":expected,"precision":6})
        );
        assert_eq!(fill["quantity"], command.record()["request"]["quantity"]);
        for field in ["ts_event", "ts_init"] {
            assert_eq!(fill[field]["unix_nanos"], at);
        }
        assert_eq!(venue.dispatch(&command).unwrap(), DispatchResult::Received);
        assert_eq!(venue.checkpoint(), cut);
        assert_eq!(
            venue
                .dispatch(&submit(&format!("other-{side}"), side, bar.instrument_id()))
                .unwrap(),
            DispatchResult::Rejected
        );
        venue.on_bar(seq, &bar).unwrap();
        assert!(venue.now() > at);
        assert_eq!(venue.checkpoint()["facts"], cut["facts"]);
    }
    let cut = venue.checkpoint();
    let replayed = VirtualBroker::restore(
        scope("BACKTEST"),
        &"b".repeat(64),
        cash(),
        &cfg,
        &cut,
        &digest(&cut),
    )
    .unwrap();
    assert_eq!(replayed.checkpoint(), cut);
}

#[test]
fn next_open_keeps_request_identity_for_filled_and_rejected_commands() {
    let cfg = matching();
    let mut venue = venue(&cfg);
    let bar = bar(30, "10.00");
    let filled = submit("first", "BUY", bar.instrument_id());
    let rejected = submit("second", "BUY", bar.instrument_id());
    venue
        .on_open(1, start(&bar), bar.instrument_id(), bar.open())
        .unwrap();
    assert_eq!(venue.dispatch(&filled).unwrap(), DispatchResult::Received);
    assert_eq!(venue.dispatch(&rejected).unwrap(), DispatchResult::Rejected);
    venue.on_bar(1, &bar).unwrap();
    let cut = venue.checkpoint();
    let mut restored = VirtualBroker::restore(
        scope("BACKTEST"),
        &"b".repeat(64),
        cash(),
        &cfg,
        &cut,
        &digest(&cut),
    )
    .unwrap();
    for owner in [&mut venue, &mut restored] {
        for (old, outcome) in [
            (&filled, DispatchResult::Received),
            (&rejected, DispatchResult::Rejected),
        ] {
            assert_eq!(owner.dispatch(old).unwrap(), outcome);
            let mut changed = old.record();
            changed["command_id"] = json!("different");
            // 请求与订单同时冲突时，仍先裁决同一条原命令的请求身份。
            for distinct_order in [false, true] {
                if distinct_order {
                    changed["order"] = json!("order-third");
                    changed["client"] = json!("client-third");
                }
                assert_eq!(
                    owner.dispatch(&BrokerCommand::decode(&changed).unwrap()),
                    Err(Error::new("VIRTUAL_REQUEST_CONFLICT"))
                );
            }
            changed["request"]["request_id"]["value"] = json!("third");
            changed["order"] = json!(old.order());
            assert_eq!(
                owner.dispatch(&BrokerCommand::decode(&changed).unwrap()),
                Err(Error::new("VIRTUAL_ORDER_CONFLICT"))
            );
            assert_eq!(owner.checkpoint(), cut);
        }
    }
}

#[test]
fn finite_source_records_each_open_and_close_once_even_after_redelivery() {
    let mut actor = actor();
    let bar = bar(30, "10.00");
    let at = start(&bar);
    actor
        .on_open(1, at, bar.instrument_id(), bar.open())
        .unwrap();
    actor
        .on_open(1, at, bar.instrument_id(), bar.open())
        .unwrap();
    actor.on_bar(1, &bar).unwrap();
    let closed_at = actor.now();
    actor
        .on_open(1, at, bar.instrument_id(), bar.open())
        .unwrap();
    actor.on_bar(1, &bar).unwrap();
    assert_eq!(actor.now(), closed_at);
    let charged = actor.source_bytes_for_test();
    let completed = actor.finish().unwrap();
    let trace = completed.source_trace();
    assert_eq!(trace.len(), 2);
    assert_eq!(
        trace[0].record()["action"],
        json!({"kind":"OPEN","sequence":1,"bar_start":at,"instrument":bar.instrument_id().to_record(),"open":bar.open().to_record()})
    );
    assert_eq!(trace[0].record()["born"], json!([]));
    assert_eq!(
        trace[1].record()["action"],
        json!({"kind":"BAR_REFERENCE","sequence":1,"content":digest(&bar.to_record())})
    );
    // 同一输入重交不再计费。闭合步同时计入完整原柱和只含引用的轨迹记录。
    let open = json!([
        "OPEN",
        1,
        at,
        bar.instrument_id().to_record(),
        bar.open().to_record()
    ]);
    let close = json!(["BAR", 1, bar.to_record()]);
    assert_eq!(
        trace[1].fingerprint(),
        digest(&json!([
            "SIMULATION_SOURCE_STEP_V1",
            trace[0].fingerprint(),
            2,
            close,
            0,
            "",
            null
        ]))
    );
    let expected = [open, close, trace[0].record(), trace[1].record()]
        .iter()
        .map(onlyalpha_json::compact_len)
        .sum::<usize>();
    assert_eq!(charged, expected);
}

#[test]
fn finite_source_budget_checks_input_and_trace_bytes_at_the_limit_and_overflow() {
    use crate::memory::charged_source_bytes;

    let mut actor = actor();
    actor.advance(1).unwrap();
    let charged = actor.source_bytes_for_test();
    let completed = actor.finish().unwrap();
    let input = json!(["CLOCK", 1]);
    let trace = completed.source_trace()[0].record();
    let input_bytes = serde_json::to_vec(&input).unwrap().len();
    let trace_bytes = serde_json::to_vec(&trace).unwrap().len();
    assert_eq!(charged, input_bytes + trace_bytes);

    // 用真实步骤的两份记录分别抵达边界，只给计量函数传入前缀长度，避免构造 128 MiB 历史。
    let limit = 128 << 20;
    for total in [limit - 1, limit, limit + 1] {
        for (record, bytes) in [(&input, input_bytes), (&trace, trace_bytes)] {
            assert_eq!(
                charged_source_bytes(total - bytes, record, true).unwrap(),
                total
            );
            assert_eq!(
                charged_source_bytes(total - bytes, record, false).is_ok(),
                total <= limit
            );
            assert_eq!(
                charged_source_bytes(usize::MAX - bytes + 1, record, true),
                Err(Error::new("VIRTUAL_SOURCE_OVERFLOW"))
            );
        }
    }
}

#[test]
fn incomplete_or_conflicting_open_and_close_prevent_finite_completion() {
    let first = bar(30, "10.00");
    let changed_price = bar(30, "10.25");
    let at = start(&first);
    let opened = || {
        let mut actor = actor();
        actor
            .on_open(1, at, first.instrument_id(), first.open())
            .unwrap();
        actor
    };
    assert!(opened().finish().is_err());
    let mut conflict = opened();
    assert_eq!(
        conflict.on_open(1, at, first.instrument_id(), changed_price.open()),
        Err(Error::new("VIRTUAL_OPEN_CONFLICT"))
    );
    assert_eq!(
        conflict.on_bar(1, &first),
        Err(Error::new("VIRTUAL_MEMORY_FAILED"))
    );
    for wrong_bar in [changed_price, bar(31, "10.00")] {
        let mut actor = opened();
        assert_eq!(
            actor.on_bar(1, &wrong_bar),
            Err(Error::new("VIRTUAL_OPEN_CLOSE_CONFLICT"))
        );
        assert!(actor.finish().is_err());
    }
    assert!(opened().on_bar(2, &first).is_err());
    assert!(actor().on_bar(1, &first).is_err());
}

#[test]
fn next_open_requires_a_backtest_and_an_exclusive_execution_price_and_fill_policy() {
    let cfg = matching();
    assert_eq!(
        VirtualBroker::new(scope("SIM"), &"b".repeat(64), cash(), &cfg).err(),
        Some(Error::new("VIRTUAL_OPEN_REQUIRES_BACKTEST"))
    );
    for (field, value) in [
        ("maximum_fill_quantity", json!("1")),
        ("latency", json!({"fill_ns":1})),
        ("slippage", json!({"type":"FIXED","price_offset":"0.01"})),
    ] {
        let mut invalid = cfg.clone();
        invalid[field] = value;
        assert_eq!(
            Config::parse(&invalid).err(),
            Some(Error::new("VIRTUAL_OPEN_CONFIGURATION"))
        );
    }
    for (field, value) in [
        ("buy_multiplier", "0.9"),
        ("sell_multiplier", "1.1"),
        ("sell_multiplier", "0"),
    ] {
        let mut invalid = cfg.clone();
        invalid["matching"][field] = json!(value);
        assert_eq!(
            Config::parse(&invalid).err(),
            Some(Error::new("VIRTUAL_OPEN_MULTIPLIER"))
        );
    }
}

#[test]
fn frozen_minute_expiry_is_bound_to_drain_and_never_fills_an_order() {
    let first = bar(30, "10.00");
    let at =
        i64::try_from(OnlyTimestamp::from_datetime(*first.ts_event()).to_unix_nanos()).unwrap() + 1;
    for wrong in [
        json!({"matching":{"type":"NEXT_BAR","expire_at_ns":at}}),
        json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL","expire_at_ns":at,"maximum_fill_quantity":"1"}}),
        json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL","expire_at_ns":at},"latency":{"fill_ns":1}}),
    ] {
        assert!(VirtualBroker::new(scope("BACKTEST"), &"b".repeat(64), cash(), &wrong).is_err());
    }
    for kind in ["NEXT_BAR_CASH_SPOT", "NEXT_BAR_LINEAR_PERPETUAL"] {
        let expiry = json!({"matching":{"type":kind,"expire_at_ns":at}});
        let mut command = limit_open("unfilled", "LONG", &first, "1").record();
        command["request"]["time_in_force"] = json!("GTC");
        let command = BrokerCommand::decode(&command).unwrap();
        let mut v = venue(&expiry);
        assert_ne!(
            v.source_binding(),
            venue(&json!({"matching":{"type":kind}})).source_binding()
        );
        v.on_bar(1, &first).unwrap();
        assert_eq!(v.dispatch(&command).unwrap(), DispatchResult::Received);
        v.advance(at - 1).unwrap();
        assert_eq!(v.state.facts.len(), 1);
        assert!(v.apply_bound_input(&json!(["DRAIN", at - 1])).is_err());
        v.apply_bound_input(&json!(["DRAIN", at])).unwrap();
        let expired = v.state.facts[1].record();
        assert_eq!(expired["kind"], "EXPIRED");
        assert_eq!(expired["ts_event"], at);
        assert_eq!(expired["payload"]["filled"], "0");
        assert_eq!(v.state.trade_count, 0);
    }
}

#[test]
fn next_bar_market_order_matches_on_the_next_closed_bar_with_fixed_slippage() {
    let mut venue = venue(
        &json!({"matching":{"type":"NEXT_BAR"}, "slippage":{"type":"FIXED","price_offset":"0.25"}}),
    );
    let first = bar(30, "10.00");
    let next = bar(31, "10.25");
    assert!(
        venue
            .on_open(1, start(&first), first.instrument_id(), first.open())
            .is_err()
    );
    venue.on_bar(1, &first).unwrap();
    assert_eq!(
        venue
            .dispatch(&submit("ordinary", "BUY", first.instrument_id()))
            .unwrap(),
        DispatchResult::Received
    );
    venue.advance(venue.now()).unwrap();
    assert_eq!(venue.state.facts.len(), 1);
    assert_eq!(venue.state.facts[0].record()["kind"], "ACCEPTED");
    venue.on_bar(2, &next).unwrap();
    assert_eq!(venue.state.facts.len(), 2);
    let trade = venue.state.facts[1].record();
    assert_eq!(trade["kind"], "TRADE");
    let at: i64 = OnlyTimestamp::from_datetime(*next.ts_event())
        .to_unix_nanos()
        .try_into()
        .unwrap();
    assert!(at > start(&next));
    assert_eq!(trade["ts_event"], at);
    assert_eq!(
        trade["payload"]["fill"]["reference_price"],
        next.open().to_record()
    );
    assert_eq!(trade["payload"]["fill"]["price"]["value"], "10.50000000");
}
