//! 按冻结的信号图执行策略决策并核验执行证据。
mod execution;
mod finite;
mod model;
mod program_nodes;
mod recovery;
pub use execution::Executor;
pub use finite::{CompletedResearch, ResearchRun, SignalExecution};
pub use model::*;
pub use program_nodes::ProgramNodes;
