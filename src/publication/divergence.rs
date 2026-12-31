//! 只在已复核的固定发布上提取业务时序。不同作业的订单、成交和账户序号不参与比较。
use super::{Error, Member, Result, analysis, array, content, ensure, pages, signals, text};
use crate::memory::{MemoryCharge, MemoryManager, MemoryReservation};
use onlyalpha_json::{Value, json};
use sha2::{Digest, Sha256};

type Point = (i64, [u8; 32]);
fn point(at: i64, value: &Value) -> Point {
    (
        at,
        Sha256::digest(onlyalpha_json::compact_bytes(value)).into(),
    )
}

fn first(a: &[Point], b: &[Point]) -> Option<String> {
    let i = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    a.get(i)
        .into_iter()
        .chain(b.get(i))
        .map(|p| p.0)
        .min()
        .map(|n| n.to_string())
}

fn time(v: &Value) -> Result<i64> {
    text(v)?.parse().map_err(|_| Error::Integrity)
}

pub(crate) struct Trace {
    reservation: MemoryReservation,
    bytes: usize,
    decisions: Vec<Box<str>>,
    signals: Vec<Point>,
    orders: Vec<Point>,
    terminals: Vec<Point>,
    trades: Vec<Point>,
    positions: Vec<Point>,
    fees: Vec<Point>,
    nav: Vec<Point>,
}
impl Trace {
    pub(super) fn reserve(manager: &MemoryManager, bars: usize, fills: usize) -> Result<Self> {
        let size = bars
            .checked_mul(4)
            .and_then(|n| n.checked_add(fills.checked_mul(3)?))
            .and_then(|n| n.checked_mul(std::mem::size_of::<Point>()))
            .ok_or(Error::BudgetExceeded)?;
        let size = size
            .checked_add(
                bars.checked_mul(std::mem::size_of::<Box<str>>())
                    .ok_or(Error::BudgetExceeded)?,
            )
            .ok_or(Error::BudgetExceeded)?;
        let reservation = manager
            .try_reserve(MemoryCharge::workspace(size))
            .map_err(|_| Error::BudgetExceeded)?;
        Ok(Self {
            reservation,
            bytes: size,
            decisions: Vec::with_capacity(bars),
            signals: Vec::with_capacity(bars),
            orders: Vec::with_capacity(bars),
            terminals: Vec::with_capacity(bars),
            nav: Vec::with_capacity(bars),
            trades: Vec::with_capacity(fills),
            positions: Vec::with_capacity(fills),
            fees: Vec::with_capacity(fills),
        })
    }
    #[cfg(test)]
    pub(crate) fn sample() -> Self {
        Self::reserve(&super::report_manager(), 1, 0).unwrap()
    }

    fn decision(&mut self, row: Value, perpetual: bool) -> Result<()> {
        let at = time(&row["timestamp_ns"])?;
        // 永续回调直接返回合约意图。风控拒绝时仍要比较原意图，不能据此构造订单。
        let decision = if perpetual {
            json!([row["action"], row["order_quantity"], row["limit_price"]])
        } else {
            row["target_quantity"].clone()
        };
        self.signals
            .push(point(at, &json!([row["factors"], row["reason"], decision])));
        // 仅保留定位第一处信号差异所需的业务输入和动作，按实际编码长度计入工作区。
        let detail=onlyalpha_json::compact_text(&json!({"factors":row["factors"],"reason":row["reason"],
            "target_quantity":row["target_quantity"],"action":row["action"],"order_quantity":row["order_quantity"],
            "limit_price":row["limit_price"],"conditions":row["conditions"]})).into_boxed_str();
        self.bytes = self
            .bytes
            .checked_add(detail.len())
            .ok_or(Error::BudgetExceeded)?;
        self.reservation
            .resize(MemoryCharge::workspace(self.bytes))
            .map_err(|_| Error::BudgetExceeded)?;
        self.decisions.push(detail);
        if !row["order_id"].is_null() {
            self.orders.push(point(
                at,
                &json!([row["action"], row["order_quantity"], row["limit_price"]]),
            ));
            let life = &row["lifecycle"];
            let terminal = if !life.is_null() {
                time(&life["terminal_ns"])?
            } else if let Some(fill) = row["trades"].get(0) {
                time(&fill["applied_ns"])?
            } else {
                return Err(Error::MissingEvidence);
            };
            self.terminals.push(point(
                terminal,
                &json!([
                    row["action"],
                    row["order_quantity"],
                    row["trades"][0]["quantity"],
                    row["order_status"],
                    row["unfilled_reason"],
                    life["terminal_reason"]
                ]),
            ));
        }
        Ok(())
    }
    pub(super) fn read(members: &[Member], stats: &Value, manager: &MemoryManager) -> Result<Self> {
        let count = |k: &str| {
            text(&stats[k])?
                .parse::<usize>()
                .map_err(|_| Error::Integrity)
        };
        let bars = count("bar_count")?;
        let fills = count("trade_count")?;
        let mut trace = Self::reserve(manager, bars, fills)?;
        let perpetual = stats["profile"] == crate::runtime_generation::MINUTE_USDM_PROFILE;
        signals::visit(members, stats, 0..bars, |row| {
            trace.decision(row, perpetual)
        })?;
        pages::visit_closes(
            content(members, "close_curve")?,
            stats.get("profile").is_some(),
            bars,
            0..bars,
            |at, row| {
                trace.nav.push(point(at, &row["nav"]));
                Ok(())
            },
        )?;
        let rows = analysis::positions(members, stats, 0, fills)?;
        for row in array(&rows["items"])? {
            let fill = &row["trade"];
            let at = time(&fill["applied_ns"])?;
            trace.trades.push(point(
                at,
                &json!([
                    fill["side"],
                    fill["price"],
                    fill["quantity"],
                    fill["event_ns"],
                    fill["liquidity_side"]
                ]),
            ));
            trace.positions.push(point(at, &row["after_quantity"]));
            if fill["fees"]
                .as_object()
                .ok_or(Error::MissingEvidence)?
                .values()
                .try_fold(false, |nonzero, v| {
                    Ok::<_, Error>(analysis::decimal(v)? != 0 || nonzero)
                })?
            {
                trace.fees.push(point(at, &fill["fees"]));
            }
        }
        ensure(
            trace.trades.len() == fills && trace.signals.len() == bars && trace.nav.len() == bars,
        )?;
        Ok(trace)
    }

