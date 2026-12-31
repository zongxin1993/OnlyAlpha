use super::{FundingReplay, FundingTiming, OnlyMarketSourceCut, ReferenceObservationError, sha};
use crate::trading::OnlyReferencePriceKind;
use serde_json::__private157::NumberTestingExt as _;
use serde_json::{Number, Value, json};

#[test]
fn funding_replay_requires_contiguous_effective_rules_and_unique_half_open_slots() {
    const SECOND: u64 = 1_000_000_000;
    let schedule = |interval, anchor, version| {
        json!({
            "interval_seconds":interval, "boundary_offset_seconds":anchor,
            "valuation_price_kind":"MARK", "provider_semantic_version":version,
        })
    };
    let mut record = json!({
        "sample_start_ns":2 * SECOND, "sample_end_ns":8 * SECOND,
        "rule_segments":[
            {"start_ns":0,"end_ns":4 * SECOND,"schedule":schedule(2, 0, "v1")},
            {"start_ns":4 * SECOND,"end_ns":6 * SECOND,"schedule":null},
            {"start_ns":6 * SECOND,"end_ns":10 * SECOND,"schedule":schedule(2, 1, "v2")},
        ],
    });
    let replay = FundingReplay::from_record(&record).unwrap();
    let timing = |slot, rule| {
        FundingTiming::from_record(&json!({
            "version":1,"kind":"CONTROLLED_REPLAY","slot_ns":slot,"exact_ns":slot,
            "cutoff_ns":slot,"observed_ns":slot,"rule_version":rule,"before":[],"after":[],
        }))
        .unwrap()
    };
    assert_eq!(replay.slot_count(), 2);
    assert_eq!(replay.next_slot(0), Some(2 * SECOND));
    assert_eq!(replay.next_slot(3 * SECOND), Some(7 * SECOND));
    assert_eq!(replay.next_slot(8 * SECOND), None);
    assert_eq!(
        replay.slot(7 * SECOND, &timing(7 * SECOND, "v2")).unwrap(),
        7 * SECOND
    );
    assert!(replay.slot(7 * SECOND, &timing(7 * SECOND, "v1")).is_err());
    assert!(replay.slot(4 * SECOND, &timing(4 * SECOND, "v1")).is_err());
    assert_eq!(
        replay
            .mapped_slot(9 * SECOND, &timing(9 * SECOND, "v2"))
            .unwrap(),
        9 * SECOND,
    );
    assert!(replay.slot(9 * SECOND, &timing(9 * SECOND, "v2")).is_err());

    for invalid_start in [3 * SECOND, 5 * SECOND] {
        record["rule_segments"][1]["start_ns"] = json!(invalid_start);
        assert!(FundingReplay::from_record(&record).is_err());
    }
    record["rule_segments"][1]["start_ns"] = json!(4 * SECOND);
    let mut too_short = record.clone();
    too_short["rule_segments"][2]["end_ns"] = json!(8 * SECOND - 1);
    assert!(FundingReplay::from_record(&too_short).is_err());
    too_short = record.clone();
    too_short["rule_segments"][0]["start_ns"] = json!(2 * SECOND + 1);
    assert!(FundingReplay::from_record(&too_short).is_err());
    record["rule_segments"][2]["schedule"]["boundary_offset_seconds"] = json!(2);
    assert!(FundingReplay::from_record(&record).is_err());
}

fn perpetual_sample() -> Value {
    serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap()
}

const AT: u64 = 1_788_249_600_000_000_000; // 模拟时钟 2026-09-01 08:00 UTC

fn simulated_funding_row(sample: &Value) -> Value {
    let raw = r#"{"at":"2026-09-01T08:00:00Z","price":"31.00","rate":"0.001"}"#;
    json!({
        "raw":raw, "raw_sha256":sha(raw.as_bytes()),
        "facts":[sample["inputs"][5]["payload"]["fact"],sample["inputs"][6]["payload"]["fact"]],
        "funding_timing":{
            "version":1,"kind":"CONTROLLED_REPLAY","slot_ns":AT,"exact_ns":AT,
            "cutoff_ns":AT,"observed_ns":AT,"rule_version":"offline-v1","before":[],"after":[],
        },
    })
}

