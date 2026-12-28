use super::*;
use crate::trading::backtest::{
    CompletedCallbackBacktest, CompletionError, FillQuantum, PlaybackLimit,
};
use crate::trading::memory_run as fixture;
use crate::{OnlyAlphaRuntime, RunConfiguration};
use onlyalpha_broker_virtual::CompletedMemoryVenue;
use onlyalpha_domain::{
    instrument::OnlyInstrument,
    value::{OnlyCurrency, OnlyMoney},
};
use onlyalpha_strategy::callback::CallbackStrategy;

struct Run {
    fixture: fixture::Fixture,
    policy: fixture::Policy,
    completed: CompletedCallbackBacktest,
}

impl Run {
    fn new(cash: &str, denied: bool) -> Self {
        let fixture = fixture::parts(cash, denied, &["1.00", "5.00", "8.00"]);
        let policy = fixture::Policy {
            cfg: fixture.policy.cfg.clone(),
            denied,
        };
        let completed = fixture.run().unwrap();
        assert_eq!(
            completed.session().economic_result()["execution"]["trade_count"],
            if denied { 0 } else { 1 }
        );
        Self {
            fixture,
            policy,
            completed,
        }
    }

    fn verify(
        &self,
        facts: &[Value],
        economic: &Value,
        curve: &[Value],
        points: &[Value],
        venue: &CompletedMemoryVenue,
    ) -> Result<(), Error> {
        super::super::verify_callback_backtest(
            &self.fixture.request(),
            &self.policy,
            self.completed.execution_binding(),
            self.completed.binding(),
            &facts.iter().collect::<Vec<_>>(),
            &curve.iter().collect::<Vec<_>>(),
            economic,
            points,
            self.completed.baseline(),
            venue,
        )
    }
}

