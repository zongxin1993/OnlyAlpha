//! 受控整笔成交。时间为递增的模拟纳秒，默认价格 10 买、11 卖，每笔 2 单位。
use crate::{Manager, Status, digest, model::hash};
use serde_json::{Value, json};

const INSTRUMENT: &str = "BTCUSDT.BINANCE";

pub(crate) fn config() -> Value {
    json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","gateway":"g",
        "generation":"a".repeat(64),"currency":{"schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"},
        "clusters":["c"],"instruments":[{"schema_version":1,"id":INSTRUMENT,"price_precision":2,"quantity_precision":0,"multiplier":"1"}]})
}

fn command(n: u64, op: &str, payload: Value) -> Value {
    json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","gateway":"g",
        "generation":"a".repeat(64),"command_id":format!("command-{n}"),"cause":"b".repeat(64),"time":n,"op":op,"payload":payload})
}

pub(crate) fn trade(n: u64, side: &str) -> Value {
    command(
        n,
        "TRADE",
        json!({"schema_version":1,"instrument":INSTRUMENT,"cluster":"c",
        "order":format!("order-{n}"),"trade":format!("trade-{n}"),"venue_trade":format!("venue-{n}"),
        "execution":format!("execution-{n}"),"sequence":n,"side":side,"position_side":"LONG",
        "position_mode":"NETTING","quantity":"2","price":if side == "BUY" {"10.00"} else {"11.00"},
        "fee":"0.01","bucket":"SETTLED","terminal_fill":true}),
    )
}

pub(crate) fn reserve(n: u64) -> Value {
    command(
        n,
        "RESERVE",
        json!({"schema_version":1,"instrument":INSTRUMENT,"cluster":"c",
        "order":format!("order-{}",n+1),"quantity":"2"}),
    )
}

fn apply(owner: &mut Manager, input: &Value) {
    assert_eq!(owner.apply(input).unwrap().status, Status::Applied);
}

#[test]
fn incremental_checkpoint_matches_every_version_and_isolates_forks() {
    use crate::{
        checkpoint::WORK, manager::FULL_STATE_CONSTRUCTIONS, recovery::CHECKPOINT_ENCODINGS,
    };
    use std::cell::Cell;
    fn check(owner: &Manager) -> String {
        let digest = owner.checkpoint_fingerprint().unwrap();
        let copy = owner.clone();
        let (bytes, expected) = copy.checkpoint().unwrap();
        assert_eq!(digest, expected, "version {}", owner.state.sequence);
        assert_eq!(super::digest(&bytes), digest);
        assert!(owner.checkpoint_cache.get().is_none());
        assert_eq!(owner.checkpoint_fingerprint().unwrap(), digest);
        digest
    }

    let mut owner = Manager::new_finite_cash(config()).unwrap();
    WORK.with(|count| count.set((0, 0, 0)));
    FULL_STATE_CONSTRUCTIONS.with(|count| count.set(0));
    CHECKPOINT_ENCODINGS.with(|count| count.set(0));
    check(&owner);
    for n in (1..=61).step_by(3) {
        for input in [trade(n, "BUY"), reserve(n + 1), trade(n + 2, "SELL")] {
            apply(&mut owner, &input);
            check(&owner);
        }
    }
    apply(&mut owner, &trade(64, "BUY"));
    check(&owner);
    apply(&mut owner, &reserve(65));
    let held = check(&owner);
    // 66 份完整树仅来自上面的独立对照。新周期各归档两行，预留和成交各编码一次。
    assert_eq!(FULL_STATE_CONSTRUCTIONS.with(Cell::get), 66);
    assert_eq!(CHECKPOINT_ENCODINGS.with(Cell::get), 66);
    assert_eq!(WORK.with(Cell::get), (65, 42 + 43, 66));
    let mut fork = owner.clone();
    let mut invalid = trade(66, "SELL");
    invalid["payload"]["quantity"] = json!("1");
    assert!(fork.apply(&invalid).is_err());
    assert_eq!(fork.apply(&reserve(65)).unwrap().status, Status::Duplicate);
    assert_eq!(fork.checkpoint_fingerprint().unwrap(), held);
    assert_eq!(WORK.with(Cell::get), (65, 85, 66));

    apply(&mut owner, &trade(66, "SELL"));
    let consumed = check(&owner);
    assert_ne!(held, consumed);
    assert_eq!(fork.checkpoint_fingerprint().unwrap(), held);
    for (n, op, details) in [
        (66, "STAGE", json!({"stage":"SENT_TO_BROKER"})),
        (67, "RELEASE", json!({"broker_confirmed":false})),
        (68, "RELEASE", json!({"broker_confirmed":true})),
    ] {
        let mut payload = json!({"schema_version":1,"cluster":"c","order":"order-66"});
        payload
            .as_object_mut()
            .unwrap()
            .extend(details.as_object().unwrap().clone());
        apply(&mut fork, &command(n, op, payload));
        assert_ne!(check(&fork), consumed);
    }
    assert_eq!(WORK.with(Cell::get), (69, 89, 70));
    assert_eq!(owner.reservation("order-66").unwrap()["state"], "CONSUMED");
    assert_eq!(fork.reservation("order-66").unwrap()["state"], "RELEASED");
    let (bytes, expected) = fork.checkpoint().unwrap();
    let mut cold = Manager::new_finite_cash(config()).unwrap();
    cold.restore(&bytes, &expected).unwrap();
    assert_eq!(check(&cold), expected);
    assert_eq!(WORK.with(Cell::get), (69 + 68, 89 + 42 + 22, 71));
}

