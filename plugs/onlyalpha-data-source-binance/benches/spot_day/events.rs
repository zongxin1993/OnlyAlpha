//! 按原顺序消费事实，不以过滤出的成交列表替代开盘、估值或终止。
use super::{FINGERPRINT, Result, Row, amounts, array, decimal, matches_ns, rounded};
use onlyalpha_domain::numeric::OnlyDecimal;
use onlyalpha_runtime::trading::backtest::{MarketInput, VerifiedCallbackCompletion};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) struct Events<'a> {
    facts: &'a [Value],
    result: &'a Value,
    cursor: usize,
    prefix: usize,
    orders: BTreeSet<&'a str>,
    trades: BTreeSet<&'a str>,
    pending: Option<&'a Value>,
    count: usize,
}

impl<'a> Events<'a> {
    pub(super) fn new(verified: &'a VerifiedCallbackCompletion, count: usize) -> Result<Self> {
        let result = verified.economic_result();
        for key in ["orders", "trades"] {
            if array(result, key)?.len() != count {
                return Err(format!("预期 {count} 条 {key}").into());
            }
        }
        Ok(Self {
            facts: verified.execution_facts(),
            result,
            cursor: 0,
            prefix: 0,
            orders: BTreeSet::new(),
            trades: BTreeSet::new(),
            pending: None,
            count,
        })
    }

