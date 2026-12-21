use super::*;

#[test]
fn receipt_index_preserves_exact_order_and_isolates_forks_without_copying_keys() {
    use std::collections::BTreeMap;
    let mut index = ReceiptIndex::<String>::default();
    let mut expected = BTreeMap::new();
    // 交错写入页首、页中和页末，保留短键、长键、公共前缀及多字节键。
    for i in (0..1025).map(|n| n * 37 % 1025) {
        let key = format!("成交-{i}");
        let value = format!("{i:064x}");
        index.bind(key.clone(), value.clone()).unwrap();
        expected.insert(key, value);
    }
    assert_eq!(index.len(), expected.len());
    assert!(index.iter().eq(expected.iter()));
    assert_eq!(index.record(), json!(expected));
    assert_eq!(index.get("成交-"), None);
    assert_eq!(index.get("成交-1025"), None);
    let mut fork = index.clone();
    for (key, value) in &expected {
        assert_eq!(fork.get(key.as_str()), Some(value));
        fork.bind(key.clone(), value.clone()).unwrap();
    }
    assert_eq!(
        fork.bind("成交-512".into(), "conflict".into()),
        Err(HistoryError::InvalidRecord)
    );
    assert_eq!(fork.record(), index.record());
    for id in ["a", "成交-512-新", "末笔", "🔎"] {
        fork.bind(id.into(), "other".into()).unwrap();
        assert_eq!(fork.get(id).unwrap(), "other");
        assert_eq!(index.get(id), None);
    }
    assert_eq!(fork.len(), expected.len() + 4);
    for (key, original) in index.iter() {
        assert!(std::ptr::eq(original, fork.get(key).unwrap()));
    }
    assert!(index.iter().eq(expected.iter()));
    let mut aliases = ReceiptIndex::<[String; 2]>::default();
    aliases
        .bind(["a:b".into(), "c".into()], "1".into())
        .unwrap();
    aliases
        .bind(["a".into(), "b:c".into()], "2".into())
        .unwrap();
    assert_eq!(aliases.get(&["a:b".into(), "c".into()]).unwrap(), "1");
    assert_eq!(aliases.get(&["a".into(), "b:c".into()]).unwrap(), "2");

    // 倒序插满一页再分裂。分叉在第一页追加，第二页和已有成交关系均应共享。
    let mut trades = ReceiptIndex::<String, Value>::default();
    let mut expected = BTreeMap::new();
    for n in (1..=65).rev() {
        let id = format!("trade-{n:02}");
        let row = json!({"order":n,"evidence":{"sequence":n}});
        trades.bind(id.clone(), row.clone()).unwrap();
        expected.insert(id, row);
    }
    assert!(trades.iter().eq(expected.iter()));
    let mut branch = trades.clone();
    branch.bind("trade-00".into(), json!({"order":0})).unwrap();
    assert_eq!(trades.get("trade-00"), None);
    assert!(Arc::ptr_eq(&trades.pages[1], &branch.pages[1]));
    let original = trades.get("trade-01").unwrap();
    branch.bind("trade-01".into(), original.clone()).unwrap();
    let mut conflict = original.clone();
    conflict["evidence"]["sequence"] = json!(2);
    assert_eq!(
        branch.bind("trade-01".into(), conflict),
        Err(HistoryError::InvalidRecord)
    );
    assert_eq!(branch.len(), trades.len() + 1);
    assert!(std::ptr::eq(original, branch.get("trade-01").unwrap()));
    assert!(branch.iter().skip(1).eq(expected.iter()));

    let mut checked = TradeRelationMatch::default();
    let mut other = trades.clone();
    assert!(checked.verify(&trades, &other));
    let first = checked.previous.clone().unwrap();
    assert!(checked.verify(&trades, &other));
    assert!(Arc::ptr_eq(&first, checked.previous.as_ref().unwrap()));
    assert!(!checked.verify(&branch, &other));
    other.bind("trade-00".into(), json!({"order":1})).unwrap();
    // 两个分支各加一笔，键和条数一致而内容不同。只有一侧恢复仍须拒绝。
    assert!(!checked.verify(&branch, &other));
    assert!(checked.verify(&branch, &branch));
    assert!(!checked.verify(&branch, &other));
    assert!(!checked.verify(&other, &branch));
    let mut sorted = ReceiptIndex::default();
    sorted.bind("trade-00".into(), json!({"order":0})).unwrap();
    for (key, value) in &expected {
        sorted.bind(key.clone(), value.clone()).unwrap();
    }
    assert!(checked.verify(&branch, &sorted));
    assert!(checked.previous.is_none());
    assert!(!checked.verify(&other, &sorted));
}

