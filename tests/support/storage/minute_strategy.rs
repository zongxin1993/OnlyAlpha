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

fn input(scope: &Value, calendar: &str) -> onlyalpha_strategy::definition::StrategyInputBinding {
    let calendar = OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":calendar},
        "venue_id":{"schema_version":1,"value":"BINANCE"},"timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"continuous","opens_at":"00:00:00","closes_at":"00:00:00",
          "session_type":"CONTINUOUS","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],
        "holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],
        "calendar_version":1,"effective_from":null,"effective_to":null
    })).unwrap();
    single_instrument_input_binding(
        &scope["instrument_id"].as_str().unwrap().parse().unwrap(),
        &OnlyBarSemantic::fixed_duration(1.into(), None).unwrap(),
        &calendar,
    )
    .unwrap()
}

fn definition(scope: &Value, calendar: &str, artifact: &str, revision: &str) -> StrategyDefinition {
    const MINUTE: i64 = 60_000_000_000;
    let start = scope["start_ns"].as_i64().unwrap();
    // 定时策略在结算槽前后各五分钟发单，下一根柱才有成交资格。
    let (slot, buy, sell) = if scope["market"] == "USDM" && scope["end_ns"] == start + 7200 * MINUTE
    {
        (5760, "45200.00", "45100.00")
    } else {
        assert_eq!(scope["end_ns"], start + 1440 * MINUTE);
        (960, "61050.00", "61060.00")
    };
    let binding = input(scope, calendar);
    let decimal = |text: &str| StrategyParameter::Decimal(text.parse().unwrap());
    let mut params = BTreeMap::from([
        (
            "open_at_ns".into(),
            StrategyParameter::Integer(start + (slot - 5) * MINUTE),
        ),
        (
            "close_at_ns".into(),
            StrategyParameter::Integer(start + (slot + 5) * MINUTE),
        ),
        ("buy_limit".into(), decimal(buy)),
        ("sell_limit".into(), decimal(sell)),
    ]);
    if scope["market"] == "SPOT" {
        params.insert("target_quantity".into(), decimal("0.00200"));
    } else {
        params.insert("quantity".into(), decimal("0.002"));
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

/// 同一条发布记录分别以 5、20 构建，交易宿主只接收已发布策略。
pub(super) async fn publish_mean(source: &Value) -> (Value, Vec<(Value, Value)>) {
    use super::{
        factor_confirmation::publish_test_factor, research_operator::Operator,
        runtime_generation::binary,
    };
    let published = publish_test_factor(
        &crate::subject(),
        "sma",
        include_str!("../../../examples/tb-lib/indicator/sma.json"),
    )
    .await;
    let executable = binary("A");
    let mut operator = Operator::open(&executable, "onlyalpha-storage-operator");
    let mut factors = BTreeMap::new();
    let mut publications = json!({});
    let mut checks = Vec::new();
    for (alias, period) in [("fast", 5), ("slow", 20)] {
        let mut request = json!({"factor_confirmation_command_id":published.confirmation_command_id().as_str(),
            "factor_publication_command_id":published.publication_command_id().as_str(),"parameters":{"period":period}});
        let ready = operator.call("build_factor", &request).await.unwrap();
        assert_eq!(
            ready,
            operator
                .call("observe_factor_ready", &request)
                .await
                .unwrap()
        );
        assert_eq!(ready["factor_id"], published.factor_id());
        assert_eq!(
            ready["factor_revision_fingerprint"],
            published.revision_fingerprint()
        );
        factors.insert(
            alias.into(),
            FactorBinding {
                revision: published.revision_fingerprint().into(),
                expression_sha256: ready["expression_sha256"].as_str().unwrap().into(),
            },
        );
        publications[alias] = json!({"factor_id":published.factor_id(),"parameters":request["parameters"],
            "confirmation_command_id":request["factor_confirmation_command_id"],
            "publication_command_id":request["factor_publication_command_id"]});
        request["parameters"] = json!({"period":{"integer":period.to_string()}});
        checks.push((request, ready));
    }
    assert_ne!(
        checks[0].1["expression_sha256"],
        checks[1].1["expression_sha256"]
    );
    let mut callback = operator
        .call(
            "describe_private_strategy_callback",
            &json!({"entry_point":"moving_average_strategy"}),
        )
        .await
        .unwrap();
    assert_eq!(callback["interface_version"], CALLBACK_WIT_VERSION);
    let artifact = callback
        .as_object_mut()
        .unwrap()
        .remove("artifact_sha256")
        .unwrap();
    let parameters = [
        ("target_quantity", "0.003"),
        ("buy_limit", "59900"),
        ("sell_limit", "59000"),
    ]
    .into_iter()
    .map(|(key, value)| {
        (
            key.into(),
            StrategyParameter::Decimal(value.parse().unwrap()),
        )
    })
    .collect();
    callback["definition"] = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        artifact.as_str().unwrap().into(),
        factors,
        parameters,
        input(source, "binance-spot-offline-minute-replay-v1"),
    )
    .unwrap()
    .to_record();
    callback["factor_publications"] = publications;
    (save_minute(operator, callback).await, checks)
}

#[cfg(target_os = "linux")]
pub(super) async fn publish_perpetual(first: &Value, five: &Value) -> [Value; 2] {
    use super::{
        factor_confirmation::publish_test_factor, research_operator::Operator,
        runtime_generation::binary,
    };
    let name = format!("close_{}", unique_command().as_str().replace('-', ""));
    let asset = json!({"factor_set":"onlyalpha.private","factor_set_version":"1","name":name,"expression":"$close"});
    let factor = publish_test_factor(&crate::subject(), &name, &asset.to_string()).await;
    let mut operator = Operator::open(&binary("A"), "onlyalpha-storage-operator");
    let request = json!({"factor_confirmation_command_id":factor.confirmation_command_id().as_str(),
            "factor_publication_command_id":factor.publication_command_id().as_str(),"parameters":{}});
    let ready = operator.call("build_factor", &request).await.unwrap();
    assert_eq!(ready["expression_sha256"], sha256(b"$close"));
    let mut callback = operator
        .call(
            "describe_private_strategy_callback",
            &json!({"entry_point":"official_minute_usdm_day_long"}),
        )
        .await
        .unwrap();
    let artifact = callback
        .as_object_mut()
        .unwrap()
        .remove("artifact_sha256")
        .unwrap();
    let timed = |source: &Value| {
        let mut scope = source.clone();
        scope["market"] = json!("USDM");
        definition(
            &scope,
            "ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V1",
            artifact.as_str().unwrap(),
            factor.revision_fingerprint(),
        )
        .to_record()
    };
    callback["factor_publications"] = json!({"close":{"factor_id":factor.factor_id(),"parameters":{},
        "confirmation_command_id":request["factor_confirmation_command_id"],
        "publication_command_id":request["factor_publication_command_id"]}});
    // 两个窗口绑定同一份已构建的 $close，分别冻结定时参数与限价。
    callback["definition"] = timed(first);
    let original = save_minute(operator, callback.clone()).await;
    callback["definition"] = timed(five);
    let operator = Operator::open(&binary("A"), "onlyalpha-storage-operator");
    [original, save_minute(operator, callback).await]
}

async fn save_minute(mut operator: super::research_operator::Operator, callback: Value) -> Value {
    let executable = super::runtime_generation::binary("A");
    let id = format!(
        "private.strategy.mean-{}",
        unique_command().as_str().replace('-', "")
    );
    let save = json!({"command_id":unique_command().as_str(),"strategy_id":id,
        "expected_revision_fingerprint":null,"expected_draft_fingerprint":null,"callback":callback});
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
    operator.close().await;
    let mut reader =
        super::research_operator::Operator::open(&executable, "onlyalpha-storage-operator");
    assert_eq!(
        reader
            .call("observe_private_strategy_revision", &publish)
            .await
            .unwrap(),
        revision
    );
    reader.close().await;
    json!({"strategy_id":id,"strategy_revision_fingerprint":revision["revision_fingerprint"]})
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
    assert_eq!(
        &crate::research_novelty::single_source(&request)["source_scope"],
        scope
    );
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
            &json!({"entry_point":entry,"market":scope["market"],"instrument_id":scope["instrument_id"]}),
        )
        .await
        .unwrap();
    assert_eq!(callback["interface_version"], CALLBACK_WIT_VERSION);
    assert_eq!(callback["entry_point"], entry);
    let binding = callback
        .as_object_mut()
        .unwrap()
        .remove("input_binding")
        .unwrap();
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
    // 由独立构造的原始日历、标的和柱语义校验操作员回执，再按正式草稿格式保存。
    let expected = &callback["definition"];
    assert_eq!(
        binding,
        json!({
            "universe_sha256":expected["universe_sha256"],
            "bar_semantic_sha256":expected["bar_semantic_sha256"],
            "calendar_version":expected["calendar_version"],
            "visibility_policy_sha256":expected["visibility_policy_sha256"],
        })
    );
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
