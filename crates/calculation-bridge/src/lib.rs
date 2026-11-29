//! Gateway bindings, algorithm transport and the native strategy node adapter.
mod process;
pub use process::{
    Cancellation, ProcessControl, ProcessState, Result, Worker, WorkerError, serve_chart,
};

mod program_nodes;
pub use program_nodes::{ProgramFactor, ProgramNodes};

pub mod protocol;

/// Fingerprint the exact bytes of a private calculation artifact or record.
pub fn fingerprint(raw: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(raw)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