    pub(crate) fn compare(&self, other: &Self) -> Result<Value> {
        ensure(
            self.signals.len() == other.signals.len()
                && self
                    .signals
                    .iter()
                    .zip(&other.signals)
                    .all(|(x, y)| x.0 == y.0),
        )?;
        let signal = if let Some(i) = self
            .signals
            .iter()
            .zip(&other.signals)
            .position(|(a, b)| a != b)
        {
            json!({"left":super::parse(&self.decisions[i])?,"right":super::parse(&other.decisions[i])?})
        } else {
            Value::Null
        };
        Ok(
            json!({"signal":signal,"signal_ns":first(&self.signals,&other.signals),"order_ns":first(&self.orders,&other.orders),
        "terminal_ns":first(&self.terminals,&other.terminals),"trade_ns":first(&self.trades,&other.trades),
        "position_ns":first(&self.positions,&other.positions),"fee_ns":first(&self.fees,&other.fees),"nav_ns":first(&self.nav,&other.nav)}),
        )
    }
}
#[cfg(test)]
#[test]
fn unrelated_ids_do_not_shift_first_business_difference() {
    let mut a = Trace::sample();
    let mut b = Trace::sample();
    let row = json!({"timestamp_ns":"5","reason":"open","action":"BUY","order_quantity":"1","order_id":"a","order_status":"FILLED",
        "lifecycle":{"terminal_ns":"9","terminal_reason":"FILLED"}});
    a.decision(row.clone(), false).unwrap();
    let mut other = row;
    other["order_id"] = json!("another-run");
    b.decision(other, false).unwrap();
    assert!(
        a.compare(&b)
            .unwrap()
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_null)
    );
    a.decision(json!({"timestamp_ns":"11","reason":"open","action":"BUY","order_status":"CANCELLED","order_id":null,"unfilled_reason":"INPUT_EXHAUSTED"}), false).unwrap();
    b.decision(
        json!({"timestamp_ns":"11","reason":"hold","order_id":null}),
        false,
    )
    .unwrap();
    let result = a.compare(&b).unwrap();
    assert_eq!(result["signal_ns"], "11");
    assert_eq!(result["signal"]["left"]["reason"], "open");
    assert_eq!(result["signal"]["right"]["reason"], "hold");
    assert!(result["order_ns"].is_null() && result["terminal_ns"].is_null());
    a.fees.push(point(12, &json!("0.01")));
    b.fees.push(point(11, &json!("0.02")));
    a.trades.push(point(7, &json!("1")));
    assert_eq!(a.compare(&b).unwrap()["fee_ns"], "11");
    assert_eq!(b.compare(&a).unwrap()["trade_ns"], "7");
    b.signals[0].0 += 1;
    assert!(a.compare(&b).is_err());
}

#[cfg(test)]
#[test]
fn rejected_perpetual_intents_differ_before_admission() {
    let row = json!({"timestamp_ns":"17","reason":"open","target_quantity":null,
        "order_id":null,"order_status":"REJECTED","action":"BUY","order_quantity":"0.002",
        "limit_price":"60000","unfilled_reason":"EXECUTION_RISK_DENIED"});
    let mut left = Trace::sample();
    left.decision(row.clone(), true).unwrap();
    for (key, value) in [
        ("order_quantity", "0.003"),
        ("limit_price", "60100"),
        ("action", "SELL"),
    ] {
        let mut other = row.clone();
        other[key] = json!(value);
        let mut right = Trace::sample();
        right.decision(other, true).unwrap();
        let d = left.compare(&right).unwrap();
        assert_eq!(d["signal_ns"], "17");
        assert!(d["order_ns"].is_null() && d["terminal_ns"].is_null() && d["trade_ns"].is_null());
    }
}
