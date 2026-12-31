use super::*;

#[test]
fn reader_distinguishes_access_identity_and_connectivity() {
    use crate::storage::{PreflightError, StorageError};
    assert_eq!(
        Error::from(StorageError::Startup(PreflightError::PostgresPermissions)),
        Error::Denied
    );
    assert_eq!(
        Error::from(StorageError::Startup(PreflightError::PostgresIdentity)),
        Error::Mismatch
    );
    assert_eq!(Error::from(StorageError::Unavailable), Error::Unavailable);
}

#[test]
fn spot_ownership_must_extend_to_the_runtime_not_only_the_envelope() {
    let mut binding = json!({"runtime_generation":"d".repeat(64),"scope":{"run_id":"first"}});
    let configuration =
        json!({"runtime":"first","runtime_kind":"BACKTEST","generation":"d".repeat(64)});
    assert!(spot::ownership(&binding, &configuration).is_ok());
    binding["scope"]["run_id"] = json!("different");
    assert!(spot::ownership(&binding, &configuration).is_err());
    binding["scope"]["run_id"] = json!("first");
    binding["runtime_generation"] = json!("f".repeat(64));
    assert!(spot::ownership(&binding, &configuration).is_err());
}

#[test]
fn member_limit_does_not_reject_large_publications() {
    assert_eq!(member_bytes([32 << 20; 4]), Ok(128 << 20));
    assert_eq!(member_bytes([40 << 20; 4]), Ok(160 << 20));
    assert_eq!(member_bytes([ROW_BYTES, 1]), Ok(ROW_BYTES + 1));
    assert_eq!(member_bytes([ROW_BYTES + 1]), Ok(ROW_BYTES + 1));
    assert_eq!(member_bytes([1, usize::MAX]), Err(Error::BudgetExceeded));
}

#[test]
fn empty_or_partial_execution_is_not_a_valid_no_trade_run() {
    // NautilusTrader #5457 与 LEAN #10418，策略能结束不能证明完整处理了每个行情时点。
    let rows = json!([
        {"schema_version":1,"sequence":1,"family":"OPEN","body":{"status":"NO_PENDING"}},
        {"schema_version":1,"sequence":2,"family":"BAR","body":{"source_sequence":1}},
        {"schema_version":1,"sequence":3,"family":"END","body":{"schema_version":1}}
    ]);
    let axis = spot::fact_axis(&rows, 1).unwrap();
    assert_eq!(axis.0, 3);
    assert!(spot::fact_axis(&rows, 2).is_err());
    assert!(spot::fact_axis(&json!([]), 1).is_err());
    for key in ["sequence", "schema_version", "extra"] {
        let mut broken = rows.clone();
        broken[1][key] = json!(3);
        assert!(spot::fact_axis(&broken, 1).is_err(), "{key}");
    }
}

fn identity(id: &str) -> Value {
    json!({"run_id":id,"attempt_id":"634293c9-1b31-4466-b567-319b4de067b4",
        "worker_id":"bfdf01c6-5024-4df4-a6a8-bd4fc0c7a14c","attempt_number":1,"fence":1,
        "generation":"d".repeat(64)})
}

fn research_fixture() -> (Value, Value, Value) {
    research_fixture_for(&crate::worker::research::probe_input().unwrap())
}

