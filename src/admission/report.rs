//! 本人固定发布的业务视图。游标只定位原件中的行，不能代替每次读取的授权和复核。
use super::{
    AdmissionError as Error, AuthenticatedSubject, CommandId, RunCommandKind, admission_error,
    application::read_error,
    backtest::{self, pin, text},
    exact_fields,
};
use crate::{
    memory::MemoryManager,
    publication,
    storage::{PostgresSettings, canonical},
};
use bigdecimal::BigDecimal;
use onlyalpha_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

type Result<T> = std::result::Result<T, Error>;
mod blend;
#[cfg(test)]
pub(super) use blend::verify_blend;
pub(super) use blend::{
    blend_configuration_fingerprint, validate_blend_components, verified_blend,
};
mod comparison;
mod joint;
mod outcomes;
#[cfg(test)]
pub(super) use outcomes::{compare as compare_research, decay};
mod signals;
#[cfg(test)]
pub(super) use joint::verify_official;
pub(super) use signals::recheck_study;
#[cfg(test)]
pub(super) use signals::{analysis, correlations};

struct Reference<'a> {
    run: CommandId,
    fingerprint: &'a str,
}

fn reference(body: &Value) -> Result<Reference<'_>> {
    exact_fields(body, &["run_id", "publication_fingerprint"])?;
    identity(body)
}

fn distinct_runs(body: &Value) -> Result<Vec<Reference<'_>>> {
    let list = body["runs"]
        .as_array()
        .filter(|v| (2..=8).contains(&v.len()))
        .ok_or(Error::Invalid)?;
    let runs = list.iter().map(reference).collect::<Result<Vec<_>>>()?;
    if runs
        .iter()
        .map(|r| r.run.as_str())
        .collect::<BTreeSet<_>>()
        .len()
        != runs.len()
    {
        return Err(Error::Invalid);
    }
    Ok(runs)
}

