use super::{WorkingState, WorkingStep};
use crate::{Error, model::*};
use onlyalpha_domain::{
    identifiers::OnlyClusterId,
    numeric::{OnlyDecimal, only_add},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub use onlyalpha_position::CashPositionValue as AttributionOwnerPosition;

/// The strategy ledger observation from the same working prefix as the Account.
#[derive(Debug)]
pub struct AttributionOwnerLedger {
    pub cluster: OnlyClusterId,
    pub revision: String,
    pub checkpoint: String,
    pub equity: OnlyDecimal,
    pub sequence: u64,
}

/// Owner facts captured at one finite working prefix. Runtime binds the prefix
/// to the exact observed bar and phase before it offers a verified read.
#[derive(Debug)]
pub struct AttributionOwnerCut {
    seal: Arc<()>,
    execution_prefix: u64,
    account_sequence: u64,
    account_checkpoint: String,
    account_journal_len: usize,
    cash: OnlyDecimal,
    market_value: OnlyDecimal,
    equity: OnlyDecimal,
    position_sequence: u64,
    position_checkpoint: String,
    positions: Vec<AttributionOwnerPosition>,
    valuation_source_ref: Option<String>,
    ledger: AttributionOwnerLedger,
    ledger_journal_len: usize,
}

impl AttributionOwnerCut {
    pub fn execution_prefix(&self) -> u64 {
        self.execution_prefix
    }
    pub fn account_sequence(&self) -> u64 {
        self.account_sequence
    }
    pub fn account_checkpoint(&self) -> &str {
        &self.account_checkpoint
    }
    pub fn cash(&self) -> &OnlyDecimal {
        &self.cash
    }
    pub fn market_value(&self) -> &OnlyDecimal {
        &self.market_value
    }
    pub fn equity(&self) -> &OnlyDecimal {
        &self.equity
    }
    pub fn position_sequence(&self) -> u64 {
        self.position_sequence
    }
    pub fn position_checkpoint(&self) -> &str {
        &self.position_checkpoint
    }
    pub fn positions(&self) -> &[AttributionOwnerPosition] {
        &self.positions
    }
    pub fn valuation_source_ref(&self) -> Option<&str> {
        self.valuation_source_ref.as_deref()
    }
    pub fn ledger(&self) -> &AttributionOwnerLedger {
        &self.ledger
    }
}

/// An applied fee tied to the original fill and owning Fee instruction.
#[derive(Debug)]
pub struct AttributionOwnerFee {
    pub execution_prefix: u64,
    pub time_ns: i64,
    pub transaction: String,
    pub trade: String,
    pub fee_instruction: String,
    pub charges: OnlyDecimal,
    pub rebates: OnlyDecimal,
}

/// Selected owner facts derived alongside the completed economics of a finite
/// run. The prefix interval includes events after start through end.
#[derive(Debug)]
pub struct AttributionOwnerWindow {
    pub start: AttributionOwnerCut,
    pub end: AttributionOwnerCut,
    pub fees: Vec<AttributionOwnerFee>,
    pub account_no_external_flows: bool,
    pub ledger_no_capital_flows: bool,
}

impl WorkingState {
    /// Read both books and balances at the current prefix. A held security
    /// requires an accepted valuation at this prefix. The flat case requires
    /// verified zero quantity on both position and allocation books.
    pub fn attribution_cut(
        &self,
        valuation: Option<&WorkingStep>,
    ) -> Result<AttributionOwnerCut, Error> {
        self.ready()?;
        let config = &self.owners.config;
        let [instrument] = array(&config["instruments"])? else {
            return Err(err("ATTRIBUTION_OWNER_SCOPE"));
        };
        let mut profiles = config["profiles"]
            .as_object()
            .ok_or_else(|| err("ATTRIBUTION_OWNER_SCOPE"))?
            .iter();
        let (cluster, profile) = profiles
            .next()
            .ok_or_else(|| err("ATTRIBUTION_OWNER_SCOPE"))?;
        if config["schema_version"] != 2
            || config["runtime_kind"] != "BACKTEST"
            || profiles.next().is_some()
            || self.evidence_binding.is_none()
        {
            return Err(err("ATTRIBUTION_OWNER_SCOPE"));
        }

        let (account, account_checkpoint) = boundary(self.owners.account.checkpoint_record())?;
        let account_state = &account["state"]["snapshot"];
        let (position, position_checkpoint) = boundary(self.owners.position.checkpoint_record())?;
        let position_state = &position["state"];
        let (ledger, ledger_checkpoint) = boundary(self.owners.ledger.checkpoint_record())?;
        let ledger_state = boundary(self.owners.ledger.snapshot(cluster))?;
        if account_state["account_type"] != "CASH"
            || account_state["status"] != "ACTIVE"
            || position_state["stale"]
                .as_object()
                .is_none_or(|v| !v.is_empty())
            || ledger_state["flags"]
                .as_array()
                .is_none_or(|v| !v.is_empty())
        {
            return Err(err("ATTRIBUTION_OWNER_QUALITY"));
        }

        let market_value = amount(&account_state["market_value"])?;
        let (positions, valuation_source_ref) = if let Some(step) = valuation {
            let payload = &step.input["payload"];
            let execution_cause = hash(&step.input);
            let [mark] = array(&payload["marks"])? else {
                return Err(err("ATTRIBUTION_OWNER_VALUATION"));
            };
            let mut intent = payload.clone();
            intent["time"] = step.input["time"].clone();
            let account_valuation = array(&account["journal"])?
                .last()
                .ok_or_else(|| err("ATTRIBUTION_OWNER_VALUATION"))?;
            if !Arc::ptr_eq(&self.seal, &step.seal)
                || step.sequence != self.sequence()
                || step.input["op"] != "VALUATION"
                || mark["instrument"] != instrument["id"]
                || mark["time"] != step.input["time"]
                || payload["position_evidence"] != position_checkpoint
                || account_state["position_evidence"] != position_checkpoint
                || account_state["valuation_version"] != payload["version"]
                || account_state["economic_version"] != payload["economic_version"]
                || account_valuation["op"] != "VALUATION"
                || account_valuation["cause"] != execution_cause
                || account_valuation["payload"]["intent"] != intent
                || account_valuation["payload"]["position_ref"] != position_checkpoint
            {
                return Err(err("ATTRIBUTION_OWNER_VALUATION"));
            }
            let positions = boundary(self.owners.position.cash_position_values(&intent))?;
            (positions, Some(id(&mark["source_ref"])?.to_owned()))
        } else {
            for book in array(&position_state["accounts"])?
                .iter()
                .chain(array(&position_state["allocations"])?)
            {
                if !amount(&book["snapshot"]["quantity"])?.is_zero() {
                    return Err(err("ATTRIBUTION_OWNER_VALUATION_REQUIRED"));
                }
            }
            (Vec::new(), None)
        };
        let position_total = positions
            .iter()
            .try_fold("0".parse::<OnlyDecimal>()?, |total, line| {
                only_add(&total, &line.market_value)
            })?;
        let cash = amount(&account_state["cash"])?;
        let equity = amount(&account_state["equity"])?;
        if position_total != market_value || only_add(&cash, &market_value)? != equity {
            return Err(err("ATTRIBUTION_OWNER_EQUITY_RELATION"));
        }

        Ok(AttributionOwnerCut {
            seal: Arc::clone(&self.seal),
            execution_prefix: self.sequence(),
            account_sequence: uint(&account_state["sequence"])?,
            account_checkpoint,
            account_journal_len: array(&account["journal"])?.len(),
            cash,
            market_value,
            equity,
            position_sequence: uint(&position_state["sequence"])?,
            position_checkpoint,
            positions,
            valuation_source_ref,
            ledger: AttributionOwnerLedger {
                cluster: text(&ledger_state["cluster"])?.parse()?,
                revision: id(&profile["revision"])?.to_owned(),
                checkpoint: ledger_checkpoint,
                equity: amount(&ledger_state["equity"])?,
                sequence: uint(&ledger_state["runtime_sequence"])?,
            },
            ledger_journal_len: array(&ledger["journal"])?.len(),
        })
    }

    pub(super) fn check_attribution_cuts(
        &self,
        binding: &Value,
        start: &AttributionOwnerCut,
        end: &AttributionOwnerCut,
    ) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.seal, &start.seal)
            || !Arc::ptr_eq(&self.seal, &end.seal)
            || self.evidence_binding.as_deref() != Some(hash(binding).as_str())
            || start.execution_prefix > end.execution_prefix
            || end.execution_prefix > self.sequence()
            || start.account_journal_len > end.account_journal_len
            || start.ledger_journal_len > end.ledger_journal_len
        {
            return Err(err("ATTRIBUTION_OWNER_PREFIX"));
        }
        Ok(())
    }
}

