use super::{err, hash, next_open::NativeExecution};
use crate::{CompletedSession, ResearchPanel, RunBinding, RunConfiguration, Session};
use onlyalpha_execution::Error;
use serde_json::{Value, json};

pub struct FrozenVenue {
    pub artifact: String,
    pub settings: Value,
    pub source: String,
}
#[derive(Clone, Debug)]
pub struct ExecutionBinding {
    record: Value,
    fingerprint: String,
}
impl ExecutionBinding {
    pub fn new(
        configuration: &RunConfiguration,
        settings: &Value,
        initial_ns: i64,
        cluster: &str,
        resolver: &Value,
        venue: &FrozenVenue,
        panel: &ResearchPanel,
    ) -> Result<Self, Error> {
        if initial_ns < 0
            || cluster.is_empty()
            || configuration.record()["runtime_kind"] != "BACKTEST"
            || configuration.record()["profiles"].get(cluster).is_none()
            || settings["execution"] != *configuration.record()
            || resolver["schema_version"] != 1
            || resolver["configuration"] != configuration.fingerprint()
            || resolver["reference_policy"] != "MODEL_NEXT_OPEN"
        {
            return Err(err("MEMORY_EXECUTION_BINDING"));
        }
        super::sha(&venue.artifact)?;
        super::sha(&venue.source)?;
        let matching = &venue.settings["matching"];
        if matching["type"] != "NEXT_OPEN_LONG_ONLY_V1"
            || !matching["buy_multiplier"].is_string()
            || !matching["sell_multiplier"].is_string()
            || matching["buy_multiplier"] != settings["policy"]["buy_multiplier"]
            || matching["sell_multiplier"] != settings["policy"]["sell_multiplier"]
        {
            return Err(err("MEMORY_VENUE_MODEL"));
        }
        let record = json!({"schema_version":1,"kind":"FINITE_BACKTEST","configuration":configuration.record(),"policy_settings":settings,"initial_ns":initial_ns.to_string(),"cluster":cluster,"resolver":resolver,"initial_factor_state":"GENESIS","venue":{"artifact":venue.artifact,"settings":venue.settings,"source":venue.source},"panel":{"snapshot":panel.snapshot(),"content":panel.content_digest(),"warmup":panel.warmup()}});
        if onlyalpha_json::compact_len(&record) > super::PlaybackLimit::BindingBytes.maximum() {
            return Err(err("BINDING_BYTES_EXCEEDED"));
        }
        Ok(Self {
            fingerprint: hash(&record),
            record,
        })
    }
    pub fn record(&self) -> &Value {
        &self.record
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}
pub struct MemoryRunSpec {
    pub configuration: RunConfiguration,
    pub binding: RunBinding,
    pub policy_settings: Value,
    pub initial_ns: i64,
    pub cluster: String,
}
pub(super) fn complete_curve(session: &CompletedSession, curve: &mut [Value]) -> Result<(), Error> {
    let mut points = session.equity_points().iter().peekable();
    let mut last = None;
    for marker in curve {
        let prefix = marker["execution_prefix"]
            .as_u64()
            .ok_or_else(|| err("MEMORY_CLOSE_PREFIX"))?;
        while let Some(point) = points.peek() {
            if point["execution_prefix"]
                .as_u64()
                .ok_or_else(|| err("MEMORY_CLOSE_PREFIX"))?
                > prefix
            {
                break;
            }
            last = points.next();
        }
        let point = last.ok_or_else(|| err("MEMORY_CLOSE_POINT"))?;
        for key in ["nav", "high_water_mark", "drawdown", "account_sequence"] {
            marker[key] = point[key].clone();
        }
    }
    Ok(())
}

impl NativeExecution for Session {
    fn current_exposure_book(&self) -> Result<&Value, Error> {
        self.current_exposure_book()
    }
    fn position_checkpoint_fingerprint(&self) -> Result<String, Error> {
        self.position_checkpoint_fingerprint()
    }
    fn sequence(&self) -> usize {
        self.sequence() as usize
    }
}
