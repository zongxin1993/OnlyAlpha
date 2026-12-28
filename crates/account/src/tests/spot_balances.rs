use crate::{Manager, Status};
use onlyalpha_domain::time::OnlyTimestamp;
use serde_json::{Value, json};

fn currency(code: &str) -> Value {
    let precision = if code == "USDT" { 2 } else { 3 };
    json!({"schema_version":1,"code":code,"precision":precision,"currency_type":"CRYPTO"})
}

fn amount(code: &str, value: &str) -> Value {
    json!({"schema_version":1,"currency":currency(code),"amount":value})
}

fn config(usdt: &str) -> Value {
    json!({
        "schema_version":4,"engine":"e","runtime":"r","account":"a","gateway":"g",
        "generation":"a".repeat(64),"account_type":"SPOT","currency":currency("USDT"),
        "initial_cash":usdt,"position_configuration":"b".repeat(64),
        "spot_balances":[amount("BTC","1.000"),amount("BNB","0.004"),amount("USDT",usdt)]
    })
}

fn command(time: u64, op: &str, payload: Value) -> Value {
    json!({
        "schema_version":1,"engine":"e","runtime":"r","account":"a","gateway":"g",
        "generation":"a".repeat(64),"command_id":format!("command-{time}"),
        "cause":"d".repeat(64),"time":time,"op":op,"payload":payload
    })
}

fn reserve(time: u64, order: &str, principal: Value, fees: Vec<Value>) -> Value {
    command(
        time,
        "SPOT_RESERVE",
        json!({"schema_version":1,"order":order,"principal":principal,"fees":fees}),
    )
}

fn trade(time: u64, order: &str, debit: Value, credit: Value, fees: Value) -> Value {
    command(
        time,
        "SPOT_TRADE",
        json!({
            "schema_version":1,"order":order,"trade":format!("fill-{time}"),
            "debit":debit,"credit":credit,"fees":fees
        }),
    )
}

fn fee(code: &str, value: &str, from_credit: bool) -> Value {
    json!({"amount":amount(code,value),"from_credit":from_credit})
}

fn release(time: u64, order: &str) -> Value {
    command(
        time,
        "SPOT_RELEASE",
        json!({"schema_version":1,"order":order}),
    )
}

fn apply(manager: &mut Manager, command: &Value) {
    assert_eq!(manager.apply(command).unwrap().status, Status::Applied);
}

#[test]
fn spot_capacity_blocks_only_new_reservations_and_keeps_release_recoverable() {
    let mut owner = Manager::new_checkpoint5(config("100.00")).unwrap();
    let original = reserve(1, "first", amount("USDT", "1.00"), vec![]);
    apply(&mut owner, &original);
    let before = owner.checkpoint().unwrap();
    let count = owner.journal_bytes;
    owner.journal_bytes = 4 * 1024 * 1024;
    assert_eq!(owner.apply(&original).unwrap().status, Status::Duplicate);
    let next = reserve(2, "next", amount("USDT", "1.00"), vec![]);
    assert_eq!(owner.apply(&next).unwrap_err().0, "ACCOUNT_JOURNAL_BOUND");
    assert_eq!(owner.journal_bytes, 4 * 1024 * 1024);
    assert_eq!(owner.checkpoint().unwrap(), before);
    apply(&mut owner, &release(2, "first"));
    let released = owner.checkpoint().unwrap();
    let mut restored = Manager::new_checkpoint5(config("100.00")).unwrap();
    restored.restore(&released.0, &released.1).unwrap();
    assert_eq!(restored.checkpoint().unwrap(), released);
    assert_eq!(
        restored.journal_bytes,
        count + 1 + serde_json::to_vec(&release(2, "first")).unwrap().len()
    );
    assert_balance(&restored, "USDT", "100.00", "100.00", "0.00");
}

fn assert_balance(account: &Manager, code: &str, total: &str, available: &str, frozen: &str) {
    let state = account.snapshot();
    assert_eq!(state["asset_balances"][code]["total"], total);
    assert_eq!(state["asset_balances"][code]["available"], available);
    assert_eq!(state["asset_balances"][code]["frozen"], frozen);
}

