//! Exclusive, unpublished economic work. It has no Store or dispatch receipt.
use crate::{Components, Error, backtest_result::TranscriptParts, model::*};
use onlyalpha_domain::{base::OnlyDomainModel, numeric::OnlyDecimal, time::OnlyTimestamp};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

const PERPETUAL_RECONCILING: &str = "EXECUTION_PERPETUAL_RECONCILING";

/// Bind the original finite matching source and the frozen model conversion prices.
pub fn spot_execution_fingerprint(
    venue_source: &str,
    rates: &BTreeMap<String, OnlyDecimal>,
) -> String {
    hash(&json!({
        "kind":"SPOT_FINITE_EXECUTION",
        "venue_source":venue_source,
        "rates":rates.iter()
            .map(|(currency, rate)| (currency, rate.to_string()))
            .collect::<BTreeMap<_,_>>()
    }))
}

#[path = "attribution.rs"]
mod attribution;
pub use attribution::{
    AttributionOwnerCut, AttributionOwnerFee, AttributionOwnerLedger, AttributionOwnerPosition,
    AttributionOwnerWindow,
};
#[path = "cash_position_fills.rs"]
mod cash_position_fills;
pub use cash_position_fills::{
    CashAllocationBook, CashFillBefore, CashFillObservation, VerifiedCashPositionFill,
};

