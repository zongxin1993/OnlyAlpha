use super::{JournalDigest, Manager, Work};
use onlyalpha_domain::execution_history::checkpoint_limits;
fn encoded(value: &serde_json::Value, depth: usize) -> (Vec<u8>, usize) {
    onlyalpha_json::encode_record_at(
        value,
        depth,
        &checkpoint_limits(onlyalpha_json::compact_len(value)),
    )
    .unwrap()
}
use crate::finite_cash_tests::{config, reserve, trade};

#[test]
fn binding_encodings_follow_immutable_entries_across_splits_and_forks() {
    use super::{BINDING_ENCODINGS, BINDING_VISITS};
    use crate::model::State;
    use sha2::Digest;
    let check = |state: &State| {
        let original = state.commands.record();
        let (bytes, nodes) = encoded(&original, 2);
        let mut digest = JournalDigest::new(&config()).unwrap();
        let expected = digest.hash.clone().chain_update(&bytes).finalize();
        digest.used = Work {
            bytes: 128 << 20,
            nodes: 8 << 20,
        };
        let mut exact = digest.clone();
        exact.bindings(&state.commands).unwrap();
        assert_eq!(exact.hash.finalize(), expected);
        assert_eq!(exact.used.bytes, (128 << 20) + bytes.len());
        assert_eq!(exact.used.nodes, (8 << 20) + nodes);
        for used in [
            Work {
                bytes: usize::MAX - bytes.len() + 1,
                nodes: 0,
            },
            Work {
                bytes: 0,
                nodes: usize::MAX - nodes + 1,
            },
        ] {
            let mut overflow = digest.clone();
            overflow.used = used;
            assert_eq!(
                overflow.bindings(&state.commands).unwrap_err().0,
                "POSITION_CHECKPOINT_ENCODING"
            );
        }
    };
    BINDING_ENCODINGS.with(|count| count.set(0));
    let mut state = State::default();
    check(&state);
    for i in (0..65).rev() {
        state
            .commands
            .bind(format!("!{i:02}"), format!("成交\t\"\\{i}"))
            .unwrap();
        if i <= 1 {
            check(&state);
        }
    }
    let mut fork = state.clone();
    BINDING_VISITS.with(|n| n.set(0));
    check(&fork);
    assert_eq!(BINDING_VISITS.with(|n| n.get()), 0);
    for (owner, value) in [(&mut state, "甲"), (&mut fork, "乙")] {
        BINDING_VISITS.with(|n| n.set(0));
        owner.commands.bind("!20a".into(), value.into()).unwrap();
        check(owner);
        owner.commands.bind("!20a".into(), value.into()).unwrap();
        assert!(owner.commands.bind("!20a".into(), "冲突".into()).is_err());
        check(owner);
        assert_eq!(BINDING_VISITS.with(|n| n.get()), 33);
    }
    assert_ne!(state.commands.record(), fork.commands.record());
    assert_eq!(BINDING_ENCODINGS.with(|count| count.get()), 67);
    // 前插时，原先的首键会成为中间项。旧分叉仍从同一条缓存读取首项。
    let mut earlier = state.clone();
    earlier.commands.bind("!".into(), "新首项".into()).unwrap();
    check(&earlier);
    check(&state);
    check(&fork);
    assert_eq!(BINDING_ENCODINGS.with(|count| count.get()), 68);
    for key in [
        "$serde_json::private::Number",
        "$serde_json::private::RawValue",
    ] {
        let mut reserved = State::default();
        reserved.commands.bind(key.into(), "12".into()).unwrap();
        let mut allowed = reserved.clone();
        allowed.commands.bind("!".into(), "首项".into()).unwrap();
        check(&allowed);
        assert!(
            JournalDigest::new(&config())
                .unwrap()
                .bindings(&reserved.commands)
                .is_err()
        );
    }
}

