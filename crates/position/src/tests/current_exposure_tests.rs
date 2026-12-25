//! Current exposure reuses the original owner and omits only unrequested history.
use super::*;
use serde_json::__private157::NumberTestingExt as _;
fn config() -> Value {
    json!({"schema_version":1,"engine":"engine","runtime":"runtime","account":"account","gateway":"gateway","generation":"generation","currency":{"schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"},"clusters":["a","b"],"instruments":[{"schema_version":1,"id":"BTCUSDT.BINANCE","price_precision":2,"quantity_precision":0,"multiplier":"1"}]})
}
fn command(id: &str, op: &str, at: u64, payload: Value) -> Value {
    json!({"schema_version":1,"engine":"engine","runtime":"runtime","account":"account","gateway":"gateway","generation":"generation","command_id":id,"cause":"a".repeat(64),"time":at,"op":op,"payload":payload})
}
fn trade(
    id: &str,
    cluster: Option<&str>,
    side: &str,
    price: &str,
    quantity: &str,
    at: u64,
    terminal: bool,
) -> Value {
    command(
        id,
        "TRADE",
        at,
        json!({"schema_version":1,"instrument":"BTCUSDT.BINANCE","cluster":cluster,"order":format!("order-{}",cluster.unwrap_or("external")),"trade":id,"venue_trade":format!("v-{id}"),"execution":format!("x-{id}"),"sequence":at,"side":side,"position_side":"LONG","position_mode":"NETTING","price":price,"quantity":quantity,"fee":"0.00","bucket":"SETTLED","terminal_fill":terminal}),
    )
}
fn reserve(at: u64, quantity: &str) -> Value {
    command(
        &format!("reserve-{at}"),
        "RESERVE",
        at,
        json!({"schema_version":1,"instrument":"BTCUSDT.BINANCE","cluster":"a","order":"order-a","quantity":quantity}),
    )
}
fn broker(at: u64, total: &str, available: &str, frozen: &str) -> Value {
    command(
        &format!("broker-{at}"),
        "BROKER",
        at,
        json!({"schema_version":1,"instrument":"BTCUSDT.BINANCE","snapshot_id":format!("snapshot-{at}"),"sequence":at,"position_side":"LONG","total":total,"settled":total,"unsettled":"0","available":available,"frozen":frozen,"average":"10.00","quality":"VERIFIED"}),
    )
}
fn apply(m: &mut Manager, c: Value) {
    assert_eq!(m.apply(&c).unwrap().status, Status::Applied);
}
// The actual owner query used by both Execution callers.
fn current(m: &Manager) -> Value {
    m.current_exposure()
}

#[test]
fn valuation_effect_requires_a_checkpoint_that_can_be_read_back() {
    let intent = |manager: &Manager| {
        let (_, fingerprint) = manager.checkpoint_record().unwrap();
        json!({"schema_version":1,"valuation":"valuation","version":1,"economic_version":0,"position_evidence":fingerprint,"time":2,"marks":[]})
    };
    let mut ordinary = Manager::new(config()).unwrap();
    let mut tick = command("tick", "TICK", 1, json!({"schema_version":1}));
    ordinary.apply(&tick).unwrap();
    let effect = ordinary.value(&intent(&ordinary)).unwrap();
    let restored = crate::ValuationEffect::rederive(&effect.replay_input()).unwrap();
    assert_eq!(effect.record(), restored.record());

    let mut malformed = Manager::new(config()).unwrap();
    tick["time"] = Value::Number(serde_json::Number::from_string_unchecked("01".into()));
    assert_eq!(malformed.apply(&tick).unwrap().status, Status::Applied);
    let before = malformed.state();
    assert!(malformed.checkpoint_record().is_err());
    assert_eq!(
        malformed.value(&intent(&ordinary)).err().unwrap().0,
        "POSITION_CHECKPOINT_ENCODING"
    );
    assert_eq!(malformed.state(), before);
}

