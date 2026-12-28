//! 核算表给出每笔资金流及收盘结果。先还原账户事件，再逐根核对收盘所引用的最后一点。
use super::{INITIAL, Result, Row, START, amounts, array, decimal, matches_ns, rounded};
use onlyalpha_runtime::trading::backtest::VerifiedCallbackCompletion;
use serde_json::{Value, json};

fn rate(nav: i64, base: i64) -> i64 {
    rounded(i128::from(nav - base) * 100_000_000, base.into())
}

pub(super) struct Timeline<'a> {
    events: &'a [Value],
    points: &'a [Value],
    pub(super) count: usize,
    prefix: usize,
    cash: i64,
    pub(super) cost: i64,
    market: i64,
    realized: i64,
    fees: i64,
    peak: i64,
    worst: i64,
}

impl<'a> Timeline<'a> {
    pub(super) fn new(verified: &'a VerifiedCallbackCompletion) -> Result<Self> {
        let result = verified.economic_result();
        let events = array(result, "account_equity_timeline")?;
        let points = array(verified.causal_evidence(), "equity_points")?;
        if events != array(&result["runtime_performance"], "timeline")?
            || events.len() != points.len()
        {
            return Err("账户完整时间线与权益点不一致".into());
        }
        let mut timeline = Self {
            events,
            points,
            count: 0,
            prefix: 0,
            cash: INITIAL,
            cost: 0,
            market: 0,
            realized: 0,
            fees: 0,
            peak: INITIAL,
            worst: 0,
        };
        timeline.event("ACCOUNT_CREATED", START, 0)?;
        Ok(timeline)
    }

    fn nav(&self) -> i64 {
        self.cash + self.market
    }

    fn point(&self, point: &Value, sequence: usize) -> Result<()> {
        if point["account_sequence"] != sequence || point["execution_prefix"] != self.prefix {
            return Err(format!("账户序号 {sequence} 或执行前缀 {} 不符", self.prefix).into());
        }
        amounts(
            point,
            &[
                ("nav", self.nav()),
                ("high_water_mark", self.peak),
                ("drawdown", rate(self.nav(), self.peak)),
            ],
        )
    }

    fn event(&mut self, source: &str, time: i64, reserved: i64) -> Result<()> {
        let i = self.count;
        let event = self.events.get(i).ok_or("账户时间线提前结束")?;
        let snapshot = &event["snapshot"];
        if event["source"] != source
            || event["time"] != time
            || event["source_time"] != time
            || event["sequence"] != i
            || event["account_sequence"] != i
            || event["external_cash_flow_occurred"] != false
            || snapshot["sequence"] != i
            || (i > 0 && snapshot["time"] != time)
            || snapshot["status"] != "ACTIVE"
        {
            return Err(format!("账户事件 {i} 的 {source}、时间或状态不符").into());
        }
        let available = self.cash - reserved;
        let unrealized = self.market - self.cost;
        if available < 0 || self.nav() != INITIAL + self.realized + unrealized - self.fees {
            return Err("核算表资金不足或权益不守恒".into());
        }
        amounts(event, &[("external_cash_flow", 0)])?;
        amounts(
            snapshot,
            &[
                ("cash", self.cash),
                ("reserved", reserved),
                ("trade_available", available),
                ("withdrawable", available),
                ("unsettled", 0),
                ("market_value", self.market),
                ("equity", self.nav()),
                ("realized_pnl", self.realized),
                ("unrealized_pnl", unrealized),
                ("fees", self.fees),
                ("realized_rounding_adjustment", 0),
            ],
        )?;
        self.peak = self.peak.max(self.nav());
        self.worst = self.worst.min(rate(self.nav(), self.peak));
        self.point(&self.points[i], i)?;
        if i == self.points.len() / 2 {
            let mut altered = self.points[i].clone();
            altered["nav"] = json!(format!("{}E-8", self.nav() + 1));
            if self.point(&altered, i).is_ok() {
                return Err("未识别中间权益点增加 10⁻⁸ USDT 的反例".into());
            }
        }
        self.count += 1;
        Ok(())
    }

