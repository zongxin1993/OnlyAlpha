//! 按 UTC 日界截取已独立复核的账户曲线和同数量持有基准。分页不重置资金、
//! 不重新建仓，午夜的收盘属于前一日，次日沿用该收盘权益作为收益率分母。
use super::{
    Error, Member, Result,
    analysis::{amount, decimal},
    array, content, ensure, pages,
    pages::field,
    parse, text,
};
use crate::{
    runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE},
    worker::minute::market_memory,
};
use bigdecimal::{BigDecimal as Decimal, RoundingMode};
use onlyalpha_analytics::equity_change_rate;
use onlyalpha_domain::{
    execution_history::{ECONOMIC_PAGE_ROWS, economic_page_range},
    time::OnlyTimestamp,
};
use onlyalpha_json::{Value, json};

const MINUTE: i64 = 60_000_000_000;
const DAY: i64 = 1440 * MINUTE;
const KIND: &str = "ANALYTICAL_ESTIMATE";

struct Point {
    at: i64,
    nav: Decimal,
    benchmark: Option<Decimal>,
}

fn period(start: &Point, end: &Point) -> Result<Value> {
    let rate = |a: &Decimal, b: &Decimal| equity_change_rate(b, a).map_err(|_| Error::Integrity);
    let strategy = rate(&start.nav, &end.nav)?;
    let baseline = match (&start.benchmark, &end.benchmark) {
        (Some(a), Some(b)) => rate(a, b)?,
        _ => None,
    };
    let excess = strategy
        .as_ref()
        .zip(baseline.as_ref())
        .map(|(a, b)| amount(&(a - b)));
    Ok(json!({
        "start_ns":start.at.to_string(), "end_ns":end.at.to_string(),
        "bar_count":(end.at/MINUTE-start.at/MINUTE).to_string(),
        "initial_equity":amount(&start.nav), "final_equity":amount(&end.nav),
        "net_pnl":amount(&(&end.nav-&start.nav)),
        "partial_day":start.at%DAY!=0 || end.at%DAY!=0,
        "return_rate":strategy.as_ref().map(amount),
        "benchmark_initial_equity":start.benchmark.as_ref().map(amount),
        "benchmark_final_equity":end.benchmark.as_ref().map(amount),
        "benchmark_return":baseline.as_ref().map(amount), "excess_return":excess
    }))
}

pub(super) fn report(
    members: &[Member],
    stats: &Value,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let time = |key: &str| {
        text(&stats[key])?
            .parse::<i64>()
            .map_err(|_| Error::Integrity)
    };
    let start = time("start_ns")?;
    let end = time("end_ns")?;
    let count = text(&stats["bar_count"])?
        .parse::<usize>()
        .map_err(|_| Error::Integrity)?;
    ensure(
        limit > 0
            && end > start
            && start % MINUTE == 0
            && end % MINUTE == 0
            && usize::try_from(end / MINUTE - start / MINUTE).ok() == Some(count),
    )?;
    let initial = decimal(&stats["initial_equity"])?;
    let mut points = vec![Point {
        at: start,
        nav: initial.clone(),
        benchmark: Some(initial),
    }];
    let profile = stats.get("profile");
    let curve = content(members, "close_curve")?;
    let mut previous = start;
    pages::visit_closes(curve, profile.is_some(), count, 0..count, |at, row| {
        ensure(previous.checked_add(MINUTE) == Some(at))?;
        if at % DAY == 0 || at == end {
            points.push(Point {
                at,
                nav: decimal(&row["nav"])?,
                benchmark: None,
            });
        }
        previous = at;
        Ok(())
    })?;
    let total = points.len() - 1;
    ensure(previous == end && points[total].nav == decimal(&stats["final_equity"])?)?;
    if offset >= total {
        return Err(Error::Conflict);
    }
    let body = field(content(members, "causal_evidence")?, "body")?;
    match profile {
        None => next_open(body, members, &mut points)?,
        Some(p) => {
            ensure(p == MINUTE_SPOT_PROFILE || p == MINUTE_USDM_PROFILE)?;
            minute(
                body,
                curve,
                &stats["benchmark"],
                &mut points,
                count,
                p == MINUTE_USDM_PROFILE,
            )?;
        }
    }
    let items = points
        .windows(2)
        .skip(offset)
        .take(limit)
        .map(|pair| period(&pair[0], &pair[1]))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"total":total.to_string(), "benchmark_kind":KIND,
        "summary":period(&points[0], &points[total])?, "items":items}))
}

