#[cfg(all(
    feature = "worker-launch-diagnostic",
    feature = "worker-completion-diagnostic"
))]
compile_error!("Worker diagnostics are mutually exclusive");
#[cfg(all(
    any(
        feature = "worker-launch-diagnostic",
        feature = "worker-completion-diagnostic"
    ),
    not(all(
        any(target_arch = "aarch64", target_arch = "x86_64"),
        target_os = "linux",
        target_env = "musl"
    ))
))]
compile_error!(
    "Worker diagnostics require aarch64-unknown-linux-musl or x86_64-unknown-linux-musl"
);

pub mod admission;
pub mod factor_build;
pub mod factor_confirmation;
pub mod http;
mod integration;
pub mod market_source;
mod memory;
pub mod publication;
pub mod research_dataset;
pub(crate) mod research_novelty;
pub mod runtime_generation;
pub mod storage;
pub mod worker;