pub(super) fn owner_window(
    start: AttributionOwnerCut,
    end: AttributionOwnerCut,
    facts: &[Value],
    expected_fees: &BTreeMap<String, Value>,
    account: &Value,
    ledger: &Value,
) -> Result<AttributionOwnerWindow, Error> {
    let mut causes = BTreeMap::new();
    let mut fees = Vec::new();
    for fact in facts {
        let prefix = uint(&fact["sequence"])?;
        let transaction = text(&fact["transaction"])?;
        let cause = transaction
            .strip_prefix("ETX-")
            .ok_or_else(|| err("ATTRIBUTION_OWNER_PREFIX"))?;
        if causes.insert(cause, prefix).is_some() {
            return Err(err("ATTRIBUTION_OWNER_PREFIX"));
        }
        let input = &fact["input"];
        if prefix <= start.execution_prefix
            || prefix > end.execution_prefix
            || input["op"] != "FILL"
        {
            continue;
        }
        let trade = id(&input["payload"]["trade"])?;
        let application = expected_fees
            .get(trade)
            .ok_or_else(|| err("ATTRIBUTION_OWNER_FEE"))?;
        let entry = &application["entry"];
        if application["cluster"] != input["cluster"] || entry["order"] != input["payload"]["order"]
        {
            return Err(err("ATTRIBUTION_OWNER_FEE"));
        }
        fees.push(AttributionOwnerFee {
            execution_prefix: prefix,
            time_ns: input["time"]
                .as_i64()
                .ok_or_else(|| err("RESULT_INPUT_TIME"))?,
            transaction: transaction.to_owned(),
            trade: trade.to_owned(),
            fee_instruction: id(&entry["fee_instruction"])?.to_owned(),
            charges: amount(&entry["charges"])?,
            rebates: amount(&entry["rebates"])?,
        });
    }
    let fees_by_prefix = fees.iter().map(|fee| (fee.execution_prefix, fee)).collect();
    let account_no_external_flows = verify_owner_journal(
        &account["journal"],
        &causes,
        (start.execution_prefix, start.account_journal_len),
        (end.execution_prefix, end.account_journal_len),
        &[
            "RESERVE",
            "STAGE",
            "RELEASE",
            "TRADE",
            "VALUATION",
            "SETTLE",
        ],
        &fees_by_prefix,
    )?;
    let ledger_no_capital_flows = verify_owner_journal(
        &ledger["journal"],
        &causes,
        (start.execution_prefix, start.ledger_journal_len),
        (end.execution_prefix, end.ledger_journal_len),
        &[
            "ACTIVATE",
            "RESERVE",
            "STAGE",
            "RELEASE",
            "TRADE",
            "VALUATION",
            "SETTLEMENT",
        ],
        &fees_by_prefix,
    )?;
    Ok(AttributionOwnerWindow {
        start,
        end,
        fees,
        account_no_external_flows,
        ledger_no_capital_flows,
    })
}

