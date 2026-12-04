use super::*;
use onlyalpha_domain::time::OnlyUtcDateTime;

fn at(n: i64) -> OnlyTimestamp {
    OnlyTimestamp::from_unix_nanos(n.into())
}

fn ids(names: &[&str]) -> Vec<OnlyInstrumentId> {
    names.iter().map(|name| name.parse().unwrap()).collect()
}

fn proof(source: &str, reference: &str) -> SourceEvidence {
    SourceEvidence {
        source: source.into(),
        version: "fixture-1".into(),
        reference: reference.into(),
    }
}

fn baseline() -> (Anchor, Coverage) {
    (
        Anchor {
            pool_id: "test".into(),
            effective_at: at(1),
            available_at: at(1),
            members: ids(&["B.X", "A.X"]),
            evidence: proof("fixture", "initial"),
        },
        Coverage {
            effective_from: at(1),
            effective_through: at(8),
            known_from: at(1),
            known_through: at(8),
            evidence: proof("fixture", "window"),
        },
    )
}

fn change(
    batch_id: &str,
    effective: i64,
    known: i64,
    added: &[&str],
    removed: &[&str],
) -> AdjustmentRevision {
    AdjustmentRevision {
        batch_id: batch_id.into(),
        revision_id: "1".into(),
        predecessor: None,
        effective_at: at(effective),
        available_at: at(known),
        sequence: None,
        adjustment: Adjustment::Change {
            added: ids(added),
            removed: ids(removed),
        },
        evidence: proof("fixture", batch_id),
    }
}

fn assert_members(pool: &Universe, effective: i64, known: i64, expected: &[&str]) {
    assert_eq!(
        pool.members_at(&at(effective), &at(known))
            .unwrap()
            .members(),
        ids(expected)
    );
}

#[test]
fn fixed_uses_canonical_venue_qualified_identity() {
    let a = Universe::fixed(ids(&["A.Y", "A.X", "A.X"]));
    let b = Universe::fixed(ids(&["A.X", "A.Y"]));
    assert_members(&a, 1, 2, &["A.X", "A.Y"]);
    assert_eq!(a.fingerprint(), b.fingerprint());
    assert_members(&Universe::fixed([]), 1, 1, &[]);
}

#[test]
fn visible_revisions_are_applied_at_the_exact_boundary() {
    let (anchor, coverage) = baseline();
    let first = change("first", 2, 1, &["C.X"], &["A.X"]);
    let reentry = change("return", 4, 4, &["A.X"], &[]);
    let frozen = Universe::historical(
        anchor.clone(),
        vec![coverage.clone()],
        [reentry.clone(), first.clone(), first.clone()],
    )
    .unwrap();
    let mut revised = first.clone();
    revised.effective_at = at(3);
    revised.available_at = at(4);
    revised.revision_id = "2".into();
    revised.predecessor = Some("1".into());
    revised.evidence = proof("fixture", "correction");
    let current = Universe::historical(anchor, vec![coverage], [revised, first, reentry]).unwrap();
    assert_members(&frozen, 1, 1, &["A.X", "B.X"]);
    assert_members(&frozen, 2, 2, &["B.X", "C.X"]);
    assert_members(&frozen, 3, 3, &["B.X", "C.X"]);
    assert_members(&frozen, 4, 4, &["A.X", "B.X", "C.X"]);
    assert_members(&current, 2, 3, &["B.X", "C.X"]);
    assert_members(&current, 2, 4, &["A.X", "B.X"]);
    assert_members(&current, 2, 5, &["A.X", "B.X"]);
    assert_members(&current, 3, 4, &["B.X", "C.X"]);
    assert_members(&current, 4, 4, &["A.X", "B.X", "C.X"]);
    assert_members(&frozen, 2, 4, &["B.X", "C.X"]);
    assert_ne!(frozen.fingerprint(), current.fingerprint());
    assert_eq!(
        frozen.members_at(&at(2), &at(2)).unwrap(),
        current.members_at(&at(2), &at(2)).unwrap()
    );
}

#[test]
fn withdrawal_does_not_rewrite_prior_knowledge() {
    let (anchor, coverage) = baseline();
    let original = change("first", 2, 2, &[], &["A.X", "B.X"]);
    let mut withdrawal = original.clone();
    withdrawal.adjustment = Adjustment::Withdrawn;
    withdrawal.revision_id = "2".into();
    withdrawal.predecessor = Some("1".into());
    withdrawal.available_at = at(4);
    let pool = Universe::historical(anchor, vec![coverage], [withdrawal, original]).unwrap();
    assert_members(&pool, 3, 3, &[]);
    assert_members(&pool, 3, 4, &["A.X", "B.X"]);
}

#[test]
fn gap_and_unavailable_anchor_are_not_empty_pools() {
    let (mut anchor, mut coverage) = baseline();
    anchor.available_at = at(2);
    coverage.effective_through = at(2);
    let mut later = coverage.clone();
    later.effective_from = at(4);
    later.effective_through = at(8);
    let empty = change("first", 2, 2, &[], &["A.X", "B.X"]);
    let pool = Universe::historical(
        anchor.clone(),
        vec![later, coverage.clone()],
        [empty.clone()],
    )
    .unwrap();
    assert_members(&pool, 2, 2, &[]);
    assert!(matches!(
        pool.members_at(&at(1), &at(1)),
        Err(UniverseError::Unknown { .. })
    ));
    assert!(matches!(
        pool.members_at(&at(4), &at(4)),
        Err(UniverseError::Unknown { .. })
    ));
    let mut conflicting = empty.clone();
    conflicting.adjustment = Adjustment::Withdrawn;
    assert!(matches!(
        Universe::historical(
            anchor.clone(),
            vec![coverage.clone()],
            [empty.clone(), conflicting]
        ),
        Err(UniverseError::Conflict { .. })
    ));
    let mut orphan = empty;
    orphan.predecessor = Some("missing".into());
    assert!(matches!(
        Universe::historical(anchor, vec![coverage], [orphan]),
        Err(UniverseError::Conflict { .. })
    ));
}

