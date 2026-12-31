use crate::{Components, MarketSourceCut, WorkingState, digest, model::hash};
use onlyalpha_broker::source::{SourceHistory, SourceStep, source_fact_link, source_step_digest};
use onlyalpha_broker::{
    self as broker, ApplicationReceipt, BrokerCommand, Capabilities, DispatchResult, Fact,
    FiniteRuntimeReader, MemoryBroker, OrderView, Scope, SimulationIntent, TradingPort,
};
use onlyalpha_domain::{
    base::OnlyDomainModel, market_rules::OnlyStaticLimitRules, time::OnlyTimestamp,
};
use serde_json::{Value, json};
use std::sync::Arc;

struct RecordedVenue;

impl TradingPort for RecordedVenue {
    fn capabilities(&self) -> Capabilities {
        Capabilities::new(&["SUBMIT_ORDER", "LIMIT_ORDER"]).unwrap()
    }

    fn dispatch(&mut self, _: &BrokerCommand) -> Result<DispatchResult, broker::Error> {
        Ok(DispatchResult::Received)
    }
}

struct Admission<'a>(&'a WorkingState);

impl FiniteRuntimeReader for Admission<'_> {
    fn simulation_intent(
        &self,
        command: &BrokerCommand,
    ) -> Result<SimulationIntent, broker::Error> {
        let original = self
            .0
            .admission(command.order())
            .map_err(|e| broker::Error::new(&e.0))?;
        SimulationIntent::new(
            command.clone(),
            original.transaction().into(),
            original.payload_fingerprint().into(),
            &original.input()["time"],
        )
    }

    fn simulation_receipt(&self, _: &Fact) -> Result<Option<ApplicationReceipt>, broker::Error> {
        Ok(None)
    }

    fn simulation_order(&self, _: &BrokerCommand) -> Result<Option<OrderView>, broker::Error> {
        Ok(None)
    }
}

fn event(template: &Value, operation: &str, payload: Value, number: u64, clock: u64) -> Value {
    let mut input = template.clone();
    input["op"] = json!(operation);
    input["payload"] = payload;
    input["runtime_sequence"] = json!(number);
    input["time"] = json!(clock);
    input["input_id"] = json!(format!("economic-{number}"));
    input["source_ref"] = json!(format!("source-{number}"));
    input
}

fn observation(template: &Value, kind: &str, payload: Value, number: u64, clock: u64) -> Fact {
    let mut original = template.clone();
    original["kind"] = json!(kind);
    original["correlation"] = payload["order"].clone();
    original["causation"] = payload["order"].clone();
    original["payload"] = payload;
    original["source_sequence"] = json!(number);
    original["ts_event"] = json!(clock);
    original["ts_init"] = json!(clock);
    original["update_id"] = json!(format!("observation-{number}"));
    Fact::decode(&original).unwrap()
}

fn observation_payload(order: &str, fact: &Fact) -> Value {
    json!({"schema_version":2,"order":order,
        "broker":{"id":fact.identity(),"fingerprint":fact.fingerprint(),"record":fact.record()}})
}

fn apply_original(
    working: &mut WorkingState,
    input: Value,
    cut: &MarketSourceCut,
    broker: &MemoryBroker,
    applied: &mut Vec<Value>,
) {
    let evidence = working
        .check_original_input(&input, cut, broker, None)
        .unwrap();
    working.apply_verified(&input, evidence).unwrap();
    applied.push(input);
}

// 同一模拟窗口内，跳过中间槽再补交，最后重复交付旧 MARK。
fn check_minute_evidence(
    config: &Value,
    binding: &str,
    broker: &MemoryBroker,
    inputs: &[Value],
    independent_cut: &MarketSourceCut,
) {
    let open = || WorkingState::for_run(config.clone(), binding).unwrap();
    let mut working = open();
    let cut = working.perpetual_source_cut().unwrap();
    let mut ordinary = open();
    working.position_order_book().unwrap();
    for (sequence, index) in [0, 1, 5, 3, 1].into_iter().enumerate() {
        let mut input = inputs[index].clone();
        input["runtime_sequence"] = json!(sequence + 1);
        input["input_id"] = json!(format!("reference-{sequence}"));
        input["source_ref"] = json!(format!("original-{sequence}"));
        // 另一会话的等价切片走完整领域读取，两条路径对照实际工作状态。
        let verified = ordinary
            .check_original_input(&input, independent_cut, broker, None)
            .unwrap();
        ordinary.apply_verified(&input, verified).unwrap();
        let original = Arc::new(input);
        let evidence = working
            .check_shared_original_input(&original, &cut, broker, None)
            .unwrap();
        let delivered = if sequence == 1 {
            Arc::new((*original).clone())
        } else {
            Arc::clone(&original)
        };
        let step = working.apply_verified_shared(&delivered, evidence).unwrap();
        assert!(std::ptr::eq(step.input(), delivered.as_ref()));
        assert_eq!(working.state().unwrap(), ordinary.state().unwrap());
        let account = ordinary.account_snapshot().unwrap();
        assert_eq!(working.account_snapshot().unwrap(), account);
        assert_eq!(
            working.position_order_book().unwrap()["economic_version"],
            account["economic_version"]
        );
    }
    let state = working.state().unwrap();
    assert_eq!(state["execution"]["perpetual"]["latest_mark"], "MARK-3");
    assert_eq!(
        state["execution"]["perpetual"]["last_disposition"],
        "DUPLICATE"
    );

    for (index, error) in [
        (0, "EXECUTION_INDEX_VISIBILITY"),
        (1, "EXECUTION_MARK_FUTURE"),
    ] {
        let mut late = inputs[index].clone();
        late["time"] = json!(late["time"].as_u64().unwrap() + 1);
        assert_eq!(
            working
                .check_original_input(&late, &cut, broker, None)
                .err()
                .unwrap()
                .0,
            error
        );
    }
    // 即使共享完全相同的原件，也不能跨工作态或执行前缀复用凭据。
    let original = Arc::new(inputs[0].clone());
    let mut issuer = open();
    let cut = issuer.perpetual_source_cut().unwrap();
    let issue = || {
        issuer
            .check_shared_original_input(&original, &cut, broker, None)
            .unwrap()
    };
    let mut foreign = open();
    foreign.position_order_book().unwrap();
    assert_eq!(
        foreign
            .apply_verified_shared(&original, issue())
            .unwrap_err()
            .0,
        "EXECUTION_MEMORY_ORIGINAL_OWNER"
    );
    assert_eq!(foreign.sequence(), 0);
    assert_eq!(
        foreign.position_order_book().unwrap_err().0,
        "MEMORY_SESSION_FAILED"
    );
    let stale = issue();
    let current = issue();
    issuer.apply_verified_shared(&original, current).unwrap();
    assert_eq!(
        issuer
            .apply_verified_shared(&original, stale)
            .unwrap_err()
            .0,
        "EXECUTION_MEMORY_ORIGINAL_OWNER"
    );
    assert_eq!(issuer.sequence(), 1);
    assert_eq!(
        issuer.account_snapshot().unwrap_err().0,
        "MEMORY_SESSION_FAILED"
    );
    let mut other = open();
    let mut changed = Arc::new(inputs[1].clone());
    let evidence = other
        .check_shared_original_input(
            &changed,
            &other.perpetual_source_cut().unwrap(),
            broker,
            None,
        )
        .unwrap();
    Arc::make_mut(&mut changed)["payload"]["fact"]["value"]["value"] = json!("31.00");
    assert_eq!(
        other
            .apply_verified_shared(&changed, evidence)
            .unwrap_err()
            .0,
        "EXECUTION_MEMORY_ORIGINAL_OWNER"
    );
    assert_eq!(other.sequence(), 0);
}