#[test]
fn checkpoint2_keeps_exact_bytes_and_rejects_resealed_closed_history() {
    let mut owner = Manager::new_finite_cash(config()).unwrap();
    let commands = [
        trade(1, "BUY"),
        reserve(2),
        trade(3, "SELL"),
        trade(4, "BUY"),
    ];
    for command in &commands {
        apply(&mut owner, command);
    }
    // 按原封套独立编码，第二个周期已归档第一周期的账户和簇。
    let mut original = json!({"schema_version":2,"config":config(),
        "state":owner.state(),"journal":commands});
    let bytes = serde_json::to_vec(&original).unwrap();
    let fingerprint = digest(&bytes);
    let (record, actual) = owner.checkpoint_record().unwrap();
    assert_eq!(record.as_ref(), &original);
    assert_eq!(actual, fingerprint);
    assert_eq!(owner.checkpoint().unwrap().0, bytes);
    let mut cold = Manager::new_finite_cash(config()).unwrap();
    cold.restore(&bytes, &fingerprint).unwrap();
    assert_eq!(cold.checkpoint().unwrap(), (bytes, fingerprint));
    assert_eq!(
        original["state"]["history"][1]["snapshot"]["realized_pnl"],
        "2"
    );
    original["state"]["history"][1]["snapshot"]["realized_pnl"] = json!("3");
    let bad = serde_json::to_vec(&original).unwrap();
    assert_eq!(
        cold.restore(&bad, &digest(&bad)).unwrap_err().0,
        "POSITION_CHECKPOINT_STATE"
    );
    assert_eq!(cold.checkpoint().unwrap(), owner.checkpoint().unwrap());
}

#[test]
fn reopening_after_restore_preserves_each_closed_cycle_and_its_pnl() {
    let mut owner = Manager::new_finite_cash(config()).unwrap();
    let scopes = [
        json!(["ACCOUNT", "r", "a", INSTRUMENT]),
        json!(["CLUSTER", "r", "a", INSTRUMENT, "c"]),
    ];
    let books = |manager: &Manager| {
        [
            manager.account(INSTRUMENT).unwrap(),
            manager.cluster("c", INSTRUMENT).unwrap(),
        ]
    };
    let mut history = Vec::new();
    // 各周期买入成本均为 20，卖出收入分别为 22 和 16，费用单列。
    for (cycle, price, fee, pnl, fees) in [
        (1, "11.00", "0.01", "2", "0.02"),
        (2, "8.00", "0.03", "-4", "0.04"),
    ] {
        let end = 3 * cycle;
        apply(&mut owner, &trade(end - 2, "BUY"));
        apply(&mut owner, &reserve(end - 1));
        let mut sell = trade(end, "SELL");
        sell["payload"]["price"] = json!(price);
        sell["payload"]["fee"] = json!(fee);
        apply(&mut owner, &sell);
        for (scope, book) in scopes.iter().zip(books(&owner)) {
            assert_eq!(book["id"], format!("POS-{}", hash(&json!([scope, cycle]))));
            assert_eq!(book["status"], "CLOSED");
            assert_eq!(book["cycle"], cycle);
            assert_eq!(book["realized_pnl"], pnl);
            assert_eq!(book["fees"], fees);
            history.push(json!({"owner":scope, "snapshot":book}));
        }
    }

    let (bytes, fingerprint) = owner.checkpoint().unwrap();
    let mut restored = Manager::new_finite_cash(config()).unwrap();
    restored.restore(&bytes, &fingerprint).unwrap();
    apply(&mut restored, &trade(7, "BUY"));
    assert_eq!(restored.state()["history"], json!(history));
    for (scope, book) in scopes.iter().zip(books(&restored)) {
        assert_eq!(book["id"], format!("POS-{}", hash(&json!([scope, 3]))));
        assert_eq!(book["cycle"], 3);
        assert_eq!(book["status"], "OPEN");
        assert_eq!(book["cost"], "20");
        assert_eq!(book["realized_pnl"], "0");
        assert_eq!(book["fees"], "0.01");
    }
}