#[test]
fn overlapping_same_instant_changes_need_explicit_order() {
    let (anchor, coverage) = baseline();
    let mut removal = change("first", 3, 3, &[], &["A.X"]);
    let mut addition = change("then", 3, 3, &["A.X"], &[]);
    let ambiguous = Universe::historical(
        anchor.clone(),
        vec![coverage.clone()],
        [removal.clone(), addition.clone()],
    )
    .unwrap();
    assert_members(&ambiguous, 2, 2, &["A.X", "B.X"]);
    assert!(matches!(
        ambiguous.members_at(&at(3), &at(3)),
        Err(UniverseError::Conflict { .. })
    ));
    removal.sequence = Some(1);
    addition.sequence = Some(2);
    let ordered = Universe::historical(anchor, vec![coverage], [addition, removal]).unwrap();
    assert_members(&ordered, 3, 3, &["A.X", "B.X"]);
}

#[test]
fn point_proof_binds_used_coverage_without_looking_past_the_cutoff() {
    let (anchor, coverage) = baseline();
    let original = Universe::historical(anchor.clone(), vec![coverage.clone()], []).unwrap();

    let mut extended = coverage.clone();
    extended.effective_through = at(20);
    extended.known_through = at(20);
    let extended = Universe::historical(anchor.clone(), vec![extended], []).unwrap();
    let original_cut = original.members_at(&at(3), &at(3)).unwrap();
    let extended_cut = extended.members_at(&at(3), &at(3)).unwrap();
    assert_ne!(original.fingerprint(), extended.fingerprint());
    assert_eq!(original_cut, extended_cut);
    assert_eq!(original_cut.evidence().coverage[0].effective_through, at(3));
    assert_eq!(original_cut.evidence().coverage[0].known_through, at(3));

    let mut alternate = coverage.clone();
    alternate.evidence.reference = "different-source-artifact".into();
    let alternate = Universe::historical(anchor.clone(), vec![alternate], []).unwrap();
    let alternate_cut = alternate.members_at(&at(3), &at(3)).unwrap();
    assert_eq!(original_cut.fingerprint(), alternate_cut.fingerprint());
    assert_ne!(
        original_cut.proof_fingerprint(),
        alternate_cut.proof_fingerprint()
    );

    let mut left = coverage.clone();
    left.effective_through = at(2);
    let mut right = coverage;
    right.effective_from = at(3);
    let adjacent = Universe::historical(anchor, vec![right, left], []).unwrap();
    let covered = adjacent.members_at(&at(3), &at(3)).unwrap();
    assert_eq!(covered.members(), ids(&["A.X", "B.X"]));
    assert_eq!(covered.evidence().coverage.len(), 2);
}

#[test]
fn official_changes_match_the_named_instruments_in_two_markets() {
    // 两条是公告所列标的的局部投影，仅用来核对标的和生效边界。
    let samples = [
        (
            "CSI300",
            "https://www.sse.com.cn/market/sseindex/diclosure/c/c_20201127_5268298.shtml",
            "2020-11-28T16:00:00Z",
            "2020-12-12T16:00:00Z",
            "2020-12-13T16:00:00Z",
            &["002466.XSHE", "601018.XSHG"][..],
            &["600150.XSHG", "688036.XSHG"][..],
        ),
        (
            "SP500",
            "https://www.spglobal.com/spdji/en/documents/indexnews/announcements/20201211-1277389/1277389_tes15aircaivspindnkn4.pdf",
            "2020-12-12T05:00:00Z",
            "2020-12-18T21:00:00Z",
            "2020-12-21T14:30:00Z",
            &["AIV.XNYS"][..],
            &["TSLA.XNAS"][..],
        ),
    ];
    let utc = |s: &str| OnlyTimestamp::from_datetime(s.parse::<OnlyUtcDateTime>().unwrap());
    for (name, url, published, before, effective, previous, next) in samples {
        let base = utc(before);
        let at = utc(effective);
        let known = utc(published);
        let evidence = proof(name, url);
        let pool = Universe::historical(
            Anchor {
                pool_id: format!("{name}/announcement-sample"),
                effective_at: base.clone(),
                available_at: known.clone(),
                members: ids(previous),
                evidence: evidence.clone(),
            },
            vec![Coverage {
                effective_from: base.clone(),
                effective_through: at.clone(),
                known_from: known.clone(),
                known_through: at.clone(),
                evidence: evidence.clone(),
            }],
            [AdjustmentRevision {
                batch_id: "announced-adjustment".into(),
                revision_id: "1".into(),
                predecessor: None,
                effective_at: at.clone(),
                available_at: known,
                sequence: None,
                adjustment: Adjustment::Change {
                    added: ids(next),
                    removed: ids(previous),
                },
                evidence,
            }],
        )
        .unwrap();
        assert_eq!(
            pool.members_at(&base, &base).unwrap().members(),
            ids(previous)
        );
        assert_eq!(pool.members_at(&at, &at).unwrap().members(), ids(next));
    }
}