#[test]
fn spot_quote_reservation_and_third_currency_fees_restore_exactly() {
    let setup = config("100.00");
    let mut account = Manager::new_checkpoint5(setup.clone()).unwrap();
    apply(
        &mut account,
        &reserve(
            1,
            "buy",
            amount("USDT", "100.00"),
            vec![amount("BNB", "0.003")],
        ),
    );
    assert_balance(&account, "USDT", "100.00", "0.00", "100.00");
    assert_balance(&account, "BNB", "0.004", "0.001", "0.003");
    let first = trade(
        2,
        "buy",
        amount("USDT", "20.00"),
        amount("BTC", "0.200"),
        json!([fee("BNB", "0.001", false)]),
    );
    apply(&mut account, &first);
    assert_eq!(account.apply(&first).unwrap().status, Status::Duplicate);
    assert_balance(&account, "USDT", "80.00", "0.00", "80.00");
    let second = trade(
        3,
        "buy",
        amount("USDT", "36.00"),
        amount("BTC", "0.300"),
        json!([fee("BNB", "0.002", false)]),
    );
    apply(&mut account, &second);
    assert_balance(&account, "USDT", "44.00", "0.00", "44.00");
    apply(&mut account, &release(4, "buy"));
    assert_balance(&account, "USDT", "44.00", "44.00", "0.00");
    assert_balance(&account, "BTC", "1.500", "1.500", "0.000");
    assert_balance(&account, "BNB", "0.001", "0.001", "0.000");
    apply(
        &mut account,
        &command(
            5,
            "SPOT_VALUATION",
            json!({"schema_version":1,"rates":{"BTC":"110"}}),
        ),
    );
    let snapshot = account.snapshot();
    assert_eq!(snapshot["valuation_status"], "UNAVAILABLE");
    assert!(snapshot["equity"].is_null());
    assert!(snapshot["market_value"].is_null());
    assert!(snapshot["fees"].is_null());
    assert_eq!(snapshot["fees_by_asset"]["BNB"], "0.003");

    let (bytes, fingerprint) = account.checkpoint().unwrap();
    let mut restored = Manager::new_checkpoint5(setup).unwrap();
    restored.restore(&bytes, &fingerprint).unwrap();
    assert_eq!(restored.state(), account.state());
    assert_eq!(restored.apply(&second).unwrap().status, Status::Duplicate);
}

#[test]
fn spot_reservation_is_atomic_across_assets_and_separates_its_quote_fee() {
    let mut account = Manager::new_checkpoint5(config("100.00")).unwrap();
    let before = account.state();
    let principal_and_fee = reserve(
        1,
        "buy",
        amount("USDT", "100.00"),
        vec![amount("USDT", "0.10")],
    );
    assert!(account.apply(&principal_and_fee).is_err());
    assert_eq!(account.state(), before);
    let missing_third_currency = reserve(
        1,
        "buy",
        amount("USDT", "100.00"),
        vec![amount("BNB", "0.005")],
    );
    assert!(account.apply(&missing_third_currency).is_err());
    assert_eq!(account.state(), before);

    let mut account = Manager::new_checkpoint5(config("100.10")).unwrap();
    apply(&mut account, &principal_and_fee);
    assert!(
        account
            .apply(&reserve(2, "other", amount("USDT", "0.01"), vec![]))
            .is_err()
    );
    let fill = trade(
        3,
        "buy",
        amount("USDT", "100.00"),
        amount("BTC", "1.000"),
        json!([fee("USDT", "0.10", false)]),
    );
    apply(&mut account, &fill);
    apply(&mut account, &release(4, "buy"));
    assert_balance(&account, "USDT", "0.00", "0.00", "0.00");
}

#[test]
fn spot_fee_from_fill_credit_cannot_debit_preexisting_assets() {
    let mut account = Manager::new_checkpoint5(config("100.00")).unwrap();
    apply(
        &mut account,
        &reserve(1, "buy", amount("USDT", "100.00"), vec![]),
    );
    let before = account.state();
    let excess = trade(
        2,
        "buy",
        amount("USDT", "56.00"),
        amount("BTC", "0.500"),
        json!([fee("BTC", "0.501", true)]),
    );
    assert!(account.apply(&excess).is_err());
    assert_eq!(account.state(), before);
    let fill = trade(
        2,
        "buy",
        amount("USDT", "56.00"),
        amount("BTC", "0.500"),
        json!([fee("BTC", "0.005", true)]),
    );
    apply(&mut account, &fill);
    apply(&mut account, &release(3, "buy"));
    assert_balance(&account, "BTC", "1.495", "1.495", "0.000");
}