#[test]
fn paged_minute_sources_bind_the_original_configuration_and_visibility() {
    use onlyalpha_domain::execution_history::{EconomicPages, page_reference, record_array_digest};
    // 模拟时钟 07:56 至 07:59，采用夹具的整点资金费规则，窗口内没有结算槽。
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let mut config = sample["config"].clone();
    let input = &sample["inputs"][0];
    let end = input["time"].as_u64().unwrap();
    const MINUTE: u64 = 60_000_000_000;
    let start = end - 3 * MINUTE;
    let mut rows = Vec::new();
    for role in ["MARK", "INDEX"] {
        for i in 1..=3 {
            let mut fact = input["payload"]["fact"].clone();
            let at = OnlyTimestamp::from_unix_nanos((start + i * MINUTE).into())
                .to_datetime_exact()
                .unwrap()
                .to_string();
            let raw = format!("simulated,{role},{at}");
            let pin = digest(raw.as_bytes());
            fact["fact_id"] = json!(format!("{role}-{i}"));
            fact["kind"] = json!(role);
            fact["ts_event"] = json!(at);
            fact["ts_init"] = json!(at);
            fact["provider_evidence_id"] = fact["fact_id"].clone();
            fact["source_record_hash"] = json!(pin);
            rows.push(json!({"raw":raw,"raw_sha256":pin,"facts":[fact]}));
        }
    }
    config["minute_input_pin"] = json!("d".repeat(64));
    let scope =
        Scope::decode(&sample["inputs"][3]["payload"]["broker"]["record"]["scope"]).unwrap();
    let source = json!({"scope":scope.record()});
    let venue = broker::digest(&source);
    let broker = MemoryBroker::new(scope, &source, &venue, 64).unwrap();
    config["perpetual"]["execution_source_binding"] = json!(venue);
    let schedule = &sample["config"]["perpetual"]["funding_schedule"];
    config["perpetual"]["funding_replay"] = json!({
        "sample_start_ns":start, "sample_end_ns":end,
        "rule_segments":[{"start_ns":start,"end_ns":end,"schedule":schedule}]
    });
    config["perpetual"]["source_rows"] = json!(rows);
    config["perpetual"]["source_cut_sha256"] = json!(record_array_digest(&rows));
    let original = hash(&config);
    assert!(Components::new(config.clone()).is_err());
    config["perpetual"]["source_rows"] = EconomicPages::encode(rows.clone());
    let mut market = Components::new(config.clone()).unwrap();
    assert_eq!(market.configuration_fingerprint().unwrap(), original);
    let initial = market.margin_owner().unwrap().checkpoint();
    assert_eq!(initial["schema_version"], 3);
    assert_eq!(
        initial["config"]["minute_input_pin"],
        config["minute_input_pin"]
    );
    for limit in [0, 513] {
        let mut invalid = config.clone();
        invalid["margin_observation_capacity"] = json!(limit);
        assert_eq!(
            Components::new(invalid).err().unwrap().0,
            "EXECUTION_MARGIN_OBSERVATION_CAPACITY"
        );
    }
    for limit in [1, 512] {
        let mut explicit = config.clone();
        explicit["margin_observation_capacity"] = json!(limit);
        let limited = Components::new(explicit)
            .unwrap()
            .margin_owner()
            .unwrap()
            .checkpoint();
        assert_eq!(limited["schema_version"], 2);
        assert_eq!(limited["config"]["observation_capacity"], limit);
        assert!(limited["config"].get("minute_input_pin").is_none());
    }
    let scope = market.transcript_scope().unwrap();
    assert_eq!(
        scope["perpetual"]["source_rows"],
        page_reference(
            "configuration.perpetual.source_rows",
            &rows.iter().collect::<Vec<_>>()
        )
    );
    assert!(Components::new(scope.into_owned()).is_err());
    let mut applied = input.clone();
    applied["payload"]["fact"] = rows[2]["facts"][0].clone();
    market.checked_reference(&applied, "MARK").unwrap();
    applied["time"] = json!(end + 1);
    assert!(market.checked_reference(&applied, "MARK").is_err());
    market.enable_minute_marks().unwrap();
    for i in [0, 2, 0] {
        applied["time"] = json!(start + (i + 1) as u64 * MINUTE);
        applied["payload"]["fact"] = rows[i]["facts"][0].clone();
        market.apply_operation(&applied).unwrap();
    }
    let mut view = market.meta.as_ref().clone();
    assert_eq!(view["perpetual"]["last_disposition"], "DUPLICATE");
    assert_eq!(view["perpetual"]["latest_mark"], "MARK-3");
    assert_eq!(view["perpetual"]["marks"].as_object().unwrap().len(), 1);
    market.expand_minute_marks(&mut view).unwrap();
    assert_eq!(
        view["perpetual"]["marks"],
        json!({
            "MARK-1":rows[0]["facts"][0], "MARK-3":rows[2]["facts"][0]
        })
    );
    applied["payload"]["fact"]["value"]["value"] = json!("31.00");
    assert_eq!(
        market.apply_operation(&applied).unwrap_err().0,
        "EXECUTION_MARK_CONFLICT"
    );

    // 有限工作态只在查询完整状态时还原历史，完成后从实际交易事实还原相同的表。
    let pin = "d".repeat(64);
    let binding =
        json!({"configuration":original,"kernel_artifact":"a".repeat(64),"input_pin":pin});
    let mut working = WorkingState::for_run(config.clone(), &hash(&binding)).unwrap();
    let cut = working.perpetual_source_cut().unwrap();
    let mut inputs = Vec::new();
    for i in 0..3 {
        let time = start + (i as u64 + 1) * MINUTE;
        for index in [i + 3, i] {
            let fact = &rows[index]["facts"][0];
            let next = event(
                input,
                fact["kind"].as_str().unwrap(),
                json!({"schema_version":1,"fact":fact}),
                inputs.len() as u64 + 1,
                time,
            );
            apply_original(&mut working, next, &cut, &broker, &mut inputs);
        }
    }
    check_minute_evidence(&config, &hash(&binding), &broker, &inputs, &cut);
    let before = working.state().unwrap();
    assert_eq!(
        before["execution"]["perpetual"]["marks"]
            .as_object()
            .unwrap()
            .len(),
        3
    );
    let completed = working
        .finish_with_input_pages(
            &EconomicPages::encode(inputs),
            &binding,
            start as i64,
            end as i64,
            Some(&venue),
        )
        .unwrap();
    assert_eq!(completed.funding(), &json!({}));
    assert_eq!(completed.state(), &before);
    assert!(std::ptr::eq(completed.state(), completed.state()));
    rows[1]["facts"][0]["data_version"] = json!("wrong");
    config["perpetual"]["source_cut_sha256"] = json!(record_array_digest(&rows));
    config["perpetual"]["source_rows"] = EconomicPages::encode(rows);
    assert!(Components::new(config).is_err());
}

