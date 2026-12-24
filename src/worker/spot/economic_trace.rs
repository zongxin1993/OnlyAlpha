//! 只从原请求已复核的正文提取可跨 Run 对照的数值。实际身份仍由 Runtime 和父端核验。
//! 局部编号按首次出现从 1 开始，账户点从 0 开始。时间均为 UTC 纳秒整数。
//! 轨迹 v1 使用紧凑 JSON 数组，缺值为 null，字符串中的小数按下述最少位数补零。
//! 正文为 `[1, 参数摘要, 计数, 有序事件, 终态]`。参数摘要与正文均按原字节取 SHA-256。
//! 计数依次为开盘、意图、拒绝、订单、成交、估值、执行、账户、收盘、末尾取消。
//! 同一开盘或收盘先记录其执行和账户事件，再记录 OPEN 或 BAR，最后记录 END。
//!
//! 参数首项为各柱原件摘要按顺序组成的数组的摘要。随后是起止时刻、标的、日历、
//! 币种、价格精度、数量精度、币种精度、初始现金、策略执行方式、目标量、买卖乘数、
//! 券商费用、市场费率、参考价规则、规则指纹、市场工件摘要、执行配置版本、账户检查点
//! 版本、准入限制、快慢线首次有效柱号。策略与实际定义的绑定仍由原请求单独核验。
//!
//! - ACCOUNT 依次记录来源、时刻、权益点、余额明细、外部现金流。权益点为账户序号、
//!   执行前缀、权益、最高权益、回撤。余额明细沿用 `account_event` 中的定序字段。
//! - EXECUTION 依次记录执行前缀、时刻、操作、订单号、成交号、估值号、操作明细。
//!   ADMIT 明细为方向、数量、预留本金、预留费、总预留。FILL 明细为数量、成交价、
//!   本金、手续费、返费、估值价。VALUATION 明细为收盘估值价，其他操作为 null。
//! - OPEN 依次记录柱号、时刻、开盘价、处理结果、意图柱号、订单号、成交号、模拟价、拒因。
//! - BAR 依次记录柱号、时刻、快慢线、目标量、决策理由、处理结果、意图方向和数量、
//!   持仓量和均价、可用现金和权益、收盘估值号、权益点。每对数值各占一个数组。
//! - END 依次记录持仓处理、待执行意图柱号、取消状态、取消原因。终态另列运行状态、
//!   对账状态、账户、仓位与表现摘要，字段顺序见 `finish`。
use crate::{runtime_generation::Error, storage::sha256_hex};
use onlyalpha_domain::numeric::OnlyDecimal;
use onlyalpha_json::{Value, compact_bytes, json};
use onlyalpha_runtime::trading::backtest::CompletedCallbackBacktest;
use std::collections::BTreeSet;

fn text(field: &Value) -> Result<&str, Error> {
    field
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Corrupt)
}

fn rows(field: &Value) -> Result<&[Value], Error> {
    field.as_array().map(Vec::as_slice).ok_or(Error::Corrupt)
}

fn version_one(row: &Value, fields: usize) -> bool {
    row["schema_version"] == 1 && row.as_object().is_some_and(|o| o.len() == fields)
}