fn next_open_configuration(f: &fixture::Fixture) -> RunConfiguration {
    let currency = &f.spec.configuration.record()["currency"];
    let mut instrument = serde_json::from_str::<Value>(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap()["record"]
        .clone();
    instrument["quote_currency"] = currency.clone();
    instrument["settlement_currency"] = currency.clone();
    let cash = OnlyMoney::new(
        "100.00".parse().unwrap(),
        OnlyCurrency::from_record(currency).unwrap(),
    )
    .unwrap();
    let scope = Scope::backtest(
        &"engine".parse().unwrap(),
        &"runtime".parse().unwrap(),
        &"gateway".parse().unwrap(),
        &"account".parse().unwrap(),
        &"a".repeat(64),
    )
    .unwrap();
    RunConfiguration::next_open_cash_backtest(
        &scope,
        &OnlyInstrument::from_record(&instrument).unwrap(),
        &cash,
        &f.spec.cluster.parse().unwrap(),
        &cash,
        &f.strategy.definition,
    )
    .unwrap()
}

#[test]
fn next_open_cash_requires_whole_fill_and_rejects_fill_quantum() {
    let f = fixture::parts("100.00", false, &["1.00", "5.00", "8.00"]);
    let policy = hash(&f.policy.binding());
    let unit = OnlyQuantity::new("1".parse().unwrap(), 0).unwrap();
    let original = &f.spec.configuration;
    assert_eq!(original.record()["schema_version"], 2);
    let allowed = FillQuantum::new(original, &policy, &unit).unwrap();
    assert_eq!(allowed.policy(), policy);
    let contract = allowed.contract(&"b".repeat(64)).unwrap();
    assert_eq!(contract["model_fingerprint"], allowed.fingerprint());
    assert_eq!(
        contract["model"]["configuration_fingerprint"],
        original.fingerprint()
    );

    let finite = next_open_configuration(&f);
    let before = finite.record().clone();
    let finite_policy = fixture::Policy {
        cfg: before.clone(),
        denied: false,
    };
    assert_eq!(before["schema_version"], 5);
    assert_eq!(before["account_checkpoint_version"], 6);
    assert_eq!(
        FillQuantum::new(&finite, &hash(&finite_policy.binding()), &unit)
            .unwrap_err()
            .0,
        "BACKTEST_REPLAY_FILL_QUANTUM"
    );
    assert_eq!(finite.record(), &before);
    assert_eq!(finite.fingerprint(), hash(&before));
}

#[test]
fn playback_limits_require_exact_owner_errors_and_original_budgets() {
    use PlaybackLimit::*;
    const BYTES: usize = 128 * 1024 * 1024;
    for (limit, maximum, code) in [
        (OrderCommandBytes, 32_768, "ORDER_COMMAND_BOUND"),
        (
            BindingBytes,
            BYTES,
            "BACKTEST_REPLAY_BINDING_BYTES_EXCEEDED",
        ),
    ] {
        assert_eq!(limit.maximum(), maximum);
        assert_eq!(
            PlaybackLimit::from_execution(&Error(code.into())),
            Some(limit)
        );
        for other in [format!("{code}_OTHER"), format!("source: {code}")] {
            assert_eq!(PlaybackLimit::from_execution(&Error(other)), None);
        }
    }
    assert_eq!(CompletionDepth.maximum(), 127);
    assert_eq!(CompletionMembers.maximum(), 65_536);
    for code in [
        "MEMORY_EXECUTION_ALLOCATION",
        "MEMORY_EXECUTION_BYTES_EXCEEDED",
        "MEMORY_EXECUTION_FACTS_EXCEEDED",
        "BACKTEST_REPLAY_VIRTUAL_MEMORY_BUDGET",
        "BACKTEST_REPLAY_PLAYBACK_BYTES_EXCEEDED",
        "BROKER_MEMORY_BUDGET",
        "BACKTEST_REPLAY_BROKER_MEMORY_BUDGET",
        "VIRTUAL_MEMORY_BUDGET",
        "BACKTEST_REPLAY_VIRTUAL_MEMORY_FAILED",
        "BACKTEST_REPLAY_ORDER_COMMAND_BOUND",
        "ACCOUNT_TECHNICAL_COMMAND_LIMIT",
        "POSITION_TECHNICAL_COMMAND_LIMIT",
        "BACKTEST_REPLAY_JSON_RESOURCE_LIMIT",
        "BACKTEST_REPLAY_MEMORY_BUDGET",
        "BACKTEST_REPLAY_FINITE_BASELINE",
    ] {
        let error = Error(code.into());
        assert_eq!(PlaybackLimit::from_execution(&error), None);
        assert!(matches!(
            CompletionError::from(error),
            CompletionError::Evidence(Error(message)) if message == code
        ));
    }
}

#[test]
fn playback_bytes_include_frozen_inputs_events_and_close_markers_before_append() {
    use super::super::playback::{
        append_playback_record, charge_playback_bytes, playback_input_bytes,
    };

    let (f, _) = next_open_fixture(&["1.00", "5.00", "8.00"], None);
    let run = f.run().unwrap();
    let event = run
        .execution_facts()
        .iter()
        .find(|row| row["family"] == "OPEN" && row["body"]["status"] == "FILLED")
        .unwrap();
    let close = run.close_curve().last().unwrap();
    let marker = json!({
        "bar_start_ns":close["bar_start_ns"], "bar_end_ns":close["bar_end_ns"],
        "execution_prefix":close["execution_prefix"]
    });
    let size = |row: &Value| serde_json::to_vec(row).unwrap().len();
    let mut bytes = playback_input_bytes(&f.inputs, true).unwrap();
    let input_bytes: usize = f.inputs.records().iter().map(|v| size(&v.record())).sum();
    assert_eq!(bytes, input_bytes);
    let mut events = Vec::new();
    let mut curve = Vec::new();
    append_playback_record(&mut bytes, &mut events, event.clone(), true).unwrap();
    append_playback_record(&mut bytes, &mut curve, marker.clone(), true).unwrap();
    assert_eq!(bytes, input_bytes + size(event) + size(&marker));

    let maximum = 128 << 20;
    for (row, prefix) in [(event, events), (&marker, curve)] {
        let length = size(row);
        for total in [maximum - 1, maximum, maximum + 1] {
            let mut used = total - length;
            let mut old = used;
            let mut records = prefix.clone();
            append_playback_record(&mut used, &mut records, row.clone(), true).unwrap();
            assert_eq!(used, total);
            assert_eq!(records.len(), prefix.len() + 1);
            assert_eq!(records.last(), Some(row));
            assert_eq!(
                charge_playback_bytes(&mut old, row, false).is_ok(),
                total <= maximum
            );
        }
        let before = usize::MAX - length + 1;
        let mut used = before;
        let mut records = prefix.clone();
        let error = append_playback_record(&mut used, &mut records, row.clone(), true).unwrap_err();
        assert_eq!(error.0, "BACKTEST_REPLAY_PLAYBACK_OVERFLOW");
        assert!(!error.is_admission_rejection());
        assert_eq!(PlaybackLimit::from_execution(&error), None);
        assert_eq!(used, before);
        assert_eq!(records, prefix);
    }
}

#[test]
fn completion_counts_each_node_across_records_and_rejects_overflow() {
    use super::super::completion::check_shape;
    let old = 8 << 20;
    let mut nodes = old - 1;
    check_shape(&json!([{}, 1]), 0, &mut nodes, false).unwrap();
    assert_eq!(nodes, old + 2);
    let mut overflow = usize::MAX;
    assert!(matches!(
        check_shape(&Value::Null, 0, &mut overflow, false),
        Err(CompletionError::Evidence(_))
    ));
    assert_eq!(overflow, usize::MAX);
}

#[test]
fn execution_binding_charges_exact_compact_bytes_before_hashing() {
    let mut f = fixture::parts("100.00", false, &["1.00", "5.00", "8.00"]);
    let configuration = next_open_configuration(&f);
    f.spec.policy_settings["execution"] = configuration.record().clone();
    f.policy.cfg = configuration.record().clone();
    let bind = |resolver: &Value| {
        ExecutionBinding::new(
            &configuration,
            &f.spec.policy_settings,
            f.spec.initial_ns,
            &f.spec.cluster,
            resolver,
            &f.venue,
            &f.panel,
        )
    };
    let mut resolver = f.policy.binding();
    resolver["controlled_parameter"] = json!("");
    let overhead = onlyalpha_json::compact_len(bind(&resolver).unwrap().record());
    let limit = PlaybackLimit::BindingBytes;
    let maximum = limit.maximum();
    // 先测空字符串的真实封装开销。未转义的 ASCII 每个字符恰占一个字节。
    resolver["controlled_parameter"] = Value::String("x".repeat(maximum + 1 - overhead));
    for size in [maximum + 1, maximum, maximum - 1] {
        let Value::String(parameter) = &mut resolver["controlled_parameter"] else {
            unreachable!()
        };
        parameter.truncate(size - overhead);
        let result = bind(&resolver);
        if size > maximum {
            let error = result.expect_err("oversize execution binding");
            assert_eq!(error.0, "BACKTEST_REPLAY_BINDING_BYTES_EXCEEDED");
            assert_eq!(PlaybackLimit::from_execution(&error), Some(limit));
        } else {
            let binding = result.unwrap();
            assert_eq!(onlyalpha_json::compact_len(binding.record()), size);
            assert_eq!(binding.fingerprint().len(), 64);
        }
    }
}

// 受控模型的额外报价明细单独绑定。保留原场所、委托、成交与金额，走正常回调和复算。
struct QuotedEvidence {
    policy: fixture::Policy,
    evidence: Value,
    binding: Value,
}

impl NextOpenPolicy for QuotedEvidence {
    fn binding(&self) -> Value {
        self.binding.clone()
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        let mut quote = self
            .policy
            .analytical_entry_quote(price, quantity, context)?;
        quote["policy_fingerprint"] = json!(hash(&self.binding));
        quote["controlled_evidence"] = self.evidence.clone();
        Ok(quote)
    }

    fn admission(&self, order: &Value, price: &OnlyPrice, context: &Value) -> Result<Value, Error> {
        self.policy.admission(order, price, context)
    }

    fn fill(
        &self,
        order: &Value,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        self.policy.fill(order, price, quantity, context)
    }
}

fn next_open_fixture(prices: &[&str], evidence: Option<&Value>) -> (fixture::Fixture, Value) {
    let mut f = fixture::parts("100.00", false, prices);
    f.spec.configuration = next_open_configuration(&f);
    f.spec.policy_settings["execution"] = f.spec.configuration.record().clone();
    f.policy.cfg = f.spec.configuration.record().clone();
    let mut binding = f.policy.binding();
    if let Some(evidence) = evidence {
        binding["controlled_evidence_sha256"] = json!(hash(evidence));
    }
    let execution = ExecutionBinding::new(
        &f.spec.configuration,
        &f.spec.policy_settings,
        f.spec.initial_ns,
        &f.spec.cluster,
        &binding,
        &f.venue,
        &f.panel,
    )
    .unwrap();
    let definition = f.strategy.definition.fingerprint();
    f.spec.binding = RunBinding::for_callback(
        &f.spec.configuration,
        &"b".repeat(64),
        &f.inputs.fingerprint(),
        definition,
        definition,
        f.strategy.execution_fingerprint(),
    )
    .unwrap()
    .with_execution_fingerprint(execution.fingerprint())
    .unwrap();
    (f, binding)
}

fn check_quoted_evidence(evidence: Value, expected: Option<PlaybackLimit>) {
    let (f, binding) = next_open_fixture(&["1.00", "5.00", "8.00"], Some(&evidence));
    let policy = || QuotedEvidence {
        policy: fixture::Policy {
            cfg: f.policy.cfg.clone(),
            denied: false,
        },
        evidence: evidence.clone(),
        binding: binding.clone(),
    };
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime
        .backtest_callback(f.request(), Box::new(policy()))
        .unwrap();
    task.run(|_, _| Ok(())).unwrap();
    let completed = task.finish().unwrap();
    assert_eq!(
        completed.baseline()["entry_fee_quote"]["controlled_evidence"],
        evidence
    );
    assert_eq!(
        completed.session().economic_result()["execution"]["trade_count"],
        1
    );
    let result = completed.completion_bytes();
    if let Some(limit) = expected {
        assert!(matches!(
            result,
            Err(CompletionError::Limit { limit: actual, maximum })
                if actual == limit && maximum == limit.maximum()
        ));
        // 接收端也须在核对其余必填字段之前拒绝相同的超限子树，不能据此证明执行端越限。
        let partial = json!({"causal_evidence":{"baseline":completed.baseline()}});
        let error = runtime
            .verify_callback_completion(
                &f.request(),
                &policy(),
                &onlyalpha_json::compact_bytes(&partial),
            )
            .err()
            .unwrap();
        assert_eq!(error.0, "BACKTEST_REPLAY_JSON_RESOURCE_LIMIT");
        assert_eq!(PlaybackLimit::from_execution(&error), None);
        return;
    }
    let bytes = result.unwrap();
    let proof = runtime
        .verify_callback_completion(&f.request(), &policy(), &bytes)
        .unwrap();
    assert_eq!(proof.causal_evidence()["baseline"], *completed.baseline());
    assert_eq!(proof.economic_result()["final_account"]["cash"], "67.00");
    assert_eq!(proof.economic_result()["final_account"]["fees"], "1.00");
    assert_eq!(proof.execution_facts(), completed.execution_facts());
}

#[test]
fn callback_completion_enforces_exact_quote_member_limit() {
    let limit = PlaybackLimit::CompletionMembers;
    let maximum = limit.maximum();
    for count in [maximum - 1, maximum, maximum + 1] {
        let fields = (0..count).map(|i| (i.to_string(), Value::Null)).collect();
        check_quoted_evidence(Value::Object(fields), (count > maximum).then_some(limit));
    }
}

#[test]
fn callback_completion_enforces_exact_quote_container_depth() {
    // 正文、因果证据、基线、报价占四层。最深处允许标量，空容器同样会占一层。
    let limit = PlaybackLimit::CompletionDepth;
    let maximum = limit.maximum();
    let nested = |depth, leaf| (4..depth).fold(leaf, |value, _| Value::Array(vec![value]));
    for depth in [maximum - 1, maximum, maximum + 1] {
        check_quoted_evidence(
            nested(depth, Value::Null),
            (depth > maximum).then_some(limit),
        );
    }
    check_quoted_evidence(nested(maximum, json!([])), Some(limit));
}

#[test]
fn opening_requires_the_first_observed_acceptance_and_trade_verbatim() {
    let sample = Run::new("100.00", false);
    let run = &sample.completed;
    for index in [0, 1] {
        let mut facts = run.execution_facts().to_vec();
        let opening = facts
            .iter_mut()
            .find(|row| row["family"] == "OPEN" && row["body"]["status"] == "FILLED")
            .unwrap();
        let retained = &mut opening["body"]["venue_facts"][index];
        let original = Fact::decode(retained).unwrap();
        retained["update_id"] = json!("OTHER-OBSERVATION");
        let changed = Fact::decode(retained).unwrap();
        assert_eq!(original.identity(), changed.identity());
        assert_eq!(original.fingerprint(), changed.fingerprint());
        assert_ne!(original.record(), changed.record());
        assert_eq!(
            sample
                .verify(
                    &facts,
                    run.session().economic_result(),
                    run.close_curve(),
                    run.session().equity_points(),
                    run.venue()
                )
                .unwrap_err()
                .0,
            "BACKTEST_REPLAY_FINITE_OPEN"
        );
    }
    for denied in [false, true] {
        let sample = Run::new("100.00", denied);
        let run = &sample.completed;
        let verify = |facts: &[Value]| {
            sample.verify(
                facts,
                run.session().economic_result(),
                run.close_curve(),
                run.session().equity_points(),
                run.venue(),
            )
        };
        verify(run.execution_facts()).unwrap();
        let status = if denied { "REJECTED" } else { "FILLED" };
        let index = run
            .execution_facts()
            .iter()
            .position(|row| row["family"] == "OPEN" && row["body"]["status"] == status)
            .unwrap();
        for key in [
            "signal",
            "opening",
            "execution_price",
            "schema_version",
            if denied {
                "reason"
            } else {
                "economic_evidence"
            },
            "extra",
        ] {
            let mut facts = run.execution_facts().to_vec();
            let body = facts[index]["body"].as_object_mut().unwrap();
            if key != "extra" {
                assert!(body.remove(key).is_some());
            }
            body.insert("extra".into(), Value::Null);
            assert!(verify(&facts).is_err(), "{status} accepted {key}");
        }
        if !denied {
            let mut facts = run.execution_facts().to_vec();
            let originals = facts[index]["body"]["venue_facts"].as_array_mut().unwrap();
            originals.swap(0, 1);
            assert!(verify(&facts).is_err());
            let originals = facts[index]["body"]["venue_facts"].as_array_mut().unwrap();
            originals.swap(0, 1);
            originals.push(originals[1].clone());
            assert!(verify(&facts).is_err());
        }
    }
}

#[test]
fn economic_fill_requires_its_own_original_even_when_both_transcripts_agree() {
    let sample = Run::new("100.00", false);
    let run = &sample.completed;
    let mut facts = run.execution_facts().to_vec();
    let mut economic = run.session().economic_result().clone();
    let accepted = facts
        .iter()
        .find(|row| row["body"]["input"]["op"] == "ACCEPT")
        .unwrap()["body"]["input"]["broker_record"]
        .clone();
    let body = &mut facts
        .iter_mut()
        .find(|row| row["body"]["input"]["op"] == "FILL")
        .unwrap()["body"];
    assert_eq!(
        body["input"]["broker_record"]["payload"]["order"],
        accepted["payload"]["order"]
    );
    body["input"]["broker_record"] = accepted;
    body["transaction"] = json!(format!("ETX-{}", hash(&body["input"])));
    let index = body["sequence"].as_u64().unwrap() as usize - 1;
    economic["facts"][index]["input"] = body["input"].clone();
    economic["facts"][index]["transaction"] = body["transaction"].clone();
    assert_eq!(
        sample
            .verify(
                &facts,
                &economic,
                run.close_curve(),
                run.session().equity_points(),
                run.venue()
            )
            .unwrap_err()
            .0,
        "BACKTEST_REPLAY_FINITE_EXECUTION_RELATION"
    );
}

#[test]
fn close_curve_and_equity_points_must_match_the_replayed_account() {
    let sample = Run::new("100.00", false);
    let run = &sample.completed;
    let mut curve = run.close_curve().to_vec();
    let mut points = run.session().equity_points().to_vec();
    for row in curve.iter_mut().chain(&mut points) {
        row["nav"] = json!("12345.00");
    }
    assert_eq!(
        sample
            .verify(
                run.execution_facts(),
                run.session().economic_result(),
                &curve,
                &points,
                run.venue()
            )
            .unwrap_err()
            .0,
        "BACKTEST_REPLAY_FINITE_ECONOMIC_REPLAY"
    );
}

#[test]
fn next_open_retained_economics_checks_commands_baseline_and_protocol() {
    for (prices, trades) in [(["1.00", "1.00", "1.00"], 0), (["1.00", "5.00", "8.00"], 1)] {
        let (f, _) = next_open_fixture(&prices, None);
        let run = f.run().unwrap();
        let mut body: Value = serde_json::from_slice(&run.completion_bytes().unwrap()).unwrap();
        assert_eq!(body["economic_result"]["execution"]["trade_count"], trades);
        let verify = |record: &Value| {
            let proof = &record["causal_evidence"];
            let frozen = &proof["execution_binding"];
            let first = &proof["source"]["steps"][2]["action"];
            assert_eq!(
                first["bar_start"].as_i64().unwrap().to_string(),
                frozen["policy_settings"]["policy"]["start_ns"]
            );
            OnlyAlphaRuntime::verify_retained_next_open(
                &proof["run"],
                frozen,
                &record["economic_result"],
                &proof["account_checkpoint"],
                proof["equity_points"].as_array().unwrap(),
                &proof["baseline"],
                &first["open"],
                proof["protocol_records"].as_array().unwrap(),
            )
        };
        verify(&body).unwrap();
        let proof = &body["causal_evidence"];
        let check_source = |source: &Value| {
            onlyalpha_broker::source_recovery::verify_next_open_source(
                source,
                proof["execution_binding"]["venue"]["source"]
                    .as_str()
                    .unwrap(),
                &proof["protocol"],
                proof["protocol_records"].as_array().unwrap(),
            )
        };
        check_source(&proof["source"]).unwrap();
        let mut source = proof["source"].clone();
        source["steps"][0]["action"]["open"]["value"] = json!("2.00");
        assert!(check_source(&source).is_err());
        if trades == 1 {
            let mut other_run = body.clone();
            other_run["causal_evidence"]["run"]["callback_execution"] = json!("0".repeat(64));
            assert!(verify(&other_run).is_err());
            let mut changed = body.clone();
            changed["causal_evidence"]["baseline"]["final_equity"] = json!("500.00");
            assert!(verify(&changed).is_err());
        }
        body["causal_evidence"]["account_checkpoint"]["state"]["snapshot"]["cash"] =
            json!("500.00");
        body["economic_result"]["runtime_performance"]["account_checkpoint"] =
            json!(hash(&body["causal_evidence"]["account_checkpoint"]));
        assert!(verify(&body).is_err());
    }
}

#[test]
fn next_open_completion_rejects_one_changed_fill_close_or_equity_point_with_unchanged_totals() {
    let prices = ["1.00", "5.00", "8.00", "1.00", "1.00", "4.00"];
    let bytes = {
        let (f, _) = next_open_fixture(&prices, None);
        f.run().unwrap().completion_bytes().unwrap()
    };
    let (reopened, _) = next_open_fixture(&prices, None);
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let verify = |body: &[u8]| {
        runtime.verify_callback_completion(&reopened.request(), &reopened.policy, body)
    };
    let proof = verify(&bytes).unwrap();
    let result = proof.economic_result();
    assert_eq!(result["scope"]["schema_version"], 5);
    assert_eq!(result["scope"]["account_checkpoint_version"], 6);
    // 受控样本买入 4 × 8，按 1 收盘时净值 71，卖出 4 × 4。两笔各收 1。
    assert_eq!(result["execution"]["trade_count"], 2);
    assert_eq!(result["final_account"]["cash"], "82.00");
    assert_eq!(result["final_account"]["fees"], "2.00");
    let fill = proof
        .execution_facts()
        .iter()
        .position(|row| row["family"] == "OPEN" && row["body"]["status"] == "FILLED")
        .unwrap();
    let trade = &proof.execution_facts()[fill]["body"]["venue_facts"][1];
    assert_eq!(trade["kind"], "TRADE");
    assert_eq!(trade["payload"]["fill"]["price"]["value"], "8.00");
    let curve = proof.close_curve();
    assert_eq!(curve.len(), 5);
    assert_eq!(curve[2]["nav"], "71.00");
    let points = proof.causal_evidence()["equity_points"].as_array().unwrap();
    // 选一个未被任一收盘直接引用的中间权益点，必须由完整账户复演发现差异。
    let point = (1..points.len() - 1)
        .find(|&i| {
            curve
                .iter()
                .all(|row| row["account_sequence"] != points[i]["account_sequence"])
        })
        .unwrap();
    let original = onlyalpha_json::parse_record(&bytes, bytes.len()).unwrap();
    for (path, replacement, expected) in [
        (
            format!("/execution_facts/{fill}/body/venue_facts/1/payload/fill/price/value"),
            "8.05",
            "BACKTEST_REPLAY_FINITE_OPEN",
        ),
        (
            "/close_curve/2/nav".to_owned(),
            "71.01",
            "BACKTEST_REPLAY_FINITE_CLOSE_CURVE",
        ),
        (
            format!("/causal_evidence/equity_points/{point}/nav"),
            "100.01",
            "BACKTEST_REPLAY_FINITE_ECONOMIC_REPLAY",
        ),
    ] {
        let mut changed = original.clone();
        let field = changed.pointer_mut(&path).unwrap();
        assert_ne!(field.as_str().unwrap(), replacement);
        *field = json!(replacement);
        assert_eq!(&changed["economic_result"], result);
        assert_eq!(
            changed["close_curve"][curve.len() - 1],
            curve[curve.len() - 1]
        );
        assert_eq!(
            changed["causal_evidence"]["equity_points"][points.len() - 1],
            points[points.len() - 1]
        );
        let error = verify(&onlyalpha_json::compact_bytes(&changed))
            .err()
            .unwrap();
        assert_eq!(error.0, expected, "{path}");
        assert_eq!(PlaybackLimit::from_execution(&error), None);
    }
    // 两份完整输入必须各自存在并相符。即使同步改写并重新签摘要，也要从开盘事实重推。
    let events = original["execution_facts"].as_array().unwrap();
    let index = events
        .iter()
        .rposition(|e| e["body"]["input"]["op"] == "FILL")
        .unwrap();
    let seq = events[index]["body"]["sequence"].as_u64().unwrap() as usize - 1;
    assert!(seq > 0);
    assert_eq!(proof.execution_facts(), events);
    for case in ["absent", "null", "other", "both", "economic"] {
        let mut altered = original.clone();
        let body = &mut altered["execution_facts"][index]["body"];
        match case {
            "absent" => {
                body.as_object_mut().unwrap().remove("input");
            }
            "null" => body["input"] = Value::Null,
            "other" => body["input"] = result["facts"][seq - 1]["input"].clone(),
            "both" => {
                body["input"]["time"] = json!(0);
                body["transaction"] = json!(format!("ETX-{}", hash(&body["input"])));
                let replacement = body.clone();
                let fact = &mut altered["economic_result"]["facts"][seq];
                fact["input"] = replacement["input"].clone();
                fact["transaction"] = replacement["transaction"].clone();
            }
            "economic" => altered["economic_result"]["facts"][seq]["input"] = Value::Null,
            _ => unreachable!(),
        }
        let failure = verify(&onlyalpha_json::compact_bytes(&altered))
            .err()
            .unwrap();
        assert_eq!(
            failure.0, "BACKTEST_REPLAY_FINITE_EXECUTION_RELATION",
            "{case}"
        );
    }
    // 经济明细也必须逐行对应。仅修改成交副本，保留已复演的执行事实和账户总数。
    for case in [
        "missing",
        "reordered",
        "extra",
        "unknown",
        "transaction",
        "input",
        "top",
    ] {
        let mut changed = original.clone();
        let result = &mut changed["economic_result"];
        let trades = result["trades"].as_array_mut().unwrap();
        assert_eq!(trades.len(), 2);
        match case {
            "missing" => {
                trades.pop();
            }
            "reordered" => trades.swap(0, 1),
            "extra" => trades.push(trades[0].clone()),
            "unknown" => trades[0]["unexpected"] = Value::Null,
            "transaction" => trades[0]["transaction"] = trades[1]["transaction"].clone(),
            "input" => trades[0]["input"] = trades[1]["input"].clone(),
            "top" => result["unexpected"] = Value::Null,
            _ => unreachable!(),
        }
        assert_eq!(result["facts"], original["economic_result"]["facts"]);
        assert_eq!(
            result["final_account"],
            original["economic_result"]["final_account"]
        );
        let error = verify(&onlyalpha_json::compact_bytes(&changed))
            .err()
            .unwrap();
        assert_eq!(error.0, "BACKTEST_REPLAY_FINITE_ECONOMIC_REPLAY", "{case}");
    }
    assert_eq!(verify(&bytes).unwrap().digest(), proof.digest());
}

#[test]
fn empty_broker_protocol_still_requires_the_frozen_venue() {
    let sample = Run::new("100.00", true);
    let run = &sample.completed;
    let other = Run::new("200.00", true);
    assert!(run.venue().protocol_records().is_empty());
    assert!(other.completed.venue().protocol_records().is_empty());
    assert_ne!(
        run.execution_binding().record()["venue"]["source"],
        other.completed.execution_binding().record()["venue"]["source"]
    );
    assert_eq!(
        sample
            .verify(
                run.execution_facts(),
                run.session().economic_result(),
                run.close_curve(),
                run.session().equity_points(),
                other.completed.venue()
            )
            .unwrap_err()
            .0,
        "BACKTEST_REPLAY_FINITE_VENUE_BINDING"
    );
}

#[test]
fn callback_completion_round_trip_requires_the_original_window_and_policy() {
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let prices = ["1.00", "5.00", "8.00", "1.00", "1.00", "4.00"];
    for denied in [false, true] {
        let fixture = fixture::parts("100.00", denied, &prices);
        let first = fixture.run().unwrap();
        let bytes = first.completion_bytes().unwrap();
        // 按完整对象独立构造协议原文，防止发送和接收两端同时漏字段或改写顺序。
        let venue = first.venue();
        let (trace, _) = venue.spot_source_trace().unwrap();
        let original = json!({
            "schema_version": 1,
            "execution_facts": first.execution_facts(),
            "economic_result": first.session().economic_result(),
            "close_curve": first.close_curve(),
            "causal_evidence": {
                "run": first.binding().record(),
                "execution_binding": first.execution_binding().record(),
                "baseline": first.baseline(),
                "account_checkpoint": first.session().account_checkpoint(),
                "equity_points": first.session().equity_points(),
                "protocol": venue.protocol(),
                "source": onlyalpha_json::parse_record(&trace, trace.len()).unwrap(),
                "protocol_records": venue.protocol_records().iter().map(onlyalpha_broker::Record::record).collect::<Vec<_>>(),
            }
        });
        assert_eq!(
            bytes,
            onlyalpha_json::encode_record(&original, bytes.len()).unwrap()
        );
        // 接管方从头装配输入、回调和模拟账户。
        let reopened = fixture::parts("100.00", denied, &prices);
        let proof = runtime
            .verify_callback_completion(&reopened.request(), &reopened.policy, &bytes)
            .unwrap();
        assert_eq!(proof.digest(), onlyalpha_execution::digest(&bytes));
        assert_eq!(proof.binding().record(), first.binding().record());
        assert_eq!(proof.execution_facts(), first.execution_facts());
        assert_eq!(proof.close_curve(), first.close_curve());
        assert_eq!(proof.close_curve().len(), 5);
        assert_eq!(proof.economic_result(), first.session().economic_result());
        assert_eq!(
            proof.economic_result()["final_account"]["cash"],
            if denied { "100.00" } else { "82.00" }
        );
        assert_eq!(
            proof.economic_result()["execution"]["trade_count"],
            if denied { 0 } else { 2 }
        );
        assert_eq!(proof.causal_evidence()["baseline"], *first.baseline());
        for at in [0, 1, bytes.len() - 1, bytes.len()] {
            let mut altered = bytes.clone();
            altered.insert(at, b' ');
            let failure = runtime
                .verify_callback_completion(&reopened.request(), &reopened.policy, &altered)
                .err()
                .unwrap();
            assert_eq!(failure.0, "BACKTEST_REPLAY_CALLBACK_COMPLETION_BINDING");
        }
        assert_eq!(bytes, reopened.run().unwrap().completion_bytes().unwrap());
        let changed = fixture::parts("100.00", !denied, &prices);
        assert!(
            runtime
                .verify_callback_completion(&changed.request(), &changed.policy, &bytes)
                .is_err()
        );
        let suffix = fixture::parts(
            "100.00",
            denied,
            &["1.00", "5.00", "8.00", "1.00", "1.00", "7.00"],
        );
        assert!(
            runtime
                .verify_callback_completion(&suffix.request(), &suffix.policy, &bytes)
                .is_err()
        );
    }
}

#[test]
fn callback_completion_requires_the_exact_baseline_emitted_by_playback() {
    let sample = Run::new("100.00", false);
    let bytes = sample.completed.completion_bytes().unwrap();
    let mut altered = onlyalpha_json::parse_record(&bytes, bytes.len()).unwrap();
    let baseline = &mut altered["causal_evidence"]["baseline"];
    // 首笔报价 4 × 5，费用 1，末根按 4 × 8 估值。正确的派生数也不能擅自加进原件。
    assert_eq!(baseline["initial_equity"], "100.00");
    assert_eq!(baseline["final_equity"], "111.00");
    baseline["net_pnl"] = json!("11.00");
    baseline["return_since_start"] = json!("0.11000000");
    let changed = onlyalpha_json::compact_bytes(&altered);
    assert!(
        OnlyAlphaRuntime::new()
            .unwrap()
            .verify_callback_completion(&sample.fixture.request(), &sample.policy, &changed)
            .is_err()
    );
}

#[test]
fn callback_completion_charges_nested_json_work_before_playback() {
    let sample = Run::new("100.00", false);
    let nested = format!(
        "{}\"{}\"{}",
        "[".repeat(80),
        "a".repeat(8192),
        "]".repeat(80)
    );
    assert!(onlyalpha_json::parse_record(nested.as_bytes(), nested.len()).is_ok());
    let error = OnlyAlphaRuntime::new()
        .unwrap()
        .verify_callback_completion(&sample.fixture.request(), &sample.policy, nested.as_bytes())
        .err()
        .expect("the nested record must exceed the work budget before field matching");
    assert_eq!(error.0, "BACKTEST_REPLAY_JSON_RESOURCE_LIMIT");
}

#[test]
fn callback_completion_enforces_exact_parser_work_budget() {
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let f = fixture::parts("100.00", false, &["1.00", "5.00", "8.00"]);
    // 读取长度 n 的原文，再读 63 层单项数组及末端字符串。每层去掉前后两个括号，
    // 总费用 n + sum(n - 2k, k=0..63) = 65n - 4032。与 64n 的差恰为 -1、0、1。
    for n in [4031, 4032, 4033] {
        let input = format!(
            "{}\"{}\"{}",
            "[".repeat(63),
            "a".repeat(n - 128),
            "]".repeat(63)
        );
        assert_eq!(input.len(), n);
        let error = runtime
            .verify_callback_completion(&f.request(), &f.policy, input.as_bytes())
            .err()
            .unwrap();
        assert_eq!(
            error.0,
            if n > 4032 {
                "BACKTEST_REPLAY_JSON_RESOURCE_LIMIT"
            } else {
                "BACKTEST_REPLAY_FIELDS"
            }
        );
        assert_eq!(PlaybackLimit::from_execution(&error), None);
    }
}

#[test]
fn callback_completion_counts_streamed_bytes_and_refuses_overflow() {
    use super::super::completion::Counted;
    use std::io::{Write, sink};
    let previous = 128 << 20;
    for end in [previous - 1, previous, previous + 1, usize::MAX] {
        let mut writer = Counted {
            out: sink(),
            length: end - 3,
            diagnostic: None,
            exceeded: false,
        };
        writer.write_all(b"[1]").unwrap();
        assert_eq!(writer.length, end);
        if end == usize::MAX {
            assert!(writer.write_all(b"x").is_err());
            assert_eq!(writer.length, usize::MAX);
            assert!(!writer.exceeded);
        }
    }
}

#[test]
fn callback_completion_charges_the_exact_encoded_length() {
    use std::io::{self, Write};

    struct FailsAfterPrefix<'a>(&'a mut [u8]);
    impl Write for FailsAfterPrefix<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            self.0.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let f = fixture::parts("100.00", false, &["1.00", "5.00", "8.00"]);
    let result = f.run().unwrap();
    let bytes = result.completion_bytes().unwrap();
    let size = bytes.len();
    for maximum in [
        0,
        1,
        size / 2,
        size - 1,
        size,
        size + 1,
        65_535,
        65_536,
        65_537,
    ] {
        let mut written = vec![];
        let encoded = result.encode_completion(&mut written, Some(maximum));
        if size <= maximum {
            assert_eq!(encoded.unwrap(), size);
            assert_eq!(written, bytes);
        } else {
            assert!(
                matches!(encoded,Err(CompletionError::Limit {limit:PlaybackLimit::DiagnosticBytes,maximum:actual}) if actual==maximum)
            );
            assert!(written.len() <= maximum && bytes.starts_with(&written));
        }
    }
    // 原文恰好能写完时，写入端分配失败也不能作为诊断超限或交接依据。
    for limit in [None, Some(size)] {
        let mut prefix = [0; 8];
        let error = result
            .encode_completion(FailsAfterPrefix(&mut prefix), limit)
            .unwrap_err();
        assert!(matches!(error, CompletionError::Evidence(_)));
        assert_eq!(prefix, bytes[..prefix.len()]);
        assert!(
            OnlyAlphaRuntime::new()
                .unwrap()
                .verify_callback_completion(&f.request(), &f.policy, &prefix)
                .is_err()
        );
    }
    #[cfg(feature = "completion-diagnostic")]
    {
        assert_eq!(CompletedCallbackBacktest::DIAGNOSTIC_BYTES, 65_536);
        assert_eq!(
            result.write_diagnostic_completion(std::io::sink()).is_ok(),
            size <= 65_536
        );
    }
    assert_eq!(result.completion_bytes().unwrap(), bytes);
}

