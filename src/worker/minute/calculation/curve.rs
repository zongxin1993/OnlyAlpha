//! 权益点取自 Account。假设持有基准独立计算，绝不向 Broker 或账户输入模拟订单。
use super::{
    MINUTE, Result, Run, SOURCE, TIMING, array, checked, number, require, text, timestamp,
};
use bigdecimal::{BigDecimal as Decimal, RoundingMode};
use onlyalpha_domain::{
    base::OnlyDomainModel, funding::FundingTiming, market::OnlyReferencePriceFact,
    time::OnlyTimestamp, trading::OnlyReferencePriceKind,
};
use onlyalpha_json::{Value, json};

const INTERVAL: i64 = 480 * MINUTE;

pub(super) fn reference_rows(
    references: &Value,
    start: i64,
    end: i64,
    version: &str,
) -> Result<Value> {
    require(
        references.as_object().is_some_and(|r| r.len() == 3),
        "MINUTE_ROLES",
    )?;
    let count = checked(usize::try_from((end - start) / MINUTE))?;
    // 仅按窗口推导最多可能出现的结算槽，实际逐槽时刻和数量仍在下方复核。
    let slots = count.div_ceil((INTERVAL / MINUTE) as usize);
    let capacity = count
        .checked_mul(2)
        .and_then(|n| n.checked_add(slots))
        .ok_or("MINUTE_REFERENCE_COUNT")?;
    let mut rows = Vec::new();
    checked(rows.try_reserve_exact(capacity))?;
    for (role, kind) in [
        ("MARK", OnlyReferencePriceKind::Mark),
        ("INDEX", OnlyReferencePriceKind::Index),
    ] {
        let prices = array(references, role)?;
        require(prices.len() == count, "MINUTE_REFERENCE_COUNT")?;
        for (i, row) in prices.iter().enumerate() {
            let [record] = array(row, "facts")? else {
                return Err("MINUTE_REFERENCE".into());
            };
            let fact = checked(OnlyReferencePriceFact::from_record(record))?;
            require(
                *fact.kind() == kind
                    && fact.ts_event() == fact.ts_init()
                    && record["data_version"] == version
                    && record["source"] == SOURCE
                    && record["revision"] == 0
                    && row.get("funding_timing").is_none()
                    && OnlyTimestamp::from_datetime(*fact.ts_event())
                        == timestamp(start + (i as i64 + 1) * MINUTE),
                "MINUTE_REFERENCE_SCOPE",
            )?;
            rows.push(row.clone());
        }
    }
    let slots = array(references, "FUNDING")?;
    let mut expected = start + (INTERVAL - start % INTERVAL) % INTERVAL;
    for row in slots {
        let [mark, rate] = array(row, "facts")? else {
            return Err("MINUTE_FUNDING_PAIR".into());
        };
        let timing = checked(FundingTiming::from_record(&row["funding_timing"]))?;
        require(
            expected<end && timing.slot_ns()==expected as u64 && timing.rule_version()==TIMING
            && timing.exact_ns()==timing.observed_ns() && row["funding_timing"]["cutoff_ns"]==timing.exact_ns()
            // 同一页中的行身份还绑定整页摘要和行号。原始行字节由 OnlyMarketSourceCut 单独核对。
            && mark["ts_event"]==rate["funding_time"] && text(mark,"source_record_hash")?==text(rate,"source_record_hash")?
            && [mark,rate].iter().all(|r|r["data_version"]==version && r["source"]==SOURCE),
            "MINUTE_FUNDING_SCOPE",
        )?;
        rows.push(row.clone());
        expected += INTERVAL;
    }
    require(expected >= end, "MINUTE_FUNDING_INCOMPLETE")?;
    Ok(Value::Array(rows))
}

fn decimal(record: &Value, field: &str) -> Result<Decimal> {
    let raw = text(record, field)?;
    require(
        raw.len() <= 96
            && raw
                .bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'-')),
        "MINUTE_DECIMAL",
    )?;
    checked(raw.parse())
}

fn quantize(v: Decimal) -> Decimal {
    v.with_scale_round(8, RoundingMode::HalfEven)
}

