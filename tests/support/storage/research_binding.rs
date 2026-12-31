//! 以双端读回且已逐点核过官方日档的研究发布为基准，核对分钟策略的冻结与实际回调。
use super::{Queue, ResearchFixture, Study, string};
use crate::sha256;
use onlyalpha::publication::Published;
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar, time::OnlyUtcDateTime};
use onlyalpha_json::{Value, compact_bytes, json, parse_record};
use onlyalpha_operators::registry::NUMERIC_POLICY;
use onlyalpha_strategy::callback::canonical_decimal;

pub(super) async fn check(
    queue: &Queue,
    study: &Study,
    fixture: &ResearchFixture,
    publication: &Published,
    record: &Value,
) {
    let binding = publication.binding();
    let input = &record["body"]["input"];
    // 复跑可沿用首次晋升，但每次准备都有自己的验证和冻结。单条只读查询按两份原发布定位。
    let row = queue.client.query_one(
        "SELECT v.validation_payload, v.validation_fingerprint, s.definition_payload,
                r.specification_payload::jsonb->>'catalog_generation_fingerprint' AS catalog
           FROM public.backtest_run b
           JOIN public.strategy_validation_publication v
             ON v.preparation_command_id::text=b.admission_resolution_payload->>'preparation_command_id'
            AND v.validation_fingerprint=b.specification_payload->>'validation_fingerprint'
           JOIN public.strategy_freeze_record f ON f.preparation_command_id=v.preparation_command_id
            AND f.strategy_validation_fingerprint=v.validation_fingerprint
            AND f.freeze_record_fingerprint=b.specification_payload->>'freeze_record_fingerprint'
            AND f.strategy_fingerprint=b.specification_payload->>'strategy_fingerprint'
           JOIN public.strategy_catalog s ON s.strategy_fingerprint=f.strategy_fingerprint
           JOIN public.research_run r ON r.run_id=$3::text::uuid AND r.artifact_content_fingerprint=$4
          WHERE b.run_id=$1::text::uuid AND b.result_fingerprint=$2
            AND f.actor=$5 AND s.semantic_namespace_id=$6::text::uuid",
        &[&string(&binding["scope"]["run_id"]), &publication.fingerprint(),
          &study.run(), &string(&study.status["publication_fingerprint"]),
          &string(&binding["scope"]["owner"]), &string(&binding["scope"]["namespace"])],
    ).await.expect("原发布缺少对应的研究规格或本次策略冻结");
    let raw = row.get::<_, &str>("validation_payload").as_bytes();
    assert_eq!(sha256(raw), row.get::<_, &str>("validation_fingerprint"));
    let validation = parse_record(raw, 256 << 10).unwrap();
    assert_eq!(
        validation["preparation_command_id"],
        binding["preparation_command_id"]
    );
    assert_eq!(validation["run_id"], binding["scope"]["run_id"]);
    assert_eq!(validation["strategy_revision"], input["strategy_revision"]);
    assert_eq!(
        validation["generation"],
        study.record["runtime_generation_fingerprint"]
    );
    let material = &validation["material"];
    assert_eq!(material["input_fingerprint"], binding["input_fingerprint"]);
    assert_eq!(material["dataset"], input["minute"]["dataset"]);
    let definition = row.get::<_, &str>("definition_payload").as_bytes();
    assert_eq!(sha256(definition), binding["strategy_fingerprint"]);
    assert_eq!(
        parse_record(definition, 256 << 10).unwrap(),
        input["definition"]
    );
    let build = &material["strategy"];
    assert_eq!(
        build["strategy_fingerprint"],
        binding["strategy_fingerprint"]
    );
    assert_eq!(build["author_revision"], input["strategy_revision"]);
    assert_eq!(
        build["native"]["catalog_generation_fingerprint"],
        row.get::<_, &str>("catalog")
    );
    let member = |key: &str| {
        parse_record(string(&study.members[key]["content"]).as_bytes(), 16 << 20).unwrap()
    };
    let proof = member("causal_evidence");
    let day = fixture.day.as_ref().expect("缺少原市场的整日封存");
    day.assert_dataset(&input["minute"]["dataset"]);
    assert_eq!(
        day.scope()["source_id"],
        crate::research_novelty::single_source(&study.record)["source_scope"]["source_id"]
    );
    check_factor(&study.record, &fixture.ready, build, input, &proof["body"]);
    check_axis(
        &study.record,
        &proof["axis"],
        &member("calculation_values"),
        &record["body"],
    );
}

