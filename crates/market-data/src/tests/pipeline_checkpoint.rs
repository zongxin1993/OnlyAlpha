use super::*;
use crate::delivery::{OnlyBarDeliveryPlan, OnlyBarFreshness, OnlyBarSubscription};
use onlyalpha_calculation::{CalculationSnapshot, CalculationState, ExecutionBinding};
use onlyalpha_domain::calendar::{
    OnlyTradingCalendar, OnlyTradingCalendarInput, OnlyTradingSession, OnlyTradingSessionInput,
};
use onlyalpha_domain::{enums::OnlySessionType, time::OnlyTimeZone};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    market::{OnlyBarType, OnlyTradeInputType},
};
use onlyalpha_json::{JsonError, Number, encode};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};

const SOURCE: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const ARTIFACT: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

struct Consumer;
impl PreparationConsumer for Consumer {
    fn artifact(&self) -> &str {
        ARTIFACT
    }
    fn consume(
        &mut self,
        _: &str,
        _: &OnlyBarDeliveryPlan,
        _: &BTreeMap<String, CalculationSnapshot>,
    ) -> ConsumerOutcome {
        ConsumerOutcome::Accepted
    }
}

fn bar_fixture() -> Value {
    include_str!("../../../../test-data/domain/fact-records-v1.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|case| case["id"] == "bar")
        .unwrap()["record"]
        .clone()
}

struct CaptureObserver(Arc<AtomicUsize>);

struct ObservedExecutor {
    target: OnlyBarType,
    captures: Arc<AtomicUsize>,
}

impl OnlyConstructionFactory for CaptureObserver {
    fn create(
        &self,
        edge: &OnlyConstructionEdge,
        _: Arc<OnlyTradingCalendar>,
    ) -> OnlyConstructionResult<Box<dyn OnlyConstructionExecutor>> {
        Ok(Box::new(ObservedExecutor {
            target: edge.target().clone(),
            captures: self.0.clone(),
        }))
    }
}

impl OnlyConstructionExecutor for ObservedExecutor {
    fn target(&self) -> &OnlyBarType {
        &self.target
    }

    fn process(
        &mut self,
        _: &OnlyConstructionFact,
        _: &OnlyTimestamp,
    ) -> OnlyConstructionResult<Vec<Arc<OnlyBar>>> {
        Err(OnlyConstructionError::Unavailable)
    }

    fn capture_checkpoint(&self) -> OnlyConstructionResult<Value> {
        self.captures.fetch_add(1, Ordering::Relaxed);
        Ok(Value::Null)
    }

    fn restore_checkpoint(&mut self, _: &Value) -> OnlyConstructionResult<()> {
        Err(OnlyConstructionError::Unavailable)
    }
}

fn observed_source(
    kind: &OnlyBarType,
    calendar: Arc<OnlyTradingCalendar>,
    captures: Arc<AtomicUsize>,
) -> SourceProgram {
    const OBSERVED_ALGORITHM: &str = "CAPTURE_OBSERVER";
    let instrument: OnlyInstrumentId = "600001.XSHG".parse().unwrap();
    let mut target = kind.to_record();
    target["instrument_id"] = instrument.to_record();
    let target = OnlyBarType::from_record(&target).unwrap();
    let root = OnlyConstructionInput::Trade(OnlyTradeInputType::new(instrument));
    let recipe = OnlyConstructionRecipe::derived(
        target.semantic().clone(),
        OnlyConstructionSemantic::Trade,
        OBSERVED_ALGORITHM,
        1u32.into(),
        OnlyMissingPolicy::Reject,
        OnlyIncompletePolicy::Drop,
    )
    .unwrap();
    let edge = OnlyConstructionEdge::new(root.clone(), target, recipe).unwrap();
    let graph = OnlyConstructionGraph::new(vec![root], vec![edge]).unwrap();
    let mut registry = OnlyConstructionRegistry::default();
    registry
        .register(
            OBSERVED_ALGORITHM,
            1u32.into(),
            Arc::new(CaptureObserver(captures)),
        )
        .unwrap();
    SourceProgram::new(ARTIFACT, calendar, Arc::new(registry), ARTIFACT, graph).unwrap()
}

fn program(slots: Vec<CalculationSlot>, captures: Option<Arc<AtomicUsize>>) -> PipelineProgram {
    let bar = OnlyBar::from_record(&bar_fixture()).unwrap();
    let kind = bar.bar_type().clone();
    let graph =
        OnlyConstructionGraph::new(vec![OnlyConstructionInput::Bar(kind.clone())], vec![]).unwrap();
    let calendar = OnlyTradingCalendar::new(OnlyTradingCalendarInput {
        calendar_id: "fixture".parse().unwrap(),
        venue_id: "X".parse().unwrap(),
        timezone: OnlyTimeZone::new("UTC").unwrap(),
        sessions: vec![
            OnlyTradingSession::new(OnlyTradingSessionInput {
                name: "open".into(),
                opens_at: "01:30:00".parse().unwrap(),
                closes_at: "16:00:00".parse().unwrap(),
                session_type: OnlySessionType::Regular,
                belongs_to_trading_day_offset: 0,
                allows_orders: true,
                allows_market_data: true,
            })
            .unwrap(),
        ],
        holidays: vec![],
        weekend_days: vec![5, 6],
        session_profile_id: None,
        special_schedules: vec![],
        calendar_version: 1.into(),
        effective_from: None,
        effective_to: None,
    })
    .unwrap();
    let calendar = Arc::new(calendar);
    let source = SourceProgram::new(
        SOURCE,
        calendar.clone(),
        Arc::new(OnlyConstructionRegistry::default()),
        ARTIFACT,
        graph.clone(),
    )
    .unwrap();
    let mut sources = vec![source];
    if let Some(captures) = captures {
        sources.push(observed_source(&kind, calendar, captures));
    }
    let subscription = OnlyBarSubscription::new(
        "sub",
        vec![kind.clone()],
        graph,
        Some(kind),
        OnlyBarFreshness::LatestClosed,
    )
    .unwrap();
    PipelineProgram::new(
        OnlyMarketDataStateScope::new("engine".parse().unwrap(), "runtime".parse().unwrap()),
        ARTIFACT,
        4,
        sources,
        vec![ClusterProgram {
            cluster: "cluster".parse().unwrap(),
            subscription,
        }],
        slots,
        ARTIFACT,
    )
    .unwrap()
}

#[test]
fn retired_v2_is_rejected_even_with_a_matching_digest() {
    let mut pipeline =
        MarketDataPipeline::new(program(vec![], None), NoCalculations, Consumer).unwrap();
    let before = pipeline.capture_checkpoint().unwrap();
    let mut historical = before.clone();
    historical
        .as_object_mut()
        .unwrap()
        .remove("program_fingerprint");
    historical["schema_version"] = json!(2);
    historical["program"] = pipeline.program().to_record();
    historical["component_bindings"] = component_bindings(&historical).unwrap();
    assert_eq!(
        pipeline.restore_checkpoint(historical.to_string().as_bytes(), &digest(&historical)),
        Err(bad())
    );
    assert_eq!(pipeline.capture_checkpoint().unwrap(), before);
}

struct Port {
    slot: CalculationSlot,
    state: CalculationState,
    extra: Value,
    next_capture: Option<Value>,
}

impl Port {
    fn new(slot: CalculationSlot) -> Self {
        let state = CalculationState::new(slot.binding.clone());
        let large = Value::Number("184467440737095516160000".parse::<Number>().unwrap());
        Self {
            slot,
            state,
            extra: Value::Array(vec![
                json!("沪市🌕"),
                json!({"$serde_json::private::Number":"17"}),
                large,
            ]),
            next_capture: None,
        }
    }
}

impl CalculationPort for Port {
    fn registrations(&self) -> Vec<CalculationSlot> {
        vec![self.slot.clone()]
    }
    fn snapshot(&mut self, scope: &str) -> Result<CalculationSnapshot, CalculationFailure> {
        if scope != self.slot.binding.scope() {
            return Err(CalculationFailure::Known);
        }
        Ok(self.state.snapshot())
    }
    fn update(&mut self, scope: &str, bars: &[Arc<OnlyBar>]) -> Result<(), CalculationFailure> {
        let [bar] = bars else {
            return Err(CalculationFailure::Known);
        };
        if scope != self.slot.binding.scope() {
            return Err(CalculationFailure::Known);
        }
        let time = OnlyTimestamp::from_datetime(*bar.bar_end())
            .unix_nanos()
            .to_string();
        let input_digest = digest(&bar.to_record());
        let batch = self.state.prepare(&[&time], &input_digest).unwrap();
        let mut cursor = self.state.cursor().capture();
        let count = cursor["samples"].as_u64().unwrap() + 1;
        cursor["last_event_ns"] = json!(time);
        cursor["revision"] = json!(count);
        cursor["samples"] = json!(count);
        self.state
            .commit(
                &batch,
                &json!({
                    "cursor": cursor, "input_digest": input_digest, "ready": true,
                    "outputs": {"value":{"type":"DECIMAL","value":"10.05"}}, "quality_flags": []
                }),
            )
            .map_err(|_| CalculationFailure::Known)
    }
    fn capture(&mut self) -> Result<Value, CalculationFailure> {
        Ok(self
            .next_capture
            .take()
            .unwrap_or_else(|| Value::Array(vec![self.state.capture(), self.extra.clone()])))
    }
    fn restore_candidate(&self, value: &Value) -> Result<Self, CalculationFailure> {
        let rows = value.as_array().ok_or(CalculationFailure::Known)?;
        let [state, extra] = rows.as_slice() else {
            return Err(CalculationFailure::Known);
        };
        if extra != &self.extra {
            return Err(CalculationFailure::Known);
        }
        let mut port = Self::new(self.slot.clone());
        port.state
            .restore(state)
            .map_err(|_| CalculationFailure::Known)?;
        Ok(port)
    }
}

fn active_pipeline() -> MarketDataPipeline<Port, Consumer> {
    active_pipeline_with_observer(None)
}

fn active_pipeline_with_observer(
    captures: Option<Arc<AtomicUsize>>,
) -> MarketDataPipeline<Port, Consumer> {
    let kind = OnlyBar::from_record(&bar_fixture())
        .unwrap()
        .bar_type()
        .clone();
    let scope =
        OnlyMarketDataStateScope::new("engine".parse().unwrap(), "runtime".parse().unwrap());
    let cluster = "cluster".parse().unwrap();
    let key = calculation_scope(&scope, &cluster, "fixture").unwrap();
    let mut digests = std::array::from_fn(|_| ARTIFACT.to_owned());
    digests[5] = digest(
        &json!({"schema_version":1,"bar_type":kind.to_record(),"source_fingerprint":SOURCE}),
    );
    let slot = CalculationSlot {
        local: "fixture".into(),
        cluster,
        binding: ExecutionBinding::new(digests, &key).unwrap(),
        source: SOURCE.into(),
        bar_type: kind,
        required: true,
        dependencies: vec![],
    };
    MarketDataPipeline::new(
        program(vec![slot.clone()], captures),
        Port::new(slot),
        Consumer,
    )
    .unwrap()
}

fn input(sequence: u64) -> PipelineInput {
    let mut record = bar_fixture();
    let time = |minute| format!("2025-01-06T01:{minute:02}:00Z");
    record["bar_start"] = json!(time(29 + sequence));
    for field in ["bar_end", "ts_event", "ts_init"] {
        record[field] = json!(time(30 + sequence));
    }
    let bar = Arc::new(OnlyBar::from_record(&record).unwrap());
    PipelineInput {
        source: SOURCE.into(),
        sequence,
        logical_init: OnlyTimestamp::from_datetime(*bar.ts_init()),
        fact: OnlyConstructionFact::Bar(bar),
        quality: vec![],
    }
}

fn raw_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect()
}