// 原成交时间决定截点仓位。分钟模型禁止用同毫秒的未排序成交猜测先后。
pub(super) fn check_funding(run: &Run<'_>, facts: &Value, result: &Value) -> Result<()> {
    let slots = array(&run.input["references"], "FUNDING")?;
    let funding = facts["funding"]
        .as_object()
        .ok_or("MINUTE_FUNDING_EVIDENCE")?;
    require(funding.len() == slots.len(), "MINUTE_FUNDING_COUNT")?;
    let inputs = array(facts, "inputs")?;
    let config = run.configuration.record();
    let terms = &config["perpetual"];
    // 资金费金额独立核算，流水身份取自已复核的账户原命令，按入账顺序逐笔对齐。
    let mut commands = array(&facts["account_checkpoint"], "journal")?
        .iter()
        .filter(|c| c["op"] == "ECONOMIC" && c["payload"]["kind"] == "FUNDING");
    for row in slots {
        let mark = &row["facts"][0];
        let rate = &row["facts"][1];
        let at = number(&row["funding_timing"], "cutoff_ns")?;
        let mut position = Decimal::from(0);
        for trade in array(result, "trades")? {
            let payload = &trade["input"]["payload"];
            let fill = &payload["broker"]["record"]["payload"]["fill"];
            let ms = number(&fill["ts_event"], "unix_nanos")? / 1_000_000;
            require(ms != at / 1_000_000, "MINUTE_AMBIGUOUS_CUTOFF")?;
            if ms < at / 1_000_000 {
                let order = inputs
                    .iter()
                    .find(|e| e["op"] == "ADMIT" && e["payload"]["order"] == payload["order"])
                    .ok_or("MINUTE_TRADE_ORDER")?;
                let quantity = decimal(&fill["quantity"], "value")?;
                position += match text(&order["payload"]["request"], "side")? {
                    "BUY" => quantity,
                    "SELL" => -quantity,
                    _ => return Err("MINUTE_SIDE".into()),
                };
            }
        }
        let flow = quantize(
            -position
                * decimal(&run.model["policy"], "contract_multiplier")?
                * decimal(&mark["value"], "value")?
                * decimal(rate, "rate")?,
        );
        let entry = funding
            .get(text(rate, "fact_id")?)
            .ok_or("MINUTE_FUNDING_FACT")?;
        let command = commands.next().ok_or("MINUTE_FUNDING_COMMAND")?;
        let posting = &command["payload"];
        let applied = number(&row["funding_timing"], "slot_ns")? + MINUTE;
        let cashflow = json!({"schema_version":1,"cashflow":text(posting,"cashflow")?,
            "amount":flow.to_plain_string(),"source_fact":rate["fact_id"],
            "instrument":terms["instrument"],"cluster":terms["cluster"],"account":config["account"]});
        let origin = &result["source"]["funding_prefixes"][text(rate, "fact_id")?];
        require(origin.is_object(), "MINUTE_FUNDING_ORIGIN")?;
        require(
            command["time"] == applied
                && command["account"] == cashflow["account"]
                && posting["source_fact"] == cashflow["source_fact"]
                && posting["instrument"] == cashflow["instrument"]
                && posting["amount"] == cashflow["amount"]
                && *entry
                    == json!({"fact":rate,"mark_fact":mark,"mark_fact_id":mark["fact_id"],
                    "applied_at":applied,"cashflow":cashflow,"origin":origin}),
            "MINUTE_FUNDING_POSTING",
        )?;
    }
    require(commands.next().is_none(), "MINUTE_FUNDING_COMMAND")
}
fn amount(v: Decimal) -> String {
    quantize(v).to_plain_string()
}

fn margin(policy: &Value, notional: &Decimal, initial: bool) -> Result<String> {
    let [rule] = array(policy, "margin_segments")? else {
        return Err("MINUTE_MARGIN_SEGMENT".into());
    };
    require(
        notional >= &decimal(rule, "lower_bound")? && notional < &decimal(rule, "upper_bound")?,
        "MINUTE_MARGIN_BOUND",
    )?;
    let (slope, intercept) = if initial {
        ("initial_slope", "initial_intercept")
    } else {
        ("maintenance_slope", "maintenance_intercept")
    };
    Ok(amount(
        notional * decimal(rule, slope)? + decimal(rule, intercept)?,
    ))
}

