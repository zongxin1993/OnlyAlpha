//! 冻结面板按原事件时间回放，预热行与样本行共用同一时间轴。
use super::{
    MarketBar, NamedFactorExpr, Result, StrategyPort, TradingEvent, TradingEventPort, TradingTask,
    VirtualEvents, error,
    execution::{BacktestVenue, FiniteEconomicOwner, VirtualExecution},
    task::{FactorCheckpointRecovery, check_scope},
};
use crate::{OnlyAlphaRuntime, ResearchPanel, RunConfiguration};
use onlyalpha_domain::numeric::OnlyDecimal;
use onlyalpha_domain::time::OnlyTimestamp;
use onlyalpha_domain::value::OnlyQuantity;

mod attribution;
pub use attribution::{
    BacktestAttributionSelection, VerifiedBacktestAttribution, VerifiedBacktestAttributionCut,
    VerifiedBacktestAttributionFee,
};
mod callback;
mod completion;
mod finite;
pub use callback::{
    BacktestRequest, BoundCallbackBacktest, CallbackBacktestSummary, CallbackBacktestTask,
    CompletedCallbackBacktest, single_instrument_input_binding, verify_callback_backtest,
};
pub use completion::{CompletionError, PlaybackLimit, VerifiedCallbackCompletion};
mod inputs;
mod memory;
mod memory_venue;
pub(crate) mod next_open;
mod perpetual;
mod perpetual_reference;
mod playback;
mod position_cycles;
mod spot;
pub(crate) mod trading;
pub use inputs::{
    Inputs, MarketInput, MinuteReplay, MinuteReplayCursor, OpeningInput, PagedMinuteReplay,
    SingleInstrumentReplay, Source,
};
pub use memory::{ExecutionBinding, FrozenVenue, MemoryRunSpec};
pub use memory_venue::{MemoryBacktestVenue, VenueFingerprints};
pub(crate) use next_open::NextOpenModel;
pub use next_open::{BacktestFinishError, NextOpenPolicy};
pub use onlyalpha_execution::Error;
pub use onlyalpha_execution::MINUTE_EVIDENCE_PAGE_ROWS;
pub use perpetual::{PerpetualBacktestRequest, PerpetualBacktestTask};
#[cfg(test)]
pub(crate) use perpetual::{
    perpetual_fixture_registry, run_funding_candidate_regressions,
    same_nanosecond_mark_and_bar_fill_keep_the_original_runtime_order,
};
pub use position_cycles::{
    VerifiedBacktestCycleClose, VerifiedBacktestCycleFill, VerifiedBacktestPositionCycles,
};
use serde_json::Value;
pub use spot::{
    SpotLimitBacktestRequest, SpotLimitBacktestTask, SpotLimitDecision, SpotLimitPolicy,
};

/// A finite venue's frozen minimum executable quantity. The simulated model must
/// guarantee that every fill is an integer number of these units.
#[derive(Clone, Debug)]
pub struct FillQuantum {
    model: Value,
    fingerprint: String,
}

impl FillQuantum {
    pub fn new(
        configuration: &RunConfiguration,
        policy: &str,
        minimum_fill: &OnlyQuantity,
    ) -> Result<Self> {
        sha(policy)?;
        if configuration.record()["runtime_kind"] != "BACKTEST"
            || matches!(
                configuration.record()["schema_version"].as_u64(),
                Some(3 | 5)
            )
            || minimum_fill.value().is_zero()
        {
            return Err(err("FILL_QUANTUM"));
        }
        let model = serde_json::json!({
            "schema_version":1,"kind":"GUARANTEED_FILL_QUANTUM","runtime_kind":"BACKTEST",
            "minimum_fill_quantity":minimum_fill.value().to_string(),
            "configuration_fingerprint":configuration.fingerprint(),"policy_fingerprint":policy,
        });
        let fingerprint = hash(&model);
        Ok(Self { model, fingerprint })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The internal admission record binds the original fee assumptions to the fill model.
    pub fn contract(&self, fee_assumptions: &str) -> Result<Value> {
        sha(fee_assumptions)?;
        Ok(serde_json::json!({
            "schema_version":1,"kind":"BACKTEST_FILL_QUANTUM",
            "model_fingerprint":self.fingerprint,"model":self.model,
            "fee_estimate_assumptions_fingerprint":fee_assumptions,
        }))
    }

    pub fn policy(&self) -> &str {
        self.model["policy_fingerprint"]
            .as_str()
            .expect("validated fill policy")
    }
}

fn err(s: &str) -> Error {
    Error(format!("BACKTEST_REPLAY_{s}"))
}
fn hash(v: &Value) -> String {
    onlyalpha_execution::digest(&onlyalpha_json::compact_bytes(v))
}

fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| err("FINITE_TEXT"))
}