/// Actual in-process advancement; a passive observation grants no durable authority.
#[derive(Clone, Debug)]
pub struct WorkingStep {
    seal: Arc<()>,
    sequence: u64,
    input: Arc<Value>,
    payload_fingerprint: String,
}
impl WorkingStep {
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn input(&self) -> &Value {
        &self.input
    }
    pub fn payload_fingerprint(&self) -> &str {
        &self.payload_fingerprint
    }
}
/// Current typed owners only. Unexpected errors poison this unpublished work;
/// rebuilding a new finite job is distinct from durable recovery.
pub struct WorkingState {
    configuration_fingerprint: String,
    seal: Arc<()>,
    evidence_binding: Option<String>,
    admissions: BTreeMap<String, Arc<MemoryAdmission>>,
    admission_orders: BTreeMap<String, String>,
    owners: Components,
    healthy: bool,
}
/// Produced only by the final economic barrier, never by deserializing a result.
/// ```compile_fail
/// let forged = onlyalpha_execution::CompletedWorkingState { state: serde_json::json!({}) };
/// ```
pub struct CompletedWorkingState {
    state: Value,
    result: Value,
    account_checkpoint: Arc<Value>,
    equity_points: Vec<Value>,
}
struct FinishedWorkingReplay {
    completed: CompletedWorkingState,
    attribution: Option<AttributionOwnerWindow>,
    cash_position_fills: Vec<VerifiedCashPositionFill>,
}
impl CompletedWorkingState {
    pub fn state(&self) -> &Value {
        &self.state
    }
    pub fn result(&self) -> &Value {
        &self.result
    }
    pub fn account_checkpoint(&self) -> &Value {
        &self.account_checkpoint
    }
    pub fn equity_points(&self) -> &[Value] {
        &self.equity_points
    }
}
/// Actual accepted finite admission data, never a durable Ready token.
pub struct MemoryAdmission {
    input: Arc<Value>,
    transaction: String,
    payload: String,
}
impl MemoryAdmission {
    pub fn input(&self) -> &Value {
        &self.input
    }
    pub fn transaction(&self) -> &str {
        &self.transaction
    }
    pub fn payload_fingerprint(&self) -> &str {
        &self.payload
    }
}
/// Local, current-owner evidence only; not caller constructible or serializable.
pub struct OriginalEvidence {
    seal: Arc<()>,
    sequence: u64,
    input: String,
    origin: Value,
}
impl WorkingState {
    pub fn new(configuration: Value) -> Result<Self, Error> {
        let owners = Components::new(configuration)?;
        let configuration_fingerprint = hash(owners.configuration());
        Ok(Self {
            configuration_fingerprint,
            seal: Arc::new(()),
            evidence_binding: None,
            admissions: BTreeMap::new(),
            admission_orders: BTreeMap::new(),
            owners,
            healthy: true,
        })
    }
    pub fn for_run(configuration: Value, binding: &str) -> Result<Self, Error> {
        fp(&json!(binding))?;
        let mut owner = Self::new(configuration)?;
        owner.evidence_binding = Some(binding.into());
        Ok(owner)
    }
    pub fn admission(&self, order: &str) -> Result<Arc<MemoryAdmission>, Error> {
        self.ready()?;
        self.admission_orders
            .get(order)
            .and_then(|id| self.admissions.get(id))
            .cloned()
            .ok_or_else(|| err("EXECUTION_MEMORY_ADMISSION_MISSING"))
    }
    pub fn order_submission(&self, cluster: &str, order: &str) -> Result<String, Error> {
        self.ready()?;
        Ok(boundary(self.owners.order.submission(cluster, order))?.into())
    }
    /// Read the original fee evidence used by an applied cash-spot fill.
    pub fn applied_spot_fees(&self, identity: &str) -> Result<Option<&Value>, Error> {
        self.ready()?;
        Ok(self.owners.meta["spot"]["fills"][identity]["origin"].get("fees"))
    }
    pub fn check_plain_input(&self, input: &Value) -> Result<(), Error> {
        self.ready()?;
        self.owners.require_original_evidence(input)
    }
    /// Bind the original closed Bar and the model rates to the caller-held Run execution pin.
    pub fn check_spot_valuation(
        &self,
        input: &Value,
        bar: &onlyalpha_domain::market::OnlyBar,
        expected_execution: &str,
        reconciled: bool,
    ) -> Result<OriginalEvidence, Error> {
        self.ready()?;
        let p = row(
            &input["payload"],
            &["market_input", "venue_source", "strategy_rates"],
        )?;
        fp(&p["venue_source"])?;
        let instrument = bar.instrument_id().to_string();
        let bases = &self.owners.config["spot_base_currencies"];
        let base = text(&bases[&instrument]["code"])
            .map_err(|_| err("EXECUTION_SPOT_VALUATION_SOURCE"))?;
        let at = OnlyTimestamp::from_unix_nanos(uint(&input["time"])?.into());
        if self.owners.config["schema_version"] != 4
            || input["op"] != "SPOT_VALUATION"
            || !bar.is_closed()
            || OnlyTimestamp::from_datetime(*bar.ts_init()) != at
            || p["market_input"]["bar"] != bar.to_record()
        {
            return Err(err("EXECUTION_SPOT_VALUATION_SOURCE"));
        }
        let invalid = || err("EXECUTION_SPOT_VALUATION_RATES");
        let quote = text(&self.owners.config["currency"]["code"])?;
        let balances = self.owners.config["spot_balances"]
            .as_array()
            .ok_or_else(invalid)?;
        let fixed = p["strategy_rates"]
            .as_object()
            .filter(|rates| rates.len() < 64)
            .ok_or_else(invalid)?
            .iter()
            .map(|(asset, value)| {
                let rate: OnlyDecimal = text(value)?.parse()?;
                if asset == base
                    || asset == quote
                    || rate.is_zero()
                    || rate.is_negative()
                    || !balances
                        .iter()
                        .any(|balance| balance["currency"]["code"] == asset.as_str())
                {
                    return Err(invalid());
                }
                Ok((asset.clone(), rate))
            })
            .collect::<Result<BTreeMap<_, _>, Error>>()?;
        if spot_execution_fingerprint(text(&p["venue_source"])?, &fixed) != expected_execution {
            return Err(invalid());
        }
        let rates = if reconciled {
            let mut rates: serde_json::Map<_, _> = fixed
                .into_iter()
                .map(|(asset, rate)| (asset, json!(rate.to_string())))
                .collect();
            rates.insert(base.to_owned(), json!(bar.close().value().to_string()));
            Value::Object(rates)
        } else {
            Value::Null
        };
        Ok(OriginalEvidence {
            seal: Arc::clone(&self.seal),
            sequence: self.sequence(),
            input: hash(input),
            origin: json!({"kind":"SPOT_VALUATION","rates":rates}),
        })
    }
    pub fn check_cash_observation(
        &self,
        input: &Value,
        observed: &onlyalpha_broker::ObservedFact,
    ) -> Result<OriginalEvidence, Error> {
        self.ready()?;
        let fact = observed.fact();
        let order = id(&input["payload"]["order"])?;
        let admission = self.admission(order)?;
        let intent = observed.intent().record();
        let broker = fact.record();
        if input.get("broker_record") != Some(&broker)
            || fact.order() != Some(order)
            || intent["command"]["scope"] != fact.scope().record()
            || intent["command"]["operation"] != "SUBMIT"
            || intent["command"]["order"] != order
            || intent["command"]["request"] != admission.input()["payload"]["request"]
            || intent["transaction"] != admission.transaction()
            || intent["payload_hash"] != admission.payload_fingerprint()
            || input["cluster"] != admission.input()["cluster"]
            || input["revision"] != admission.input()["revision"]
        {
            return Err(err("EXECUTION_CASH_OBSERVATION_MISMATCH"));
        }
        if input["op"] == "TERMINAL" {
            let snapshot = self.order(id(&input["cluster"])?, order)?;
            let venue = &snapshot["venue_order_id"]["value"];
            if !venue.is_null() && &broker["payload"]["venue"] != venue {
                return Err(err("EXECUTION_CASH_OBSERVATION_MISMATCH"));
            }
        }
        Ok(OriginalEvidence {
            seal: Arc::clone(&self.seal),
            sequence: self.sequence(),
            input: hash(input),
            origin: Value::Null,
        })
    }
    /// Bind a spot input to the original journal and its current economic prefix.
    /// A pending observation is retained by Broker and can be checked again
    /// after its fee or complete trade prefix becomes available.
    pub fn check_spot_observation(
        &self,
        input: &Value,
        observed: &onlyalpha_broker::ObservedFact,
        broker: &onlyalpha_broker::Broker,
    ) -> Result<OriginalEvidence, Error> {
        if self.owners.config["schema_version"] != 4 {
            return Err(err("EXECUTION_SPOT_PROFILE"));
        }
        let mut evidence = self.check_cash_observation(input, observed)?;
        let identity = observed.fact().identity();
        let original = broker
            .observed(identity)
            .map_err(|_| err(crate::spot::RECONCILING))?;
        if original.fact().record() != observed.fact().record()
            || original.intent().record() != observed.intent().record()
            || original.source() != observed.source()
        {
            return Err(err("EXECUTION_SPOT_ORIGINAL_JOURNAL"));
        }
        crate::spot::validate_observation(input, &original.fact().record())?;
        evidence.origin = match input["op"].as_str() {
            Some("ACCEPT") => json!({"kind":"SPOT_ACCEPT","origin":original.source()}),
            Some("FILL") => {
                let fees = broker
                    .spot_trade_fees_at(identity, uint(&input["time"])?)
                    .map_err(|_| err(crate::spot::RECONCILING))?;
                json!({"kind":"SPOT_FILL","origin":original.source(),"fees":fees})
            }
            Some("TERMINAL") => {
                let closure = broker
                    .terminal_closure(identity)
                    .map_err(|_| err(crate::spot::RECONCILING))?;
                for (trade, digest) in closure.trades() {
                    if self.owners.meta["spot"]["fills"][trade]["digest"].as_str()
                        != Some(digest.as_str())
                    {
                        return Err(err(crate::spot::RECONCILING));
                    }
                }
                json!({"kind":"SPOT_TERMINAL","closure":closure.record(),"trades":closure.trades()})
            }
            _ => return Err(err("EXECUTION_SPOT_OBSERVATION_KIND")),
        };
        Ok(evidence)
    }
    pub fn check_original_input(
        &self,
        input: &Value,
        cut: &crate::MarketSourceCut,
        broker: &onlyalpha_broker::MemoryBroker,
        source: Option<&onlyalpha_broker::source::SourceHistory>,
    ) -> Result<OriginalEvidence, Error> {
        self.ready()?;
        if self.evidence_binding.is_none() || self.owners.config["runtime_kind"] != "BACKTEST" {
            return Err(err("EXECUTION_MEMORY_ORIGINAL_BINDING"));
        }
        if self.owners.config["perpetual"]["execution_source_binding"] != broker.source_binding() {
            return Err(err("EXECUTION_MEMORY_SOURCE_BINDING"));
        }
        let origin = self
            .owners
            .original_origin(input, cut, broker.original(), source, |intent| {
                let Some(admission) = intent["transaction"]
                    .as_str()
                    .and_then(|key| self.admissions.get(key))
                else {
                    return Ok(false);
                };
                Ok(admission.input()["op"] == "ADMIT"
                    && admission.input()["payload"]["request"] == intent["command"]["request"]
                    && admission.input()["payload"]["order"] == input["payload"]["order"]
                    && intent["payload_hash"] == admission.payload_fingerprint())
            })
            .map_err(|error| match error.0.as_str() {
                "EXECUTION_BROKER_FILL_SCOPE"
                | "EXECUTION_BROKER_VENUE"
                | "EXECUTION_PERPETUAL_FILL_EXCEEDS_ORDER" => err(PERPETUAL_RECONCILING),
                _ => error,
            })?;
        Ok(OriginalEvidence {
            seal: Arc::clone(&self.seal),
            sequence: self.owners.sequence,
            input: hash(input),
            origin,
        })
    }
    pub fn apply_verified(
        &mut self,
        input: &Value,
        evidence: OriginalEvidence,
    ) -> Result<WorkingStep, Error> {
        self.ready()?;
        if !Arc::ptr_eq(&self.seal, &evidence.seal)
            || self.owners.sequence != evidence.sequence
            || hash(input) != evidence.input
        {
            self.healthy = false;
            return Err(err("EXECUTION_MEMORY_ORIGINAL_OWNER"));
        }
        self.apply_inner(input, evidence.origin)
    }
    fn ready(&self) -> Result<(), Error> {
        if self.healthy {
            Ok(())
        } else {
            Err(err("MEMORY_SESSION_FAILED"))
        }
    }
    pub fn sequence(&self) -> u64 {
        self.owners.sequence
    }
    pub fn apply(&mut self, input: &Value) -> Result<WorkingStep, Error> {
        self.ready()?;
        if let Err(error) = self.check_plain_input(input) {
            self.healthy = false;
            return Err(error);
        }
        self.apply_inner(input, Value::Null)
    }
    fn apply_inner(&mut self, input: &Value, origin: Value) -> Result<WorkingStep, Error> {
        self.ready()?;
        self.healthy = false;
        let n = self.owners.validate_planning_input(input)?;
        self.owners.invalidate_payloads();
        let spot = self.owners.config["schema_version"] == 4;
        let perpetual_observation =
            self.owners.config["schema_version"] == 3 && origin.get("observation").is_some();
        let perpetual_funding =
            self.owners.config["schema_version"] == 3 && input["op"] == "FUNDING";
        let applied = if spot || perpetual_observation || perpetual_funding {
            // An observed venue event can conflict with the current economic proof after
            // several owners have computed entries. Install those entries only together.
            let mut candidate = self.owners.clone_data();
            let result = if spot {
                candidate.spot_operation(input, &origin)
            } else {
                candidate.apply_operation(input)
            };
            match result {
                Ok(()) => {
                    self.owners = candidate;
                    Ok(())
                }
                Err(_) if perpetual_observation => {
                    self.healthy = true;
                    return Err(err(PERPETUAL_RECONCILING));
                }
                Err(_) if matches!(input["op"].as_str(), Some("FILL" | "TERMINAL")) => {
                    self.healthy = true;
                    return Err(err(crate::spot::RECONCILING));
                }
                Err(error) => Err(error),
            }
        } else {
            self.owners.apply_operation(input)
        };
        match applied {
            Ok(()) => (),
            Err(error) if input["op"] == "ADMIT" && error.is_admission_rejection() => {
                self.healthy = true;
                return Err(error);
            }
            Err(error) => return Err(error),
        }
        if !spot && !origin.is_null() {
            let p = &input["payload"];
            let economic = &mut Arc::make_mut(&mut self.owners.meta)["perpetual"];
            let row = if input["op"] == "FUNDING" {
                &mut economic["funding"][text(&p["fact"]["fact_id"])?]
            } else {
                &mut economic["broker_facts"][text(&p["broker"]["id"])?]
            };
            if row.get("origin").is_none() {
                row["origin"] = origin;
            }
        }
        self.owners.sequence = self
            .owners
            .sequence
            .checked_add(1)
            .ok_or_else(|| err("EXECUTION_SEQUENCE_OVERFLOW"))?;
        let sequence = self.owners.sequence;
        let fingerprint = hash(input);
        let meta = Arc::make_mut(&mut self.owners.meta);
        meta["inputs"][text(&input["input_id"])?] = json!(fingerprint);
        meta["sources"][text(&input["source_ref"])?] = json!(fingerprint);
        meta["last_runtime_sequence"] = json!(n);
        meta["transactions"][sequence.to_string()] = json!(format!("ETX-{fingerprint}"));
        self.owners.invalidate_payloads();
        self.healthy = true;
        let input = Arc::new(input.clone());
        let payload_fingerprint = hash(
            &json!({"schema_version":1,"kind":"FINITE_MEMORY_INPUT","binding":self.evidence_binding,"configuration":self.configuration_fingerprint,"sequence":sequence,"input":fingerprint}),
        );
        if input["op"] == "ADMIT" && self.evidence_binding.is_some() {
            let transaction = format!("ETX-{fingerprint}");
            self.admission_orders.insert(
                text(&input["payload"]["order"])?.into(),
                transaction.clone(),
            );
            self.admissions.insert(
                transaction.clone(),
                Arc::new(MemoryAdmission {
                    input: Arc::clone(&input),
                    transaction,
                    payload: payload_fingerprint.clone(),
                }),
            );
        }
        Ok(WorkingStep {
            seal: Arc::clone(&self.seal),
            sequence,
            input,
            payload_fingerprint,
        })
    }
    pub fn state(&self) -> Result<Value, Error> {
        self.ready()?;
        Ok(self.owners.state_data())
    }
    pub fn account_snapshot(&self) -> Result<Value, Error> {
        self.ready()?;
        Ok(self.owners.account.snapshot())
    }
    pub fn position_order_view(&self) -> Result<Value, Error> {
        self.ready()?;
        self.owners.position_order_data()
    }
    pub fn order(&self, cluster: &str, order: &str) -> Result<Value, Error> {
        self.ready()?;
        Ok(boundary(self.owners.order.get(cluster, order))?.to_record())
    }
    pub fn fee_order_preview(
        &self,
        cluster: &str,
        request: &Value,
        at: u64,
    ) -> Result<Value, Error> {
        self.ready()?;
        if onlyalpha_json::compact_len(&request) > 65536
            || self.owners.config["profiles"].get(cluster).is_none()
        {
            return Err(err("EXECUTION_PREVIEW_SCOPE"));
        }
        bound_decimal_leaves(request)?;
        let mut order = self.owners.order.as_ref().clone();
        let outcome = boundary(order.apply(&json!({"schema_version":1,"op":"CREATE","cluster_id":cluster,"account_id":self.owners.config["account"],"request":request,"cause":hash(request),"at":at})))?;
        if outcome.result != onlyalpha_order::ApplyResult::Applied {
            return Err(err("EXECUTION_PREVIEW_REQUEST_CONFLICT"));
        }
        Ok(outcome
            .snapshot
            .ok_or_else(|| err("EXECUTION_PREVIEW_MISSING"))?
            .to_record())
    }
    /// Reconcile all retained inputs against these actual owners once at finish.
    /// The shared result assembler preserves Account/Ledger numerical authority,
    /// full orders/trades, timelines, reservations and risk diagnostics.
    pub fn finish(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
    ) -> Result<CompletedWorkingState, Error> {
        self.finish_inner(inputs, binding, initial_ns, final_ns, None, None, None)
            .map(|finished| finished.completed)
    }

