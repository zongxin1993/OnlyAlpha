//! Calculation definitions and pure scoped execution ownership.
//! No algorithm, transport, readiness inference or official Runtime admission.
//! Internal Definition3 is separate from the current Product2 wire reader.
//! Neither a source read nor the component registry grants official Runtime admission.
mod definition;
mod execution;
mod graph;
mod parameters;
mod readiness;
mod record;
mod registry;
mod state;
pub use definition::{Definition, TypeDefinition, TypeReference};
pub use execution::{ExecutionBinding, ExecutionCursor, MAX_BATCH, PreparedBatch};
pub use graph::Graph;
pub use registry::{Backend, Registration, Registry};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalculationError(String);
impl std::fmt::Display for CalculationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for CalculationError {}
pub type Result<T> = std::result::Result<T, CalculationError>;

pub use readiness::{ReadinessBarrier, ReadinessPlan, ReadinessRequirement, ReadinessStatus};
pub use state::{
    CalculationSnapshot, CalculationState, InputPosition, StateOutcome, normalize_result_outputs,
};

#[cfg(test)]
#[path = "tests/ad_reference.rs"]
mod ad_reference;

#[cfg(test)]
#[path = "tests/adosc_reference.rs"]
mod adosc_reference;

#[cfg(test)]
#[path = "tests/adr_efi_reference.rs"]
mod adr_efi_reference;

#[cfg(test)]
#[path = "tests/aroon_reference.rs"]
mod aroon_reference;

#[cfg(test)]
#[path = "tests/average_true_range_reference.rs"]
mod average_true_range_reference;

#[cfg(test)]
#[path = "tests/cksp_reference.rs"]
mod cksp_reference;

#[cfg(test)]
#[path = "tests/bar_strength_reference.rs"]
mod bar_strength_reference;

#[cfg(test)]
#[path = "tests/coppock_reference.rs"]
mod coppock_reference;

#[cfg(test)]
#[path = "tests/dpo_eri_reference.rs"]
mod dpo_eri_reference;

#[cfg(test)]
#[path = "tests/factor_assets.rs"]
mod factor_assets;

#[cfg(test)]
#[path = "tests/factor_expression_baseline.rs"]
mod factor_expression_baseline;

#[cfg(test)]
#[path = "tests/factor_group.rs"]
mod factor_group;

#[cfg(test)]
#[path = "tests/factor_outputs.rs"]
mod factor_outputs;

#[cfg(test)]
#[path = "tests/panel_membership.rs"]
mod panel_membership;

#[cfg(test)]
#[path = "tests/fractal_reference.rs"]
mod fractal_reference;

#[cfg(test)]
#[path = "tests/ichimoku_reference.rs"]
mod ichimoku_reference;

#[cfg(test)]
#[path = "tests/imi_reference.rs"]
mod imi_reference;

#[cfg(test)]
#[path = "tests/kc_reference.rs"]
mod kc_reference;

#[cfg(test)]
#[path = "tests/kst_reference.rs"]
mod kst_reference;

#[cfg(test)]
#[path = "tests/lagged_momentum_reference.rs"]
mod lagged_momentum_reference;

#[cfg(test)]
#[path = "tests/macdfix_reference.rs"]
mod macdfix_reference;

#[cfg(test)]
#[path = "tests/rolling_price_range_reference.rs"]
mod rolling_price_range_reference;

#[cfg(test)]
#[path = "tests/moving_average_convergence_divergence_reference.rs"]
mod moving_average_convergence_divergence_reference;

#[cfg(test)]
#[path = "tests/marketfi_reference.rs"]
mod marketfi_reference;

#[cfg(test)]
#[path = "tests/support/talib_assets.rs"]
mod talib_assets;

#[cfg(test)]
#[path = "tests/support/talib_case_support.rs"]
mod talib_case_support;

#[cfg(test)]
#[path = "tests/sma_oscillators_reference.rs"]
mod sma_oscillators_reference;

#[cfg(test)]
#[path = "tests/swak_reference.rs"]
mod swak_reference;

#[cfg(test)]
#[path = "tests/swak_high_pass_reference.rs"]
mod swak_high_pass_reference;

#[cfg(test)]
#[path = "tests/swak_bp_reference.rs"]
mod swak_bp_reference;

#[cfg(test)]
#[path = "tests/talib_factor_assets.rs"]
mod talib_factor_assets;

#[cfg(test)]
#[path = "tests/talib_factor_reference.rs"]
mod talib_factor_reference;

#[cfg(test)]
#[path = "tests/true_range_reference.rs"]
mod true_range_reference;

#[cfg(test)]
#[path = "tests/vhf_reference.rs"]
mod vhf_reference;

#[cfg(test)]
#[path = "tests/wad_reference.rs"]
mod wad_reference;

pub mod factor_expr;
pub mod finite_input;
mod implementation_artifact;
pub mod native_operators;
pub mod product;
pub use implementation_artifact::ImplementationArtifact;
