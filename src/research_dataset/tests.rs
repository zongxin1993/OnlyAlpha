//! 模拟 UTC 分钟时钟、连续交易和原修订证据，仅验证 Dataset 的分段与冻结语义。

use super::*;
use crate::storage::protected_files::ProtectedDirectory;
use onlyalpha_domain::{
    enums::{OnlyAdjustmentType, OnlySessionType},
    market::{OnlyBarInput, OnlyBarType, OnlyBarTypeInput},
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_market_data_construction::{
    OnlyConstructionCapability, OnlyConstructionResolutionContext, OnlyConstructionResolutionPlan,
};

const START: i64 = 1_796_083_200_000_000_000;
const DAY: i64 = 1_440;

fn time(minute: i64) -> i64 {
    START + minute * MINUTE_NS
}

fn window(rows: i64, warmup: usize) -> DatasetWindow {
    DatasetWindow {
        observations_start_ns: time(1 + warmup as i64),
        observations_end_ns: time(1 + rows),
        warmup_rows: warmup,
        forecast_bars: 1,
    }
}

fn simulated_source(bars: Vec<OnlyBar>, revision: u8) -> VerifiedDatasetSource {
    let bar_type = bars[0].bar_type();
    let instrument = bar_type.instrument_id().to_string();
    let market = match instrument.as_str() {
        "BTCUSDT.BINANCE" => "SPOT",
        "BTCUSDT-PERP.BINANCE" => "USDM",
        _ => "PROBE",
    };
    let provider = fingerprint(&json!(["SIMULATED_SOURCE", market])).unwrap();
    let calendar = "b".repeat(64);
    let pin = fingerprint(&json!(["SIMULATED_REVISION", instrument, revision])).unwrap();
    let id = format!("market-data-revision:{pin}");
    let semantic = bar_type.semantic().clone();
    let context = OnlyConstructionResolutionContext::new(
        &provider,
        bar_type.instrument_id().clone(),
        &pin,
        &calendar,
    )
    .unwrap();
    let capability =
        OnlyConstructionCapability::new(semantic.clone(), true, false, &calendar, Some(0.into()))
            .unwrap();
    let plan =
        OnlyConstructionResolutionPlan::resolve_historical_native(semantic, &[capability], context)
            .unwrap();
    let construction =
        OnlyConstructionIdentity::new(plan, "v1", Some("probe".into()), None, None).unwrap();
    let scope = json!({
        "source_id":provider, "instrument_id":instrument, "market":market, "data_kind":"BAR",
        "start_ns":nanos(*bars[0].bar_start()).unwrap(), "end_ns":nanos(*bars.last().unwrap().bar_end()).unwrap(), "data_version":"v1",
        "first_sequence":null, "last_sequence":null, "bar_type":fingerprint(&bar_type.to_record()).unwrap(),
        "bar_construction":construction.to_record(),
    });
    let evidence = json!({
        "revision":{"scope":scope,"fingerprint":pin,"revision_id":id},
        "seal":{"seal_id":format!("seal:{pin}"),"revision_id":id,"revision_fingerprint":pin},
        "manifest":{"scope":scope}, "physical_proofs":[{"canonical_count":bars.len()}],
    });
    let facts = bars
        .iter()
        .map(|bar| format!("{:064x}", nanos(*bar.ts_event()).unwrap()))
        .collect();
    VerifiedDatasetSource::simulated_dataset_source(
        scope,
        evidence,
        json!([{"segment_id":format!("segment:{pin}"), "content_hash":pin}]),
        bars,
        facts,
    )
}

fn simulated_bars(start: i64, end: i64) -> Vec<OnlyBar> {
    let bar_type = OnlyBarType::new(OnlyBarTypeInput {
        instrument_id: "PROBE.ONLYALPHA".parse().unwrap(),
        semantic: OnlyBarSemantic::fixed_duration(1.into(), None).unwrap(),
    })
    .unwrap();
    (start..end)
        .map(|i| {
            let price = OnlyPrice::new((100 + i).to_string().parse().unwrap(), 2).unwrap();
            let bar_start = record::datetime(time(i)).unwrap();
            let bar_end = record::datetime(time(i + 1)).unwrap();
            OnlyBar::new(OnlyBarInput {
                bar_type: bar_type.clone(),
                open: price.clone(),
                high: price.clone(),
                low: price.clone(),
                close: price,
                volume: OnlyQuantity::new("1".parse().unwrap(), 5).unwrap(),
                quote_volume: None,
                turnover: None,
                trade_count: None,
                open_interest: None,
                bar_start,
                bar_end,
                ts_event: bar_end,
                ts_init: bar_end,
                is_closed: true,
                revision: 0.into(),
                adjustment_type: OnlyAdjustmentType::Raw,
                trading_day: bar_start.date(),
                session_type: OnlySessionType::Continuous,
            })
            .unwrap()
        })
        .collect()
}

fn source(start: i64, end: i64, revision: u8) -> VerifiedDatasetSource {
    simulated_source(simulated_bars(start, end), revision)
}

/// 调用方提供原成交柱。只模拟来源目录和物化时钟，不证明实库来源或权限。
pub(crate) async fn materialize_test_days(
    days: Vec<Vec<OnlyBar>>,
    warmup: usize,
    forecast_bars: usize,
) -> MaterializedDataset {
    let rows = days.len() * DAY as usize;
    let sources: Vec<_> = days
        .into_iter()
        .enumerate()
        .map(|(index, bars)| {
            assert_eq!(bars.len(), DAY as usize);
            simulated_source(bars, u8::try_from(index + 1).unwrap())
        })
        .collect();
    let start = nanos(*sources[0].bars()[0].bar_end()).unwrap();
    let window = DatasetWindow {
        observations_start_ns: start + (warmup as i64) * MINUTE_NS,
        observations_end_ns: start + (rows as i64) * MINUTE_NS,
        warmup_rows: warmup,
        forecast_bars,
    };
    let created = record::datetime(window.observations_end_ns)
        .unwrap()
        .to_string();
    let path = store::temporary_root();
    let datasets = ProtectedDirectory::open_root(&path)
        .unwrap()
        .create_dir("research")
        .unwrap()
        .create_dir("datasets")
        .unwrap();
    datasets.create_dir("sha256").unwrap();
    datasets
        .create_dir("materializations")
        .unwrap()
        .create_dir("sha256")
        .unwrap();
    let first = DatasetStore::open(&path)
        .unwrap()
        .materialize(window, &sources, &created)
        .await
        .unwrap();
    let reopened = DatasetStore::open(&path)
        .unwrap()
        .load_exact(first.materialization_id(), window, &sources)
        .await
        .unwrap();
    assert_eq!(reopened.manifest(), first.manifest());
    assert_eq!(reopened.lineage(), first.lineage());
    assert_eq!(reopened.bars().len(), rows);
    assert_eq!(reopened.eligible_labels(), rows - warmup - forecast_bars);
    assert_eq!(
        reopened.label_end_exclusive_ns(),
        window.observations_end_ns - MINUTE_NS * forecast_bars as i64
    );
    for (index, source) in sources.iter().enumerate() {
        let retained = &reopened.manifest()["provenance"][index]["source_metadata"]["sealed_input"];
        assert_eq!(&retained["evidence"], source.evidence());
        assert_eq!(&retained["segments"], source.segments());
        assert_eq!(&retained["scope"], source.scope());
        assert_eq!(
            reopened.lineage()["market_data_revision_bindings"][index]["revision_fingerprint"],
            source.revision()["fingerprint"]
        );
        assert_eq!(
            reopened.bars()[index * 1440..(index + 1) * 1440],
            *source.bars()
        );
    }
    verify_snapshot(reopened.manifest(), &json!(first.snapshot_fingerprint())).unwrap();
    std::fs::remove_dir_all(path).unwrap();
    reopened
}

#[tokio::test]
async fn three_days_share_one_snapshot_and_reopen_exactly() {
    let days = (0..3)
        .map(|day| simulated_bars(day * DAY, (day + 1) * DAY))
        .collect();
    let reopened = materialize_test_days(days, 0, 1).await;
    assert_eq!(reopened.bars().len(), 4320);
    assert_eq!(reopened.eligible_labels(), 4319);
    assert_eq!(reopened.label_end_exclusive_ns(), time(3 * DAY));
}

#[test]
fn single_source_preserves_v2_construction_and_request() {
    let original = source(0, 6, 1);
    let candidate = Candidate::from_sources(window(6, 2), std::slice::from_ref(&original)).unwrap();
    let scope = original.scope();
    let pin = &scope["bar_construction"]["fingerprint"];
    assert_eq!(
        candidate.construction,
        fingerprint(&json!([[
            "PROBE.ONLYALPHA",
            pin,
            original.revision()["fingerprint"],
            original.seal()["seal_id"]
        ]]))
        .unwrap()
    );
    let mut definition = candidate.definition.clone();
    definition["bar_semantic"] = without_versions(&definition["bar_semantic"]);
    let instrument: OnlyInstrumentId = "PROBE.ONLYALPHA".parse().unwrap();
    definition["instruments"] = json!([without_versions(&instrument.to_record())]);
    assert_eq!(
        candidate.lineage["request_fingerprint"],
        fingerprint(&json!({
            "definition":definition, "scopes":[without_versions(scope)], "constructions":[pin],
        }))
        .unwrap()
    );
}

#[test]
fn middle_revision_changes_the_snapshot_even_with_identical_prices() {
    let mut sources = [source(0, 2, 1), source(2, 4, 2), source(4, 6, 3)];
    let window = window(6, 2);
    let first = Candidate::from_sources(window, &sources).unwrap();
    assert_eq!(first.grid.eligible_labels, 3);
    sources[1] = source(2, 4, 9);
    let other = Candidate::from_sources(window, &sources).unwrap();
    assert_eq!(first.content, other.content);
    assert_ne!(first.snapshot, other.snapshot);
    assert_ne!(
        first.materialization_id().unwrap(),
        other.materialization_id().unwrap()
    );
    let mut manifest = first
        .manifest(&"d".repeat(64), record::datetime(time(7)).unwrap())
        .unwrap();
    let expected = json!(first.snapshot);
    verify_snapshot(&manifest, &expected).unwrap();
    let mut shifted = manifest.clone();
    for (i, key, edge) in [(0, "end_ns", 1), (1, "start_ns", 0)] {
        let source = &mut shifted["provenance"][i];
        let retained = &mut source["source_metadata"]["sealed_input"];
        let at = retained["scope"][key].as_i64().unwrap() + MINUTE_NS;
        retained["scope"][key] = json!(at);
        for kind in ["revision", "manifest"] {
            retained["evidence"][kind]["scope"][key] = json!(at);
        }
        for field in ["resolved_ranges", "observed_ranges"] {
            source[field][0][edge] = json!(at.to_string());
        }
    }
    assert_eq!(
        verify_snapshot(&shifted, &expected),
        Err(Error::SourceMismatch)
    );
    manifest["provenance"][1] = other.provenance[1].clone();
    assert_eq!(
        verify_snapshot(&manifest, &expected),
        Err(Error::SourceMismatch)
    );
    sources.swap(1, 2);
    assert!(Candidate::from_sources(window, &sources).is_err());
}

#[test]
fn full_scopes_reject_gaps_overlaps_rule_changes_and_shared_budget_overflow() {
    let window = window(6, 2);
    let first = source(0, 3, 1);
    let second = source(3, 6, 2);
    let check = |next: &Value| window.validate_scopes(&[first.scope(), next]);
    check(second.scope()).unwrap();
    assert!(window.validate_scopes(&[]).is_err());
    assert!(window.validate_scopes(&[second.scope()]).is_err());
    for key in [
        "source_id",
        "market",
        "data_version",
        "instrument_id",
        "bar_type",
    ] {
        let mut mismatch = second.scope().clone();
        mismatch[key] = json!("other");
        assert!(check(&mismatch).is_err(), "{key}");
    }
    for start in [time(2), time(4), time(3) + 1] {
        let mut mismatch = second.scope().clone();
        mismatch["start_ns"] = json!(start);
        assert!(check(&mismatch).is_err());
    }
    let mut changed = second.scope().clone();
    changed["bar_construction"]["plan"]["integration_revision_fingerprint"] = json!("a".repeat(64));
    assert!(check(&changed).is_err());
    let mut left = MAX_CATALOG_BYTES;
    charge_source_proof(&first, &mut left).unwrap();
    let first_bytes = MAX_CATALOG_BYTES - left;
    let mut left = first_bytes;
    charge_source_proof(&first, &mut left).unwrap();
    assert_eq!(
        charge_source_proof(&second, &mut left),
        Err(Error::BudgetExceeded)
    );
    let mut large = second.scope().clone();
    let mut wide = window;
    large["end_ns"] = json!(time(MAX_ROWS as i64));
    wide.observations_end_ns = time(MAX_ROWS as i64 + 1);
    wide.validate_scopes(&[first.scope(), &large]).unwrap();
    large["end_ns"] = json!(time(MAX_ROWS as i64 + 1));
    wide.observations_end_ns = time(MAX_ROWS as i64 + 2);
    assert_eq!(
        wide.validate_scopes(&[first.scope(), &large]),
        Err(Error::BudgetExceeded)
    );
}

#[test]
fn repeated_revision_fact_or_shifted_segment_boundary_is_rejected() {
    let window = window(6, 0);
    assert!(Candidate::from_sources(window, &[source(0, 3, 1), source(3, 6, 1)]).is_err());
    let first = source(0, 3, 1);
    let second = source(3, 6, 2);
    let mut facts = second.fact_ids().to_vec();
    facts[0] = first.fact_ids()[2].clone();
    let repeated = VerifiedDatasetSource::simulated_dataset_source(
        second.scope().clone(),
        second.evidence().clone(),
        second.segments().clone(),
        second.bars().to_vec(),
        facts,
    );
    assert!(Candidate::from_sources(window, &[first, repeated]).is_err());
    let shift = |original: &VerifiedDatasetSource, rows: VerifiedDatasetSource| {
        VerifiedDatasetSource::simulated_dataset_source(
            original.scope().clone(),
            original.evidence().clone(),
            original.segments().clone(),
            rows.bars().to_vec(),
            rows.fact_ids().to_vec(),
        )
    };
    let shifted = [
        shift(&source(0, 3, 1), source(0, 2, 1)),
        shift(&second, source(2, 6, 2)),
    ];
    assert!(Candidate::from_sources(window, &shifted).is_err());
}
