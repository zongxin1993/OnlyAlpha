//! 仅用于定向测试。时间、输入准备和黄金答案均不进入 Runtime、检查点及发布身份。
use onlyalpha_runtime::TradingEvent;
use std::io::{self, Write};
use std::time::{Duration, Instant};

#[derive(Default, Clone, Copy)]
struct Group {
    bars: usize,
    elapsed: Duration,
}

impl Group {
    fn add(&mut self, elapsed: Duration) {
        self.bars += 1;
        self.elapsed += elapsed;
    }
    fn print(&self, output: &mut impl Write, name: &str) {
        let rate = if self.elapsed.is_zero() {
            "n/a".to_owned()
        } else {
            format!("{:.0}", self.bars as f64 / self.elapsed.as_secs_f64())
        };
        writeln!(
            output,
            "{name} bars={} elapsed={:?} bars_per_second={rate}",
            self.bars, self.elapsed
        )
        .expect("输出回测分组耗时");
    }
}

pub(crate) struct Timing {
    begin: Instant,
    last: Instant,
    preparation: Duration,
    request: Duration,
    finish: Duration,
    trading: Group,
    signal: Group,
    response: Group,
    quiet: Group,
    order: bool,
    fill: bool,
    fill_bars: usize,
}

impl Timing {
    pub(crate) fn start() -> Self {
        let begin = Instant::now();
        Self {
            begin,
            last: begin,
            preparation: Duration::ZERO,
            request: Duration::ZERO,
            finish: Duration::ZERO,
            trading: Group::default(),
            signal: Group::default(),
            response: Group::default(),
            quiet: Group::default(),
            order: false,
            fill: false,
            fill_bars: 0,
        }
    }

    pub(crate) fn request_ready(&mut self) {
        self.request = self.begin.elapsed();
    }

    pub(super) fn finished(&mut self) {
        self.finish = self.last.elapsed();
    }

    pub(super) fn ready(&mut self) {
        self.last = Instant::now();
        self.preparation = self.last.duration_since(self.begin);
    }

    // 从上个收盘处理完毕量至本次收盘处理完毕，包含此前的开盘、撮合与入账。
    // 订单回报可能先于下一根策略信号抵达，不能与无订单的普通分钟混计。
    pub(super) fn event(&mut self, event: &TradingEvent, has_intent: bool) {
        match event {
            TradingEvent::Venue(fact) if fact.order().is_some() => {
                self.order = true;
                self.fill |= fact.record()["kind"] == "TRADE";
            }
            TradingEvent::Market(_) => {
                let now = Instant::now();
                let elapsed = now.duration_since(self.last);
                self.last = now;
                if has_intent {
                    self.signal.add(elapsed);
                } else if self.order {
                    self.response.add(elapsed);
                } else {
                    self.quiet.add(elapsed);
                }
                self.fill_bars += usize::from(self.fill);
                self.order = false;
                self.fill = false;
            }
            _ => {}
        }
    }

    pub(super) fn resume(&mut self) {
        self.last = Instant::now();
    }

    pub(super) fn drained(&mut self, rows: usize) {
        let end = Instant::now();
        self.trading = Group {
            bars: rows,
            elapsed: end.duration_since(self.begin) - self.preparation,
        };
        self.last = end;
    }

    pub(crate) fn report(self, output_end: Instant, expected: usize, fills: usize) {
        assert_eq!(self.signal.bars, 2);
        assert!(self.quiet.bars > 0 && self.response.bars > 0);
        self.report_history(output_end, expected, fills);
    }

    // 长窗允许多次换向，同一根柱既有成交回报又产生下单意图时仍只计一根成交柱。
    pub(crate) fn report_history(self, output_end: Instant, expected: usize, fills: usize) {
        let end = Instant::now();
        let output = output_end.duration_since(self.last);
        let verification = end.duration_since(output_end);
        let total = end.duration_since(self.begin);
        let tail =
            self.trading.elapsed - self.signal.elapsed - self.response.elapsed - self.quiet.elapsed;
        assert_eq!(
            self.preparation + self.trading.elapsed + output + verification,
            total
        );
        assert_eq!(self.trading.bars, expected);
        assert_eq!(
            self.signal.bars + self.response.bars + self.quiet.bars,
            expected
        );
        assert_eq!(self.fill_bars, fills);
        // 测试入口不透传 --nocapture，直接写标准错误并保持同一轮报告连续。
        let mut stderr = io::stderr().lock();
        writeln!(
            stderr,
            "input={:?} output_with_finish={output:?} verify={verification:?} total={total:?} segment_and_drain={tail:?} fill_bars={}",
            self.preparation, self.fill_bars
        )
        .expect("输出回测总耗时");
        writeln!(
            stderr,
            "fixture={:?} runtime_preparation={:?} runtime_finish={:?} output_encoding={:?}",
            self.request,
            self.preparation - self.request,
            self.finish,
            output - self.finish
        )
        .expect("输出回测阶段耗时");
        self.trading.print(&mut stderr, "trading");
        Group {
            bars: expected,
            elapsed: total,
        }
        .print(&mut stderr, "end_to_end");
        self.signal.print(&mut stderr, "signal");
        self.response.print(&mut stderr, "order_response_only");
        self.quiet.print(&mut stderr, "quiet");
        Group {
            bars: self.quiet.bars + self.response.bars,
            elapsed: self.quiet.elapsed + self.response.elapsed,
        }
        .print(&mut stderr, "no_new_signal");
        Group {
            bars: self.signal.bars + self.response.bars,
            elapsed: self.signal.elapsed + self.response.elapsed,
        }
        .print(&mut stderr, "signal_and_response");
    }
}