#[test]
fn finite_valuation_matches_the_complete_ordered_trade_lineage() {
    let mut finite = Manager::new_finite_cash(config()).unwrap();
    let mut conventional = Manager::new(config()).unwrap();
    // 成交先后与编号顺序相反，估值仍须按完整键匹配。
    let mut buy = trade(1, "BUY");
    buy["payload"]["trade"] = json!("trade-z");
    let mut sell = trade(3, "SELL");
    sell["payload"]["trade"] = json!("trade-a");
    for cmd in [buy, reserve(2), sell] {
        apply(&mut finite, &cmd);
        apply(&mut conventional, &cmd);
    }
    let (_, fingerprint) = conventional.checkpoint_record().unwrap();
    let mut intent = json!({"schema_version":1,"valuation":"close","version":1,
        "economic_version":2,"position_evidence":fingerprint,"time":4,"marks":[]});
    // 已平仓标的也必须在本次估值中提供收盘证据。
    assert_eq!(
        finite.value(&intent).err().unwrap().0,
        "POSITION_VALUATION_INCOMPLETE"
    );
    intent["marks"] = json!([{"schema_version":1,"instrument":INSTRUMENT,"mark":"11.00",
        "source_ref":"close-4","family":"CLOSED_BAR","version":1,"time":4,"as_of_sequence":4}]);
    let expected = conventional.value(&intent).unwrap().record();
    let effect = finite.value(&intent).unwrap();
    assert_eq!(effect.record(), expected);
    let first = ("trade-a", &expected["trades"]["trade-a"]);
    let last = ("trade-z", &expected["trades"]["trade-z"]);
    use onlyalpha_domain::execution_history::{ReceiptIndex, TradeRelationMatch};
    let index = |pairs: &[(&str, &Value)]| {
        let mut trades = ReceiptIndex::default();
        for (key, value) in pairs {
            trades.bind((*key).to_owned(), (*value).clone()).unwrap();
        }
        trades
    };
    let valid = index(&[last, first]);
    let mut checked = TradeRelationMatch::default();
    let summary = effect.finite_valuation_for(&valid, &mut checked).unwrap();
    assert_eq!(summary["market_value"], expected["market_value"]);
    assert!(summary.get("trades").is_none());
    let mut wrong = last.1.clone();
    wrong["order"] = json!("order-foreign");
    for bad in [
        vec![first],
        vec![last],
        vec![first, ("trade-y", last.1)],
        vec![first, last, ("extra", last.1)],
        vec![first, (last.0, &wrong)],
    ] {
        assert!(
            effect
                .finite_valuation_for(&index(&bad), &mut checked)
                .is_none()
        );
    }
    let checkpoint = finite.checkpoint().unwrap();
    let mut cold = Manager::new_finite_cash(config()).unwrap();
    cold.restore(&checkpoint.0, &checkpoint.1).unwrap();
    let mut conflict = trade(4, "BUY");
    conflict["payload"]["trade"] = json!("trade-z");
    assert_eq!(cold.apply(&conflict).unwrap().status, Status::Conflict);
    assert_eq!(cold.checkpoint().unwrap(), checkpoint);
    let recovered = cold.value(&intent).unwrap();
    assert_eq!(recovered.record(), expected);
    assert_eq!(
        recovered.finite_valuation_for(&valid, &mut checked),
        Some(summary)
    );
    apply(&mut finite, &trade(4, "BUY"));
    assert_eq!(effect.record(), expected);
    assert!(effect.finite_valuation_for(&valid, &mut checked).is_some());
}

