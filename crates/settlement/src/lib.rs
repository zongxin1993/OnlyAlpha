//! Pure scoped cash-securities Settlement; Plugin policy and Runtime admission stay outside.
mod authority;
mod finite;
mod model;
mod spot;
pub use authority::Authority;
pub use model::{Error, Instruction, Maturity, compile, digest, resolve_schedule};

#[cfg(test)]
#[path = "tests/spot_instructions.rs"]
mod spot_instructions;