// NEXT_OPEN 原件给出了全窗持有结果。跨午夜时仅持仓柱有 VALUATION，空仓柱的
// 收盘价不能从下一开盘或账户权益反推。缺价只影响引用该点的日基准和超额。
fn next_open(body: &str, members: &[Member], points: &mut [Point]) -> Result<()> {
    let baseline = parse(field(body, "baseline")?)?;
    let last = points.len() - 1;
    let entry_at = points[0].at.to_string();
    let valuation_at = points[last].at.to_string();
    ensure(
        baseline["kind"] == KIND
            && text(&baseline["entry_at_ns"])? == entry_at
            && text(&baseline["valuation_at_ns"])? == valuation_at
            && decimal(&baseline["initial_equity"])? == points[0].nav,
    )?;
    points[last].benchmark = Some(decimal(&baseline["final_equity"])?);
    if last == 1 {
        return Ok(());
    }
    let quote = &baseline["entry_fee_quote"];
    let gross = &quote["gross_notional"];
    let precision = gross["currency"]["precision"]
        .as_i64()
        .filter(|p| (0..=18).contains(p))
        .ok_or(Error::Integrity)?;
    let cash = &points[0].nav - decimal(&gross["amount"])? - decimal(&quote["charges"]["amount"])?
        + decimal(&quote["rebates"]["amount"])?;
    let quantity = decimal(&baseline["quantity"]["value"])?;
    let facts = parse(content(members, "execution_facts")?)?;
    let mut daily = points[1..last].iter_mut().peekable();
    for event in array(&facts)? {
        let input = &event["body"]["input"];
        if event["family"] != "EXECUTION" || input["op"] != "VALUATION" {
            continue;
        }
        let at = input["time"].as_i64().ok_or(Error::Integrity)?;
        while daily.peek().is_some_and(|p| p.at < at) {
            daily.next();
        }
        if let Some(point) = daily.next_if(|p| p.at == at) {
            let [mark] = array(&input["payload"]["marks"])? else {
                return Err(Error::MissingEvidence);
            };
            ensure(mark["time"] == at)?;
            let marked = decimal(&mark["mark"])? * &quantity;
            point.benchmark =
                Some(&cash + marked.with_scale_round(precision, RoundingMode::HalfEven));
        }
    }
    Ok(())
}

// 冷读复核已检查过全量来源和页身份。只打开包含日末的压缩页，现货取成交柱
// 收盘，永续取普通 MARK，不能使用同刻 INDEX 或资金结算专用 MARK。
fn close_price(
    pages: &Value,
    rows: usize,
    index: usize,
    at: i64,
    perpetual: bool,
) -> Result<Decimal> {
    let row = economic_page_range(pages, rows, index..index + 1)
        .map_err(|_| Error::Integrity)?
        .next()
        .ok_or(Error::MissingEvidence)?
        .map_err(|_| Error::Integrity)?;
    let (record, value) = if perpetual {
        let [fact] = array(&row["facts"])? else {
            return Err(Error::MissingEvidence);
        };
        ensure(fact["kind"] == "MARK")?;
        (fact, &fact["value"])
    } else {
        (&row, &row["close"])
    };
    let time = text(&record["ts_event"])?
        .parse()
        .map_err(|_| Error::Integrity)?;
    ensure(OnlyTimestamp::from_datetime(time) == OnlyTimestamp::from_unix_nanos(at.into()))?;
    decimal(&value["value"])
}

