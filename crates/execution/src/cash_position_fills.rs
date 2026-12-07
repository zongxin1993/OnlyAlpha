use super::{WorkingState, WorkingStep};
use crate::{Error, model::*};
use onlyalpha_domain::{
    base::OnlyDomainModel, identifiers::OnlyInstrumentId, numeric::OnlyDecimal, value::OnlyCurrency,
};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

/// The current Position allocation book of the only strategy cluster and instrument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashAllocationBook {
    pub id: String,
    pub quantity: OnlyDecimal,
    pub remaining_cost: OnlyDecimal,
    pub realized_exact: OnlyDecimal,
}

/// One allocation read taken before the specified fill advances the working owner.
#[derive(Debug)]
pub struct CashFillBefore {
    seal: Arc<()>,
    execution_prefix: u64,
    input_fingerprint: String,
    book: Option<CashAllocationBook>,
}

/// An allocation transition captured around one applied fill of the working owner.
#[derive(Debug)]
pub struct CashFillObservation {
    before: CashFillBefore,
    after: CashAllocationBook,
}

/// One applied fill and Fee Application from a completed finite economic replay.
#[derive(Debug)]
#[non_exhaustive]
pub struct VerifiedCashPositionFill {
    pub execution_prefix: u64,
    pub time_ns: i64,
    pub transaction: String,
    pub trade: String,
    pub order: String,
    pub cluster: String,
    pub instrument: OnlyInstrumentId,
    pub currency: OnlyCurrency,
    pub before: Option<CashAllocationBook>,
    pub after: CashAllocationBook,
    pub fee_instruction: String,
    pub charges: OnlyDecimal,
    pub rebates: OnlyDecimal,
}

impl WorkingState {
    /// Observe the authorized allocation before this fill. The token must be
    /// consumed against the immediate applied step of this same working owner.
    pub fn cash_fill_before(&self, input: &Value) -> Result<CashFillBefore, Error> {
        let (cluster, instrument) = self.cash_fill_scope()?;
        let relation = self.owners.relation(input)?;
        if input["op"] != "FILL"
            || relation["cluster"] != cluster
            || relation["instrument"] != instrument
        {
            return Err(err("EXECUTION_CASH_FILL_SCOPE"));
        }
        Ok(CashFillBefore {
            seal: Arc::clone(&self.seal),
            execution_prefix: self.sequence(),
            input_fingerprint: hash(input),
            book: self.read_cash_allocation(cluster, instrument)?,
        })
    }

    /// Observe the allocation immediately after the exact fill was applied.
    pub fn cash_fill_after(
        &self,
        before: CashFillBefore,
        step: &WorkingStep,
    ) -> Result<CashFillObservation, Error> {
        if !Arc::ptr_eq(&self.seal, &before.seal)
            || !Arc::ptr_eq(&self.seal, &step.seal)
            || before.execution_prefix.checked_add(1) != Some(step.sequence)
            || step.sequence != self.sequence()
            || step.input["op"] != "FILL"
            || before.input_fingerprint != hash(&step.input)
        {
            return Err(err("EXECUTION_CASH_FILL_PREFIX"));
        }
        let after = self
            .cash_allocation_snapshot()?
            .ok_or_else(|| err("EXECUTION_CASH_FILL_ALLOCATION"))?;
        Ok(CashFillObservation { before, after })
    }

    /// Read the allocation at the current prefix. A closed book retains its
    /// identity and zero quantity. `None` represents a book that never opened.
    pub fn cash_allocation_snapshot(&self) -> Result<Option<CashAllocationBook>, Error> {
        let (cluster, instrument) = self.cash_fill_scope()?;
        self.read_cash_allocation(cluster, instrument)
    }