#[test]
fn funding_observations_never_carry_an_old_rate_into_a_later_slot() {
    const HOUR: u64 = 3_600_000_000_000;
    let sample = perpetual_sample();
    let rows = json!([simulated_funding_row(&sample)]);
    let cut =
        OnlyMarketSourceCut::read_record(&rows, &sha(&serde_json::to_vec(&rows).unwrap())).unwrap();
    // 08:00 有原件，09:00 仍计划结算但缺原件，10:00 起规则暂停。
    let report = |from| {
        FundingReplay::from_record(&json!({
            "sample_start_ns":from,"sample_end_ns":AT + 3 * HOUR,
            "rule_segments":[
                {"start_ns":AT,"end_ns":AT + 2 * HOUR,"schedule":sample["config"]["perpetual"]["funding_schedule"]},
                {"start_ns":AT + 2 * HOUR,"end_ns":AT + 3 * HOUR,"schedule":null},
            ],
        }))
        .unwrap()
    };
    let all = report(AT);
    assert_eq!(all.slot_count(), 2);
    assert!(cut.funding_observations(&all, AT - 1).unwrap().is_empty());
    for through in [AT, AT + 2 * HOUR] {
        let observations = cut.funding_observations(&all, through).unwrap();
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].timing.slot_ns(), AT);
        assert_eq!(observations[0].rate["fact_id"], "funding-50");
        assert_eq!(observations[0].rate["rate"], "0.001");
    }
    let later = report(AT + HOUR);
    assert_eq!(later.next_slot(AT), Some(AT + HOUR));
    assert_eq!(later.next_slot(AT + 2 * HOUR), None);
    assert!(
        cut.funding_observations(&later, AT + 2 * HOUR)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn minute_pages_bind_both_price_roles_and_keep_the_original_funding_pair() {
    use crate::execution_history::{EconomicPages, record_array_digest};
    use crate::time::OnlyTimestamp;

    // 受控整点结算。07:01 起的 65 根模拟分钟柱让 INDEX 跨过第一个 128 行页尾。
    const MINUTE: u64 = 60_000_000_000;
    let start = AT - 59 * MINUTE;
    let end = start + 65 * MINUTE;
    let sample = perpetual_sample();
    let replay = FundingReplay::from_record(&json!({
        "sample_start_ns":start, "sample_end_ns":end,
        "rule_segments":[{"start_ns":start,"end_ns":end,"schedule":sample["config"]["perpetual"]["funding_schedule"]}]
    })).unwrap();
    let mut rows = Vec::new();
    for role in ["MARK", "INDEX"] {
        for i in 1..=65 {
            let at = OnlyTimestamp::from_unix_nanos((start + i * MINUTE).into())
                .to_datetime_exact()
                .unwrap()
                .to_string();
            let raw = format!("simulated,{role},{i}");
            let digest = sha(raw.as_bytes());
            let mut fact = sample["inputs"][0]["payload"]["fact"].clone();
            fact["fact_id"] = json!(format!("{role}-{i}"));
            fact["kind"] = json!(role);
            fact["ts_event"] = json!(at);
            fact["ts_init"] = json!(at);
            fact["source_record_hash"] = json!(digest);
            fact["provider_evidence_id"] = fact["fact_id"].clone();
            rows.push(json!({"raw":raw,"raw_sha256":digest,"facts":[fact]}));
        }
    }
    rows.push(simulated_funding_row(&sample));
    let read = |rows: &[Value], digest: &str| {
        OnlyMarketSourceCut::read_minute_pages(
            &EconomicPages::encode(rows.iter().cloned()),
            digest,
            &replay,
            |_, _| Ok::<(), super::OnlyDomainError>(()),
        )
    };
    let digest = record_array_digest(&rows);
    let cut = read(&rows, &digest).unwrap();
    assert_eq!(cut.fingerprint(), digest);
    assert_eq!(cut.minute_reference_count(), Some(130));
    assert!(cut.fact("MARK-1").is_none());
    assert!(rows.iter().all(|row| cut.contains(&row["facts"][0])));
    let (mark, rate) = (&rows[130]["facts"][0], &rows[130]["facts"][1]);
    assert_eq!(cut.fact("funding-50"), Some(rate));
    assert!(cut.contains_same_row(mark, rate));
    assert!(!cut.contains_same_row(&rows[58]["facts"][0], rate));
    assert_eq!(cut.funding_observations(&replay, end).unwrap().len(), 1);
    let mut altered = rows[0]["facts"][0].clone();
    altered["value"]["value"] = json!("31.00");
    assert!(!cut.contains(&altered));
    let mut forged = rows.clone();
    forged[0]["facts"][0] = altered;
    assert!(read(&forged, &digest).is_err());
    for (index, field, value) in [
        (128, "fact_id", json!("MARK-1")),
        (0, "fact_id", json!("funding-50")),
        (129, "kind", json!("MARK")),
        (65, "ts_init", rows[1]["facts"][0]["ts_init"].clone()),
        (64, "source_record_hash", rows[0]["raw_sha256"].clone()),
    ] {
        let mut changed = rows.clone();
        changed[index]["facts"][0][field] = value;
        assert!(read(&changed, &record_array_digest(&changed)).is_err());
    }
    rows[130].as_object_mut().unwrap().remove("funding_timing");
    assert!(read(&rows, &record_array_digest(&rows)).is_err());
}

fn source_row() -> Value {
    let sample = perpetual_sample();
    let fact = &sample["inputs"][0]["payload"]["fact"];
    let raw = r#"{"at":"2026-09-01T07:59:00Z","price":30,"provider":{"$serde_json::private::Number":1},"price":30.00}"#;
    json!({"raw": raw, "raw_sha256": sha(raw.as_bytes()), "facts": [fact]})
}

#[test]
fn source_cut_reference_revisions_keep_original_rows_and_reject_mismatches() {
    let make_row = |kind, id, revision, at, raw: &str| {
        let mut fact = source_row()["facts"][0].clone();
        let digest = sha(raw.as_bytes());
        fact["kind"] = json!(kind);
        fact["fact_id"] = json!(id);
        fact["revision"] = json!(revision);
        fact["ts_init"] = json!(at);
        fact["provider_evidence_id"] = json!(id);
        fact["source_record_hash"] = json!(digest);
        json!({"raw": raw, "raw_sha256": digest, "facts": [fact]})
    };
    let read = |record: &Value| {
        OnlyMarketSourceCut::read_record(record, &sha(&serde_json::to_vec(record).unwrap()))
    };
    let scope = ("SYNTH-PERP.TST", "OFFLINE_TEST", "synthetic-v1");
    for (kind, role) in [
        ("MARK", OnlyReferencePriceKind::Mark),
        ("INDEX", OnlyReferencePriceKind::Index),
    ] {
        let original = make_row(kind, "original", 0, "2026-09-01T07:59:00Z", "original row");
        let revision = make_row(kind, "revision", 1, "2026-09-01T08:00:00Z", "revised row");
        let source = json!([revision, original]);
        let cut = read(&source).unwrap();
        let observations = cut
            .reference_observations(scope.0, scope.1, scope.2)
            .unwrap();
        let [corrected, initial] = observations.as_slice() else {
            panic!("expected two frozen observations");
        };
        assert_eq!(corrected.record, &revision["facts"][0]);
        assert_eq!(initial.record, &original["facts"][0]);
        assert_eq!(corrected.fact.ts_event(), initial.fact.ts_event());
        assert!(corrected.fact.ts_init() > initial.fact.ts_init());
        assert_eq!(corrected.original.as_ref().unwrap().fact_id(), "original");
        assert_eq!(initial.original.as_ref().unwrap().fact_id(), "original");
        assert!(!corrected.legacy_funding_mark && !initial.legacy_funding_mark);

        for (field, wrong) in [
            ("source", json!("OTHER")),
            ("data_version", json!("other-version")),
            (
                "instrument_id",
                json!({"schema_version":1,"symbol":{"schema_version":1,"value":"OTHER-PERP"},"venue":{"schema_version":1,"value":"TST"}}),
            ),
        ] {
            let mut wrong_revision = revision.clone();
            wrong_revision["facts"][0][field] = wrong;
            let cut = read(&json!([original, wrong_revision])).unwrap();
            assert!(matches!(
                cut.reference_observations(scope.0, scope.1, scope.2),
                Err(ReferenceObservationError::Scope(actual)) if actual == role
            ));
        }
        let other_kind = if kind == "MARK" { "INDEX" } else { "MARK" };
        for (field, wrong) in [
            ("kind", json!(other_kind)),
            ("revision", json!(2)),
            ("ts_init", original["facts"][0]["ts_init"].clone()),
            ("source_record_hash", original["raw_sha256"].clone()),
        ] {
            let mut wrong_revision = revision.clone();
            wrong_revision["facts"][0][field] = wrong;
            let cut = read(&json!([original, wrong_revision])).unwrap();
            assert!(matches!(
                cut.reference_observations(scope.0, scope.1, scope.2),
                Err(ReferenceObservationError::Revision)
            ));
        }
        let mut reused = revision;
        reused["facts"][0]["fact_id"] = original["facts"][0]["fact_id"].clone();
        assert!(read(&json!([original, reused])).is_err());
    }
}

#[test]
fn unversioned_mark_requires_its_claimed_original_row() {
    let mut original = source_row();
    original["facts"][0]["provider_evidence_id"] = json!("archive-row-1");
    original["facts"][0]["source_record_hash"] = original["raw_sha256"].clone();
    let mut unbound = original.clone();
    unbound["facts"][0]["fact_id"] = json!("unversioned-mark");
    unbound["facts"][0]["source_sequence"] = json!(51);
    unbound["facts"][0]["source_record_hash"] = Value::Null;
    unbound["facts"][0]["provider_evidence_id"] = Value::Null;

    let read = |row: &Value| {
        let records = json!([row, unbound]);
        let digest = sha(&serde_json::to_vec(&records).unwrap());
        OnlyMarketSourceCut::read_record(&records, &digest).unwrap()
    };
    let scope = ("SYNTH-PERP.TST", "OFFLINE_TEST", "synthetic-v1");
    let original_cut = read(&original);
    let observations = original_cut
        .reference_observations(scope.0, scope.1, scope.2)
        .unwrap();
    assert_eq!(observations.len(), 2);
    assert_eq!(observations[0].record, &original["facts"][0]);
    assert_eq!(observations[1].record, &unbound["facts"][0]);

    let raw = r#"{"at":"2026-09-01T07:59:00Z","price":31.00}"#;
    original["raw"] = json!(raw);
    original["raw_sha256"] = json!(sha(raw.as_bytes()));
    let replaced = read(&original);
    assert!(matches!(
        replaced.reference_observations(scope.0, scope.1, scope.2),
        Err(ReferenceObservationError::Revision)
    ));
}

#[test]
fn source_cut_binds_original_bytes_and_checks_facts_without_decoding_the_provider_string() {
    let row = source_row();
    let record = json!([row]);
    let compact = serde_json::to_vec(&record).unwrap();
    let compact_digest = sha(&compact);
    let original = format!(
        "[ {{ \"raw\": {}, \"facts\": {}, \"raw_sha256\": {} }} ]\n",
        row["raw"], row["facts"], row["raw_sha256"]
    );
    let original_digest = sha(original.as_bytes());

    let from_bytes = OnlyMarketSourceCut::read(original.as_bytes(), &original_digest).unwrap();
    let from_record = OnlyMarketSourceCut::read_record(&record, &compact_digest).unwrap();
    assert_eq!(from_bytes.fingerprint(), original_digest);
    assert_eq!(from_record.fingerprint(), compact_digest);
    for cut in [from_bytes, from_record] {
        assert_eq!(cut.fact("mark-49"), Some(&row["facts"][0]));
        assert!(cut.contains(&row["facts"][0]));
    }
    assert!(OnlyMarketSourceCut::read(original.as_bytes(), &compact_digest).is_err());
    assert!(OnlyMarketSourceCut::read_record(&record, &original_digest).is_err());

    let mut modified = record;
    modified[0]["raw"] = json!("changed original row");
    let bytes = serde_json::to_vec(&modified).unwrap();
    let digest = sha(&bytes);
    for result in [
        OnlyMarketSourceCut::read(&bytes, &digest),
        OnlyMarketSourceCut::read_record(&modified, &digest),
    ] {
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("market source original hash")
        );
    }
}

