use super::{Error, MarketInput, boundary, err, hash, sha};
use crate::RunBinding;
use onlyalpha_domain::{
    base::OnlyDomainModel, identifiers::OnlyInstrumentId, numeric::OnlyDecimal, value::OnlyCurrency,
};
use onlyalpha_execution::{
    AttributionOwnerCut, AttributionOwnerFee, AttributionOwnerWindow, WorkingState, WorkingStep,
};
use serde_json::{Value, json};

/// Selects two exact MarketInput identities within a finite backtest's sample.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestAttributionSelection {
    start: String,
    end: String,
}

impl BacktestAttributionSelection {
    pub fn new(start: String, end: String) -> Result<Self, Error> {
        sha(&start)?;
        sha(&end)?;
        if start == end {
            return Err(err("ATTRIBUTION_SAME_CLOSE"));
        }
        Ok(Self { start, end })
    }
}

/// A post-valuation close verified against the frozen callback playback.
#[derive(Debug)]
pub struct VerifiedBacktestAttributionCut {
    identity: String,
    market_identity: String,
    instrument: OnlyInstrumentId,
    bar_source: String,
    bar_source_sequence: u64,
    time_nanos: i128,
    event_ordinal: u64,
    owner: AttributionOwnerCut,
}

impl VerifiedBacktestAttributionCut {
    pub fn identity(&self) -> &str {
        &self.identity
    }
    pub fn market_identity(&self) -> &str {
        &self.market_identity
    }
    pub fn instrument(&self) -> &OnlyInstrumentId {
        &self.instrument
    }
    pub fn bar_source(&self) -> &str {
        &self.bar_source
    }
    pub fn bar_source_sequence(&self) -> u64 {
        self.bar_source_sequence
    }
    pub fn time_nanos(&self) -> i128 {
        self.time_nanos
    }
    pub fn event_ordinal(&self) -> u64 {
        self.event_ordinal
    }
    pub fn owner(&self) -> &AttributionOwnerCut {
        &self.owner
    }
}

/// An applied fee with its occurrence in the same event order as the closes.
#[derive(Debug)]
pub struct VerifiedBacktestAttributionFee {
    event_ordinal: u64,
    owner: AttributionOwnerFee,
}

impl VerifiedBacktestAttributionFee {
    pub fn time_nanos(&self) -> i128 {
        i128::from(self.owner.time_ns)
    }
    pub fn event_ordinal(&self) -> u64 {
        self.event_ordinal
    }
    pub fn owner(&self) -> &AttributionOwnerFee {
        &self.owner
    }
}

/// Read-only projection of an unpublished, verified callback completion.
///
/// Produced only by successful completion with a selected window. It does not
/// grant product publication, Ready, or trading authority.
#[derive(Debug)]
pub struct VerifiedBacktestAttribution {
    run: String,
    execution: String,
    input_pin: String,
    calendar: String,
    account: String,
    currency: OnlyCurrency,
    start: VerifiedBacktestAttributionCut,
    end: VerifiedBacktestAttributionCut,
    fees: Vec<VerifiedBacktestAttributionFee>,
    account_no_external_flows: bool,
    ledger_no_capital_flows: bool,
    end_reconciliation_source: Option<String>,
}

impl VerifiedBacktestAttribution {
    pub fn run_fingerprint(&self) -> &str {
        &self.run
    }
    pub fn execution_fingerprint(&self) -> &str {
        &self.execution
    }
    pub fn input_pin(&self) -> &str {
        &self.input_pin
    }
    pub fn calendar_fingerprint(&self) -> &str {
        &self.calendar
    }
    pub fn account_id(&self) -> &str {
        &self.account
    }
    pub fn currency(&self) -> &OnlyCurrency {
        &self.currency
    }
    pub fn start(&self) -> &VerifiedBacktestAttributionCut {
        &self.start
    }
    pub fn end(&self) -> &VerifiedBacktestAttributionCut {
        &self.end
    }
    pub fn fees(&self) -> &[VerifiedBacktestAttributionFee] {
        &self.fees
    }
    pub fn account_no_external_flows(&self) -> bool {
        self.account_no_external_flows
    }
    pub fn ledger_no_capital_flows(&self) -> bool {
        self.ledger_no_capital_flows
    }
    /// Original Execution reconciliation only when the selected close has the
    /// exact terminal time and contains the entire completed economic prefix.
    pub fn end_reconciliation_source(&self) -> Option<&str> {
        self.end_reconciliation_source.as_deref()
    }
}