fn amount(value: &Value) -> Result<OnlyDecimal> {
    let text = text(value)?;
    let (significand, exponent) = text.split_once('E').unwrap_or((text, "0"));
    if text.len() > 64
        || significand
            .trim_start_matches('-')
            .bytes()
            .any(|byte| !byte.is_ascii_digit() && byte != b'.')
        || !exponent
            .parse::<i64>()
            .is_ok_and(|n| (-64..64).contains(&n))
    {
        return Err(err("FINITE_AMOUNT"));
    }
    let amount: OnlyDecimal = boundary(text.parse())?;
    if significand != text && amount.to_string() != text {
        return Err(err("FINITE_AMOUNT"));
    }
    Ok(amount)
}

pub(super) fn virtual_input_fingerprint(
    snapshot: &str,
    content: &str,
    terminal_at: i64,
    inputs: &Inputs,
) -> String {
    virtual_market_pin(snapshot, content, terminal_at, &inputs.fingerprint())
}

fn virtual_market_pin(snapshot: &str, content: &str, terminal_at: i64, input_pin: &str) -> String {
    hash(&serde_json::json!([
        "BACKTEST_VIRTUAL_MARKET_V1",
        snapshot,
        content,
        input_pin,
        terminal_at
    ]))
}
fn boundary<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> Result<T> {
    r.map_err(|e| err(&e.to_string()))
}
fn fields(v: &Value, keys: &[&str]) -> Result<()> {
    if v.as_object()
        .is_none_or(|m| m.len() != keys.len() || keys.iter().any(|k| !m.contains_key(*k)))
    {
        return Err(err("FIELDS"));
    }
    Ok(())
}
fn sha(s: &str) -> Result<()> {
    if s.len() != 64
        || !s
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(err("IDENTITY"));
    }
    Ok(())
}

enum ReplayPanel<'a> {
    Full(&'a ResearchPanel),
    Minute {
        bars: inputs::SharedMinuteCursor<'a>,
        terminal_at: i64,
        last: Option<OnlyTimestamp>,
    },
}

impl<'a> ReplayPanel<'a> {
    fn full(&self) -> Result<&'a ResearchPanel> {
        match self {
            Self::Full(panel) => Ok(*panel),
            Self::Minute { .. } => Err(err("FLAT_INPUT_REQUIRED")),
        }
    }

    fn warmup(&self) -> usize {
        match self {
            Self::Full(panel) => panel.warmup(),
            Self::Minute { .. } => 0,
        }
    }

    fn instrument_ids(&self) -> &[onlyalpha_domain::identifiers::OnlyInstrumentId] {
        match self {
            Self::Full(panel) => panel.instrument_ids(),
            Self::Minute { bars, .. } => std::slice::from_ref(bars.replay.instrument_id()),
        }
    }
}

pub struct FrozenReplay<'a> {
    panel: ReplayPanel<'a>,
    next_row: usize,
    verified_perpetual_strategy: Option<perpetual::VerifiedPerpetualStrategy>,
}

impl<'a> FrozenReplay<'a> {
    pub fn new(
        panel: &'a ResearchPanel,
        expected_snapshot: &str,
        expected_content: &str,
    ) -> Result<Self> {
        if panel.snapshot() != expected_snapshot {
            return Err(error("TRADING_REPLAY_SNAPSHOT_MISMATCH"));
        }
        panel.verify_content(expected_content)?;
        Ok(Self {
            panel: ReplayPanel::Full(panel),
            next_row: 0,
            verified_perpetual_strategy: None,
        })
    }

    fn genesis(&self) -> Result<Self> {
        Ok(Self {
            panel: ReplayPanel::Full(self.panel.full()?),
            next_row: 0,
            verified_perpetual_strategy: None,
        })
    }

    /// 最近一次交付的冻结行情时间；读取首条行情前尚未设置。
    pub fn virtual_time(&self) -> Option<&OnlyTimestamp> {
        match &self.panel {
            ReplayPanel::Full(panel) => self
                .next_row
                .checked_sub(1)
                .map(|row| &panel.timestamps()[row]),
            ReplayPanel::Minute { last, .. } => last.as_ref(),
        }
    }
}

impl TradingEventPort for FrozenReplay<'_> {
    fn next_event(&mut self) -> Result<Option<TradingEvent>> {
        let row = self.next_row;
        let panel = match &mut self.panel {
            ReplayPanel::Full(panel) => *panel,
            ReplayPanel::Minute { bars, last, .. } => {
                if row == bars.replay.len() {
                    return Ok(None);
                }
                let bar = bars.market(row)?;
                *last = Some(bar.timestamp.clone());
                self.next_row += 1;
                return Ok(Some(TradingEvent::Market(bar)));
            }
        };
        let Some(timestamp) = panel.timestamps().get(row) else {
            return Ok(None);
        };
        // ResearchPanel 已校验标的排序和列长，每次只复制当前截面。
        let bar = MarketBar {
            timestamp: timestamp.clone(),
            instruments: panel.instrument_ids().to_vec(),
            source: None,
            cohort: panel
                .instruments()
                .iter()
                .map(|columns| {
                    columns
                        .iter()
                        .map(|(name, values)| (name.clone(), values[row].clone()))
                        .collect()
                })
                .collect(),
        };
        self.next_row += 1;
        Ok(Some(TradingEvent::Market(bar)))
    }
}

