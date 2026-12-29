//! 分钟模型只接受与原始准备逐项相符的受信输入。复核端从同一组字节独立构造 Runtime。
use crate::{
    admission::{exact_fields, minute_callback},
    runtime_generation::{Error, MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE, RuntimeGenerations},
    storage::{sha256_hex, uuid4},
};
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar, time::OnlyTimestamp};
use onlyalpha_json::{Value, compact_bytes, json};
use onlyalpha_runtime::trading::backtest::{SingleInstrumentReplay, Source};
use onlyalpha_wasm_host::is_valid_sha256_hex;

pub(crate) mod calculation;

type Result<T> = std::result::Result<T, Error>;
fn check(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::WorkBindingConflict)
}
fn text(v: &Value) -> Result<&str> {
    v.as_str().filter(|s| !s.is_empty()).ok_or(Error::Invalid)
}
fn hash(v: &Value) -> String {
    sha256_hex(&compact_bytes(v))
}
pub(super) fn selected(input: &Value) -> bool {
    matches!(
        input["release"]["profile"].as_str(),
        Some(MINUTE_SPOT_PROFILE | MINUTE_USDM_PROFILE)
    )
}

// This conversion is also used for verification of a retained publication.
// Do not look up the current provider, callback or active release here.
pub(crate) fn retained(input: &Value) -> Result<Value> {
    let release = &input["release"];
    let minute = &input["minute"];
    exact_fields(minute, &["dataset", "references", "data_version"]).map_err(|_| Error::Invalid)?;
    let dataset = &minute["dataset"];
    let source = &dataset["selection"];
    let profile = RuntimeGenerations::retained_minute_profile(release)?;
    let model = &release["model"];
    let start = source["start_ns"].as_i64().ok_or(Error::Invalid)?;
    let end = source["end_ns"].as_i64().ok_or(Error::Invalid)?;
    let rows = input["bars"].as_array().ok_or(Error::Invalid)?;
    check(
        start >= 0
            && start % 86_400_000_000_000 == 0
            && end.checked_sub(start) == Some(86_400_000_000_000)
            && input["start_ns"] == start
            && input["end_ns"] == end
            && rows.len() == 1440
            && dataset["profile"] == profile
            && dataset["market"] == release["market"]
            && model["profile"] == profile
            && dataset["bars_fingerprint"] == hash(&input["bars"])
            && dataset["bar_count"] == rows.len()
            && input["generation"] == release["runtime_generation_fingerprint"]
            && input["validation"]["release_manifest_fingerprint"]
                == release["release_manifest_fingerprint"]
            && input["validation"]["model_sha256"] == release["model_sha256"]
            && input["validation"]["bars_sha256"] == dataset["bars_fingerprint"]
            && input["validation"]["status"] == "PASSED"
            && input["validation"]["instrument"] == source["instrument_id"]
            && input["validation"]["start_ns"] == start
            && input["validation"]["end_ns"] == end
            && uuid4(text(&input["runtime_work_id"])?)
            && is_valid_sha256_hex(text(&input["strategy_revision"])?),
    )?;
    match profile {
        MINUTE_SPOT_PROFILE => check(
            release["market"] == "BINANCE_SPOT"
                && source["instrument_id"] == "BTCUSDT.BINANCE"
                && source["source_id"] == "binance.spot.market_data.live"
                && model["entry_point"] == crate::admission::SPOT_MINUTE_ENTRY
                && minute["references"] == json!({})
                && dataset.get("reference_seals").is_none(),
        )?,
        MINUTE_USDM_PROFILE => {
            check(
                release["market"] == "BINANCE_USDM"
                    && model["entry_point"] == crate::admission::USDM_MINUTE_ENTRY,
            )?;
            crate::market_source::references::check_commitments(
                source,
                &dataset["reference_seals"],
                Some(&minute["references"]),
            )
            .map_err(|_| Error::Corrupt)?;
        }
        _ => return Err(Error::Invalid),
    }
    let replay = Source::new(
        &hash(source),
        text(&dataset["bars_fingerprint"])?,
        &hash(dataset),
        text(&source["market_data_revision_fingerprint"])?,
        0,
        rows.len() as u64,
    )
    .map_err(|_| Error::Invalid)?;
    check(replay.record() == input["source"])?;
    let close = rows
        .iter()
        .map(|bar| text(&bar["close"]["value"]))
        .collect::<Result<Vec<_>>>()?;
    let revision = text(&input["factors"]["close"]["revision"])?;
    check(
        is_valid_sha256_hex(revision)
            && input["factors"] == json!({"close":{"revision":revision,"expression":"$close"}}),
    )?;
    Ok(
        json!({"profile":profile,"artifact":release["artifact_sha256"],"factor_revision":revision,
        "bar_revision":source["market_data_revision_fingerprint"],"start_ns":start,"end_ns":end,
        "data_version":text(&minute["data_version"])?,"close":close,"bars":input["bars"],
        "references":minute["references"],"model":model,"definition":input["definition"],
        "source":input["source"],"run_id":input["runtime_work_id"],"generation":input["generation"]}),
    )
}