pub(super) struct AttributionCapture<'a> {
    selection: &'a BacktestAttributionSelection,
    start: Option<(CloseWitness, AttributionOwnerCut)>,
    end: Option<(CloseWitness, AttributionOwnerCut)>,
}

pub(super) struct CloseWitness {
    market_identity: String,
    instrument: OnlyInstrumentId,
    bar_source: String,
    bar_source_sequence: u64,
    time_nanos: i128,
    event_ordinal: u64,
}

impl<'a> AttributionCapture<'a> {
    pub(super) fn new(selection: &'a BacktestAttributionSelection) -> Self {
        Self {
            selection,
            start: None,
            end: None,
        }
    }

    pub(super) fn observe(
        &mut self,
        input: &MarketInput,
        market_identity: String,
        fact_index: usize,
        valuation: Option<&WorkingStep>,
        working: &WorkingState,
        equity_point: &Value,
    ) -> Result<(), Error> {
        let slot = if market_identity == self.selection.start {
            &mut self.start
        } else if market_identity == self.selection.end {
            &mut self.end
        } else {
            return Ok(());
        };
        if slot.is_some() {
            return Err(err("ATTRIBUTION_DUPLICATE_CLOSE"));
        }
        let owner = working.attribution_cut(valuation)?;
        let observed_equity: OnlyDecimal = boundary(
            equity_point["nav"]
                .as_str()
                .ok_or_else(|| err("ATTRIBUTION_ACCOUNT_RELATION"))?
                .parse(),
        )?;
        if owner.account_sequence()
            != equity_point["account_sequence"]
                .as_u64()
                .ok_or_else(|| err("ATTRIBUTION_ACCOUNT_RELATION"))?
            || owner.equity() != &observed_equity
        {
            return Err(err("ATTRIBUTION_ACCOUNT_RELATION"));
        }
        let witness = CloseWitness {
            market_identity,
            instrument: input.bar().instrument_id().clone(),
            bar_source: input.source().to_owned(),
            bar_source_sequence: input.sequence(),
            time_nanos: i128::try_from(input.event_ns())
                .map_err(|_| err("ATTRIBUTION_CLOSE_TIME"))?,
            event_ordinal: u64::try_from(fact_index)
                .map_err(|_| err("ATTRIBUTION_CLOSE_ORDINAL"))?,
        };
        *slot = Some((witness, owner));
        Ok(())
    }

    pub(super) fn finish(self) -> Result<[(CloseWitness, AttributionOwnerCut); 2], Error> {
        let start = self.start.ok_or_else(|| err("ATTRIBUTION_START_CLOSE"))?;
        let end = self.end.ok_or_else(|| err("ATTRIBUTION_END_CLOSE"))?;
        if start.0.time_nanos >= end.0.time_nanos || start.0.event_ordinal >= end.0.event_ordinal {
            return Err(err("ATTRIBUTION_CLOSE_ORDER"));
        }
        Ok([start, end])
    }
}