#[test]
fn segment_rollover_preserves_earlier_versions_and_rejects_invalid_extensions() {
    let mut history = ExecutionHistory::new("ORDER", &json!({"runtime":"run"}));
    let record = |i| Arc::new(json!({"order":i}));
    for i in 1..=64_u64 {
        history.try_push(record(i), Some(i * 3), i).unwrap();
    }
    let prior = history.segments();
    let mut branch = history.clone();
    assert_eq!(
        history.try_push(record(65), Some(191), 65),
        Err(HistoryError::Sequence)
    );
    assert_eq!(history.segments(), prior);
    history.try_push(record(65), None, 65).unwrap();
    for journal in [
        CommandJournal::Segmented(history.clone()),
        CommandJournal::Continuous(history.iter().cloned().collect()),
        CommandJournal::Continuous(Vec::new()),
    ] {
        let config = json!({"scope":"中\"文","generation":"abc"});
        let state = json!({"amount":"001.00","active":[true,null]});
        let commands: Vec<_> = journal.iter().map(Arc::as_ref).collect();
        for version in [1, 2] {
            let full =
                json!({"config":config,"schema_version":version,"journal":commands,"state":state});
            assert_eq!(
                journal.checkpoint_fingerprint(version, &config, &state),
                digest_hex(&Sha256::digest(onlyalpha_json::compact_bytes(&full)))
            );
        }
    }
    branch.try_push(record(66), Some(198), 65).unwrap();
    assert_ne!(history.get(64), branch.get(64));
    assert!(Arc::ptr_eq(history.get(0).unwrap(), branch.get(0).unwrap()));
    assert_eq!(history.iter().rev().nth(1), history.get(63));
    let after = history.segments();
    assert_eq!(after[0], prior[0]);
    assert_eq!(after[1]["previous"], prior[0]["digest"]);
    assert_eq!(after[1]["first"], 65);
    assert_eq!(
        history.try_push(record(66), Some(191), 66),
        Err(HistoryError::Sequence)
    );
    assert_eq!(
        history.try_push(record(66), Some(196), 64),
        Err(HistoryError::Sequence)
    );
    assert_eq!(history.segments(), after);
    assert!(history.get(65).is_none());
}

#[test]
fn history_grows_across_segment_and_former_byte_boundaries() {
    let mut history = ExecutionHistory::new("RISK", &json!({"runtime":"run"}));
    // 只用计量起值跨过旧总量，段边界和查回均使用真实记录。
    let former = 128 << 20;
    history.bytes = former - SEGMENT_BYTES;
    let row = Arc::new(Value::String("x".repeat(SEGMENT_BYTES - 3)));
    let digit = Arc::new(json!(1));
    history.try_push(row.clone(), Some(1), 1).unwrap();
    assert_eq!(history.bytes, former - 1);
    history.try_push(digit.clone(), Some(2), 2).unwrap();
    assert_eq!(history.current.bytes, SEGMENT_BYTES);
    let sealed = digest_hex(&Sha256::digest(onlyalpha_json::compact_bytes(
        &history.block_record(1, &history.current),
    )));
    history.try_push(digit.clone(), Some(3), 3).unwrap();
    assert_eq!(history.bytes, former + 1);
    assert_eq!(history.current.previous, Some(sealed));
    assert!(Arc::ptr_eq(history.get(0).unwrap(), &row));
    assert_eq!(history.current.first, 3);
    let large = Arc::new(Value::String("x".repeat(SEGMENT_BYTES)));
    history.try_push(large.clone(), Some(4), 4).unwrap();
    history.try_push(digit.clone(), Some(5), 5).unwrap();
    assert_eq!(history.prefix[2].entries.len(), 1);
    assert!(Arc::ptr_eq(history.get(3).unwrap(), &large));
    assert_eq!(history.len(), 5);

    // 计数器溢出不能改变已提交前缀。
    for (length, bytes) in [(usize::MAX, 0), (0, usize::MAX)] {
        let mut overflow = ExecutionHistory {
            length,
            bytes,
            ..ExecutionHistory::new("RISK", &json!({"runtime":"run"}))
        };
        assert_eq!(
            overflow.try_push(digit.clone(), Some(1), 1),
            Err(HistoryError::Sequence)
        );
        assert_eq!((overflow.len(), overflow.bytes), (length, bytes));
        assert!(overflow.iter().next().is_none());
    }
}