#[test]
fn cash_position_values_round_each_marked_holding_before_summing() {
    let mut configuration = config();
    configuration["instruments"] = json!([
        {"schema_version":1,"id":"BTCUSDT.BINANCE","price_precision":3,"quantity_precision":0,"multiplier":"1"},
        {"schema_version":1,"id":"ETHUSDT.BINANCE","price_precision":3,"quantity_precision":0,"multiplier":"1"}
    ]);
    let mut owner = Manager::new(configuration).unwrap();
    apply(
        &mut owner,
        trade("bitcoin", Some("a"), "BUY", "10.000", "1", 1, false),
    );
    let mut ether = trade("ether", Some("b"), "BUY", "10.000", "1", 2, false);
    ether["payload"]["instrument"] = json!("ETHUSDT.BINANCE");
    apply(&mut owner, ether);
    let (_, checkpoint) = owner.checkpoint_record().unwrap();
    let mut intent = json!({"schema_version":1,"valuation":"close","version":1,
    "economic_version":2,"position_evidence":checkpoint,"time":3,"marks":[
        {"schema_version":1,"instrument":"ETHUSDT.BINANCE","mark":"10.005","source_ref":"ether-close","family":"CLOSED_BAR","version":1,"time":3,"as_of_sequence":3},
        {"schema_version":1,"instrument":"BTCUSDT.BINANCE","mark":"10.005","source_ref":"bitcoin-close","family":"CLOSED_BAR","version":1,"time":3,"as_of_sequence":3}
    ]});
    let lines = owner.cash_position_values(&intent).unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].instrument.to_string(), "BTCUSDT.BINANCE");
    assert_eq!(lines[1].instrument.to_string(), "ETHUSDT.BINANCE");
    for line in lines {
        assert_eq!(line.market_value, "10.00".parse().unwrap());
    }
    assert_eq!(
        owner.value(&intent).unwrap().record()["market_value"],
        "20.00"
    );
    assert_eq!(owner.checkpoint_record().unwrap().1, checkpoint);

    intent["marks"].as_array_mut().unwrap().pop();
    assert_eq!(
        owner.cash_position_values(&intent).unwrap_err().0,
        "POSITION_VALUATION_INCOMPLETE"
    );
}

