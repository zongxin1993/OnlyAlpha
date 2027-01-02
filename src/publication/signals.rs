//! 从已完成冷读的固定发布提取回调原值。收盘序号只用于分页，成交只沿原订单身份归属。
use super::{
    Error, Member, Result, array, content, ensure, fields, pages, parse, required, spot::decimal,
    text,
};
use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
use bigdecimal::{BigDecimal, RoundingMode};
use onlyalpha_domain::{base::OnlyDomainModel, numeric::OnlyDecimal};
use onlyalpha_json::{Value, json, record_fields};
use onlyalpha_strategy::{
    management::LockActivation,
    partial::{DrawdownStage, PartialStage, ReductionSource},
    timing::{HoldingClock, TimeExits},
};
use std::{collections::BTreeMap, ops::Range};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Projection {
    Detail,
    Comparison,
    Joint,
}

pub(super) fn rows(
    members: &[Member],
    stats: &Value,
    range: Range<usize>,
    projection: Projection,
) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    project(members, stats, range, projection, |row| {
        out.push(row);
        Ok(())
    })?;
    Ok(out)
}

// 整窗筛选与联合研究共用相同的事实投影。只留收盘时间和待关联成交，逐行交给调用方。
pub(super) fn visit(
    members: &[Member],
    stats: &Value,
    range: Range<usize>,
    output: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    project(members, stats, range, Projection::Detail, output)
}

pub(super) fn project(
    members: &[Member],
    stats: &Value,
    range: Range<usize>,
    projection: Projection,
    mut output: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let count = |key: &str| {
        text(&stats[key])?
            .parse::<usize>()
            .map_err(|_| Error::Integrity)
    };
    let bars = count("bar_count")?;
    ensure(range.start <= range.end && range.end <= bars && bars > 0)?;
    let profile = stats.get("profile").map(text).transpose()?;
    let mut times = Vec::new();
    pages::visit_closes(
        content(members, "close_curve")?,
        profile.is_some(),
        bars,
        range.clone(),
        |at, _| {
            times.push(at);
            Ok(())
        },
    )?;
    let mut times = times.into_iter();
    // 三种模型均为整单。页外和跨日成交也只按订单身份关联。
    let mut trades = BTreeMap::new();
    for trade in pages::rows(members, stats, true, 0..count("trade_count")?)? {
        let id = text(&trade["order_id"])?.to_owned();
        ensure(trades.insert(id, trade).is_none())?;
    }
    let mut orders = std::collections::BTreeSet::new();
    let mut attached = 0;
    let mut accept = |mut signal: Signal| {
        let at = times.next().ok_or(Error::MissingEvidence)?;
        ensure(text(&signal.row["timestamp_ns"])?.parse::<i64>() == Ok(at))?;
        if !signal.row["order_id"].is_null() {
            let order = text(&signal.row["order_id"])?;
            ensure(orders.insert(order.to_owned()))?;
            if let Some(trade) = trades.get(order) {
                signal.attach(trade.clone())?;
                attached += 1;
            }
        }
        let mut row = signal.finish()?;
        explain(&mut row)?;
        output(row)
    };
    match profile {
        Some(profile @ (MINUTE_SPOT_PROFILE | MINUTE_USDM_PROFILE)) => minute(
            members,
            bars,
            range.clone(),
            profile == MINUTE_SPOT_PROFILE,
            projection,
            &trades,
            &mut accept,
        )?,
        None => next_open(
            content(members, "execution_facts")?,
            bars,
            range.clone(),
            &mut accept,
        )?,
        _ => return Err(Error::Integrity),
    }
    ensure(times.next().is_none() && (range.len() != bars || attached == trades.len()))
}

fn explain(row: &mut Value) -> Result<()> {
    let status = row.get("order_status").ok_or(Error::MissingEvidence)?;
    let trades = row["trades"].as_array().ok_or(Error::Integrity)?;
    row["unfilled_reason"] = match (status.as_str(), trades.len()) {
        (Some("FILLED"), 1) => Value::Null,
        (None, 0) if status.is_null() && row["action"].is_null() && row["order_id"].is_null() => {
            row.get("unfilled_reason")
                .cloned()
                .unwrap_or_else(|| json!("NO_ORDER"))
        }
        (Some("EXPIRED"), 0) => json!("LIMIT_EXPIRED"),
        (Some("CANCELLED"), 0) if row["order_id"].is_null() => json!("INPUT_EXHAUSTED"),
        (Some("REJECTED"), 0) if row["order_id"].is_null() => row
            .get("unfilled_reason")
            .cloned()
            .ok_or(Error::MissingEvidence)?,
        (Some(code @ ("CANCELLED" | "REJECTED" | "FAILED")), 0) => json!(code),
        _ => return Err(Error::Integrity),
    };
    Ok(())
}

// 触发按一次有方向的信号或明确冲突计数；只有取得订单身份才计入委托分母。
#[derive(Default)]
struct Totals {
    bars: usize,
    triggered: usize,
    orders: usize,
    opens: usize,
    closes: usize,
    expired: usize,
    reasons: BTreeMap<String, usize>,
}

impl Totals {
    fn observe(&mut self, row: &Value, filter: &str) -> Result<bool> {
        self.bars += 1;
        let daily = &row["management"]["size_control"]["daily"];
        let raised = |name: &str| {
            !row["timestamp_ns"].is_null() && daily[name]["trigger_ns"] == row["timestamp_ns"]
        };
        let pause = &row["management"]["drawdown_control"]["pause"];
        let now = |key: &str| !row["timestamp_ns"].is_null() && pause[key] == row["timestamp_ns"];
        let filled = row["order_status"] == "FILLED";
        let triggered = !row["action"].is_null()
            || matches!(
                row["unfilled_reason"].as_str(),
                Some("CALLBACK_OPEN_ORDER_CONFLICT" | "SPOT_LIMIT_RULES")
            );
        let unfilled = triggered && !filled;
        if triggered {
            self.triggered += 1;
        }
        if !row["order_id"].is_null() {
            self.orders += 1;
        }
        if filled {
            match text(&row["action"])? {
                "BUY" => self.opens += 1,
                "SELL" => self.closes += 1,
                _ => return Err(Error::Integrity),
            }
        }
        if unfilled {
            if row["order_status"] == "EXPIRED" {
                self.expired += 1;
            }
            *self
                .reasons
                .entry(text(&row["unfilled_reason"])?.to_owned())
                .or_default() += 1;
        }
        Ok(match filter {
            "ALL" => true,
            "OPEN" => row["action"] == "BUY",
            "CLOSE" => row["action"] == "SELL",
            "UNFILLED" => unfilled,
            "FILLED" => filled,
            "NO_ORDER" => !triggered,
            "CANCELLED" | "EXPIRED" | "REJECTED" => row["order_status"] == filter,
            "PENDING_TIMEOUT" => row["lifecycle"]["terminal_reason"] == "pending-timeout",
            "REVERSE_ENTRY" => row["lifecycle"]["terminal_reason"] == "reverse-entry",
            "TAKE_PROFIT" => row["reason"] == "take-profit",
            "PARTIAL_TAKE_PROFIT" => PartialStage::from_reason(text(&row["reason"])?).is_some(),
            "SECOND_PARTIAL_TAKE_PROFIT" => row["reason"] == PartialStage::Second.reason(),
            "PARTIAL_EXIT_CANCEL" => row["lifecycle"]["terminal_reason"] == "partial-exit-cancel",
            "STOP_LOSS" => row["reason"] == "stop-loss",
            "BREAKEVEN_STOP" => row["reason"] == "breakeven-stop",
            "PROFIT_LOCK" => row["reason"] == "profit-lock",
            "PROFIT_GIVEBACK" => row["reason"] == "profit-giveback",
            "PROGRESS_TIMEOUT" => row["reason"] == "progress-timeout",
            "PROFIT_STAGNATION" => row["reason"] == "profit-stagnation",
            "PARTIAL_TIMEOUT" => row["reason"] == "partial-timeout",
            "DAILY_LOSS_SIZE" => raised("loss"),
            "DAILY_DRAWDOWN_SIZE" => raised("drawdown"),
            "DAILY_SIZE_JUMP" => ["loss", "drawdown"]
                .iter()
                .any(|key| raised(key) && daily[key]["jumped"] == true),
            "DAILY_SIZE_ACTIVE" => !daily["loss"].is_null() || !daily["drawdown"].is_null(),
            "DAILY_SIZE_RESTORED" => daily["restored"] == true,
            "DAILY_SIZE_CONFIRMING" => ["loss", "drawdown"].iter().any(|key| {
                daily[key]["confirmed_bars"]
                    .as_str()
                    .is_some_and(|bars| bars != "0")
            }),
            "DAILY_LOSS_SIZE_RECOVERED" => daily["loss_recovery"].is_object(),
            "DAILY_DRAWDOWN_SIZE_RECOVERED" => daily["drawdown_recovery"].is_object(),
            "DAILY_SIZE_RETRIGGERED" => ["loss", "drawdown"]
                .iter()
                .any(|key| raised(key) && daily[key]["retriggered"] == true),
            "SIZE_REDUCED" => row["management"]["size_control"]["reduced"] == true,
            "SIZE_RESTORED" => row["management"]["size_control"]["restored"] == true,
            "SIZE_BELOW_MINIMUM" => row["management"]["size_control"]["below_minimum"] == true,
            "DRAWDOWN_REDUCED" => row["management"]["drawdown_control"]["reduced"] == true,
            "DRAWDOWN_RESTORED" => row["management"]["drawdown_control"]["restored"] == true,
            "DRAWDOWN_ACTIVE" => row["management"]["drawdown_control"]["stage"]
                .as_u64()
                .is_some_and(|n| n > 0),
            "EQUITY_NEW_HIGH" => row["management"]["drawdown_control"]["new_high"] == true,
            "DRAWDOWN_PAUSED" => pause["phase"] == "PAUSED",
            "DRAWDOWN_PROBE" => now("probe_opened_ns"),
            "DRAWDOWN_REPAUSED" => now("repaused_ns"),
            "DRAWDOWN_RESUMED" => now("resumed_ns"),
            "DRAWDOWN_REDUCE" => DrawdownStage::from_reason(text(&row["reason"])?)
                .is_some_and(|s| s.source() == ReductionSource::Account),
            "DAILY_LOSS_REDUCE" => DrawdownStage::from_reason(text(&row["reason"])?)
                .is_some_and(|s| s.source() == ReductionSource::DailyLoss),
            "DAILY_DRAWDOWN_REDUCE" => DrawdownStage::from_reason(text(&row["reason"])?)
                .is_some_and(|s| s.source() == ReductionSource::DailyDrawdown),
            "SECOND_DAILY_REDUCE" => DrawdownStage::from_reason(text(&row["reason"])?)
                .is_some_and(|s| s.source() != ReductionSource::Account && s.number() == 2),
            "DAILY_REDUCE_JUMP" => row["management"]["entry_control"]["daily_reduction"]["stages"]
                .as_array()
                .is_some_and(|stages| {
                    stages
                        .iter()
                        .any(|s| s["jumped"] == true && s["trigger_ns"] == row["timestamp_ns"])
                }),
            "DAILY_REDUCE_BELOW_MINIMUM" => row["reason"] == "daily-reduce-below-minimum",
            "SECOND_DRAWDOWN_REDUCE" => row["reason"] == DrawdownStage::Second.reason(),
            "DRAWDOWN_REDUCE_JUMP" => {
                let position = &row["management"]["drawdown_control"]["position"];
                position["jumped"] == true && position["reduce_trigger_ns"] == row["timestamp_ns"]
            }
            "DRAWDOWN_EXIT" => row["reason"] == "drawdown-exit",
            "DAILY_LOSS_EXIT" => row["reason"] == "daily-loss-exit",
            "DAILY_DRAWDOWN_EXIT" => row["reason"] == "daily-drawdown-exit",
            "DRAWDOWN_BELOW_MINIMUM" => row["reason"] == "drawdown-below-minimum",
            "REENTRY_BLOCKED" => !row["management"]["reentry"]["blocked_reason"].is_null(),
            "REENTRY_RELEASED" => {
                !row["timestamp_ns"].is_null()
                    && row["management"]["reentry"]["released_ns"] == row["timestamp_ns"]
            }
            "TRAILING_STOP" => row["reason"] == "trailing-stop",
            "COOLDOWN" => row["reason"] == "cooldown",
            "ENTRY_RISK" => {
                let risk = &row["management"]["entry_control"];
                risk["started_rules"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty())
                    || risk["ended_rules"]
                        .as_array()
                        .is_some_and(|v| !v.is_empty())
                    || risk["blocked"] == true
                    || risk["cancel_requested"] == true
            }
            "ENTRY_BLOCKED" => row["management"]["entry_control"]["blocked"] == true,
            "ENTRY_RESUMED" => row["management"]["entry_control"]["resumed"] == true,
            "MAX_HOLDING" => row["reason"] == "max-holding",
            "SIGNAL_EXIT" => {
                (row["action"] == "SELL"
                    || (row["target_quantity"] == "0"
                        && row["unfilled_reason"] == "SPOT_LIMIT_RULES"))
                    && DrawdownStage::from_reason(text(&row["reason"])?).is_none()
                    && !matches!(
                        row["reason"].as_str(),
                        Some(
                            "take-profit"
                                | "drawdown-exit"
                                | "daily-loss-exit"
                                | "daily-drawdown-exit"
                                | "partial-take-profit"
                                | "partial-take-profit-2"
                                | "stop-loss"
                                | "breakeven-stop"
                                | "profit-lock"
                                | "profit-giveback"
                                | "trailing-stop"
                                | "progress-timeout"
                                | "profit-stagnation"
                                | "partial-timeout"
                                | "max-holding"
                        )
                    )
            }
            _ => return Err(Error::Integrity),
        })
    }