fn research_fixture_for(input: &Value) -> (Value, Value, Value) {
    use onlyalpha_calculation::factor_expr::FactorExpr;
    let study = admission::study_for(input).unwrap();
    let result = crate::worker::research::compute(input)
        .unwrap()
        .into_members();
    let axis = Value::Array(
        array(&input["rows"])
            .unwrap()
            .iter()
            .map(|r| {
                let end = r[0].as_i64().unwrap();
                json!([input["instrument"], end - 60_000_000_000i64, end, end, 0])
            })
            .collect(),
    );
    let expr = FactorExpr::compile("Mean($close, 3)").unwrap();
    let target = study.target().unwrap();
    let revision = "e".repeat(64);
    let id = format!("market-data-revision:{revision}");
    let scope = json!({"instrument_id":input["instrument"], "data_version":"controlled",
        "source_id":"controlled","start_ns":0,"end_ns":720000000000_i64});
    let source = json!({"revision_id":id, "revision_fingerprint":revision,
        "data_kind":"BAR","instrument_id":input["instrument"],"source_id":"controlled"});
    let prepared = json!({
        "specification":{"study":input["study"],"runtime_generation_fingerprint":"d".repeat(64),
            "dataset_snapshot_fingerprint":input["snapshot"],"revision":{"revision_fingerprint":input["revision"]},
            "candidate":{"expression":expr.canonical(),"graph_fingerprint":expr.fingerprint()},
            "target_expression":{"fingerprint":target.fingerprint(),"canonical":target.canonical(),"horizon_bars":1}},
        "authoring":{"ready":{"parameters_fingerprint":"a".repeat(64)}},
        "dataset_axis_fingerprint":hash(&axis),"warmup_rows":2,
        "dataset_lineage":{"market_data_revision_bindings":[source]},
        "dataset_manifest":{"row_count":12,"definition":{"instruments":[input["instrument"]]},
            "provenance":[{"instrument_id":input["instrument"],"source_id":"controlled",
                "data_version":"controlled","source_metadata":{"sealed_input":{"scope":scope,"segments":[],"evidence":{
                "revision":{"revision_id":id,"fingerprint":revision,"scope":scope},
                "seal":{"revision_id":id,"revision_fingerprint":revision,"seal_id":format!("seal:{}", "c".repeat(64))}
            }}}}]}
    });
    let frozen = admission::frozen_binding(
        &admission::AuthenticatedSubject::from_authenticated_identity("probe").unwrap(),
        "test",
        "0458000f-9248-4bfd-8bfb-96e2c7e9dc36",
        &prepared,
    )
    .unwrap();
    (frozen, axis, result)
}

#[test]
fn research_source_revision_uses_the_projected_market_revision() {
    let (binding, _, _) = research_fixture();
    assert_eq!(binding["market"]["source_revision"], "e".repeat(64));
}

#[test]
fn research_source_revision_is_checked_even_after_resealing() {
    let (binding, axis, result) = research_fixture();
    let prepare = |binding: &Value| {
        assemble(
            Inputs {
                binding: binding.clone(),
                axis: axis.clone(),
            },
            Payload::Research(compact_text(&result)),
            identity(text(&binding["scope"]["run_id"]).unwrap()),
        )
    };
    let mut original = prepare(&binding).unwrap();
    let mut cause = parse(&original.members[1].content).unwrap();
    for (path, replacement) in [
        ("/source_revision", Value::Null),
        ("/source_revision", json!("f".repeat(64))),
        ("/manifest/provenance", json!([])),
        ("/lineage/market_data_revision_bindings", json!([])),
        (
            "/manifest/provenance/0/source_metadata/sealed_input/evidence/revision/fingerprint",
            Value::Null,
        ),
        (
            "/manifest/provenance/0/source_metadata/sealed_input/evidence/revision/revision_id",
            json!("wrong"),
        ),
        (
            "/manifest/provenance/0/source_metadata/sealed_input/evidence/seal/revision_fingerprint",
            json!("f".repeat(64)),
        ),
        (
            "/manifest/provenance/0/source_metadata/sealed_input/evidence/seal/revision_id",
            json!("wrong"),
        ),
        (
            "/lineage/market_data_revision_bindings/0/revision_id",
            json!("wrong"),
        ),
        (
            "/lineage/market_data_revision_bindings/0/revision_fingerprint",
            json!("f".repeat(64)),
        ),
    ] {
        let mut changed = binding.clone();
        *changed["market"].pointer_mut(path).unwrap() = replacement;
        cause["binding"] = json!(hash(&changed));
        original.members[1].content = compact_text(&cause);
        assert_eq!(
            verify(&changed, &original.members),
            Err(Error::Integrity),
            "{path}"
        );
        assert!(matches!(prepare(&changed), Err(Error::Integrity)), "{path}");
    }
}

pub(crate) fn research_candidate(parameters: &str) -> (Value, Prepared) {
    let (mut binding, axis, result) = research_fixture();
    binding["factor_bindings"][0]["parameters"] = json!(parameters);
    let candidate = research_roundtrip(&binding, axis, &result);
    (binding, candidate)
}