fn compare(m: &Manager) -> Value {
    let full = m.state();
    let checkpoint = m.checkpoint().unwrap();
    let expected = json!({"accounts":full["accounts"],"allocations":full["allocations"]});
    let mut actual = current(m);
    assert_eq!(actual, expected);
    assert_eq!(actual.as_object().unwrap().len(), 2);
    actual["accounts"] = json!([]);
    actual["allocations"] = json!([]);
    assert_eq!(m.state(), full);
    assert_eq!(m.checkpoint().unwrap(), checkpoint);
    let mut restored = Manager::new(config()).unwrap();
    restored.restore(&checkpoint.0, &checkpoint.1).unwrap();
    assert_eq!(current(&restored), expected);
    assert_eq!(restored.state(), full);
    assert_eq!(restored.checkpoint().unwrap(), checkpoint);
    expected
}
#[test]
fn current_exposure_retains_literal_accounts_allocations_and_never_mutates_source_data() {
    let mut m = Manager::new(config()).unwrap();
    assert_eq!(compare(&m), json!({"accounts":[],"allocations":[]}));
    apply(
        &mut m,
        trade("open-a", Some("a"), "BUY", "10.00", "2", 1, false),
    );
    apply(
        &mut m,
        trade("open-b", Some("b"), "BUY", "20.00", "3", 2, false),
    );
    apply(
        &mut m,
        trade("external", None, "BUY", "10.00", "1", 3, false),
    );
    let view = compare(&m);
    assert_eq!(view["accounts"][0]["snapshot"]["quantity"], "6");
    let allocations = view["allocations"].as_array().unwrap();
    assert_eq!(allocations.len(), 3);
    let external = allocations
        .iter()
        .find(|row| row["cluster"].is_null())
        .unwrap();
    assert_eq!(external["snapshot"]["available"], "0");
    assert!(m.cluster("a", "BTCUSDT.BINANCE").is_ok());
    assert_eq!(
        m.unallocated("BTCUSDT.BINANCE").unwrap().unwrap(),
        external["snapshot"]
    );
    let before = current(&m);
    let checkpoint = m.checkpoint().unwrap();
    assert!(m.apply(&reserve(4, "3")).is_err());
    assert_eq!(current(&m), before);
    assert_eq!(m.checkpoint().unwrap(), checkpoint);
}
#[test]
fn current_exposure_preserves_reservations_broker_caps_restrictions_and_sticky_blocks() {
    let mut m = Manager::new(config()).unwrap();
    apply(
        &mut m,
        trade("open", Some("a"), "BUY", "10.00", "10", 1, false),
    );
    apply(&mut m, reserve(2, "4"));
    for (at, stage) in [(3, "SENT_TO_BROKER"), (4, "BROKER_ACKNOWLEDGED")] {
        apply(
            &mut m,
            command(
                &format!("stage-{at}"),
                "STAGE",
                at,
                json!({"schema_version":1,"order":"order-a","cluster":"a","stage":stage}),
            ),
        );
    }
    apply(&mut m, broker(5, "10", "6", "4"));
    assert_eq!(compare(&m)["accounts"][0]["snapshot"]["available"], "6");
    apply(
        &mut m,
        command(
            "restriction",
            "RESTRICTION",
            6,
            json!({"schema_version":1,"instrument":"BTCUSDT.BINANCE","id":"restriction","quantity":"2","kind":"SUSPENDED","source":"market-rule","from":6,"until":8,"reason":"explicit"}),
        ),
    );
    assert_eq!(compare(&m)["accounts"][0]["snapshot"]["available"], "4");
    apply(
        &mut m,
        command("expiry", "TICK", 8, json!({"schema_version":1})),
    );
    assert_eq!(compare(&m)["accounts"][0]["snapshot"]["available"], "6");
    apply(&mut m, broker(9, "11", "7", "4"));
    assert_eq!(compare(&m)["accounts"][0]["snapshot"]["available"], "0");
    let mut stale = Manager::new(config()).unwrap();
    apply(
        &mut stale,
        trade("current", Some("a"), "BUY", "10.00", "2", 10, false),
    );
    assert_eq!(
        stale
            .apply(&trade("stale", Some("a"), "BUY", "10.00", "1", 1, false))
            .unwrap()
            .status,
        Status::Stale
    );
    assert_eq!(compare(&stale)["accounts"][0]["snapshot"]["available"], "0");
}