    fn summary(&self) -> Result<Value> {
        use bigdecimal::{BigDecimal, RoundingMode};
        let filled = self.opens + self.closes;
        ensure(filled + self.expired <= self.orders && self.orders <= self.triggered)?;
        let rate = |n: usize| {
            (self.orders > 0).then(|| {
                (BigDecimal::from(n as u64) / BigDecimal::from(self.orders as u64))
                    .with_scale_round(12, RoundingMode::HalfEven)
                    .normalized()
                    .to_plain_string()
            })
        };
        let reasons = self
            .reasons
            .iter()
            .map(|(k, n)| (k, n.to_string()))
            .collect::<BTreeMap<_, _>>();
        Ok(
            json!({"bar_count":self.bars.to_string(),"trigger_count":self.triggered.to_string(),"no_order_count":(self.bars-self.triggered).to_string(),
            "open_count":self.opens.to_string(),"close_count":self.closes.to_string(),"order_count":self.orders.to_string(),
            "filled_count":filled.to_string(),"expired_count":self.expired.to_string(),"fill_rate":rate(filled),"expiry_rate":rate(self.expired),
            "unfilled_reasons":reasons}),
        )
    }
}

// 当前行按流式投影处理。加入页内集合前，按原文大小预留存储与组装副本。
pub(super) fn retain_signal(
    budget: &mut crate::memory::MemoryReservation,
    row: &Value,
) -> Result<()> {
    budget
        .retain_history(onlyalpha_json::compact_len(row))
        .map_err(|_| Error::BudgetExceeded)
}

pub(super) fn report(
    mut budget: crate::memory::MemoryReservation,
    members: &[Member],
    stats: &Value,
    filter: &str,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let bars = text(&stats["bar_count"])?
        .parse()
        .map_err(|_| Error::Integrity)?;
    let mut items = Vec::new();
    let mut matched = 0;
    let mut totals = Totals::default();
    visit(members, stats, 0..bars, |row| {
        if totals.observe(&row, filter)? {
            if matched >= offset && items.len() < limit {
                retain_signal(&mut budget, &row)?;
                items.push(row);
            }
            matched += 1;
        }
        Ok(())
    })?;
    ensure(totals.bars == bars)?;
    Ok(
        json!({"run_id":stats["run_id"],"publication_fingerprint":stats["publication_fingerprint"],
        "attempt_id":stats["attempt_id"],"market":stats["market"],"instrument_id":stats["instrument_id"],
        "currency":stats["currency"],"total":matched.to_string(),"items":items,"summary":totals.summary()?}),
    )
}

struct Signal {
    row: Value,
    expected_fill: Option<(String, OnlyDecimal)>,
}

impl Signal {
    fn new(at: i64, factors: Value, decision: &Value) -> Result<Self> {
        let target = decision
            .get("target_quantity")
            .ok_or(Error::MissingEvidence)?;
        if !target.is_null() {
            decimal(target)?;
        }
        let row = json!({
            "timestamp_ns": at.to_string(), "factors": factors, "conditions":null, "management":null,
            "reason": text(&decision["reason"])?, "target_quantity": target,
            "action": null, "order_id": null, "order_status": null, "trades": [],
            "order_quantity":null,"limit_price":null,"wait_ns":null,"lifecycle":null,
        });
        Ok(Self {
            row,
            expected_fill: None,
        })
    }

    fn action(&mut self, side: &Value, status: &Value) -> Result<()> {
        ensure(
            matches!(text(side)?, "BUY" | "SELL")
                && matches!(
                    text(status)?,
                    "FILLED" | "REJECTED" | "CANCELLED" | "EXPIRED" | "FAILED"
                ),
        )?;
        self.row["action"] = side.clone();
        self.row["order_status"] = status.clone();
        Ok(())
    }

    fn fill(&mut self, order: &Value, trade: &Value, quantity: &Value) -> Result<()> {
        self.row["order_id"] = json!(text(order)?);
        self.expected_fill = Some((text(trade)?.to_owned(), decimal(quantity)?));
        Ok(())
    }

    fn attach(&mut self, trade: Value) -> Result<()> {
        let (expected, quantity) = self.expected_fill.take().ok_or(Error::Mismatch)?;
        ensure(
            trade["trade_id"] == expected
                && trade["side"] == self.row["action"]
                && decimal(&trade["quantity"])? == quantity,
        )?;
        let nanos = |v: &Value| text(v)?.parse::<i64>().map_err(|_| Error::Integrity);
        let wait = nanos(&trade["applied_ns"])?
            .checked_sub(nanos(&self.row["timestamp_ns"])?)
            .filter(|n| *n >= 0)
            .ok_or(Error::Integrity)?;
        self.row["wait_ns"] = json!(wait.to_string());
        self.row["trades"] = Value::Array(vec![trade]);
        Ok(())
    }

    fn finish(self) -> Result<Value> {
        ensure(self.expected_fill.is_none())?;
        Ok(self.row)
    }
}

// 单标的整单模型最多一张挂单。订单按原始受理时刻排序，跨页保留同一持仓周期编号。
fn lifecycle(
    snapshot: &Value,
    observations: &[Value],
    bars: usize,
    cycle: &mut u64,
) -> Result<Value> {
    const MINUTE: i64 = 60_000_000_000;
    let at = |key: &str| {
        snapshot[key]["unix_nanos"]
            .as_i64()
            .ok_or(Error::MissingEvidence)
    };
    let created = at("created_at")?;
    let terminal = at("updated_at")?;
    let accepted = at("accepted_at")?;
    let submitted = at("submitted_at")?;
    ensure(created <= submitted && submitted <= accepted && accepted <= terminal)?;
    let status = text(&snapshot["status"])?;
    let side = text(&snapshot["side"])?;
    let (requested, cause) = if status == "CANCELLED" {
        let cancel = at("cancel_requested_at")?;
        ensure((accepted..=terminal).contains(&cancel))?;
        let first = crate::worker::minute::pages::range(observations, bars, 0..1)
            .map_err(|_| Error::Integrity)?
            .next()
            .ok_or(Error::MissingEvidence)?
            .map_err(|_| Error::Integrity)?;
        let start = first["timestamp_ns"].as_i64().ok_or(Error::Integrity)?;
        let delta = cancel
            .checked_sub(start)
            .filter(|d| *d >= 0 && d % MINUTE == 0)
            .ok_or(Error::Integrity)?;
        let index = usize::try_from(delta / MINUTE).map_err(|_| Error::Integrity)?;
        let row = crate::worker::minute::pages::range(observations, bars, index..index + 1)
            .map_err(|_| Error::Integrity)?
            .next()
            .ok_or(Error::MissingEvidence)?
            .map_err(|_| Error::Integrity)?;
        let reason = text(&row["decision"]["reason"])?;
        ensure(
            row["timestamp_ns"] == cancel
                && matches!(
                    reason,
                    "pending-timeout"
                        | "reverse-entry"
                        | "risk-entry-cancel"
                        | "partial-exit-cancel"
                )
                && row["open_orders"][0]["request_id"] == snapshot["request_id"]["value"],
        )?;
        (Some(cancel), reason.to_owned())
    } else {
        (None, status.to_owned())
    };
    if side == "BUY" && status == "FILLED" {
        *cycle += 1;
    }
    let holding = (side == "SELL" || status == "FILLED").then(|| cycle.to_string());
    ensure(holding.is_none() || *cycle > 0)?;
    // 撤单确认可能在下一根才可见。申请后不再给原委托一次撮合机会。
    let end = requested.unwrap_or(terminal);
    let waited = end.checked_sub(submitted).ok_or(Error::Integrity)? / MINUTE;
    ensure(waited <= bars as i64)?;
    let eligible = submitted.checked_add(MINUTE).filter(|t| *t <= end);
    Ok(
        json!({"submitted_ns":submitted.to_string(),"accepted_ns":accepted.to_string(),
        "first_eligible_close_ns":eligible.map(|v|v.to_string()),"terminal_ns":terminal.to_string(),
        "waiting_bars":waited.to_string(),"cancel_requested_ns":requested.map(|v| v.to_string()),"terminal_reason":cause,"cycle":holding,
        "exit_reason":null}),
    )
}

fn condition_values(values: &Value) -> Result<onlyalpha_strategy::callback::StrategyFactors> {
    use onlyalpha_strategy::callback::{MissingFactor, StrategyFactor, StrategyFactors};
    let mut map = BTreeMap::new();
    for (alias, value) in values.as_object().ok_or(Error::Integrity)? {
        let factor = if value.is_null() {
            StrategyFactor::Missing(MissingFactor::MissingInput)
        } else {
            StrategyFactor::Value(decimal(value)?)
        };
        map.insert(alias.clone(), factor);
    }
    Ok(StrategyFactors::new(map))
}

/// 价格变化按每单位初始风险折算。只在投影时舍入，不参与阈值判断。
pub(super) fn price_r(
    price: &BigDecimal,
    cost: &BigDecimal,
    distance: &BigDecimal,
) -> Result<String> {
    ensure(distance > &BigDecimal::from(0))?;
    Ok(((price - cost) / distance)
        .with_scale_round(12, RoundingMode::HalfEven)
        .normalized()
        .to_plain_string())
}

// 整单回测按原受理单跟踪。无对应成交的终态不能解释仓位减少。
struct PendingDrawdown {
    stage: DrawdownStage,
    request_id: String,
    before: OnlyDecimal,
    sell: OnlyDecimal,
    applied: Option<i64>,
}

