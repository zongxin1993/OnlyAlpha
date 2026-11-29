//! 策略作者契约、冻结定义和执行证据。
pub mod callback;
pub mod definition;
mod execution;
mod finite;
mod model;
mod program_nodes;
mod recovery;
pub use execution::Executor;
pub use finite::{CompletedResearch, ResearchRun, SignalExecution};
pub use model::*;
pub use program_nodes::ProgramNodes;
