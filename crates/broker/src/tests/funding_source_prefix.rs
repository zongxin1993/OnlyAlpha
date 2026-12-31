use super::*;
use serde_json::__private157::NumberTestingExt as _;

const BOUNDARY: u64 = 1_796_140_800_007_000_000;
const ONE_MS: u64 = 1_000_000;

fn timeline() -> (SourceTimeline, Scope, String) {
    let scope = Scope::decode(&json!({
        "engine": "engine", "runtime": "runtime", "gateway": "gateway", "account": "account",
        "generation": "a".repeat(64), "runtime_kind": "BACKTEST"
    }))
    .unwrap();
    let binding = json!({"scope": scope.record(), "driver": "controlled"});
    let fingerprint = digest(&binding);
    let source = SourceTimeline::new(scope.clone(), &binding, &fingerprint).unwrap();
    (source, scope, fingerprint)
}

fn trade(scope: &Scope, sequence: u64, economic_time: u64) -> Fact {
    let id = |value: &str| json!({"schema_version": 1, "value": value});
    let time = json!({"schema_version": 1, "unix_nanos": economic_time});
    let trade_id = format!("trade-{sequence}");
    Fact::decode(&json!({
        "scope": scope.record(), "session": "stream", "update_id": trade_id,
        "source_sequence": sequence, "ts_event": economic_time, "ts_init": economic_time,
        "correlation": "order", "causation": "submit", "quality": [], "kind": "TRADE",
        "payload": {"order": "order", "fill": {
            "schema_version": 1, "order_id": id("order"), "trade_id": id(&trade_id),
            "price": {"schema_version": 1, "value": "10.00", "precision": 2},
            "quantity": {"schema_version": 1, "value": "1", "precision": 0},
            "ts_event": time, "ts_init": time, "venue_trade_id": id(&trade_id),
            "venue_order_id": id("venue"), "liquidity_side": "TAKER",
            "external_sequence": sequence, "external_event_id": null, "metadata": {},
            "reference_price": null
        }}
    }))
    .unwrap()
}

fn advance(source: &mut SourceTimeline, at: u64, born: Option<&Fact>) -> String {
    source_step(source, json!(["CLOCK", at]), at, born)
}

fn source_step(source: &mut SourceTimeline, input: Value, at: u64, born: Option<&Fact>) -> String {
    let previous = source.head().to_owned();
    let sequence = source.sequence() + 1;
    let facts = born
        .map(|fact| (fact.clone(), json!(at)))
        .into_iter()
        .collect::<Vec<_>>();
    let outputs = born.map_or_else(String::new, |fact| source_fact_link("", fact, &json!(at)));
    let fact_count = facts.len() as u64;
    let hash = source_step_digest(&previous, sequence, &input, fact_count, &outputs, None);
    source
        .accept_step(
            SourceStep {
                sequence,
                previous: &previous,
                input: &input,
                fact_count,
                hash: &hash,
                protocol_hash: None,
            },
            &facts,
        )
        .unwrap();
    hash
}

#[test]
fn source_trace_versions_preserve_canonical_bytes_and_digest() {
    use crate::source_recovery::{
        FiniteApplicationOrder, encode_funding_trace_with_application_order,
        encode_spot_source_trace,
    };

    let binding = json!({"driver": "controlled"});
    let head = "a".repeat(64);
    let protocol = "b".repeat(64);
    let configuration = "c".repeat(64);
    let input_pin = "d".repeat(64);
    let mut order = FiniteApplicationOrder::new(&configuration, &input_pin).unwrap();
    order.push(1, "成交\"1", &head).unwrap();
    // 只检验编码。原先对整个数组调用 json! 会规范化指数写法，模拟时钟的纳秒值仍需精确。
    let mut steps = vec![
        json!({"sequence": 1, "action": {"kind": "CLOCK"}, "born": []}),
        json!({"sequence": 2, "action": {"kind": "DRAIN", "at": BOUNDARY}, "born": []}),
    ];
    steps[0]["action"]["at"] =
        Value::Number(serde_json::Number::from_string_unchecked("1E1".into()));

    for (version, anchors) in [(1, None), (2, Some(&order)), (3, None), (3, Some(&order))] {
        let encode = |rows: Vec<Value>| {
            let rows = rows.into_iter();
            if version == 3 {
                encode_spot_source_trace(&binding, &head, rows, anchors, &protocol)
            } else {
                encode_funding_trace_with_application_order(&binding, &head, rows, anchors)
            }
        };
        let mut expected = json!({
            "schema_version": version, "binding": binding, "head": head, "steps": steps
        });
        if version == 3 {
            expected["protocol_head"] = json!(protocol);
            expected["application_order"] = Value::Null;
        }
        if anchors.is_some() {
            expected["application_order"] = json!({
                "configuration": configuration, "input_pin": input_pin,
                "anchors": [[1, "成交\"1", head]]
            });
        }
        let (bytes, fingerprint) = encode(steps.clone()).unwrap();
        assert_eq!(bytes, onlyalpha_json::compact_bytes(&expected));
        assert_eq!(fingerprint, digest(&expected));
        assert_eq!(
            encode(vec![]).unwrap_err(),
            err("BROKER_FUNDING_TRACE_MISSING")
        );
        assert_eq!(
            encode(vec![json!({"$serde_json::private::Number": "12"})]).unwrap_err(),
            err("BROKER_FUNDING_TRACE_ENCODING")
        );
    }
    assert_eq!(
        encode_spot_source_trace(&binding, &head, std::iter::empty(), None, "bad").unwrap_err(),
        err("BROKER_DIGEST")
    );
}