#[test]
fn source_cut_rejects_outer_marker_objects_and_duplicate_keys_with_matching_digests() {
    let row = source_row();
    for key in ["raw", "raw_sha256"] {
        let mut record = json!([row]);
        let string_json = serde_json::to_string(&record[0][key]).unwrap();
        record[0][key] = json!({"$serde_json::private::RawValue": string_json});
        let bytes = serde_json::to_vec(&record).unwrap();
        let digest = sha(&bytes);
        for result in [
            OnlyMarketSourceCut::read(&bytes, &digest),
            OnlyMarketSourceCut::read_record(&record, &digest),
        ] {
            assert!(
                result
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("market source cut encoding")
            );
        }
    }

    let row_json = serde_json::to_string(&row).unwrap();
    let duplicate = format!(
        r#"[{{"raw":"discarded",{}]"#,
        row_json.strip_prefix('{').unwrap()
    );
    let digest = sha(duplicate.as_bytes());
    let error = OnlyMarketSourceCut::read(duplicate.as_bytes(), &digest)
        .err()
        .unwrap();
    assert!(error.to_string().contains("market source cut encoding"));

    let mut forged = json!([row]);
    let canonical = serde_json::to_vec(&forged).unwrap();
    let text = serde_json::to_string(&forged[0]["raw_sha256"]).unwrap();
    forged[0]["raw_sha256"] = Value::Number(Number::from_string_unchecked(text));
    let bytes = serde_json::to_vec(&forged).unwrap();
    assert_eq!(bytes, canonical);
    let error = OnlyMarketSourceCut::read_record(&forged, &sha(&bytes))
        .err()
        .unwrap();
    assert!(error.to_string().contains("market source cut encoding"));
}