// OPEN 重复留存的准入、场所回执和经济证据必须对应刚核对过的同一笔整单。
fn filled_open(open: &Value, execution: &[Value]) -> Result<(), Error> {
    let [admit, _, accept, fill] = execution else {
        return Err(Error::Corrupt);
    };
    let [accepted, traded] = rows(&open["venue_facts"])? else {
        return Err(Error::Corrupt);
    };
    let admitted = &admit["input"]["payload"];
    let filled = &fill["input"]["payload"];
    let admission = &open["admission"];
    let estimate = &admission["native_fee_estimate"];
    let evidence = &open["economic_evidence"];
    let assessment = &evidence["native_fee_assessment"];
    if !version_one(open, 10)
        || accepted != &accept["input"]["broker_record"]
        || traded != &fill["input"]["broker_record"]
        || open["execution_price"] != admitted["market"]["reference_price"]
        || open["execution_price"]["value"] != filled["price"]
        || open["execution_price"]["precision"] != filled["price_precision"]
        || admission["accepted"] != true
        || admission["contract"] != admitted["fee_contract"]
        || admission["fee_budget"] != admitted["fee_budget"]
        || admission["notional"] != admitted["market"]["notional"]
        || admission["settlement_policy"] != filled["settlement"]["policy"]
        || estimate["assumptions"]
            != admitted["fee_contract"]["estimate"]["assumptions_fingerprint"]
        || estimate["reservation_charge"] != admitted["fee_budget"]
        || !version_one(evidence, 6)
        || evidence["settlement_policy"] != filled["settlement"]["policy"]
        || evidence["gross_notional"] != filled["settlement"]["gross_notional"]
        || evidence["charge_target"] != filled["fees"]["charge_target"]
        || evidence["rebate_target"] != filled["fees"]["rebate_target"]
        || assessment["binding"] != admission["native_fee_binding"]
        || assessment["binding"]["subject"]["order"] != filled["order"]
        || assessment["trade"] != filled["trade"]
        || assessment["time"] != fill["input"]["time"]
    {
        return Err(Error::Corrupt);
    }
    Ok(())
}

fn time(field: &Value) -> Result<i64, Error> {
    text(field)?.parse().map_err(|_| Error::Corrupt)
}

// 报价、数量、成交价、金额及比率、因子分别至少 2、5、6、8、12 位。
// 精确成本、盈亏和舍入差额可能超过币种精度，保留所有有效位。展开上界沿用
// Execution 的 exact 和 Account 的 analytical，避免在摘要中再次舍入。
fn fixed(field: &Value, minimum: usize) -> Result<String, Error> {
    let plain = text(field)?
        .parse::<OnlyDecimal>()
        .map_err(|_| Error::Corrupt)?
        .to_bounded_plain_string(1024, 512)
        .filter(|s| s.len() <= 1024)
        .ok_or(Error::Corrupt)?;
    let (whole, fraction) = plain.split_once('.').unwrap_or((&plain, ""));
    Ok(format!("{whole}.{fraction:0<minimum$}"))
}

fn money(field: &Value) -> Result<String, Error> {
    fixed(field, 8)
}

fn amounts(row: &Value, names: &[&str]) -> Result<Vec<String>, Error> {
    names.iter().map(|key| money(&row[*key])).collect()
}

fn point(record: &Value, index: usize, prefix: usize) -> Result<Value, Error> {
    if record["account_sequence"] != index || record["execution_prefix"] != prefix {
        return Err(Error::Corrupt);
    }
    Ok(json!([
        index,
        prefix,
        money(&record["nav"])?,
        money(&record["high_water_mark"])?,
        money(&record["drawdown"])?
    ]))
}

// 即使空仓没有估值事件，源日志仍按顺序绑定每根原柱和原开盘价。
fn market(steps: impl Iterator<Item = Value>, count: usize) -> Result<(Vec<Value>, String), Error> {
    let mut opens = Vec::new();
    let mut references = Vec::new();
    for (i, step) in steps.enumerate() {
        if step["sequence"] != i + 1 {
            return Err(Error::Corrupt);
        }
        let action = &step["action"];
        match text(&action["kind"])? {
            "OPEN" if opens.len() == references.len() && action["sequence"] == opens.len() + 1 => {
                opens.push(action.clone());
            }
            "BAR_REFERENCE"
                if opens.len() == references.len() + 1 && action["sequence"] == opens.len() =>
            {
                let digest = text(&action["content"])?;
                if !onlyalpha_wasm_host::is_valid_sha256_hex(digest) {
                    return Err(Error::Corrupt);
                }
                references.push(digest.to_owned());
            }
            "COMMAND" | "PUBLISHED" | "CLOCK" | "DRAIN" => {}
            _ => return Err(Error::Corrupt),
        }
    }
    if opens.is_empty() || opens.len() != references.len() || opens.len() != count {
        return Err(Error::Corrupt);
    }
    Ok((opens, sha256_hex(&compact_bytes(&json!(references)))))
}