fn minute(
    body: &str,
    curve: &str,
    summary: &Value,
    points: &mut [Point],
    count: usize,
    perpetual: bool,
) -> Result<()> {
    let start = points[0].at;
    ensure(
        summary["kind"] == KIND
            && decimal(&summary["initial_cash"])? == points[0].nav
            && summary["valuation_kind"] == if perpetual { "MARK" } else { "CLOSE" },
    )?;
    let cash = &points[0].nav - decimal(&summary["opening_fee"])?;
    let entry = decimal(&summary["entry_price"])?;
    let quantity = decimal(&summary["quantity"])?;
    let input = field(body, "input")?;
    let (raw, rows, postings) = if perpetual {
        ensure(count.is_multiple_of(480))?;
        let funding = field(field(curve, "benchmark")?, "funding")?;
        let slots = parse(field(funding, "slots")?)?;
        ensure(array(&slots)?.len() == count / 480)?;
        let rows = count
            .checked_mul(2)
            .and_then(|n| n.checked_add(count / 480))
            .ok_or(Error::BudgetExceeded)?;
        (field(field(input, "minute")?, "references")?, rows, slots)
    } else {
        ensure(summary["funding"] == "NOT_APPLICABLE")?;
        (field(input, "bars")?, count, json!([]))
    };
    // 查询预算已持有原件。行情预算只额外占用本路压缩目录、正文和一个解码窗口。
    let directory = (rows.div_ceil(ECONOMIC_PAGE_ROWS) + 1)
        .checked_mul(9 * size_of::<(String, Value)>())
        .and_then(|n| n.checked_add(market_memory::BAR_WINDOW))
        .ok_or(Error::BudgetExceeded)?;
    let _reserved =
        market_memory::reserve(directory, raw.len()).map_err(|_| Error::BudgetExceeded)?;
    let mut prices = parse(raw)?;
    if !perpetual {
        let bars = prices;
        prices = json!({"schema_version":2,"count":count});
        prices["pages"] = bars;
    }
    let mut funding = Decimal::from(0);
    let mut slots = array(&postings)?.iter().enumerate().peekable();
    for point in &mut points[1..] {
        // 基准开仓只收费一次。使用已核验的基准资金流水，不能混用策略实际仓位的流水。
        while let Some(&(index, slot)) = slots.peek() {
            let expected = start + index as i64 * 480 * MINUTE;
            ensure(slot["slot_ns"] == expected && slot["application_ns"] == expected + MINUTE)?;
            if expected + MINUTE > point.at {
                break;
            }
            funding += decimal(&slot["amount"])?;
            slots.next();
        }
        let index = usize::try_from(point.at / MINUTE - start / MINUTE - 1)
            .map_err(|_| Error::Integrity)?;
        let price = close_price(&prices, rows, index, point.at, perpetual)?;
        let mut pnl = (&price - &entry) * &quantity;
        if perpetual {
            pnl = pnl.with_scale_round(8, RoundingMode::HalfEven);
        }
        let equity = (&cash + &funding + pnl).with_scale_round(8, RoundingMode::HalfEven);
        if index + 1 == count {
            ensure(
                price == decimal(&summary["valuation_price"])?
                    && equity == decimal(&summary["final_equity"])?,
            )?;
        }
        point.benchmark = Some(equity);
    }
    ensure(slots.next().is_none() && (!perpetual || funding == decimal(&summary["funding"])?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::execution_history::EconomicPages;
    use onlyalpha_json::compact_text;

    // 受控 UTC 时钟和模拟结算规则，仅测试已复核事实的投影。
    fn member(key: &str, value: Value) -> Member {
        Member {
            key: key.to_owned(),
            descriptor: String::new(),
            content: compact_text(&value),
        }
    }
    fn at(time: i64) -> String {
        OnlyTimestamp::from_unix_nanos(time.into())
            .to_datetime_exact()
            .unwrap()
            .to_string()
    }
    fn sample() -> Value {
        json!({"start_ns":(DAY-MINUTE).to_string(),"end_ns":(DAY+MINUTE).to_string(),
            "bar_count":"2","initial_equity":"1000","final_equity":"990"})
    }

    #[test]
    fn spot_midnight_closes_first_partial_day_and_fee_is_charged_once() {
        let mut stats = sample();
        stats["profile"] = json!(MINUTE_SPOT_PROFILE);
        stats["benchmark"] = json!({"kind":KIND,"initial_cash":"1000","opening_fee":"2","entry_price":"100",
            "quantity":"2","funding":"NOT_APPLICABLE","valuation_kind":"CLOSE",
            "valuation_price":"120","final_equity":"1038"});
        let bars = EconomicPages::encode([
            json!({"ts_event":at(DAY),"close":{"value":"110"}}),
            json!({"ts_event":at(DAY+MINUTE),"close":{"value":"120"}}),
        ]);
        let mut members = [
            member(
                "causal_evidence",
                json!({"body":{"input":{"bars":bars["pages"]}}}),
            ),
            member(
                "close_curve",
                json!({"rows":[
                    {"timestamp_ns":DAY,"nav":"900"},{"timestamp_ns":DAY+MINUTE,"nav":"990"}
                ]}),
            ),
        ];
        let first = report(&members, &stats, 0, 1).unwrap();
        let second = report(&members, &stats, 1, 1).unwrap();
        assert_eq!(first["total"], "2");
        assert_eq!(first["benchmark_kind"], KIND);
        assert_eq!(first["summary"], second["summary"]);
        assert_eq!(first["summary"]["partial_day"], true);
        assert_eq!(first["summary"]["net_pnl"], "-10.00000000");
        assert_eq!(first["summary"]["excess_return"], "-0.04800000");
        let a = &first["items"][0];
        let b = &second["items"][0];
        assert_eq!(a["end_ns"], DAY.to_string());
        assert_eq!(a["end_ns"], b["start_ns"]);
        assert_eq!(a["partial_day"], true);
        assert_eq!(b["partial_day"], true);
        assert_eq!(a["bar_count"], "1");
        assert_eq!(a["excess_return"], "-0.11800000");
        assert_eq!(b["return_rate"], "0.10000000");
        assert_eq!(b["benchmark_initial_equity"], "1018.00000000");
        assert_eq!(b["benchmark_return"], "0.01964637");
        assert_eq!(b["excess_return"], "0.08035363");
        assert_eq!(report(&members, &stats, 2, 1), Err(Error::Conflict));
        stats["benchmark"]["final_equity"] = json!("1039");
        assert!(report(&members, &stats, 0, 1).is_err());
        stats["benchmark"]["final_equity"] = json!("1038");
        members[0] = member("causal_evidence", json!({"body":{"input":{"bars":[]}}}));
        assert!(report(&members, &stats, 0, 1).is_err());
    }

    #[test]
    fn next_open_retains_window_estimate_without_inventing_an_absent_midnight_mark() {
        let stats = sample();
        let mut members = [
            member(
                "causal_evidence",
                json!({"body":{"baseline":{
                    "kind":KIND,"entry_at_ns":stats["start_ns"],"valuation_at_ns":stats["end_ns"],
                    "initial_equity":"1000","final_equity":"1038.25","quantity":{"value":"2"},
                    "entry_fee_quote":{"gross_notional":{"amount":"200","currency":{"precision":2}},
                        "charges":{"amount":"2"},"rebates":{"amount":"0.25"}}
                }}}),
            ),
            member(
                "close_curve",
                json!([{"bar_end_ns":DAY.to_string(),"nav":"900"},
                {"bar_end_ns":(DAY+MINUTE).to_string(),"nav":"990"}]),
            ),
            member("execution_facts", json!([])),
        ];
        let missing = report(&members, &stats, 0, 2).unwrap();
        assert_eq!(missing["summary"]["excess_return"], "-0.04825000");
        let days = &missing["items"];
        assert!(days[0]["benchmark_final_equity"].is_null());
        assert!(days[1]["benchmark_initial_equity"].is_null());
        assert_eq!(days[1]["benchmark_final_equity"], "1038.25000000");
        for day in array(days).unwrap() {
            assert!(day["benchmark_return"].is_null());
            assert!(day["excess_return"].is_null());
            assert!(day["return_rate"].is_string());
        }
        members[2] = member(
            "execution_facts",
            json!([{"family":"EXECUTION","body":{"input":{
                "op":"VALUATION","time":DAY,"payload":{"marks":[{"time":DAY,"mark":"110.0025"}]}
            }}}]),
        );
        let valued = report(&members, &stats, 0, 2).unwrap();
        // 220.005 按冻结币种精度半偶舍入至 220.00，加上扣费并计返还后的现金 798.25。
        assert_eq!(
            valued["items"][0]["benchmark_final_equity"],
            "1018.25000000"
        );
        assert_eq!(
            valued["items"][1]["benchmark_initial_equity"],
            "1018.25000000"
        );
        assert_eq!(valued["summary"], missing["summary"]);
    }

    #[test]
    fn perpetual_marks_follow_posting_times_and_zero_basis_has_no_rate() {
        // 两个 UTC 日。第二日零点的资金费到 00:01 入账，首日净额 -1，次日净额 0。
        let mut slots: Vec<_> = ["0", "-6", "5", "-7", "3", "4"]
            .iter()
            .enumerate()
            .map(|(i, flow)| {
                let slot = i as i64 * 480 * MINUTE;
                json!({"slot_ns":slot,"application_ns":slot+MINUTE,"amount":flow})
            })
            .collect();
        // 单测仅构造投影所读取的两个 MARK 原件，保留完整的分页地址。
        let prices = EconomicPages::encode((1..=5766).map(|i| match i {
            1440 => json!({"facts":[{"kind":"MARK","ts_event":at(DAY),"value":{"value":"110"}}]}),
            2880 => json!({"facts":[{"kind":"MARK","ts_event":at(2*DAY),"value":{"value":"120"}}]}),
            _ => Value::Null,
        }));
        let body = compact_text(&json!({"input":{"minute":{"references":prices}}}));
        let summary = json!({"kind":KIND,"initial_cash":"1000","opening_fee":"2","entry_price":"100",
            "quantity":"2","funding":"-1","valuation_kind":"MARK","valuation_price":"120","final_equity":"1037"});
        let mut points = [(0, 1000), (DAY, 0), (2 * DAY, 1)].map(|(at, nav)| Point {
            at,
            nav: Decimal::from(nav),
            benchmark: None,
        });
        let curve =
            |items: &[Value]| compact_text(&json!({"benchmark":{"funding":{"slots":items}}}));
        minute(&body, &curve(&slots), &summary, &mut points, 2880, true).unwrap();
        let second = period(&points[1], &points[2]).unwrap();
        assert_eq!(second["partial_day"], false);
        assert_eq!(second["bar_count"], "1440");
        assert_eq!(second["benchmark_initial_equity"], "1017.00000000");
        assert_eq!(second["benchmark_final_equity"], "1037.00000000");
        assert!(second["return_rate"].is_null());
        assert!(second["excess_return"].is_null());
        assert!(second["benchmark_return"].is_string());
        slots[3]["application_ns"] = json!(DAY);
        assert!(minute(&body, &curve(&slots), &summary, &mut points, 2880, true).is_err());
        assert!(
            minute(
                &body,
                &curve(&slots[..5]),
                &summary,
                &mut points,
                2880,
                true
            )
            .is_err()
        );
    }
}
