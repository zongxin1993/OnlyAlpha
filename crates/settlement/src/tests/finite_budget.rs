use super::*;

#[test]
fn pending_slot_reserves_original_checkpoint_bytes_and_nodes_before_commit() {
    let envelope = json!({"schema_version":2,"orders":{},"instructions":{}});
    let (bytes, nodes) = measure(&envelope, CHECKPOINT_BYTES, 0).unwrap();
    let mut fixed = CheckpointCost { bytes, nodes };
    let mut complete = envelope;
    for (index, key) in ["one", "two", "escaped\"id"].into_iter().enumerate() {
        let member = json!({"ordinal": index + 1, "order": key});
        fixed = fixed.member(key, &member, index != 0, 2048).unwrap();
        complete["orders"][key] = member;
        assert_eq!(
            (fixed.bytes, fixed.nodes),
            measure(&complete, CHECKPOINT_BYTES, 0).unwrap()
        );
    }

    let exact = CheckpointCost {
        bytes: CHECKPOINT_BYTES - SLOT_BYTES,
        nodes: CHECKPOINT_NODES - SLOT_NODES,
    };
    for cost in [
        CheckpointCost {
            bytes: exact.bytes - 1,
            nodes: exact.nodes - 1,
        },
        exact,
        CheckpointCost {
            bytes: exact.bytes + 1,
            nodes: exact.nodes + 1,
        },
    ] {
        cost.reserve(1, 512).unwrap();
    }
    assert_eq!(
        exact.reserve(513, 512).unwrap_err().0,
        "SETTLEMENT_TECHNICAL_SLOTS 512 513"
    );
    for (cost, slots) in [
        (
            CheckpointCost {
                bytes: usize::MAX,
                ..exact
            },
            1,
        ),
        (
            CheckpointCost {
                nodes: usize::MAX,
                ..exact
            },
            1,
        ),
        (exact, usize::MAX),
    ] {
        assert_eq!(
            cost.reserve(slots, usize::MAX).unwrap_err().0,
            "SETTLEMENT_SEQUENCE_EXHAUSTED"
        );
    }
}
