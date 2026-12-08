//! Instruction-driven canonical collateral state. Rates and external effects stay outside this library.
mod manager;
mod model;
pub use manager::{Effect, Manager};
pub use model::{Error, digest};

#[cfg(test)]
#[path = "tests/linear_net_release.rs"]
mod linear_net_release;
