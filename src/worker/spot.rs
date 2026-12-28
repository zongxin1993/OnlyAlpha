//! 同一冻结现货装配用于准备、计算和父进程复核。签发与执行权由控制宿主核验。
use crate::{
    admission::{MOVING_AVERAGE_ENTRY, exact_fields, registry_for_executable},
    runtime_generation::{Error, RuntimeGenerations},
    storage::sha256_hex,
};
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar, time::OnlyTimestamp};
use onlyalpha_json::{Value, json};
use onlyalpha_runtime::trading::backtest::{
    ExecutionBinding, NextOpenPolicy, SingleInstrumentReplay, Source,
};
use onlyalpha_wasm_host::{is_valid_sha256_hex, spot_market::SpotPolicy};

mod calculation;
mod economic_trace;
mod failure;
mod probe;
mod simulation;
mod validation;
pub(crate) use validation::validate_minute;

pub(super) const MAX_ROWS: usize = 1_440;
pub(crate) const PROBE_SIZE: usize = 2_281_310;
pub(crate) const PROBE_SHA256: &str =
    "cfedbbd9c01408d280376dd6710595ffcdb985eb8d9481422d7d51b444fec42b";

use calculation::{Computation, Result, Run, checked, text};
pub(super) use economic_trace::digest as economic_trace_digest;
pub(crate) use economic_trace::from_records as verify_economic_trace;
pub(super) use failure::ComputationFailure;
pub(crate) use probe::market_probe_bytes;
pub(super) use probe::probe;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use probe::verify_spot_probe;

impl Run {
    fn binding(&self, input: &Value, policy: &SpotPolicy) -> Result<Value> {
        let bound = self.bound(policy)?;
        let request = checked(bound.request(&self.factors))?;
        let spec = request.spec;
        let execution = checked(ExecutionBinding::new(
            &spec.configuration,
            &spec.policy_settings,
            spec.initial_ns,
            &spec.cluster,
            &policy.binding(),
            request.venue,
            self.replay.panel(),
        ))?;
        if spec.binding.record()["execution"] != execution.fingerprint() {
            return Err(Error::Corrupt);
        }
        // The publication revision and the strategy definition digest are
        // distinct identities. Runtime owns the latter inside the run.
        Ok(json!({
            "schema_version":1, "run":spec.binding.record(), "execution":execution.record(),
            "strategy_revision":input["strategy_revision"],
            "release_manifest_fingerprint":input["release"]["release_manifest_fingerprint"],
            "validation":input["validation"], "source":input["source"],
            "start_ns":input["start_ns"], "end_ns":input["end_ns"],
        }))
    }
}

fn restore(
    input: &Value,
    objects: [Vec<u8>; 4],
    image_sha: &str,
    prepared: bool,
) -> Result<(Run, SpotPolicy)> {
    let mut fields = vec![
        "release",
        "runtime_work_id",
        "generation",
        "strategy_revision",
        "definition",
        "factors",
        "source",
        "start_ns",
        "end_ns",
        "bars",
        "validation",
    ];
    if prepared {
        fields.push("binding");
    }
    checked(exact_fields(input, &fields))?;
    let release = &input["release"];
    if release["artifact_sha256"] != image_sha
        || input["generation"] != release["runtime_generation_fingerprint"]
        || !crate::storage::uuid4(text(input, "runtime_work_id")?)
        || !is_valid_sha256_hex(text(input, "strategy_revision")?)
    {
        return Err(Error::WorkBindingConflict);
    }
    let start = input["start_ns"].as_i64().ok_or(Error::Invalid)?;
    let end = input["end_ns"].as_i64().ok_or(Error::Invalid)?;
    let rows = input["bars"]
        .as_array()
        .filter(|rows| !rows.is_empty() && rows.len() <= MAX_ROWS)
        .ok_or(Error::Limit)?;
    if end.checked_sub(start) != Some(rows.len() as i64 * 60_000_000_000)
        || input["validation"]["start_ns"] != start
        || input["validation"]["end_ns"] != end
    {
        return Err(Error::Invalid);
    }
    let source = &input["source"];
    let source = checked(Source::new(
        text(source, "source")?,
        text(source, "snapshot")?,
        text(source, "dataset_binding")?,
        text(source, "data_version")?,
        0,
        rows.len() as u64,
    ))?;
    if source.record() != input["source"] {
        return Err(Error::Invalid);
    }
    let bars = rows
        .iter()
        .map(|row| {
            let bar = checked(OnlyBar::from_record(row))?;
            if bar.to_record() != *row {
                return Err(Error::Invalid);
            }
            Ok(bar)
        })
        .collect::<Result<Vec<_>>>()?;
    let market =
        RuntimeGenerations::restore_backtest_market(release, objects, &bars, &input["validation"])?;
    let replay = checked(SingleInstrumentReplay::new_for_window(
        source,
        bars,
        &OnlyTimestamp::from_unix_nanos(start.into()),
        &OnlyTimestamp::from_unix_nanos(end.into()),
    ))?;
    let (run, policy) = Run::assemble(input, market, replay, &release["simulation"], image_sha)?;
    if prepared && run.binding(input, &policy)? != input["binding"] {
        return Err(Error::WorkBindingConflict);
    }
    Ok((run, policy))
}

/// The original preparation pins this binding beside the admitted input.
pub(crate) fn prepare(input: &Value, objects: [Vec<u8>; 4], image_sha: &str) -> Result<Value> {
    if super::minute::selected(input) {
        return super::minute::prepare(input, objects, image_sha);
    }
    let (run, policy) = restore(input, objects, image_sha, false)?;
    run.binding(input, &policy)
}

/// 验证和交易重开同一份回调、行情、市场组件及运行绑定。
pub(crate) fn validate(input: &Value, objects: [Vec<u8>; 4], image_sha: &str) -> Result<Value> {
    if super::minute::selected(input) {
        return super::minute::validate(input, objects, image_sha);
    }
    let (run, policy) = restore(input, objects, image_sha, true)?;
    run.validate(&policy)
}

pub(super) fn compute(
    input: &Value,
    objects: [Vec<u8>; 4],
    image_sha: &str,
) -> Computation<onlyalpha_runtime::trading::backtest::CompletedCallbackBacktest> {
    let (run, policy) = restore(input, objects, image_sha, true)?;
    run.complete(policy)
}
