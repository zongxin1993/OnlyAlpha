//! 两个交易入口复用正式研究已确认、已发布、已构建的同一笔 $close，不另建因子。
use super::{research_novelty::ResearchFixture, sha256, unique_command};
use onlyalpha_domain::{
    base::OnlyDomainModel, calendar::OnlyTradingCalendar, market::OnlyBarSemantic,
};
use onlyalpha_json::{Value, json};
use onlyalpha_runtime::trading::backtest::single_instrument_input_binding;
use onlyalpha_strategy::{
    callback::{StrategyParameter, StrategySchedule},
    definition::{CALLBACK_WIT_VERSION, FactorBinding, StrategyDefinition},
};
use std::collections::BTreeMap;

fn definition(scope: &Value, calendar: &str, artifact: &str, revision: &str) -> StrategyDefinition {
    const MINUTE: i64 = 60_000_000_000;
    let start = scope["start_ns"].as_i64().unwrap();
    assert_eq!(scope["end_ns"], start + 1440 * MINUTE);
    let calendar = OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":calendar},
        "venue_id":{"schema_version":1,"value":"BINANCE"},"timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"continuous","opens_at":"00:00:00","closes_at":"00:00:00",
          "session_type":"CONTINUOUS","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],
        "holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],
        "calendar_version":1,"effective_from":null,"effective_to":null
    })).unwrap();
    let binding = single_instrument_input_binding(
        &scope["instrument_id"].as_str().unwrap().parse().unwrap(),
        &OnlyBarSemantic::fixed_duration(1.into(), None).unwrap(),
        &calendar,
    )
    .unwrap();
    let mut params = BTreeMap::from([
        (
            "open_at_ns".into(),
            StrategyParameter::Integer(start + 955 * MINUTE),
        ),
        (
            "close_at_ns".into(),
            StrategyParameter::Integer(start + 965 * MINUTE),
        ),
    ]);
    let decimal = |text: &str| StrategyParameter::Decimal(text.parse().unwrap());
    if scope["market"] == "SPOT" {
        params.insert("target_quantity".into(), decimal("0.00200"));
    } else {
        params.insert("quantity".into(), decimal("0.002"));
        params.insert("buy_limit".into(), decimal("61050.00"));
        params.insert("sell_limit".into(), decimal("61060.00"));
    }
    StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        artifact.into(),
        [(
            "close".into(),
            FactorBinding {
                revision: revision.into(),
                expression_sha256: sha256(b"$close"),
            },
        )]
        .into(),
        params,
        binding,
    )
    .unwrap()
}

pub(super) async fn publish(fixture: &ResearchFixture) -> Value {
    let scope = fixture.day.as_ref().unwrap().scope();
    let (entry, calendar) = match scope["market"].as_str().unwrap() {
        "SPOT" => (
            "official_minute_spot_round_trip",
            "binance-spot-offline-minute-replay-v1",
        ),
        "USDM" => (
            "official_minute_usdm_day_long",
            "ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V1",
        ),
        _ => panic!("未知交易市场"),
    };
    let request = fixture.request();
    assert_eq!(&request["source_scope"], scope);
    assert_eq!(request["parameters"], json!({}));
    let mut operator = fixture.operator();
    let ready = operator
        .call(
            "observe_factor_ready",
            &json!({
                "factor_confirmation_command_id":request["factor_confirmation_command_id"],
                "factor_publication_command_id":request["factor_publication_command_id"],
                "parameters":request["parameters"],
            }),
        )
        .await
        .unwrap();
    assert_eq!(ready, fixture.ready);
    for field in ["parameters_fingerprint", "requested_parameters_fingerprint"] {
        assert_eq!(ready[field], sha256(b"{}"));
    }
    let mut callback = operator
        .call(
            "describe_private_strategy_callback",
            &json!({"entry_point":entry}),
        )
        .await
        .unwrap();
    assert_eq!(callback["interface_version"], CALLBACK_WIT_VERSION);
    assert_eq!(callback["entry_point"], entry);
    let manifest = callback
        .as_object_mut()
        .unwrap()
        .remove("artifact_sha256")
        .unwrap();
    callback["definition"] = definition(
        scope,
        calendar,
        manifest.as_str().unwrap(),
        ready["factor_revision_fingerprint"].as_str().unwrap(),
    )
    .to_record();
    callback["factor_publications"] = json!({"close":{
        "factor_id":ready["factor_id"],"parameters":request["parameters"],
        "confirmation_command_id":request["factor_confirmation_command_id"],
        "publication_command_id":request["factor_publication_command_id"],
    }});
    let id = format!(
        "private.strategy.minute-{}",
        unique_command().as_str().replace('-', "")
    );
    let save = json!({"command_id":unique_command().as_str(),"strategy_id":id,
        "expected_revision_fingerprint":null,"expected_draft_fingerprint":null,"callback":callback});
    let mut wrong = save.clone();
    wrong["command_id"] = json!(unique_command().as_str());
    wrong["callback"]["factor_publications"]["close"]["parameters"] = json!({"window":1});
    assert_eq!(
        operator
            .call("save_private_strategy_draft", &wrong)
            .await
            .unwrap_err()["code"],
        "INVALID"
    );
    let mut wrong = save.clone();
    wrong["command_id"] = json!(unique_command().as_str());
    wrong["callback"]["definition"]["factors"]["close"]["revision"] = json!("a".repeat(64));
    assert_eq!(
        operator
            .call("save_private_strategy_draft", &wrong)
            .await
            .unwrap_err()["code"],
        "CONFLICT"
    );
    let draft = operator
        .call("save_private_strategy_draft", &save)
        .await
        .unwrap();
    let publish = json!({"command_id":unique_command().as_str(),"strategy_id":id,
        "save_command_id":save["command_id"],"draft_fingerprint":draft["draft_fingerprint"]});
    let revision = operator
        .call("publish_private_strategy_revision", &publish)
        .await
        .unwrap();
    assert_eq!(revision["revision"]["callback"], callback);
    assert_eq!(revision["revision"]["save_command_id"], save["command_id"]);
    assert_eq!(
        revision["revision"]["draft_fingerprint"],
        draft["draft_fingerprint"]
    );
    operator.close().await;
    let mut reader = fixture.operator();
    assert_eq!(
        reader
            .call("observe_private_strategy_revision", &publish)
            .await
            .unwrap(),
        revision
    );
    reader.close().await;
    json!({"kind":"MANUAL_STRATEGY","strategy_id":id,
        "strategy_revision_fingerprint":revision["revision_fingerprint"]})
}
