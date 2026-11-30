use crate::compose::{Builder, ComposedIndicator, ComposedStream, IndicatorState, Result};
use onlyalpha_operators::algebra::{Decimal, Error, Operator, Parameters};

const DAY_NS: u64 = 86_400_000_000_000;

fn session_vwap_dag() -> ComposedIndicator {
    let mut b = Builder::new(4);
    let high = b.input(0);
    let low = b.input(1);
    let close = b.input(2);
    let volume = b.input(3);
    let zero = b.constant(Decimal::from(0));
    let three = b.constant(Decimal::from(3));
    let hl = b
        .op(Operator::Add, Parameters::default(), &[high, low])
        .expect("valid add");
    let hlc = b
        .op(Operator::Add, Parameters::default(), &[hl, close])
        .expect("valid add");
    let weighted = b
        .op(Operator::Multiply, Parameters::default(), &[hlc, volume])
        .expect("valid multiply");
    let hlc_zero = b
        .op(Operator::Multiply, Parameters::default(), &[hlc, zero])
        .expect("valid multiply");
    let valid_volume = b
        .op(Operator::Add, Parameters::default(), &[hlc_zero, volume])
        .expect("valid add");
    let cum_weighted = b
        .op(Operator::CumSum, Parameters::default(), &[weighted])
        .expect("valid cumsum");
    let cum_vol = b
        .op(Operator::CumSum, Parameters::default(), &[valid_volume])
        .expect("valid cumsum");
    let denom = b
        .op(Operator::Multiply, Parameters::default(), &[cum_vol, three])
        .expect("valid multiply");
    let out = b
        .op(
            Operator::Divide,
            Parameters::default(),
            &[cum_weighted, denom],
        )
        .expect("valid divide");
    b.finish(vec![out], 1)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UtcSessionVwapState {
    pub previous_start: Option<u64>,
    pub stream_state: IndicatorState,
}

/// Session VWAP over typical prices `(high + low + close) / 3`, reset at UTC midnight,
/// composed purely from certified `Add` / `Multiply` / `CumSum` / `Divide` operators.
#[derive(Clone, Debug)]
pub struct UtcSessionVWAP {
    dag: ComposedIndicator,
    previous_start: Option<u64>,
    stream: ComposedStream,
}

impl Default for UtcSessionVWAP {
    fn default() -> Self {
        Self::new()
    }
}

impl UtcSessionVWAP {
    pub fn new() -> Self {
        let dag = session_vwap_dag();
        let stream = dag.event_stream().expect("session vwap dag is time series");
        Self {
            dag,
            previous_start: None,
            stream,
        }
    }

    pub fn evaluate_vector(
        start_ns: &[u64],
        high: &[Option<Decimal>],
        low: &[Option<Decimal>],
        close: &[Option<Decimal>],
        volume: &[Option<Decimal>],
    ) -> Result<Vec<Option<Decimal>>> {
        let len = start_ns.len();
        if high.len() != len || low.len() != len || close.len() != len || volume.len() != len {
            return Err(Error::InvalidInputs);
        }
        let dag = session_vwap_dag();
        let mut out = Vec::with_capacity(len);
        let mut i = 0;
        let mut prev_ts: Option<u64> = None;
        while i < len {
            let day = start_ns[i] / DAY_NS;
            let start = i;
            while i < len && start_ns[i] / DAY_NS == day {
                if let Some(prev) = prev_ts
                    && start_ns[i] <= prev
                {
                    return Err(Error::InvalidInputs);
                }
                prev_ts = Some(start_ns[i]);
                i += 1;
            }
            let session_out = dag.evaluate_vector(&[
                high[start..i].to_vec(),
                low[start..i].to_vec(),
                close[start..i].to_vec(),
                volume[start..i].to_vec(),
            ])?;
            out.extend(session_out.into_iter().next().expect("single output"));
        }
        Ok(out)
    }

    pub fn step(
        &mut self,
        start_ns: u64,
        high: Option<Decimal>,
        low: Option<Decimal>,
        close: Option<Decimal>,
        volume: Option<Decimal>,
    ) -> Result<Option<Decimal>> {
        let mut candidate_stream = if let Some(prev) = self.previous_start {
            if start_ns <= prev {
                return Err(Error::InvalidInputs);
            }
            if start_ns / DAY_NS != prev / DAY_NS {
                self.dag.event_stream()?
            } else {
                self.stream.clone()
            }
        } else {
            self.stream.clone()
        };
        let result = candidate_stream.step(&[high, low, close, volume])?;
        self.stream = candidate_stream;
        self.previous_start = Some(start_ns);
        Ok(result.into_iter().next().expect("single output"))
    }

    pub fn capture_state(&self) -> UtcSessionVwapState {
        UtcSessionVwapState {
            previous_start: self.previous_start,
            stream_state: self.stream.capture_state(),
        }
    }

    pub fn restore_state(&mut self, state: UtcSessionVwapState) -> Result<()> {
        if state.previous_start.is_none() != (state.stream_state.step_count() == 0) {
            return Err(Error::InvalidInputs);
        }
        let mut candidate = self.dag.event_stream()?;
        candidate.restore_state(state.stream_state)?;
        self.stream = candidate;
        self.previous_start = state.previous_start;
        Ok(())
    }
}
