mod state_support;
use onlyalpha_market_data::state::*;
use state_support as support;
use support::*;
#[test]
fn query_scope_is_distinct_from_local_miss() {
    let mut s = state(4);
    let a = kind(A, 1);
    let a3 = kind(A, 3);
    let b = kind(B, 1);
    let root = apply(&mut s, &[bar(A, 1, 3)], &a, 3);
    let view = root
        .restrict("c".parse().unwrap(), &[a.clone(), a3.clone()], &a)
        .unwrap();
    assert_eq!(view.scope(), s.scope());
    assert_eq!(view.cluster_id().unwrap().value(), "c");
    assert_eq!(view.ts_event(), &stamp(3));
    assert_eq!(view.ts_init(), &stamp(3));
    assert_eq!(view.primary_bar_type(), &a);
    assert!(view.quality_flags().is_empty());
    assert!(view.latest_closed(&a3).unwrap().is_none());
    assert!(view.history(&a3, 10).unwrap().is_empty());
    assert_eq!(view.version(&a3).unwrap(), 0u32.into());
    assert!(!view.was_updated(&a3).unwrap());
    assert!(view.current_partial(&a3).unwrap().is_none());
    assert!(matches!(
        view.require_latest_closed(&a3),
        Err(OnlyMarketDataStateError::MissingData)
    ));
    for outside in [b, kind(A, 2)] {
        assert!(matches!(
            view.latest_closed(&outside),
            Err(OnlyMarketDataStateError::Scope)
        ));
        assert!(matches!(
            view.history(&outside, 1),
            Err(OnlyMarketDataStateError::Scope)
        ));
        assert!(matches!(
            view.version(&outside),
            Err(OnlyMarketDataStateError::Scope)
        ));
        assert!(matches!(
            view.was_updated(&outside),
            Err(OnlyMarketDataStateError::Scope)
        ));
        assert!(matches!(
            view.current_partial(&outside),
            Err(OnlyMarketDataStateError::Scope)
        ));
    }
    assert!(matches!(
        view.history(&a, 0),
        Err(OnlyMarketDataStateError::Configuration)
    ));
    apply(&mut s, &[bar(A, 3, 3)], &a3, 3);
    let newer = apply(&mut s, &[bar(A, 1, 4)], &a, 4);
    assert!(matches!(
        newer.require_same_event_time(&a3),
        Err(OnlyMarketDataStateError::Time)
    ));
    assert_eq!(
        newer.require_same_event_time(&a).unwrap(),
        bar(A, 1, 4).as_ref()
    );
}
#[test]
fn restrict_never_widens_or_changes_owner() {
    let mut s = state(4);
    let a = kind(A, 1);
    let a3 = kind(A, 3);
    let b = kind(B, 1);
    let root = apply(&mut s, &[bar(A, 1, 3), bar(A, 3, 3), bar(B, 1, 3)], &a, 3);
    for (allowed, primary) in [
        (vec![], a.clone()),
        (vec![a.clone(), a.clone()], a.clone()),
        (vec![a.clone(), b.clone()], a.clone()),
        (vec![a.clone()], a3.clone()),
        (vec![kind(A, 2)], kind(A, 2)),
    ] {
        assert!(
            root.restrict("c".parse().unwrap(), &allowed, &primary)
                .is_err()
        );
    }
    let view = root
        .restrict("c".parse().unwrap(), &[a.clone(), a3.clone()], &a)
        .unwrap();
    let narrow = view
        .restrict("c".parse().unwrap(), std::slice::from_ref(&a), &a)
        .unwrap();
    assert_eq!(narrow.visible_bar_types(), vec![a.clone()]);
    assert_eq!(narrow.series().len(), 1);
    assert_eq!(narrow.updated_bar_types(), vec![a.clone()]);
    assert!(
        narrow
            .restrict("c".parse().unwrap(), &[a.clone(), a3.clone()], &a)
            .is_err()
    );
    assert!(
        view.restrict("sibling".parse().unwrap(), std::slice::from_ref(&a), &a)
            .is_err()
    );
    let sibling = root
        .restrict("sibling".parse().unwrap(), std::slice::from_ref(&b), &b)
        .unwrap();
    assert_eq!(sibling.series().len(), 1);
    assert_eq!(sibling.scope(), root.scope());
    let older = apply(&mut s, &[bar(A, 1, 4)], &a, 4);
    assert!(
        older
            .restrict("c".parse().unwrap(), std::slice::from_ref(&a3), &a3)
            .is_err()
    );
}
#[test]
fn snapshot_survives_updates_without_alias() {
    let mut s = state(2);
    let a = kind(A, 1);
    let old = apply(&mut s, &[bar(A, 1, 1)], &a, 1);
    let view = old
        .restrict("c".parse().unwrap(), std::slice::from_ref(&a), &a)
        .unwrap();
    let mut detached = view.history(&a, 2).unwrap();
    detached.clear();
    apply(&mut s, &[bar(A, 1, 2)], &a, 2);
    assert_eq!(view.history(&a, 99).unwrap(), vec![bar(A, 1, 1)]);
    assert_eq!(old.version(&a).unwrap(), 1u32.into());
    assert!(std::sync::Arc::ptr_eq(&old.series()[0], &view.series()[0]));
}

