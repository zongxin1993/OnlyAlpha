use super::{
    NamedFactorExpr, Result, StrategyPort, TradingEventPort, TradingTask, VirtualEvents,
    execution::{DurableEconomicOwner, VirtualExecution, VirtualVenue},
    task::{FactorCheckpointRecovery, check_binding},
};
use crate::{OnlyAlphaRuntime, durability::TradingBinding};
use onlyalpha_domain::identifiers::OnlyInstrumentId;

impl OnlyAlphaRuntime {
    pub fn sim<P, S, O, V>(
        &self,
        binding: &TradingBinding,
        instruments: Vec<OnlyInstrumentId>,
        factors: Vec<NamedFactorExpr>,
        mut source: P,
        strategy: S,
        mut execution: VirtualExecution<O, V>,
    ) -> Result<TradingTask<VirtualEvents<P>, S, VirtualExecution<O, V>>>
    where
        P: TradingEventPort,
        S: StrategyPort,
        O: DurableEconomicOwner,
        V: VirtualVenue<O>,
    {
        check_binding(binding, execution.binding(), "SIM", execution.scope())?;
        if execution.owner().portfolio_binding() != binding.portfolio() {
            return Err(super::error("TRADING_PORTFOLIO_BINDING"));
        }
        let mut engine = self.trading_engine(instruments, factors)?.bind_portfolio(
            &strategy,
            binding.configuration(),
            binding.portfolio(),
        )?;
        if binding.portfolio().is_some() {
            let recovery = execution.recover_sim_portfolio_input().and_then(|seal| {
                if let Some(seal) = seal {
                    source.resume_after(&seal.start.source)?;
                    engine.restore_checkpoint_record(&seal.checkpoint, Some(&seal.position))?;
                }
                Ok(())
            });
            if recovery.is_err() {
                engine.recovery_only = true;
            }
        }
        Ok(TradingTask::new(
            engine,
            VirtualEvents::new(source),
            strategy,
            execution,
            0,
            FactorCheckpointRecovery::HostPositioned,
            |source, engine, _, execution| source.next(engine, execution),
        ))
    }
}
