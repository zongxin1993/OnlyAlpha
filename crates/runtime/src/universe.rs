//! 将有序收盘事件与冻结日历、已可见指标装配成待发布的调池批次。

use onlyalpha_domain::time::OnlyTimestamp;
use onlyalpha_universe::{
    Observation, Reconstitution, ReconstitutionError, ReconstitutionInput, ReconstitutionSchedule,
    Universe, UniverseFilter,
};

use crate::OnlyAlphaRuntime;

pub struct UniverseReconstitution<'a> {
    pub pool_id: &'a str,
    pub source: &'a str,
    pub close: &'a OnlyTimestamp,
    pub known_at: &'a OnlyTimestamp,
    pub effective_at: &'a OnlyTimestamp,
    pub base: &'a Universe,
    pub previous: &'a Universe,
    pub observations: &'a [Observation],
}

impl OnlyAlphaRuntime {
    /// 使用事件的收盘时点匹配冻结调池计划。
    /// 返回值由装配方发布，重复请求使用相同批次身份。
    pub fn reconstitute_universe(
        &self,
        schedule: &ReconstitutionSchedule,
        filter: &UniverseFilter,
        input: UniverseReconstitution<'_>,
    ) -> Result<Vec<Reconstitution>, ReconstitutionError> {
        schedule
            .at(input.close)
            .iter()
            .map(|trigger| {
                filter.reconstitute(ReconstitutionInput {
                    pool_id: input.pool_id,
                    source: input.source,
                    trigger,
                    known_at: input.known_at,
                    effective_at: input.effective_at,
                    base: input.base,
                    previous: input.previous,
                    observations: input.observations,
                })
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "tests/universe_reconstitution.rs"]
mod tests;