#[test]
fn reusing_perpetual_sources_and_margin_keeps_candidate_and_restore_isolation() {
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let (first, second) = (&sample["inputs"][0], &sample["inputs"][5]);
    let mark = &second["payload"]["fact"];
    let rate = &sample["inputs"][6]["payload"]["fact"];
    let raw = json!({"at":mark["ts_event"],"price":mark["value"]["value"],"rate":rate["rate"]})
        .to_string();
    let rows = json!([{"raw_sha256":digest(raw.as_bytes()),"raw":raw,"facts":[mark,rate]}]);
    let mut config = sample["config"].clone();
    config["perpetual"]["source_cut_sha256"] = json!(hash(&rows));
    config["perpetual"]["source_rows"] = rows;
    let mut config = Arc::new(config);
    let mut live = Components::new(Arc::clone(&config)).unwrap();
    assert_eq!(live.transcript_scope().unwrap().as_ref(), config.as_ref());
    let initial = live.checkpoint().unwrap();
    let cut = live.funding_cut().unwrap();
    assert!(cut.contains_same_row(mark, rate));
    assert!(Arc::ptr_eq(&cut, &live.funding_cut().unwrap()));
    let independent = WorkingState::for_run(Arc::clone(&config), &"a".repeat(64)).unwrap();
    let original = independent.perpetual_source_cut().unwrap();
    assert!(Arc::ptr_eq(
        &original,
        &independent.perpetual_source_cut().unwrap()
    ));
    assert!(!Arc::ptr_eq(&cut, &original));
    assert!(original.contains_same_row(mark, rate));
    let mut rejected = live.clone_data();
    live.apply_operation(first).unwrap();
    assert!(live.working_margin.is_some());
    let mut cold = live.clone_data();
    assert!(cold.working_margin.is_none());
    assert!(Arc::ptr_eq(&live.config, &cold.config));
    assert!(Arc::ptr_eq(&cut, &cold.funding_cut().unwrap()));

    // 前缀相同、且有已核实的估值状态时，篡改正文也必须走完整恢复并拒绝。
    let before = live.checkpoint().unwrap();
    rejected.apply_operation(first).unwrap();
    assert!(rejected.working_margin.is_some());
    Arc::make_mut(&mut rejected.meta)["margin_authority"]["capacity"] = json!(511);
    assert!(rejected.apply_operation(second).is_err());
    assert!(rejected.working_margin.is_none());
    assert_eq!(live.checkpoint().unwrap(), before);

    live.apply_operation(second).unwrap();
    cold.apply_operation(second).unwrap();
    assert_eq!(live.checkpoint().unwrap(), cold.checkpoint().unwrap());
    live.restore(&initial, &hash(&initial)).unwrap();
    assert_eq!(live.checkpoint().unwrap(), initial);
    assert!(live.working_margin.is_none());
    assert!(!Arc::ptr_eq(&cut, &live.funding_cut().unwrap()));
    Arc::make_mut(&mut config)["perpetual"]["source_rows"][0]["raw"] = json!("changed");
    assert!(Components::new(config).is_err());
}

#[test]
fn original_of_a_revised_mark_requires_exact_first_visibility() {
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let mut input = sample["inputs"][0].clone();
    let mut original = input["payload"]["fact"].clone();
    original["provider_evidence_id"] = json!("mark-original-row");
    original["source_record_hash"] = json!(digest(b"mark original"));
    let mut revised = original.clone();
    revised["fact_id"] = json!("mark-revised");
    revised["revision"] = json!(1);
    revised["ts_init"] = json!("2026-09-01T07:59:01Z");
    revised["value"]["value"] = json!("31.00");
    revised["provider_evidence_id"] = json!("mark-revised-row");
    revised["source_record_hash"] = json!(digest(b"mark revised"));
    let rows = json!([
        {"raw":"mark original","raw_sha256":original["source_record_hash"],"facts":[original]},
        {"raw":"mark revised","raw_sha256":revised["source_record_hash"],"facts":[revised]}
    ]);
    let mut configuration = sample["config"].clone();
    configuration["perpetual"]["source_cut_sha256"] = json!(hash(&rows));
    configuration["perpetual"]["source_rows"] = rows;
    let execution = Components::new(configuration).unwrap();
    let visible = input["time"].as_u64().unwrap();

    input["payload"]["fact"] = original;
    assert!(execution.checked_reference(&input, "MARK").is_ok());
    for time in [visible - 1, visible + 1] {
        input["time"] = json!(time);
        assert_eq!(
            execution.checked_reference(&input, "MARK").unwrap_err().0,
            "EXECUTION_MARK_FUTURE"
        );
    }
}

