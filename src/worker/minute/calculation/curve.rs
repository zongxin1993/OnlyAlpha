//! 权益点取自 Account。假设持有基准独立计算，绝不向 Broker 或账户输入模拟订单。
use super::{
    MINUTE, Result, Run, SOURCE, TIMING, array, checked, number, require, text, timestamp,
};
use bigdecimal::{BigDecimal as Decimal, RoundingMode};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    execution_history::{EconomicPages, economic_page_rows},
    funding::FundingTiming,
    market::OnlyReferencePriceFact,
    time::OnlyTimestamp,
    trading::OnlyReferencePriceKind,
};
use onlyalpha_json::{Value, json};
use std::borrow::Cow;

const INTERVAL: i64 = 480 * MINUTE;

fn check_price(row: &Value, kind: OnlyReferencePriceKind, at: i64, version: &str) -> Result<()> {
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
            && OnlyTimestamp::from_datetime(*fact.ts_event()) == timestamp(at),
        "MINUTE_REFERENCE_SCOPE",
    )?;
    Ok(())
}

fn check_slot(row: &Value, expected: i64, end: i64, version: &str) -> Result<()> {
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
    Ok(())
}

// 按配置中原有的全局行序核验。端口交付的三路输入在这里封为同一套执行页。
pub(super) fn reference_rows(
    mut references: Value,
    start: i64,
    end: i64,
) -> Result<(Value, String, String)> {
    use onlyalpha_domain::execution_history::digest_hex;
    use sha2::{Digest, Sha256};
    let count = checked(usize::try_from((end - start) / MINUTE))?;
    require(count > 0, "MINUTE_REFERENCE_COUNT")?;
    let mut expected = start + (INTERVAL - start % INTERVAL) % INTERVAL;
    let slots = if expected < end {
        checked(usize::try_from(1 + (end - expected - 1) / INTERVAL))?
    } else {
        0
    };
    let total = count
        .checked_mul(2)
        .and_then(|n| n.checked_add(slots))
        .ok_or("MINUTE_REFERENCE_COUNT")?;
    let pages = if references.get("MARK").is_some() {
        require(
            references.as_object().is_some_and(|r| r.len() == 3),
            "MINUTE_ROLES",
        )?;
        let mut builder = EconomicPages::default();
        for (key, n) in [("MARK", count), ("INDEX", count), ("FUNDING", slots)] {
            let Value::Array(rows) = references[key].take() else {
                return Err("MINUTE_ROLES".into());
            };
            require(rows.len() == n, "MINUTE_REFERENCE_COUNT")?;
            for row in rows {
                builder.push(row);
            }
        }
        builder.finish()
    } else {
        references
    };
    let mut digest = Sha256::new();
    let mut version = String::new();
    digest.update(b"[");
    for (i, row) in checked(economic_page_rows(&pages, total))?.enumerate() {
        let row = checked(row)?;
        if i == 0 {
            version = text(&row["facts"][0], "data_version")?.to_owned();
        } else {
            digest.update(b",");
        }
        if i < 2 * count {
            let kind = if i < count {
                OnlyReferencePriceKind::Mark
            } else {
                OnlyReferencePriceKind::Index
            };
            check_price(
                &row,
                kind,
                start + ((i % count) as i64 + 1) * MINUTE,
                &version,
            )?;
        } else {
            check_slot(&row, expected, end, &version)?;
            expected += INTERVAL;
        }
        digest.update(onlyalpha_json::compact_bytes(&row));
    }
    require(expected >= end, "MINUTE_FUNDING_INCOMPLETE")?;
    digest.update(b"]");
    Ok((pages, version, digest_hex(&digest.finalize())))
}