// 只读已经逐笔复核的持仓快照。峰值始于开仓成交可见的第一根收盘。
#[derive(Default)]
struct HoldingTrace {
    reentry: onlyalpha_strategy::reentry::ReentryClock,
    closing: Option<(i64, onlyalpha_strategy::reentry::ClosingFill)>,
    size_exit: Option<String>,
    lock_times: [Option<i64>; 2],
    initial_quantity: Option<OnlyDecimal>,
    first_at: Option<i64>,
    second_at: Option<i64>,
    pending_reduction: Option<(PartialStage, OnlyDecimal)>,
    guard: onlyalpha_strategy::partial::DrawdownPosition,
    pending_drawdown: Option<PendingDrawdown>,
    drawdown_fills: [Option<(i64, OnlyDecimal)>; 6],
    entries: onlyalpha_strategy::entry::EntryClock,
    entry_atr: Option<OnlyDecimal>,
    holding: HoldingClock,
    trough: Option<OnlyDecimal>,
    remaining: i64,
}
fn time_report(clock: &HoldingClock, plan: TimeExits, maximum: Option<i64>) -> Value {
    let Some(held) = clock.held.filter(|_| plan.enabled()) else {
        return Value::Null;
    };
    let mut progress = Vec::new();
    let mut partial = Vec::new();
    for i in 0..2 {
        if let Some(t) = plan.progress[i] {
            let reached = clock.reached[i];
            progress.push(json!({"stage":i+1,"check_bars":t.bars.to_string(),"min_r_milli":t.min_r_milli.to_string(),
                "reached_ns":reached.map(|b|b.at_ns.to_string()),
                "remaining_bars":reached.is_none().then(||(t.bars-held).max(0).to_string())}));
        }
        if let Some(limit) = plan.partial_bars[i] {
            let start = clock.partial_at[i];
            partial.push(json!({"stage":i+1,"bars":limit.to_string(),
                "started_ns":start.map(|b|b.at_ns.to_string()),
                "remaining_bars":start.map(|b|(limit-(held-b.index)).max(0).to_string())}));
        }
    }
    let stagnation = plan.stagnation.map(|s| {
        let (trigger, stage) = match s.activation {
            LockActivation::PeakRiskMilli(n) => (Some(n.to_string()), None),
            LockActivation::AfterPartial(PartialStage::First) => (None, Some(1)),
            LockActivation::AfterPartial(PartialStage::Second) => (None, Some(2)),
        };
        let age = clock.stagnant_bars();
        json!({"bars":s.bars.to_string(),"trigger_r_milli":trigger,"after_partial":stage,
            "started_ns":clock.stagnation_start.map(|b|b.at_ns.to_string()),
            "elapsed_bars":age.map(|n|n.to_string()),"remaining_bars":age.map(|n|(s.bars-n).max(0).to_string())})
    });
    json!({"held_bars":held,"max_holding_remaining":maximum.map(|n|(n-held).max(0).to_string()),
        "last_high_ns":clock.last_high.map(|b|b.at_ns.to_string()),"progress":progress,
        "stagnation":stagnation,"partial":partial,"due_reason":clock.timeout(plan)})
}

impl HoldingTrace {
    // 受理单已经与本次决策核对。跨页时也按原单取成交，仅在入账收盘公开。
    fn bind_sale(
        &mut self,
        at: i64,
        signal: &Value,
        order: &Value,
        trades: &BTreeMap<String, Value>,
    ) -> Result<()> {
        let before = decimal(&signal["management"]["position_quantity"])?;
        let sell = decimal(&signal["order_quantity"])?;
        let reason = text(&signal["reason"])?;
        let reduce = DrawdownStage::from_reason(reason);
        if reduce.is_none() && sell != before {
            return Ok(());
        }
        let id = text(&order["order_id"]["value"])?;
        let mut applied = None;
        if order["status"] == "FILLED" {
            let fill = trades.get(id).ok_or(Error::MissingEvidence)?;
            let ns = text(&fill["applied_ns"])?
                .parse::<i64>()
                .map_err(|_| Error::Integrity)?;
            ensure(
                ns > at
                    && fill["order_id"] == id
                    && text(&fill["trade_id"])? == text(&order["last_trade_id"]["value"])?
                    && fill["side"] == "SELL"
                    && decimal(&fill["quantity"])? == sell,
            )?;
            applied = Some(ns);
            if reduce.is_none() {
                ensure(self.closing.is_none())?;
                self.closing = Some((
                    ns,
                    onlyalpha_strategy::reentry::ClosingFill {
                        reason: reason.to_owned(),
                        price: decimal(&fill["price"])?,
                    },
                ));
            }
        } else {
            ensure(!trades.contains_key(id))?;
        }
        if let Some(stage) = reduce {
            ensure(
                self.pending_drawdown.is_none()
                    && stage.source().stages().into_iter().all(|s| {
                        s.number() < stage.number() || self.drawdown_fills[s as usize].is_none()
                    })
                    && sell < before
                    && !sell.is_negative()
                    && !sell.is_zero(),
            )?;
            self.pending_drawdown = Some(PendingDrawdown {
                stage,
                request_id: text(&order["request_id"]["value"])?.to_owned(),
                before,
                sell,
                applied,
            });
        }
        Ok(())
    }

    fn observe_reduction(&mut self, at: i64, quantity: &str, orders: &[Value]) -> Result<()> {
        let Some(pending) = &self.pending_drawdown else {
            return Ok(());
        };
        let held = decimal(&json!(quantity))?;
        if let [order] = orders {
            ensure(
                order["request_id"] == pending.request_id
                    && held == pending.before
                    && pending.applied.is_none_or(|ns| ns > at),
            )?;
            return Ok(());
        }
        ensure(orders.is_empty())?;
        if let Some(ns) = pending.applied {
            ensure(
                ns == at
                    && onlyalpha_domain::numeric::only_subtract(&pending.before, &pending.sell)
                        .map_err(|_| Error::Integrity)?
                        == held,
            )?;
            self.drawdown_fills[pending.stage as usize] = Some((at, pending.sell.clone()));
        } else {
            ensure(held == pending.before)?;
        }
        self.pending_drawdown = None;
        Ok(())
    }