impl VerifiedBacktestAttribution {
    pub(super) fn from_verified_playback(
        [start_witness, end_witness]: [CloseWitness; 2],
        owners: AttributionOwnerWindow,
        run: &RunBinding,
        settings: &Value,
        economic_result: &Value,
        facts: &[&Value],
    ) -> Result<Self, Error> {
        let run_record = run.record();
        let configuration = &settings["execution"];
        let currency = boundary(OnlyCurrency::from_record(&configuration["currency"]))?;
        let string = |value: &Value| -> Result<String, Error> {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| err("ATTRIBUTION_RUN_BINDING"))
        };
        let economic_source = &economic_result["source"];
        let economic_identity = string(&economic_source["inputs"])?;
        let calendar = hash(&settings["calendar"]);
        let finish_cut = |close: CloseWitness, owner: AttributionOwnerCut| {
            let ledger = owner.ledger();
            let identity = hash(&json!({
                "kind": "VERIFIED_CALLBACK_ATTRIBUTION_CLOSE",
                "schema_version": 1,
                "run": run.fingerprint(),
                "economic_result": economic_identity,
                "phase": "POST_VALUATION_CLOSE",
                "calendar": calendar,
                "market": close.market_identity,
                "unix_ns": close.time_nanos.to_string(),
                "event_ordinal": close.event_ordinal,
                "execution_prefix": owner.execution_prefix(),
                "account": [json!(owner.account_sequence()), json!(owner.account_checkpoint())],
                "position": [json!(owner.position_sequence()), json!(owner.position_checkpoint())],
                "ledger": [json!(ledger.sequence), json!(ledger.checkpoint)],
            }));
            VerifiedBacktestAttributionCut {
                identity,
                market_identity: close.market_identity,
                instrument: close.instrument,
                bar_source: close.bar_source,
                bar_source_sequence: close.bar_source_sequence,
                time_nanos: close.time_nanos,
                event_ordinal: close.event_ordinal,
                owner,
            }
        };
        let start = finish_cut(start_witness, owners.start);
        let end = finish_cut(end_witness, owners.end);
        let first =
            usize::try_from(start.event_ordinal).map_err(|_| err("ATTRIBUTION_CLOSE_ORDINAL"))?;
        let last =
            usize::try_from(end.event_ordinal).map_err(|_| err("ATTRIBUTION_CLOSE_ORDINAL"))?;
        let interval = facts
            .get(first..last)
            .ok_or_else(|| err("ATTRIBUTION_CLOSE_ORDINAL"))?;
        let mut owner_fees = owners.fees.into_iter().peekable();
        let mut fees = Vec::with_capacity(owner_fees.len());
        for row in interval {
            let Some(owner) = owner_fees.peek() else {
                break;
            };
            if row["family"] != "EXECUTION"
                || row["body"]["sequence"].as_u64() != Some(owner.execution_prefix)
            {
                continue;
            }
            if row["body"]["transaction"].as_str() != Some(&owner.transaction)
                || row["body"]["input"]["time"].as_i64() != Some(owner.time_ns)
            {
                return Err(err("ATTRIBUTION_FEE_RELATION"));
            }
            let event_ordinal = row["sequence"]
                .as_u64()
                .ok_or_else(|| err("ATTRIBUTION_FEE_ORDINAL"))?;
            let key = (i128::from(owner.time_ns), event_ordinal);
            if key <= (start.time_nanos, start.event_ordinal)
                || key > (end.time_nanos, end.event_ordinal)
            {
                return Err(err("ATTRIBUTION_FEE_INTERVAL"));
            }
            let owner = owner_fees.next().expect("peeked fee");
            fees.push(VerifiedBacktestAttributionFee {
                event_ordinal,
                owner,
            });
        }
        if owner_fees.next().is_some() {
            return Err(err("ATTRIBUTION_FEE_MISSING"));
        }
        let reconciliation = &economic_result["reconciliation"];
        let end_reconciliation_source = (reconciliation["status"] == "MATCHED"
            && reconciliation["source"] == *economic_source
            && economic_result["run"]["final_time"]["unix_nanos"]
                .as_i64()
                .map(i128::from)
                == Some(end.time_nanos)
            && economic_result["execution"]["transaction_count"].as_u64()
                == Some(end.owner.execution_prefix()))
        .then(|| {
            hash(&json!({
                "cut": end.identity,
                "reconciliation": reconciliation,
                "kind": "CALLBACK_TERMINAL_RECONCILIATION",
            }))
        });
        Ok(Self {
            run: run.fingerprint().to_owned(),
            execution: string(&run_record["execution"])?,
            input_pin: string(&run_record["input_pin"])?,
            calendar,
            account: string(&configuration["account"])?,
            currency,
            start,
            end,
            fees,
            account_no_external_flows: owners.account_no_external_flows,
            ledger_no_capital_flows: owners.ledger_no_capital_flows,
            end_reconciliation_source,
        })
    }
}