#[test]
fn checkpoint2_counts_full_work_once_per_valued_version_across_segments() {
    use crate::{
        manager::FULL_STATE_CONSTRUCTIONS,
        recovery::{CACHE_WORK, CHECKPOINT_ENCODINGS, RESTORE_WORK, RestoreWork},
    };
    use std::{cell::Cell, io::Write, sync::Arc};

    let mut owner = Manager::new_finite_cash(config()).unwrap();
    for first in (1..=61).step_by(3) {
        apply(&mut owner, &trade(first, "BUY"));
        apply(&mut owner, &reserve(first + 1));
        apply(&mut owner, &trade(first + 2, "SELL"));
    }
    apply(&mut owner, &trade(64, "BUY"));
    let observe = || {
        (
            FULL_STATE_CONSTRUCTIONS.with(Cell::get),
            CHECKPOINT_ENCODINGS.with(Cell::get),
            CACHE_WORK.with(Cell::get),
        )
    };
    FULL_STATE_CONSTRUCTIONS.with(|count| count.set(0));
    CHECKPOINT_ENCODINGS.with(|count| count.set(0));
    CACHE_WORK.with(|work| work.set((0, 0, 0)));
    RESTORE_WORK.with(|work| work.set(RestoreWork::default()));
    let (original, fingerprint) = owner.checkpoint_record().unwrap();
    let bytes = serde_json::to_vec(original.as_ref()).unwrap();
    assert_eq!(digest(&bytes), fingerprint);
    let intent = json!({"schema_version":1,"valuation":"close","version":1,
        "economic_version":43,"position_evidence":fingerprint,"time":64,
        "marks":[{"schema_version":1,"instrument":INSTRUMENT,"mark":"11.00",
            "source_ref":"close-64","family":"CLOSED_BAR","version":1,"time":64,"as_of_sequence":64}]});
    let mut fork = owner.clone();
    for current in [&owner, &fork] {
        let value = current.value(&intent).unwrap();
        assert_eq!(value.replay_input()["position_ref"]["last"], 64);
        assert_eq!(value.record()["market_value"], "22.00");
        assert_eq!(current.cash_position_values(&intent).unwrap().len(), 1);
        assert!(Arc::ptr_eq(
            &original,
            &current.checkpoint_record().unwrap().0
        ));
    }
    let mut rejected = reserve(65);
    rejected["payload"]["quantity"] = json!("3");
    assert_eq!(
        fork.apply(&rejected).unwrap_err().0,
        "POSITION_RESERVATION_UNAVAILABLE"
    );
    assert_eq!(
        fork.apply(&trade(64, "BUY")).unwrap().status,
        Status::Duplicate
    );
    assert!(Arc::ptr_eq(&original, &fork.checkpoint_record().unwrap().0));
    assert_eq!(observe(), (1, 1, (64, bytes.len(), 1)));

    apply(&mut fork, &reserve(65));
    let reserved = fork.checkpoint().unwrap();
    assert_eq!(
        fork.value(&intent).err().unwrap().0,
        "POSITION_VALUATION_SOURCE"
    );
    assert_eq!(observe(), (2, 2, (129, bytes.len() + reserved.0.len(), 2)));
    apply(&mut fork, &trade(66, "SELL"));
    let closed = fork.checkpoint().unwrap();
    assert_eq!(fork.account(INSTRUMENT).unwrap()["quantity"], "0");
    assert!(Arc::ptr_eq(
        &original,
        &owner.checkpoint_record().unwrap().0
    ));
    assert_eq!(owner.account(INSTRUMENT).unwrap()["quantity"], "2");
    let total = bytes.len() + reserved.0.len() + closed.0.len();
    assert_eq!(observe(), (3, 3, (195, total, 3)));
    writeln!(
        std::io::stderr().lock(),
        "position_checkpoint2_cache versions=64,65,66 commands=195 bytes={total} states=3 encodings=3 digests=3"
    ).unwrap();
    assert_eq!(RESTORE_WORK.with(Cell::get), RestoreWork::default());

    // 冷恢复独立重放全部命令并核对状态，不使用另一实例的检查点缓存。
    let mut cold = Manager::new_finite_cash(config()).unwrap();
    cold.restore(&closed.0, &closed.1).unwrap();
    let size = closed.0.len();
    let verified = RestoreWork {
        encodings: 1,
        encoded_bytes: size,
        digests: 1,
        hashed_bytes: size,
    };
    assert_eq!(RESTORE_WORK.with(Cell::get), verified);
    assert_eq!(observe(), (4, 3, (195, total, 3)));
    assert_eq!(cold.checkpoint().unwrap(), closed);
    let (restored, _) = cold.checkpoint_record().unwrap();
    assert!(!Arc::ptr_eq(
        &fork.checkpoint_record().unwrap().0,
        &restored
    ));
    assert_eq!(observe(), (5, 4, (261, total + size, 4)));
    assert_eq!(RESTORE_WORK.with(Cell::get), verified);
    writeln!(
        std::io::stderr().lock(),
        "position_checkpoint2_restore version=66 replayed=66 encoded_bytes={size} hashed_bytes={size} encodings=1 digests=1"
    ).unwrap();

    // 原字节摘要不符时，拒绝发生在解码前。已解码记录则必须重新编码才能比对摘要。
    assert_eq!(
        cold.restore(&closed.0, &fingerprint).unwrap_err().0,
        "POSITION_CHECKPOINT_DIGEST"
    );
    assert_eq!(
        RESTORE_WORK.with(Cell::get),
        RestoreWork {
            digests: 2,
            hashed_bytes: 2 * size,
            ..verified
        }
    );
    assert_eq!(
        cold.restore_record(&restored, &fingerprint).unwrap_err().0,
        "POSITION_CHECKPOINT_DIGEST"
    );
    assert_eq!(
        RESTORE_WORK.with(Cell::get),
        RestoreWork {
            encodings: 2,
            encoded_bytes: 2 * size,
            digests: 3,
            hashed_bytes: 3 * size,
        }
    );
    assert!(Arc::ptr_eq(&restored, &cold.checkpoint_record().unwrap().0));
    assert_eq!(observe(), (5, 4, (261, total + size, 4)));
}

