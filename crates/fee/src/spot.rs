use crate::model::{Error, currency, err, exact_amount, fields, num, text};
use bigdecimal::Zero;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn charge(
    record: &Value,
    amount_field: &str,
    credit_asset: &Value,
) -> Result<(String, Value), Error> {
    fields(record, &[amount_field, "from_credit"])?;
    let money = &record[amount_field];
    fields(money, &["schema_version", "currency", "amount"])?;
    if money["schema_version"] != 1 {
        return Err(err("FEE_SPOT_MONEY_SCHEMA"));
    }
    let asset = &money["currency"];
    let precision = currency(asset)?;
    let code = text(&asset["code"])?;
    let n = num(&money["amount"])?;
    if n.is_zero() {
        return Err(err("FEE_SPOT_AMOUNT"));
    }
    let from_credit = record["from_credit"]
        .as_bool()
        .ok_or_else(|| err("FEE_SPOT_SOURCE"))?;
    if from_credit && asset != credit_asset {
        return Err(err("FEE_SPOT_SOURCE"));
    }
    let canonical =
        json!({"schema_version":1,"currency":asset,"amount":exact_amount(&n,precision)?});
    Ok((
        code.into(),
        json!({amount_field:canonical,"from_credit":from_credit}),
    ))
}

/// Canonical fee ceilings of an installed policy. Same-asset spending and fee
/// ceilings are separate. A receipt-side charge may only use that receipt asset.
pub fn spot_budget(budget: &Value, credit_asset: &Value) -> Result<Value, Error> {
    currency(credit_asset)?;
    let budget = budget
        .as_array()
        .filter(|rows| rows.len() <= 64)
        .ok_or_else(|| err("FEE_SPOT_BUDGET"))?;
    let mut canonical = BTreeMap::new();
    for row in budget {
        let (code, cap) = charge(row, "maximum", credit_asset)?;
        if canonical.insert(code, cap).is_some() {
            return Err(err("FEE_SPOT_DUPLICATE_ASSET"));
        }
    }
    Ok(json!(canonical))
}

/// Check the complete proved per-fill schedule against the original cumulative
/// budget. The caller owns the original Broker fact and must preserve its identity.
pub fn spot_charges(
    budget: &Value,
    prior_totals: &Value,
    observed: &Value,
    credit_asset: &Value,
) -> Result<(Value, Value), Error> {
    let mut totals = prior_totals
        .as_object()
        .ok_or_else(|| err("FEE_SPOT_TOTALS"))?
        .clone();
    let observed = observed
        .as_array()
        .filter(|rows| rows.len() <= 64)
        .ok_or_else(|| err("FEE_SPOT_EVIDENCE"))?;
    let mut charges = BTreeMap::new();
    for row in observed {
        let (code, actual) = charge(row, "amount", credit_asset)?;
        let cap = &budget[&code];
        if cap["maximum"]["currency"] != actual["amount"]["currency"]
            || cap["from_credit"] != actual["from_credit"]
        {
            return Err(err("FEE_SPOT_BUDGET_SCOPE"));
        }
        let previous = totals.get(&code).map(num).transpose()?.unwrap_or_default();
        let total = previous + num(&actual["amount"]["amount"])?;
        if total > num(&cap["maximum"]["amount"])? {
            return Err(err("FEE_SPOT_BUDGET_EXCEEDED"));
        }
        let precision = currency(&actual["amount"]["currency"])?;
        totals.insert(code.clone(), exact_amount(&total, precision)?);
        if charges.insert(code, actual).is_some() {
            return Err(err("FEE_SPOT_DUPLICATE_ASSET"));
        }
    }
    Ok((
        json!(charges.into_values().collect::<Vec<_>>()),
        Value::Object(totals),
    ))
}

#[cfg(test)]
#[path = "tests/spot_charges.rs"]
mod tests;
