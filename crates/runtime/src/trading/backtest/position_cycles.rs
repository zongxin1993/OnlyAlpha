use super::{Error, MarketInput, boundary, err, hash};
use crate::RunBinding;
use onlyalpha_domain::{
    base::OnlyDomainModel, calendar::OnlyTradingCalendar, identifiers::OnlyInstrumentId,
    value::OnlyCurrency,
};
use onlyalpha_execution::{CashAllocationBook, VerifiedCashPositionFill};
use serde_json::Value;

/// Applied fill in the verified Callback transcript order.
#[derive(Debug)]
pub struct VerifiedBacktestCycleFill {
    pub ordinal: u64,
    pub execution: VerifiedCashPositionFill,
}

/// Raw close and the verified allocation state at that point in the transcript.
#[derive(Debug)]
pub struct VerifiedBacktestCycleClose {
    pub ordinal: u64,
    pub execution_prefix: u64,
    pub input: MarketInput,
    pub allocation: Option<CashAllocationBook>,
}

/// Optional position evidence from completed, verified Callback playback.
#[derive(Debug)]
pub struct VerifiedBacktestPositionCycles {
    run_fingerprint: String,
    execution_fingerprint: String,
    input_pin: String,
    calendar: OnlyTradingCalendar,
    calendar_fingerprint: String,
    account_id: String,
    cluster: String,
    revision: String,
    instrument: OnlyInstrumentId,
    currency: OnlyCurrency,
    sample_start_ns: i128,
    sample_end_ns: i128,
    market_source: String,
    data_version: String,
    fills: Vec<VerifiedBacktestCycleFill>,
    closes: Vec<VerifiedBacktestCycleClose>,
}

impl VerifiedBacktestPositionCycles {
    pub fn run_fingerprint(&self) -> &str {
        &self.run_fingerprint
    }
    pub fn execution_fingerprint(&self) -> &str {
        &self.execution_fingerprint
    }
    pub fn input_pin(&self) -> &str {
        &self.input_pin
    }
    pub fn calendar(&self) -> &OnlyTradingCalendar {
        &self.calendar
    }
    pub fn calendar_fingerprint(&self) -> &str {
        &self.calendar_fingerprint
    }
    pub fn account_id(&self) -> &str {
        &self.account_id
    }
    pub fn cluster(&self) -> &str {
        &self.cluster
    }
    pub fn revision(&self) -> &str {
        &self.revision
    }
    pub fn instrument(&self) -> &OnlyInstrumentId {
        &self.instrument
    }
    pub fn currency(&self) -> &OnlyCurrency {
        &self.currency
    }
    pub fn sample_start_ns(&self) -> i128 {
        self.sample_start_ns
    }
    pub fn sample_end_ns(&self) -> i128 {
        self.sample_end_ns
    }
    pub fn market_source(&self) -> &str {
        &self.market_source
    }
    pub fn data_version(&self) -> &str {
        &self.data_version
    }
    pub fn fills(&self) -> &[VerifiedBacktestCycleFill] {
        &self.fills
    }
    pub fn closes(&self) -> &[VerifiedBacktestCycleClose] {
        &self.closes
    }

    pub(super) fn from_verified_playback(
        run: &RunBinding,
        settings: &Value,
        cluster: &str,
        sample: [i128; 2],
        fills: Vec<VerifiedBacktestCycleFill>,
        closes: Vec<VerifiedBacktestCycleClose>,
    ) -> Result<Self, Error> {
        let input = &closes
            .first()
            .ok_or_else(|| err("CALLBACK_POSITION_CYCLE_SAMPLE"))?
            .input;
        let execution = &settings["execution"];
        let text = |value: &Value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| err("CALLBACK_POSITION_CYCLE_BINDING"))
        };
        Ok(Self {
            run_fingerprint: run.fingerprint().to_owned(),
            execution_fingerprint: text(&run.record()["execution"])?,
            input_pin: text(&run.record()["input_pin"])?,
            calendar: boundary(OnlyTradingCalendar::from_record(&settings["calendar"]))?,
            calendar_fingerprint: hash(&settings["calendar"]),
            account_id: text(&execution["account"])?,
            cluster: cluster.to_owned(),
            revision: text(&execution["profiles"][cluster]["revision"])?,
            instrument: input.bar().instrument_id().clone(),
            currency: boundary(OnlyCurrency::from_record(&execution["currency"]))?,
            sample_start_ns: sample[0],
            sample_end_ns: sample[1],
            market_source: input.source().to_owned(),
            data_version: input.data_version().to_owned(),
            fills,
            closes,
        })
    }
}