    pub(super) fn bar(&mut self, row: &Row, close: &Value) -> Result<()> {
        if let Some(side) = row.side {
            let before = self.prefix;
            let buying = side == "BUY";
            if buying != (self.cost == 0) {
                return Err("核算表重复开仓或可卖数量不足".into());
            }
            if buying {
                // 下单预留并进入待发阶段，提交后在受理时推进阶段，成交时消费预留。
                let reserved = row.principal + row.fee;
                self.prefix = before + 1;
                self.event("RESERVE", row.start(), reserved)?;
                self.event("STAGE", row.start(), reserved)?;
                self.prefix = before + 3;
                self.event("STAGE", row.start(), reserved)?;
                self.cash -= reserved;
                self.cost = row.principal;
                self.market = row.open * 10_000;
            } else {
                // 卖出只预留仓位。手续费在成交所得中扣除。
                self.cash += row.principal - row.fee;
                self.realized += row.principal - self.cost;
                self.cost = 0;
                self.market = 0;
            }
            self.fees += row.fee;
            self.prefix = before + 4;
            self.event("TRADE", row.start(), 0)?;
        }
        if row.cash != self.cash || row.held != (self.cost > 0) {
            return Err("核算表现金或持仓不守恒".into());
        }
        if row.held {
            self.prefix += 1;
            self.market = row.close * 10_000;
            self.event("VALUATION", row.end(), 0)?;
        }
        if row.equity != self.nav()
            || !matches_ns(&close["bar_start_ns"], row.start())
            || !matches_ns(&close["bar_end_ns"], row.end())
        {
            return Err("收盘权益或时间窗不符".into());
        }
        self.point(close, self.count - 1)
    }

    pub(super) fn finish(&self, result: &Value) -> Result<()> {
        let summary = &result["runtime_performance"]["summary"];
        if self.count != self.events.len()
            || result["final_account"] != self.events[self.count - 1]["snapshot"]
            || summary["valuation_count"] != self.count
            || summary["authority"] != "ACCOUNT"
            || summary["drawdown_basis"] != "ACCOUNT_EQUITY"
            || summary["external_cash_flow_occurred"] != false
            || summary["quality_flags"] != json!([])
        {
            return Err("账户期末余额、时间线长度或绩效依据不符".into());
        }
        amounts(
            summary,
            &[
                ("initial_equity", INITIAL),
                ("final_equity", self.nav()),
                ("high_water_mark", self.peak),
                ("current_drawdown", rate(self.nav(), self.peak)),
                ("maximum_drawdown", self.worst),
                ("return_since_start", rate(self.nav(), INITIAL)),
            ],
        )?;
        let [ledger] = array(result, "final_ledgers")? else {
            return Err("期末必须只有一份策略账本".into());
        };
        let [cluster] = array(result, "cluster_results")? else {
            return Err("期末必须只有一个资金簇".into());
        };
        let performance = &cluster["cluster_performance"];
        if cluster["final_ledger"] != *ledger || performance["authority"] != "STRATEGY_LEDGER" {
            return Err("资金簇账本或归属不符".into());
        }
        amounts(
            ledger,
            &[
                ("cash", self.cash),
                ("reserved", 0),
                ("available", self.cash),
                ("market_value", self.market),
                ("position_cost", self.cost),
            ],
        )?;
        for record in [ledger, &performance["summary"]] {
            amounts(
                record,
                &[("initial_capital", INITIAL), ("equity", self.nav())],
            )?;
        }
        for record in [summary, ledger, &performance["summary"]] {
            amounts(
                record,
                &[
                    ("realized_pnl", self.realized),
                    ("unrealized_pnl", self.market - self.cost),
                    ("fees", self.fees),
                    ("net_pnl", self.nav() - INITIAL),
                    ("external_cash_flow", 0),
                ],
            )?;
        }
        for key in ["final_positions", "final_allocations"] {
            let [book] = array(result, key)? else {
                return Err(format!("期末 {key} 数量不符").into());
            };
            let snapshot = &book["snapshot"];
            let held = self.cost > 0;
            let status = if held { "OPEN" } else { "CLOSED" };
            if book["instrument"] != "BTCUSDT.BINANCE"
                || (key == "final_allocations" && book["cluster"] != cluster["cluster"])
                || snapshot["status"] != status
            {
                return Err(format!("期末 {key} 标的、归属或状态不符").into());
            }
            for field in ["quantity", "settled", "available"] {
                decimal(field, &snapshot[field], i64::from(held), 2)?;
            }
            amounts(snapshot, &[("unsettled", 0), ("cost", self.cost)])?;
            if held {
                decimal(
                    "average",
                    &snapshot["average"],
                    rounded(self.cost.into(), 10_000),
                    2,
                )?;
            } else if snapshot.get("average") != Some(&Value::Null) {
                return Err("期末空仓均价应为空".into());
            }
        }
        Ok(())
    }
}
