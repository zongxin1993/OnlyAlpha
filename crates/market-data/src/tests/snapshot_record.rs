use super::*;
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
fn runtime_and_cluster_snapshot_preserve_scope_history_and_exact_numbers() {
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
        assert_eq!(record["ts_event_ns"], json!(-1000));
        assert_eq!(record["ts_init_ns"], json!(-999));
        assert_eq!(
            record["series"][0]["version"].to_string(),
            "18446744073709551617"
        );
        assert_eq!(record["series"][0]["history"][0]["open"]["value"], "10.00");
        assert_eq!(snapshot.quality_flags(), flags);
        assert_eq!(
            snapshot.history(kind, 2).unwrap(),
            [first.clone(), second.clone()]
        );
        assert_eq!(
            &OnlyMarketDataSnapshot::from_record(&record).unwrap(),
            snapshot
        );
    }

    let mut unordered = cluster.to_record();
    unordered["visible_bar_types"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let decoded = OnlyMarketDataSnapshot::from_record(&unordered).unwrap();
    assert_eq!(decoded, cluster);
    assert_eq!(decoded.to_record(), cluster.to_record());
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
            OnlyMarketDataSnapshot::from_record(&record),
            Err(OnlyMarketDataStateError::Record(_))
        ));
    }
    let mut record = valid;
    record.as_object_mut().unwrap().remove("quality_flags");
    assert!(matches!(
        OnlyMarketDataSnapshot::from_record(&record),
        Err(OnlyMarketDataStateError::Record(_))
    ));
    record["quality_flags"] = json!([]);
    record["unowned"] = json!(true);
    assert!(matches!(
        OnlyMarketDataSnapshot::from_record(&record),
        Err(OnlyMarketDataStateError::Record(_))
    ));
}

#[test]
fn snapshot_record_requires_bar_and_bar_type_fields() {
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
    for record in [bad_bar, bad_type] {
        assert!(matches!(
            OnlyMarketDataSnapshot::from_record(&record),
            Err(OnlyMarketDataStateError::Record(_))
        ));
    }
}

#[test]
fn snapshot_record_checks_anchor_series_and_visibility() {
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
        assert!(matches!(
            OnlyMarketDataSnapshot::from_record(&record),
            Err(OnlyMarketDataStateError::Record(_))
        ));
    }
}