#[test]
fn source_cut_rejects_same_fact_identity_with_different_content() {
    let row = source_row();
    let mut conflicting = row.clone();
    conflicting["facts"][0]["value"]["value"] = json!("31.00");
    let raw = r#"{"at":"2026-09-01T07:59:00Z","price":"31.00"}"#;
    conflicting["raw"] = json!(raw);
    conflicting["raw_sha256"] = json!(sha(raw.as_bytes()));
    let record = json!([row, conflicting]);
    let bytes = serde_json::to_vec(&record).unwrap();
    let expected = sha(&bytes);
    assert!(
        OnlyMarketSourceCut::read(&bytes, &expected)
            .err()
            .unwrap()
            .to_string()
            .contains("market source duplicate or noncanonical fact")
    );
}

// 模拟原件只验证来源切片的边界、摘要和跨页身份。
#[test]
fn replay_cut_preserves_whole_digest_and_rejects_cross_page_duplicates() {
    let template = source_row();
    let padding = "x".repeat(22_000);
    let mut rows = Value::Array(
        (0..1441)
            .map(|i| {
                let mut row = template.clone();
                let raw = if i == 1440 {
                    "z".repeat(3 << 20)
                } else {
                    format!("{i}{padding}")
                };
                row["raw_sha256"] = json!(sha(raw.as_bytes()));
                row["raw"] = Value::String(raw);
                row["facts"][0]["fact_id"] = json!(format!("mark-{i}"));
                row
            })
            .collect(),
    );
    let digest = crate::execution_history::record_digest(&rows);
    assert!(onlyalpha_json::compact_len(&rows) > super::MAX_CUT_BYTES);
    assert!(OnlyMarketSourceCut::read_record(&rows, &digest).is_err());
    let cut = OnlyMarketSourceCut::read_replay_record(&rows, &digest).unwrap();
    assert_eq!(cut.fact("mark-1440"), Some(&rows[1440]["facts"][0]));
    rows[1440] = rows[0].clone();
    assert!(OnlyMarketSourceCut::read_replay_record(&rows, &digest).is_err());
    let forged = crate::execution_history::record_digest(&rows);
    assert!(OnlyMarketSourceCut::read_replay_record(&rows, &forged).is_err());
}
