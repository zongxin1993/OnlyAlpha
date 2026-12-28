use crate::model::{Decimal, Error, analytical, boolean, err, formatted, id, nonnegative, row};
use bigdecimal::Zero;
use onlyalpha_domain::{base::OnlyDomainModel, value::OnlyCurrency};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone)]
struct Amount {
    currency: OnlyCurrency,
    value: Decimal,
}

impl Amount {
    fn from_record(record: &Value) -> Result<Self, Error> {
        let fields = row(record, &["currency", "amount"])?;
        let currency = OnlyCurrency::from_record(&fields["currency"])?;
        if currency.to_record() != fields["currency"] {
            return Err(err("ACCOUNT_SPOT_CURRENCY"));
        }
        let value = nonnegative(&fields["amount"], currency.precision())?;
        Ok(Self { currency, value })
    }

    fn positive(record: &Value) -> Result<Self, Error> {
        let amount = Self::from_record(record)?;
        if amount.value.is_zero() {
            return Err(err("ACCOUNT_SPOT_AMOUNT"));
        }
        Ok(amount)
    }

    fn record(&self) -> Value {
        json!({"schema_version":1,"currency":self.currency.to_record(),
            "amount":formatted(&self.value,self.currency.precision())})
    }
}

#[derive(Clone)]
struct Reservation {
    principal: Amount,
    fees: BTreeMap<String, Amount>,
    closed: bool,
}

#[derive(Clone)]
pub(crate) struct SpotBalances {
    reporting_currency: String,
    balances: BTreeMap<String, Amount>,
    charges: BTreeMap<String, Decimal>,
    reservations: BTreeMap<String, Reservation>,
    valuation_rates: Option<BTreeMap<String, Decimal>>,
}

fn amounts(values: &Value, positive: bool) -> Result<BTreeMap<String, Amount>, Error> {
    let rows = values
        .as_array()
        .filter(|rows| rows.len() <= 64)
        .ok_or_else(|| err("ACCOUNT_SPOT_AMOUNTS"))?;
    let mut map = BTreeMap::new();
    for record in rows {
        let amount = if positive {
            Amount::positive(record)?
        } else {
            Amount::from_record(record)?
        };
        if map
            .insert(amount.currency.code().to_owned(), amount)
            .is_some()
        {
            return Err(err("ACCOUNT_SPOT_DUPLICATE_CURRENCY"));
        }
    }
    Ok(map)
}

pub(crate) fn normalize_payload(op: &str, record: &Value) -> Result<Value, Error> {
    let mut result = record.clone();
    if op == "SPOT_VALUATION" {
        row(record, &["rates"])?;
        if record["rates"].is_null() {
            return Ok(result);
        }
        let rates = record["rates"]
            .as_object()
            .filter(|rates| rates.len() <= 64)
            .ok_or_else(|| err("ACCOUNT_SPOT_VALUATION"))?;
        for (code, value) in rates {
            id(&json!(code))?;
            if analytical(value)? <= Decimal::zero() {
                return Err(err("ACCOUNT_SPOT_VALUATION"));
            }
        }
        return Ok(result);
    }
    match op {
        "SPOT_RESERVE" => {
            row(record, &["order", "principal", "fees"])?;
            result["principal"] = Amount::positive(&record["principal"])?.record();
            result["fees"] = json!(
                amounts(&record["fees"], true)?
                    .values()
                    .map(Amount::record)
                    .collect::<Vec<_>>()
            );
        }
        "SPOT_TRADE" => {
            row(record, &["order", "trade", "debit", "credit", "fees"])?;
            id(&record["trade"])?;
            let debit = Amount::positive(&record["debit"])?;
            let credit = Amount::positive(&record["credit"])?;
            if debit.currency.code() == credit.currency.code() {
                return Err(err("ACCOUNT_SPOT_SAME_PRINCIPAL_ASSET"));
            }
            result["debit"] = debit.record();
            result["credit"] = credit.record();
            let fees = record["fees"]
                .as_array()
                .filter(|fees| fees.len() <= 64)
                .ok_or_else(|| err("ACCOUNT_SPOT_AMOUNTS"))?;
            let mut normalized = BTreeMap::new();
            for fee in fees {
                let fee = fee
                    .as_object()
                    .filter(|row| row.len() == 2)
                    .ok_or_else(|| err("ACCOUNT_SPOT_FEE_SHAPE"))?;
                let amount = Amount::positive(
                    fee.get("amount")
                        .ok_or_else(|| err("ACCOUNT_SPOT_FEE_SHAPE"))?,
                )?;
                let from_credit = boolean(
                    fee.get("from_credit")
                        .ok_or_else(|| err("ACCOUNT_SPOT_FEE_SHAPE"))?,
                )?;
                if normalized
                    .insert(
                        amount.currency.code().to_owned(),
                        json!({"amount":amount.record(),"from_credit":from_credit}),
                    )
                    .is_some()
                {
                    return Err(err("ACCOUNT_SPOT_DUPLICATE_CURRENCY"));
                }
            }
            result["fees"] = json!(normalized.into_values().collect::<Vec<_>>());
        }
        "SPOT_RELEASE" => {
            row(record, &["order"])?;
        }
        _ => return Err(err("ACCOUNT_SPOT_OP")),
    }
    id(&record["order"])?;
    Ok(result)
}