#[test]
fn checkpoint_budget_counts_canonical_bytes_and_nodes_across_fragments() {
    use super::{ClosedHistory, HISTORY_VISITS, Retained};
    use sha2::Digest;
    let mut history = ClosedHistory::default();
    for i in 0..65 {
        history.push(Retained::new(serde_json::json!({"cycle":i,"cost":"12.50"})));
    }
    let mut fork = history.clone();
    fork.push(Retained::new(serde_json::json!({"cycle":65,"cost":"123"})));
    for (rows, visits) in [(&history, 65), (&fork, 2), (&history, 1)] {
        let full = serde_json::Value::Array(rows.iter().map(|v| (**v).clone()).collect());
        let (bytes, nodes) = encoded(&full, 2);
        let mut digest = JournalDigest::new(&config()).unwrap();
        let expected = digest.hash.clone().chain_update(&bytes).finalize();
        digest.used = Work::default();
        HISTORY_VISITS.with(|n| n.set(0));
        digest.history(rows).unwrap();
        assert_eq!(HISTORY_VISITS.with(|n| n.get()), visits);
        assert_eq!(digest.hash.finalize(), expected);
        assert_eq!(digest.used.bytes, bytes.len());
        assert_eq!(digest.used.nodes, nodes);
    }
    let mut owner = Manager::new_finite_cash(config()).unwrap();
    let mut prefix = JournalDigest::new(&config()).unwrap();
    for (index, input) in [
        trade(1, "BUY"),
        reserve(2),
        trade(3, "SELL"),
        trade(4, "BUY"),
        reserve(5),
        trade(6, "SELL"),
    ]
    .iter()
    .enumerate()
    {
        owner.apply(input).unwrap();
        prefix.append(input, index == 0).unwrap();
    }
    // 混合前插和跨页插入，比较独立有序表、全量编码与共享页编码。
    let mut staged = owner.state.clone();
    let template = staged.reservations.values().next().unwrap().clone();
    let mut sorted = std::collections::BTreeMap::new();
    for row in staged.reservations.values() {
        sorted.insert(row.order.clone(), row.record());
    }
    for i in (0..65).map(|n| n * 37 % 65) {
        let mut row = (*template).clone();
        row.order = format!("a-{i:02}");
        sorted.insert(row.order.clone(), row.record());
        staged.reservations.insert(row).unwrap();
    }
    let check = |state: &crate::model::State,
                 expected: &std::collections::BTreeMap<String, serde_json::Value>| {
        let full = serde_json::Value::Array(expected.values().cloned().collect());
        let (bytes, nodes) = encoded(&full, 2);
        let mut actual = JournalDigest::new(&config()).unwrap();
        let expected = actual.hash.clone().chain_update(&bytes).finalize();
        actual.used = Work::default();
        super::RESERVATION_VISITS.with(|n| n.set(0));
        actual.reservations(state).unwrap();
        assert_eq!(actual.hash.finalize(), expected);
        assert_eq!(actual.used.nodes, nodes);
        assert_eq!(actual.used.bytes, bytes.len());
        super::RESERVATION_VISITS.with(|n| n.get())
    };
    assert_eq!(check(&staged, &sorted), 67);
    assert!(staged.reservations.conserved());
    assert_eq!(staged.reservations.live().count(), 0);
    let mut invalid = staged.clone();
    invalid
        .reservations
        .get_mut("a-41")
        .unwrap()
        .edit()
        .remaining += 1;
    assert!(!invalid.reservations.conserved());
    assert_eq!(invalid.reservations.live().next().unwrap().order, "a-41");
    assert!(staged.reservations.conserved());
    assert_eq!(staged.reservations.live().count(), 0);
    let mut changed = staged.clone();
    let row = changed.reservations.get_mut("a-17").unwrap().edit();
    row.version += 1;
    let mut amended = sorted.clone();
    amended.insert(row.order.clone(), row.record());
    assert!((1..=32).contains(&check(&changed, &amended)));
    assert_eq!(check(&staged, &sorted), 0);
    assert_eq!(check(&changed, &amended), 0);
    let (full, expected) = owner.checkpoint_record().unwrap();
    let (bytes, nodes) = encoded(&full, 0);
    let mut exact = prefix.clone();
    assert_eq!(exact.finish(&owner).unwrap(), expected);
    assert_eq!((exact.used.bytes, exact.used.nodes), (bytes.len(), nodes));
    for extra in [
        Work {
            bytes: usize::MAX - bytes.len(),
            nodes: usize::MAX - nodes,
        },
        Work {
            bytes: usize::MAX - bytes.len() + 1,
            nodes: 0,
        },
        Work {
            bytes: 0,
            nodes: usize::MAX - nodes + 1,
        },
    ] {
        let mut candidate = prefix.clone();
        candidate.used.add(extra.bytes, extra.nodes).unwrap();
        let result = candidate.finish(&owner);
        if extra.bytes == usize::MAX - bytes.len() && extra.nodes == usize::MAX - nodes {
            assert_eq!(result.unwrap(), expected);
            assert_eq!(candidate.used.bytes, usize::MAX);
            assert_eq!(candidate.used.nodes, usize::MAX);
        } else {
            assert_eq!(result.unwrap_err().0, "POSITION_CHECKPOINT_ENCODING");
        }
    }
}