fn parameters(
    binding: &Value,
    result: &Value,
    bars: &str,
    minima: [Option<usize>; 2],
) -> Result<String, Error> {
    let settings = &binding["policy_settings"];
    let policy = &settings["policy"];
    let scope = &result["scope"];
    let [instrument] = rows(&scope["instruments"])? else {
        return Err(Error::Corrupt);
    };
    let resolver = &binding["resolver"];
    let [broker, exchange] = rows(&resolver["fee_catalog"]["schedules"])? else {
        return Err(Error::Corrupt);
    };
    if binding["configuration"] != *scope
        || settings["execution"] != *scope
        || broker["namespace"] != "BROKER"
        || exchange["namespace"] != "MARKET"
        || policy["quantity"]["precision"] != instrument["quantity_precision"]
    {
        return Err(Error::Corrupt);
    }
    let input = json!([
        bars,
        time(&policy["start_ns"])?,
        time(&policy["end_ns"])?,
        text(&instrument["id"])?,
        text(&settings["calendar"]["calendar_id"]["value"])?,
        text(&scope["currency"]["code"])?,
        instrument["price_precision"]
            .as_u64()
            .ok_or(Error::Corrupt)?,
        instrument["quantity_precision"]
            .as_u64()
            .ok_or(Error::Corrupt)?,
        scope["currency"]["precision"]
            .as_u64()
            .ok_or(Error::Corrupt)?,
        money(&scope["initial_cash"])?,
        text(&policy["kind"])?,
        fixed(&policy["quantity"]["value"], 5)?,
        fixed(&policy["buy_multiplier"], 4)?,
        fixed(&policy["sell_multiplier"], 4)?,
        money(&broker["rules"][0]["terms"][0]["amount"])?,
        money(&exchange["rules"][0]["terms"][0]["amount"])?,
        text(&resolver["reference_policy"])?,
        text(&resolver["rules_fingerprint"])?,
        text(&resolver["market_artifact_sha256"])?,
        scope["schema_version"].as_u64().ok_or(Error::Corrupt)?,
        scope["account_checkpoint_version"]
            .as_u64()
            .ok_or(Error::Corrupt)?,
        text(&scope["admission_limits"]["kind"])?,
        minima
    ]);
    Ok(sha256_hex(&compact_bytes(&input)))
}

struct Trace<'a> {
    facts: &'a [Value],
    rules_snapshot: &'a Value,
    result: &'a Value,
    points: &'a [Value],
    accounts: &'a [Value],
    cursor: usize,
    prefix: usize,
    account: usize,
    orders: BTreeSet<&'a str>,
    trades: BTreeSet<&'a str>,
    valuations: BTreeSet<&'a str>,
    pending: Option<&'a Value>,
    intents: usize,
    rejected: usize,
    minima: [Option<usize>; 2],
    events: Vec<Value>,
}