fn array(value: &Value) -> Result<&[Value], Error> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| err("ATTRIBUTION_OWNER_ARRAY"))
}

fn amount(value: &Value) -> Result<OnlyDecimal, Error> {
    Ok(text(value)?.parse()?)
}

// Check that every owner occurrence belongs on the right side of both cuts.
// Recognized non-flow operations establish the absence of flows in the window.
fn verify_owner_journal(
    journal: &Value,
    causes: &BTreeMap<&str, u64>,
    (start_prefix, start_len): (u64, usize),
    (end_prefix, end_len): (u64, usize),
    non_flow_operations: &[&str],
    fees: &BTreeMap<u64, &AttributionOwnerFee>,
) -> Result<bool, Error> {
    let journal = array(journal)?;
    if end_len > journal.len() {
        return Err(err("ATTRIBUTION_OWNER_JOURNAL_PREFIX"));
    }
    let mut only_non_flows = true;
    let mut booked = BTreeSet::new();
    for (index, command) in journal.iter().enumerate() {
        let prefix = *causes
            .get(text(&command["cause"])?)
            .ok_or_else(|| err("ATTRIBUTION_OWNER_JOURNAL_CAUSE"))?;
        if (prefix <= start_prefix) != (index < start_len)
            || (prefix <= end_prefix) != (index < end_len)
        {
            return Err(err("ATTRIBUTION_OWNER_JOURNAL_PREFIX"));
        }
        if index >= start_len && index < end_len {
            let operation = text(&command["op"])?;
            only_non_flows &= non_flow_operations.contains(&operation);
            if operation == "TRADE" {
                let fee = fees
                    .get(&prefix)
                    .ok_or_else(|| err("ATTRIBUTION_OWNER_FEE_CAUSE"))?;
                let payload = &command["payload"];
                if !booked.insert(prefix)
                    || command["time"].as_i64() != Some(fee.time_ns)
                    || payload["execution"] != fee.transaction
                    || payload["trade"] != fee.trade
                    || payload["fee_instruction"] != fee.fee_instruction
                    || amount(&payload["charges"])? != fee.charges
                    || amount(&payload["rebates"])? != fee.rebates
                {
                    return Err(err("ATTRIBUTION_OWNER_FEE_CAUSE"));
                }
            }
        }
    }
    if booked.len() != fees.len() {
        return Err(err("ATTRIBUTION_OWNER_FEE_CAUSE"));
    }
    Ok(only_non_flows)
}

#[cfg(test)]
#[path = "tests/attribution_owner_tests.rs"]
mod tests;