#[test]
fn evicted_bar_is_released_only_after_the_last_snapshot_drops() {
    let mut s = state(1);
    let k = kind(A, 1);
    let old = apply(&mut s, &[bar(A, 1, 1)], &k, 1);
    let retained = std::sync::Arc::downgrade(&old.history(&k, 1).unwrap()[0]);
    let view = old
        .restrict("c".parse().unwrap(), std::slice::from_ref(&k), &k)
        .unwrap();

    apply(&mut s, &[bar(A, 1, 2)], &k, 2);
    drop(old);
    assert_eq!(s.history(&k, 2).unwrap(), [bar(A, 1, 2)]);
    assert_eq!(
        view.require_latest_closed(&k).unwrap(),
        bar(A, 1, 1).as_ref()
    );
    assert!(retained.upgrade().is_some());
    drop(view);
    assert!(retained.upgrade().is_none());
    assert_eq!(s.version(&k), 2u32.into());
}

#[test]
fn same_instrument_frequencies_keep_independent_history_and_freshness() {
    let mut s = state(2);
    let fast = kind(A, 1);
    let slow = kind(A, 3);
    let first = apply(&mut s, &[bar(A, 1, 3), bar(A, 3, 3)], &fast, 3);
    apply(&mut s, &[bar(A, 1, 4)], &fast, 4);
    let next = apply(&mut s, &[bar(A, 1, 5)], &fast, 5);
    assert_eq!(
        next.history(&fast, 3).unwrap(),
        [bar(A, 1, 4), bar(A, 1, 5)]
    );
    assert_eq!(next.history(&slow, 3).unwrap(), [bar(A, 3, 3)]);
    assert!(!next.was_updated(&slow).unwrap());
    assert_eq!(
        next.require_same_event_time(&slow),
        Err(OnlyMarketDataStateError::Time)
    );

    let latest = apply(&mut s, &[bar(A, 3, 6)], &slow, 6);
    assert_eq!(
        latest.history(&slow, 3).unwrap(),
        [bar(A, 3, 3), bar(A, 3, 6)]
    );
    assert_eq!(latest.version(&slow).unwrap(), 2u32.into());
    assert_eq!(latest.version(&fast).unwrap(), 3u32.into());
    assert_eq!(latest.updated_bar_types(), std::slice::from_ref(&slow));
    assert_eq!(
        first.require_same_event_time(&slow).unwrap(),
        bar(A, 3, 3).as_ref()
    );
    assert_eq!(
        first.require_same_event_time(&fast).unwrap(),
        bar(A, 1, 3).as_ref()
    );
}