impl<'a> Trace<'a> {
    fn next(&mut self, family: &str) -> Result<&'a Value, Error> {
        let row = self.facts.get(self.cursor).ok_or(Error::Corrupt)?;
        self.cursor += 1;
        if row["sequence"] != self.cursor || row["family"] != family {
            return Err(Error::Corrupt);
        }
        row.get("body").ok_or(Error::Corrupt)
    }

    fn execution(&mut self, op: &str, at: i64) -> Result<&'a Value, Error> {
        let event = self.next("EXECUTION")?;
        let original = &self.result["facts"][self.prefix];
        self.prefix += 1;
        let input = &event["input"];
        if !version_one(event, 4)
            || event["sequence"] != self.prefix
            || original["sequence"] != self.prefix
            || event["input"] != original["input"]
            || event["transaction"] != original["transaction"]
            || input["runtime_sequence"] != self.prefix
            || input["time"] != at
            || input["op"] != op
        {
            return Err(Error::Corrupt);
        }
        Ok(&input["payload"])
    }

    fn account_event(&mut self, source: &str, at: i64) -> Result<(), Error> {
        let i = self.account;
        let account = self.accounts.get(i).ok_or(Error::Corrupt)?;
        let equity = self.points.get(i).ok_or(Error::Corrupt)?;
        let state = &account["snapshot"];
        if account["sequence"] != i
            || account["account_sequence"] != i
            || state["sequence"] != i
            || account["source"] != source
            || account["time"] != at
            || account["source_time"] != at
            || money(&state["equity"])? != money(&equity["nav"])?
        {
            return Err(Error::Corrupt);
        }
        let balances = amounts(
            state,
            &[
                "cash",
                "reserved",
                "trade_available",
                "withdrawable",
                "unsettled",
                "market_value",
                "equity",
                "realized_pnl",
                "unrealized_pnl",
                "fees",
                "realized_rounding_adjustment",
            ],
        )?;
        self.events.push(json!([
            "ACCOUNT",
            source,
            at,
            point(equity, i, self.prefix)?,
            balances,
            money(&account["external_cash_flow"])?
        ]));
        self.account += 1;
        Ok(())
    }

    // 一次整单按实际 ADMIT、SUBMISSION、ACCEPT、FILL 顺序核对。局部号从 1 开始。
    fn fill(&mut self, at: i64, signal: &Value) -> Result<(&'a str, &'a str), Error> {
        let admitted = self.execution("ADMIT", at)?;
        let order = text(&admitted["order"])?;
        let request = &admitted["request"];
        let side = text(&request["side"])?;
        let quantity = fixed(&request["quantity"]["value"], 5)?;
        let funding = &admitted["fee_contract"]["funding"];
        if !self.orders.insert(order)
            || request["metadata"]["signal"] != signal["decision_identity"]
            || signal["side"] != side
            || fixed(&signal["quantity"]["value"], 5)? != quantity
            || funding["order_id"]["value"] != order
        {
            return Err(Error::Corrupt);
        }
        let number = self.orders.len();
        self.events.push(json!([
            "EXECUTION",
            self.prefix,
            at,
            "ADMIT",
            number,
            null,
            null,
            [
                side,
                quantity,
                money(&funding["principal_reservation"]["amount"])?,
                money(&funding["fee_reservation"]["amount"])?,
                money(&funding["total_reservation"]["amount"])?
            ]
        ]));
        if side == "BUY" {
            self.account_event("RESERVE", at)?;
            self.account_event("STAGE", at)?;
        }
        for op in ["SUBMISSION", "ACCEPT"] {
            let payload = self.execution(op, at)?;
            if payload["order"] != order
                || (op == "SUBMISSION" && payload["outcome"] != "DISPATCHED")
            {
                return Err(Error::Corrupt);
            }
            self.events.push(json!([
                "EXECUTION",
                self.prefix,
                at,
                op,
                number,
                null,
                null,
                null
            ]));
        }
        if side == "BUY" {
            self.account_event("STAGE", at)?;
        }
        let fill = self.execution("FILL", at)?;
        let trade = text(&fill["trade"])?;
        let mark = &fill["valuation"];
        let actual = &self.result["orders"][number - 1]["snapshot"];
        if !self.trades.insert(trade)
            || !self.valuations.insert(text(&mark["source_ref"])?)
            || mark["as_of_sequence"] != self.prefix
            || fill["order"] != order
            || fill["fees"]["order"] != order
            || fill["fees"]["trade"] != trade
            || fill["settlement"]["order"] != order
            || fill["settlement"]["trade"] != trade
            || actual["order_id"]["value"] != order
            || actual["last_trade_id"]["value"] != trade
            || actual["status"] != "FILLED"
            || actual["side"] != side
            || self.result["trades"][number - 1] != self.result["facts"][self.prefix - 1]
        {
            return Err(Error::Corrupt);
        }
        self.events.push(json!([
            "EXECUTION",
            self.prefix,
            at,
            "FILL",
            number,
            self.trades.len(),
            self.valuations.len(),
            [
                fixed(&fill["quantity"], 5)?,
                fixed(&fill["price"], 6)?,
                money(&fill["settlement"]["gross_notional"]["amount"])?,
                money(&fill["fees"]["charge_target"])?,
                money(&fill["fees"]["rebate_target"])?,
                fixed(&mark["mark"], 2)?
            ]
        ]));
        self.account_event("TRADE", at)?;
        Ok((order, trade))
    }

    fn open(&mut self, bar: usize, source: &Value, at: i64) -> Result<(), Error> {
        if source["bar_start"] != at {
            return Err(Error::Corrupt);
        }
        let pending = self.pending.take();
        let start = self.prefix;
        let filled = if self
            .facts
            .get(self.cursor)
            .is_some_and(|f| f["family"] == "EXECUTION")
        {
            Some(self.fill(at, pending.ok_or(Error::Corrupt)?)?)
        } else {
            None
        };
        let open = self.next("OPEN")?;
        let status = text(&open["status"])?;
        let (reason, price) = match (status, pending, filled) {
            ("NO_PENDING", None, None) if open.as_object().is_some_and(|o| o.len() == 1) => {
                (None, None)
            }
            ("REJECTED", Some(_), None) if version_one(open, 7) => {
                self.rejected += 1;
                (
                    Some(text(&open["reason"])?),
                    Some(fixed(&open["execution_price"]["value"], 6)?),
                )
            }
            ("FILLED", Some(_), Some((order, trade)))
                if open["order"] == order && open["trade"] == trade =>
            {
                filled_open(
                    open,
                    rows(&self.result["facts"])?
                        .get(start..self.prefix)
                        .ok_or(Error::Corrupt)?,
                )?;
                (None, Some(fixed(&open["execution_price"]["value"], 6)?))
            }
            _ => return Err(Error::Corrupt),
        };
        if let Some(signal) = pending {
            let opening = &open["opening"];
            let admission = &open["admission"];
            let market = &admission["market_provenance"];
            let accepted = admission["accepted"].as_bool().ok_or(Error::Corrupt)?;
            if !version_one(admission, if accepted { 9 } else { 4 })
                || !version_one(market, 11)
                || market["kind"] != "MODEL_RULE_DECISION"
                || market["reference_policy"] != "MODEL_NEXT_OPEN"
                || market["venue_acceptance_proven"] != false
                || !self.rules_snapshot.is_object()
                || market["rules_snapshot"] != *self.rules_snapshot
                || (accepted && !admission["reason"].is_null())
                || market["verdict"]
                    != if accepted {
                        "MODEL_ACCEPT"
                    } else {
                        "MODEL_REJECT"
                    }
                || market["reference_price"] != open["execution_price"]
                || market["time"] != at
                || market["reason"] != admission["reason"]
                || (!accepted && admission["reason"] != open["reason"])
                || !version_one(opening, 9)
                || open["signal"] != *signal
                || opening["sequence"] != bar
                || opening["time"]["unix_nanos"] != at
                || opening["open"] != source["open"]
                || opening["instrument_id"] != source["instrument"]
            {
                return Err(Error::Corrupt);
            }
        }
        self.events.push(json!([
            "OPEN",
            bar,
            at,
            fixed(&source["open"]["value"], 2)?,
            status,
            pending.map(|_| bar - 1),
            filled.map(|_| self.orders.len()),
            filled.map(|_| self.trades.len()),
            price,
            reason
        ]));
        Ok(())
    }

    fn close(&mut self, bar: usize, curve: &Value, at: i64) -> Result<(), Error> {
        let valuation = if self
            .facts
            .get(self.cursor)
            .is_some_and(|f| f["family"] == "EXECUTION")
        {
            Some(self.execution("VALUATION", at)?)
        } else {
            None
        };
        let close = self.next("BAR")?;
        let identity = text(&close["input_identity"])?;
        let raw = &close["raw_signal"];
        let input = &raw["input"];
        if close["source_sequence"] != bar
            || input["identity"] != identity
            || input["as_of"]["unix_nanos"] != at
            || input["visible_until"]["unix_nanos"] != at
        {
            return Err(Error::Corrupt);
        }
        let position = match (valuation, input.get("position")) {
            (None, Some(Value::Null)) => Value::Null,
            (Some(value), Some(position)) => {
                let [mark] = rows(&value["marks"])? else {
                    return Err(Error::Corrupt);
                };
                if value["valuation"] != format!("VALUATION-{identity}")
                    || mark["source_ref"] != format!("BAR-{identity}")
                    || !self.valuations.insert(text(&value["valuation"])?)
                    || mark["instrument"] != self.result["scope"]["instruments"][0]["id"]
                    || mark["time"] != at
                    || mark["as_of_sequence"] != self.prefix
                {
                    return Err(Error::Corrupt);
                }
                self.events.push(json!([
                    "EXECUTION",
                    self.prefix,
                    at,
                    "VALUATION",
                    null,
                    null,
                    self.valuations.len(),
                    fixed(&mark["mark"], 2)?
                ]));
                self.account_event("VALUATION", at)?;
                json!([
                    fixed(&position["quantity"], 5)?,
                    fixed(&position["average_cost"], 2)?
                ])
            }
            _ => return Err(Error::Corrupt),
        };
        let mut factors = [None, None];
        for (i, key) in ["fast", "slow"].into_iter().enumerate() {
            let factor = &raw["factors"][key];
            if factor["missing"] == "warmup" && self.minima[i].is_none() {
                continue;
            }
            self.minima[i].get_or_insert(bar);
            factors[i] = Some(fixed(&factor["value"], 12)?);
        }
        let decision = &raw["decision"];
        let target = match decision.get("target_quantity").ok_or(Error::Corrupt)? {
            Value::Null => None,
            value => Some(fixed(value, 5)?),
        };
        let policy = &close["policy"];
        let status = text(&policy["status"])?;
        let intent = match status {
            "PENDING" => {
                let signal = &policy["signal"];
                if signal["signal_input"] != identity
                    || signal["source_sequence"] != bar
                    || time(&signal["signal_time"])? != at
                    || signal["decision_identity"] != input["decision_identity"]
                {
                    return Err(Error::Corrupt);
                }
                self.pending = Some(signal);
                self.intents += 1;
                json!([
                    text(&signal["side"])?,
                    fixed(&signal["quantity"]["value"], 5)?
                ])
            }
            "HOLD" | "AT_TARGET" => Value::Null,
            _ => return Err(Error::Corrupt),
        };
        let i = self.account.checked_sub(1).ok_or(Error::Corrupt)?;
        let last = point(curve, i, self.prefix)?;
        if last != point(&self.points[i], i, self.prefix)? {
            return Err(Error::Corrupt);
        }
        self.events.push(json!([
            "BAR",
            bar,
            at,
            factors,
            target,
            text(&decision["reason"])?,
            status,
            intent,
            position,
            amounts(&input["account"], &["cash_available", "total_equity"])?,
            valuation.map(|_| self.valuations.len()),
            last
        ]));
        Ok(())
    }

    fn finish(mut self, bars: usize, input: String) -> Result<String, Error> {
        let end = self.next("END")?;
        let cancellation = self
            .pending
            .map(|s| json!({"status":"CANCELLED","reason":"INPUT_EXHAUSTED","signal":s}));
        let orders = self.orders.len();
        let trades = self.trades.len();
        let result = self.result;
        if *end
            != json!({"schema_version":1,"signal":cancellation,"cancelled_orders":[],"holdings":"RETAINED_AT_LAST_CLOSE"})
            || self.cursor != self.facts.len()
            || self.account != self.points.len()
            || self.account != self.accounts.len()
            || rows(&result["orders"])?.len() != orders
            || rows(&result["trades"])?.len() != trades
            || rows(&result["facts"])?.len() != self.prefix
            || result["execution"]
                != json!({"transaction_count":self.prefix,"order_count":orders,"trade_count":trades})
        {
            return Err(Error::Corrupt);
        }
        self.events.push(json!([
            "END",
            end["holdings"],
            self.pending.map(|_| bars),
            end["signal"]["status"],
            end["signal"]["reason"]
        ]));
        let counts = json!([
            bars,
            self.intents,
            self.rejected,
            orders,
            trades,
            self.valuations.len(),
            self.prefix,
            self.account,
            bars,
            usize::from(self.pending.is_some())
        ]);
        let account = &result["final_account"];
        if account != &self.accounts.last().ok_or(Error::Corrupt)?["snapshot"] {
            return Err(Error::Corrupt);
        }
        let position = match rows(&result["final_positions"])? {
            [] if trades == 0 => Value::Null,
            [book] if book["instrument"] == result["scope"]["instruments"][0]["id"] => {
                let p = &book["snapshot"];
                let average = match p.get("average").ok_or(Error::Corrupt)? {
                    Value::Null => None,
                    value => Some(fixed(value, 2)?),
                };
                json!([
                    text(&p["status"])?,
                    fixed(&p["quantity"], 5)?,
                    money(&p["cost"])?,
                    average
                ])
            }
            _ => return Err(Error::Corrupt),
        };
        let summary = &result["runtime_performance"]["summary"];
        let terminal = json!([
            text(&result["run"]["status"])?,
            text(&result["reconciliation"]["status"])?,
            amounts(
                account,
                &[
                    "cash",
                    "reserved",
                    "trade_available",
                    "market_value",
                    "fees",
                    "realized_pnl",
                    "unrealized_pnl",
                    "equity"
                ]
            )?,
            position,
            amounts(
                summary,
                &[
                    "net_pnl",
                    "final_equity",
                    "high_water_mark",
                    "current_drawdown",
                    "maximum_drawdown",
                    "return_since_start"
                ]
            )?
        ]);
        let body = Value::Array(vec![
            json!(1),
            Value::String(input),
            counts,
            Value::Array(self.events),
            terminal,
        ]);
        Ok(sha256_hex(&compact_bytes(&body)))
    }
}