#[test]
fn g06_closed_cycles_do_not_consume_new_risk_capacity() {
    let mut finite = Manager::new_finite_cash(config()).unwrap();
    let mut conventional = Manager::new(config()).unwrap();
    let account_owner = json!(["ACCOUNT", "r", "a", INSTRUMENT]);
    let cluster_owner = json!(["CLUSTER", "r", "a", INSTRUMENT, "c"]);
    let closed_book = |owner: &Value, cycle: u64, opened: &str, closed: &str| {
        // 买入成本 2 × 10，卖出收入 2 × 11。两笔费用单列，平仓不留成本。
        json!({
            "id":format!("POS-{}", hash(&json!([owner, cycle]))),
            "cycle":cycle,"version":2,"status":"CLOSED",
            "quantity":"0","settled":"0","unsettled":"0","available":"0",
            "cost":"0","average":null,"fees":"0.02","realized_pnl":"2","realized_exact":"2",
            "opened":opened,"updated":closed,"closed":closed
        })
    };
    let mut evidence = Vec::with_capacity(4);
    for cycle in 1..=130 {
        let n = 3 * cycle - 2;
        finite.admit_new_risk().unwrap();
        apply(&mut finite, &trade(n, "BUY"));
        apply(&mut conventional, &trade(n, "BUY"));
        assert_eq!(
            finite.state.history.len() + finite.state.allocations.len(),
            (2 * cycle - 1) as usize
        );
        if cycle == 128 {
            assert_eq!(finite.state.history.len() + 1, 255);
            conventional.admit_new_risk().unwrap();
            // 单簇每次归档账户与分配各一份，合计从 255 直接变为 257。
            // 用原有合法双簇配置构造恰好 256 的对照。
            let mut dual = config();
            dual["clusters"] = json!(["c", "other"]);
            let mut exact = Manager::new(dual).unwrap();
            for original in conventional.journal() {
                apply(&mut exact, original);
            }
            let mut another = trade(n + 1, "BUY");
            another["payload"]["cluster"] = json!("other");
            apply(&mut exact, &another);
            assert_eq!(
                exact.state.history.len() + exact.state.allocations.len(),
                256
            );
            exact.admit_new_risk().unwrap();
        }
        if cycle >= 129 {
            // 在卖单预留改变可用量之前，直接取本次成交后的账户快照。
            let account = finite.account(INSTRUMENT).unwrap();
            assert_eq!(account["cycle"], cycle);
            assert_eq!(account["status"], "OPEN");
            assert_eq!(account["available"], "2");
            assert_eq!(account["cost"], "20");
            assert_eq!(account["fees"], "0.01");
            evidence.push(hash(&account));
            assert_eq!(
                conventional.admit_new_risk().unwrap_err().0,
                "POSITION_CAPACITY"
            );
            finite.admit_new_risk().unwrap();
            let book = finite.cluster("c", INSTRUMENT).unwrap();
            assert_eq!(book["cycle"], cycle);
            assert_eq!(book["cost"], "20");
            assert_eq!(book["available"], "2");
            assert_eq!(finite.state.history[0]["snapshot"]["realized_pnl"], "2");
            assert_eq!(finite.state.history[1]["snapshot"]["status"], "CLOSED");
        }
        apply(&mut finite, &reserve(n + 1));
        apply(&mut conventional, &reserve(n + 1));
        if cycle == 130 {
            break;
        }
        apply(&mut finite, &trade(n + 2, "SELL"));
        apply(&mut conventional, &trade(n + 2, "SELL"));
        if cycle == 129 {
            let account = finite.account(INSTRUMENT).unwrap();
            assert_eq!(account, closed_book(&account_owner, 129, "385", "387"));
            assert_eq!(
                finite.cluster("c", INSTRUMENT).unwrap(),
                closed_book(&cluster_owner, 129, "385", "387")
            );
            evidence.push(hash(&account));
        }
    }
    let (bytes, fingerprint) = finite.checkpoint().unwrap();
    assert_eq!(
        (bytes.clone(), fingerprint.clone()),
        conventional.checkpoint().unwrap()
    );
    let mut restored = Manager::new_finite_cash(config()).unwrap();
    restored.restore(&bytes, &fingerprint).unwrap();
    assert_eq!(restored.state(), finite.state());
    assert_eq!(restored.account(INSTRUMENT).unwrap()["quantity"], "2");
    assert_eq!(restored.account(INSTRUMENT).unwrap()["available"], "0");
    assert_eq!(restored.reservation("order-390").unwrap()["remaining"], "2");
    assert_eq!(restored.reservation("order-3").unwrap()["consumed"], "2");
    apply(&mut restored, &trade(390, "SELL"));
    assert_eq!(restored.account(INSTRUMENT).unwrap()["realized_pnl"], "2");
    assert_eq!(restored.reservation("order-390").unwrap()["remaining"], "0");
    // 第 130 次开仓归档第 129 周期。第 130 周期平仓后仍由当前两本账持有。
    assert_eq!(restored.state.history.len(), 258);
    for (index, owner) in [(256, &account_owner), (257, &cluster_owner)] {
        let archived = &restored.state.history[index];
        assert_eq!(&archived["owner"], owner);
        assert_eq!(archived["snapshot"], closed_book(owner, 129, "385", "387"));
    }
    let account = restored.account(INSTRUMENT).unwrap();
    assert_eq!(account, closed_book(&account_owner, 130, "388", "390"));
    assert_eq!(
        restored.cluster("c", INSTRUMENT).unwrap(),
        closed_book(&cluster_owner, 130, "388", "390")
    );
    evidence.push(hash(&account));
    let records = restored.finite.as_ref().unwrap().trade_records();
    assert_eq!(records.as_object().unwrap().len(), 260);
    assert_eq!(evidence.len(), 4);
    for (n, position_evidence) in [385, 387, 388, 390].into_iter().zip(evidence) {
        assert_eq!(
            records[format!("trade-{n}")],
            json!({
                "position_evidence":position_evidence,"cause":"b".repeat(64),
                "time":n,"sequence":n,"order":format!("order-{n}"),
                "execution":format!("execution-{n}"),"venue_trade":format!("venue-{n}")
            }),
            "trade-{n}"
        );
    }
    assert_eq!(
        restored.apply(&trade(1, "BUY")).unwrap().status,
        Status::Duplicate
    );
    let mut conflict = trade(1, "BUY");
    conflict["payload"]["price"] = json!("12.00");
    assert_eq!(restored.apply(&conflict).unwrap().status, Status::Conflict);
}