#[test]
fn callback_completion_requires_exact_bytes_and_eof() {
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let f = fixture::parts("100.00", false, &["1.00", "5.00", "8.00"]);
    let mut input = f.run().unwrap().completion_bytes().unwrap();
    runtime
        .verify_callback_completion(&f.request(), &f.policy, &input)
        .unwrap();
    // 在规范原字节上追加同值键，避免构造 JSON 对象时覆盖已有字段。
    let mut duplicate = input.strip_suffix(b"}").unwrap().to_vec();
    duplicate.extend_from_slice(br#","schema_version":1}"#);
    let error = runtime
        .verify_callback_completion(&f.request(), &f.policy, &duplicate)
        .err()
        .unwrap();
    assert_eq!(error.0, "BACKTEST_REPLAY_JSON_DUPLICATE_KEY");
    assert_eq!(PlaybackLimit::from_execution(&error), None);
    for extra in [b' ', 0, b'}'] {
        input.push(extra);
        let error = runtime
            .verify_callback_completion(&f.request(), &f.policy, &input)
            .err()
            .unwrap();
        assert_eq!(PlaybackLimit::from_execution(&error), None);
        input.pop();
    }
    input.pop();
    assert!(
        runtime
            .verify_callback_completion(&f.request(), &f.policy, &input)
            .is_err()
    );
}

#[test]
fn callback_completion_rejects_resealed_content_and_causality_changes() {
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let sample = Run::new("100.00", false);
    let bytes = sample.completed.completion_bytes().unwrap();
    let original = onlyalpha_json::parse_record(&bytes, bytes.len()).unwrap();
    let rejects = |body: &[u8]| {
        assert!(
            runtime
                .verify_callback_completion(&sample.fixture.request(), &sample.policy, body)
                .is_err()
        );
    };
    rejects(&[]);
    rejects(&bytes[..bytes.len() - 1]);
    rejects(&[bytes.as_slice(), b" "].concat());
    for path in [
        "/economic_result/final_account/cash",
        "/close_curve/0/nav",
        "/causal_evidence/baseline/final_equity",
        "/causal_evidence/account_checkpoint",
        "/causal_evidence/run/input_pin",
        "/causal_evidence/execution_binding/venue/source",
        "/causal_evidence/protocol/head",
        "/causal_evidence/protocol_records/0/event/intent/transaction",
        "/causal_evidence/source/steps/0/action/open/value",
        "/causal_evidence/source/steps/0/dispatch",
        "/causal_evidence/source/head",
        "/causal_evidence/source/protocol_head",
        "/causal_evidence/source/application_order",
    ] {
        let mut forged = original.clone();
        let field = forged.pointer_mut(path).unwrap_or_else(|| panic!("{path}"));
        *field = if field.as_str().is_some_and(|value| value.len() == 64) {
            json!("a".repeat(64))
        } else {
            json!("999.00")
        };
        let data = onlyalpha_json::compact_bytes(&forged);
        let digest = onlyalpha_execution::digest(&data);
        assert_ne!(digest, onlyalpha_execution::digest(&bytes), "{path}");
        rejects(&data);
    }
    for path in [
        "/execution_facts",
        "/close_curve",
        "/causal_evidence/source/steps",
        "/causal_evidence/protocol_records",
    ] {
        let mut forged = original.clone();
        forged
            .pointer_mut(path)
            .unwrap()
            .as_array_mut()
            .unwrap()
            .swap(0, 1);
        rejects(&onlyalpha_json::compact_bytes(&forged));
        let mut truncated = original.clone();
        truncated
            .pointer_mut(path)
            .unwrap()
            .as_array_mut()
            .unwrap()
            .pop()
            .unwrap();
        rejects(&onlyalpha_json::compact_bytes(&truncated));
    }

    // 原件封装的两个链头都可以重算。只比较摘要会放过错误的末次确认和终止时钟。
    for change_ack in [true, false] {
        let mut forged = original.clone();
        let evidence = &mut forged["causal_evidence"];
        if change_ack {
            let last = evidence["protocol_records"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap();
            assert_eq!(last["event"]["kind"], "ACK");
            last["event"]["receipt"]["payload_hash"] = json!("b".repeat(64));
            last.as_object_mut().unwrap().remove("hash");
            let changed = json!(onlyalpha_broker::digest(last));
            last["hash"] = changed.clone();
            evidence["protocol"]["head"] = changed.clone();
            evidence["source"]["protocol_head"] = changed;
        } else {
            let last = evidence["source"]["steps"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap();
            assert_eq!(last["action"]["kind"], "CLOCK");
            let at = last["action"]["at"].as_i64().unwrap() + 1;
            last["action"]["at"] = json!(at);
            let changed = json!(onlyalpha_broker::source::source_step_digest(
                last["previous"].as_str().unwrap(),
                last["sequence"].as_u64().unwrap(),
                &json!(["CLOCK", at]),
                0,
                "",
                None,
            ));
            last["hash"] = changed.clone();
            evidence["source"]["head"] = changed;
        }
        rejects(&onlyalpha_json::compact_bytes(&forged));
    }
}