    fn next(&mut self, family: &str) -> Result<&'a Value> {
        let fact = self.facts.get(self.cursor).ok_or("执行事实提前结束")?;
        self.cursor += 1;
        if fact["sequence"] != self.cursor || fact["family"] != family {
            return Err(format!("第 {} 条执行事实应为 {family}", self.cursor).into());
        }
        Ok(&fact["body"])
    }

    fn execution(&mut self, op: &str, at: i64) -> Result<&'a Value> {
        let event = self.next("EXECUTION")?;
        let fact = &self.result["facts"][self.prefix];
        self.prefix += 1;
        let input = &event["input"];
        if event["sequence"] != self.prefix
            || fact["sequence"] != self.prefix
            || fact["transaction"] != event["transaction"]
            || fact["input"] != *input
            || input["runtime_sequence"] != self.prefix
            || input["op"] != op
            || input["time"] != at
            || input["trading_day"] != "2026-12-01"
        {
            return Err(format!("第 {} 个执行输入的 {op}、时间或原件不符", self.prefix).into());
        }
        Ok(input)
    }

    pub(super) fn open(&mut self, row: &Row, market: &MarketInput) -> Result<()> {
        let opening = market.opening();
        if market.sequence() != row.bar as u64
            || market.bar().instrument_id().to_string() != "BTCUSDT.BINANCE"
            || opening.event_ns().to_string() != row.start().to_string()
            || market.event_ns().to_string() != row.end().to_string()
            || market.visible_ns() != market.event_ns()
            || opening.price().precision() != 2
            || market.bar().close().precision() != 2
        {
            return Err("原始行情顺序、标的或 UTC 时间不符".into());
        }
        decimal(
            "open",
            &json!(opening.price().value().to_string()),
            row.open,
            2,
        )?;
        decimal(
            "close",
            &json!(market.bar().close().value().to_string()),
            row.close,
            2,
        )?;

        let Some(side) = row.side else {
            if self.pending.is_some() || self.next("OPEN")? != &json!({"status":"NO_PENDING"}) {
                return Err("该开盘应无待执行意图".into());
            }
            return Ok(());
        };
        let signal = self.pending.take().ok_or("成交无上一根收盘意图")?;
        let admitted = &self.execution("ADMIT", row.start())?["payload"];
        let sent = self.execution("SUBMISSION", row.start())?;
        let accepted = self.execution("ACCEPT", row.start())?;
        let executed = self.execution("FILL", row.start())?;
        let open = self.next("OPEN")?;
        let order = open["order"].as_str().ok_or("缺少订单编号")?;
        let trade = open["trade"].as_str().ok_or("缺少成交编号")?;
        let n = self.trades.len();
        let request = &admitted["request"];
        let fill = &executed["payload"];
        let final_order = &self.result["orders"][n];
        if !self.orders.insert(order) || !self.trades.insert(trade) {
            return Err(format!("第 {} 笔订单或成交编号重复", n + 1).into());
        }
        if signal["side"] != side
            || signal["source_sequence"] != row.bar - 1
            || !matches_ns(&signal["signal_time"], row.start())
            || open["signal"] != *signal
            || open["status"] != "FILLED"
            || open["opening"] != opening.record()
            || request["metadata"]["signal"] != signal["decision_identity"]
        {
            return Err(format!("第 {} 笔上一根意图与开盘关联不符", n + 1).into());
        }
        if request["quantity"]["precision"] != 5
            || request["side"] != side
            || request["order_type"] != "MARKET"
            || request["time_in_force"] != "GTC"
            || request["instrument_id"] != opening.record()["instrument_id"]
            || request["execution_intent"]["position_effect"]
                != if side == "BUY" { "OPEN" } else { "CLOSE" }
        {
            return Err(format!("第 {} 笔委托数量精度、方向、类型或标的不符", n + 1).into());
        }
        if admitted["order"] != order
            || sent["payload"]["order"] != order
            || sent["payload"]["outcome"] != "DISPATCHED"
            || accepted["payload"]["order"] != order
            || fill["order"] != order
            || fill["trade"] != trade
            || fill["fees"]["order"] != order
            || fill["fees"]["trade"] != trade
            || fill["settlement"]["order"] != order
            || fill["settlement"]["trade"] != trade
            || fill["settlement"]["rounding"] != "HALF_EVEN"
        {
            return Err(format!("第 {} 笔委托、成交、费用或结算关联不符", n + 1).into());
        }
        if final_order["submission"] != "RESOLVED"
            || final_order["snapshot"]["order_id"]["value"] != order
            || final_order["snapshot"]["status"] != "FILLED"
            || final_order["snapshot"]["side"] != side
            || self.result["trades"][n] != self.result["facts"][self.prefix - 1]
        {
            return Err(format!("第 {} 笔订单终态或成交事实不符", n + 1).into());
        }
        // 信号数量是目标差量，正式委托按标的精度补足小数位，不能直接比较二者的文本。
        decimal("委托数量", &request["quantity"]["value"], 1, 2)?;
        decimal(
            "累计成交数量",
            &final_order["snapshot"]["filled_quantity"]["value"],
            1,
            2,
        )?;
        let venue = array(open, "venue_facts")?;
        if venue.len() != 2
            || venue[0] != accepted["broker_record"]
            || venue[1] != executed["broker_record"]
            || venue[0]["kind"] != "ACCEPTED"
            || venue[1]["kind"] != "TRADE"
            || venue
                .iter()
                .any(|v| v["ts_event"] != row.start() || v["ts_init"] != row.start())
        {
            return Err("场所原始受理、成交或时间不符".into());
        }
        let original = &venue[1]["payload"]["fill"];
        let price_precision = fill["price"]
            .as_str()
            .ok_or("缺少成交价")?
            .parse::<OnlyDecimal>()?
            .fractional_precision();
        if original["trade_id"]["value"] != trade
            || original["order_id"]["value"] != order
            || original["venue_order_id"]["value"] != venue[0]["payload"]["venue"]
            || original["venue_trade_id"]["value"] != fill["venue_trade"]
            || original["price"] != open["execution_price"]
            || original["reference_price"] != open["opening"]["open"]
            || original["quantity"] != request["quantity"]
            || original["ts_event"]["unix_nanos"] != row.start()
            || original["ts_init"]["unix_nanos"] != row.start()
            || fill["price_precision"] != open["execution_price"]["precision"]
            || fill["price_precision"] != price_precision
            || price_precision > 6
            || fill["price"] != open["execution_price"]["value"]
        {
            return Err("实际回报的价格、数量、时间或编号不符".into());
        }
        let admission = &open["admission"];
        let proof = &admission["market_provenance"];
        if admission["accepted"] != true
            || proof["rules_snapshot"]["fingerprint"] != FINGERPRINT
            || proof["verdict"] != "MODEL_ACCEPT"
            || proof["reference_policy"] != "MODEL_NEXT_OPEN"
            || proof["venue_acceptance_proven"] != false
            || proof.get("reason") != Some(&Value::Null)
            || proof["reference_price"] != open["execution_price"]
            || proof["time"] != row.start()
            || admitted["fee_contract"] != admission["contract"]
            || admitted["fee_budget"] != admission["fee_budget"]
            || admitted["market"]["notional"] != admission["notional"]
        {
            return Err("冻结规则或准入资金依据不符".into());
        }
        let funding = &admission["contract"]["funding"];
        let estimate = &admission["contract"]["estimate"];
        if funding["order_id"]["value"] != order {
            return Err("预留资金所指订单错误".into());
        }
        let principal = if side == "BUY" { row.principal } else { 0 };
        for (field, amount) in [
            ("principal_reservation", principal),
            ("fee_reservation", row.fee),
            ("total_reservation", principal + row.fee),
        ] {
            amounts(&funding[field], &[("amount", amount)])?;
        }
        for field in ["expected", "maximum"] {
            amounts(&estimate[field]["total_charges"], &[("amount", row.fee)])?;
            amounts(&estimate[field]["total_rebates"], &[("amount", 0)])?;
        }
        amounts(&estimate["reservation_charge"], &[("amount", row.fee)])?;
        amounts(admission, &[("fee_budget", row.fee)])?;
        amounts(proof, &[("exact_notional", row.principal)])?;
        amounts(&admission["notional"], &[("amount", row.principal)])?;
        amounts(
            &open["economic_evidence"]["gross_notional"],
            &[("amount", row.principal)],
        )?;
        amounts(
            &open["economic_evidence"],
            &[("charge_target", row.fee), ("rebate_target", 0)],
        )?;
        verify_fill(fill, row)?;
        if n == self.count / 2 {
            let mut altered = fill.clone();
            altered["fees"]["charge_target"] = json!(format!("{}E-8", row.fee + 1));
            if verify_fill(&altered, row).is_ok() {
                return Err("未识别中间一笔费用增加 10⁻⁸ USDT 的反例".into());
            }
        }
        Ok(())
    }

    pub(super) fn close(
        &mut self,
        row: &Row,
        market: &MarketInput,
        history: &[Row],
        cost: i64,
    ) -> Result<()> {
        let identity = market.identity();
        if row.held {
            let value = &self.execution("VALUATION", row.end())?["payload"];
            let marks = array(value, "marks")?;
            if marks.len() != 1
                || value["valuation"] != format!("VALUATION-{identity}")
                || marks[0]["instrument"] != "BTCUSDT.BINANCE"
                || marks[0]["source_ref"] != format!("BAR-{identity}")
                || marks[0]["family"] != "CLOSED_BAR"
                || marks[0]["time"] != row.end()
                || marks[0]["as_of_sequence"] != self.prefix
                || marks[0]["version"] != self.prefix
            {
                return Err("持仓收盘估值与原柱关联不符".into());
            }
            decimal("收盘估值", &marks[0]["mark"], row.close, 2)?;
        }
        let bar = self.next("BAR")?;
        let raw = &bar["raw_signal"];
        let input = &raw["input"];
        if bar["source_sequence"] != row.bar
            || bar["input_identity"] != identity
            || input["identity"] != identity
            || input["as_of"]["unix_nanos"] != row.end()
            || input["visible_until"]["unix_nanos"] != row.end()
            || input["open_orders"] != json!([])
        {
            return Err("策略观察时间、输入或未结订单不符".into());
        }
        amounts(
            &input["account"],
            &[("cash_available", row.cash), ("total_equity", row.equity)],
        )?;
        if row.held {
            decimal("持仓", &input["position"]["quantity"], 1, 2)?;
            decimal(
                "持仓均价",
                &input["position"]["average_cost"],
                rounded(cost.into(), 10_000),
                2,
            )?;
        } else if input.get("position") != Some(&Value::Null) {
            return Err("空仓时仍有持仓".into());
        }
        verify_decision(raw, history)?;
        let policy = &bar["policy"];
        if let Some(side) = row.intent() {
            let signal = &policy["signal"];
            if policy["status"] != "PENDING"
                || signal["side"] != side
                || signal["source"] != market.source()
                || signal["signal_input"] != identity
                || signal["source_sequence"] != row.bar
                || !matches_ns(&signal["signal_time"], row.end())
                || signal["decision_identity"] != input["decision_identity"]
                || signal["quantity"]["precision"] != 5
            {
                return Err("待执行信号与决策、方向或时间不符".into());
            }
            decimal("意图数量", &signal["quantity"]["value"], 1, 2)?;
            self.pending = Some(signal);
        } else {
            let status = if raw["decision"]["target_quantity"].is_null() {
                "HOLD"
            } else {
                "AT_TARGET"
            };
            if policy != &json!({"status":status}) {
                return Err("无差量时出现新委托或错误决策".into());
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<()> {
        let signal = self
            .pending
            .map(|s| json!({"status":"CANCELLED","reason":"INPUT_EXHAUSTED","signal":s}));
        let end = self.next("END")?;
        if *end
            != json!({"schema_version":1,"signal":signal,"cancelled_orders":[],"holdings":"RETAINED_AT_LAST_CLOSE"})
            || self.cursor != self.facts.len()
            || self.trades.len() != self.count
            || array(self.result, "facts")?.len() != self.prefix
            || self.result["execution"]
                != json!({"transaction_count":self.prefix,"order_count":self.count,"trade_count":self.count})
        {
            return Err("窗口终止、末根意图取消或完整事实数量不符".into());
        }
        Ok(())
    }
}

fn verify_fill(fill: &Value, row: &Row) -> Result<()> {
    // 0.01 BTC 使 e8 本金的整数恰好等于 e6 成交单价的整数。
    decimal("成交单价", &fill["price"], row.principal, 6)?;
    decimal("成交数量", &fill["quantity"], 1, 2)?;
    decimal("开盘估值", &fill["valuation"]["mark"], row.open, 2)?;
    amounts(
        &fill["settlement"]["gross_notional"],
        &[("amount", row.principal)],
    )?;
    amounts(
        &fill["fees"],
        &[("charge_target", row.fee), ("rebate_target", 0)],
    )
}

fn verify_decision(raw: &Value, history: &[Row]) -> Result<()> {
    let row = history.last().ok_or("无收盘价")?;
    let mut sums = [0, 0];
    for (index, name) in ["fast", "slow"].into_iter().enumerate() {
        let n = index + 2;
        let factor = &raw["factors"][name];
        if history.len() < n {
            if *factor != json!({"missing":"warmup"}) {
                return Err(format!("{name} 预热缺值不符").into());
            }
        } else {
            sums[index] = history[history.len() - n..]
                .iter()
                .map(|r| r.close)
                .sum::<i64>();
            let mean = rounded(i128::from(sums[index]) * 10_000_000_000, n as i128);
            decimal(name, &factor["value"], mean, 12)?;
        }
    }
    let reason = if history.len() < 3 {
        "均线缺值"
    } else if sums[0] * 3 == sums[1] * 2 {
        "均线持平"
    } else if sums[0] * 3 > sums[1] * 2 {
        "快线高于慢线"
    } else {
        "快线低于慢线"
    };
    let decision = &raw["decision"];
    if decision["reason"] != reason {
        return Err(format!("决策原因应为 {reason}").into());
    }
    if history.len() < 3 || sums[0] * 3 == sums[1] * 2 {
        if decision.get("target_quantity") != Some(&Value::Null) || row.target != row.held {
            return Err("缺值或均线持平时应保持原仓位".into());
        }
    } else {
        if row.target != (sums[0] * 3 > sums[1] * 2) {
            return Err("核算表目标与整数分均线比较不符".into());
        }
        decimal(
            "目标",
            &decision["target_quantity"],
            i64::from(row.target),
            2,
        )?;
    }
    Ok(())
}