impl OnlyAlphaRuntime {
    pub fn backtest_with_ports<'a, S, O, V>(
        &self,
        mut replay: FrozenReplay<'a>,
        configuration: &RunConfiguration,
        factors: Vec<NamedFactorExpr>,
        strategy: S,
        execution: VirtualExecution<O, V>,
    ) -> Result<TradingTask<VirtualEvents<FrozenReplay<'a>>, S, VirtualExecution<O, V>>>
    where
        S: StrategyPort,
        O: FiniteEconomicOwner,
        V: BacktestVenue<O>,
    {
        // Consume the assembly proof before the caller can recover the replay from the task.
        let verified_perpetual_strategy = replay.verified_perpetual_strategy.take().is_some();
        if (configuration.record()["schema_version"] == 3
            || matches!(replay.panel, ReplayPanel::Minute { .. }))
            && !verified_perpetual_strategy
        {
            return Err(error("PERPETUAL_VERIFIED_STRATEGY_REQUIRED"));
        }
        match (&replay.panel, strategy.portfolio_callback()) {
            (ReplayPanel::Full(panel), Some(callback))
                if panel.matches_trading_membership(callback.universe().input()) => {}
            (ReplayPanel::Full(panel), None) if panel.membership_digest().is_none() => (),
            (ReplayPanel::Minute { .. }, None) => (),
            _ => return Err(error("TRADING_REPLAY_MEMBERSHIP_BINDING")),
        }
        let engine = self
            .backtest_engine(&replay, configuration, factors, &execution)?
            .bind_portfolio(
                &strategy,
                configuration,
                execution.owner().portfolio_binding(),
            )?;
        let warmup = replay.panel.warmup() as u64;
        Ok(TradingTask::new(
            engine,
            VirtualEvents::new(replay),
            strategy,
            execution,
            warmup,
            FactorCheckpointRecovery::FiniteReplay,
            |source, engine, _, execution| source.next(engine, execution),
        ))
    }

    fn backtest_engine<O: FiniteEconomicOwner, V: BacktestVenue<O>>(
        &self,
        replay: &FrozenReplay<'_>,
        configuration: &RunConfiguration,
        factors: Vec<NamedFactorExpr>,
        execution: &VirtualExecution<O, V>,
    ) -> Result<super::TradingEngine> {
        verify_backtest_ports(replay, configuration, execution)?;
        self.trading_engine(replay.panel.instrument_ids().to_vec(), factors)
    }
}

fn verify_backtest_ports<O: FiniteEconomicOwner, V: BacktestVenue<O>>(
    replay: &FrozenReplay<'_>,
    configuration: &RunConfiguration,
    execution: &VirtualExecution<O, V>,
) -> Result<()> {
    check_scope(configuration, "BACKTEST", execution.scope())?;
    if configuration.fingerprint() != execution.owner().configuration().fingerprint() {
        return Err(error("TRADING_TASK_BINDING_MISMATCH"));
    }
    if replay.next_row != 0 {
        return Err(error("TRADING_REPLAY_ALREADY_STARTED"));
    }
    match &replay.panel {
        ReplayPanel::Full(panel) => execution.venue().verify_inputs(configuration, panel)?,
        ReplayPanel::Minute {
            bars, terminal_at, ..
        } => {
            // 分页仅由核验过的永续入口创建。两端共享游标，还要核对原来源和整窗指纹。
            let source = text(&configuration.record()["perpetual"]["execution_source_binding"])?;
            let pin = inputs::MinuteView::Paged(bars.replay).venue_pin(*terminal_at);
            if configuration.record()["schema_version"] != 3
                || execution.venue().frozen_venue_binding() != Some((source, pin.as_str()))
            {
                return Err(error("TRADING_TASK_VENUE_BINDING_MISMATCH"));
            }
        }
    }
    if let Some(frozen) = execution.owner().frozen_venue_binding()
        && execution.venue().frozen_venue_binding() != Some(frozen)
    {
        return Err(error("TRADING_TASK_VENUE_BINDING_MISMATCH"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/backtest_replay.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/trading_modes.rs"]
mod trading_modes;

#[cfg(test)]
#[path = "../tests/finite_playback.rs"]
mod finite_playback;

#[cfg(test)]
#[path = "../tests/callback_backtest.rs"]
mod callback_backtest;