fn identity(body: &Value) -> Result<Reference<'_>> {
    Ok(Reference {
        run: CommandId::parse(text(&body["run_id"])?)?,
        fingerprint: pin(&body["publication_fingerprint"])?,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Kind<'a> {
    Trades,
    Signals(&'a str),
    Curve,
    Analysis,
    Positions,
    Daily,
    Research(&'a Value),
}

struct Page<'a> {
    reference: Reference<'a>,
    kind: Kind<'a>,
    limit: usize,
    cursor: Option<&'a str>,
    offset: usize,
}

enum Query<'a> {
    Research(signals::Method<'a>, Vec<Reference<'a>>),
    ResearchHistory,
    History,
    Comparison(comparison::Request<'a>),
    Details(Reference<'a>),
    Page(Page<'a>),
    Compare(Reference<'a>, Reference<'a>),
}

pub(crate) fn page_arguments(body: &Value) -> Result<(usize, Option<&str>, usize)> {
    let limit = body["limit"]
        .as_u64()
        .filter(|n| (1..=128).contains(n))
        .ok_or(Error::Invalid)? as usize;
    if body["cursor"].is_null() {
        return Ok((limit, None, 0));
    }
    let raw = text(&body["cursor"])?;
    let (n, digest) = raw.split_once('.').ok_or(Error::Invalid)?;
    let position = n
        .parse::<usize>()
        .ok()
        .filter(|v| *v > 0 && v.to_string() == n)
        .ok_or(Error::Invalid)?;
    pin(&json!(digest))?;
    Ok((limit, Some(raw), position))
}

fn parse<'a>(op: &str, body: &'a Value) -> Result<Query<'a>> {
    use signals::Method;
    match op {
        "research_analysis" => Ok(Query::Research(Method::Analysis, vec![reference(body)?])),
        "research_blend" | "compare_strategy_blend" => {
            let (recipe, runs) = blend::parse(body, op == "compare_strategy_blend")?;
            Ok(Query::Research(Method::Blend(recipe), runs))
        }
        "compare_research" => {
            exact_fields(body, &["left", "right"])?;
            let left = reference(&body["left"])?;
            let right = reference(&body["right"])?;
            if left.run == right.run {
                return Err(Error::Invalid);
            }
            Ok(Query::Research(Method::Compare, vec![left, right]))
        }
        "research_history" => {
            crate::storage::publication::validate_research_history_query(body)?;
            Ok(Query::ResearchHistory)
        }
        "research_correlations" | "research_decay" => {
            exact_fields(body, &["runs"])?;
            let method = if op == "research_decay" {
                Method::Decay
            } else {
                Method::Correlations
            };
            Ok(Query::Research(method, distinct_runs(body)?))
        }
        "backtest_history" => {
            crate::storage::publication::validate_history_query(body)?;
            Ok(Query::History)
        }
        "backtest_comparison" => comparison::Request::parse(body).map(Query::Comparison),
        "backtest_details" => Ok(Query::Details(reference(body)?)),
        "compare_backtests" => {
            exact_fields(body, &["left", "right"])?;
            Ok(Query::Compare(
                reference(&body["left"])?,
                reference(&body["right"])?,
            ))
        }
        "backtest_signals" | "backtest_trades" | "backtest_curve" | "backtest_analysis"
        | "backtest_positions" | "backtest_daily" | "backtest_research" => {
            if op == "backtest_research" {
                exact_fields(
                    body,
                    &[
                        "run_id",
                        "publication_fingerprint",
                        "limit",
                        "cursor",
                        "research",
                    ],
                )?;
                super::strategy_view::references(body)?;
            } else if op == "backtest_signals" && body.get("filter").is_some() {
                exact_fields(
                    body,
                    &[
                        "run_id",
                        "publication_fingerprint",
                        "limit",
                        "cursor",
                        "filter",
                    ],
                )?;
            } else {
                exact_fields(
                    body,
                    &["run_id", "publication_fingerprint", "limit", "cursor"],
                )?;
            }
            let (limit, cursor, offset) = page_arguments(body)?;
            let kind = match op {
                "backtest_trades" => Kind::Trades,
                "backtest_signals" => Kind::Signals(
                    match body.get("filter").map(text).transpose()?.unwrap_or("ALL") {
                        name @ ("ALL"
                        | "OPEN"
                        | "CLOSE"
                        | "UNFILLED"
                        | "FILLED"
                        | "NO_ORDER"
                        | "CANCELLED"
                        | "EXPIRED"
                        | "REJECTED"
                        | "PENDING_TIMEOUT"
                        | "REVERSE_ENTRY"
                        | "TAKE_PROFIT"
                        | "STOP_LOSS"
                        | "TRAILING_STOP"
                        | "BREAKEVEN_STOP"
                        | "PROFIT_LOCK"
                        | "PROFIT_GIVEBACK"
                        | "PROGRESS_TIMEOUT"
                        | "PROFIT_STAGNATION"
                        | "PARTIAL_TIMEOUT"
                        | "REENTRY_BLOCKED"
                        | "REENTRY_RELEASED"
                        | "DAILY_LOSS_SIZE"
                        | "DAILY_DRAWDOWN_SIZE"
                        | "DAILY_SIZE_JUMP"
                        | "DAILY_SIZE_ACTIVE"
                        | "DAILY_SIZE_RESTORED"
                        | "DAILY_SIZE_CONFIRMING"
                        | "DAILY_LOSS_SIZE_RECOVERED"
                        | "DAILY_DRAWDOWN_SIZE_RECOVERED"
                        | "DAILY_SIZE_RETRIGGERED"
                        | "SIZE_REDUCED"
                        | "SIZE_RESTORED"
                        | "SIZE_BELOW_MINIMUM"
                        | "DRAWDOWN_REDUCED"
                        | "DRAWDOWN_RESTORED"
                        | "DRAWDOWN_ACTIVE"
                        | "EQUITY_NEW_HIGH"
                        | "DRAWDOWN_PAUSED"
                        | "DRAWDOWN_PROBE"
                        | "DRAWDOWN_REPAUSED"
                        | "DRAWDOWN_RESUMED"
                        | "DRAWDOWN_REDUCE"
                        | "SECOND_DRAWDOWN_REDUCE"
                        | "DRAWDOWN_REDUCE_JUMP"
                        | "DRAWDOWN_EXIT"
                        | "DAILY_LOSS_REDUCE"
                        | "DAILY_DRAWDOWN_REDUCE"
                        | "SECOND_DAILY_REDUCE"
                        | "DAILY_REDUCE_JUMP"
                        | "DAILY_REDUCE_BELOW_MINIMUM"
                        | "DAILY_LOSS_EXIT"
                        | "DAILY_DRAWDOWN_EXIT"
                        | "DRAWDOWN_BELOW_MINIMUM"
                        | "COOLDOWN"
                        | "MAX_HOLDING"
                        | "SIGNAL_EXIT"
                        | "ENTRY_RISK"
                        | "ENTRY_BLOCKED"
                        | "ENTRY_RESUMED"
                        | "PARTIAL_TAKE_PROFIT"
                        | "SECOND_PARTIAL_TAKE_PROFIT"
                        | "PARTIAL_EXIT_CANCEL") => name,
                        _ => return Err(Error::Invalid),
                    },
                ),
                "backtest_curve" => Kind::Curve,
                "backtest_analysis" => Kind::Analysis,
                "backtest_positions" => Kind::Positions,
                "backtest_daily" => Kind::Daily,
                _ => Kind::Research(&body["research"]),
            };
            Ok(Query::Page(Page {
                reference: identity(body)?,
                kind,
                limit,
                cursor,
                offset,
            }))
        }
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn validate_report_query(op: &str, body: &Value) -> Result<()> {
    parse(op, body).map(|_| ())
}

fn count(raw: &Value) -> Result<usize> {
    raw.as_str()
        .and_then(|s| s.parse::<usize>().ok().filter(|n| n.to_string() == s))
        .ok_or(Error::Corrupt)
}

impl Page<'_> {
    fn token(&self, offset: usize) -> Result<String> {
        let digest = canonical(&json!([
            "BACKTEST_PAGE_V1",
            self.reference.run.as_str(),
            self.reference.fingerprint,
            match self.kind {
                Kind::Trades => Value::Bool(true),
                Kind::Signals(filter) => json!(["strategy_signals", filter]),
                Kind::Curve => Value::Bool(false),
                Kind::Analysis => json!("closed_cycles"),
                Kind::Positions => json!("position_changes"),
                Kind::Daily => json!("utc_days"),
                Kind::Research(refs) => json!(["research", refs]),
            },
            self.limit,
            offset
        ]))?
        .1;
        Ok(format!("{offset}.{digest}"))
    }

    fn validate_cursor(&self) -> Result<()> {
        if let Some(raw) = self.cursor
            && (!self.offset.is_multiple_of(self.limit) || self.token(self.offset)? != raw)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn render(
        &self,
        stats: &Value,
        rows: impl FnOnce(Range<usize>) -> std::result::Result<Vec<Value>, publication::Error>,
    ) -> std::result::Result<Value, publication::Error> {
        let key = match self.kind {
            Kind::Trades => "trade_count",
            Kind::Curve => "bar_count",
            _ => return Err(publication::Error::Integrity),
        };
        let total = count(&stats[key]).map_err(|_| publication::Error::Integrity)?;
        if self.offset >= total && self.cursor.is_some() {
            return Err(publication::Error::Mismatch);
        }
        if (matches!(self.kind, Kind::Curve) && total == 0)
            || stats["run_id"] != self.reference.run.as_str()
            || stats["publication_fingerprint"] != self.reference.fingerprint
        {
            return Err(publication::Error::Integrity);
        }
        let end = self.offset.saturating_add(self.limit).min(total);
        let items = rows(self.offset..end)?;
        if items.len() != end - self.offset {
            return Err(publication::Error::Integrity);
        }
        let next = (end < total)
            .then(|| self.token(end))
            .transpose()
            .map_err(|_| publication::Error::Integrity)?;
        Ok(
            json!({"run_id":stats["run_id"],"publication_fingerprint":stats["publication_fingerprint"],
            "attempt_id":stats["attempt_id"],"market":stats["market"],"instrument_id":stats["instrument_id"],
            "currency":stats["currency"],"offset":self.offset.to_string(),"total":total.to_string(),
            "next_cursor":next,"items":items}),
        )
    }

    fn finish(&self, stats: &Value, mut summary: Value) -> Result<Value> {
        let total = count(
            &summary[if self.kind == Kind::Analysis {
                "closed_count"
            } else {
                "total"
            }],
        )?;
        let end = self.offset.saturating_add(self.limit).min(total);
        if self.cursor.is_some() && self.offset >= total {
            return Err(if self.kind == Kind::Analysis {
                Error::Corrupt
            } else {
                Error::Conflict
            });
        }
        if stats["run_id"] != self.reference.run.as_str()
            || stats["publication_fingerprint"] != self.reference.fingerprint
            || summary["items"].as_array().map(Vec::len) != end.checked_sub(self.offset)
        {
            return Err(Error::Corrupt);
        }
        summary["next_cursor"] = json!((end < total).then(|| self.token(end)).transpose()?);
        summary["offset"] = json!(self.offset.to_string());
        if !matches!(self.kind, Kind::Research(_) | Kind::Signals(_)) {
            summary["statistics"] = stats.clone();
        }
        Ok(summary)
    }
}

struct Detail {
    trace: Option<publication::Trace>,
    value: Value,
    risk: Option<publication::CurveRisk>,
    // 分钟行情的辅助来源、规则等也必须相同。内部身份不带入公开响应。
    dataset: String,
}

async fn details(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    r: &Reference<'_>,
    manager: &MemoryManager,
    curve: Option<(usize, usize)>,
    trace: bool,
) -> std::result::Result<Detail, Value> {
    let (stats, binding, dataset, risk, trace) = {
        let original = publication::read_backtest(subject, &r.run, r.fingerprint, manager)
            .await
            .map_err(read_error)?;
        let dataset = original.dataset().map_err(read_error)?;
        let risk = curve
            .map(|(after, limit)| original.curve_risk(after, limit))
            .transpose()
            .map_err(read_error)?;
        let trace = trace
            .then(|| original.trace(manager))
            .transpose()
            .map_err(read_error)?;
        (original.statistics, original.binding, dataset, risk, trace)
    };
    let (mut value, _, _) = backtest::report_strategy(settings, subject, &r.run, &binding, &stats)
        .await
        .map_err(admission_error)?;
    value["statistics"] = stats;
    Ok(Detail {
        trace,
        value,
        dataset,
        risk,
    })
}

async fn recheck(
    subject: &AuthenticatedSubject,
    r: &Reference<'_>,
    value: &Value,
) -> std::result::Result<(), Value> {
    let status = publication::snapshot(subject, RunCommandKind::Backtest, &r.run)
        .await
        .map_err(read_error)?;
    if status["state"] != "COMPLETED"
        || status["publication_fingerprint"] != r.fingerprint
        || status["attempt_id"] != value["statistics"]["attempt_id"]
    {
        return Err(read_error(publication::Error::Mismatch));
    }
    Ok(())
}

pub(super) async fn read(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    op: &str,
    body: &Value,
    manager: &MemoryManager,
) -> std::result::Result<Value, Value> {
    if !subject.requires_source_check() {
        return Err(admission_error(Error::Denied));
    }
    match parse(op, body).map_err(admission_error)? {
        Query::Research(method, runs) => {
            signals::read(settings, subject, method, &runs, manager).await
        }
        Query::ResearchHistory => {
            crate::storage::publication::research_history(settings, subject, body)
                .await
                .map_err(|e| read_error(e.into()))
        }
        Query::History => crate::storage::publication::history(settings, subject, body)
            .await
            .map_err(|e| read_error(e.into())),
        Query::Comparison(group) => group.read(settings, subject, manager).await,
        Query::Details(r) => {
            let detail = details(settings, subject, &r, manager, None, false).await?;
            recheck(subject, &r, &detail.value).await?;
            Ok(detail.value)
        }
        Query::Page(page) => {
            page.validate_cursor().map_err(admission_error)?;
            let r = &page.reference;
            let original = publication::read_backtest(subject, &r.run, r.fingerprint, manager)
                .await
                .map_err(read_error)?;
            let summary = match page.kind {
                Kind::Research(_) => {
                    return joint::read(settings, subject, body, manager, &page, original).await;
                }
                Kind::Positions => original.positions(page.offset, page.limit),
                Kind::Daily => original.daily(page.offset, page.limit),
                Kind::Analysis => original.analysis(page.offset, page.limit),
                Kind::Signals(filter) => original.signal_report(filter, page.offset, page.limit),
                Kind::Trades | Kind::Curve => {
                    return page
                        .render(&original.statistics, |range| {
                            original.rows(page.kind == Kind::Trades, range)
                        })
                        .map_err(read_error);
                }
            }
            .map_err(read_error)?;
            page.finish(&original.statistics, summary)
                .map_err(admission_error)
        }
        Query::Compare(a, b) => {
            // 顺序冷读，右侧复核时不保留左侧四份原件。返回前再核对两边仍可读。
            let left = details(settings, subject, &a, manager, None, true).await?;
            let right = details(settings, subject, &b, manager, None, true).await?;
            recheck(subject, &a, &left.value).await?;
            recheck(subject, &b, &right.value).await?;
            compare(left, right).map_err(admission_error)
        }
    }
}

// 只投影已核对的委托终态和策略原因。未发单时不能推测限价、风控或资金原因。
fn subtract(a: &Value, b: &Value) -> Result<String> {
    Ok(subtract_decimal(a, b)?.to_plain_string())
}

fn subtract_decimal(a: &Value, b: &Value) -> Result<BigDecimal> {
    let number = |v: &Value| {
        v.as_str()
            .filter(|s| {
                s.len() <= 1024 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'-' | b'.'))
            })
            .and_then(|s| s.parse::<BigDecimal>().ok())
            .ok_or(Error::Corrupt)
    };
    Ok(number(b)? - number(a)?)
}

fn differences(a: &Value, b: &Value) -> Result<Value> {
    let currency = a["currency"].as_str().ok_or(Error::Corrupt)?;
    let fees = |stats: &Value| -> Result<()> {
        if stats["fees"]
            .as_object()
            .is_some_and(|m| m.len() == 1 && m.contains_key(currency))
        {
            Ok(())
        } else {
            Err(Error::Corrupt)
        }
    };
    fees(a)?;
    fees(b)?;
    let funding = match a["market"].as_str() {
        Some("BINANCE_SPOT")
            if a["funding"] == "NOT_APPLICABLE" && b["funding"] == "NOT_APPLICABLE" =>
        {
            None
        }
        Some("BINANCE_USDM") => Some(subtract(&a["funding"], &b["funding"])?),
        _ => return Err(Error::Corrupt),
    };
    let trades = count(&b["trade_count"])? as i128 - count(&a["trade_count"])? as i128;
    Ok(
        json!({"final_equity":subtract(&a["final_equity"],&b["final_equity"])?,
        "net_pnl":subtract(&a["net_pnl"],&b["net_pnl"])?,
        "maximum_drawdown":subtract(&a["maximum_drawdown"],&b["maximum_drawdown"])?,
        "trade_count":trades.to_string(),"fees":{(currency):subtract(&a["fees"][currency],&b["fees"][currency])?},
        "funding":funding}),
    )
}

fn changed<'a>(a: BTreeMap<&'a str, &Value>, b: BTreeMap<&'a str, &Value>) -> BTreeSet<&'a str> {
    a.keys()
        .chain(b.keys())
        .copied()
        .filter(|key| a.get(key) != b.get(key))
        .collect()
}

fn parameters(value: &Value) -> Result<BTreeMap<&str, &Value>> {
    Ok(value["strategy_parameters"]
        .as_object()
        .ok_or(Error::Corrupt)?
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect())
}

fn bindings(value: &Value) -> Result<BTreeMap<&str, &Value>> {
    let mut map = BTreeMap::new();
    for factor in value["strategy"]["factors"]
        .as_array()
        .ok_or(Error::Corrupt)?
    {
        let alias = factor["alias"].as_str().ok_or(Error::Corrupt)?;
        if map.insert(alias, factor).is_some() {
            return Err(Error::Corrupt);
        }
    }
    Ok(map)
}

fn input_differences(left: &Detail, right: &Detail) -> Result<Vec<&'static str>> {
    let (a, b) = (&left.value, &right.value);
    let mut inputs = Vec::new();
    for (v, w, keys) in [
        (a, b, &["profile", "runtime_generation_fingerprint"][..]),
        (
            &a["statistics"],
            &b["statistics"],
            &[
                "market",
                "instrument_id",
                "currency",
                "start_ns",
                "end_ns",
                "bar_count",
                "market_data_revision_fingerprint",
                "release_manifest_fingerprint",
                "initial_cash",
                "initial_equity",
            ][..],
        ),
    ] {
        for &key in keys {
            if v[key].is_null() || w[key].is_null() {
                return Err(Error::Corrupt);
            }
            if v[key] != w[key] {
                inputs.push(key)
            }
        }
    }
    if left.dataset != right.dataset {
        inputs.push("dataset")
    }
    Ok(inputs)
}

fn compare(left: Detail, right: Detail) -> Result<Value> {
    let inputs = input_differences(&left, &right)?;
    let (a, b) = (&left.value, &right.value);
    let same = inputs.is_empty();
    let deltas = same
        .then(|| differences(&a["statistics"], &b["statistics"]))
        .transpose()?;
    let divergence = if same {
        left.trace
            .as_ref()
            .ok_or(Error::MissingEvidence)?
            .compare(right.trace.as_ref().ok_or(Error::MissingEvidence)?)
            .map_err(|_| Error::Corrupt)?
    } else {
        Value::Null
    };
    let revision = a["strategy"]["strategy_id"] == b["strategy"]["strategy_id"]
        && a["strategy"]["strategy_revision_fingerprint"]
            == b["strategy"]["strategy_revision_fingerprint"];
    Ok(
        json!({"left":a,"right":b,"same_inputs":same,"input_differences":inputs,
        "configuration_changes":super::strategy::configuration_changes(&a["strategy_parameters"],&b["strategy_parameters"]),
        "same_strategy_revision":revision,"changed_strategy_parameters":changed(parameters(a)?,parameters(b)?),
        "left_risk":left.trace.as_ref().map(|t|&t.risk),"right_risk":right.trace.as_ref().map(|t|&t.risk),
        "changed_factor_bindings":changed(bindings(a)?,bindings(b)?),"differences":deltas,"first_divergence":divergence}),
    )
}

// 使用三日策略样本的冻结输入和独立复核后取得的统计。离线测试不签发数据库发布身份。
#[cfg(test)]
pub(crate) fn check_strategy_comparison(
    left: (Value, String, publication::CurveRisk, publication::Trace),
    right: (Value, String, publication::CurveRisk, publication::Trace),
) {
    assert_ne!(
        left.0["statistics"]["run_id"],
        right.0["statistics"]["run_id"]
    );
    assert_eq!(left.0["strategy"]["factors"].as_array().unwrap().len(), 2);
    assert_eq!(
        left.0["strategy"]["strategy_revision_fingerprint"],
        right.0["strategy"]["parent_revision_fingerprint"]
    );
    assert_ne!(
        left.0["strategy"]["definition_fingerprint"],
        right.0["strategy"]["definition_fingerprint"]
    );
    let runs = [&left.0, &right.0].map(|v| {
        let stats = &v["statistics"];
        json!({"run_id":stats["run_id"],"publication_fingerprint":stats["publication_fingerprint"]})
    });
    let body = json!({"runs":runs,"cursor":null,"limit":128});
    let mut pair = [left, right].map(|(value, dataset, risk, trace)| Detail {
        trace: Some(trace),
        value,
        dataset,
        risk: Some(risk),
    });
    let reports = pair
        .iter_mut()
        .map(|d| Detail {
            value: d.value.clone(),
            dataset: d.dataset.clone(),
            risk: d.risk.take(),
            trace: None,
        })
        .collect();
    let matrix = comparison::Request::parse(&body)
        .unwrap()
        .render(reports)
        .unwrap();
    assert_eq!(matrix["total"], "4320");
    assert_eq!(matrix["same_inputs"], true);
    assert_eq!(matrix["series"].as_array().unwrap().len(), 2);
    assert_ne!(
        matrix["series"][0]["total_return"],
        matrix["series"][1]["total_return"]
    );
    assert_eq!(matrix["items"].as_array().unwrap().len(), 128);
    assert!(matrix["next_cursor"].is_string());
    for row in matrix["items"].as_array().unwrap() {
        for column in [0, 1] {
            assert_eq!(row["points"][column]["timestamp_ns"], row["timestamp_ns"]);
        }
    }
    let [left, right] = pair;
    let report = compare(left, right).unwrap();
    assert_eq!(report["same_inputs"], true);
    assert_eq!(report["same_strategy_revision"], false);
    let d = &report["first_divergence"];
    assert_eq!(d["signal_ns"], d["order_ns"]);
    assert_eq!(d["trade_ns"], d["position_ns"]);
    assert_eq!(d["trade_ns"], d["terminal_ns"]);
    assert_eq!(
        d["order_ns"].as_str().unwrap().parse::<i64>().unwrap() + 60_000_000_000,
        d["trade_ns"].as_str().unwrap().parse::<i64>().unwrap()
    );
    assert!(d["nav_ns"].is_string() && d["fee_ns"].is_null());
    assert_eq!(report["changed_factor_bindings"], json!([]));
    assert_eq!(
        report["changed_strategy_parameters"],
        json!(["target_quantity"])
    );
    let changes = &report["differences"];
    // 7 轮已平仓加一笔未平仓。多买 0.001 BTC 时，现金少 66.20，末仓估值多 43.07871。
    assert_eq!(changes["final_equity"], "-23.12129000");
    assert_eq!(changes["net_pnl"], changes["final_equity"]);
    assert_eq!(changes["trade_count"], "0");
    assert_eq!(changes["funding"], Value::Null);
}

#[cfg(test)]
mod tests {
    use super::*;
    const RUN: &str = "0458000f-9248-4bfd-8bfb-96e2c7e9dc36";
    const OTHER: &str = "634293c9-1b31-4466-b567-319b4de067b4";

    fn page<'a>(op: &str, body: &'a Value) -> Page<'a> {
        let Query::Page(page) = parse(op, body).unwrap() else {
            panic!("应为分页请求")
        };
        page
    }

    #[test]
    fn signals_bind_their_cursor_and_only_report_recorded_outcomes() {
        let mut body =
            json!({"run_id":RUN,"publication_fingerprint":"c".repeat(64),"limit":2,"cursor":null});
        let stats = json!({"bar_count":"3","run_id":RUN,"publication_fingerprint":body["publication_fingerprint"]});
        let op = "backtest_signals";
        let first = page(op, &body)
            .finish(&stats, json!({"total":"3","items":[{},{}]}))
            .unwrap();
        body["cursor"] = first["next_cursor"].clone();
        assert_eq!(
            page("backtest_curve", &body).validate_cursor(),
            Err(Error::Conflict)
        );
        let last = page(op, &body);
        last.validate_cursor().unwrap();
        assert!(
            last.finish(&stats, json!({"total":"3","items":[{}]}))
                .unwrap()["next_cursor"]
                .is_null()
        );
        for filter in [
            "OPEN",
            "CLOSE",
            "UNFILLED",
            "FILLED",
            "NO_ORDER",
            "CANCELLED",
            "REJECTED",
            "EXPIRED",
            "REVERSE_ENTRY",
            "PENDING_TIMEOUT",
            "MAX_HOLDING",
            "TAKE_PROFIT",
            "STOP_LOSS",
            "TRAILING_STOP",
            "BREAKEVEN_STOP",
            "PROFIT_LOCK",
            "PROFIT_GIVEBACK",
            "PROGRESS_TIMEOUT",
            "PROFIT_STAGNATION",
            "PARTIAL_TIMEOUT",
            "REENTRY_BLOCKED",
            "REENTRY_RELEASED",
            "DAILY_LOSS_SIZE",
            "DAILY_DRAWDOWN_SIZE",
            "DAILY_SIZE_JUMP",
            "DAILY_SIZE_ACTIVE",
            "DAILY_SIZE_RESTORED",
            "DAILY_SIZE_CONFIRMING",
            "DAILY_LOSS_SIZE_RECOVERED",
            "DAILY_DRAWDOWN_SIZE_RECOVERED",
            "DAILY_SIZE_RETRIGGERED",
            "SIZE_REDUCED",
            "SIZE_RESTORED",
            "SIZE_BELOW_MINIMUM",
            "DRAWDOWN_REDUCED",
            "DRAWDOWN_RESTORED",
            "DRAWDOWN_ACTIVE",
            "EQUITY_NEW_HIGH",
            "DRAWDOWN_PAUSED",
            "DRAWDOWN_PROBE",
            "DRAWDOWN_REPAUSED",
            "DRAWDOWN_RESUMED",
            "DRAWDOWN_REDUCE",
            "SECOND_DRAWDOWN_REDUCE",
            "DRAWDOWN_REDUCE_JUMP",
            "DRAWDOWN_EXIT",
            "DAILY_LOSS_REDUCE",
            "DAILY_DRAWDOWN_REDUCE",
            "SECOND_DAILY_REDUCE",
            "DAILY_REDUCE_JUMP",
            "DAILY_REDUCE_BELOW_MINIMUM",
            "DAILY_LOSS_EXIT",
            "DAILY_DRAWDOWN_EXIT",
            "DRAWDOWN_BELOW_MINIMUM",
            "COOLDOWN",
            "SIGNAL_EXIT",
            "ENTRY_RISK",
            "ENTRY_BLOCKED",
            "ENTRY_RESUMED",
            "PARTIAL_TAKE_PROFIT",
            "SECOND_PARTIAL_TAKE_PROFIT",
            "PARTIAL_EXIT_CANCEL",
        ] {
            body["filter"] = json!(filter);
            assert_eq!(page(op, &body).validate_cursor(), Err(Error::Conflict));
            body["cursor"] = json!(page(op, &body).token(2).unwrap());
            page(op, &body).validate_cursor().unwrap();
        }
        body["filter"] = json!("SIDEWAYS");
        assert_eq!(validate_report_query(op, &body), Err(Error::Invalid));
    }

    #[test]
    fn report_pages_are_bound_to_the_view_and_every_research_pin() {
        use crate::admission::strategy_view::tests::{FAST, SLOW};
        let mut body =
            json!({"run_id":RUN,"publication_fingerprint":"f".repeat(64),"limit":2,"cursor":null});
        let token = page("backtest_positions", &body).token(2).unwrap();
        body["cursor"] = json!(token);
        page("backtest_positions", &body).validate_cursor().unwrap();
        assert_eq!(
            page("backtest_positions", &body).finish(&body, json!({"items":[],"total":"2"})),
            Err(Error::Conflict)
        );
        for op in [
            "backtest_trades",
            "backtest_signals",
            "backtest_analysis",
            "backtest_curve",
            "backtest_daily",
        ] {
            assert_eq!(page(op, &body).validate_cursor(), Err(Error::Conflict));
        }
        body["research"] = json!([{"alias":"slow","run_id":SLOW,"publication_fingerprint":"b".repeat(64)},
            {"alias":"fast","run_id":FAST,"publication_fingerprint":"c".repeat(64)}]);
        let op = "backtest_research";
        assert_eq!(page(op, &body).validate_cursor(), Err(Error::Conflict));
        body["cursor"] = json!(page(op, &body).token(2).unwrap());
        page(op, &body).validate_cursor().unwrap();
        for index in 0..2 {
            let mut other = body.clone();
            other["research"][index]["publication_fingerprint"] = json!("d".repeat(64));
            assert_eq!(page(op, &other).validate_cursor(), Err(Error::Conflict));
        }
        body["research"][0]["alias"] = json!("fast");
        assert_eq!(validate_report_query(op, &body), Err(Error::Invalid));
    }

    #[test]
    fn analysis_pages_pin_the_original_and_exclude_trade_cursors() {
        let op = "backtest_analysis";
        let stats = json!({"run_id":RUN,"publication_fingerprint":"a".repeat(64)});
        let mut body = stats.clone();
        body["limit"] = json!(2);
        body["cursor"] = Value::Null;
        let first = page(op, &body)
            .finish(&stats, json!({"closed_count":"3","items":[1,2]}))
            .unwrap();
        assert_eq!(first["statistics"], stats);
        body["cursor"] = first["next_cursor"].clone();
        assert_eq!(
            page("backtest_trades", &body).validate_cursor(),
            Err(Error::Conflict)
        );
        let next = page(op, &body);
        next.validate_cursor().unwrap();
        let summary = json!({"closed_count":"3","items":[3]});
        let last = next.finish(&stats, summary.clone()).unwrap();
        assert_eq!(last["offset"], "2");
        assert!(last["next_cursor"].is_null());
        assert_eq!(
            next.finish(&json!({"run_id":OTHER}), summary),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn cursor_is_bound_to_the_query_and_final_page() {
        let op = "backtest_curve";
        let mut body =
            json!({"run_id":RUN,"publication_fingerprint":"a".repeat(64),"limit":2,"cursor":null});
        let stats = json!({"run_id":RUN,"publication_fingerprint":"a".repeat(64),"attempt_id":OTHER,
            "market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE","currency":"USDT","bar_count":"3","trade_count":"0"});
        let rows = |r: Range<usize>| Ok(r.map(Value::from).collect());
        let empty = page("backtest_trades", &body).render(&stats, rows).unwrap();
        assert_eq!(empty["items"], json!([]));
        assert!(empty["next_cursor"].is_null());
        let first = page(op, &body).render(&stats, rows).unwrap();
        assert_eq!(first["items"], json!([0, 1]));
        body["cursor"] = first["next_cursor"].clone();
        let next = page(op, &body);
        next.validate_cursor().unwrap();
        let last = next.render(&stats, rows).unwrap();
        assert_eq!(last["items"], json!([2]));
        assert_eq!(last["offset"], "2");
        assert_eq!(last["total"], "3");
        assert!(last["next_cursor"].is_null());
        assert_eq!(
            next.render(&stats, |_| Ok(vec![])),
            Err(publication::Error::Integrity)
        );
        assert_eq!(
            page("backtest_trades", &body).validate_cursor(),
            Err(Error::Conflict)
        );
        for (key, value) in [
            ("limit", json!(1)),
            ("publication_fingerprint", json!("b".repeat(64))),
            ("run_id", json!(OTHER)),
            ("cursor", json!(format!("2.{}", "0".repeat(64)))),
        ] {
            let mut changed = body.clone();
            changed[key] = value;
            assert_eq!(page(op, &changed).validate_cursor(), Err(Error::Conflict));
        }
        body["cursor"] = json!(next.token(4).unwrap());
        assert_eq!(
            page(op, &body).render(&stats, rows),
            Err(publication::Error::Mismatch)
        );
        body["owner"] = json!("untrusted");
        assert_eq!(validate_report_query(op, &body), Err(Error::Invalid));
    }

    pub(super) fn sample() -> Detail {
        Detail {
            risk: None,
            trace: Some(publication::Trace::sample()),
            dataset: "a".repeat(64),
            value: json!({
                "profile":"BTC_USDM_MINUTE_BACKTEST_V1","runtime_generation_fingerprint":"b".repeat(64),
                "strategy":{"strategy_id":"strategy","strategy_revision_fingerprint":"1".repeat(64),
                    "factors":[{"alias":"fast","effective_parameters_json":"{}"},{"alias":"slow","factor_id":"S"}]},
                "strategy_parameters":{"quantity":{"decimal":"0.001"},"limit":{"integer":"1"}},
                "statistics":{"market":"BINANCE_USDM","instrument_id":"BTCUSDT","currency":"USDT","start_ns":"1",
                    "end_ns":"2","bar_count":"1","market_data_revision_fingerprint":"2".repeat(64),
                    "release_manifest_fingerprint":"3".repeat(64),"initial_cash":"1000","initial_equity":"1000",
                    "final_equity":"1000.000000000001","net_pnl":"0.000000000001","fees":{"USDT":"1.00000001"},
                    "funding":"-0.00000001","maximum_drawdown":"-0.12000000","trade_count":"2"}
            }),
        }
    }

    #[test]
    fn compares_exact_signed_amounts_and_bindings_by_alias() {
        let mut right = sample();
        right.value["strategy"]["strategy_revision_fingerprint"] = json!("4".repeat(64));
        right.value["strategy"]["factors"] = json!([{"alias":"slow","factor_id":"S"},{"alias":"fast","effective_parameters_json":"{\"n\":2}"}]);
        right.value["strategy_parameters"] =
            json!({"quantity":{"decimal":"0.002"},"size":{"integer":"1"}});
        let s = &mut right.value["statistics"];
        s["final_equity"] = json!("999.999999999999");
        s["net_pnl"] = json!("-0.000000000001");
        s["maximum_drawdown"] = json!("-0.13000000");
        s["fees"]["USDT"] = json!("1.00000000");
        s["funding"] = json!("0.00000001");
        s["trade_count"] = json!("1");
        let result = compare(sample(), right).unwrap();
        assert_eq!(result["same_inputs"], true);
        assert_eq!(result["same_strategy_revision"], false);
        assert_eq!(result["changed_factor_bindings"], json!(["fast"]));
        assert_eq!(
            result["changed_strategy_parameters"],
            json!(["limit", "quantity", "size"])
        );
        assert_eq!(
            result["differences"],
            json!({"final_equity":"-0.000000000002","net_pnl":"-0.000000000002",
            "maximum_drawdown":"-0.01000000","fees":{"USDT":"-0.00000001"},"funding":"0.00000002","trade_count":"-1"})
        );
    }

    #[test]
    fn incompatible_inputs_keep_both_sides_and_missing_values_never_become_zero() {
        let mut right = sample();
        right.dataset = "c".repeat(64);
        let other = compare(sample(), right).unwrap();
        assert_eq!(other["input_differences"], json!(["dataset"]));
        assert!(other["differences"].is_null());
        let mut right = sample();
        right.dataset = "c".repeat(64);
        right.value["statistics"]["end_ns"] = json!("3");
        right.value["statistics"]["initial_cash"] = json!("2000");
        let report = compare(sample(), right).unwrap();
        assert_eq!(report["same_inputs"], false);
        assert_eq!(
            report["input_differences"],
            json!(["end_ns", "initial_cash", "dataset"])
        );
        assert_eq!(report["left"]["statistics"]["initial_cash"], "1000");
        assert_eq!(report["right"]["statistics"]["initial_cash"], "2000");
        assert!(report["differences"].is_null());
        for key in ["fees", "funding", "final_equity", "market", "trade_count"] {
            let mut incomplete = sample();
            incomplete.value["statistics"][key] = Value::Null;
            assert_eq!(compare(sample(), incomplete), Err(Error::Corrupt));
        }
        let mut duplicate = sample();
        duplicate.value["strategy"]["factors"][1]["alias"] = json!("fast");
        assert_eq!(compare(sample(), duplicate), Err(Error::Corrupt));
        let mut changed = sample();
        changed.value["strategy"]["factors"] = json!([{"alias":"close"}]);
        assert_eq!(
            compare(sample(), changed).unwrap()["changed_factor_bindings"],
            json!(["close", "fast", "slow"])
        );
    }
}