fn restore<C: CalculationPort>(
    pipeline: &mut MarketDataPipeline<C, Consumer>,
    value: &Value,
) -> PipelineResult<()> {
    let bytes = serde_json::to_vec(value).unwrap();
    pipeline.restore_checkpoint(&bytes, &raw_digest(&bytes))
}

fn refresh_bindings(value: &mut Value) {
    value["component_bindings"] = component_bindings(value).unwrap();
}

#[test]
fn v3_round_trips_active_calculation_state_and_preserves_canonical_bytes() {
    let mut source = active_pipeline();
    let genesis = source.capture_checkpoint().unwrap();
    assert_eq!(genesis["expected"][0][1], Value::Null);
    let mut resumed = active_pipeline();
    restore(&mut resumed, &genesis).unwrap();

    source.process(&input(1)).unwrap();
    let checkpoint = source.capture_checkpoint().unwrap();
    assert_eq!(checkpoint["last_inputs"].as_array().unwrap().len(), 1);
    assert!(checkpoint["calculations"].is_array());
    assert_eq!(
        checkpoint["calculations"][1][1],
        json!({"$serde_json::private::Number":"17"})
    );
    let original = serde_json::to_vec(&checkpoint).unwrap();
    assert_eq!(
        encode(&checkpoint, &wire::CHECKPOINT_LIMITS).unwrap(),
        original
    );
    assert_eq!(digest(&checkpoint), raw_digest(&original));
    for _ in 0..2 {
        restore(&mut resumed, &checkpoint).unwrap();
        assert_eq!(resumed.capture_checkpoint().unwrap(), checkpoint);
    }
    let cluster = "cluster".parse().unwrap();
    assert_eq!(
        resumed.last_delivery(&cluster),
        source.last_delivery(&cluster)
    );
    assert_eq!(
        source.process(&input(2)).unwrap().to_record(),
        resumed.process(&input(2)).unwrap().to_record()
    );
}

