use super::*;
use onlyalpha_analytics::{Metric, UnavailableReason};
use serde_json::{Value, json};

const DAY: i128 = 86_400_000_000_000;
const INSTRUMENT: &str = "600000.XSHG";

fn at(time: i128) -> OnlyTimestamp {
    OnlyTimestamp::from_unix_nanos(time.into())
}

fn setup() -> (Value, Manager, onlyalpha_position::Manager) {
    let currency = json!({"schema_version":1,"code":"CNY","precision":2,"currency_type":"FIAT"});
    let position = json!({
        "schema_version":1,"engine":"e","runtime":"r","account":"a","gateway":"g",
        "generation":"a".repeat(64),"currency":currency,"clusters":["c"],
        "instruments":[{"schema_version":1,"id":INSTRUMENT,"price_precision":2,"quantity_precision":0,"multiplier":"1"}]
    });
    let config = json!({
        "schema_version":2,"engine":"e","runtime":"r","account":"a","gateway":"g",
        "generation":"a".repeat(64),"currency":position["currency"],
        "account_type":"CASH","initial_cash":"100.00",
        "position_configuration":onlyalpha_position::digest(position.to_string().as_bytes())
    });
    (
        config.clone(),
        Manager::new(config).unwrap(),
        onlyalpha_position::Manager::new(position).unwrap(),
    )
}

fn command(id: &str, time: i128, op: &str, payload: Value) -> Value {
    json!({
        "schema_version":1,"engine":"e","runtime":"r","account":"a","gateway":"g",
        "generation":"a".repeat(64),"command_id":id,"cause":"b".repeat(64),
        "time":time,"op":op,"payload":payload
    })
}

fn change(id: &str, time: i128, kind: &str, amount: &str) -> Value {
    command(
        id,
        time,
        "CASH_CHANGE",
        json!({
            "schema_version":1,"change":id,"source_fact":format!("source-{id}"),"kind":kind,"amount":amount
        }),
    )
}

fn economic(id: &str, time: i128, kind: &str, amount: &str) -> Value {
    command(
        id,
        time,
        "ECONOMIC",
        json!({
            "schema_version":1,"cashflow":id,"source_fact":format!("source-{id}"),"kind":kind,
            "instrument":INSTRUMENT,"amount":amount
        }),
    )
}

fn open_position(account: &mut Manager, position: &mut onlyalpha_position::Manager) {
    account
        .apply(&command(
            "hold",
            1,
            "RESERVE",
            json!({
                "schema_version":1,"reservation":"hold","order":"buy","amount":"10.00"
            }),
        ))
        .unwrap();
    let outcome = position.apply(&command("position-trade", 2, "TRADE", json!({
        "schema_version":1,"instrument":INSTRUMENT,"cluster":"c","order":"buy","trade":"trade",
        "venue_trade":"venue-trade","execution":"execution","sequence":1,"side":"BUY",
        "position_side":"LONG","position_mode":"NETTING","price":"10.00","quantity":"1",
        "fee":"0.00","bucket":"SETTLED","terminal_fill":true
    }))).unwrap();
    let facts = outcome.fact.unwrap();
    assert_eq!(
        account.apply(&command("account-trade", 2, "TRADE", json!({
            "schema_version":1,"trade":"trade","execution":"execution","venue_trade":"venue-trade",
            "order":"buy","sequence":1,"side":"BUY","notional":"10.00","fee_instruction":"fee",
            "charges":"0.00","rebates":"0.00","realized_pnl_delta":"0.00",
            "position_evidence":onlyalpha_position::digest(&onlyalpha_json::compact_bytes(&facts["details"]["account"])),
            "market_value_delta":"10.00","unrealized_pnl":"0.00","realized_rounding_adjustment":"0.00",
            "reservation":"hold","terminal_fill":true,"cash_withdrawable":true
        }))).unwrap().status,
        Status::Applied
    );
}