/// 模拟已回收的尝试身份，经正式装配和读取复核，不提交数据库事务。
pub(crate) fn research_roundtrip(binding: &Value, axis: Value, result: &Value) -> Prepared {
    let joined = identity(text(&binding["scope"]["run_id"]).unwrap());
    let candidate = assemble(
        Inputs {
            binding: binding.clone(),
            axis,
        },
        Payload::Research(compact_text(result)),
        joined,
    )
    .unwrap();
    assert_eq!(
        verify(binding, &candidate.members).unwrap(),
        candidate.references
    );
    candidate
}

#[test]
fn research_retains_original_axis_and_independent_scientific_identity() {
    let (mut frozen, axis, result) = research_fixture();
    let prepare = |f: &Value, axis: &Value| {
        assemble(
            Inputs {
                binding: f.clone(),
                axis: axis.clone(),
            },
            Payload::Research(compact_text(&result)),
            identity(f["scope"]["run_id"].as_str().unwrap()),
        )
    };
    let mut first = prepare(&frozen, &axis).unwrap();
    // 独立展开 12 根收盘价的三点均值和下一柱收益，按每段四对有效值核算。
    // 开发段 Pearson、Spearman 分别为 -0.970142500145、-0.894427191，样本外均为 -1。
    assert_eq!(
        parse(&first.members[2].content).unwrap()["scientific_plan"],
        "31688cceee2df1e0ffa4410c32a810b846b8a9655805640b1f93d84818f0ba8a"
    );
    assert_eq!(
        first.references,
        References::Research {
            scientific: "3fc012d157bb3b10393c60ad0443e251fc1141d23ff5ed63908ab70d54789e6b".into()
        }
    );
    assert_eq!(verify(&frozen, &first.members).unwrap(), first.references);
    assert!(verify(&frozen, &first.members[..3]).is_err());
    first.members.swap(0, 3);
    assert!(verify(&frozen, &first.members).is_err());
    first.members.swap(0, 3);
    let mut wrong = axis.clone();
    wrong[3][4] = json!(1);
    assert!(prepare(&frozen, &wrong).is_err());
    let mut changed = frozen.clone();
    changed["market"]["axis"] = json!(hash(&wrong));
    changed["result_plan"]["members"][0]["axis"] = json!(hash(&wrong));
    assert_ne!(
        first.references,
        prepare(&changed, &wrong).unwrap().references
    );
    first.members[3].content.push(' ');
    assert!(verify(&frozen, &first.members).is_err());
    frozen["scope"]["run_id"] = json!("9ec3a183-bdb6-4919-9b8e-0ba187b79e21");
    let second = prepare(&frozen, &axis).unwrap();
    assert_eq!(first.references, second.references);
    assert_ne!(first.members[1].content, second.members[1].content);
    frozen["factor_bindings"][0]["parameters"] = json!("b".repeat(64));
    assert_ne!(
        first.references,
        prepare(&frozen, &axis).unwrap().references
    );
}

#[test]
fn scientific_identity_tracks_recomputed_out_of_sample_correlations() {
    let prepare = |input: &Value, expected: &str| {
        let (binding, axis, result) = research_fixture_for(input);
        let sample = &result["STATISTICS"][1];
        assert_eq!(sample["diagnostics"]["complete_pairs"], 4);
        for metric in ["pearson", "spearman"] {
            assert_eq!(sample[metric]["point"]["status"], "VALID");
            assert_eq!(sample[metric]["point"]["decimal_value"], expected);
        }
        let candidate = assemble(
            Inputs {
                binding: binding.clone(),
                axis,
            },
            Payload::Research(compact_text(&result)),
            identity(text(&binding["scope"]["run_id"]).unwrap()),
        )
        .unwrap();
        assert_eq!(
            verify(&binding, &candidate.members).unwrap(),
            candidate.references
        );
        candidate
    };
    let mut input = crate::worker::research::probe_input().unwrap();
    let original = prepare(&input, "-1");
    // 样本外四个均值为 [56,56,56,28] / 3，前三个收益均为 -1/2。
    // 末价从 8 改为 1，第四个收益从 1 变为 -3/4，两种相关系数都反号。
    input["rows"][11][1] = json!("1");
    let prices: Vec<_> = array(&input["rows"])
        .unwrap()
        .iter()
        .map(|r| &r[1])
        .collect();
    let snapshot = hash(&json!([input["instrument"], 60_000_000_000i64, prices]));
    input["snapshot"] = json!(snapshot);
    let changed = prepare(&input, "1");
    assert_ne!(original.references, changed.references);

    // 按契约独立展开新序列的 12 个 Q12 值、两段统计及诊断。固定新计划和新计算值，
    // 两个科学内容摘要只差样本外点估计，防止仅凭行情快照或计算值变化通过。
    let report = parse(&changed.members[2].content).unwrap();
    let expected = |content: &str| References::Research {
        scientific: hash(&json!([
            "ONLYALPHA_FACTOR_RESEARCH_SCIENTIFIC_RESULT_V1",
            report["scientific_plan"],
            content
        ])),
    };
    assert_eq!(
        changed.references,
        expected("42094c737b40fc924e8d0efd4b033e1a47674db811adbf9fff937d598d7c89a7")
    );
    assert_ne!(
        changed.references,
        expected("4d75856b760c2b3634d3b45725c9a35cee4d05e6cc1a6ca69b063853e845159d")
    );
}