    fn observe(
        &mut self,
        row: &Value,
        definition: &onlyalpha_strategy::definition::StrategyDefinition,
        rules: onlyalpha_strategy::management::Management,
        spot: bool,
        grid: Option<&onlyalpha_domain::market_rules::OnlyStaticLimitRules>,
        compare_precision: bool,
    ) -> Result<Value> {
        let equity = decimal(&row["account"]["total_equity"])?;
        let close = decimal(&row["close"])?;
        let positions = array(&row["account"]["positions"])?;
        let (quantity, cost) = match positions {
            [] => {
                self.initial_quantity = None;
                self.first_at = None;
                self.second_at = None;
                self.pending_reduction = None;
                ensure(self.pending_drawdown.is_none())?;
                self.drawdown_fills = Default::default();
                if self.holding.held.is_some() {
                    self.entry_atr = None;
                    self.remaining = rules.cooldown_bars.unwrap_or_default();
                }
                self.holding = HoldingClock::default();
                self.trough = None;
                self.lock_times = [None; 2];
                if !rules.reentry.enabled() && row["decision"]["reason"] == "cooldown" {
                    ensure(self.remaining > 0)?;
                    self.remaining -= 1;
                }
                ("0", None)
            }
            [position] => {
                if self.trough.as_ref().is_none_or(|v| v > &close) {
                    self.trough = Some(close.clone())
                }
                (
                    text(&position["quantity"])?,
                    Some(decimal(&position["average_cost"])?),
                )
            }
            _ => return Err(Error::Integrity),
        };
        let show = |n: &OnlyDecimal| n.as_big_decimal().normalized().to_plain_string();
        let at = row["timestamp_ns"].as_i64().ok_or(Error::Integrity)?;
        // 成交按原单关联，只在入账当根使用。分页仍从首柱推进，禁止从下单时刻预知成交价。
        let exit = if self.closing.as_ref().is_some_and(|(ns, _)| *ns <= at) {
            let (ns, sale) = self.closing.take().ok_or(Error::Integrity)?;
            ensure(ns == at && cost.is_none())?;
            Some(sale)
        } else {
            None
        };
        // 仅配置连亏档位时也保留清仓原因，不额外启用再入场等待。
        if rules.controls_size() {
            if cost.is_some() {
                self.size_exit = None;
            } else if let Some(fill) = &exit {
                self.size_exit = Some(fill.reason.clone());
            }
        }
        self.reentry
            .advance(
                rules,
                at,
                &close,
                cost.as_ref(),
                self.entry_atr.as_ref(),
                exit,
            )
            .map_err(|_| Error::Integrity)?;
        let reentry=self.reentry.state().map(|s|{
            self.remaining=s.remaining;
            let stop=s.exit.reason=="stop-loss";
            json!({"exit_reason":s.exit.reason,"exit_ns":s.exit_ns.to_string(),"exit_price":show(&s.exit.price),
                "cooldown_bars":s.cooldown_bars.to_string(),"cooldown_remaining":s.remaining.to_string(),
                "rearm":s.rearm,"fresh_confirm":s.fresh_confirm,
                "recovery_price":s.threshold.as_ref().filter(|_|stop).map(show),
                "pullback_price":s.threshold.as_ref().filter(|_|!stop).map(show),
                "required_bars":s.required.to_string(),"confirmed_bars":s.confirmed.to_string(),
                "price_confirmed_ns":s.confirmed_ns.map(|n|n.to_string()),
                "blocked_reason":s.block(),"released_ns":s.released_ns.map(|n|n.to_string())})
        });
        let distance = cost
            .as_ref()
            .map(|v| rules.distance(v, self.entry_atr.as_ref()))
            .transpose()
            .map_err(|_| Error::Integrity)?
            .flatten();

        if self.pending_drawdown.is_some() {
            self.observe_reduction(at, quantity, array(&row["open_orders"])?)?;
        }
        let partial_exit = if let (Some(plan), Some(cost)) = (rules.partial, cost.as_ref()) {
            let held = decimal(&positions[0]["quantity"])?;
            let initial = self.initial_quantity.get_or_insert_with(|| held.clone());
            let sold = onlyalpha_domain::numeric::only_subtract(initial, &held)
                .map_err(|_| Error::Integrity)?;
            ensure(!sold.is_negative())?;
            // 从实际持仓变化确认档位。跳档时两档在同一回调首次可见，归因仍只记一次成交。
            if let Some((stage, target)) = &self.pending_reduction
                && &held == target
            {
                let at = row["timestamp_ns"].as_i64().ok_or(Error::Integrity)?;
                ensure(
                    self.second_at.is_none()
                        && (self.first_at.is_none() || *stage == PartialStage::Second),
                )?;
                self.first_at.get_or_insert(at);
                if *stage == PartialStage::Second {
                    ensure(rules.second_partial.is_some())?;
                    self.second_at = Some(at);
                }
                self.pending_reduction = None;
            }
            ensure(
                sold.is_zero()
                    == (self.first_at.is_none() && self.drawdown_fills.iter().all(Option::is_none)),
            )?;
            if array(&row["open_orders"])?.is_empty() {
                self.pending_reduction = None;
            }
            if let Some(stage) = PartialStage::from_reason(text(&row["decision"]["reason"])?)
                && row["decision"]["blocked"].is_null()
            {
                let sell = decimal(&row["intent"]["quantity"])?;
                ensure(!sell.is_zero() && !sell.is_negative() && sell < held)?;
                let rest = onlyalpha_domain::numeric::only_subtract(&held, &sell)
                    .map_err(|_| Error::Integrity)?;
                self.pending_reduction = Some((stage, rest));
            }
            let mut stages = Vec::new();
            for (level, target, visible) in [
                (1, Some(plan), self.first_at),
                (2, rules.second_partial, self.second_at),
            ] {
                if let Some(target) = target {
                    stages.push(json!({"stage":level,
                        "trigger_price":show(&target.trigger.price(cost, distance.as_ref()).map_err(|_|Error::Integrity)?),
                        "cumulative_close_bps":target.close_bps.to_string(),
                        "filled_ns":visible.map(|n|n.to_string())}));
                }
            }
            json!({"initial_quantity":show(initial),"reduced_quantity":show(&sold),"stages":stages})
        } else {
            Value::Null
        };
        let filled = self
            .second_at
            .map(|_| PartialStage::Second)
            .or(self.first_at.map(|_| PartialStage::First));
        if let Some(cost) = cost.as_ref() {
            self.holding
                .advance(
                    rules,
                    row["timestamp_ns"].as_i64().ok_or(Error::Integrity)?,
                    Some(&close),
                    Some(cost),
                    self.entry_atr.as_ref(),
                    filled,
                )
                .map_err(|_| Error::Integrity)?;
        }
        let time_exit = time_report(&self.holding, rules.time_exits, rules.max_holding_bars);
        let risk_progress = if let (Some(cost), Some(gap)) = (cost.as_ref(), distance.as_ref()) {
            let relative = |price: &OnlyDecimal| {
                price_r(
                    price.as_big_decimal(),
                    cost.as_big_decimal(),
                    gap.as_big_decimal(),
                )
            };
            let high = self
                .holding
                .peak
                .as_ref()
                .filter(|p| *p > cost)
                .unwrap_or(cost);
            let low = self.trough.as_ref().filter(|p| *p < cost).unwrap_or(cost);
            // 浮盈最多回吐到零，跌破成本的部分属于亏损。先用原价相减，再对比值取整。
            let retained = if close > *cost { &close } else { cost };
            let peak_profit = high.as_big_decimal() - cost.as_big_decimal();
            let giveback_rate = if high > cost {
                Some(price_r(
                    high.as_big_decimal(),
                    retained.as_big_decimal(),
                    &peak_profit,
                )?)
            } else {
                None
            };
            json!({"initial_risk_distance":show(gap),"current_r":relative(&close)?,
                "giveback_r":price_r(high.as_big_decimal(),retained.as_big_decimal(),gap.as_big_decimal())?,
                "giveback_rate":giveback_rate,
                "max_favorable_r":relative(high)?,"max_adverse_r":relative(low)?})
        } else {
            Value::Null
        };
        let mut size_control = Value::Null;
        let mut drawdown_control = Value::Null;
        let mut bps = 10000;
        let entry_control = if rules.manages_entries() {
            let at = row["timestamp_ns"].as_i64().ok_or(Error::Integrity)?;
            let pending_buy = if rules.has_daily_reduction()
                || rules.exit_on_daily_loss
                || rules.exit_on_daily_drawdown
                || rules
                    .drawdown
                    .is_some_and(|plan| plan.pause.is_some() || plan.protects_position())
            {
                match array(&row["open_orders"])? {
                    [] => false,
                    [order] if order["side"] == "BUY" => true,
                    [order] if order["side"] == "SELL" => false,
                    _ => return Err(Error::Integrity),
                }
            } else {
                false
            };
            let state = self
                .entries
                .advance(rules, at, &equity, cost.is_some(), pending_buy)
                .map_err(|_| Error::Integrity)?;
            let reason = text(&row["decision"]["reason"])?;
            if rules.protects_position() {
                let held = positions
                    .first()
                    .map(|p| decimal(&p["quantity"]))
                    .transpose()?;
                self.guard
                    .observe(rules, state, held.as_ref(), pending_buy, grid)
                    .map_err(|_| Error::Integrity)?;
            }
            let mut daily_reduction = Value::Null;
            if rules.has_daily_reduction() {
                let g = &self.guard;
                let stages:Vec<_> = [ReductionSource::DailyLoss,ReductionSource::DailyDrawdown]
                    .into_iter().flat_map(ReductionSource::stages).filter_map(|stage|{
                        let step=g.step(stage)?;
                        let d=step.daily.as_ref()?;
                        let fill=self.drawdown_fills[stage as usize].as_ref();
                        const DAY:i64=86_400_000_000_000;
                        Some(json!({
                            "reason":stage.reason(),"stage":stage.number(),
                            "trigger_ns":step.trigger_ns.to_string(),"basis_equity":show(&d.basis),
                            "trigger_equity":show(&d.equity),"threshold_bps":d.threshold_bps,
                            "cumulative_close_bps":d.close_bps,"target_quantity":step.target.as_ref().map(show),
                            "jumped":stage.number()==2 && g.jumped(stage.source()),
                            "carried":step.trigger_ns.div_euclid(DAY)!=at.div_euclid(DAY),
                            "reached_ns":step.reached_ns.map(|ns|ns.to_string()),
                            "filled_ns":fill.map(|(n,_)|n.to_string()),"filled_quantity":fill.map(|(_,q)|show(q))
                        }))
                    }).collect();
                if !stages.is_empty() {
                    daily_reduction = json!({"basis_quantity":g.daily_before.as_ref().map(show),
                        "pending_buy":pending_buy,"stages":stages});
                }
            }
            if rules.controls_size() {
                let control = state.size_control(rules, &self.reentry);
                bps = control.effective_bps();
                if let (Some(plan), Some(d)) = (rules.drawdown, &state.drawdown) {
                    let rate = onlyalpha_analytics::equity_change_rate(
                        equity.as_big_decimal(),
                        d.high.as_big_decimal(),
                    )
                    .map_err(|_| Error::Integrity)?
                    .ok_or(Error::Integrity)?;
                    let pause = d.pause.as_ref().map(|p| {
                        use onlyalpha_strategy::entry::PausePhase;
                        let phase = match p.phase {
                            PausePhase::Paused => "PAUSED",
                            PausePhase::Probe => "PROBE",
                            PausePhase::Recovering => "RECOVERING",
                            PausePhase::Resumed => "RESUMED",
                        };
                        json!({
                            "phase":phase, "paused_ns":p.paused_ns.to_string(),
                            "pause_equity":show(&p.pause_equity),"remaining_bars":p.remaining.to_string(),
                            "probe_count":p.entries.to_string(),"probe_size_bps":control.probe_bps,
                            "probe_binding":control.probe_bps==Some(bps),
                            "probe_opened_ns":p.probe_opened_ns.map(|v|v.to_string()),
                            "probe_closed_ns":p.probe_closed_ns.map(|v|v.to_string()),
                            "probe_pnl":p.probe_pnl.as_ref().map(show),
                            "repaused_ns":p.repaused_ns.map(|v|v.to_string()),
                            "resumed_ns":p.resumed_ns.map(|v|v.to_string())
                        })
                    });
                    let mut position = Value::Null;
                    if plan.protects_position() {
                        let g = &self.guard;
                        if g.step(DrawdownStage::First).is_some() || g.exit_ns.is_some() {
                            let stages: Vec<_> = ReductionSource::Account
                                .stages()
                                .into_iter()
                                .filter_map(|stage| {
                                    let step = g.step(stage)?;
                                    let fill = self.drawdown_fills[stage as usize].as_ref();
                                    Some(json!({
                                        "stage":stage as usize + 1,
                                        "trigger_ns":step.trigger_ns.to_string(),
                                        "target_quantity":step.target.as_ref().map(show),
                                        "reached_ns":step.reached_ns.map(|n| n.to_string()),
                                        "filled_ns":fill.map(|(n,_)| n.to_string()),
                                        "filled_quantity":fill.map(|(_,q)| show(q))
                                    }))
                                })
                                .collect();
                            let current = stages.last().unwrap_or(&Value::Null);
                            position = json!({
                                "reduce_trigger_ns":g.step(DrawdownStage::First).map(|s| s.trigger_ns.to_string()),
                                "exit_trigger_ns":g.exit_ns.map(|n| n.to_string()),
                                "basis_quantity":g.before.as_ref().map(show),
                                "stage":current["stage"],"jumped":g.jumped(ReductionSource::Account),
                                "target_quantity":current["target_quantity"],
                                "reached_ns":current["reached_ns"],
                                "filled_ns":current["filled_ns"],
                                "filled_quantity":current["filled_quantity"],
                                "stages":stages
                            });
                        }
                    }
                    drawdown_control = json!({
                        "position":position,
                        "pause":pause,
                        "high_water_mark":show(&d.high),"high_ns":d.high_ns.to_string(),
                        "new_high":d.new_high,"underwater_bars":d.underwater_bars.to_string(),
                        "drawdown":rate.to_plain_string(),"stage":d.stage,"size_bps":control.drawdown_bps,
                        "restore_bps":d.tier.map(|t|t.restore_bps),
                        "confirmed_bars":d.confirmed_bars.to_string(),
                        "required_bars":plan.confirm_bars.to_string(),
                        "reduced":d.reduced_ns==Some(at),"restored":d.restored_ns==Some(at),
                        "reduced_ns":d.reduced_ns.map(|v|v.to_string()),
                        "restored_ns":d.restored_ns.map(|v|v.to_string())
                    });
                }
                let loss = control.daily_loss_bps == Some(bps);
                let drawdown = control.daily_drawdown_bps == Some(bps);
                let shared = [
                    control.exit_bps,
                    control.loss_bps,
                    control.drawdown_bps,
                    control.probe_bps,
                ]
                .contains(&Some(bps));
                let source = match (
                    control.exit_bps == Some(bps),
                    control.loss_bps == Some(bps),
                    control.drawdown_bps == Some(bps),
                ) {
                    _ if bps == 10000 => None,
                    _ if (loss && drawdown) || ((loss || drawdown) && shared) => Some("MULTIPLE"),
                    _ if loss => Some("DAILY_LOSS"),
                    _ if drawdown => Some("DAILY_DRAWDOWN"),
                    (true, false, false) => Some("EXIT"),
                    (false, true, false) => Some("LOSS"),
                    (true, true, false) => Some("BOTH"),
                    (false, false, true) => Some("DRAWDOWN"),
                    (true, false, true) => Some("EXIT_DRAWDOWN"),
                    (false, true, true) => Some("LOSS_DRAWDOWN"),
                    (true, true, true) => Some("ALL"),
                    (false, false, false) if control.probe_bps == Some(bps) => Some("PROBE"),
                    _ => return Err(Error::Integrity),
                };
                let daily = if rules.has_daily_size() {
                    use onlyalpha_strategy::entry::DailySizeProgress;
                    let tier = |p: &DailySizeProgress| {
                        p.current().map(|hit| {
                        json!({
                            "stage":hit.stage,"trigger_ns":hit.trigger_ns.to_string(),
                            "basis_equity":show(&hit.basis),"trigger_equity":show(&hit.equity),
                            "threshold_bps":hit.tier.trigger_bps,"size_bps":hit.tier.size_bps,
                            "jumped":hit.jumped,"binding":hit.tier.size_bps == bps,
                            "retriggered":hit.retriggered,
                            "restore_bps":hit.tier.recovery.map(|r|r.restore_bps),
                            "required_bars":hit.tier.recovery.map(|r|r.confirm_bars.to_string()),
                            "confirmed_bars":p.confirmed_bars.to_string(),
                        })
                    })
                    };
                    let recovered = |p: &DailySizeProgress, basis: &OnlyDecimal| -> Result<Value> {
                        let Some(hit) = &p.recovered else {
                            return Ok(Value::Null);
                        };
                        let plan = hit.tier.recovery.ok_or(Error::Integrity)?;
                        Ok(json!({
                            "from_stage":hit.stage,"to_stage":hit.stage-1,
                            "trigger_ns":hit.trigger_ns.to_string(),
                            "basis_equity":show(basis),"equity":show(&equity),
                            "restore_bps":plan.restore_bps,"confirmed_bars":plan.confirm_bars.to_string()
                        }))
                    };
                    let day = &state.daily_size;
                    json!({"loss":tier(&day.loss),"drawdown":tier(&day.drawdown),
                           "loss_recovery":recovered(&day.loss,&state.day_open)?,
                           "drawdown_recovery":recovered(&day.drawdown,&state.day_high)?,
                           "restored":day.restored})
                } else {
                    Value::Null
                };
                size_control = json!({
                    "daily":daily,
                    "loss_stage":state.loss_stage,"consecutive_losses":state.consecutive_losses.to_string(),
                    "exit_reason":self.size_exit,
                    "exit_bps":control.exit_bps,"loss_bps":control.loss_bps,"effective_bps":bps,
                    "source":source,"restored":state.size_restored_ns == Some(at),
                    "restored_ns":state.size_restored_ns.map(|ns|ns.to_string()),
                    "reduced":false,"below_minimum":false,"minimum_reason":null,
                    "original_budget":null,"adjusted_budget":null,"original_quantity":null,"adjusted_quantity":null
                });
            }
            json!({
                "daily_entries":state.daily_entries.to_string(),
                "daily_reduction":daily_reduction,
                "daily_exit":state.daily_exit.as_ref().map(|d|json!({
                    "reason":d.reason,"trigger_ns":d.trigger_ns.to_string(),
                    "trigger_equity":show(&d.equity),"basis_equity":show(&d.basis),
                    "threshold_bps":d.threshold_bps,"pending_buy":pending_buy,
                    "carried":state.active.contains(&"daily-exit-pending")
                })),
                "day_open_equity":show(&state.day_open),"day_high_equity":show(&state.day_high),
                "consecutive_losses":state.consecutive_losses.to_string(),
                "loss_cooldown_remaining":state.loss_cooldown_remaining.to_string(),
                "active_rules":state.active,"started_rules":state.started,"ended_rules":state.ended,
                "paused_since_ns":state.paused_since_ns.map(|n|n.to_string()),"resumed":state.resumed,
                "blocked":state.block()==Some(reason),"cancel_requested":reason=="risk-entry-cancel"
            })
        } else {
            Value::Null
        };
        let size = definition
            .params()
            .get(if spot { "target_quantity" } else { "quantity" })
            .ok_or(Error::MissingEvidence)?;
        let intent = &row["intent"];
        let buy = intent["side"] == "BUY";
        if buy && rules.uses_atr() {
            self.entry_atr = Some(decimal(&row["factors"]["atr"])?);
        }
        let levels = cost
            .as_ref()
            .map(|v| {
                rules.for_position(filled).protection(
                    v,
                    self.holding.peak.as_ref(),
                    self.entry_atr.as_ref(),
                )
            })
            .transpose()
            .map_err(|_| Error::Integrity)?
            .unwrap_or_default();
        let profit_lock = if let Some(stop) = levels.profit_lock() {
            let at = row["timestamp_ns"].as_i64().ok_or(Error::Integrity)?;
            for (time, line) in self.lock_times.iter_mut().zip(&levels.profit_locks) {
                if line.is_some() {
                    time.get_or_insert(at);
                }
            }
            json!({"stage":if levels.profit_locks[1].is_some(){2}else{1},"stop":show(stop),
                "first_activated_ns":self.lock_times[0].map(|t|t.to_string()),
                "second_activated_ns":self.lock_times[1].map(|t|t.to_string())})
        } else {
            Value::Null
        };
        let sizing =
            buy || matches!(
                row["decision"]["reason"].as_str(),
                Some(
                    "size-below-step"
                        | "size-reduced-below-minimum"
                        | "size-out-of-range"
                        | "atr-not-ready"
                        | "invalid-stop-distance"
                )
            ) || (row["decision"]["blocked"] == "SPOT_LIMIT_RULES" && positions.is_empty());
        let mut risk_budget = if sizing {
            size.risk_budget(&equity).map_err(|_| Error::Integrity)?
        } else {
            None
        };
        let risk_cap = risk_budget
            .as_ref()
            .map(|_| rules.max_position_bps.unwrap_or(10000).to_string());
        let (planned_stop, planned_risk) = if buy {
            let price = decimal(&intent["price"])?;
            let distance = rules
                .distance(&price, self.entry_atr.as_ref())
                .map_err(|_| Error::Integrity)?;
            if let Some(gap) = distance {
                // 分钟投影仅接受合约乘数 1，入场计划不含费用和资金费。
                let q = decimal(&intent["quantity"])?;
                (
                    Some(
                        (price.as_big_decimal() - gap.as_big_decimal())
                            .normalized()
                            .to_plain_string(),
                    ),
                    Some(
                        (q.as_big_decimal() * gap.as_big_decimal())
                            .normalized()
                            .to_plain_string(),
                    ),
                )
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        let mut budget = if sizing {
            let requested = if risk_budget.is_some() {
                None
            } else {
                size.budget(&equity).map_err(|_| Error::Integrity)?
            };
            match requested {
                Some(n) => Some(n.as_big_decimal().normalized().to_plain_string()),
                None if intent["side"] == "BUY" => Some(
                    (decimal(&intent["quantity"])?.as_big_decimal()
                        * decimal(&intent["price"])?.as_big_decimal())
                    .normalized()
                    .to_plain_string(),
                ),
                _ => None,
            }
        } else {
            None
        };
        let below = row["decision"]["reason"] == "size-reduced-below-minimum";
        let out_of_range = row["decision"]["reason"] == "size-out-of-range";
        // 日内减仓也需要数量网格，但独立启用时不产生开仓规模记录。
        if let Some(grid) = grid
            && (rules.controls_size() || compare_precision)
            && (buy
                || below
                || out_of_range
                || (row["decision"]["blocked"] == "SPOT_LIMIT_RULES" && positions.is_empty()))
        {
            use onlyalpha_strategy::{
                callback::StrategyParameter,
                limits::{CloseOffsets, LimitBasis},
            };
            let price = if let Some(offsets) =
                CloseOffsets::from_params(definition.params()).map_err(|_| Error::Integrity)?
            {
                offsets
                    .price(
                        onlyalpha_domain::enums::OnlyOrderSide::Buy,
                        LimitBasis {
                            close: &close,
                            tick: grid.price_tick(),
                            rules: Some(grid),
                        },
                    )
                    .map_err(|_| Error::Integrity)?
            } else if let Some(StrategyParameter::Decimal(limit)) =
                definition.params().get("buy_limit")
            {
                limit.clone()
            } else {
                return Err(Error::Integrity);
            };
            let atr = rules
                .uses_atr()
                .then(|| decimal(&row["factors"]["atr"]))
                .transpose()?;
            let original = size
                .managed_size(
                    &equity,
                    &price,
                    grid.quantity_step(),
                    grid.multiplier(),
                    rules,
                    atr.as_ref(),
                )
                .map_err(|_| Error::Integrity)?;

            let original_budget = risk_budget
                .as_ref()
                .map(show)
                .or_else(|| size.dynamic_size().then(|| budget.clone()).flatten());
            let mut adjusted_budget = original_budget.clone();
            // 原计划超精度时回调直接维持。只有缩量后才超精度的，才计入实际降仓。
            let original_hold = onlyalpha_strategy::sizing::opening_hold_reason(&original);
            let quantity = if bps < 10000 && original_hold.is_none() {
                let plan = size
                    .adjusted_size(bps, &equity, &price, grid, rules, atr.as_ref())
                    .map_err(|_| Error::Integrity)?;
                ensure(
                    plan.minimum_reason.is_some() == below
                        && (plan.hold_reason() == Some("size-out-of-range")) == out_of_range
                        && plan.quantity <= original,
                )?;
                size_control["minimum_reason"] = json!(plan.minimum_reason);
                adjusted_budget = plan.budget.as_ref().map(show);
                if risk_budget.is_some() {
                    risk_budget = plan.budget;
                } else if size.dynamic_size() {
                    budget = adjusted_budget.clone();
                }
                plan.quantity
            } else {
                ensure(!below && (original_hold == Some("size-out-of-range")) == out_of_range)?;
                original.clone()
            };
            if buy {
                ensure(
                    price == decimal(&intent["price"])?
                        && quantity == decimal(&intent["quantity"])?,
                )?;
            }
            size_control["original_budget"] = json!(original_budget);
            size_control["adjusted_budget"] = json!(adjusted_budget);
            size_control["original_quantity"] = json!(show(&original));
            size_control["adjusted_quantity"] = json!(show(&quantity));
            size_control["reduced"] = json!(quantity < original);
            size_control["below_minimum"] = json!(below);
        }
        Ok(
            json!({"size_control":size_control,"drawdown_control":drawdown_control,"risk_progress":risk_progress,"entry_control":entry_control,"partial_exit":partial_exit,"equity":equity.to_string(),"close":close.to_string(),"position_quantity":quantity,
        "average_cost":cost.as_ref().map(ToString::to_string),"held_bars":self.holding.held,"reentry":reentry,"time_exit":time_exit,"peak_close":self.holding.peak.as_ref().map(ToString::to_string),
        "stop_loss":levels.stop.as_ref().map(show),"take_profit":levels.take.as_ref().map(show),
        "profit_lock":profit_lock,"trailing_stop":levels.trailing.as_ref().map(show),"breakeven_stop":levels.breakeven.as_ref().map(show),
        "effective_stop":levels.effective_stop().map(show),"entry_atr":self.entry_atr.as_ref().filter(|_|buy||cost.is_some()||row["open_orders"][0]["side"]=="BUY").map(show),
        "risk_budget":risk_budget.as_ref().map(show),"max_position_bps":risk_cap,"planned_stop":planned_stop,"planned_risk":planned_risk,
        "cooldown_remaining":self.remaining.to_string(),"target_notional":budget}),
        )
    }
}
fn minute(
    members: &[Member],
    bars: usize,
    range: Range<usize>,
    spot: bool,
    projection: Projection,
    trades: &BTreeMap<String, Value>,
    mut accept: impl FnMut(Signal) -> Result<()>,
) -> Result<()> {
    let envelope = fields(content(members, "causal_evidence")?, 5)?;
    let cause = fields(required(&envelope, "body")?, 3)?;
    // 原件已经独立复演。这里仅读取原冻结绑定，不能从待投影行反推别名。
    let original = record_fields(required(&cause, "input")?, 13).map_err(|_| Error::Integrity)?;
    let definition = original.get("definition").map(|s| parse(s)).transpose()?;
    let definition = definition
        .as_ref()
        .map(onlyalpha_strategy::definition::StrategyDefinition::from_record)
        .transpose()
        .map_err(|_| Error::Integrity)?;
    let management = definition
        .as_ref()
        .map(|d| onlyalpha_strategy::management::Management::parse(d.params()))
        .transpose()
        .map_err(|_| Error::Integrity)?
        .unwrap_or_default();
    let read_grid = || {
        let minute =
            record_fields(required(&original, "minute")?, 4).map_err(|_| Error::Integrity)?;
        let model = parse(required(&minute, "model")?)?;
        onlyalpha_domain::market_rules::OnlyStaticLimitRules::from_record(&model["limit_rules"])
            .map_err(|_| Error::Integrity)
    };
    let mut grid = (management.controls_size() || management.has_daily_reduction())
        .then(read_grid)
        .transpose()?;
    let mut history = HoldingTrace::default();
    let plan = definition
        .as_ref()
        .and_then(|d| match d.params().get("conditions") {
            Some(onlyalpha_strategy::callback::StrategyParameter::Conditions(c)) => Some(c),
            _ => None,
        });
    let frozen = parse(required(&original, "factors")?)?;
    let aliases = frozen.as_object().ok_or(Error::Integrity)?;
    ensure((1..=8).contains(&aliases.len()))?;
    let proof = record_fields(required(&cause, "evidence")?, 32).map_err(|_| Error::Integrity)?;
    let observations = parse(required(&proof, "observations")?)?;
    let result =
        record_fields(content(members, "economic_result")?, 64).map_err(|_| Error::Integrity)?;
    let orders = parse(required(&result, "orders")?)?;
    // 同一收盘最多一个意图，ADMIT 必须同刻。下方还要核对本次意图的身份及委托内容。
    let mut by_time = BTreeMap::new();
    for order in array(&orders)? {
        let snapshot = &order["snapshot"];
        let time = snapshot["created_at"]["unix_nanos"]
            .as_i64()
            .ok_or(Error::Integrity)?;
        ensure(by_time.insert(time, snapshot).is_none())?;
    }
    // 联合研究只按页取原始因子和成交。详细复盘须从起点推进确认、冷却和持仓。
    let detail = projection != Projection::Joint;
    let mut timelines = BTreeMap::new();
    if detail {
        let mut cycle = 0;
        for (at, order) in &by_time {
            timelines.insert(
                *at,
                lifecycle(order, array(&observations)?, bars, &mut cycle)?,
            );
        }
    }
    let first = if detail { 0 } else { range.start };
    let mut previous = None;
    let mut clock = onlyalpha_strategy::conditions::ConditionClock::default();
    crate::worker::minute::pages::range(array(&observations)?, bars, first..range.end)
        .map_err(|_| Error::Integrity)?
        .map(|item| -> Result<Signal> {
            let row = item.map_err(|_| Error::Integrity)?;
            let at = row["timestamp_ns"].as_i64().ok_or(Error::Integrity)?;
            let factors = if let Some(values) = row.get("factors") {
                ensure(
                    (plan.is_some() || aliases.len() >= 2 || aliases.contains_key("signal"))
                        && values.as_object().is_some_and(|v| v.len() == aliases.len()),
                )?;
                for alias in aliases.keys() {
                    let value = values.get(alias).ok_or(Error::MissingEvidence)?;
                    if !value.is_null() {
                        decimal(value)?;
                    }
                }
                values.clone()
            } else {
                // 只有定时策略直接记录单一收盘价。
                ensure(aliases.len() == 1 && aliases.contains_key("close"))?;
                json!({"close":text(&row["close"])?})
            };
            let mut signal = Signal::new(at, factors, &row["decision"])?;
            if detail && let Some(d) = &definition {
                // 对比时两侧都要能还原超精度的原计划，省略比例与显式 100% 不应产生假差异。
                // 未启用调仓的普通报告仍保持 size_control 为空。
                let compare_precision = projection == Projection::Comparison
                    && row["decision"]["reason"] == "size-out-of-range";
                if compare_precision && grid.is_none() {
                    grid = Some(read_grid()?);
                }
                signal.row["management"] =
                    history.observe(&row, d, management, spot, grid.as_ref(), compare_precision)?;
            }
            if detail && let Some(rules) = plan {
                let values = condition_values(&signal.row["factors"])?;
                let holding = !array(&row["account"]["positions"])?.is_empty();
                let evaluation = clock
                    .advance_for_entry(
                        rules,
                        &values,
                        previous.as_ref(),
                        holding,
                        true,
                        history.reentry.state(),
                    )
                    .map_err(|_| Error::Integrity)?;
                let mut evidence = evaluation.evidence.ok_or(Error::Integrity)?;
                previous = Some(values);
                let pending = !array(&row["open_orders"])?.is_empty();
                evidence["no_signal_reason"] = match signal.row["reason"].as_str() {
                    _ if signal.row["management"]["entry_control"]["blocked"] == true => {
                        json!("ENTRY_BLOCKED")
                    }
                    Some("risk-entry-cancel") => json!("RISK_ENTRY_CANCEL"),
                    Some("partial-below-minimum") => json!("PARTIAL_BELOW_MINIMUM"),
                    Some("daily-reduce-below-minimum") => json!("DAILY_REDUCE_BELOW_MINIMUM"),
                    Some("drawdown-below-minimum") => json!("DRAWDOWN_BELOW_MINIMUM"),
                    Some("partial-pending") => json!("PENDING_ORDER"),
                    Some("partial-exit-cancel") => json!("PARTIAL_EXIT_CANCEL"),
                    Some("cooldown") => json!("COOLDOWN"),
                    Some("reentry-recovery") => json!("REENTRY_RECOVERY"),
                    Some("reentry-pullback") => json!("REENTRY_PULLBACK"),
                    Some("condition-hold") if pending => json!("PENDING_ORDER"),
                    Some("condition-hold")
                        if evidence["exit"]["matched"].is_null()
                            || (!holding && evidence["entry"]["matched"].is_null()) =>
                    {
                        json!("INPUT_NOT_READY")
                    }
                    Some("atr-not-ready") => json!("ATR_NOT_READY"),
                    Some("invalid-stop-distance") => json!("INVALID_STOP_DISTANCE"),
                    Some("size-below-step") => json!("SIZE_BELOW_STEP"),
                    Some("size-reduced-below-minimum") => json!("SIZE_BELOW_MINIMUM"),
                    Some("size-out-of-range") => json!("SIZE_OUT_OF_RANGE"),
                    Some("condition-hold") if !holding && evidence["waiting_for_reset"] == true => {
                        json!("WAITING_FOR_RESET")
                    }
                    Some("condition-hold") if evaluation.confirming => json!("CONFIRMING"),
                    Some("condition-hold")
                        if evidence[if holding { "exit" } else { "entry" }]["matched"] == true =>
                    {
                        json!("WAITING_FOR_CHANGE")
                    }
                    Some("condition-hold") if holding => json!("EXIT_NOT_MATCHED"),
                    Some("condition-hold") => json!("ENTRY_NOT_MATCHED"),
                    _ => Value::Null,
                };
                signal.row["conditions"] = evidence;
            }
            let intent = row.get("intent").ok_or(Error::MissingEvidence)?;
            let order = by_time.remove(&at);
            if intent.is_null() {
                ensure(order.is_none())?;
                if !row["decision"]["blocked"].is_null() {
                    ensure(
                        spot && matches!(
                            row["decision"]["blocked"].as_str(),
                            Some("CALLBACK_OPEN_ORDER_CONFLICT" | "SPOT_LIMIT_RULES")
                        ),
                    )?;
                    signal.row["unfilled_reason"] = row["decision"]["blocked"].clone();
                }
                return Ok(signal);
            }
            if !row["decision"]["blocked"].is_null() {
                ensure(
                    order.is_none()
                        && (row["decision"]["blocked"] != "MEMORY_PERPETUAL_FUNDING_UNRESOLVED"
                            || intent["side"] == "BUY")
                        && matches!(
                            (spot, row["decision"]["blocked"].as_str()),
                            (_, Some("EXECUTION_RISK_DENIED"))
                                | (
                                    false,
                                    Some(
                                        "EXECUTION_MARKET_LIMIT_RULES"
                                            | "MEMORY_PERPETUAL_FUNDING_UNRESOLVED"
                                            | "EXECUTION_MARGIN_NOTIONAL_DOMAIN"
                                    )
                                )
                        ),
                )?;
                signal.action(&intent["side"], &json!("REJECTED"))?;
                decimal(&intent["quantity"])?;
                decimal(&intent["price"])?;
                signal.row["order_quantity"] = intent["quantity"].clone();
                signal.row["limit_price"] = intent["price"].clone();
                signal.row["unfilled_reason"] = row["decision"]["blocked"].clone();
                return Ok(signal);
            }
            let order = order.ok_or(Error::MissingEvidence)?;
            let (reason, recorded) = if spot {
                (&row["decision"]["identity"], &order["request_id"]["value"])
            } else {
                (
                    &row["decision"]["reason"],
                    &order["metadata"]["reason_code"],
                )
            };
            ensure(
                text(reason)? == text(recorded)?
                    && intent["reason"] == *reason
                    && intent["side"] == order["side"]
                    && decimal(&intent["quantity"])? == decimal(&order["quantity"]["value"])?
                    && decimal(&intent["price"])? == decimal(&order["price"]["value"])?,
            )?;
            signal.action(&intent["side"], &order["status"])?;
            if detail {
                let mut life = timelines.remove(&at).ok_or(Error::MissingEvidence)?;
                if intent["side"] == "SELL" {
                    life["exit_reason"] = row["decision"]["reason"].clone();
                }
                signal.row["lifecycle"] = life;
            }
            signal.row["order_quantity"] = intent["quantity"].clone();
            signal.row["limit_price"] = intent["price"].clone();
            let id = &order["order_id"]["value"];
            if order["status"] == "FILLED" {
                signal.fill(id, &order["last_trade_id"]["value"], &intent["quantity"])?;
            } else {
                ensure(order.get("last_trade_id") == Some(&Value::Null))?;
                signal.row["order_id"] = json!(text(id)?);
            }
            if detail
                && (management.reentry.enabled()
                    || management.controls_size()
                    || management.has_daily_reduction())
                && intent["side"] == "SELL"
            {
                history.bind_sale(at, &signal.row, order, trades)?;
                if let Some(pending) = &history.pending_drawdown {
                    let target =
                        onlyalpha_domain::numeric::only_subtract(&pending.before, &pending.sell)
                            .map_err(|_| Error::Integrity)?;
                    ensure(
                        history.guard.exit_ns.is_none()
                            && history.guard.selected() == Some(pending.stage)
                            && history
                                .guard
                                .step(pending.stage)
                                .and_then(|s| s.target.as_ref())
                                == Some(&target),
                    )?;
                }
            }
            Ok(signal)
        })
        .enumerate()
        .try_for_each(|(i, item)| {
            let signal = item?;
            if first + i >= range.start {
                accept(signal)?
            }
            Ok(())
        })
}

fn next_open(
    raw: &str,
    bars: usize,
    range: Range<usize>,
    mut accept: impl FnMut(Signal) -> Result<()>,
) -> Result<()> {
    let facts = parse(raw)?;
    let mut axis = array(&facts)?
        .iter()
        .filter(|event| event["family"] != "EXECUTION");
    ensure(axis.next().is_some_and(|event| {
        event["family"] == "OPEN" && event["body"]["status"] == "NO_PENDING"
    }))?;
    for index in 0..range.end {
        let event = axis.next().ok_or(Error::MissingEvidence)?;
        let next = axis.next().ok_or(Error::MissingEvidence)?;
        let bar = &event["body"];
        let last = index + 1 == bars;
        ensure(
            event["family"] == "BAR"
                && bar["source_sequence"] == index + 1
                && next["family"] == if last { "END" } else { "OPEN" },
        )?;
        if index >= range.start {
            accept(next_open_signal(bar, &next["body"], last)?)?;
        }
    }
    Ok(())
}

fn next_open_signal(bar: &Value, outcome: &Value, last: bool) -> Result<Signal> {
    let raw = &bar["raw_signal"];
    let input = &raw["input"];
    let at = input["as_of"]["unix_nanos"]
        .as_i64()
        .ok_or(Error::Integrity)?;
    ensure(text(&bar["input_identity"])? == text(&input["identity"])?)?;
    let mut factors = json!({});
    for alias in ["fast", "slow"] {
        let factor = &raw["factors"][alias];
        factors[alias] = if factor["missing"] == "warmup" && factor.get("value").is_none() {
            Value::Null
        } else {
            ensure(factor.get("missing").is_none())?;
            json!(text(&factor["value"])?)
        };
    }
    let mut row = Signal::new(at, factors, &raw["decision"])?;
    let policy = &bar["policy"];
    match text(&policy["status"])? {
        "HOLD" | "AT_TARGET" => {
            ensure(if last {
                outcome.get("signal") == Some(&Value::Null)
            } else {
                outcome["status"] == "NO_PENDING"
            })?;
        }
        "PENDING" => {
            let pending = &policy["signal"];
            let signal_time = at.to_string();
            ensure(
                pending["signal_input"] == input["identity"]
                    && pending["source_sequence"] == bar["source_sequence"]
                    && text(&pending["signal_time"])? == signal_time
                    && text(&pending["decision_identity"])? == text(&input["decision_identity"])?,
            )?;
            // 最后一根没有下一开盘，END 留存的是取消的信号，不生成虚拟订单。
            let result = if last { &outcome["signal"] } else { outcome };
            ensure(result["signal"] == *pending)?;
            row.action(&pending["side"], &result["status"])?;
            decimal(&pending["quantity"]["value"])?;
            row.row["order_quantity"] = pending["quantity"]["value"].clone();
            match (last, text(&result["status"])?) {
                (false, "FILLED") => row.fill(
                    &result["order"],
                    &result["trade"],
                    &pending["quantity"]["value"],
                )?,
                (false, "REJECTED") => {
                    row.row["unfilled_reason"] = json!(text(&result["reason"])?);
                }
                (true, "CANCELLED") if result["reason"] == "INPUT_EXHAUSTED" => {}
                _ => return Err(Error::Mismatch),
            }
        }
        _ => return Err(Error::Integrity),
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::execution_history::EconomicPages;
    use onlyalpha_json::compact_text;

    fn member(key: &str, value: &Value) -> Member {
        Member {
            key: key.into(),
            descriptor: String::new(),
            content: compact_text(value),
        }
    }

    fn precision_fixture() -> (
        onlyalpha_strategy::definition::StrategyDefinition,
        onlyalpha_domain::market_rules::OnlyStaticLimitRules,
    ) {
        use onlyalpha_domain::market_rules::{OnlyStaticLimitRules, OnlyStaticLimitRulesInput};
        use onlyalpha_strategy::{
            callback::{
                StrategyParameter::{Decimal, Integer},
                StrategySchedule,
            },
            definition::{StrategyDefinition, StrategyInputBinding},
        };
        // 受控限价和步长，仅供模拟分钟时钟下的复盘用例。
        let n = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let original = "999999999999999999999999999";
        let definition = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "1".repeat(64),
            BTreeMap::new(),
            [
                ("target_quantity".into(), Decimal(n(original))),
                ("buy_limit".into(), Decimal(n("100"))),
                ("sell_limit".into(), Decimal(n("100"))),
                ("loss_size_after".into(), Integer(1)),
                ("loss_size_bps".into(), Integer(5100)),
            ]
            .into(),
            StrategyInputBinding {
                universe_sha256: "2".repeat(64),
                bar_semantic_sha256: "3".repeat(64),
                calendar_version: "4".repeat(64),
                visibility_policy_sha256: "5".repeat(64),
            },
        )
        .unwrap();
        let grid = OnlyStaticLimitRules::new(OnlyStaticLimitRulesInput {
            instrument_id: "A.X".parse().unwrap(),
            binding: "6".repeat(64),
            policy: "7".repeat(64),
            tradable: true,
            effective_from: "2025-01-01T00:00:00Z".parse().unwrap(),
            effective_to: None,
            price_tick: n("0.01"),
            quantity_step: n("0.01"),
            minimum_price: None,
            maximum_price: None,
            minimum_quantity: None,
            maximum_quantity: None,
            minimum_notional: None,
            maximum_notional: None,
            multiplier: n("1"),
        })
        .unwrap();
        (definition, grid)
    }

    #[test]
    fn original_precision_comparison_matches_an_omitted_or_full_ratio() {
        let (definition, grid) = precision_fixture();
        let project_size = |full: bool, projection| {
            let mut frozen = definition.to_record();
            frozen["params"] = json!({"target_quantity":{"notional":"9999999999999999999999999999"},
                "buy_limit":{"decimal":"2"},"sell_limit":{"decimal":"2"}});
            if full {
                frozen["params"]["signal_size_bps"] = json!({"integer":10000});
            }
            let row = json!({"timestamp_ns":1_767_225_600_000_000_000_i64,"close":"2",
                "account":{"total_equity":"100","positions":[]},"intent":null,
                "decision":{"reason":"size-out-of-range","target_quantity":null}});
            let observations = EconomicPages::encode([row]);
            let cause = json!({"contract":"ONLYALPHA_MINUTE_CAUSAL_V2",
                "input":{"definition":frozen,"factors":{"close":{}},
                    "minute":{"model":{"limit_rules":grid.to_record()}}},
                "evidence":{"observations":observations["pages"]}});
            let members = [
                member(
                    "causal_evidence",
                    &json!({"body":cause,"v":1,"a":2,"b":3,"c":4}),
                ),
                member("economic_result", &json!({"orders":[],"trades":[]})),
            ];
            let mut size = None;
            minute(
                &members,
                1,
                0..1,
                true,
                projection,
                &BTreeMap::new(),
                |signal| {
                    size = Some(signal.row["management"]["size_control"].clone());
                    Ok(())
                },
            )
            .unwrap();
            size.unwrap()
        };
        assert!(project_size(false, Projection::Detail).is_null());
        for full in [false, true] {
            let size = project_size(full, Projection::Comparison);
            assert_eq!(size["adjusted_quantity"], "4999999999999999999999999999.5");
            assert_eq!(size["original_quantity"], size["adjusted_quantity"]);
            assert_eq!(size["reduced"], false);
        }
    }

    #[test]
    fn drawdown_reduction_requires_the_original_fill_at_the_visible_close() {
        // 受控时钟与整单模型。仓位变化相同，成交原件或时间不符时仍须拒绝。
        let signal = json!({"management":{"position_quantity":"10"},
            "order_quantity":"4","reason":"drawdown-reduce"});
        let order = json!({"order_id":{"value":"o"},"request_id":{"value":"r"},
            "status":"FILLED","last_trade_id":{"value":"t"}});
        let fill =
            json!({"order_id":"o","trade_id":"t","side":"SELL","quantity":"4","applied_ns":"3"});
        let trades = BTreeMap::from([("o".to_owned(), fill)]);
        let bind = |o: &Value, t: &BTreeMap<String, Value>| {
            let mut history = HoldingTrace::default();
            history.bind_sale(1, &signal, o, t).map(|_| history)
        };
        let mut history = bind(&order, &trades).unwrap();
        history
            .observe_reduction(2, "10", &[json!({"request_id":"r"})])
            .unwrap();
        assert!(history.drawdown_fills[0].is_none());
        history.observe_reduction(3, "6", &[]).unwrap();
        assert_eq!(
            history.drawdown_fills[..2],
            [Some((3, "4".parse().unwrap())), None]
        );
        assert!(history.bind_sale(1, &signal, &order, &trades).is_err());
        // 同一轮第二档由另一张受理单成交。首档证据保持不变，倒退或重复归因都拒绝。
        let second = json!({"management":{"position_quantity":"6"},
            "order_quantity":"2","reason":"drawdown-reduce-2"});
        let order2 = json!({"order_id":{"value":"o2"},"request_id":{"value":"r2"},
            "status":"FILLED","last_trade_id":{"value":"t2"}});
        let trades2 = BTreeMap::from([(
            "o2".to_owned(),
            json!({"order_id":"o2","trade_id":"t2","side":"SELL","quantity":"2","applied_ns":"4"}),
        )]);
        history.bind_sale(3, &second, &order2, &trades2).unwrap();
        history.observe_reduction(4, "4", &[]).unwrap();
        assert_eq!(
            history.drawdown_fills[..2],
            [
                Some((3, "4".parse().unwrap())),
                Some((4, "2".parse().unwrap()))
            ]
        );
        assert!(history.bind_sale(3, &second, &order2, &trades2).is_err());
        let mut jump = HoldingTrace::default();
        jump.bind_sale(3, &second, &order2, &trades2).unwrap();
        jump.observe_reduction(4, "4", &[]).unwrap();
        assert!(jump.drawdown_fills[0].is_none());
        assert!(jump.bind_sale(1, &signal, &order, &trades).is_err());
        assert!(bind(&order, &BTreeMap::new()).is_err());
        for (field, value) in [
            ("order_id", "other"),
            ("trade_id", "other"),
            ("side", "BUY"),
            ("quantity", "3"),
            ("applied_ns", "1"),
            ("applied_ns", "invalid"),
        ] {
            let mut bad = trades.clone();
            bad.get_mut("o").unwrap()[field] = json!(value);
            assert!(bind(&order, &bad).is_err(), "{field}");
        }
        for (at, held) in [(2, "6"), (4, "6"), (3, "5")] {
            assert!(
                bind(&order, &trades)
                    .unwrap()
                    .observe_reduction(at, held, &[])
                    .is_err()
            );
        }
        assert!(
            bind(&order, &trades)
                .unwrap()
                .observe_reduction(2, "10", &[json!({"request_id":"other"})])
                .is_err()
        );
        for status in ["CANCELLED", "EXPIRED", "FAILED"] {
            let mut unfilled = order.clone();
            unfilled["status"] = json!(status);
            unfilled["last_trade_id"] = Value::Null;
            assert!(bind(&unfilled, &trades).is_err());
            let mut history = bind(&unfilled, &BTreeMap::new()).unwrap();
            assert!(history.observe_reduction(3, "6", &[]).is_err());
            let mut history = bind(&unfilled, &BTreeMap::new()).unwrap();
            history.observe_reduction(3, "10", &[]).unwrap();
            assert!(
                history.drawdown_fills.iter().all(Option::is_none)
                    && history.pending_drawdown.is_none()
            );
        }
    }

    #[test]
    fn reduced_size_over_precision_keeps_both_quantities_without_an_order() {
        // 原计划可表达，缩量后多出两位小数，超出目标精度。
        let (definition, grid) = precision_fixture();
        let original = "999999999999999999999999999";
        let n = |s: &str| s.parse::<OnlyDecimal>().unwrap();
        let mut trace = HoldingTrace::default();
        let rules = onlyalpha_strategy::management::Management::parse(definition.params()).unwrap();
        let start = 1_767_225_600_000_000_000_i64;
        let minute = 60_000_000_000_i64;
        trace
            .entries
            .advance(rules, start, &n("100"), false, false)
            .unwrap();
        trace
            .entries
            .advance(rules, start + minute, &n("100"), true, false)
            .unwrap();
        let row = json!({"timestamp_ns":start + 2 * minute,"close":"100",
            "account":{"total_equity":"99","positions":[]},"intent":null,
            "decision":{"reason":"size-out-of-range"}});
        let management = trace
            .observe(&row, &definition, rules, true, Some(&grid), true)
            .unwrap();
        let size = &management["size_control"];
        assert_eq!(size["original_quantity"], original);
        assert_eq!(size["adjusted_quantity"], "509999999999999999999999999.49");
        assert_eq!(size["below_minimum"], false);
        assert!(
            Totals::default()
                .observe(&json!({"management":management}), "SIZE_REDUCED")
                .unwrap()
        );
    }

    // 受控分钟原件，模拟时钟每纳秒一个收盘。仅核对冷读投影，不模拟交易撮合。
    #[test]
    fn minute_reads_original_aliases_across_pages_and_preserves_expiry() {
        let observations = EconomicPages::encode((1..=129).map(|i| {
            let mut row = json!({"timestamp_ns":i,"close":"20","factors":{"fast":"19","slow":null},
                "decision":{"reason":"均线缺值","target_quantity":null,"identity":"hold"},"intent":null});
            if i == 127 {
                row["factors"]["slow"]=json!("20");
                row["decision"]=json!({"reason":"快线低于慢线","target_quantity":"0","identity":"wait","blocked":"CALLBACK_OPEN_ORDER_CONFLICT"});
            }
            if i == 129 {
                row["factors"]["slow"] = json!("18");
                row["decision"] = json!({"reason":"快线高于慢线","target_quantity":"1","identity":"a"});
                row["intent"] = json!({"side":"BUY","reason":"a","quantity":"1","price":"18"});
            }
            row
        }));
        let cause = json!({"contract":"ONLYALPHA_MINUTE_CAUSAL_V2","input":{"factors":{"fast":{},"slow":{}}},"evidence":{"observations":observations["pages"]}});
        let envelope = json!({"body":cause,"v":1,"a":2,"b":3,"c":4});
        let mut order = json!({"created_at":{"unix_nanos":129},"submitted_at":{"unix_nanos":129},"accepted_at":{"unix_nanos":129},"updated_at":{"unix_nanos":130},"request_id":{"value":"a"},"order_id":{"value":"o"},
            "status":"EXPIRED","last_trade_id":null,"side":"BUY","quantity":{"value":"1.000"},"price":{"value":"18.00"}});
        let curve = json!({"rows":EconomicPages::encode((1..=129).map(|i| json!({
            "timestamp_ns":i,"nav":"10","high_water_mark":"10","drawdown":"0","account_sequence":i,"execution_prefix":i
        })))});
        let stats = json!({"profile":MINUTE_SPOT_PROFILE,"bar_count":"129","trade_count":"0"});
        let read = |order: &Value| {
            rows(
                &[
                    member("causal_evidence", &envelope),
                    member(
                        "economic_result",
                        &json!({"orders":[{"snapshot":order}],"trades":[]}),
                    ),
                    member("close_curve", &curve),
                ],
                &stats,
                126..129,
                Projection::Detail,
            )
        };
        let page = read(&order).unwrap();
        assert_eq!(page[0]["factors"], json!({"fast":"19","slow":"20"}));
        assert_eq!(page[1]["factors"], json!({"fast":"19","slow":null}));
        assert_eq!(page[0]["unfilled_reason"], "CALLBACK_OPEN_ORDER_CONFLICT");
        assert_eq!(
            page[2],
            json!({"timestamp_ns":"129","conditions":null,"management":null,"factors":{"fast":"19","slow":"18"},
            "lifecycle":{"submitted_ns":"129","accepted_ns":"129","first_eligible_close_ns":null,"terminal_ns":"130","waiting_bars":"0","cancel_requested_ns":null,"cycle":null,"exit_reason":null,"terminal_reason":"EXPIRED"},
            "reason":"快线高于慢线","target_quantity":"1","action":"BUY","order_status":"EXPIRED","order_id":"o","trades":[],"unfilled_reason":"LIMIT_EXPIRED","limit_price":"18","order_quantity":"1","wait_ns":null})
        );
        let members = [
            member("causal_evidence", &envelope),
            member(
                "economic_result",
                &json!({"orders":[{"snapshot":order}],"trades":[]}),
            ),
            member("close_curve", &curve),
        ];
        let joint = rows(&members, &stats, 126..129, Projection::Joint).unwrap();
        let mut expected = page.clone();
        expected[2]["lifecycle"] = Value::Null;
        assert_eq!(joint, expected);
        let manager = crate::memory::MemoryManager::new(1).unwrap();
        let budget = manager
            .try_reserve(crate::memory::MemoryCharge::default())
            .unwrap();
        assert!(matches!(
            report(budget, &members, &stats, "UNFILLED", 0, 1),
            Err(Error::BudgetExceeded)
        ));
        let first = report(
            crate::publication::test_projection(),
            &members,
            &stats,
            "UNFILLED",
            0,
            1,
        )
        .unwrap();
        let second = report(
            crate::publication::test_projection(),
            &members,
            &stats,
            "UNFILLED",
            1,
            1,
        )
        .unwrap();
        assert_eq!(first["total"], "2");
        assert_eq!(first["items"][0], page[0]);
        assert_eq!(second["items"][0], page[2]);
        assert_eq!(second["summary"], first["summary"]);
        assert_eq!(
            second["summary"],
            json!({"bar_count":"129","trigger_count":"2","order_count":"1",
            "filled_count":"0","open_count":"0","close_count":"0","expired_count":"1",
            "fill_rate":"0","expiry_rate":"1","no_order_count":"127",
            "unfilled_reasons":{"CALLBACK_OPEN_ORDER_CONFLICT":"1","LIMIT_EXPIRED":"1"}})
        );
        let none = report(
            crate::publication::test_projection(),
            &members,
            &stats,
            "CLOSE",
            0,
            1,
        )
        .unwrap();
        assert_eq!(none["total"], "0");
        assert_eq!(none["items"], json!([]));
        assert_eq!(none["summary"], first["summary"]);
        order["request_id"]["value"] = json!("other");
        assert!(read(&order).is_err());
        order["request_id"]["value"] = json!("a");
        order["created_at"]["unix_nanos"] = json!(128);
        assert!(read(&order).is_err());
    }

    #[test]
    fn cancellation_is_bound_to_the_original_request_and_bar() {
        let observations = EconomicPages::encode([
            json!({"timestamp_ns":1}),
            json!({"timestamp_ns":60_000_000_001_i64,"decision":{"reason":"pending-timeout"},"open_orders":[{"request_id":"A"}]}),
        ]);
        let pages = array(&observations["pages"]).unwrap();
        let mut order = json!({"side":"BUY","request_id":{"value":"A"},"status":"CANCELLED",
            "created_at":{"unix_nanos":1},"submitted_at":{"unix_nanos":1},"accepted_at":{"unix_nanos":60_000_000_001_i64},"updated_at":{"unix_nanos":120_000_000_001_i64},
            "cancel_requested_at":{"unix_nanos":60_000_000_001_i64}});
        let mut cycle = 0;
        let life = lifecycle(&order, pages, 2, &mut cycle).unwrap();
        assert_eq!(life["waiting_bars"], "1");
        assert_eq!(life["terminal_reason"], "pending-timeout");
        assert_eq!(life["submitted_ns"], "1");
        assert_eq!(life["accepted_ns"], "60000000001");
        assert_eq!(life["terminal_ns"], "120000000001");
        order["submitted_at"]["unix_nanos"] = json!(60_000_000_002_i64);
        assert!(lifecycle(&order, pages, 2, &mut cycle).is_err());
        order["submitted_at"]["unix_nanos"] = json!(1);
        assert_eq!(cycle, 0);
        order["request_id"]["value"] = json!("B");
        assert!(lifecycle(&order, pages, 2, &mut cycle).is_err());
        order["request_id"]["value"] = json!("A");
        order["cancel_requested_at"] = Value::Null;
        assert!(lifecycle(&order, pages, 2, &mut cycle).is_err());
    }

    #[test]
    fn rejected_exit_keeps_its_decision_reason_without_an_order() {
        let row = json!({"order_id":null,"action":null,"order_status":null,"reason":"stop-loss","unfilled_reason":"SPOT_LIMIT_RULES"});
        let mut totals = Totals::default();
        assert!(totals.observe(&row, "STOP_LOSS").unwrap());
        let mut blocked = row;
        blocked["target_quantity"] = json!("0");
        assert!(!totals.observe(&blocked, "SIGNAL_EXIT").unwrap());
        blocked["reason"] = json!("exit");
        assert!(totals.observe(&blocked, "SIGNAL_EXIT").unwrap());
        blocked["unfilled_reason"] = json!("NO_ORDER");
        assert!(!totals.observe(&blocked, "SIGNAL_EXIT").unwrap());
        assert_eq!(totals.summary().unwrap()["order_count"], "0");
    }
    #[test]
    fn empty_rates_and_order_denominator_distinguish_no_signal_and_rejections() {
        let mut totals = Totals::default();
        assert!(totals.summary().unwrap()["fill_rate"].is_null());
        for status in ["FILLED", "UNKNOWN"] {
            assert!(explain(&mut json!({"order_status":status,"trades":[]})).is_err());
        }
        for (status, reason) in [
            ("REJECTED", "INSUFFICIENT_FUNDS"),
            ("CANCELLED", "INPUT_EXHAUSTED"),
        ] {
            let mut row = json!({"order_status":status,"order_id":null,"action":"BUY","unfilled_reason":reason,"trades":[]});
            explain(&mut row).unwrap();
            assert_eq!(row["unfilled_reason"], reason);
            assert!(totals.observe(&row, "UNFILLED").unwrap());
        }
        assert!(totals.summary().unwrap()["expiry_rate"].is_null());
        for (side, filter) in [("BUY", "OPEN"), ("SELL", "CLOSE")] {
            assert!(
                totals
                    .observe(
                        &json!({"order_status":"FILLED","order_id":side,"action":side}),
                        filter
                    )
                    .unwrap()
            );
        }
        assert!(totals.observe(&json!({"order_status":"EXPIRED","order_id":"c","action":"BUY","unfilled_reason":"LIMIT_EXPIRED"}),"OPEN").unwrap());
        let result = totals.summary().unwrap();
        assert_eq!(result["fill_rate"], "0.666666666667");
        assert_eq!(result["expiry_rate"], "0.333333333333");
        assert_eq!(result["trigger_count"], "5");
        assert_eq!(result["open_count"], "1");
        assert_eq!(result["close_count"], "1");
    }

    #[test]
    fn perpetual_intent_with_no_target_still_requires_its_own_fill() {
        let observations = EconomicPages::encode([json!({"timestamp_ns":1,"close":"20",
            "decision":{"reason":"open","target_quantity":null},
            "intent":{"reason":"open","side":"BUY","quantity":"1","price":"21"}})]);
        let cause = json!({"input":{"factors":{"close":{}}},"contract":"ONLYALPHA_MINUTE_CAUSAL_V2","evidence":{"observations":observations["pages"]}});
        let order = json!({"created_at":{"unix_nanos":1},"submitted_at":{"unix_nanos":1},"accepted_at":{"unix_nanos":1},"updated_at":{"unix_nanos":60000000001_i64},"order_id":{"value":"o"},"side":"BUY","status":"FILLED",
            "quantity":{"value":"1.0"},"price":{"value":"21.00"},"metadata":{"reason_code":"open"},"last_trade_id":{"value":"t"}});
        let members = [
            member(
                "causal_evidence",
                &json!({"body":cause,"v":1,"a":2,"b":3,"c":4}),
            ),
            member("economic_result", &json!({"orders":[{"snapshot":order}]})),
        ];
        let read = || {
            let mut out = None;
            minute(
                &members,
                1,
                0..1,
                false,
                Projection::Detail,
                &BTreeMap::new(),
                |s| {
                    out = Some(s);
                    Ok(())
                },
            )
            .unwrap();
            out.unwrap()
        };
        assert!(read().finish().is_err());
        let mut fill = json!({"order_id":"o","trade_id":"wrong","side":"BUY","quantity":"1.000","applied_ns":"60000000001"});
        assert!(read().attach(fill.clone()).is_err());
        fill["trade_id"] = json!("t");
        let mut signal = read();
        signal.attach(fill.clone()).unwrap();
        assert_eq!(
            signal.finish().unwrap(),
            json!({"timestamp_ns":"1","conditions":null,"management":null,"factors":{"close":"20"},
            "reason":"open","target_quantity":null,"action":"BUY","order_id":"o","order_status":"FILLED","trades":[fill],"limit_price":"21","order_quantity":"1","wait_ns":"60000000000",
                "lifecycle":{"submitted_ns":"1","accepted_ns":"1","first_eligible_close_ns":"60000000001","terminal_ns":"60000000001",
                "cancel_requested_ns":null,"waiting_bars":"1","cycle":"1","terminal_reason":"FILLED","exit_reason":null}})
        );
    }

    #[test]
    fn next_open_follows_the_exact_pending_signal_even_beyond_the_page() {
        let pending = json!({"signal_input":"bar","source_sequence":1,"decision_identity":"a","signal_time":"10",
            "quantity":{"value":"1"},"side":"BUY"});
        let bar = json!({"input_identity":"bar","source_sequence":1,"raw_signal":{
            "input":{"identity":"bar","decision_identity":"a","as_of":{"unix_nanos":10}},
            "decision":{"reason":"buy","target_quantity":"1"},"factors":{"fast":{"value":"11"},"slow":{"value":"10"}}},
            "policy":{"status":"PENDING","signal":pending}});
        let mut facts = json!([
            {"family":"OPEN","body":{"status":"NO_PENDING"}},{"family":"BAR","body":bar},
            {"family":"EXECUTION"},{"family":"OPEN","body":{"status":"FILLED","signal":pending,"order":"o","trade":"t"}}
        ]);
        let read = |facts: &Value| {
            let mut out = Vec::new();
            next_open(&compact_text(facts), 2, 0..1, |s| {
                out.push(s);
                Ok(())
            })
            .map(|_| out)
        };
        let mut row = read(&facts).unwrap().pop().unwrap();
        let trade =
            json!({"order_id":"o","trade_id":"t","quantity":"1","side":"BUY","applied_ns":"12"});
        row.attach(trade.clone()).unwrap();
        assert!(row.attach(trade).is_err());
        assert_eq!(row.finish().unwrap()["order_id"], "o");
        facts[3]["body"]["signal"]["decision_identity"] = json!("b");
        assert!(read(&facts).is_err());
        let mut rejected = json!({"status":"REJECTED","signal":pending});
        assert!(next_open_signal(&bar, &rejected, false).is_err());
        rejected["reason"] = json!("INSUFFICIENT_FUNDS");
        assert_eq!(
            next_open_signal(&bar, &rejected, false)
                .unwrap()
                .finish()
                .unwrap()["unfilled_reason"],
            "INSUFFICIENT_FUNDS"
        );
        let cancelled =
            json!({"signal":{"status":"CANCELLED","reason":"INPUT_EXHAUSTED","signal":pending}});
        for (result, last, status) in [
            (&rejected, false, "REJECTED"),
            (&cancelled, true, "CANCELLED"),
        ] {
            let row = next_open_signal(&bar, result, last)
                .unwrap()
                .finish()
                .unwrap();
            assert_eq!(row["action"], "BUY");
            assert_eq!(row["order_status"], status);
            assert_eq!(row["order_id"], Value::Null);
            assert_eq!(row["trades"], json!([]));
        }
        assert!(next_open_signal(&bar, &rejected, true).is_err());
    }
}