fn benchmark(run: &Run<'_>, facts: &Value) -> Result<Value> {
    let m = run.model;
    let policy = &m["policy"];
    let reference = &run.input["references"];
    let bars = run.replay.inputs().records();
    let open = bars.first().ok_or("MINUTE_GRID")?.bar().open().to_record();
    let first = decimal(&open, "value")?;
    let qty = decimal(m, "quantity")?;
    let units = &qty * decimal(policy, "contract_multiplier")?;
    let principal = &first * &units;
    let fee = quantize(&principal * decimal(m, "fee_rate")?);
    let cash = decimal(m, "initial_cash")? - &fee;
    let start = number(run.input, "start_ns")?;
    let mut result = json!({"kind":"ANALYTICAL_ESTIMATE","quantity":m["quantity"],"entry_price":open["value"],
        "entry_ns":start,"opening_fee":amount(fee),"initial_cash":m["initial_cash"],"currency":"USDT"});
    if run.policy.is_some() {
        let close = &bars[bars.len() - 1].bar().close().to_record();
        let cash = cash - principal;
        result["final_cash"] = json!(amount(cash.clone()));
        result["final_equity"] = json!(amount(cash + decimal(close, "value")? * &units));
        result["valuation_price"] = close["value"].clone();
        result["valuation_kind"] = json!("CLOSE");
        result["funding"] = json!("NOT_APPLICABLE");
        result["margin"] = json!("NOT_APPLICABLE");
        return Ok(result);
    }
    let mut collateral = Vec::with_capacity(bars.len());
    let mut last = None;
    for (i, row) in array(reference, "MARK")?.iter().enumerate() {
        let mark = &row["facts"][0]["value"];
        let price = decimal(mark, "value")?;
        let maintenance = margin(policy, &(&price * &units), false)?;
        collateral.push(
            json!({"timestamp_ns":start+(i as i64+1)*MINUTE,"maintenance_required":maintenance}),
        );
        last = Some((price, mark["value"].clone()));
    }
    let (price, last_mark) = last.ok_or("MINUTE_NO_MARK")?;
    result["margin"] =
        json!({"occupied_margin":margin(policy,&principal,true)?,"maintenance":collateral});
    let mut funding = Decimal::from(0);
    let mut events = Vec::new();
    let mut postings = array(facts, "inputs")?
        .iter()
        .filter(|e| e["op"] == "FUNDING");
    for row in array(reference, "FUNDING")? {
        let timing = &row["funding_timing"];
        let mark = &row["facts"][0];
        let rate = &row["facts"][1];
        let posting = postings.next().ok_or("MINUTE_NO_POSTING")?;
        let application = number(posting, "time")?;
        require(
            posting["payload"]["fact"] == *rate
                && posting["payload"]["mark_fact"] == *mark
                && application == number(timing, "slot_ns")? + MINUTE,
            "MINUTE_POSTING",
        )?;
        let position = if number(timing, "slot_ns")? == start {
            Decimal::from(0)
        } else {
            qty.clone()
        };
        let flow = quantize(
            -&position
                * decimal(policy, "contract_multiplier")?
                * decimal(&mark["value"], "value")?
                * decimal(rate, "rate")?,
        );
        funding += &flow;
        events.push(json!({"slot_ns":timing["slot_ns"],"exact_ns":timing["exact_ns"],"cutoff_ns":timing["cutoff_ns"],
            "observed_ns":timing["observed_ns"],"application_ns":application,"quantity":position.normalized().to_plain_string(),
            "source_fact":rate["fact_id"],"mark":mark["value"]["value"],"rate":rate["rate"],"amount":amount(flow)}));
    }
    require(postings.next().is_none(), "MINUTE_EXTRA_POSTING")?;
    let cash = cash + &funding;
    let unrealized = quantize((price - first) * units);
    result["valuation_kind"] = json!("MARK");
    result["valuation_price"] = last_mark;
    result["funding"] = json!({"slots":events,"net":amount(funding)});
    result["unrealized"] = json!(amount(unrealized.clone()));
    result["final_cash"] = json!(amount(cash.clone()));
    result["final_equity"] = json!(amount(cash + unrealized));
    Ok(result)
}

pub(super) fn close_curve(run: &Run<'_>, facts: &Value, points: Vec<Value>) -> Result<Value> {
    let mut rows = Vec::with_capacity(run.replay.inputs().records().len());
    let inputs = array(facts, "inputs")?.iter().collect::<Vec<_>>();
    visit_curve(run, &inputs, &points, |_, row| {
        rows.push(row);
        Ok(())
    })?;
    let mut curve = json!({});
    curve["benchmark"] = benchmark(run, facts)?;
    curve["equity_points"] = Value::Array(points);
    curve["rows"] = Value::Array(rows);
    Ok(curve)
}

pub(super) fn check_curve(
    run: &Run<'_>,
    facts: &Value,
    points: &[Value],
    curve: &Value,
    inputs: &[&Value],
) -> Result<()> {
    let rows = array(curve, "rows")?;
    require(
        curve.as_object().map(|o| o.len()) == Some(3)
            && rows.len() == run.replay.inputs().records().len()
            && array(curve, "equity_points")? == points
            && curve["benchmark"] == benchmark(run, facts)?,
        "MINUTE_RETAINED_CURVE",
    )?;
    visit_curve(run, inputs, points, |i, row| {
        require(rows[i] == row, "MINUTE_RETAINED_CURVE")
    })
}

fn visit_curve(
    run: &Run<'_>,
    inputs: &[&Value],
    points: &[Value],
    mut visit: impl FnMut(usize, Value) -> Result<()>,
) -> Result<()> {
    let start = number(run.input, "start_ns")?;
    let mut last = start;
    for input in inputs {
        let at = number(input, "time")?;
        require(at >= last && at <= run.terminal_at, "MINUTE_ORDER")?;
        last = at;
    }
    let mut cursor = 0;
    for i in 1..=run.replay.inputs().records().len() {
        let at = start + i as i64 * MINUTE;
        while let Some(next) = points.get(cursor + 1) {
            let prefix = checked(usize::try_from(number(next, "execution_prefix")?))?;
            let time = if prefix == 0 {
                start
            } else {
                number(
                    inputs.get(prefix - 1).ok_or("MINUTE_EQUITY_PREFIX")?,
                    "time",
                )?
            };
            if time > at {
                break;
            }
            cursor += 1;
        }
        let mut row = points.get(cursor).ok_or("MINUTE_EQUITY")?.clone();
        row["timestamp_ns"] = json!(at);
        visit(i - 1, row)?;
    }
    Ok(())
}