#[test]
fn reservation_remainders_keep_order_scope_and_pending_partial_fills_after_restore() {
    let btc = "BTCUSDT.BINANCE";
    let eth = "ETHUSDT.BINANCE";
    let mut configuration = config();
    configuration["instruments"][0]["quantity_precision"] = json!(2);
    let mut other = configuration["instruments"][0].clone();
    other["id"] = json!(eth);
    configuration["instruments"]
        .as_array_mut()
        .unwrap()
        .push(other);
    let mut m = Manager::new(configuration.clone()).unwrap();
    assert!(m.reservation_remainders(btc).unwrap().next().is_none());
    assert_eq!(
        m.reservation_remainders("OTHER.BINANCE").err().unwrap().0,
        "POSITION_UNKNOWN_INSTRUMENT"
    );
    for (at, cluster, instrument) in [(1, "a", btc), (2, "b", btc), (3, "a", eth)] {
        let id = format!("buy-{at}");
        let mut open = trade(&id, Some(cluster), "BUY", "10.00", "1", at, true);
        open["payload"]["instrument"] = json!(instrument);
        open["payload"]["order"] = json!(format!("open-{at}"));
        apply(&mut m, open);
    }
    // 创建顺序与订单 ID 顺序相反，中间夹入另一个标的的同簇预留。
    for (at, cluster, instrument, order, quantity) in [
        (4, "b", btc, "order-b", "0.55"),
        (5, "a", eth, "order-ab", "0.90"),
        (6, "a", btc, "order-a", "0.60"),
    ] {
        let mut hold = reserve(at, quantity);
        hold["payload"]["cluster"] = json!(cluster);
        hold["payload"]["instrument"] = json!(instrument);
        hold["payload"]["order"] = json!(order);
        apply(&mut m, hold);
    }
    for (at, stage) in [(7, "SENT_TO_BROKER"), (8, "BROKER_ACKNOWLEDGED")] {
        apply(
            &mut m,
            command(
                &format!("stage-{at}"),
                "STAGE",
                at,
                json!({"schema_version":1,"order":"order-a","cluster":"a","stage":stage}),
            ),
        );
    }
    let release = |at, confirmed| {
        command(
            &format!("release-{at}"),
            "RELEASE",
            at,
            json!({"schema_version":1,"order":"order-a","cluster":"a","broker_confirmed":confirmed}),
        )
    };
    apply(&mut m, release(9, false));
    apply(
        &mut m,
        trade("close-a", Some("a"), "SELL", "12.00", "0.15", 10, false),
    );
    let (bytes, fingerprint) = m.checkpoint().unwrap();
    let mut cold = Manager::new(configuration).unwrap();
    cold.restore(&bytes, &fingerprint).unwrap();
    for owner in [&m, &cold] {
        let hold = owner.reservation("order-a").unwrap();
        assert_eq!(hold["stage"], "RELEASE_PENDING");
        assert_eq!(hold["acknowledged"], true);
        assert_eq!(hold["state"], "PARTIALLY_CONSUMED");
        assert_eq!(owner.account(btc).unwrap()["available"], "0.85");
        assert_eq!(owner.cluster("a", btc).unwrap()["available"], "0.4");
        assert_eq!(
            owner
                .reservation_remainders(btc)
                .unwrap()
                .collect::<Vec<_>>(),
            [("a", "0.45".to_owned()), ("b", "0.55".to_owned())]
        );
        assert_eq!(
            owner
                .reservation_remainders(eth)
                .unwrap()
                .collect::<Vec<_>>(),
            [("a", "0.9".to_owned())]
        );
    }
    apply(&mut cold, release(11, true));
    assert_eq!(cold.account(btc).unwrap()["available"], "1.3");
    assert_eq!(
        cold.reservation_remainders(btc)
            .unwrap()
            .collect::<Vec<_>>(),
        [("a", "0".to_owned()), ("b", "0.55".to_owned())]
    );
    assert_eq!(m.checkpoint().unwrap(), (bytes, fingerprint));
}

#[test]
fn current_exposure_avoids_complete_state_construction_as_retained_command_history_grows() {
    for count in [16, 64] {
        let mut m = Manager::new(config()).unwrap();
        apply(
            &mut m,
            trade("open", Some("a"), "BUY", "10.00", "2", 1, false),
        );
        apply(&mut m, reserve(2, "2"));
        apply(
            &mut m,
            trade("close", Some("a"), "SELL", "12.00", "2", 3, true),
        );
        for at in 4..=count {
            apply(
                &mut m,
                command(
                    &format!("clock-{at}"),
                    "TICK",
                    at,
                    json!({"schema_version":1}),
                ),
            );
        }
        let full = m.state();
        assert!(full["commands"].as_object().unwrap().len() >= count as usize);
        let expected = json!({"accounts":full["accounts"],"allocations":full["allocations"]});
        let checkpoint = m.checkpoint().unwrap();
        FULL_STATE_CONSTRUCTIONS.with(|value| value.set(0));
        for _ in 0..4 {
            assert_eq!(current(&m), expected);
            assert_eq!(
                m.reservation_remainders("BTCUSDT.BINANCE")
                    .unwrap()
                    .collect::<Vec<_>>(),
                [("a", "0".to_owned())]
            );
        }
        assert_eq!(
            FULL_STATE_CONSTRUCTIONS.with(std::cell::Cell::get),
            0,
            "four current-only reads built retained full state at history {count}"
        );
        assert_eq!(m.checkpoint().unwrap(), checkpoint);
        assert_eq!(m.state(), full);
    }
}