fn valuation(
    account: &mut Manager,
    position: &onlyalpha_position::Manager,
    time: i128,
    mark_time: i128,
    version: u64,
    mark: &str,
) -> Result<(), Error> {
    let value_id = format!("valuation-{version}");
    let intent = json!({
        "schema_version":1,"valuation":value_id,"version":version,
        "economic_version":account.snapshot()["economic_version"],
        "position_evidence":position.checkpoint().unwrap().1,"time":time,
        "marks":[{"schema_version":1,"instrument":INSTRUMENT,"mark":mark,"family":"CLOSED_BAR",
                  "source_ref":format!("bar-{version}"),"version":version,"time":mark_time,"as_of_sequence":1}]
    });
    let effect = position.value(&intent).unwrap();
    assert_eq!(
        account
            .apply_valuation(&command(&value_id, time, "VALUATION", Value::Null), &effect)?
            .status,
        Status::Applied
    );
    Ok(())
}

fn broker(account: &Manager, time: i128, sequence: u64) -> Value {
    let snapshot = account.snapshot();
    let id = format!("broker-{sequence}");
    command(
        &id,
        time,
        "BROKER",
        json!({
            "schema_version":1,"snapshot":id,"sequence":sequence,"basis_sequence":snapshot["sequence"],
            "quality":"VERIFIED","cash":snapshot["cash"],"reserved":snapshot["reserved"],
            "trade_available":snapshot["trade_available"],"withdrawable":snapshot["withdrawable"],
            "equity":snapshot["equity"]
        }),
    )
}

fn value(value: &str) -> Metric<OnlyDecimal> {
    Metric::Value(value.parse().unwrap())
}

#[test]
fn g13_g14_trade_valuation_cold_replay_and_resealed_foreign_lineage() {
    let (config, _, source) = setup();
    let position_config = source.checkpoint_record().unwrap().0["config"].clone();
    let mut position =
        onlyalpha_position::Manager::new_finite_cash(position_config.clone()).unwrap();
    let mut owner = Manager::new_checkpoint6(config.clone()).unwrap();
    open_position(&mut owner, &mut position);
    valuation(&mut owner, &position, 3, 3, 1, "11.00").unwrap();
    valuation(&mut owner, &position, 4, 4, 2, "12.00").unwrap();
    assert_eq!(owner.snapshot()["cash"], "90.00");
    assert_eq!(owner.snapshot()["reserved"], "0.00");
    assert_eq!(owner.snapshot()["equity"], "102.00");
    let (record, digest) = owner.checkpoint_record().unwrap();
    let mut cold = Manager::new_checkpoint6(config.clone()).unwrap();
    cold.restore_record(&record, &digest).unwrap();
    for account in [&mut owner, &mut cold] {
        let filled = account.reservation("hold").unwrap();
        assert_eq!(filled["terminal_outcome"], "FILLED");
        assert_eq!(filled["consumed"], "10.00");
        assert_eq!(filled["remaining"], "0.00");
        crate::model::RESERVATION_VISITS.with(|visits| visits.set(0));
        assert_eq!(account.snapshot()["trade_available"], "90.00");
        assert_eq!(
            crate::model::RESERVATION_VISITS.with(|visits| visits.get()),
            0
        );
        let mut second = record["segments"][0]["records"][1][2].clone();
        assert_eq!(account.apply(&second).unwrap().status, Status::Duplicate);
        second["command_id"] = json!("second");
        second["time"] = json!(5);
        second["payload"]["sequence"] = json!(2);
        for key in ["trade", "execution", "venue_trade", "fee_instruction"] {
            second["payload"][key] = json!(format!("second-{key}"));
        }
        assert_eq!(
            account.apply(&second).unwrap_err().0,
            "ACCOUNT_RESERVATION_SCOPE_OR_TERMINAL"
        );
        second["payload"]["reservation"] = json!("absent");
        assert_eq!(
            account.apply(&second).unwrap_err().0,
            "ACCOUNT_BUY_REQUIRES_RESERVATION"
        );
        assert_eq!(account.checkpoint_record().unwrap().0, record);
    }
    assert_eq!(cold.checkpoint().unwrap(), owner.checkpoint().unwrap());
    assert_eq!(
        cold.cash_flow_performance(&at(0)).unwrap().end().equity(),
        Some(&"102".parse().unwrap())
    );

    // 独立重建一个金额、仓位、价格均相同，仅成交归属不同的完整 Position。
    // 使用真实生产者重新签发估值，重算两条命令回执、前后摘要及证据字典。
    let mut alternate = onlyalpha_position::Manager::new_finite_cash(position_config).unwrap();
    let mut trade = position.checkpoint_record().unwrap().0["journal"][0].clone();
    trade["payload"]["execution"] = json!("different-execution");
    alternate.apply(&trade).unwrap();
    assert_eq!(
        alternate.account(INSTRUMENT).unwrap(),
        position.account(INSTRUMENT).unwrap()
    );
    let mut bad = record.as_ref().clone();
    let key = config["position_configuration"].as_str().unwrap();
    for index in [2, 3] {
        let command = &mut bad["segments"][0]["records"][index][2];
        let mut intent = command["payload"]["intent"].clone();
        intent["position_evidence"] = json!(alternate.checkpoint_record().unwrap().1);
        let alternate_effect = alternate.value(&intent).unwrap();
        command["payload"] = alternate_effect.replay_input();
        let receipt = crate::model::hash(command);
        let command_id = command["command_id"].as_str().unwrap().to_owned();
        bad["state"]["receipts"][&command_id] = json!(receipt);
        bad["positions"][key] = alternate_effect.position_prefix().unwrap().record();
    }
    bad["head"] = crate::checkpoint6_tests::seal(&mut bad["segments"]);
    let expected = crate::model::hash(&bad);
    assert_eq!(
        cold.restore_record(&bad, &expected).unwrap_err().0,
        "ACCOUNT_VALUATION_SOURCE_RELATION"
    );
    assert_eq!(cold.checkpoint().unwrap(), owner.checkpoint().unwrap());
}