fn delayed_bar() -> OnlyBar {
    let template: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-contract-bars-v1.json"
    ))
    .unwrap();
    let mut bar = template[0].clone();
    let utc = |at: u64| {
        OnlyTimestamp::from_unix_nanos(at.into())
            .to_datetime_exact()
            .unwrap()
            .to_string()
    };
    bar["bar_start"] = json!(utc(BOUNDARY - 60_000_000_000));
    bar["bar_end"] = json!(utc(BOUNDARY));
    bar["ts_event"] = bar["bar_end"].clone();
    let observed = BOUNDARY + ONE_MS;
    bar["ts_init"] = json!(utc(observed));
    bar["trading_day"] = json!("2026-12-01");
    OnlyBar::from_record(&bar).unwrap()
}

#[test]
fn local_bar_binds_the_original_input_birth_and_first_visible_prefix() {
    let (mut source, scope, binding) = timeline();
    let bar = delayed_bar();
    let observed = BOUNDARY + ONE_MS;
    let fact = trade(&scope, 1, observed);
    let born = [(fact.clone(), json!(observed))];
    let input = json!(["BAR", 73, bar.to_record()]);
    let local = SourceBar::new(73, &bar);
    assert_eq!(local.input(), &input);
    assert_eq!(local.encoded_len(), onlyalpha_json::compact_len(&input));
    assert_eq!(local.fingerprint(), digest(&input[2]));
    let step = local.step(&binding, 1, &born);
    let hash = digest(&json!([
        "SIMULATION_SOURCE_STEP_V1",
        binding,
        1,
        input,
        1,
        source_fact_link("", &fact, &json!(observed)),
        null
    ]));
    assert_eq!(step.fingerprint(), hash);
    source.accept_bar(step).unwrap();
    source.observe(&fact).unwrap();
    let mut cold = timeline().0;
    assert_eq!(source_step(&mut cold, input, observed, Some(&fact)), hash);
    cold.observe(&fact).unwrap();
    let explicit = observed + 1;
    let closing = advance(&mut source, explicit, None);
    assert_eq!(advance(&mut cold, explicit, None), closing);
    advance(&mut source, explicit, None);
    assert!(source.funding_history(observed, observed).is_err());
    let history = source.funding_history(observed, explicit).unwrap();
    let proof = history
        .funding_closure(&binding, observed, explicit)
        .unwrap();
    let original = cold.funding_history(observed, explicit).unwrap();
    assert_eq!(
        proof,
        original
            .funding_closure(&binding, observed, explicit)
            .unwrap()
    );
    assert_eq!(
        proof.0,
        &json!({
            "schema_version": 1, "source_binding": binding, "sequence": 2, "hash": closing,
            "visible_at_ns": explicit, "clock_ns": explicit, "economic_through_ns": observed
        })
    );
    assert_eq!(proof.1[fact.identity()], digest(&fact.record()));
}