#[test]
fn g09_finite_cash_requires_single_cluster_and_whole_fills() {
    for (field, value) in [
        ("clusters", json!(["c", "d"])),
        ("schema_version", json!(3)),
    ] {
        let mut wrong = config();
        wrong[field] = value;
        assert!(Manager::new_finite_cash(wrong).is_err());
    }
    let mut wrong = config();
    wrong["instruments"][0]["multiplier"] = json!("2");
    assert!(Manager::new_finite_cash(wrong).is_err());
    let mut owner = Manager::new_finite_cash(config()).unwrap();
    let mut partial = trade(1, "BUY");
    partial["payload"]["terminal_fill"] = json!(false);
    let original = owner.checkpoint().unwrap();
    assert!(owner.apply(&partial).is_err());
    assert_eq!(owner.checkpoint().unwrap(), original);
    apply(&mut Manager::new(config()).unwrap(), &partial);
    apply(&mut owner, &trade(1, "BUY"));
    apply(&mut owner, &reserve(2));
    let mut close = trade(3, "SELL");
    close["payload"]["quantity"] = json!("1");
    let before = owner.checkpoint().unwrap();
    assert!(owner.apply(&close).is_err());
    assert_eq!(owner.checkpoint().unwrap(), before);
}

#[test]
fn g13_g14_position_prefix_forks_replay_and_atomic_refusal() {
    let mut owner = Manager::new_finite_cash(config()).unwrap();
    for n in 1..=63 {
        apply(&mut owner, &command(n, "TICK", json!({"schema_version":1})));
    }
    let mut diverged = owner.clone();
    let mut tick = command(64, "TICK", json!({"schema_version":1}));
    apply(&mut owner, &tick);
    tick["cause"] = json!("c".repeat(64));
    apply(&mut diverged, &tick);
    let original = owner.checkpoint().unwrap();
    let mut fork = owner.clone();
    let mut invalid = trade(65, "BUY");
    invalid["payload"]["quantity"] = json!("0");
    assert!(fork.apply(&invalid).is_err());
    assert_eq!(fork.checkpoint().unwrap(), original);
    apply(&mut fork, &trade(65, "BUY"));
    apply(&mut diverged, &trade(65, "BUY"));
    // 两条路径的第 65 条原文相同，第 64 条不同，不能仅比较末条内容或长度。
    let prior = owner.finite.as_ref().unwrap();
    let next = fork.finite.as_ref().unwrap();
    let other = diverged.finite.as_ref().unwrap();
    assert!(next.continues(prior));
    assert!(!prior.continues(next));
    assert!(!next.continues(other));
    assert!(!other.continues(next));
    assert_eq!(owner.checkpoint().unwrap(), original);
    let (record, hash) = fork.checkpoint_record().unwrap();
    assert_eq!(record["schema_version"], 2);
    assert_eq!(record["journal"].as_array().unwrap().len(), 65);
    let mut cold = Manager::new_finite_cash(config()).unwrap();
    cold.restore_record(&record, &hash).unwrap();
    assert_eq!(cold.checkpoint().unwrap(), fork.checkpoint().unwrap());
    let restored = cold.finite.as_ref().unwrap();
    assert!(restored.continues(prior));
    assert!(restored.continues(next));
    assert!(next.continues(restored));
    assert!(!restored.continues(other));
    for corruption in ["missing", "repeated", "owner", "state", "order"] {
        let mut bad = record.as_ref().clone();
        match corruption {
            "missing" => {
                bad["journal"].as_array_mut().unwrap().remove(63);
            }
            "repeated" => bad["journal"][63] = bad["journal"][62].clone(),
            "owner" => bad["journal"][64]["account"] = json!("elsewhere"),
            "state" => bad["state"]["accounts"][0]["snapshot"]["cost"] = json!("99"),
            _ => bad["journal"].as_array_mut().unwrap().swap(63, 64),
        }
        let bytes = onlyalpha_json::compact_bytes(&bad);
        assert!(
            owner.restore(&bytes, &digest(&bytes)).is_err(),
            "{corruption}"
        );
        assert_eq!(owner.checkpoint().unwrap(), original);
    }
    let mut overflow = owner.clone();
    overflow.state.sequence = u64::MAX;
    let before = overflow.state();
    assert!(overflow.apply(&trade(65, "BUY")).is_err());
    assert_eq!(overflow.state(), before);
}