#[test]
fn cash_flow_history_retains_same_time_facts_and_replays_exactly() {
    let (config, mut account, _) = setup();
    let genesis = at(0);
    let start = account.cash_flow_performance(&genesis).unwrap();
    assert_eq!(start.start().time_nanos(), 0);
    assert_eq!(
        start.report().time_weighted,
        Metric::Unavailable(UnavailableReason::EmptyWindow)
    );
    assert_eq!(start.end(), start.start());

    account
        .apply(&economic("profit", 180 * DAY, "REALIZED_PNL", "10.00"))
        .unwrap();
    let deposit = change("deposit", 180 * DAY, "DEPOSIT", "50.00");
    assert_eq!(account.apply(&deposit).unwrap().status, Status::Applied);
    assert_eq!(account.apply(&deposit).unwrap().status, Status::Duplicate);
    let mut repeated = deposit.clone();
    repeated["command_id"] = json!("deposit-redelivery");
    assert_eq!(account.apply(&repeated).unwrap().status, Status::Duplicate);
    account
        .apply(&change("withdraw", 180 * DAY, "WITHDRAWAL", "20.00"))
        .unwrap();
    let before_rejected = account.checkpoint().unwrap();
    assert_eq!(
        account
            .apply(&change("rejected", 180 * DAY, "WITHDRAWAL", "500.00"))
            .unwrap_err()
            .0,
        "ACCOUNT_WITHDRAWAL_BLOCKED"
    );
    assert_eq!(account.checkpoint().unwrap(), before_rejected);
    account
        .apply(&economic(
            "profit-close",
            365 * DAY,
            "REALIZED_PNL",
            "14.00",
        ))
        .unwrap();
    account
        .apply(&change("closing-deposit", 365 * DAY, "DEPOSIT", "25.00"))
        .unwrap();

    let result = account.cash_flow_performance(&genesis).unwrap();
    assert_eq!(result.report().time_weighted, value("0.21"));
    assert_eq!(result.end().equity(), Some(&"179".parse().unwrap()));
    assert_eq!(result.end().time_nanos(), 365 * DAY);
    assert_eq!(
        result.end().command_hash(),
        Some(result.flows()[2].command_hash())
    );
    let observations = result
        .flows()
        .iter()
        .map(|flow| {
            let valuation = flow.valuation().unwrap();
            assert_eq!(
                flow.valuation_evidence(),
                Some(&AccountCashFlowEquityEvidence::CashWithoutTrades)
            );
            (
                flow.sequence(),
                flow.source_fact(),
                flow.amount().to_string(),
                valuation.before.to_string(),
                valuation.after.to_string(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        observations,
        [
            (
                2,
                "source-deposit",
                "50.00".into(),
                "110.00".into(),
                "160.00".into()
            ),
            (
                4,
                "source-withdraw",
                "-20.00".into(),
                "160.00".into(),
                "140.00".into()
            ),
            (
                6,
                "source-closing-deposit",
                "25.00".into(),
                "154.00".into(),
                "179.00".into()
            ),
        ]
    );
    let checkpoint = account.checkpoint().unwrap();
    assert_eq!(result.checkpoint(), checkpoint.1);
    assert_eq!(account.checkpoint().unwrap(), checkpoint);
    let mut foreign_config = config.clone();
    foreign_config["account"] = json!("foreign");
    let mut foreign = Manager::new(foreign_config).unwrap();
    assert!(foreign.restore(&checkpoint.0, &checkpoint.1).is_err());
    let mut restored = Manager::new(config).unwrap();
    restored.restore(&checkpoint.0, &checkpoint.1).unwrap();
    assert_eq!(restored.cash_flow_performance(&genesis).unwrap(), result);

    let onlyalpha_domain::execution_history::CommandJournal::Continuous(rows) =
        &mut restored.state.journal
    else {
        panic!("expected original journal")
    };
    rows.pop();
    assert_eq!(
        restored.cash_flow_performance(&genesis).unwrap_err().0,
        "PERFORMANCE_HISTORY_HEAD"
    );
}

#[test]
fn holding_valuation_must_cover_the_flow_instant_and_survive_only_continuous_flows() {
    let (_, mut account, mut position) = setup();
    open_position(&mut account, &mut position);
    valuation(&mut account, &position, 10, 2, 1, "11.00").unwrap();
    account
        .apply(&change("stale-based", 10, "DEPOSIT", "10.00"))
        .unwrap();
    let result = account.cash_flow_performance(&at(0)).unwrap();
    assert_eq!(result.flows().len(), 1);
    assert!(result.flows()[0].valuation().is_none());
    assert!(result.end().equity().is_none());
    assert_eq!(
        result.report().money_weighted,
        Metric::Unavailable(UnavailableReason::MissingValuation)
    );

    valuation(&mut account, &position, 12, 12, 2, "12.00").unwrap();
    account
        .apply(&change("fresh-first", 12, "DEPOSIT", "20.00"))
        .unwrap();
    account
        .apply(&change("fresh-second", 12, "WITHDRAWAL", "10.00"))
        .unwrap();
    let result = account.cash_flow_performance(&at(0)).unwrap();
    let first = result.flows()[1].valuation().unwrap();
    let second = result.flows()[2].valuation().unwrap();
    assert_eq!(first.before, "112".parse().unwrap());
    assert_eq!(first.after, "132".parse().unwrap());
    assert_eq!(second.before, first.after);
    assert_eq!(second.after, "122".parse().unwrap());
    assert!(matches!(
        result.flows()[1].valuation_evidence(),
        Some(AccountCashFlowEquityEvidence::PositionValuation { sequence: 5, .. })
    ));
    assert_eq!(
        result.flows()[1].valuation_evidence(),
        result.flows()[2].valuation_evidence()
    );
    assert_eq!(
        result.end().evidence(),
        result.flows()[2].valuation_evidence()
    );
    account.apply(&broker(&account, 12, 1)).unwrap();
    let result = account.cash_flow_performance(&at(0)).unwrap();
    assert!(
        result.end().evidence().is_none(),
        "nonduplicate commands break the valuation group"
    );
    assert_eq!(
        valuation(&mut account, &position, 11, 11, 3, "13.00")
            .unwrap_err()
            .0,
        "ACCOUNT_TIME_REGRESSION"
    );
    valuation(&mut account, &position, 365 * DAY, 365 * DAY, 3, "12.00").unwrap();
    let result = account.cash_flow_performance(&at(0)).unwrap();
    assert_eq!(
        result.report().time_weighted,
        Metric::Unavailable(UnavailableReason::MissingValuation)
    );
    assert_eq!(
        result.report().money_weighted,
        value("0.016666666666666667")
    );
}

#[test]
fn position_valuation_cannot_override_unreconciled_cash() {
    let (_, mut account, mut position) = setup();
    open_position(&mut account, &mut position);
    let mut mismatch = broker(&account, 10, 1);
    mismatch["payload"]["cash"] = json!("91.00");
    account.apply(&mismatch).unwrap();
    assert_eq!(
        account.snapshot()["flags"],
        json!(["BROKER_LOCAL_CONFLICT"])
    );
    valuation(&mut account, &position, 11, 11, 1, "12.00").unwrap();
    let unqualified = account.cash_flow_performance(&at(0)).unwrap();
    assert_eq!(
        unqualified.report().money_weighted,
        Metric::Unavailable(UnavailableReason::MissingValuation)
    );
    assert_eq!(
        unqualified.report().time_weighted,
        Metric::Unavailable(UnavailableReason::MissingValuation)
    );
    account
        .apply(&change("retained", 11, "DEPOSIT", "5.00"))
        .unwrap();
    let result = account.cash_flow_performance(&at(0)).unwrap();
    assert_eq!(result.flows()[0].amount(), &"5".parse().unwrap());
    assert_eq!(result.flows()[0].source_fact(), "source-retained");
    assert!(result.flows()[0].valuation().is_none());
    assert!(result.end().evidence().is_none());

    let closing = 365 * DAY;
    account.apply(&broker(&account, closing, 2)).unwrap();
    assert_eq!(account.snapshot()["flags"], json!([]));
    valuation(&mut account, &position, closing, closing, 2, "12.00").unwrap();
    let result = account.cash_flow_performance(&at(0)).unwrap();
    assert_eq!(
        result.report().money_weighted,
        value("0.019047619047619048")
    );
    assert_eq!(
        result.report().time_weighted,
        Metric::Unavailable(UnavailableReason::MissingValuation)
    );
    assert!(result.end().evidence().is_some());
    assert_eq!(result.end().equity(), Some(&"107".parse().unwrap()));
}

#[test]
fn funding_profit_is_not_an_external_capital_flow() {
    let (mut config, mut account, _) = setup();
    account
        .apply(&economic("funding", 365 * DAY, "FUNDING", "10.00"))
        .unwrap();
    let result = account.cash_flow_performance(&at(0)).unwrap();
    assert!(result.flows().is_empty());
    assert_eq!(result.report().time_weighted, value("0.10"));
    assert_eq!(result.report().money_weighted, value("0.10"));
    config["schema_version"] = json!(3);
    config["account_type"] = json!("LINEAR_PERPETUAL");
    let perpetual = Manager::new_checkpoint5(config).unwrap();
    assert_eq!(
        perpetual.cash_flow_performance(&at(0)).unwrap_err().0,
        "ACCOUNT_CASH_FLOW_UNSUPPORTED_ACCOUNT_TYPE"
    );
}