#[test]
fn local_bar_checks_predecessor_time_and_birth_and_cold_input_is_rehashed() {
    let (mut source, scope, binding) = timeline();
    let bar = delayed_bar();
    let observed = BOUNDARY + ONE_MS;
    let local = SourceBar::new(1, &bar);
    assert_eq!(
        source.accept_bar(local.step("other", 1, &[])),
        Err(err("BROKER_SOURCE_PREDECESSOR"))
    );
    assert_eq!(
        source.accept_bar(SourceBar::new(0, &bar).step(&binding, 1, &[])),
        Err(err("BROKER_SOURCE_BAR"))
    );
    let early = [(trade(&scope, 1, BOUNDARY), json!(observed))];
    assert_eq!(
        source.accept_bar(local.step(&binding, 1, &early)),
        Err(err("BROKER_SOURCE_BIRTH"))
    );
    let mut changed = local.input().clone();
    changed[1] = json!(2);
    let original = local.step(&binding, 1, &[]);
    assert_eq!(
        source.accept_step(
            SourceStep {
                sequence: 1,
                previous: &binding,
                input: &changed,
                fact_count: 0,
                hash: original.fingerprint(),
                protocol_hash: None,
            },
            &[]
        ),
        Err(err("BROKER_SOURCE_STEP_DIGEST"))
    );
    assert_eq!(source.sequence(), 0);
    assert_eq!(source.head(), binding);
    let prior = advance(&mut source, observed + 1, None);
    assert_eq!(
        source.accept_bar(local.step(&prior, 2, &[])),
        Err(err("BROKER_SOURCE_TIME_REGRESSION"))
    );
    assert_eq!(source.head(), prior);
}

#[test]
fn delayed_bar_and_terminal_drain_do_not_advance_the_economic_cutoff() {
    let (mut source, scope, binding) = timeline();
    let bar = delayed_bar().to_record();
    let observed = BOUNDARY + ONE_MS;
    let fact = trade(&scope, 1, observed);
    source_step(&mut source, json!(["BAR", 1, bar]), observed, Some(&fact));
    source.observe(&fact).unwrap();
    let no_prefix = |source: &SourceTimeline, visible| {
        assert_eq!(
            source
                .funding_history(BOUNDARY, visible)
                .err()
                .unwrap()
                .to_string(),
            "BROKER_ECONOMIC_PREFIX_UNPROVEN"
        );
    };
    no_prefix(&source, observed);
    let mut completed = timeline().0;
    source_step(
        &mut completed,
        json!(["BAR", 1, bar]),
        observed,
        Some(&fact),
    );
    source_step(
        &mut completed,
        json!(["DRAIN", observed + ONE_MS]),
        observed + ONE_MS,
        None,
    );
    no_prefix(&completed, observed + ONE_MS);

    let explicit = observed + 1;
    let closing = advance(&mut source, explicit, None);
    let history = source.funding_history(BOUNDARY, explicit).unwrap();
    let (closure, trades) = history
        .funding_closure(&binding, BOUNDARY, explicit)
        .unwrap();
    assert_eq!(closure["hash"], closing);
    assert!(trades.is_empty());
}

#[test]
fn controlled_prefix_includes_trades_at_the_exact_boundary_only_after_clock_closure() {
    let (mut source, scope, binding) = timeline();
    let before = trade(&scope, 1, BOUNDARY - ONE_MS);
    let at_first = trade(&scope, 2, BOUNDARY);
    let at_second = trade(&scope, 3, BOUNDARY);
    for (at, fact) in [
        (BOUNDARY - ONE_MS, &before),
        (BOUNDARY, &at_first),
        (BOUNDARY, &at_second),
    ] {
        advance(&mut source, at, Some(fact));
        source.observe(fact).unwrap();
    }
    assert_eq!(
        source
            .funding_history(BOUNDARY, BOUNDARY)
            .err()
            .unwrap()
            .to_string(),
        "BROKER_ECONOMIC_PREFIX_UNPROVEN"
    );

    let closing_step = advance(&mut source, BOUNDARY + 1, None);
    let after = trade(&scope, 4, BOUNDARY + ONE_MS);
    advance(&mut source, BOUNDARY + ONE_MS, Some(&after));
    source.observe(&after).unwrap();
    assert_eq!(
        source
            .funding_history(BOUNDARY, BOUNDARY)
            .err()
            .unwrap()
            .to_string(),
        "BROKER_ECONOMIC_PREFIX_UNPROVEN"
    );

    let history = source.funding_history(BOUNDARY, BOUNDARY + 1).unwrap();
    let (closure, trades) = history
        .funding_closure(&binding, BOUNDARY, BOUNDARY + 1)
        .unwrap();
    assert_eq!(closure["clock_ns"], json!(BOUNDARY + 1));
    assert_eq!(closure["economic_through_ns"], json!(BOUNDARY));
    assert_eq!(closure["hash"], closing_step);
    assert_eq!(trades.len(), 3);
    for fact in [before, at_first, at_second] {
        assert_eq!(trades[fact.identity()], digest(&fact.record()));
    }
    assert!(!trades.contains_key(after.identity()));
    assert_eq!(
        history
            .funding_closure(&binding, BOUNDARY - 1, BOUNDARY + 1)
            .unwrap_err()
            .to_string(),
        "BROKER_SOURCE_BOUNDARY"
    );
}