#[test]
fn spot_selling_consumes_only_the_orders_reserved_base_amount() {
    let mut account = Manager::new_checkpoint5(config("100.00")).unwrap();
    apply(
        &mut account,
        &reserve(
            1,
            "sell",
            amount("BTC", "0.500"),
            vec![amount("BNB", "0.004")],
        ),
    );
    let competing_fee = reserve(
        2,
        "other",
        amount("USDT", "50.00"),
        vec![amount("BNB", "0.001")],
    );
    assert!(account.apply(&competing_fee).is_err());
    apply(
        &mut account,
        &trade(
            3,
            "sell",
            amount("BTC", "0.200"),
            amount("USDT", "22.00"),
            json!([]),
        ),
    );
    assert_balance(&account, "BTC", "0.800", "0.500", "0.300");
    apply(&mut account, &release(4, "sell"));
    assert_balance(&account, "BTC", "0.800", "0.800", "0.000");
    assert_balance(&account, "USDT", "122.00", "122.00", "0.00");
}

#[test]
fn cash_balance_after_a_late_sale_does_not_extend_the_previous_equity_point() {
    let mut setup = config("1000.00");
    setup["spot_balances"] = json!([amount("BTC", "0.000"), amount("USDT", "1000.00"),]);
    let mut account = Manager::new_checkpoint5(setup).unwrap();
    let begin = OnlyTimestamp::from_unix_nanos(0.into());
    let mark = |time, price| {
        command(
            time,
            "SPOT_VALUATION",
            json!({"schema_version":1,"rates":{"BTC":price}}),
        )
    };
    apply(
        &mut account,
        &reserve(1, "buy", amount("USDT", "200.00"), vec![]),
    );
    apply(
        &mut account,
        &trade(
            2,
            "buy",
            amount("USDT", "200.00"),
            amount("BTC", "2.000"),
            json!([]),
        ),
    );
    apply(&mut account, &release(3, "buy"));
    apply(&mut account, &mark(4, "110"));
    assert_eq!(
        account.performance(&begin).unwrap().record()["summary"]["final_equity"],
        "1020.00"
    );
    apply(
        &mut account,
        &reserve(5, "sell", amount("BTC", "2.000"), vec![]),
    );
    apply(
        &mut account,
        &trade(
            6,
            "sell",
            amount("BTC", "2.000"),
            amount("USDT", "240.00"),
            json!([]),
        ),
    );
    apply(&mut account, &release(7, "sell"));
    assert_eq!(account.snapshot()["cash"], "1040.00");
    assert!(
        matches!(account.performance(&begin), Err(error) if error.to_string() == "ACCOUNT_SPOT_EQUITY_UNAVAILABLE")
    );
    apply(&mut account, &mark(8, "115"));
    assert_eq!(
        account.performance(&begin).unwrap().record()["summary"]["final_equity"],
        "1040.00"
    );
}

#[test]
fn minute_valuation_fact_matches_owned_state_and_rejected_rates_leave_it_unchanged() {
    let setup = config("100.00");
    let mut minute = Manager::new_minute_replay(setup.clone()).unwrap();
    let mut regular = Manager::new_checkpoint5(setup).unwrap();
    let mark = |t, rates: Value| {
        command(
            t,
            "SPOT_VALUATION",
            json!({"schema_version":1,"rates":rates}),
        )
    };
    for input in [
        mark(2, json!({"BTC":"110","BNB":"100"})),
        reserve(3, "pending", amount("USDT", "45.00"), vec![]),
        mark(4, Value::Null),
        mark(5, json!({"BTC":"112.25","BNB":"100"})),
    ] {
        let fact = minute.apply(&input).unwrap().fact.unwrap();
        assert_eq!(Some(&fact), regular.apply(&input).unwrap().fact.as_ref());
        assert_eq!(fact["snapshot"], minute.snapshot());
        assert_eq!(minute.snapshot(), regular.snapshot());
    }
    let original = minute.checkpoint().unwrap();
    for rejected in [mark(1, Value::Null), mark(6, json!({"ETH":"1"}))] {
        assert!(minute.apply(&rejected).is_err());
        assert_eq!(minute.snapshot(), regular.snapshot());
        assert_eq!(minute.checkpoint().unwrap(), original);
    }
}