struct Original {
    bound: Value,
    calculation: Value,
    replay: SingleInstrumentReplay,
}

fn restore(input: &Value, objects: [Vec<u8>; 4], image: &str, prepared: bool) -> Result<Original> {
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
        "minute",
    ];
    if prepared {
        fields.push("binding");
    }
    exact_fields(input, &fields).map_err(|_| Error::Invalid)?;
    let calculation = retained(input)?;
    check(calculation["artifact"] == image)?;
    let bars = input["bars"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .map(|row| {
            let bar = OnlyBar::from_record(row).map_err(|_| Error::Invalid)?;
            check(bar.to_record() == *row)?;
            Ok(bar)
        })
        .collect::<Result<Vec<_>>>()?;
    let release = &input["release"];
    let model =
        RuntimeGenerations::restore_minute_market(release, objects, &bars, &input["validation"])?;
    check(model == calculation["model"])?;
    let dataset = &input["minute"]["dataset"];
    let source = Source::new(
        &hash(&dataset["selection"]),
        text(&dataset["bars_fingerprint"])?,
        &hash(dataset),
        text(&calculation["bar_revision"])?,
        0,
        bars.len() as u64,
    )
    .map_err(|_| Error::Invalid)?;
    let time = |k: &str| {
        calculation[k]
            .as_i64()
            .map(|n| OnlyTimestamp::from_unix_nanos(n.into()))
            .ok_or(Error::Invalid)
    };
    let replay =
        SingleInstrumentReplay::new_for_window(source, bars, &time("start_ns")?, &time("end_ns")?)
            .map_err(|_| Error::Invalid)?;
    let bound = binding(&calculation, input);
    if prepared {
        check(input["binding"] == bound)?;
    }
    Ok(Original {
        bound,
        calculation,
        replay,
    })
}

pub(crate) fn binding(calculation: &Value, input: &Value) -> Value {
    let (version, contract) = if calculation["profile"] == MINUTE_USDM_PROFILE {
        (2, "ONLYALPHA_MINUTE_EXECUTION_V2")
    } else {
        (1, "ONLYALPHA_MINUTE_EXECUTION_V1")
    };
    json!({"schema_version":version,"contract":contract,
        "release":input["release"]["release_manifest_fingerprint"],"dataset":hash(&input["minute"]["dataset"]),
        "strategy_revision":input["strategy_revision"],"strategy_definition":hash(&input["definition"]),
        "execution":hash(calculation),"validation":hash(&input["validation"])})
}

pub(super) fn prepare(input: &Value, objects: [Vec<u8>; 4], image: &str) -> Result<Value> {
    Ok(restore(input, objects, image, false)?.bound)
}
pub(super) fn validate(input: &Value, objects: [Vec<u8>; 4], image: &str) -> Result<Value> {
    let original = restore(input, objects, image, true)?;
    let model = &original.calculation["model"];
    let calendar = calculation::calendar(text(&model["profile"])?).map_err(|_| Error::Invalid)?;
    let (strategy, factors) = minute_callback(
        text(&model["entry_point"])?,
        image,
        &input["definition"],
        &input["factors"],
        &original.replay,
        &calendar,
    )
    .map_err(|_| Error::WorkBindingConflict)?;
    let expected = calculation::strategy(
        &original.replay,
        &calendar,
        model,
        text(&input["definition"]["artifact_sha256"])?,
        &factors[0],
    )
    .map_err(|_| Error::Invalid)?;
    check(expected.to_record() == input["definition"])?;
    let initial = text(&model["initial_cash"])?
        .parse()
        .map_err(|_| Error::Invalid)?;
    super::spot::validate_minute(&original.replay, &strategy, &factors, &initial)
}

pub(super) fn compute(input: &Value, objects: [Vec<u8>; 4], image: &str) -> Result<Value> {
    let original = restore(input, objects, image, true)?;
    let mut result =
        calculation::compute(&original.calculation).map_err(|_| Error::RuleExecution)?;
    exact_fields(
        &result,
        &[
            "economic_result",
            "execution_facts",
            "close_curve",
            "causal_evidence",
        ],
    )
    .map_err(|_| Error::Corrupt)?;
    let evidence = result["causal_evidence"].take();
    result["causal_evidence"] =
        json!({"contract":"ONLYALPHA_MINUTE_CAUSAL_V1","input":input,"evidence":evidence});
    result["schema_version"] = 1.into();
    Ok(result)
}