#[test]
fn cold_read_requires_all_ordinary_marks_in_first_visibility_order() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let template = &fixture["inputs"][0];
    let economic = template["time"].as_u64().unwrap();
    let initial = economic + 2_000_000_000;
    let visible = initial + 1_000_000_000;
    let terminal = visible + 1;
    let utc = |at: u64| {
        OnlyTimestamp::from_unix_nanos(at.into())
            .to_datetime_exact()
            .unwrap()
            .to_string()
    };
    let mut latest = template["payload"]["fact"].clone();
    latest["fact_id"] = json!("current-mark");
    latest["provider_evidence_id"] = json!("current-mark-row");
    latest["ts_event"] = json!(utc(initial));
    latest["ts_init"] = latest["ts_event"].clone();
    let historical = [
        ("earlier-mark", "earlier-reference", economic),
        ("later-mark", "later-reference", economic + 1_000_000_000),
    ]
    .map(|(id, evidence, at)| {
        let mut fact = template["payload"]["fact"].clone();
        fact["fact_id"] = json!(id);
        fact["provider_evidence_id"] = json!(evidence);
        fact["ts_event"] = json!(utc(at));
        fact["ts_init"] = json!(utc(visible));
        fact
    });
    let source_row = |mut facts: Vec<Value>| {
        let raw = json!(
            facts
                .iter()
                .map(|fact| json!({"at":fact["ts_event"],"price":fact["value"]["value"]}))
                .collect::<Vec<_>>()
        )
        .to_string();
        let hash = digest(raw.as_bytes());
        for fact in &mut facts {
            fact["source_record_hash"] = json!(hash);
        }
        json!({"raw_sha256":hash,"raw":raw,"facts":facts})
    };
    let scope =
        Scope::decode(&fixture["inputs"][3]["payload"]["broker"]["record"]["scope"]).unwrap();
    let source_binding = json!({"scope":scope.record()});
    let source_sha = broker::digest(&source_binding);
    let broker = MemoryBroker::new(scope, &source_binding, &source_sha, 64).unwrap();
    let kernel = "a".repeat(64);
    let pin = "b".repeat(64);
    let initial_ns = initial as i64;
    let terminal_ns = terminal as i64;
    type ReferenceCase<'a> = (&'a [(&'a str, u64)], Option<&'a str>);
    let cases: &[ReferenceCase<'_>] = &[
        (&[("earlier-mark", visible), ("later-mark", visible)], None),
        (
            &[("earlier-mark", visible)],
            Some("RESULT_FINITE_REFERENCE_MISSING"),
        ),
        (
            &[("earlier-mark", visible), ("later-mark", terminal)],
            Some("RESULT_FINITE_REFERENCE_VISIBILITY"),
        ),
        (
            &[("later-mark", visible), ("earlier-mark", visible)],
            Some("RESULT_FINITE_REFERENCE_ORDER"),
        ),
    ];
    for shared_row in [false, true] {
        let mut rows = vec![source_row(vec![latest.clone()])];
        if shared_row {
            // The original row order is independent of the canonical same-time order.
            rows.push(source_row(vec![
                historical[1].clone(),
                historical[0].clone(),
            ]));
        } else {
            rows.extend(historical.iter().map(|fact| source_row(vec![fact.clone()])));
        }
        let rows = json!(rows);
        let cut_bytes = serde_json::to_vec(&rows).unwrap();
        let cut_sha = digest(&cut_bytes);
        let cut = MarketSourceCut::read(&cut_bytes, &cut_sha).unwrap();
        let mut config = fixture["config"].clone();
        config["perpetual"]["source_rows"] = rows;
        config["perpetual"]["source_cut_sha256"] = json!(cut_sha);
        config["perpetual"]["execution_source_binding"] = json!(source_sha);
        let binding =
            json!({"configuration":hash(&config),"kernel_artifact":kernel,"input_pin":pin});
        let input = |fact_id, sequence, at| {
            event(
                template,
                "MARK",
                json!({"schema_version":1,"fact":cut.fact(fact_id).unwrap()}),
                sequence,
                at,
            )
        };

        for &(delivery, expected_error) in cases {
            let mut working = WorkingState::for_run(config.clone(), &pin).unwrap();
            let mut inputs = Vec::new();
            apply_original(
                &mut working,
                input("current-mark", 1, initial),
                &cut,
                &broker,
                &mut inputs,
            );
            let account = working.account_snapshot().unwrap();
            for (sequence, &(fact_id, at)) in (2..).zip(delivery) {
                apply_original(
                    &mut working,
                    input(fact_id, sequence, at),
                    &cut,
                    &broker,
                    &mut inputs,
                );
            }
            assert_eq!(working.account_snapshot().unwrap(), account);
            let completed = working
                .finish(&inputs, &binding, initial_ns, terminal_ns)
                .unwrap();
            let failure = crate::verify_finite_backtest_result(
                completed.result(),
                completed.account_checkpoint(),
                &config,
                &kernel,
                &pin,
                initial_ns,
                terminal_ns,
            )
            .err();
            assert_eq!(
                failure.as_ref().map(|error| error.0.as_str()),
                expected_error
            );
        }
    }
}

#[test]
fn same_slot_revision_stays_behind_a_funding_mark_with_later_source_order() {
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let paired_mark = &sample["inputs"][5]["payload"]["fact"];
    let funding = &sample["inputs"][6]["payload"]["fact"];
    let mut original = paired_mark.clone();
    original["fact_id"] = json!("ordinary-original");
    original["source_sequence"] = json!(49);
    original["revision"] = json!(0);
    original["provider_evidence_id"] = json!("ordinary-original-row");
    original["source_record_hash"] = json!(digest(b"original mark row"));
    let mut revision = original.clone();
    revision["fact_id"] = json!("ordinary-revision");
    revision["source_sequence"] = json!(51);
    revision["revision"] = json!(1);
    revision["ts_init"] = json!("2026-09-01T08:00:01Z");
    revision["provider_evidence_id"] = json!("ordinary-revision-row");
    revision["source_record_hash"] = json!(digest(b"revised mark row"));
    let mut rows = json!([
        {"raw":"original mark row","raw_sha256":original["source_record_hash"],"facts":[original]},
        {"raw":"funding row","raw_sha256":digest(b"funding row"),"facts":[paired_mark,funding]},
        {"raw":"revised mark row","raw_sha256":revision["source_record_hash"],"facts":[revision]}
    ]);
    for includes_revision in [true, false] {
        let mut config = sample["config"].clone();
        config["perpetual"]["source_cut_sha256"] = json!(hash(&rows));
        config["perpetual"]["source_rows"] = rows.clone();
        let mut execution = Components::new(config.clone()).unwrap();
        let base = crate::perpetual::mark_fact(&config, &original).unwrap();
        let exact = crate::perpetual::mark_fact(&config, paired_mark).unwrap();
        assert!(
            execution
                .mark_advances_current(&exact, Some(&base))
                .unwrap()
        );
        execution.record_perpetual_mark(&original, true).unwrap();
        execution.record_perpetual_mark(paired_mark, true).unwrap();
        if includes_revision {
            let latest = crate::perpetual::mark_fact(&config, &revision).unwrap();
            assert!(
                !execution
                    .mark_advances_current(&latest, Some(&exact))
                    .unwrap()
            );
            execution.record_perpetual_mark(&revision, false).unwrap();
        }
        let metadata = &execution.meta["perpetual"];
        assert_eq!(metadata["latest_mark"], json!(exact.fact_id()));
        crate::perpetual::validate_metadata(
            &config,
            execution.perpetual_market.as_deref().unwrap(),
            metadata,
        )
        .unwrap();
        rows.as_array_mut().unwrap().pop();
    }
}

