//! 按冻结样本连续推进持有基准。每分钟的维持保证金交给调用者，切片时只延续仓位、
//! 上次估值与累计资金费。基准不向经济会话下单，不替代策略或 Broker 的原始事实。
use super::{
    CURVE_ERROR, CurveRows, Decimal, MINUTE, Result, Run, Value, amount, check_row, decimal, json,
    margin, number, paged, read_rows, require,
};
use onlyalpha_domain::base::OnlyDomainModel;

pub(in super::super) struct Holding<'a> {
    policy: &'a Value,
    start: i64,
    first: Decimal,
    qty: Decimal,
    units: Decimal,
    cash: Decimal,
    result: Value,
    funding: Decimal,
    events: Vec<Value>,
    last: Option<(Decimal, Value)>,
}

impl<'a> Holding<'a> {
    pub(in super::super) fn new(m: &'a Value, start: i64, open: &Value) -> Result<Self> {
        let policy = &m["policy"];
        let first = decimal(open, "value")?;
        // 买入持有基准仅在首开用初始权益换算一次，不跟随策略调仓。
        let qty_text = if m["quantity"].is_string() {
            super::text(m, "quantity")?.to_owned()
        } else {
            let read = |r, k| super::checked(super::text(r, k)?.parse());
            // 首根开盘没有可见的入场 ATR。风险策略的买入持有基准按名义上限建仓。
            use onlyalpha_strategy::callback::StrategyParameter;
            let size = match super::super::order_size(m)? {
                StrategyParameter::RiskBps(_) => StrategyParameter::EquityBps(
                    m["management"]["max_position_bps"]
                        .as_i64()
                        .unwrap_or(10000),
                ),
                size => size,
            };
            super::checked(size.opening_size(
                &read(m, "initial_cash")?,
                &read(open, "value")?,
                &read(policy, "quantity_step")?,
                &read(policy, "contract_multiplier")?,
            ))?
            .as_big_decimal()
            .normalized()
            .to_plain_string()
        };
        let qty: Decimal = super::checked(qty_text.parse())?;
        let units = &qty * decimal(policy, "contract_multiplier")?;
        let principal = &first * &units;
        let fee = super::quantize(&principal * decimal(m, "fee_rate")?);
        let cash = decimal(m, "initial_cash")? - &fee;
        let result = json!({"kind":"ANALYTICAL_ESTIMATE","quantity":qty_text,"entry_price":open["value"],
            "entry_ns":start,"opening_fee":amount(fee),"initial_cash":m["initial_cash"],"currency":"USDT"});
        Ok(Self {
            policy,
            start,
            first,
            qty,
            units,
            cash,
            result,
            funding: Decimal::from(0),
            events: Vec::new(),
            last: None,
        })
    }

    pub(in super::super) fn mark(&mut self, at: i64, row: &Value) -> Result<Value> {
        let mark = &row["facts"][0]["value"];
        let price = decimal(mark, "value")?;
        let maintenance = margin(self.policy, &(&price * &self.units), false)?;
        self.last = Some((price, mark["value"].clone()));
        Ok(json!({"timestamp_ns":at,"maintenance_required":maintenance}))
    }

    pub(in super::super) fn settle(&mut self, row: &Value, application: i64) -> Result<()> {
        let timing = &row["funding_timing"];
        let mark = &row["facts"][0];
        let rate = &row["facts"][1];
        let slot = number(timing, "slot_ns")?;
        require(application == slot + MINUTE, "MINUTE_POSTING")?;
        let position = if slot == self.start {
            Decimal::from(0)
        } else {
            self.qty.clone()
        };
        let flow = super::quantize(
            -&position
                * decimal(self.policy, "contract_multiplier")?
                * decimal(&mark["value"], "value")?
                * super::funding_rate(rate)?,
        );
        self.funding += &flow;
        self.events.push(json!({"slot_ns":timing["slot_ns"],"exact_ns":timing["exact_ns"],"cutoff_ns":timing["cutoff_ns"],
            "observed_ns":timing["observed_ns"],"application_ns":application,"quantity":position.normalized().to_plain_string(),
            "source_fact":rate["fact_id"],"mark":mark["value"]["value"],"rate":rate["rate"],"amount":amount(flow)}));
        Ok(())
    }