    fn cash_fill_scope(&self) -> Result<(&str, &str), Error> {
        self.ready()?;
        let config = &self.owners.config;
        // Configuration 2 constructs the unit-multiplier cash/long owners.
        let scope = || err("EXECUTION_CASH_FILL_SCOPE");
        let instruments = config["instruments"].as_array().ok_or_else(scope)?;
        let [instrument] = instruments.as_slice() else {
            return Err(scope());
        };
        let profiles = config["profiles"].as_object().ok_or_else(scope)?;
        let (cluster, profile) = profiles.iter().next().ok_or_else(scope)?;
        if config["schema_version"] != 2
            || config["runtime_kind"] != "BACKTEST"
            || self.evidence_binding.is_none()
            || profiles.len() != 1
            || profile["instruments"].as_array().map(Vec::as_slice)
                != Some(std::slice::from_ref(&instrument["id"]))
        {
            return Err(scope());
        }
        Ok((cluster, text(&instrument["id"])?))
    }

    fn read_cash_allocation(
        &self,
        cluster: &str,
        instrument: &str,
    ) -> Result<Option<CashAllocationBook>, Error> {
        let book = match self.owners.position.cluster(cluster, instrument) {
            Ok(book) => book,
            Err(error) if error.0 == "POSITION_ALLOCATION_NOT_FOUND" => return Ok(None),
            Err(error) => return Err(Error(error.to_string())),
        };
        let amount = |key: &str| -> Result<OnlyDecimal, Error> {
            Ok(book[key]
                .as_str()
                .ok_or_else(|| err("EXECUTION_CASH_FILL_ALLOCATION"))?
                .parse()?)
        };
        Ok(Some(CashAllocationBook {
            id: id(&book["id"])?.to_owned(),
            quantity: amount("quantity")?,
            remaining_cost: amount("cost")?,
            realized_exact: amount("realized_exact")?,
        }))
    }

    pub(super) fn verified_cash_position_fills(
        &self,
        binding: &Value,
        trades: &[Value],
        fees: &BTreeMap<String, Value>,
        observations: Vec<CashFillObservation>,
    ) -> Result<Vec<VerifiedCashPositionFill>, Error> {
        let (cluster, instrument) = self.cash_fill_scope()?;
        if self.evidence_binding.as_deref() != Some(hash(binding).as_str())
            || observations.len() != trades.len()
        {
            return Err(err("EXECUTION_CASH_FILL_PREFIX"));
        }
        let instrument: OnlyInstrumentId = instrument.parse()?;
        let currency = OnlyCurrency::from_record(&self.owners.config["currency"])?;
        observations
            .into_iter()
            .zip(trades)
            .map(|(observation, fact)| {
                let input = &fact["input"];
                let execution_prefix = uint(&fact["sequence"])?;
                let transaction = format!("ETX-{}", observation.before.input_fingerprint);
                if !Arc::ptr_eq(&self.seal, &observation.before.seal)
                    || observation.before.execution_prefix.checked_add(1) != Some(execution_prefix)
                    || fact["transaction"] != transaction
                {
                    return Err(err("EXECUTION_CASH_FILL_PREFIX"));
                }
                let payload = &input["payload"];
                let trade = id(&payload["trade"])?;
                let fee = fees
                    .get(trade)
                    .ok_or_else(|| err("EXECUTION_CASH_FILL_FEE"))?;
                let entry = &fee["entry"];
                if fee["cluster"] != cluster
                    || entry["trade"] != trade
                    || entry["order"] != payload["order"]
                    || entry["fee_instruction"] != payload["fees"]["instruction"]
                    || payload["fees"]["currency"] != self.owners.config["currency"]
                {
                    return Err(err("EXECUTION_CASH_FILL_FEE"));
                }
                Ok(VerifiedCashPositionFill {
                    execution_prefix,
                    time_ns: input["time"]
                        .as_i64()
                        .ok_or_else(|| err("RESULT_INPUT_TIME"))?,
                    transaction,
                    trade: trade.to_owned(),
                    order: id(&entry["order"])?.to_owned(),
                    cluster: cluster.to_owned(),
                    instrument: instrument.clone(),
                    currency: currency.clone(),
                    before: observation.before.book,
                    after: observation.after,
                    fee_instruction: id(&entry["fee_instruction"])?.to_owned(),
                    charges: text(&entry["charges"])?.parse()?,
                    rebates: text(&entry["rebates"])?.parse()?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "tests/cash_position_fill_tests.rs"]
mod tests;