#[test]
fn forged_statistics_are_rejected_even_with_new_report_and_causal_links() {
    let (binding, axis, result) = research_fixture();
    for path in [
        "/0/plan_digest",
        "/1/input_digest",
        "/0/pearson/point/status",
        "/1/plan/family/0/metric",
    ] {
        let mut altered = result.clone();
        *altered["STATISTICS"].pointer_mut(path).unwrap() = json!("a".repeat(64));
        altered["RESEARCH_REPORT"]["statistics"] = json!(hash(&altered["STATISTICS"]));
        let joined = identity(text(&binding["scope"]["run_id"]).unwrap());
        assert!(
            assemble(
                Inputs {
                    binding: binding.clone(),
                    axis: axis.clone()
                },
                Payload::Research(compact_text(&altered)),
                joined
            )
            .is_err(),
            "{path}"
        );
    }
}

// 在受控绑定下独立核对四个成员和冷读。仅使用本地成员原文，不签发 Worker 完成证明。
pub(crate) fn minute_roundtrip(mut input: Value, metadata: &Value, result: Value) -> Value {
    let source = &input["minute"]["dataset"]["selection"];
    let plan = admission::backtest_result_plan(source).unwrap();
    input["binding"] = crate::worker::minute::binding(metadata, &input);
    let dataset = hash(&input["minute"]["dataset"]);
    let revision = input["strategy_revision"].clone();
    let release = &input["release"];
    let binding = json!({"kind":"BACKTEST","result_plan":plan,"scope":{"run_id":metadata["run_id"]},
        "runtime_generation":metadata["generation"],"profile":metadata["profile"],"market":release["market"],
        "input_fingerprint":hash(&input),"strategy_fingerprint":hash(&input["definition"]),
        "release_manifest_fingerprint":release["release_manifest_fingerprint"]});
    let mut joined = identity(metadata["run_id"].as_str().unwrap());
    joined["generation"] = metadata["generation"].clone();
    let serial = std::time::Instant::now();
    let out = crate::worker::minute::envelope(input, result).unwrap();
    let body = crate::worker::minute_payload(out);
    let encoded = serial.elapsed();
    let prepare = std::time::Instant::now();
    let prepared = assemble(
        Inputs {
            binding: binding.clone(),
            axis: Value::Null,
        },
        body,
        joined,
    )
    .unwrap();
    let verified = prepare.elapsed();
    let cold = std::time::Instant::now();
    let (references, stats) = verify_with_statistics(&binding, &prepared.members).unwrap();
    assert_eq!(references, prepared.references);
    eprintln!(
        "encoded={encoded:?} publish_check={verified:?} cold={:?} member_bytes={:?}",
        cold.elapsed(),
        prepared
            .members
            .iter()
            .map(|m| (&m.key, m.content.len()))
            .collect::<Vec<_>>()
    );
    let mut sample = stats.clone().unwrap();
    sample["strategy_revision_fingerprint"] = revision;
    sample["release_manifest_fingerprint"] = binding["release_manifest_fingerprint"].clone();
    assert_eq!(
        query::dataset_pin(&prepared.members, &sample).unwrap(),
        dataset
    );

    stats.unwrap()
}