    pub(in super::super) fn finish(self) -> Result<Value> {
        let mut result = self.result;
        let (price, last_mark) = self.last.ok_or("MINUTE_NO_MARK")?;
        result["margin"] =
            json!({"occupied_margin":margin(self.policy,&(&self.first * &self.units),true)?});
        let cash = self.cash + &self.funding;
        let unrealized = super::quantize((price - self.first) * self.units);
        result["valuation_kind"] = json!("MARK");
        result["valuation_price"] = last_mark;
        result["funding"] = json!({"net":amount(self.funding)});
        result["funding"]["slots"] = Value::Array(self.events);
        result["unrealized"] = json!(amount(unrealized.clone()));
        result["final_cash"] = json!(amount(cash.clone()));
        result["final_equity"] = json!(amount(cash + unrealized));
        Ok(result)
    }
}

fn visit(
    run: &Run<'_>,
    inputs: &[&Value],
    mut emit: impl FnMut(Value) -> Result<()>,
) -> Result<Value> {
    let mut bars = run.replay.cursor();
    let open = super::checked(bars.get(0))?.bar().open().to_record();
    let start = number(run.input, "start_ns")?;
    let mut holding = Holding::new(run.model, start, &open)?;
    if run.policy.is_some() {
        let close = &super::checked(bars.get(run.replay.len() - 1))?
            .bar()
            .close()
            .to_record();
        let mut result = holding.result;
        let cash = holding.cash - holding.first * &holding.units;
        result["final_cash"] = json!(amount(cash.clone()));
        result["final_equity"] = json!(amount(cash + decimal(close, "value")? * &holding.units));
        result["valuation_price"] = close["value"].clone();
        result["valuation_kind"] = json!("CLOSE");
        result["funding"] = json!("NOT_APPLICABLE");
        result["margin"] = json!("NOT_APPLICABLE");
        return Ok(result);
    }
    for (i, row) in super::prices(run, false)?.enumerate() {
        emit(holding.mark(start + (i as i64 + 1) * MINUTE, &row?)?)?;
    }
    let mut postings = inputs
        .iter()
        .filter(|e| e.get("op").is_some_and(|op| op == "FUNDING"));
    for row in super::prices(run, true)? {
        let row = row?;
        let posting = postings.next().ok_or("MINUTE_NO_POSTING")?;
        require(
            posting["payload"]["fact"] == row["facts"][1]
                && posting["payload"]["mark_fact"] == row["facts"][0],
            "MINUTE_POSTING",
        )?;
        holding.settle(&row, number(posting, "time")?)?;
    }
    require(postings.next().is_none(), "MINUTE_EXTRA_POSTING")?;
    holding.finish()
}

pub(super) fn generate(run: &Run<'_>, inputs: &[&Value]) -> Result<Value> {
    let mut rows = CurveRows::new(run);
    let mut result = visit(run, inputs, |row| {
        rows.push(row);
        Ok(())
    })?;
    if run.policy.is_none() {
        result["margin"]["maintenance"] = rows.finish();
    }
    Ok(result)
}

pub(super) fn check(run: &Run<'_>, inputs: &[&Value], original: &Value) -> Result<()> {
    if run.policy.is_some() {
        let expected = visit(run, inputs, |_| Err(CURVE_ERROR.into()))?;
        return require(original == &expected, CURVE_ERROR);
    }
    let mut rows = read_rows(
        &original["margin"]["maintenance"],
        paged(run),
        run.replay.len(),
    )?;
    let expected = visit(run, inputs, |row| check_row(&mut rows, &row))?;
    require(rows.next().is_none(), CURVE_ERROR)?;
    let fields = expected.as_object().ok_or(CURVE_ERROR)?;
    require(
        original.as_object().map(|o| o.len()) == Some(fields.len())
            && original["margin"].as_object().map(|o| o.len()) == Some(2)
            && original["margin"]["occupied_margin"] == expected["margin"]["occupied_margin"]
            && fields
                .iter()
                .all(|(k, v)| k == "margin" || original.get(k) == Some(v)),
        CURVE_ERROR,
    )
}