fn check_factor(request: &Value, ready: &Value, build: &Value, input: &Value, proof: &Value) {
    let revision = &ready["factor_revision_fingerprint"];
    assert_eq!(
        input["factors"],
        json!({"close":{"revision":revision,"expression":"$close"}})
    );
    assert_eq!(
        input["definition"]["factors"],
        json!({"close":{
            "revision":revision,"expression_sha256":sha256(b"$close")
        }})
    );
    assert_eq!(input["definition"]["numeric_policy"], NUMERIC_POLICY);
    let factor = &build["factors"]["close"];
    assert_eq!(factor["revision"], *revision);
    assert_eq!(
        factor["publication"],
        json!({
            "factor_id":ready["factor_id"],"parameters":request["parameters"],
            "confirmation_command_id":request["factor_confirmation_command_id"],
            "publication_command_id":request["factor_publication_command_id"]
        })
    );
    assert_eq!(factor["parameters"], json!({}));
    assert_eq!(
        factor["bound_program"],
        json!({
            "canonical":"$close","fingerprint":proof["feature_expression"],
            "inputs":["close"],"operators":[],"minimum_observations":1
        })
    );
    for key in [
        "source_sha256",
        "program_fingerprint",
        "parameters_fingerprint",
        "requested_parameters_fingerprint",
        "certificate_fingerprint",
        "proof_fingerprint",
        "interface_fingerprint",
    ] {
        assert_eq!(factor[key], ready[key], "{key}");
    }
    for artifact in [
        &factor["builder_artifact"],
        &factor["primitive_artifact"],
        &build["native"]["executable_sha256"],
        &input["release"]["artifact_sha256"],
    ] {
        assert_eq!(*artifact, ready["builder_artifact_fingerprint"]);
    }
}

fn check_axis(request: &Value, axis: &Value, values: &Value, body: &Value) {
    let input = &body["input"];
    let selected = crate::research_novelty::single_source(request);
    let scope = &selected["source_scope"];
    let source = &input["minute"]["dataset"]["selection"];
    assert_eq!(
        source["market_data_revision_fingerprint"],
        selected["source_revision_fingerprint"]
    );
    assert_eq!(input["minute"]["data_version"], scope["data_version"]);
    assert_eq!(source["instrument_id"], scope["instrument_id"]);
    for key in ["start_ns", "end_ns"] {
        assert_eq!(source[key].as_i64().unwrap().to_string(), scope[key]);
    }
    assert_eq!(body["contract"], "ONLYALPHA_MINUTE_CAUSAL_V2");
    let bars = &super::minute_economics::unpack_day(&input["bars"]);
    let events = &super::minute_economics::unpack_day(&body["evidence"]["observations"]);
    for series in [
        bars,
        events,
        axis.as_array().unwrap(),
        values.as_array().unwrap(),
    ] {
        assert_eq!(series.len(), 1440);
    }
    let source_id = sha256(&compact_bytes(source));
    let ns = |t: &OnlyUtcDateTime| i64::try_from(t.timestamp().total_nanoseconds()).unwrap();
    for (i, raw) in bars.iter().enumerate() {
        let bar = OnlyBar::from_record(raw).unwrap();
        assert_eq!(
            axis[i],
            json!([
                bar.instrument_id().to_string(),
                ns(bar.bar_start()),
                ns(bar.bar_end()),
                ns(bar.ts_event()),
                raw["revision"]
            ]),
            "成交柱 {i}"
        );
        let event = &events[i];
        let identity = json!({"schema_version":1,"source":source_id,"sequence":i+1,
            "data_version":selected["source_revision_fingerprint"],"bar":raw});
        assert_eq!(
            event["input_identity"],
            sha256(&compact_bytes(&identity)),
            "回调输入 {i}"
        );
        assert_eq!(event["timestamp_ns"], ns(bar.ts_init()), "可见时刻 {i}");
        assert_eq!(
            event["timestamp_ns"], values[i]["timestamp_ns"],
            "研究时刻 {i}"
        );
        assert_eq!(
            event["close"],
            canonical_decimal(bar.close().value()).unwrap(),
            "回调收盘价 {i}"
        );
        assert_eq!(event["close"], values[i]["feature"], "研究因子 {i}");
    }
}