impl SpotBalances {
    pub(crate) fn initial(config: &Value, cash: &Decimal) -> Result<Self, Error> {
        let currency = OnlyCurrency::from_record(&config["currency"])?;
        let balances = amounts(&config["spot_balances"], false)?;
        let reporting_currency = currency.code().to_owned();
        if !balances
            .get(&reporting_currency)
            .is_some_and(|n| n.currency == currency && n.value == *cash)
        {
            return Err(err("ACCOUNT_SPOT_INITIAL_REPORTING_BALANCE"));
        }
        Ok(Self {
            reporting_currency,
            balances,
            charges: BTreeMap::new(),
            reservations: BTreeMap::new(),
            valuation_rates: Some(BTreeMap::new()),
        })
    }

    pub(crate) fn initial_records(&self) -> Value {
        json!(
            self.balances
                .values()
                .map(Amount::record)
                .collect::<Vec<_>>()
        )
    }

    fn frozen(&self) -> BTreeMap<&str, Decimal> {
        let mut frozen = BTreeMap::new();
        for reservation in self
            .reservations
            .values()
            .filter(|reservation| !reservation.closed)
        {
            for amount in std::iter::once(&reservation.principal).chain(reservation.fees.values()) {
                *frozen.entry(amount.currency.code()).or_default() += &amount.value;
            }
        }
        frozen
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.reservations.len() > 512 {
            return Err(err("ACCOUNT_SPOT_RESERVATION_CAPACITY"));
        }
        for (code, required) in self.frozen() {
            if !self
                .balances
                .get(code)
                .is_some_and(|balance| balance.value >= required)
            {
                return Err(err("ACCOUNT_SPOT_INSUFFICIENT_ASSET"));
            }
        }
        for balance in self.balances.values() {
            let precision = balance.currency.precision();
            let amount = Value::String(formatted(&balance.value, precision));
            nonnegative(&amount, precision)?;
        }
        Ok(())
    }

    fn require_currency(&self, amount: &Amount) -> Result<(), Error> {
        if !self
            .balances
            .get(amount.currency.code())
            .is_some_and(|funds| funds.currency == amount.currency)
        {
            return Err(err("ACCOUNT_SPOT_UNKNOWN_ASSET"));
        }
        Ok(())
    }

    pub(crate) fn apply(&mut self, op: &str, record: &Value) -> Result<(), Error> {
        if op == "SPOT_VALUATION" {
            if record["rates"].is_null() {
                self.valuation_rates = None;
                return Ok(());
            }
            let rates = record["rates"]
                .as_object()
                .ok_or_else(|| err("ACCOUNT_SPOT_VALUATION"))?;
            self.valuation_rates = Some(
                rates
                    .iter()
                    .map(|(code, rate)| {
                        if code == &self.reporting_currency || !self.balances.contains_key(code) {
                            return Err(err("ACCOUNT_SPOT_VALUATION_CURRENCY"));
                        }
                        Ok((code.clone(), analytical(rate)?))
                    })
                    .collect::<Result<_, _>>()?,
            );
            return Ok(());
        }
        let order = id(&record["order"])?;
        match op {
            "SPOT_RESERVE" => {
                let principal = Amount::positive(&record["principal"])?;
                let fees = amounts(&record["fees"], true)?;
                self.require_currency(&principal)?;
                for fee in fees.values() {
                    self.require_currency(fee)?;
                }
                self.reservations.insert(
                    order,
                    Reservation {
                        principal,
                        fees,
                        closed: false,
                    },
                );
            }
            "SPOT_TRADE" => self.trade(&order, record)?,
            "SPOT_RELEASE" => {
                self.reservations
                    .get_mut(&order)
                    .ok_or_else(|| err("ACCOUNT_SPOT_RESERVATION_MISSING"))?
                    .closed = true;
            }
            _ => return Err(err("ACCOUNT_SPOT_OP")),
        }
        Ok(())
    }