#[test]
fn v3_rejects_unbound_noncanonical_and_bad_bar_records_without_installing_state() {
    let mut pipeline = active_pipeline();
    pipeline.process(&input(1)).unwrap();
    let checkpoint = pipeline.capture_checkpoint().unwrap();
    let original = checkpoint.to_string();
    assert_eq!(
        pipeline.restore_checkpoint(original.as_bytes(), "bad"),
        Err(PipelineError::Configuration)
    );
    assert_eq!(
        pipeline.restore_checkpoint(original.as_bytes(), ARTIFACT),
        Err(bad())
    );
    for text in [
        format!(" {original}"),
        original.replacen(r#""processed":1"#, r#""processe\u0064":1,"processed":1"#, 1),
        original.replacen(
            r#""schema_version":3,"state""#,
            r#""schema_version":3.0,"state""#,
            1,
        ),
    ] {
        assert_ne!(text, original);
        assert_eq!(
            pipeline.restore_checkpoint(text.as_bytes(), &raw_digest(text.as_bytes())),
            Err(bad())
        );
        assert_eq!(pipeline.capture_checkpoint().unwrap(), checkpoint);
    }

    let mut malformed = checkpoint.clone();
    malformed["last_inputs"][0][1]
        .as_object_mut()
        .unwrap()
        .remove("open");
    refresh_bindings(&mut malformed);
    let bytes = serde_json::to_vec(&malformed).unwrap();
    assert!(
        matches!(wire::parse_checkpoint(&bytes, &wire::CHECKPOINT_LIMITS), Err(JsonError::SchemaViolation { issues, .. })
        if issues.iter().any(|issue| issue.instance_path.starts_with("/last_inputs/0/1")))
    );
    assert_eq!(restore(&mut pipeline, &malformed), Err(bad()));
    assert_eq!(pipeline.capture_checkpoint().unwrap(), checkpoint);

    let mut foreign = checkpoint.clone();
    foreign["program_fingerprint"] = json!(SOURCE);
    refresh_bindings(&mut foreign);
    assert_eq!(restore(&mut pipeline, &foreign), Err(bad()));
    let mut missing = checkpoint.clone();
    missing.as_object_mut().unwrap().remove("calculations");
    refresh_bindings(&mut missing);
    assert_eq!(restore(&mut pipeline, &missing), Err(bad()));
    assert_eq!(pipeline.capture_checkpoint().unwrap(), checkpoint);
}

#[test]
fn rejected_component_relations_preserve_state_and_failed_mark_until_success() {
    let mut pipeline = active_pipeline();
    pipeline.process(&input(1)).unwrap();
    let checkpoint = pipeline.capture_checkpoint().unwrap();
    pipeline.process(&input(2)).unwrap();
    let before = pipeline.capture_checkpoint().unwrap();

    let mut foreign = checkpoint.clone();
    foreign["state"]["engine_id"] = json!("foreign");
    refresh_bindings(&mut foreign);
    let raw = foreign.to_string();
    assert!(
        wire::read(
            raw.as_bytes(),
            &raw_digest(raw.as_bytes()),
            &wire::CHECKPOINT_LIMITS
        )
        .is_ok()
    );
    assert_eq!(restore(&mut pipeline, &foreign), Err(bad()));
    assert_eq!(pipeline.capture_checkpoint().unwrap(), before);

    pipeline.calculations.next_capture =
        Some((0..20_000).fold(Value::Null, |node, _| Value::Array(vec![node])));
    assert_eq!(pipeline.capture_checkpoint(), Err(bad()));
    assert!(pipeline.is_failed());
    let kind = OnlyBar::from_record(&bar_fixture())
        .unwrap()
        .bar_type()
        .clone();
    let latest = pipeline.latest(&kind).unwrap().clone();
    assert_eq!(restore(&mut pipeline, &foreign), Err(bad()));
    assert!(pipeline.is_failed());
    assert_eq!(pipeline.latest(&kind), Some(&latest));
    assert_eq!(pipeline.processed, 2);

    restore(&mut pipeline, &checkpoint).unwrap();
    assert!(!pipeline.is_failed());
    assert_eq!(pipeline.capture_checkpoint().unwrap(), checkpoint);
}

#[test]
fn checkpoint_wire_and_component_budgets_have_adjacent_boundaries() {
    let mut pipeline = active_pipeline();
    let checkpoint = pipeline.capture_checkpoint().unwrap();
    let raw = serde_json::to_vec(&checkpoint).unwrap();
    let digest = raw_digest(&raw);
    let mut limits = JsonLimits {
        max_input_bytes: raw.len(),
        max_output_bytes: raw.len(),
        ..wire::CHECKPOINT_LIMITS
    };
    assert!(wire::read(&raw, &digest, &limits).is_ok());
    assert_eq!(pipeline.capture_bounded(&limits).unwrap(), checkpoint);
    limits.max_input_bytes -= 1;
    assert!(matches!(wire::read(&raw, &digest, &limits), Err(err) if err == bad()));
    limits.max_input_bytes += 1;
    limits.max_output_bytes -= 1;
    assert!(matches!(wire::read(&raw, &digest, &limits), Err(err) if err == bad()));
    assert_eq!(pipeline.capture_bounded(&limits), Err(bad()));

    let mut at_limit = checkpoint;
    at_limit["calculations"][1][2] = Value::Number("7".repeat(4096).parse().unwrap());
    refresh_bindings(&mut at_limit);
    let raw = at_limit.to_string();
    assert!(
        wire::read(
            raw.as_bytes(),
            &raw_digest(raw.as_bytes()),
            &wire::CHECKPOINT_LIMITS
        )
        .is_ok()
    );
    let mut fresh = active_pipeline();
    fresh.calculations.extra = at_limit["calculations"][1].clone();
    restore(&mut fresh, &at_limit).unwrap();

    let mut oversized = at_limit;
    oversized["calculations"][1][2] = Value::Number("7".repeat(4097).parse().unwrap());
    refresh_bindings(&mut oversized);
    let raw = oversized.to_string();
    assert!(matches!(
        wire::parse_checkpoint(raw.as_bytes(), &wire::CHECKPOINT_LIMITS),
        Err(JsonError::ResourceLimit)
    ));
    fresh.calculations.extra = oversized["calculations"][1].clone();
    assert_eq!(restore(&mut fresh, &oversized), Err(bad()));
}

#[test]
fn capture_stops_before_later_manager_when_component_budget_is_exhausted() {
    let captures = Arc::new(AtomicUsize::new(0));
    let mut pipeline = active_pipeline_with_observer(Some(captures.clone()));
    pipeline.calculations.extra = json!("x".repeat(4096));
    let checkpoint = pipeline.capture_checkpoint().unwrap();
    assert_eq!(captures.load(Ordering::Relaxed), 1);

    let port = checkpoint["calculations"].to_string().len();
    let managers = checkpoint["managers"].as_array().unwrap();
    assert_eq!(managers[0][0], SOURCE);
    assert_eq!(managers[1][0], ARTIFACT);
    let first = managers[0][1].to_string().len();
    let later = managers[1][1].to_string().len();
    let limits = JsonLimits {
        max_output_bytes: port + first - 1,
        ..wire::CHECKPOINT_LIMITS
    };
    assert!(
        [port, first, later]
            .into_iter()
            .all(|size| size <= limits.max_output_bytes)
    );
    assert_eq!(pipeline.capture_bounded(&limits), Err(bad()));
    assert_eq!(captures.load(Ordering::Relaxed), 1);
    assert!(pipeline.is_failed());
}
