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

#[test]
fn linear_perpetual_open_matches_when_cash_is_below_contract_notional() {
    let cfg = json!({"matching": {"type": "NEXT_BAR_LINEAR_PERPETUAL"}});
    let regular = json!({});
    let bar = bar(30, "10.00");
    for side in ["LONG", "SHORT"] {
        let mut command = submit("open", "BUY", bar.instrument_id()).record();
        let request = &mut command["request"];
        request["quantity"]["value"] = json!("200");
        request["order_type"] = json!("LIMIT");
        request["price"] = bar.open().to_record();
        if side == "SHORT" {
            request["side"] = json!("SELL");
            request["execution_intent"]["side"] = json!("SELL");
            request["execution_intent"]["position_side"] = json!("SHORT");
        }
        let command = BrokerCommand::decode(&command).unwrap();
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