#[cfg(test)]
pub(super) fn check_references(
    references: &Value,
    start: i64,
    end: i64,
    version: &str,
) -> Result<()> {
    require(
        references.as_object().is_some_and(|r| r.len() == 3),
        "MINUTE_ROLES",
    )?;
    let count = checked(usize::try_from((end - start) / MINUTE))?;
    for (role, kind) in [
        ("MARK", OnlyReferencePriceKind::Mark),
        ("INDEX", OnlyReferencePriceKind::Index),
    ] {
        let prices = array(references, role)?;
        require(prices.len() == count, "MINUTE_REFERENCE_COUNT")?;
        for (i, row) in prices.iter().enumerate() {
            check_price(row, kind, start + (i as i64 + 1) * MINUTE, version)?;
        }
    }
    let slots = array(references, "FUNDING")?;
    let mut expected = start + (INTERVAL - start % INTERVAL) % INTERVAL;
    for row in slots {
        check_slot(row, expected, end, version)?;
        expected += INTERVAL;
    }
    require(expected >= end, "MINUTE_FUNDING_INCOMPLETE")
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

// 资金费领域原件在调整指数小于 -6 时使用科学计数法，例如 0.00000060 为 6.0E-7。
// 只对费率读取该规范表示，沿用 Execution 的精度边界，禁止无界指数参与金额计算。
fn funding_rate(record: &Value) -> Result<Decimal> {
    let raw = text(record, "rate")?;
    require(raw.len() <= 96, "MINUTE_DECIMAL")?;
    let domain = checked(raw.parse::<super::OnlyDecimal>())?;
    require(domain.to_string() == raw, "MINUTE_DECIMAL")?;
    let value = checked(raw.parse::<Decimal>())?;
    let (_, scale) = value.as_bigint_and_exponent();
    require((-64..=18).contains(&scale), "MINUTE_DECIMAL")?;
    Ok(value)
}

#[test]
fn canonical_small_funding_rates_keep_sign_scale_and_half_even_rounding() {
    for (raw, canonical, cash) in [
        ("0.00000060", "6.0E-7", "-0.00007659"),
        ("-0.00000060", "-6.0E-7", "0.00007659"),
        ("0.00000000", "0E-8", "0.00000000"),
        ("0.00000100", "0.00000100", "-0.00012765"),
    ] {
        let encoded = raw.parse::<super::OnlyDecimal>().unwrap().to_string();
        assert_eq!(encoded, canonical);
        let rate = funding_rate(&json!({"rate":encoded})).unwrap();
        assert_eq!(rate, raw.parse::<Decimal>().unwrap());
        let units = "-0.002".parse::<Decimal>().unwrap();
        let mark = "63823.90000000".parse::<Decimal>().unwrap();
        assert_eq!(amount(units * mark * rate), cash);
    }
    for invalid in [
        "1E-19",
        "1E+65",
        "6.0e-7",
        "6.0E-07",
        "0.00000060",
        "NaN",
        "6E-",
    ] {
        assert!(funding_rate(&json!({"rate":invalid})).is_err(), "{invalid}");
    }
    assert!(decimal(&json!({"value":"6.0E-7"}), "value").is_err());
}

fn quantize(v: Decimal) -> Decimal {
    v.with_scale_round(8, RoundingMode::HalfEven)
}

// 已按 MARK、INDEX、FUNDING 顺序核定数量与时轴，只从本次会话绑定的同一份原件取值。
fn prices<'a>(run: &'a Run<'_>, funding: bool) -> Result<impl Iterator<Item = Result<Value>> + 'a> {
    let n = run.replay.len();
    let pages = &run.configuration.record()["perpetual"]["source_rows"];
    let count = checked(usize::try_from(number(pages, "count")?))?;
    let range = if funding {
        n.checked_mul(2).ok_or("MINUTE_GRID")?..count
    } else {
        0..n
    };
    Ok(
        checked(onlyalpha_domain::execution_history::economic_page_range(
            pages, count, range,
        ))?
        .map(checked),
    )
}

// 原成交时间决定截点仓位。分钟模型禁止用同毫秒的未排序成交猜测先后。
pub(super) fn check_funding(
    run: &Run<'_>,
    facts: &Value,
    result: &Value,
    inputs: &[&Value],
) -> Result<()> {
    let slots = prices(run, true)?;
    let funding = facts["funding"]
        .as_object()
        .ok_or("MINUTE_FUNDING_EVIDENCE")?;
    let mut seen = 0;
    let orders = inputs
        .iter()
        .filter(|e| e.get("op").is_some_and(|op| op == "ADMIT"))
        .collect::<Vec<_>>();
    let config = run.configuration.record();
    let terms = &config["perpetual"];
    // 资金费金额独立核算，流水身份取自已复核的账户原命令，按入账顺序逐笔对齐。
    let mut commands = array(&facts["account_checkpoint"], "journal")?
        .iter()
        .filter(|c| c["op"] == "ECONOMIC" && c["payload"]["kind"] == "FUNDING");
    for row in slots {
        let row = row?;
        seen += 1;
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
                let order = orders
                    .iter()
                    .find(|e| e["payload"]["order"] == payload["order"])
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
                * funding_rate(rate)?,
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
    require(funding.len() == seen, "MINUTE_FUNDING_COUNT")?;
    require(commands.next().is_none(), "MINUTE_FUNDING_COMMAND")
}
fn amount(v: Decimal) -> String {
    quantize(v).to_plain_string()
}

fn margin(policy: &Value, notional: &Decimal, initial: bool) -> Result<String> {
    let [rule] = array(policy, "margin_segments")? else {
        return Err("MINUTE_MARGIN_SEGMENT".into());
    };
    let lower = decimal(rule, "lower_bound")?;
    let upper = decimal(rule, "upper_bound")?;
    require(
        lower == 0 && upper > lower && notional >= &lower,
        "MINUTE_MARGIN_BOUND",
    )?;
    // 仅用于不下单的持有基准。不对冻结档位以外的名义金额外推保证金。
    if notional > &upper {
        return Ok("OUTSIDE_MARGIN_DOMAIN".into());
    }
    let (slope, intercept) = if initial {
        ("initial_slope", "initial_intercept")
    } else {
        ("maintenance_slope", "maintenance_intercept")
    };
    Ok(amount(
        notional * decimal(rule, slope)? + decimal(rule, intercept)?,
    ))
}

pub(super) mod benchmark;

#[cfg(test)]
#[test]
fn analytical_holding_preserves_large_budgets_without_extrapolating_margin() {
    let model = json!({"quantity":{"notional":"200000"},"initial_cash":"1000","fee_rate":"0.0005",
        "policy":{"quantity_step":"0.001","contract_multiplier":"1","margin_segments":[
            {"lower_bound":"0","upper_bound":"100000","initial_slope":"0.10","initial_intercept":"0",
            "maintenance_slope":"0.004","maintenance_intercept":"0"}]}});
    let mut holding = benchmark::Holding::new(&model, 0, &json!({"value":"50000"})).unwrap();
    let mark = |v: &str| json!({"facts":[{"value":{"value":v}}]});
    assert_eq!(
        holding.mark(MINUTE, &mark("25000")).unwrap()["maintenance_required"],
        "400.00000000"
    );
    assert_eq!(
        holding.mark(2 * MINUTE, &mark("25001")).unwrap()["maintenance_required"],
        "OUTSIDE_MARGIN_DOMAIN"
    );
    assert_eq!(
        holding.mark(3 * MINUTE, &mark("24000")).unwrap()["maintenance_required"],
        "384.00000000"
    );
    let summary = holding.finish().unwrap();
    assert_eq!(
        summary["margin"]["occupied_margin"],
        "OUTSIDE_MARGIN_DOMAIN"
    );
    assert_eq!(summary["quantity"], "4");
    assert_eq!(summary["final_equity"], "-103100.00000000");
}

const CURVE_ERROR: &str = "MINUTE_RETAINED_CURVE";

fn paged(run: &Run<'_>) -> bool {
    run.policy.is_none() && !run.probe
}

enum CurveRows {
    Paged(EconomicPages),
    Flat(Vec<Value>),
}

impl CurveRows {
    fn new(run: &Run<'_>) -> Self {
        if paged(run) {
            Self::Paged(EconomicPages::default())
        } else {
            Self::Flat(Vec::new())
        }
    }

    fn push(&mut self, row: Value) {
        match self {
            Self::Paged(pages) => pages.push(row),
            Self::Flat(rows) => rows.push(row),
        }
    }

    fn finish(self) -> Value {
        match self {
            Self::Paged(pages) => pages.finish(),
            Self::Flat(rows) => Value::Array(rows),
        }
    }
}

// 读取格式由已复核的执行边界决定，不能以原件自报的形状选择解码器。
type Rows<'a> = Box<dyn Iterator<Item = Result<Cow<'a, Value>>> + 'a>;

fn read_rows(record: &Value, paged: bool, count: usize) -> Result<Rows<'_>> {
    if paged {
        let rows = checked(economic_page_rows(record, count))?;
        Ok(Box::new(rows.map(|row| checked(row).map(Cow::Owned))))
    } else {
        let rows = record.as_array().ok_or(CURVE_ERROR)?;
        require(rows.len() == count, CURVE_ERROR)?;
        Ok(Box::new(rows.iter().map(|row| Ok(Cow::Borrowed(row)))))
    }
}

fn check_row(rows: &mut Rows<'_>, expected: &Value) -> Result<()> {
    require(
        rows.next().transpose()?.as_deref() == Some(expected),
        CURVE_ERROR,
    )
}

#[test]
fn curve_checks_shape_and_contents_through_the_last_partial_page() {
    let flat = (0..129).map(Value::from).collect::<Vec<_>>();
    let mut pages = EconomicPages::encode(flat.clone());
    assert!(read_rows(&Value::Array(flat.clone()), true, 129).is_err());
    assert!(read_rows(&pages, false, 129).is_err());
    assert!(read_rows(&pages, true, 128).is_err());
    let verify = |record: &Value| -> Result<()> {
        let mut rows = read_rows(record, true, flat.len())?;
        for point in &flat {
            check_row(&mut rows, point)?;
        }
        require(rows.next().is_none(), CURVE_ERROR)
    };
    verify(&pages).unwrap();
    // 同样的页数和长度，末行改值后重算的有效页也不能替代经济原件。
    let altered = EconomicPages::encode((0..128).chain([127]).map(Value::from));
    assert!(verify(&altered).is_err());
    pages["pages"][1]["first"] = json!(127);
    assert!(verify(&pages).is_err());
}

pub(super) fn close_curve(run: &Run<'_>, inputs: &[&Value], points: Vec<Value>) -> Result<Value> {
    let mut rows = CurveRows::new(run);
    visit_curve(run, inputs, &points, |row| {
        rows.push(row);
        Ok(())
    })?;
    let mut curve = json!({});
    curve["rows"] = rows.finish();
    curve["equity_points"] = if paged(run) {
        EconomicPages::encode(points)
    } else {
        Value::Array(points)
    };
    curve["benchmark"] = benchmark::generate(run, inputs)?;
    Ok(curve)
}

pub(super) fn check_curve(
    run: &Run<'_>,
    points: &[Value],
    curve: &Value,
    inputs: &[&Value],
) -> Result<()> {
    require(curve.as_object().map(|o| o.len()) == Some(3), CURVE_ERROR)?;
    let mut equity = read_rows(&curve["equity_points"], paged(run), points.len())?;
    for point in points {
        check_row(&mut equity, point)?;
    }
    require(equity.next().is_none(), CURVE_ERROR)?;
    benchmark::check(run, inputs, &curve["benchmark"])?;
    let mut rows = read_rows(&curve["rows"], paged(run), run.replay.len())?;
    visit_curve(run, inputs, points, |row| check_row(&mut rows, &row))?;
    require(rows.next().is_none(), CURVE_ERROR)
}

fn visit_curve(
    run: &Run<'_>,
    inputs: &[&Value],
    points: &[Value],
    mut visit: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let start = number(run.input, "start_ns")?;
    // 普通 MARK 和 INDEX 已按原件核对，计算权益的执行前缀只保留其时刻。
    let event_time = |input: &Value| {
        if paged(run) && input.is_number() {
            input.as_i64().ok_or_else(|| "MINUTE_ORDER".to_owned())
        } else {
            number(input, "time")
        }
    };
    let mut last = start;
    for input in inputs {
        let at = event_time(input)?;
        require(at >= last && at <= run.terminal_at, "MINUTE_ORDER")?;
        last = at;
    }
    let mut cursor = 0;
    for i in 1..=run.replay.len() {
        let at = start + i as i64 * MINUTE;
        while let Some(next) = points.get(cursor + 1) {
            let prefix = checked(usize::try_from(number(next, "execution_prefix")?))?;
            let time = if prefix == 0 {
                start
            } else {
                event_time(inputs.get(prefix - 1).ok_or("MINUTE_EQUITY_PREFIX")?)?
            };
            if time > at {
                break;
            }
            cursor += 1;
        }
        let mut row = points.get(cursor).ok_or("MINUTE_EQUITY")?.clone();
        row["timestamp_ns"] = json!(at);
        visit(row)?;
    }
    Ok(())
}