#[test]
fn minute_curve_observes_exact_replayed_rows_before_paging_and_aborts_cleanly() {
    let mut setup = config("100.00");
    setup["spot_balances"] = json!([amount("BTC", "0.000"), amount("USDT", "100.00")]);
    let mut account = Manager::new_minute_replay(setup).unwrap();
    let begin = OnlyTimestamp::from_unix_nanos(0.into());
    for time in 1..=130 {
        apply(
            &mut account,
            &command(
                time,
                "SPOT_VALUATION",
                json!({"schema_version":1,"rates":{"BTC":"12"}}),
            ),
        );
    }
    let before = account.checkpoint().unwrap();
    let mut seen = Vec::new();
    let observed = account
        .minute_spot_performance_with(&begin, |row| {
            seen.push(row.clone());
            Ok(())
        })
        .unwrap();
    assert_eq!(observed, account.minute_spot_performance(&begin).unwrap());
    let reopened = onlyalpha_domain::execution_history::economic_page_rows(&observed.1, 131)
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(seen, reopened);
    let result = account.minute_spot_performance_with(&begin, |row| {
        if row["sequence"] == 128 {
            return Err(crate::Error("STOP_PROJECTION".into()));
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err().0, "STOP_PROJECTION");
    assert_eq!(account.checkpoint().unwrap(), before);
}

#[test]
fn minute_replay_reserves_after_long_valuation_history_and_reopens_exactly() {
    let setup = config("100.00");
    let mut owner = Manager::new_minute_replay(setup.clone()).unwrap();
    for i in 1..=4097 {
        apply(
            &mut owner,
            &command(
                i,
                "SPOT_VALUATION",
                json!({"schema_version":1,"rates":{"BTC":"110","BNB":"100"}}),
            ),
        );
    }
    let order = reserve(4098, "after", amount("USDT", "45.00"), vec![]);
    apply(&mut owner, &order);
    assert_balance(&owner, "USDT", "100.00", "55.00", "45.00");
    let (raw, pin) = owner.checkpoint().unwrap();
    let paged = owner.minute_spot_checkpoint().unwrap();
    assert_eq!(paged["sha256"], pin);
    let journal = onlyalpha_domain::execution_history::economic_page_rows(
        &paged["journal"],
        owner.state.journal.len(),
    )
    .unwrap()
    .collect::<std::result::Result<Vec<_>, _>>()
    .unwrap();
    assert_eq!(
        Value::Array(journal),
        serde_json::from_slice::<Value>(&raw).unwrap()["journal"]
    );
    let mut restored = Manager::new_minute_replay(setup.clone()).unwrap();
    restored.restore(&raw, &pin).unwrap();
    assert_eq!(restored.checkpoint().unwrap(), (raw.clone(), pin.clone()));
    assert_eq!(restored.apply(&order).unwrap().status, Status::Duplicate);
    let mut changed: Value = serde_json::from_slice(&raw).unwrap();
    changed["journal"][1440]["payload"]["rates"]["BTC"] = json!("111");
    let forged = onlyalpha_domain::execution_history::record_digest(&changed);
    assert!(restored.restore_record(&changed, &forged).is_err());
    assert_balance(&restored, "USDT", "100.00", "55.00", "45.00");
    apply(&mut restored, &release(4099, "after"));
    assert_balance(&restored, "USDT", "100.00", "100.00", "0.00");
}

#[test]
fn minute_replay_checkpoint_exceeds_legacy_expanded_capacity() {
    // 同一个受控账户每分钟独立估值，跨过旧版展开后的 16 MiB 限额。
    let mut owner = Manager::new_minute_replay(config("100.00")).unwrap();
    let mut seq = 0;
    while owner.journal_bytes <= 16 << 20 {
        seq += 1;
        apply(
            &mut owner,
            &command(
                seq,
                "SPOT_VALUATION",
                json!({"schema_version":1,"rates":{"BTC":"100","BNB":"10"}}),
            ),
        );
    }
    apply(
        &mut owner,
        &reserve(seq + 1, "large", amount("USDT", "10.00"), vec![]),
    );
    let (record, pin) = owner.checkpoint_record().unwrap();
    assert!(onlyalpha_json::compact_len(record.as_ref()) > 16 << 20);
    drop(owner);
    let mut restored = Manager::new_minute_replay(config("100.00")).unwrap();
    restored.restore_record(&record, &pin).unwrap();
    assert_eq!(restored.checkpoint_record().unwrap().1, pin);
    assert_balance(&restored, "USDT", "100.00", "90.00", "10.00");
}
