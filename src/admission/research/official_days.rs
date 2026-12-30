//! 2026-12-03 至 05 日 UTC 的官方成交柱。封印和目录在本机模拟，不签发实库授权。
use super::*;
use crate::worker::{minute::calculation::official_history::research_days, research};
use bigdecimal::{BigDecimal, RoundingMode};

fn request_for(dataset: &MaterializedDataset, period: usize, rows: &[Value]) -> ResearchRequest {
    let mut record = tests::example_record();
    let manifest = dataset.manifest();
    let lineage = dataset.lineage();
    let selection = research_market(manifest, lineage).unwrap();
    let sources = manifest["provenance"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| {
            let input = &part["source_metadata"]["sealed_input"];
            json!({"source_scope":input["scope"],
            "source_revision_fingerprint":input["evidence"]["revision"]["fingerprint"]})
        })
        .collect::<Vec<_>>();
    assert_eq!(sources.len(), 3);
    record["sources"] = json!(sources);
    record["parameters"] = json!({"period":period});
    record["observations_start_ns"] = rows[period - 1][0].clone();
    record["observations_end_ns"] = json!(rows.last().unwrap()[0].as_i64().unwrap() + BAR_NS);
    // 同一四项比较族、95% 置信度。分别覆盖能形成区间和尾部样本不足的计划。
    record["sampling"]["replicates"] = json!(if period == 5 { 3200 } else { 400 });
    let request = ResearchRequest::from_record(&record).unwrap();
    let frozen = json!({"dataset_manifest":manifest, "dataset_lineage":lineage});
    assert_eq!(request.frozen_proofs(&frozen).unwrap().len(), 3);
    let mut changed = record.clone();
    changed["sources"].as_array_mut().unwrap().swap(0, 1);
    assert!(
        ResearchRequest::from_record(&changed)
            .unwrap()
            .frozen_proofs(&frozen)
            .is_err()
    );
    let mut changed = frozen.clone();
    changed["dataset_lineage"]["market_data_revision_bindings"][1]["revision_fingerprint"] =
        json!("a".repeat(64));
    assert!(request.frozen_proofs(&changed).is_err());
    let mut market = selection;
    market["manifest"] = manifest.clone();
    market["lineage"] = lineage.clone();
    verify_research_market(&market).unwrap();
    for field in ["seals", "versions"] {
        let mut changed = market.clone();
        changed[field][1] = json!("a".repeat(64));
        assert!(verify_research_market(&changed).is_err());
    }
    market["manifest"]["provenance"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    assert!(verify_research_market(&market).is_err());
    request
}

// 按原收盘价独立核对均线及次分钟收益，跨日和样本切分处均不截断计算轴。
fn verify_values(input: &Value, members: &Value, period: usize) {
    let prices = input["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[1].as_str().unwrap().parse::<BigDecimal>().unwrap())
        .collect::<Vec<_>>();
    let values = members["CALCULATION_VALUES"].as_array().unwrap();
    assert_eq!(values.len(), 4320);
    let rounded = |price: BigDecimal| price.with_scale_round(12, RoundingMode::HalfEven);
    for (index, value) in values.iter().enumerate() {
        assert_eq!(value["timestamp_ns"], input["rows"][index][0]);
        let actual = |key: &str| {
            value[key]
                .as_str()
                .map(|v| v.parse::<BigDecimal>().unwrap())
        };
        let mean = (index + 1 >= period).then(|| {
            let sum = prices[index + 1 - period..=index]
                .iter()
                .cloned()
                .sum::<BigDecimal>();
            rounded(sum / BigDecimal::from(period as u32))
        });
        assert_eq!(actual("feature"), mean, "SMA{period} 第 {index} 根");
        let target = prices
            .get(index + 1)
            .map(|next| rounded(next / &prices[index] - BigDecimal::from(1)));
        assert_eq!(actual("target"), target, "次分钟收益第 {index} 根");
    }
}

fn verify_publication(
    dataset: &MaterializedDataset,
    input: &Value,
    members: &Value,
    published: &PublishedFactor,
    run: &str,
) -> crate::publication::Study {
    let axis = market_axis(dataset).unwrap();
    let target = study_for(input).unwrap().target().unwrap();
    let prepared = json!({
        "dataset_manifest":dataset.manifest(), "dataset_lineage":dataset.lineage(),
        "materialization_id":dataset.materialization_id(),"dataset_axis_fingerprint":digest(&axis).unwrap(),
        "warmup_rows":input["warmup"],
        "authoring":{"factor":crate::runtime_generation::research_factor_record(published),
            "ready":{"parameters_fingerprint":input["expression"]["parameters_fingerprint"]}},
        "specification":{"study":input["study"],"runtime_generation_fingerprint":"d".repeat(64),
            "dataset_snapshot_fingerprint":input["snapshot"],"revision":{"revision_fingerprint":input["revision"]},
            "candidate":{"expression":input["expression"]["canonical"],"graph_fingerprint":input["graph"]},
            "target_expression":{"fingerprint":target.fingerprint(),"canonical":target.canonical(),"horizon_bars":1}}
    });
    let subject =
        AuthenticatedSubject::from_authenticated_identity(published.owner_subject_id()).unwrap();
    let binding = frozen_binding(&subject, "test", run, &prepared).unwrap();
    let (_, pin) = encode_binding(&binding).unwrap();
    let candidate = crate::publication::research_roundtrip(&binding, axis, members);
    assert_eq!(candidate.binding_fingerprint, pin);
    assert_eq!(candidate.members.len(), 4);
    let times = input["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[0].as_i64().unwrap())
        .collect();
    let study = crate::publication::project(&binding, &candidate.members, &times).unwrap();
    assert_eq!(study.values.len(), 4320);
    for row in members["CALCULATION_VALUES"].as_array().unwrap() {
        assert_eq!(
            study.values[&row["timestamp_ns"].as_i64().unwrap()],
            row["feature"]
        );
    }
    for (index, role) in ["DEVELOPMENT", "OUT_OF_SAMPLE"].iter().enumerate() {
        let sample = &study.summary["samples"][index];
        assert_eq!(sample["role"], *role);
        assert_eq!(
            sample["complete_pairs"],
            members["STATISTICS"][index]["diagnostics"]["complete_pairs"]
                .as_u64()
                .unwrap()
                .to_string()
        );
        for key in ["pearson", "spearman"] {
            assert_eq!(
                sample[key],
                members["STATISTICS"][index][key]["point"]["decimal_value"]
            );
        }
    }
    study
}

#[tokio::test]
async fn three_official_days_keep_one_warmup_and_cross_midnight_labels() {
    let source = include_str!("../../../examples/tb-lib/indicator/sma.json");
    let published = PublishedFactor::test_publication("sma", source);
    for perpetual in [false, true] {
        let days = research_days(perpetual);
        let mut by_alias = BTreeMap::new();
        use crate::admission::strategy_view::tests::{FAST, SLOW};
        for (period, alias, run) in [(5_usize, "fast", FAST), (20, "slow", SLOW)] {
            let warmup = period - 1;
            let dataset =
                crate::research_dataset::materialize_test_days(days.clone(), warmup).await;
            let (instrument, rows) = execution::panel_rows(&dataset).unwrap();
            for (original, row) in days.iter().flatten().zip(&rows) {
                assert_eq!(original.instrument_id().to_string(), instrument);
                assert_eq!(
                    original.bar_end().timestamp().total_nanoseconds(),
                    i128::from(row[0].as_i64().unwrap())
                );
                assert_eq!(
                    original.close().value().as_big_decimal(),
                    &row[1].as_str().unwrap().parse::<BigDecimal>().unwrap()
                );
            }
            let request = request_for(&dataset, period, &rows);
            let plan = PreparedBuild::new(&"a".repeat(64), &published, source, &request.parameters)
                .unwrap();
            plan.certify().unwrap();
            let original = &request.input;
            let input = json!({
                "instrument":instrument,"rows":rows,"warmup":warmup,
                "snapshot":dataset.snapshot_fingerprint(),"revision":published.revision_fingerprint(),
                "expression":execution::expression_input(&plan,&published,&original["parameters"]),
                "graph":plan.expression().fingerprint(),
                "observations_start_ns":original["observations_start_ns"],
                "observations_end_ns":original["observations_end_ns"],
                "forecast_bars":1,"sampling":original["sampling"],"study":study_for(original).unwrap().to_record()
            });
            let result = research::compute(&input).unwrap();
            let pairs = result
                .samples()
                .each_ref()
                .map(|sample| sample.diagnostics().complete_pairs);
            assert_eq!(
                pairs,
                if period == 5 {
                    [2157, 2157]
                } else {
                    [2149, 2150]
                }
            );
            let mut members = result.into_members();
            for sample in members["STATISTICS"].as_array().unwrap() {
                for metric in ["pearson", "spearman"] {
                    assert_eq!(sample[metric]["point"]["status"], "VALID");
                    assert_eq!(
                        sample[metric]["interval"]["status"],
                        if period == 5 {
                            "AVAILABLE"
                        } else {
                            "TAIL_RESOLUTION"
                        }
                    );
                }
            }
            verify_values(&input, &members, period);
            let replay = research::compute(&input).unwrap();
            replay.verify_members(&members).unwrap();
            let study = verify_publication(&dataset, &input, &members, &published, run);
            if !perpetual {
                by_alias.insert(alias, study);
            }
            eprintln!(
                "{instrument} SMA{period} rows=4320 pairs={pairs:?} members={}",
                digest(&members).unwrap()
            );
            members["CALCULATION_VALUES"][1439]["target"] = Value::Null;
            assert!(replay.verify_members(&members).is_err());
        }
        // 双均线只接入现货。永续的单因子研究不推导开平仓策略。
        if !perpetual {
            let closes = days
                .iter()
                .flatten()
                .map(|bar| bar.close().value().as_big_decimal().clone())
                .collect::<Vec<_>>();
            crate::admission::strategy_view::tests::verify_event_handoff(&closes, by_alias);
        }
    }
}
