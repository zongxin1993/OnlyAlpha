use crate::model::{
    AXES, Error, Instruction, bounded, day, digest, err, fields, fingerprint, id, money, number,
    scope, text, time,
};
use bigdecimal::Zero;
use onlyalpha_domain::{base::OnlyDomainModel, value::OnlyCurrency};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn amount(record: &Value) -> Result<Value, Error> {
    fields(record, &["schema_version", "currency", "amount"])?;
    if record["schema_version"] != 1 {
        return Err(err("SETTLEMENT_SPOT_AMOUNT_SCHEMA"));
    }
    let currency =
        OnlyCurrency::from_record(&record["currency"]).map_err(|error| Error(error.to_string()))?;
    if currency.to_record() != record["currency"] || number(&record["amount"])?.is_zero() {
        return Err(err("SETTLEMENT_SPOT_AMOUNT"));
    }
    Ok(json!({"schema_version":1,"currency":currency.to_record(),
        "amount":money(&record["amount"],currency.precision())?}))
}

pub(crate) fn compile(mut input: Value) -> Result<Instruction, Error> {
    fields(
        &input,
        &[
            "schema_version",
            "scope",
            "order",
            "trade",
            "side",
            "base",
            "quote",
            "fees",
            "trading_day",
            "time",
            "policy",
            "provenance",
        ],
    )?;
    scope(&input["scope"])?;
    if input["scope"]["runtime_kind"] != "BACKTEST" {
        return Err(err("SETTLEMENT_SPOT_RUNTIME"));
    }
    id(&input["order"])?;
    id(&input["trade"])?;
    fields(&input["policy"], &["id", "version", "kind"])?;
    if input["policy"]["kind"] != "SPOT" || input["policy"]["id"] != "IMMEDIATE_SPOT" {
        return Err(err("SETTLEMENT_SPOT_POLICY"));
    }
    fingerprint(&input["policy"]["version"])?;
    fields(
        &input["provenance"],
        &["reference", "fingerprint", "instruction"],
    )?;
    id(&input["provenance"]["reference"])?;
    id(&input["provenance"]["instruction"])?;
    fingerprint(&input["provenance"]["fingerprint"])?;
    let base = amount(&input["base"])?;
    let quote = amount(&input["quote"])?;
    if base["currency"]["code"] == quote["currency"]["code"] {
        return Err(err("SETTLEMENT_SPOT_SAME_ASSET"));
    }
    let (debit, credit) = match text(&input["side"])? {
        "BUY" => (&quote, &base),
        "SELL" => (&base, &quote),
        _ => return Err(err("SETTLEMENT_SIDE")),
    };
    let rows = input["fees"]
        .as_array()
        .filter(|rows| rows.len() <= 64)
        .ok_or_else(|| err("SETTLEMENT_SPOT_FEES"))?;
    let mut fees = BTreeMap::new();
    for row in rows {
        fields(row, &["amount", "from_credit"])?;
        let fee = amount(&row["amount"])?;
        let from_credit = row["from_credit"]
            .as_bool()
            .ok_or_else(|| err("SETTLEMENT_SPOT_FEE_SOURCE"))?;
        if from_credit
            && (fee["currency"] != credit["currency"]
                || number(&fee["amount"])? > number(&credit["amount"])?)
        {
            return Err(err("SETTLEMENT_SPOT_FEE_SOURCE"));
        }
        let code = text(&fee["currency"]["code"])?.to_owned();
        if fees
            .insert(code, json!({"amount":fee,"from_credit":from_credit}))
            .is_some()
        {
            return Err(err("SETTLEMENT_SPOT_DUPLICATE_FEE_ASSET"));
        }
    }
    let fees = json!(fees.into_values().collect::<Vec<_>>());
    let date = day(&input["trading_day"])?;
    input["time"] = time(&input["time"])?.to_record()["unix_nanos"].clone();
    let mut schedule = serde_json::Map::new();
    for axis in AXES {
        schedule.insert(axis.into(), date.to_record()["value"].clone());
    }
    let precision = u8::try_from(
        quote["currency"]["precision"]
            .as_u64()
            .expect("canonical currency"),
    )
    .map_err(|_| err("SETTLEMENT_SPOT_CURRENCY_PRECISION"))?;
    let quote_fee = fees
        .as_array()
        .expect("array")
        .iter()
        .filter(|fee| fee["amount"]["currency"] == quote["currency"])
        .try_fold(bigdecimal::BigDecimal::zero(), |total, fee| {
            Ok::<_, Error>(total + number(&fee["amount"]["amount"])?)
        })?;
    let gross_quote = number(&quote["amount"])?;
    let cash_flow = (if input["side"] == "BUY" {
        -gross_quote
    } else {
        gross_quote
    }) - quote_fee;
    let debit = debit.clone();
    let credit = credit.clone();
    input["base"] = base;
    input["quote"] = quote;
    input["fees"] = fees.clone();
    let mut record = json!({"schema_version":1,"input":input,"schedule":schedule,"debit":debit,
        "credit":credit,"fees":fees,"cash_flow":cash_flow.with_scale(i64::from(precision)).to_plain_string()});
    record["id"] = json!(format!("SINS-{}", digest(&record)));
    bounded(&record, 10240)?;
    Ok(Instruction { value: record })
}
