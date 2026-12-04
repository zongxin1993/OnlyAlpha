use super::{
    ExecutionPort, NamedFactorExpr, Result, StrategyPort, TradingEvent, TradingEventPort,
    TradingRunError, TradingTask,
    execution::{AuthorizedLiveGateway, DurableEconomicOwner, LiveExecution},
    task::{FactorCheckpointRecovery, check_binding},
};
use crate::{OnlyAlphaRuntime, durability::TradingBinding};
use onlyalpha_domain::identifiers::OnlyInstrumentId;

impl OnlyAlphaRuntime {
    pub fn live<P, S, O, G>(
        &self,
        binding: &TradingBinding,
        instruments: Vec<OnlyInstrumentId>,
        factors: Vec<NamedFactorExpr>,
        mut source: P,
        strategy: S,
        mut execution: LiveExecution<O, G>,
    ) -> Result<TradingTask<P, S, LiveExecution<O, G>>>
    where
        P: TradingEventPort,
        S: StrategyPort,
        O: DurableEconomicOwner,
        G: AuthorizedLiveGateway<O>,
    {
        check_binding(binding, execution.binding(), "LIVE", execution.scope())?;
        if execution.owner().portfolio_binding() != binding.portfolio()
            || (binding.portfolio().is_some() && !execution.requires_durable_input())
        {
            return Err(super::error("TRADING_PORTFOLIO_BINDING"));
        }
        let mut engine = self.trading_engine(instruments, factors)?.bind_portfolio(
            &strategy,
            binding.configuration(),
            binding.portfolio(),
        )?;
        let recovery = execution.recover_input().and_then(|seal| {
            if let Some(seal) = seal {
                if seal
                    .checkpoint
                    .get("factor_group")
                    .and_then(serde_json::Value::as_str)
                    != engine.factor_group.as_deref()
                {
                    return Err(super::error("TRADING_CHECKPOINT_GROUP_BINDING"));
                }
                source.resume_after(&seal.start.source)?;
                engine.restore_checkpoint_record(&seal.checkpoint, Some(&seal.position))?;
            }
            Ok(())
        });
        if recovery.is_err() {
            engine.recovery_only = true;
        }
        Ok(TradingTask::new(
            engine,
            source,
            strategy,
            execution,
            0,
            FactorCheckpointRecovery::HostPositioned,
            |source, _, _, execution| {
                let event = source.next_event().map_err(TradingRunError::Source)?;
                if execution.requires_durable_input()
                    && let Some(TradingEvent::Market(bar)) = &event
                {
                    source
                        .verify_market_input(bar)
                        .map_err(TradingRunError::Source)?;
                }
                Ok(event)
            },
        ))
    }
}