#[test]
fn short_fill_above_reserved_margin_keeps_original_observation_and_allows_cancel() {
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let inputs = sample["inputs"].as_array().unwrap();
    let mark = &inputs[0]["payload"]["fact"];
    let raw = json!({"at":mark["ts_event"],"price":mark["value"]["value"]}).to_string();
    let rows = json!([{"raw_sha256":digest(raw.as_bytes()),"raw":raw,"facts":[mark]}]);
    let bytes = serde_json::to_vec(&rows).unwrap();
    let source_sha = digest(&bytes);
    let cut = MarketSourceCut::read(&bytes, &source_sha).unwrap();
    let template = &inputs[3]["payload"]["broker"]["record"];
    let scope = Scope::decode(&template["scope"]).unwrap();
    let binding = json!({"scope":scope.record()});
    let binding_sha = broker::digest(&binding);
    let mut config = sample["config"].clone();
    config["initial_cash"] = json!("100.00000000");
    config["capitals"]["cluster"] = json!("100.00000000");
    config["perpetual"]["source_rows"] = rows;
    config["perpetual"]["source_cut_sha256"] = json!(source_sha);
    config["perpetual"]["execution_source_binding"] = json!(binding_sha);
    // Keep fee constant so the price improvement specifically exceeds the initial margin hold.
    config["perpetual"]["fee_catalog"]["schedules"][0]["rules"][1]["terms"][0] =
        json!({"kind":"RATE","basis":"CONTRACTS","amount":"0.05"});
    let mut working = WorkingState::for_run(config, &"b".repeat(64)).unwrap();
    let mut broker = MemoryBroker::new(scope.clone(), &binding, &binding_sha, 64).unwrap();
    broker.set_connection(broker::Connection::Ready);
    broker.set_health(true, true, true);
    let mut applied = Vec::new();
    apply_original(&mut working, inputs[0].clone(), &cut, &broker, &mut applied);
    let now = inputs[0]["time"].as_u64().unwrap();
    let mut payload = inputs[1]["payload"].clone();
    let order = payload["order"].as_str().unwrap().to_owned();
    let request = &mut payload["request"];
    request["side"] = json!("SELL");
    request["quantity"]["value"] = json!("1");
    request["price"]["value"] = json!("100.00");
    request["execution_intent"]["side"] = json!("SELL");
    request["execution_intent"]["position_side"] = json!("SHORT");
    let request = request.clone();
    let admit = event(&inputs[1], "ADMIT", payload, 2, now + 1);
    working.apply(&admit).unwrap();
    let admitted = working.order("cluster", &order).unwrap();
    let command = BrokerCommand::decode(&json!({"schema_version":1,"scope":scope.record(),
        "operation":"SUBMIT","command_id":"short-risk","order":order,
        "client":admitted["client_order_id"]["value"],"request":request}))
    .unwrap();
    broker
        .dispatch(&Admission(&working), &mut RecordedVenue, &command)
        .unwrap();
    let submitted = event(
        &inputs[1],
        "SUBMISSION",
        json!({"schema_version":1,"order":order,"outcome":"DISPATCHED"}),
        3,
        now + 2,
    );
    working.apply(&submitted).unwrap();
    let venue = "short-venue";
    let ack = observation(
        template,
        "ACCEPTED",
        json!({"order":order,"venue":venue}),
        1,
        now + 3,
    );
    broker.ingest(std::slice::from_ref(&ack)).unwrap();
    let accept = event(
        &inputs[1],
        "ACCEPT",
        observation_payload(&order, &ack),
        4,
        now + 3,
    );
    apply_original(&mut working, accept, &cut, &broker, &mut applied);

    let mut fill = inputs[4]["payload"]["broker"]["record"]["payload"]["fill"].clone();
    fill["venue_order_id"]["value"] = json!(venue);
    fill["quantity"]["value"] = json!("1");
    fill["price"]["value"] = json!("120.00");
    fill["reference_price"]["value"] = json!("120.00");
    fill["ts_event"]["unix_nanos"] = json!(now + 4);
    fill["ts_init"]["unix_nanos"] = json!(now + 4);
    let trade = observation(
        template,
        "TRADE",
        json!({"order":order,"fill":fill}),
        2,
        now + 4,
    );
    broker.ingest(std::slice::from_ref(&trade)).unwrap();
    let input = event(
        &inputs[1],
        "FILL",
        observation_payload(&order, &trade),
        5,
        now + 4,
    );
    let evidence = working
        .check_original_input(&input, &cut, &broker, None)
        .unwrap();
    let before = working.state().unwrap();
    assert_eq!(
        working.account_snapshot().unwrap()["reserved_margin"],
        "20.00000000"
    );
    let error = working.apply_verified(&input, evidence).err().unwrap();
    assert_eq!(error.0, "EXECUTION_PERPETUAL_RECONCILING");
    assert_eq!(working.sequence(), 4);
    assert_eq!(working.state().unwrap(), before);
    assert_eq!(
        broker
            .original()
            .observed(trade.identity())
            .unwrap()
            .fact()
            .record(),
        trade.record()
    );

    let cancel = event(
        &inputs[1],
        "CANCEL",
        json!({"schema_version":1,"order":order,"request_id":"cancel-short","reason":"unapplied trade"}),
        6,
        now + 5,
    );
    working.apply(&cancel).unwrap();
    assert_eq!(
        working.order("cluster", &order).unwrap()["status"],
        "PENDING_CANCEL"
    );
    assert_eq!(
        working.account_snapshot().unwrap()["reserved_margin"],
        "20.00000000"
    );
}

#[test]
fn a_partial_linear_close_releases_only_after_the_original_terminal_prefix_is_applied() {
    linear_close_with_funding(false);
}

#[test]
fn a_late_boundary_mark_settles_funding_without_replacing_the_current_mark() {
    linear_close_with_funding(true);
}

