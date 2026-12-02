use super::*;
use onlyalpha_json::{JsonError, JsonLimits};
use snapshot_json::{SNAPSHOT_LIMITS, parse_snapshot, read, write};

fn bar_fixture() -> Value {
    include_str!("../../../../test-data/domain/fact-records-v1.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|case| case["id"] == "bar")
        .unwrap()["record"]
        .clone()
}

fn state() -> OnlyMarketDataState {
    OnlyMarketDataState::new(
        OnlyMarketDataStateScope::new("engine".parse().unwrap(), "runtime".parse().unwrap()),
        OnlyMarketDataStateConfig { history_limit: 4 },
    )
    .unwrap()
}

fn snapshot() -> OnlyMarketDataSnapshot {
    let bar = Arc::new(OnlyBar::from_record(&bar_fixture()).unwrap());
    state()
        .apply_closed(
            std::slice::from_ref(&bar),
            bar.bar_type(),
            OnlyTimestamp::from_datetime("2025-01-06T01:31:02Z".parse().unwrap()),
            vec!["交付完成🌕".into(), "观察".into()],
        )
        .unwrap()
}

#[test]
fn snapshot_reader_rejects_escaped_duplicate_keys() {
    let canonical = snapshot().to_json().unwrap();
    for (before, duplicate) in [
        (
            r#""runtime_id":"runtime""#,
            r#""\u0072untime_id":"other","runtime_id":"runtime""#,
        ),
        (
            r#""trade_count":10"#,
            r#""\u0074rade_count":9,"trade_count":10"#,
        ),
    ] {
        let input = canonical.replacen(before, duplicate, 1);
        assert_ne!(input, canonical);
        assert_eq!(
            OnlyMarketDataSnapshot::from_json(&input).err(),
            Some(invalid(JsonError::DuplicateKey))
        );
    }
}

fn bar_before_epoch(start: &str, end: &str) -> Arc<OnlyBar> {
    let mut record = bar_fixture();
    record["bar_start"] = json!(format!("1969-12-31T{start}Z"));
    for name in ["bar_end", "ts_event", "ts_init"] {
        record[name] = json!(format!("1969-12-31T{end}Z"));
    }
    record["trading_day"] = json!("1969-12-31");
    Arc::new(OnlyBar::from_record(&record).unwrap())
}

#[test]
fn runtime_and_cluster_snapshot_preserve_v2_bytes_and_exact_numbers() {
    let mut state = state();
    let first = bar_before_epoch("23:57:59.999999", "23:58:59.999999");
    let second = bar_before_epoch("23:58:59.999999", "23:59:59.999999");
    let kind = first.bar_type();
    state
        .apply_closed(
            std::slice::from_ref(&first),
            kind,
            OnlyTimestamp::from_datetime(*first.ts_init()),
            vec![],
        )
        .unwrap();
    let mut checkpoint = state.capture_checkpoint();
    checkpoint["series"][0]["version"] = Value::Number("18446744073709551616".parse().unwrap());
    state.restore_checkpoint(&checkpoint).unwrap();
    let flags = vec!["交付完成🌕".to_owned(), "观察".to_owned()];
    let runtime = state
        .apply_closed(
            std::slice::from_ref(&second),
            kind,
            OnlyTimestamp::from_unix_nanos((-999).into()),
            flags.clone(),
        )
        .unwrap();

    let mut other = kind.to_record();
    other["semantic"]["formation"]["window_minutes"] = json!(3);
    other["semantic"]["formation"]["stride_minutes"] = json!(3);
    let other = OnlyBarType::from_record(&other).unwrap();
    let cluster = runtime
        .restrict(
            "cluster".parse().unwrap(),
            &[kind.clone(), other.clone()],
            kind,
        )
        .unwrap();
    assert!(runtime.cluster_id().is_none());
    assert_eq!(cluster.cluster_id().unwrap().value(), "cluster");
    assert_eq!(cluster.latest_closed(&other).unwrap(), None);
    assert_eq!(cluster.visible_bar_types().len(), 2);

    for snapshot in [&runtime, &cluster] {
        let record = snapshot.to_record();
        let output = snapshot.to_json().unwrap();
        assert_eq!(output, serde_json::to_string(&record).unwrap());
        assert!(output.contains(r#""ts_event_ns":-1000"#));
        assert!(output.contains(r#""ts_init_ns":-999"#));
        assert!(output.contains(r#""version":18446744073709551617"#));
        assert!(output.contains(r#""value":"10.00""#));
        assert!(output.contains(r#""quality_flags":["交付完成🌕","观察"]"#));
        assert_eq!(snapshot.quality_flags(), flags);
        assert_eq!(
            snapshot.history(kind, 2).unwrap(),
            [first.clone(), second.clone()]
        );
        assert_eq!(
            &OnlyMarketDataSnapshot::from_json(&output).unwrap(),
            snapshot
        );
    }

    let mut unordered = cluster.to_record();
    unordered["visible_bar_types"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let fields = unordered
        .as_object()
        .unwrap()
        .iter()
        .rev()
        .map(|(key, value)| format!("  {} : {value}", serde_json::to_string(key).unwrap()))
        .collect::<Vec<_>>()
        .join(",\n");
    let raw = format!(" {{\n{fields}\n}}\n");
    let decoded = OnlyMarketDataSnapshot::from_json(&raw).unwrap();
    assert_eq!(decoded, cluster);
    assert_eq!(decoded.to_json().unwrap(), cluster.to_json().unwrap());
}

#[test]
fn snapshot_reader_rejects_invalid_fields_and_non_integer_tokens() {
    let valid = snapshot().to_record();
    for (field, value) in [
        ("schema_version", json!(3)),
        ("schema_version", json!(2.0)),
        ("ts_event_ns", json!(valid["ts_event_ns"].to_string())),
        (
            "ts_init_ns",
            Value::Number(format!("{}.0", valid["ts_init_ns"]).parse().unwrap()),
        ),
    ] {
        let mut record = valid.clone();
        record[field] = value;
        assert!(matches!(
            OnlyMarketDataSnapshot::from_json(&record.to_string()),
            Err(OnlyMarketDataStateError::Record(_))
        ));
    }
    let mut record = valid;
    record.as_object_mut().unwrap().remove("quality_flags");
    assert!(matches!(
        OnlyMarketDataSnapshot::from_json(&record.to_string()),
        Err(OnlyMarketDataStateError::Record(_))
    ));
    record["quality_flags"] = json!([]);
    record["unowned"] = json!(true);
    assert!(matches!(
        OnlyMarketDataSnapshot::from_json(&record.to_string()),
        Err(OnlyMarketDataStateError::Record(_))
    ));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn snapshot_schema_references_bar_and_bar_type_shapes() {
    let valid = snapshot().to_record();
    let mut bad_bar = valid.clone();
    bad_bar["series"][0]["history"][0]
        .as_object_mut()
        .unwrap()
        .remove("open");
    let mut bad_type = valid;
    bad_type["primary_bar_type"]
        .as_object_mut()
        .unwrap()
        .remove("semantic");
    for (record, expected_path) in [
        (bad_bar, "/series/0/history/0"),
        (bad_type, "/primary_bar_type"),
    ] {
        let raw = record.to_string();
        assert!(matches!(
            parse_snapshot(raw.as_bytes(), &SNAPSHOT_LIMITS),
            Err(JsonError::SchemaViolation { issues, .. })
                if issues.iter().any(|issue| issue.instance_path == expected_path)
        ));
        assert_eq!(
            OnlyMarketDataSnapshot::from_json(&raw).err(),
            Some(invalid("JSON_SCHEMA_VIOLATION"))
        );
    }
}

#[test]
fn snapshot_reader_still_checks_relations_after_shape_validation() {
    let valid = snapshot().to_record();
    let mut wrong_anchor = valid.clone();
    wrong_anchor["ts_event_ns"] = json!(0);
    let mut duplicate_series = valid.clone();
    let duplicate = valid["series"][0].clone();
    duplicate_series["series"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    let mut missing_visibility = valid;
    let mut other = missing_visibility["primary_bar_type"].clone();
    other["semantic"]["formation"]["window_minutes"] = json!(3);
    other["semantic"]["formation"]["stride_minutes"] = json!(3);
    missing_visibility["visible_bar_types"] = json!([other]);

    for record in [wrong_anchor, duplicate_series, missing_visibility] {
        let raw = record.to_string();
        assert!(parse_snapshot(raw.as_bytes(), &SNAPSHOT_LIMITS).is_ok());
        let expected = OnlyMarketDataSnapshot::from_record(&record).unwrap_err();
        assert_eq!(
            OnlyMarketDataSnapshot::from_json(&raw).unwrap_err(),
            expected
        );
    }
}

#[test]
fn snapshot_limits_count_raw_and_compact_bytes_independently() {
    let snapshot = snapshot();
    let output = serde_json::to_string(&snapshot.to_record()).unwrap();
    let raw = format!(" \n{output}\n");
    let mut limits = JsonLimits {
        max_input_bytes: raw.len(),
        max_output_bytes: output.len(),
        ..SNAPSHOT_LIMITS
    };
    assert_eq!(read(&raw, &limits).unwrap(), snapshot);
    assert_eq!(write(&snapshot, &limits).unwrap(), output);
    assert_eq!(
        read(
            &raw,
            &JsonLimits {
                max_input_bytes: raw.len() - 1,
                ..limits.clone()
            }
        ),
        Err(invalid(JsonError::ResourceLimit))
    );
    limits.max_output_bytes -= 1;
    assert_eq!(
        write(&snapshot, &limits),
        Err(invalid(JsonError::ResourceLimit))
    );
}

#[test]
fn snapshot_limits_bound_big_integer_literals_without_losing_precision() {
    let mut record = snapshot().to_record();
    let digits = "7".repeat(SNAPSHOT_LIMITS.max_number_bytes);
    record["series"][0]["version"] = Value::Number(digits.parse().unwrap());
    let at_limit = record.to_string();
    let decoded = OnlyMarketDataSnapshot::from_json(&at_limit).unwrap();
    assert_eq!(
        decoded
            .version(decoded.primary_bar_type())
            .unwrap()
            .to_string(),
        digits
    );
    assert_eq!(decoded.to_json().unwrap(), at_limit);

    record["series"][0]["version"] = Value::Number(format!("{digits}7").parse().unwrap());
    let too_large = record.to_string();
    assert!(matches!(
        parse_snapshot(too_large.as_bytes(), &SNAPSHOT_LIMITS),
        Err(JsonError::ResourceLimit)
    ));
    assert_eq!(
        OnlyMarketDataSnapshot::from_json(&too_large),
        Err(invalid(JsonError::ResourceLimit))
    );
    let typed = OnlyMarketDataSnapshot::from_record(&record).unwrap();
    assert_eq!(typed.to_json(), Err(invalid(JsonError::ResourceLimit)));
}

#[test]
fn snapshot_read_limits_also_cover_canonical_output_after_normalization() {
    let canonical = snapshot().to_json().unwrap();
    let original = "01:31:01Z";
    let raw = canonical.replace(original, "01:31:01.1Z");
    let expected = canonical.replace(original, "01:31:01.100000Z");
    assert!(expected.len() > raw.len() && raw.len() > canonical.len());
    assert_eq!(
        OnlyMarketDataSnapshot::from_json(&raw)
            .unwrap()
            .to_json()
            .unwrap(),
        expected
    );

    let mut limits = JsonLimits {
        max_input_bytes: raw.len(),
        max_output_bytes: expected.len() - 1,
        ..SNAPSHOT_LIMITS
    };
    assert!(parse_snapshot(raw.as_bytes(), &limits).is_ok());
    assert_eq!(read(&raw, &limits), Err(invalid(JsonError::ResourceLimit)));
    limits.max_output_bytes = expected.len();
    let decoded = read(&raw, &limits).unwrap();
    assert_eq!(write(&decoded, &limits).unwrap(), expected);
}