pub(in crate::worker) fn digest(proof: &CompletedCallbackBacktest) -> Result<String, Error> {
    from_records(
        proof.execution_binding().record(),
        proof.session().economic_result(),
        proof.execution_facts(),
        proof.session().equity_points(),
        proof.close_curve(),
        proof
            .venue()
            .source_trace()
            .iter()
            .map(|step| step.record()),
    )
}

/// 逐项核对完成记录之间的经济关系，不启动策略或推进交易引擎。
pub(crate) fn from_records(
    binding: &Value,
    result: &Value,
    facts: &[Value],
    points: &[Value],
    curve: &[Value],
    steps: impl Iterator<Item = Value>,
) -> Result<String, Error> {
    let (opens, bars) = market(steps, curve.len())?;
    let mut trace = Trace {
        facts,
        rules_snapshot: &binding["resolver"]["rules_snapshot"],
        result,
        points,
        accounts: rows(&result["account_equity_timeline"])?,
        cursor: 0,
        prefix: 0,
        account: 0,
        orders: BTreeSet::new(),
        trades: BTreeSet::new(),
        valuations: BTreeSet::new(),
        pending: None,
        intents: 0,
        rejected: 0,
        minima: [None, None],
        events: Vec::new(),
    };
    let mut at = result["run"]["initial_time"]["unix_nanos"]
        .as_i64()
        .ok_or(Error::Corrupt)?;
    trace.account_event("ACCOUNT_CREATED", at)?;
    for (i, (source, curve)) in opens.iter().zip(curve).enumerate() {
        let end = time(&curve["bar_end_ns"])?;
        if time(&curve["bar_start_ns"])? != at || at.checked_add(60_000_000_000) != Some(end) {
            return Err(Error::Corrupt);
        }
        trace.open(i + 1, source, at)?;
        trace.close(i + 1, curve, end)?;
        at = end;
    }
    if result["run"]["final_time"]["unix_nanos"] != at {
        return Err(Error::Corrupt);
    }
    let input = parameters(binding, result, &bars, trace.minima)?;
    trace.finish(opens.len(), input)
}
