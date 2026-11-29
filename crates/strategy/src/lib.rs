//! Deterministic Strategy component and current public source values.
//! Source consistency proves no frozen publication or official Runtime admission.
mod admission;
mod execution;
mod finite;
mod model;
mod program_nodes;
mod recovery;
pub use execution::Executor;
pub use finite::{CompletedResearch, ResearchRun, SignalExecution};
pub use model::*;
pub use program_nodes::ProgramNodes;

mod source;
pub use source::{SourceError, SourceRevision};