    /// Complete a finite run with the original Broker source's final hash.
    pub fn finish_with_broker_source(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        broker_head: &str,
    ) -> Result<CompletedWorkingState, Error> {
        self.finish_inner(
            inputs,
            binding,
            initial_ns,
            final_ns,
            None,
            None,
            Some(broker_head),
        )
        .map(|finished| finished.completed)
    }

    /// Complete the same economic checks and extract the selected owner
    /// observations from this working replay. Runtime verifies the driver,
    /// source pins and bar phases before publishing an in-process read.
    pub fn finish_with_attribution(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        start: AttributionOwnerCut,
        end: AttributionOwnerCut,
    ) -> Result<(CompletedWorkingState, AttributionOwnerWindow), Error> {
        let finished = self.finish_inner(
            inputs,
            binding,
            initial_ns,
            final_ns,
            Some((start, end)),
            None,
            None,
        )?;
        let window = finished
            .attribution
            .ok_or_else(|| err("ATTRIBUTION_OWNER_PREFIX"))?;
        Ok((finished.completed, window))
    }

    /// Complete the finite economic checks and bind each captured allocation
    /// transition to its applied fill and reconciled Fee Application.
    pub fn finish_with_cash_position_fills(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        observations: Vec<CashFillObservation>,
    ) -> Result<(CompletedWorkingState, Vec<VerifiedCashPositionFill>), Error> {
        let finished = self.finish_inner(
            inputs,
            binding,
            initial_ns,
            final_ns,
            None,
            Some(observations),
            None,
        )?;
        Ok((finished.completed, finished.cash_position_fills))
    }