#[test]
fn observation_after_requested_visibility_blocks_the_closed_controlled_prefix() {
    let (mut source, scope, binding) = timeline();
    let exact = trade(&scope, 1, BOUNDARY);
    advance(&mut source, BOUNDARY, Some(&exact));
    advance(&mut source, BOUNDARY + 1, None);
    advance(&mut source, BOUNDARY + 2, None);
    source.observe(&exact).unwrap();

    let too_early = source.funding_history(BOUNDARY, BOUNDARY + 1).unwrap();
    assert_eq!(
        too_early
            .funding_closure(&binding, BOUNDARY, BOUNDARY + 1)
            .unwrap_err()
            .to_string(),
        "BROKER_SOURCE_OBSERVATION_NOT_VISIBLE"
    );

    let mut changed = exact.record();
    changed["ts_init"] = json!(BOUNDARY + 1);
    let wrong_observation = Fact::decode(&changed).unwrap();
    assert_eq!(wrong_observation.identity(), exact.identity());
    assert_eq!(
        source.observe(&wrong_observation).unwrap_err().to_string(),
        "BROKER_SOURCE_ORIGINAL_FACT_REQUIRED"
    );

    advance(&mut source, BOUNDARY + 3, None);
    source.observe(&exact).unwrap();
    let visible = source.funding_history(BOUNDARY, BOUNDARY + 2).unwrap();
    let (_, trades) = visible
        .funding_closure(&binding, BOUNDARY, BOUNDARY + 2)
        .unwrap();
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[exact.identity()], digest(&exact.record()));
}

#[test]
fn explicit_millisecond_cut_requires_observed_order_and_closes_the_complete_bucket() {
    use onlyalpha_domain::funding::FundingTiming;
    let (mut source, scope, binding) = timeline();
    let before = trade(&scope, 1, BOUNDARY - ONE_MS);
    let at_before = trade(&scope, 2, BOUNDARY);
    let at_after = trade(&scope, 3, BOUNDARY + 1);
    let after = trade(&scope, 4, BOUNDARY + ONE_MS);
    let timing = |before_order, after_order| {
        FundingTiming::from_record(&json!({
            "version":1,"kind":"CONTROLLED_REPLAY","slot_ns":BOUNDARY - 7 * ONE_MS,
            "exact_ns":BOUNDARY,"cutoff_ns":BOUNDARY,"observed_ns":BOUNDARY + ONE_MS,
            "rule_version":"controlled-v1","before":before_order,"after":after_order,
        }))
        .unwrap()
    };
    let before_order = json!([digest(&at_before.record())]);
    let after_order = json!([digest(&at_after.record())]);
    let explicit = timing(before_order.clone(), after_order.clone());
    for (at, fact) in [
        (BOUNDARY - ONE_MS, &before),
        (BOUNDARY, &at_before),
        (BOUNDARY + 1, &at_after),
    ] {
        advance(&mut source, at, Some(fact));
        source.observe(fact).unwrap();
    }
    assert!(
        source
            .funding_history_at(explicit.cutoff(), BOUNDARY + 1)
            .is_err()
    );
    advance(&mut source, BOUNDARY + ONE_MS, Some(&after));
    source.observe(&after).unwrap();
    let history = source
        .funding_history_at(explicit.cutoff(), BOUNDARY + ONE_MS)
        .unwrap();
    let (closure, trades) = history
        .funding_closure_at(&binding, explicit.cutoff(), BOUNDARY + ONE_MS)
        .unwrap();
    assert_eq!(closure["clock_ns"], BOUNDARY + ONE_MS);
    assert_eq!(trades.len(), 2);
    assert!(trades.contains_key(before.identity()));
    assert!(trades.contains_key(at_before.identity()));
    assert!(!trades.contains_key(at_after.identity()));
    assert!(!trades.contains_key(after.identity()));
    for unproven in [
        timing(before_order.clone(), json!([])),
        timing(after_order.clone(), before_order.clone()),
        timing(
            json!([digest(&before.record()), digest(&at_before.record())]),
            after_order,
        ),
    ] {
        assert_eq!(
            source
                .funding_history_at(unproven.cutoff(), BOUNDARY + ONE_MS)
                .err()
                .unwrap()
                .to_string(),
            "FUNDING_CUTOFF_ORDER_UNPROVEN"
        );
    }
}