    fn trade(&mut self, order: &str, record: &Value) -> Result<(), Error> {
        let debit = Amount::positive(&record["debit"])?;
        let credit = Amount::positive(&record["credit"])?;
        self.require_currency(&debit)?;
        self.require_currency(&credit)?;
        let fees = record["fees"]
            .as_array()
            .ok_or_else(|| err("ACCOUNT_SPOT_AMOUNTS"))?;
        let mut credit_fee = Decimal::zero();
        let reservation = self
            .reservations
            .get_mut(order)
            .filter(|held| !held.closed)
            .ok_or_else(|| err("ACCOUNT_SPOT_RESERVATION_MISSING"))?;
        if reservation.principal.currency != debit.currency
            || reservation.principal.value < debit.value
        {
            return Err(err("ACCOUNT_SPOT_PRINCIPAL_RESERVATION"));
        }
        reservation.principal.value -= &debit.value;
        self.balances
            .get_mut(debit.currency.code())
            .expect("checked currency")
            .value -= &debit.value;
        for fee in fees {
            let charge = Amount::positive(&fee["amount"])?;
            let code = charge.currency.code();
            if boolean(&fee["from_credit"])? {
                if charge.currency != credit.currency || charge.value > credit.value {
                    return Err(err("ACCOUNT_SPOT_FEE_FROM_CREDIT"));
                }
                credit_fee = charge.value.clone();
            } else {
                let held = reservation
                    .fees
                    .get_mut(code)
                    .filter(|amount| amount.currency == charge.currency)
                    .ok_or_else(|| err("ACCOUNT_SPOT_FEE_RESERVATION"))?;
                if held.value < charge.value {
                    return Err(err("ACCOUNT_SPOT_FEE_RESERVATION"));
                }
                held.value -= &charge.value;
                self.balances
                    .get_mut(code)
                    .expect("reserved currency")
                    .value -= &charge.value;
            }
            *self.charges.entry(code.to_owned()).or_default() += charge.value;
        }
        self.balances
            .get_mut(credit.currency.code())
            .expect("checked currency")
            .value += credit.value - credit_fee;
        self.valuation_rates = Some(BTreeMap::new());
        Ok(())
    }

    pub(crate) fn project(&self, snapshot: &mut Value) {
        let frozen = self.frozen();
        let mut balances = serde_json::Map::new();
        let mut fees = serde_json::Map::new();
        for (code, balance) in &self.balances {
            let held = frozen.get(code.as_str()).cloned().unwrap_or_default();
            let precision = balance.currency.precision();
            let available = &balance.value - &held;
            balances.insert(code.clone(), json!({"currency":balance.currency.to_record(),
                "total":formatted(&balance.value,precision),"available":formatted(&available,precision),
                "frozen":formatted(&held,precision)}));
            if let Some(paid) = self.charges.get(code) {
                fees.insert(code.clone(), json!(formatted(paid, precision)));
            }
        }
        let reporting = &balances[&self.reporting_currency];
        snapshot["cash"] = reporting["total"].clone();
        snapshot["reserved"] = reporting["frozen"].clone();
        snapshot["trade_available"] = reporting["available"].clone();
        snapshot["withdrawable"] = reporting["available"].clone();
        snapshot["available_margin"] = Value::Null;
        snapshot["realized_pnl"] = Value::Null;
        let converted = self.valuation_rates.as_ref().and_then(|rates| {
            self.balances
                .iter()
                .filter(|(code, amount)| {
                    *code != &self.reporting_currency && !amount.value.is_zero()
                })
                .try_fold(Decimal::zero(), |sum, (code, amount)| {
                    rates.get(code).map(|rate| sum + &amount.value * rate)
                })
        });
        snapshot["valuation_status"] = json!(if converted.is_some() {
            "CURRENT"
        } else {
            "UNAVAILABLE"
        });
        let reporting = &self.balances[&self.reporting_currency];
        let precision = reporting.currency.precision();
        snapshot["equity"] = json!(
            converted
                .as_ref()
                .map(|value| formatted(&(&reporting.value + value), precision))
        );
        snapshot["market_value"] =
            json!(converted.as_ref().map(|value| formatted(value, precision)));
        if converted.is_none() || converted.as_ref().is_some_and(|value| !value.is_zero()) {
            snapshot["unrealized_pnl"] = Value::Null;
        }
        if fees.keys().any(|asset| *asset != self.reporting_currency) {
            snapshot["fees"] = Value::Null;
        } else {
            snapshot["fees"] = fees
                .get(&self.reporting_currency)
                .cloned()
                .unwrap_or_else(|| snapshot["fees"].clone());
        }
        snapshot["asset_balances"] = Value::Object(balances);
        snapshot["fees_by_asset"] = Value::Object(fees);
    }

    pub(crate) fn reservations_record(&self) -> Value {
        json!(self.reservations.iter().map(|(order, held)| (
            order.clone(), json!({"principal":held.principal.record(),
                "fees":held.fees.values().map(Amount::record).collect::<Vec<_>>(),"closed":held.closed}),
        )).collect::<BTreeMap<_,_>>())
    }
}