    fn finish_inner(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        cuts: Option<(AttributionOwnerCut, AttributionOwnerCut)>,
        observations: Option<Vec<CashFillObservation>>,
        broker_head: Option<&str>,
    ) -> Result<FinishedWorkingReplay, Error> {
        self.ready()?;
        fp(&binding["kernel_artifact"])?;
        fp(&binding["input_pin"])?;
        if binding["configuration"] != hash(&self.owners.config) {
            return Err(err("MEMORY_BINDING_MISMATCH"));
        }
        if initial_ns > final_ns
            || inputs.len() as u64 != self.owners.sequence
            || self.owners.meta["inputs"].as_object().map(|m| m.len()) != Some(inputs.len())
        {
            return Err(err("MEMORY_COMPLETION_PREFIX"));
        }
        if self.owners.config["schema_version"] == 4 {
            if cuts.is_some() || observations.is_some() {
                return Err(err("EXECUTION_SPOT_ATTRIBUTION_UNAVAILABLE"));
            }
            return self.finish_spot(inputs, binding, initial_ns, final_ns, broker_head);
        }
        if let Some((start, end)) = &cuts {
            self.check_attribution_cuts(binding, start, end)?;
        }
        if broker_head.is_none()
            && crate::perpetual::uses_explicit_funding_timing(&self.owners.config)
        {
            return Err(err("RESULT_FINITE_FUNDING_SOURCE_REQUIRED"));
        }
        if let Some(head) = broker_head {
            fp(&json!(head))?;
        }
        let mut fee = boundary(onlyalpha_fee::Manager::new(
            self.owners.meta["fee_authority"]["config"].clone(),
            usize::try_from(uint(&self.owners.meta["fee_authority"]["capacity"])?)
                .map_err(|_| err("RECONCILIATION_FEE_CAPACITY"))?,
        ))?;
        let mut expected = BTreeMap::new();
        let mut facts = Vec::with_capacity(inputs.len());
        let mut trades = Vec::new();
        let mut funding_prefixes = serde_json::Map::new();
        let market_cut = inputs
            .iter()
            .any(|input| input["op"] == "FUNDING")
            .then(|| self.owners.funding_cut())
            .transpose()?;
        let mut seen_native_fills = std::collections::BTreeSet::new();
        for (i, input) in inputs.iter().enumerate() {
            let sequence = i as u64 + 1;
            let transaction = format!("ETX-{}", hash(input));
            let time = input["time"]
                .as_i64()
                .ok_or_else(|| err("RESULT_INPUT_TIME"))?;
            if time < initial_ns
                || time > final_ns
                || self.owners.meta["transactions"][sequence.to_string()] != transaction
                || self.owners.meta["inputs"][text(&input["input_id"])?] != hash(input)
            {
                return Err(err("MEMORY_COMPLETION_PREFIX"));
            }
            let native = input["op"] == "FILL"
                && input["payload"]["schema_version"] == 2
                && input["payload"]["broker"].is_object();
            let row = if native {
                &self.owners.meta["perpetual"]["broker_facts"]
                    [text(&input["payload"]["broker"]["id"])?]
            } else {
                &Value::Null
            };
            let duplicate = native
                && !seen_native_fills.insert(text(&input["payload"]["broker"]["id"])?.to_owned());
            let normalized = crate::reconciliation::canonical_fee_input(input, row, duplicate)?;
            if let Some(value) = &normalized {
                crate::reconciliation::record_fee_input(value.as_ref(), &mut fee, &mut expected)?;
            }
            let fact = json!({"sequence":sequence,"transaction":transaction,"input":input});
            if input["op"] == "FUNDING" {
                let identity = id(&input["payload"]["fact"]["fact_id"])?;
                if market_cut
                    .as_ref()
                    .is_some_and(|cut| cut.funding_timing(identity).is_some())
                {
                    let original = &self.owners.meta["perpetual"]["funding"][identity]["origin"];
                    if original.is_null() {
                        return Err(err("RESULT_FINITE_FUNDING_SOURCE_REQUIRED"));
                    }
                    funding_prefixes.insert(identity.into(), original.clone());
                }
            }
            if input["op"] == "FILL" && !duplicate {
                trades.push(fact.clone());
            }
            facts.push(fact);
        }
        if fee.checkpoint() != self.owners.meta["fee_authority"] {
            return Err(err("RECONCILIATION_FEE_HISTORY_UNAVAILABLE"));
        }
        let owners = self.owners.payloads()?;
        let (totals, differences) = crate::reconciliation::compare(
            &self.owners.config,
            &owners[2],
            &owners[3],
            &expected,
            self.owners.precision,
        )?;
        let mut source = json!({"schema_version":1,"kind":"UNPUBLISHED_MEMORY_EXECUTION","configuration":hash(&self.owners.config),"inputs":hash(&json!(inputs)),"rows":inputs.len()});
        if let Some(head) = broker_head {
            source["broker_source_head"] = json!(head);
        }
        if !funding_prefixes.is_empty() {
            source["funding_prefixes"] = Value::Object(funding_prefixes);
        }
        let reconciliation = json!({"schema_version":1,"source":source,"status":if differences.is_empty(){"MATCHED"}else{"MISMATCHED"},"totals":totals,"differences":differences});
        let initial = OnlyTimestamp::from_unix_nanos(initial_ns.into());
        let final_time = OnlyTimestamp::from_unix_nanos(final_ns.into());
        let manifest = json!({"schema_version":1,"configuration":hash(&self.owners.config),"kernel_artifact":binding["kernel_artifact"],"input_pin":binding["input_pin"],"initial_time":initial.to_record(),"final_time":final_time.to_record(),"inputs":inputs.iter().map(hash).collect::<Vec<_>>()});
        let performance = boundary(self.owners.account.performance(&initial))?.record();
        let equity_points = equity_points(inputs, &performance)?;
        let window = cuts
            .map(|(start, end)| {
                attribution::owner_window(start, end, &facts, &expected, &owners[2], &owners[3])
            })
            .transpose()?;
        let cash_position_fills = observations
            .map(|observations| {
                self.verified_cash_position_fills(binding, &trades, &expected, observations)
            })
            .transpose()?
            .unwrap_or_default();
        let result = self
            .owners
            .assemble_transcript(
                &manifest,
                &json!({"schema_version":1,"status":"COMPLETED","reason":null}),
                TranscriptParts {
                    source,
                    reconciliation,
                    runtime_performance: performance,
                    facts,
                    trades,
                },
            )?
            .into_record();
        if result["run"]["status"] != "COMPLETED" {
            return Err(err("MEMORY_ECONOMIC_COMPLETION_REFUSED"));
        }
        let completed = CompletedWorkingState {
            state: self.owners.state_data(),
            result,
            account_checkpoint: boundary(self.owners.account.checkpoint_record())?.0,
            equity_points,
        };
        Ok(FinishedWorkingReplay {
            completed,
            attribution: window,
            cash_position_fills,
        })
    }

