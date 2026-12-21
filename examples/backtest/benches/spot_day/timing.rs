//! 主循环只记回调时刻。等另一实例复核完成，才用原 OPEN 事实给每根分组。
use super::Result;
use onlyalpha_runtime::{EventOutcome, TradingEvent};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Event {
    Venue,
    Market,
    Unexpected,
}

pub(super) struct Callbacks(Vec<(Instant, Event)>);

impl Callbacks {
    pub(super) fn new(bars: usize) -> Self {
        // 整笔成交时一根最多有受理、成交及收盘三个回调。
        Self(Vec::with_capacity(3 * bars))
    }

    pub(super) fn observe(&mut self, event: &TradingEvent, outcome: &EventOutcome) {
        let kind = match (event, outcome) {
            (TradingEvent::Venue(_), EventOutcome::VenueObserved) => Event::Venue,
            (TradingEvent::Market(_), EventOutcome::Market(_)) => Event::Market,
            _ => Event::Unexpected,
        };
        self.0.push((Instant::now(), kind));
    }

    pub(super) fn summarize(self, start: Instant, end: Instant, facts: &[Value]) -> Result<Value> {
        let mut fills = Distribution::default();
        let mut idle = Distribution::default();
        let mut rejected = Distribution::default();
        let mut venue = Distribution::default();
        let mut market = Distribution::default();
        let mut bars = Vec::new();
        let mut opens = facts.iter().filter(|row| row["family"] == "OPEN");
        let mut previous = start;
        let mut previous_close = start;
        let mut reports = 0;
        for (at, kind) in self.0 {
            let bar = bars.len() + 1;
            let interval = at.checked_duration_since(previous).ok_or("回调计时倒退")?;
            previous = at;
            match kind {
                Event::Venue => {
                    venue.add(bar, interval);
                    reports += 1;
                }
                Event::Market => {
                    market.add(bar, interval);
                    let row = opens.next().ok_or("收盘回调缺少开盘原件")?;
                    let group = match (row["body"]["status"].as_str(), reports) {
                        (Some("FILLED"), 2) => &mut fills,
                        (Some("NO_PENDING"), 0) => &mut idle,
                        (Some("REJECTED"), 0) => &mut rejected,
                        _ => return Err(format!("第 {bar} 根场所回调数量与开盘结果不符").into()),
                    };
                    let elapsed = at - previous_close;
                    group.add(bar, elapsed);
                    bars.push(elapsed.as_nanos());
                    previous_close = at;
                    reports = 0;
                }
                Event::Unexpected => return Err("主循环事件与回调结果不匹配".into()),
            }
        }
        let tail = end
            .checked_duration_since(previous_close)
            .ok_or("结束计时倒退")?;
        let total = end - start;
        if opens.next().is_some()
            || reports != 0
            || venue.total + market.total + tail != total
            || fills.total + idle.total + rejected.total + tail != total
        {
            return Err("主循环的回调、分钟线与收尾计时无法逐一核对".into());
        }
        Ok(json!({
            "unit":"ns", "run":total.as_nanos(), "tail":tail.as_nanos(),
            "venue":venue.summary(), "market":market.summary(),
            "filled":fills.summary(), "no_pending":idle.summary(), "rejected":rejected.summary(),
            "bars":bars,
        }))
    }
}

#[derive(Default)]
struct Distribution {
    total: Duration,
    slowest: Option<(Duration, usize)>,
    samples: Vec<Duration>,
}

impl Distribution {
    fn add(&mut self, bar: usize, elapsed: Duration) {
        self.total += elapsed;
        self.samples.push(elapsed);
        if self.slowest.is_none_or(|(max, _)| elapsed > max) {
            self.slowest = Some((elapsed, bar));
        }
    }

    fn summary(mut self) -> Value {
        let Some((max, bar)) = self.slowest else {
            return json!({"count":0,"total":0});
        };
        self.samples.sort_unstable();
        let n = self.samples.len();
        json!({
            "count":n, "total":self.total.as_nanos(), "mean":self.total.as_nanos() / n as u128,
            "p50":self.samples[(n-1)/2].as_nanos(),
            "p95":self.samples[(95*n).div_ceil(100)-1].as_nanos(),
            "max":max.as_nanos(), "slowest_bar":bar,
        })
    }
}