fn linear_close_with_funding(late_boundary_mark: bool) {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let inputs = fixture["inputs"].as_array().unwrap();
    let mut mark_open = inputs[0].clone();
    mark_open["payload"]["fact"]["value"]["value"] = json!("100.00");
    let initial_mark = &mark_open["payload"]["fact"];
    let mark_bytes =
        json!({"at":initial_mark["ts_event"],"price":initial_mark["value"]["value"]}).to_string();
    let mut mark_funding = inputs[5].clone();
    mark_funding["payload"]["fact"]["value"]["value"] = json!("110.00");
    let mut funding = inputs[6].clone();
    let funding_boundary = crate::funding_boundary(&funding["payload"]["fact"]).unwrap();
    let funding_bytes =
        json!({"at":mark_funding["payload"]["fact"]["ts_event"],"price":"110.00","rate":"0.001"})
            .to_string();
    let funding_sha = digest(funding_bytes.as_bytes());
    mark_funding["payload"]["fact"]["source_record_hash"] = json!(funding_sha);
    funding["payload"]["fact"]["source_record_hash"] = json!(funding_sha);
    funding["time"] = json!(funding_boundary + 1);
    funding["runtime_sequence"] = json!(7);
    let mut rows = json!([
        {"raw_sha256":digest(mark_bytes.as_bytes()),"raw":mark_bytes,"facts":[initial_mark]},
        {"raw_sha256":funding_sha,"raw":funding_bytes,"facts":[mark_funding["payload"]["fact"],funding["payload"]["fact"]]}
    ]);
    let mut valuation_mark = mark_funding.clone();
    let mut conflicting_mark = None;
    if late_boundary_mark {
        let current = &mut valuation_mark["payload"]["fact"];
        current["fact_id"] = json!("mark-51");
        current["revision"] = json!(0);
        current["source_sequence"] = json!(51);
        current["provider_evidence_id"] = json!("source-row-8");
        current["ts_event"] = json!("2026-09-01T08:00:00.000001Z");
        current["ts_init"] = current["ts_event"].clone();
        current["value"]["value"] = json!("130.00");
        let raw = json!({"at":current["ts_event"],"price":"130.00"}).to_string();
        let raw_sha = digest(raw.as_bytes());
        current["source_record_hash"] = json!(raw_sha);
        rows.as_array_mut()
            .unwrap()
            .push(json!({"raw_sha256":raw_sha,"raw":raw,"facts":[current]}));
        valuation_mark["time"] = json!(funding_boundary + 1_000);
        let mut conflict = valuation_mark["payload"]["fact"].clone();
        conflict["fact_id"] = json!("mark-51-conflict");
        // Exercise the lower-level conflict check outside the completed cold-read window.
        conflict["ts_init"] = json!("2026-09-01T08:00:01Z");
        conflict["provider_evidence_id"] = json!("source-row-8-conflict");
        conflict["value"]["value"] = json!("131.00");
        let raw = json!({"at":conflict["ts_event"],"price":"131.00"}).to_string();
        let raw_sha = digest(raw.as_bytes());
        conflict["source_record_hash"] = json!(raw_sha);
        rows.as_array_mut()
            .unwrap()
            .push(json!({"raw_sha256":raw_sha,"raw":raw,"facts":[conflict]}));
        conflicting_mark = Some(event(
            &valuation_mark,
            "MARK",
            json!({"schema_version":1,"fact":conflict}),
            7,
            funding_boundary + 1_000_000_000,
        ));

        let received = json!("2026-09-01T08:00:00.000003Z");
        mark_funding["payload"]["fact"]["ts_init"] = received.clone();
        funding["payload"]["fact"]["ts_init"] = received;
        funding["payload"]["mark_fact"] = mark_funding["payload"]["fact"].clone();
        funding["time"] = json!(funding_boundary + 3_000);
        rows[1]["facts"] = json!([funding["payload"]["mark_fact"], funding["payload"]["fact"]]);
    }
    let source = serde_json::to_vec(&rows).unwrap();
    let source_sha = digest(&source);
    let cut = MarketSourceCut::read(&source, &source_sha).unwrap();
    let accepted_template = &inputs[3]["payload"]["broker"]["record"];
    let fill_template = &inputs[4]["payload"]["broker"]["record"]["payload"]["fill"];
    let scope = Scope::decode(&accepted_template["scope"]).unwrap();
    let source_binding = json!({"scope":scope.record()});
    let binding_sha = broker::digest(&source_binding);
    let mut config = fixture["config"].clone();
    let settle = json!({"schema_version":1,"code":"USDT","precision":8,"currency_type":"CRYPTO"});
    config["initial_cash"] = json!("100.00000000");
    config["capitals"]["cluster"] = json!("100.00000000");
    config["currency"] = settle.clone();
    config["instruments"][0]["multiplier"] = json!("0.5");
    config["perpetual"]["currency"] = settle;
    config["perpetual"]["multiplier"] = json!("0.5");
    config["perpetual"]["margin_segments"][0]["initial_slope"] = json!("0.2");
    config["perpetual"]["margin_segments"][0]["maintenance_slope"] = json!("0.1");
    for schedule in config["perpetual"]["fee_catalog"]["schedules"]
        .as_array_mut()
        .unwrap()
    {
        schedule["scope"]["currency"] = json!("USDT");
        for rule in schedule["rules"].as_array_mut().unwrap() {
            if rule["id"] == "taker" {
                rule["terms"][0] = json!({"kind":"RATE","basis":"CONTRACTS","amount":"0.05"});
            }
        }
    }
    let mut policy: Value = serde_json::from_str(
        config["perpetual"]["compiled_policy_json"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    policy["settlement_currency"] = json!("USDT");
    policy["contract_multiplier"] = json!("0.5");
    policy["margin_segments"] = config["perpetual"]["margin_segments"].clone();
    let policy_body = policy.to_string();
    let policy_sha = digest(policy_body.as_bytes());
    let rules = OnlyStaticLimitRules::from_compiled_policy_json(&policy_body, &policy_sha).unwrap();
    config["perpetual"]["compiled_policy_json"] = json!(policy_body);
    config["perpetual"]["policy_fingerprint"] = json!(policy_sha);
    config["perpetual"]["limit_rules"] = rules.to_record();
    config["perpetual"]["limit_rules_fingerprint"] = json!(rules.content_fingerprint());
    config["perpetual"]["source_rows"] = rows;
    config["perpetual"]["source_cut_sha256"] = json!(source_sha);
    config["perpetual"]["execution_source_binding"] = json!(binding_sha);
    let kernel = "a".repeat(64);
    let pin = "b".repeat(64);
    let binding = json!({"configuration":hash(&config),"kernel_artifact":kernel,"input_pin":pin});
    let first_time = inputs[0]["time"].as_u64().unwrap();

    for (leg, open_side, close_side, funding_amount, after_partial, unrealized, final_cash) in [
        (
            "LONG",
            "BUY",
            "SELL",
            "-0.11000000",
            "109.74000000",
            "5.00000000",
            "104.69000000",
        ),
        (
            "SHORT",
            "SELL",
            "BUY",
            "0.11000000",
            "89.96000000",
            "-5.00000000",
            "94.91000000",
        ),
    ] {
        let mut broker =
            MemoryBroker::new(scope.clone(), &source_binding, &binding_sha, 512).unwrap();
        broker.set_connection(broker::Connection::Ready);
        broker.set_health(true, true, true);
        let mut working = WorkingState::for_run(config.clone(), &pin).unwrap();
        let mut applied = Vec::new();
        apply_original(&mut working, mark_open.clone(), &cut, &broker, &mut applied);
        let mut funding_history = None;

        for (opening, side, order_number, start, broker_sequence, quantity, fill_quantity, price) in [
            (true, open_side, 1, 2, 1, "2", "2", "100.00"),
            (false, close_side, 2, 8, 3, "2", "1", "120.00"),
            (false, close_side, 3, 13, 6, "1", "1", "90.00"),
        ] {
            let start = start + u64::from(late_boundary_mark && !opening);
            let order = format!("runtime-ORDER-{order_number:06}");
            let venue = format!("venue-{order_number}");
            let command_id = format!("submit-{order_number}");
            let mut payload = inputs[1]["payload"].clone();
            payload["order"] = json!(order);
            payload["policy_fingerprint"] = json!(policy_sha);
            let request = &mut payload["request"];
            request["request_id"]["value"] = json!(format!("request-{order_number}"));
            let effect = if opening { "OPEN" } else { "CLOSE" };
            request["side"] = json!(side);
            request["offset"] = json!(effect);
            request["price"]["value"] = json!(price);
            request["quantity"]["value"] = json!(quantity);
            request["execution_intent"]["side"] = json!(side);
            request["execution_intent"]["position_effect"] = json!(effect);
            request["execution_intent"]["position_side"] = json!(leg);
            request["execution_intent"]["exposure_constraint"] =
                json!(if opening { "NONE" } else { "REDUCE_ONLY" });
            let request = request.clone();
            let base_time = if opening {
                first_time
            } else {
                funding["time"].as_u64().unwrap()
            };
            let admission = event(&inputs[1], "ADMIT", payload, start, base_time + start);
            working.apply(&admission).unwrap();
            applied.push(admission);
            let snapshot = working.order("cluster", &order).unwrap();
            let command = BrokerCommand::decode(&json!({"schema_version":1,"scope":scope.record(),
                "operation":"SUBMIT","command_id":command_id,"order":order,
                "client":snapshot["client_order_id"]["value"],"request":request}))
            .unwrap();
            broker
                .dispatch(&Admission(&working), &mut RecordedVenue, &command)
                .unwrap();

            let submitted = event(
                &inputs[1],
                "SUBMISSION",
                json!({"schema_version":1,"order":order,"outcome":"DISPATCHED"}),
                start + 1,
                base_time + start + 1,
            );
            working.apply(&submitted).unwrap();
            applied.push(submitted);
            let ack = observation(
                accepted_template,
                "ACCEPTED",
                json!({"order":order,"venue":venue}),
                broker_sequence,
                base_time + start + 2,
            );
            broker.ingest(std::slice::from_ref(&ack)).unwrap();
            let accepted = event(
                &inputs[1],
                "ACCEPT",
                observation_payload(&order, &ack),
                start + 2,
                base_time + start + 2,
            );
            apply_original(&mut working, accepted, &cut, &broker, &mut applied);
            assert_eq!(
                working.position_order_book().unwrap()["active_order_ids"],
                json!([order])
            );

            let fill_at = base_time + start + 3;
            let mut fill = fill_template.clone();
            fill["order_id"]["value"] = json!(order);
            fill["venue_order_id"]["value"] = json!(venue);
            fill["trade_id"]["value"] = json!(format!("trade-{order_number}"));
            fill["venue_trade_id"]["value"] = json!(format!("venue-trade-{order_number}"));
            fill["quantity"]["value"] = json!(fill_quantity);
            fill["price"]["value"] = json!(price);
            fill["reference_price"]["value"] = json!(price);
            fill["ts_event"]["unix_nanos"] = json!(fill_at);
            fill["ts_init"]["unix_nanos"] = json!(fill_at);
            fill["external_event_id"] = json!(format!("fill-{order_number}"));
            fill["external_sequence"] = json!(broker_sequence + 1);
            let trade = observation(
                accepted_template,
                "TRADE",
                json!({"order":order,"fill":fill}),
                broker_sequence + 1,
                fill_at,
            );
            broker.ingest(std::slice::from_ref(&trade)).unwrap();
            let trade_input = event(
                &inputs[1],
                "FILL",
                observation_payload(&order, &trade),
                start + 3,
                fill_at,
            );
            if opening {
                apply_original(&mut working, trade_input, &cut, &broker, &mut applied);
                assert_eq!(
                    working.account_snapshot().unwrap()["occupied_margin"],
                    "20.00000000"
                );
                let mut book = working.position_order_view().unwrap();
                assert_eq!(book["active_order_ids"], json!([]));
                apply_original(
                    &mut working,
                    valuation_mark.clone(),
                    &cut,
                    &broker,
                    &mut applied,
                );
                let account = working.account_snapshot().unwrap();
                assert_ne!(book["economic_version"], account["economic_version"]);
                book["economic_version"] = account["economic_version"].clone();
                assert_eq!(working.position_order_book().unwrap(), &book);
                assert_eq!(
                    account["maintenance_required"],
                    if late_boundary_mark {
                        "13.00000000"
                    } else {
                        "11.00000000"
                    }
                );
                if let Some(conflict) = &conflicting_mark {
                    let before = working.state().unwrap();
                    let rejected = working.check_original_input(conflict, &cut, &broker, None);
                    assert_eq!(rejected.err().unwrap().0, "EXECUTION_MARK_STALE");
                    assert_eq!(working.state().unwrap(), before);
                }
                let visible = funding["time"].as_u64().unwrap();
                let mut history = SourceHistory::new(
                    scope.clone(),
                    &source_binding,
                    &binding_sha,
                    Some((funding_boundary, visible)),
                )
                .unwrap();
                let clock = json!(["CLOCK", fill_at]);
                let link = source_fact_link("", &trade, &json!(fill_at));
                let step = source_step_digest(&binding_sha, 1, &clock, 1, &link, None);
                history
                    .accept_step(
                        SourceStep {
                            sequence: 1,
                            previous: &binding_sha,
                            input: &clock,
                            fact_count: 1,
                            hash: &step,
                            protocol_hash: None,
                        },
                        [Ok((trade.clone(), json!(fill_at)))],
                    )
                    .unwrap();
                history.observe(&trade).unwrap();
                let clock = json!(["CLOCK", visible]);
                let closure = source_step_digest(&step, 2, &clock, 0, "", None);
                history
                    .accept_step(
                        SourceStep {
                            sequence: 2,
                            previous: &step,
                            input: &clock,
                            fact_count: 0,
                            hash: &closure,
                            protocol_hash: None,
                        },
                        std::iter::empty(),
                    )
                    .unwrap();
                if late_boundary_mark {
                    let before = working.state().unwrap();
                    let mut forged = funding.clone();
                    forged["payload"]["mark_fact"]["provider_evidence_id"] = json!("wrong-row");
                    let rejected =
                        working.check_original_input(&forged, &cut, &broker, Some(&history));
                    assert_eq!(rejected.err().unwrap().0, "EXECUTION_SOURCE_ORIGINAL");

                    let mut early = funding.clone();
                    early["time"] = json!(funding_boundary + 2_000);
                    let rejected =
                        working.check_original_input(&early, &cut, &broker, Some(&history));
                    assert_eq!(rejected.err().unwrap().0, "EXECUTION_FUNDING_FUTURE");
                    assert_eq!(working.state().unwrap(), before);
                }
                let original = working
                    .check_original_input(&funding, &cut, &broker, Some(&history))
                    .unwrap();
                working.apply_verified(&funding, original).unwrap();
                applied.push(funding.clone());
                let state = working.state().unwrap();
                assert_eq!(
                    state["ledger"]["ledgers"]["cluster"]["snapshot"]["funding"],
                    funding_amount
                );
                let account = working.account_snapshot().unwrap();
                assert_eq!(
                    account["maintenance_required"],
                    if late_boundary_mark {
                        "13.00000000"
                    } else {
                        "11.00000000"
                    }
                );
                if late_boundary_mark {
                    assert_eq!(
                        account["unrealized_pnl"],
                        if leg == "LONG" {
                            "30.00000000"
                        } else {
                            "-30.00000000"
                        }
                    );
                    assert_eq!(account["occupied_margin"], "20.00000000");
                    let repeated =
                        event(&funding, "FUNDING", funding["payload"].clone(), 8, visible);
                    let original = working
                        .check_original_input(&repeated, &cut, &broker, Some(&history))
                        .unwrap();
                    working.apply_verified(&repeated, original).unwrap();
                    applied.push(repeated);
                    assert_eq!(working.account_snapshot().unwrap(), account);
                    assert_eq!(working.state().unwrap()["ledger"], state["ledger"]);
                }
                funding_history = Some(history);
                continue;
            }

            if order_number == 3 {
                apply_original(&mut working, trade_input, &cut, &broker, &mut applied);
                let flat = working.account_snapshot().unwrap();
                assert_eq!(flat["occupied_margin"], "0.00000000");
                assert_eq!(flat["maintenance_required"], "0.00000000");
                assert_eq!(flat["cash"], final_cash);
                continue;
            }

            let terminal_at = fill_at + 1;
            let terminal = observation(
                accepted_template,
                "CANCELLED",
                json!({"order":order,"venue":venue,"reason":"","filled":"1","filled_quote":"120"}),
                5,
                terminal_at,
            );
            broker.ingest(std::slice::from_ref(&terminal)).unwrap();
            let terminal_input = event(
                &inputs[1],
                "TERMINAL",
                observation_payload(&order, &terminal),
                start + 4,
                terminal_at,
            );
            let before = working.state().unwrap();
            let blocked = working.check_original_input(&terminal_input, &cut, &broker, None);
            assert_eq!(blocked.err().unwrap().0, "BROKER_TERMINAL_PREFIX_UNPROVEN");
            assert_eq!(working.state().unwrap(), before);
            apply_original(&mut working, trade_input, &cut, &broker, &mut applied);
            let partial = working.state().unwrap();
            assert_eq!(partial["position"]["reservations"][0]["remaining"], "1");
            assert_eq!(
                working.position_order_book().unwrap()["active_order_ids"],
                json!([order])
            );
            let partial_account = working.account_snapshot().unwrap();
            assert_eq!(partial_account["occupied_margin"], "10.00000000");
            assert_eq!(
                partial_account["maintenance_required"],
                if late_boundary_mark {
                    "6.50000000"
                } else {
                    "5.50000000"
                }
            );
            assert_eq!(
                partial_account["unrealized_pnl"],
                match (late_boundary_mark, leg) {
                    (true, "LONG") => "15.00000000",
                    (true, "SHORT") => "-15.00000000",
                    _ => unrealized,
                }
            );
            apply_original(&mut working, terminal_input, &cut, &broker, &mut applied);
            assert_eq!(
                working.position_order_book().unwrap()["active_order_ids"],
                json!([])
            );
            let completed = working.state().unwrap();
            assert_eq!(completed["position"]["reservations"][0]["remaining"], "0");
            assert_eq!(
                working.account_snapshot().unwrap()["occupied_margin"],
                "10.00000000"
            );
            assert_eq!(working.account_snapshot().unwrap()["cash"], after_partial);
        }
        let mut replay = WorkingState::for_run(config.clone(), &pin).unwrap();
        for input in &applied {
            if matches!(input["op"].as_str(), Some("ADMIT" | "SUBMISSION")) {
                replay.apply(input).unwrap();
            } else {
                let original = replay
                    .check_original_input(input, &cut, &broker, funding_history.as_ref())
                    .unwrap();
                replay.apply_verified(input, original).unwrap();
            }
        }
        assert_eq!(replay.state().unwrap(), working.state().unwrap());
        let initial_ns = first_time as i64;
        let final_ns = applied.last().unwrap()["time"].as_i64().unwrap();
        let completed = working
            .finish(&applied, &binding, initial_ns, final_ns)
            .unwrap();
        assert_eq!(completed.state(), &replay.state().unwrap());
        assert_eq!(completed.account_checkpoint()["schema_version"], 5);
        assert_eq!(
            completed.account_checkpoint()["state"],
            completed.state()["account"]
        );
        let verified = crate::verify_finite_backtest_result(
            completed.result(),
            completed.account_checkpoint(),
            &config,
            &kernel,
            &pin,
            initial_ns,
            final_ns,
        )
        .unwrap();
        assert_eq!(verified.equity_points(), completed.equity_points());
        assert_eq!(completed.result()["execution"]["trade_count"], 3);
        assert_eq!(verified.closed_cycles()["cluster"], 1);
        if late_boundary_mark {
            let mut tampered = completed.result().clone();
            let funding_row = tampered["facts"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|row| row["input"]["op"] == "FUNDING")
                .unwrap();
            funding_row["input"]["payload"]["mark_fact"]["value"]["value"] = json!("131.00");
            funding_row["transaction"] = json!(format!("ETX-{}", hash(&funding_row["input"])));
            let rejected = crate::verify_finite_backtest_result(
                &tampered,
                completed.account_checkpoint(),
                &config,
                &kernel,
                &pin,
                initial_ns,
                final_ns,
            );
            assert_eq!(rejected.err().unwrap().0, "EXECUTION_SOURCE_ORIGINAL");
        }
    }
}