    fn finish_spot(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        broker_head: Option<&str>,
    ) -> Result<FinishedWorkingReplay, Error> {
        let mut facts = Vec::with_capacity(inputs.len());
        let mut trades = Vec::new();
        for (index, input) in inputs.iter().enumerate() {
            let sequence = index as u64 + 1;
            let time = input["time"]
                .as_i64()
                .ok_or_else(|| err("RESULT_INPUT_TIME"))?;
            let transaction = format!("ETX-{}", hash(input));
            if time < initial_ns
                || time > final_ns
                || self.owners.meta["transactions"][sequence.to_string()] != transaction
                || self.owners.meta["inputs"][text(&input["input_id"])?] != hash(input)
            {
                return Err(err("MEMORY_COMPLETION_PREFIX"));
            }
            let fact = json!({"sequence":sequence,"transaction":transaction,"input":input});
            if input["op"] == "FILL" {
                let source = boundary(onlyalpha_broker::Fact::decode(&input["broker_record"]))?;
                let applied = &self.owners.meta["spot"]["fills"][source.identity()];
                if applied["digest"] != onlyalpha_broker::digest(&input["broker_record"]) {
                    return Err(err("EXECUTION_SPOT_SETTLEMENT_SOURCE"));
                }
                trades.push(fact.clone());
            }
            facts.push(fact);
        }
        let totals = self.owners.reconcile_spot()?;
        let mut source = json!({"schema_version":1,"kind":"UNPUBLISHED_MEMORY_EXECUTION",
            "configuration":hash(&self.owners.config),"inputs":hash(&json!(inputs)),"rows":inputs.len()});
        if let Some(head) = broker_head {
            fp(&json!(head))?;
            source["broker_source_head"] = json!(head);
        }
        let reconciliation = json!({"schema_version":1,"source":source,"status":"MATCHED","totals":totals,"differences":[]});
        let manifest = json!({"schema_version":1,"configuration":hash(&self.owners.config),
            "kernel_artifact":binding["kernel_artifact"],"input_pin":binding["input_pin"],
            "initial_time":OnlyTimestamp::from_unix_nanos(initial_ns.into()).to_record(),
            "final_time":OnlyTimestamp::from_unix_nanos(final_ns.into()).to_record(),
            "inputs":inputs.iter().map(hash).collect::<Vec<_>>()});
        let mut performance = json!({"schema_version":1,"status":"UNAVAILABLE",
            "reason":"SPOT_PORTFOLIO_VALUATION_UNAVAILABLE","summary":null,"timeline":[]});
        let mut equity = Vec::new();
        if inputs.iter().any(|input| input["op"] == "SPOT_VALUATION") {
            match self
                .owners
                .account
                .performance(&OnlyTimestamp::from_unix_nanos(initial_ns.into()))
            {
                Ok(result) => {
                    performance = result.record();
                    equity = equity_points(inputs, &performance)?;
                }
                Err(error) if error.to_string() == "ACCOUNT_SPOT_EQUITY_UNAVAILABLE" => (),
                Err(error) => return Err(Error(error.to_string())),
            }
        }
        let result = self
            .owners
            .assemble_transcript(
                &manifest,
                &json!({"schema_version":1,"status":"COMPLETED","reason":null}),
                TranscriptParts {
                    source,
                    reconciliation,
                    runtime_performance: performance,
                    facts,
                    trades,
                },
            )?
            .into_record();
        if result["run"]["status"] != "COMPLETED" {
            return Err(err("MEMORY_ECONOMIC_COMPLETION_REFUSED"));
        }
        Ok(FinishedWorkingReplay {
            completed: CompletedWorkingState {
                state: self.owners.state_data(),
                result,
                account_checkpoint: boundary(self.owners.account.checkpoint_record())?.0,
                equity_points: equity,
            },
            attribution: None,
            cash_position_fills: Vec::new(),
        })
    }
}
// Project the Account owner's actual complete timeline once. This is the same
// prefix/high-water/drawdown relation used by the existing result reader, with
// Account's own drawdown reducer and final summary as the numerical authority.
pub(crate) fn equity_points<'a>(
    inputs: impl IntoIterator<Item = &'a Value>,
    performance: &Value,
) -> Result<Vec<Value>, Error> {
    use onlyalpha_domain::numeric::OnlyDecimal;
    let number = |v: &Value| -> Result<OnlyDecimal, Error> {
        boundary(
            v.as_str()
                .ok_or_else(|| err("RESULT_ACCOUNT_DECIMAL"))?
                .parse(),
        )
    };
    let causes = inputs
        .into_iter()
        .enumerate()
        .map(|(i, v)| (hash(v), i as u64 + 1))
        .collect::<BTreeMap<_, _>>();
    let mut peak = number(&performance["summary"]["initial_equity"])?;
    let mut maximum: Option<OnlyDecimal> = None;
    let mut previous = 0;
    let mut points = Vec::new();
    for (index, point) in performance["timeline"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| err("RESULT_ACCOUNT_TIMELINE"))?
        .iter()
        .enumerate()
    {
        let prefix = if index == 0 {
            if point["source"] != "ACCOUNT_CREATED" {
                return Err(err("RESULT_ACCOUNT_GENESIS"));
            }
            0
        } else {
            *causes
                .get(
                    point["provenance"]["upstream_cause"]
                        .as_str()
                        .ok_or_else(|| err("RESULT_ACCOUNT_CAUSE"))?,
                )
                .ok_or_else(|| err("RESULT_ACCOUNT_CAUSE"))?
        };
        if prefix < previous {
            return Err(err("RESULT_ACCOUNT_PREFIX"));
        }
        previous = prefix;
        let nav = number(&point["snapshot"]["equity"])?;
        if nav > peak {
            peak = nav.clone();
        }
        let drawdown = boundary(onlyalpha_account::equity_drawdown(&nav, &peak))?;
        if let Some(d) = &drawdown
            && maximum.as_ref().is_none_or(|m| d < m)
        {
            maximum = Some(d.clone());
        }
        points.push(json!({"execution_prefix":prefix,"account_sequence":point["account_sequence"],"nav":nav.to_string(),"high_water_mark":peak.to_string(),"drawdown":drawdown.map(|d|d.to_string())}));
    }
    let expected = if performance["summary"]["maximum_drawdown"].is_null() {
        None
    } else {
        Some(number(&performance["summary"]["maximum_drawdown"])?)
    };
    if maximum != expected
        || number(
            &points
                .last()
                .ok_or_else(|| err("RESULT_ACCOUNT_TIMELINE"))?["nav"],
        )? != number(&performance["summary"]["final_equity"])?
    {
        return Err(err("RESULT_ACCOUNT_SUMMARY"));
    }
    Ok(points)
}

#[cfg(test)]
#[path = "tests/working_state_tests.rs"]
mod tests;
