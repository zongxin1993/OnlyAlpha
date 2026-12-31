//! 分钟模型只接受与原始准备逐项相符的受信输入。复核端从同一组字节独立构造 Runtime。
use crate::{
    admission::{exact_fields, minute_callback},
    runtime_generation::{Error, MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE, RuntimeGenerations},
    storage::uuid4,
};
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar, time::OnlyTimestamp};
use onlyalpha_json::{Value, json};
use onlyalpha_runtime::trading::backtest::{
    MinuteReplay, PagedMinuteReplay, SingleInstrumentReplay, Source,
};
use onlyalpha_wasm_host::is_valid_sha256_hex;

pub(crate) mod calculation;
pub(crate) mod market_memory;
pub(crate) mod pages;

// 独立按分钟网格和 i64 纳秒时间表示核对。内存额度及传输边界按实际分段核算。
pub(super) const MAX_ROWS: usize = (i64::MAX / 60_000_000_000) as usize;

type Result<T> = std::result::Result<T, Error>;
fn check(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::WorkBindingConflict)
}
fn text(v: &Value) -> Result<&str> {
    v.as_str().filter(|s| !s.is_empty()).ok_or(Error::Invalid)
}
fn hash(v: &Value) -> String {
    onlyalpha_domain::execution_history::record_digest(v)
}
pub(super) fn selected(input: &Value) -> bool {
    matches!(
        input["release"]["profile"].as_str(),
        Some(MINUTE_SPOT_PROFILE | MINUTE_USDM_PROFILE)
    )
}

pub(crate) fn decode_bars<'a>(
    raw: &'a Value,
    count: usize,
    original: Option<&str>,
) -> Result<impl Iterator<Item = Result<OnlyBar>> + 'a> {
    let rows = pages::rows(raw.as_array().ok_or(Error::Invalid)?, count, original)
        .map_err(|_| Error::Corrupt)?;
    Ok(rows.map(decode_bar))
}

fn decode_bar(row: std::result::Result<Value, String>) -> Result<OnlyBar> {
    let row = row.map_err(|_| Error::Corrupt)?;
    let bar = OnlyBar::from_record(&row).map_err(|_| Error::Invalid)?;
    check(bar.to_record() == row)?;
    Ok(bar)
}
pub(crate) fn bar_count(input: &Value) -> Option<usize> {
    let count = usize::try_from(input["minute"]["dataset"]["bar_count"].as_u64()?).ok()?;
    ((3..=MAX_ROWS).contains(&count)
        && input["bars"].as_array()?.len() == count.div_ceil(pages::WIDTH))
    .then_some(count)
}

#[cfg(test)]
pub(crate) fn retained(input: &Value) -> Result<(Value, Box<dyn MinuteReplay + '_>)> {
    let references = &input["minute"]["references"];
    let (mut calculation, replay) = retained_with_references(input, references, None)?;
    calculation["references"] = references.clone();
    Ok((calculation, replay))
}

// 已发布证据只按原冻结绑定读取，不查询当前激活的修订或规则。
// 行情页在持有者之间移动。回放游标只借成交柱，参考页由执行配置独占。
pub(crate) fn retained_with_references<'a>(
    input: &'a Value,
    references: &Value,
    pending: Option<crate::memory::MemoryReservation>,
) -> Result<(Value, Box<dyn MinuteReplay + 'a>)> {
    let release = &input["release"];
    let minute = &input["minute"];
    exact_fields(minute, &["dataset", "references", "data_version", "model"])
        .map_err(|_| Error::Invalid)?;
    let dataset = &minute["dataset"];
    let source = &dataset["selection"];
    let profile = text(&release["profile"])?;
    let model = &minute["model"];
    let start = source["start_ns"].as_i64().ok_or(Error::Invalid)?;
    let end = source["end_ns"].as_i64().ok_or(Error::Invalid)?;
    let count = bar_count(input).ok_or(Error::Invalid)?;
    check(
        start >= 0
            && start % 60_000_000_000 == 0
            && end > start
            && end.checked_sub(start)
                == i64::try_from(count)
                    .ok()
                    .and_then(|n| n.checked_mul(60_000_000_000))
            && input["start_ns"] == start
            && input["end_ns"] == end
            && dataset["profile"] == profile
            && dataset["market"] == release["market"]
            && model["profile"] == profile
            && crate::runtime_generation::permits_minute_callback(release, &model["entry_point"])
            && input["validation"]["bar_count"] == count
            && release["model_sha256"] == hash(&release["model"])
            && model["policy"]["instrument_id"] == source["instrument_id"]
            && model["market"] == release["market"]
            && dataset.get("source_rules") == model.get("source_rules")
            && input["validation"]["rule_binding"]
                == crate::runtime_generation::minute_rule_binding(
                    &release["market_rule"],
                    model,
                    start,
                    end,
                )?
            && *model
                == calculation::run_model(
                    profile,
                    &model["source_rules"],
                    &input["definition"],
                    Some(&model["initial_cash"]),
                    start,
                    end,
                )
                .map_err(|_| Error::Invalid)?
            && input["generation"] == release["runtime_generation_fingerprint"]
            && input["validation"]["release_manifest_fingerprint"]
                == release["release_manifest_fingerprint"]
            && input["validation"]["model_sha256"] == hash(model)
            && input["validation"]["bars_sha256"] == dataset["bars_fingerprint"]
            && input["validation"]["status"] == "PASSED"
            && input["validation"]["instrument"] == source["instrument_id"]
            && input["validation"]["start_ns"] == start
            && input["validation"]["end_ns"] == end
            && uuid4(text(&input["runtime_work_id"])?)
            && is_valid_sha256_hex(text(&input["strategy_revision"])?),
    )?;
    let memory = (profile == MINUTE_USDM_PROFILE)
        .then(|| market_memory::market_memory(&input["bars"], references, count, pending))
        .transpose()?;
    match profile {
        MINUTE_SPOT_PROFILE => check(
            release["market"] == "BINANCE_SPOT"
                && crate::market_source::spot_pair(text(&source["instrument_id"])?)
                && source["source_id"] == "binance.spot.market_data.live"
                && *references == json!({})
                && dataset.get("reference_seals").is_none(),
        )?,
        MINUTE_USDM_PROFILE => {
            check(
                release["market"] == "BINANCE_USDM"
                    && matches!(
                        model["entry_point"].as_str(),
                        Some(
                            crate::admission::USDM_MINUTE_ENTRY
                                | crate::admission::USDM_BLEND_ENTRY
                                | crate::admission::USDM_THRESHOLD_ENTRY
                                | crate::admission::USDM_DUAL_ENTRY
                                | crate::admission::USDM_CONDITIONAL_ENTRY
                                | crate::admission::USDM_MEAN_ENTRY
                        )
                    ),
            )?;
            crate::market_source::references::check_commitments(
                source,
                &dataset["reference_seals"],
                Some(references),
            )
            .map_err(|_| Error::Corrupt)?;
        }
        _ => return Err(Error::Invalid),
    }
    let revision_key = crate::market_source::replay_revision(source).map_err(|_| Error::Invalid)?;
    if source["kind"] == "RECORDED_RANGE" {
        check(minute["data_version"] == revision_key)?;
    }
    let replay = Source::new(
        &hash(source),
        text(&dataset["bars_fingerprint"])?,
        &hash(dataset),
        &revision_key,
        0,
        count as u64,
    )
    .map_err(|_| Error::Invalid)?;
    check(replay.record() == input["source"])?;
    check(!text(&minute["data_version"])?.trim().is_empty())?;
    let start_at = OnlyTimestamp::from_unix_nanos(start.into());
    let end_at = OnlyTimestamp::from_unix_nanos(end.into());
    let expected = text(&dataset["bars_fingerprint"])?;
    let invalid = |_| onlyalpha_runtime::Error("MINUTE_PAGE_BAR".into());
    let replay: Box<dyn MinuteReplay + '_> = if profile == MINUTE_USDM_PROFILE {
        let memory = memory.ok_or(Error::Invalid)?;
        let raw = &input["bars"];
        let pages = raw.as_array().ok_or(Error::Invalid)?;
        // 冻结按原序走完一次数据源，核对每页及完整数组摘要。重开只读相交的压缩页。
        let first = std::sync::Mutex::new(Some(decode_bars(raw, count, Some(expected))?));
        let read = move |page: usize| {
            let _memory = &memory;
            let begin = page * 1440;
            let end = (begin + 1440).min(count);
            let mut initial = first.lock().map_err(|_| invalid(Error::Corrupt))?;
            if let Some(rows) = initial.as_mut() {
                let result = rows.by_ref().take(end - begin).collect::<Result<Vec<_>>>();
                if end == count {
                    *initial = None;
                }
                return result.map_err(invalid);
            }
            drop(initial);
            pages::range(pages, count, begin..end)
                .map_err(|_| invalid(Error::Corrupt))?
                .map(decode_bar)
                .collect::<Result<Vec<_>>>()
                .map_err(invalid)
        };
        Box::new(
            PagedMinuteReplay::try_for_window(replay, read, &start_at, &end_at)
                .map_err(|_| Error::Corrupt)?,
        )
    } else {
        let bars = decode_bars(&input["bars"], count, Some(expected))?;
        Box::new(
            SingleInstrumentReplay::try_for_window(
                replay,
                bars.map(|row| row.map_err(invalid)),
                &start_at,
                &end_at,
            )
            .map_err(|_| Error::Corrupt)?,
        )
    };
    Ok((
        json!({"profile":profile,"artifact":release["artifact_sha256"],"factors":input["factors"],
        "bar_revision":revision_key,"start_ns":start,"end_ns":end,
        "data_version":text(&minute["data_version"])?,
        "references":null,"model":model,"definition":input["definition"],
        "source":input["source"],"run_id":input["runtime_work_id"],"generation":input["generation"]}),
        replay,
    ))
}

struct Original<'a> {
    bound: Value,
    calculation: Value,
    replay: Box<dyn MinuteReplay + 'a>,
}

fn restore<'a>(
    input: &'a Value,
    references: &Value,
    objects: [Vec<u8>; 4],
    image: &str,
    prepared: bool,
) -> Result<Original<'a>> {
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
    let (calculation, replay) = retained_with_references(input, references, None)?;
    check(calculation["artifact"] == image)?;
    let release = &input["release"];
    let model = RuntimeGenerations::restore_minute_market(
        release,
        objects,
        replay.as_ref(),
        &input["validation"],
        &calculation["model"],
    )?;
    check(model == calculation["model"])?;
    let bound = binding_with_references(&calculation, input, references);
    if prepared {
        check(input["binding"] == bound)?;
    }
    Ok(Original {
        bound,
        calculation,
        replay,
    })
}

#[cfg(test)]
pub(crate) fn binding(calculation: &Value, input: &Value) -> Value {
    binding_with_references(calculation, input, &calculation["references"])
}

pub(crate) fn binding_with_references(
    calculation: &Value,
    input: &Value,
    references: &Value,
) -> Value {
    let mut fields = calculation
        .as_object()
        .expect("validated minute header")
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect::<std::collections::BTreeMap<_, _>>();
    fields.insert("references", references);
    let digest = onlyalpha_domain::execution_history::record_object_digest(&fields);
    json!({"schema_version":1,"contract":"ONLYALPHA_MINUTE_EXECUTION_V1",
        "release":input["release"]["release_manifest_fingerprint"],"dataset":hash(&input["minute"]["dataset"]),
        "strategy_revision":input["strategy_revision"],"strategy_definition":hash(&input["definition"]),
        "execution":digest,"validation":hash(&input["validation"])})
}

pub(super) fn prepare(input: &Value, objects: [Vec<u8>; 4], image: &str) -> Result<Value> {
    // 尚未签发前验证父子进程共存峰值，容量失败交还准备端处理。
    drop(market_memory::handoff(input)?);
    Ok(restore(input, &input["minute"]["references"], objects, image, false)?.bound)
}
pub(super) fn validate(input: &Value, objects: [Vec<u8>; 4], image: &str) -> Result<Value> {
    let original = restore(input, &input["minute"]["references"], objects, image, true)?;
    let model = &original.calculation["model"];
    let calendar = calculation::calendar(text(&model["profile"])?).map_err(|_| Error::Invalid)?;
    let (strategy, factors) = minute_callback(
        text(&model["entry_point"])?,
        image,
        &input["definition"],
        &input["factors"],
        original.replay.as_ref(),
        &calendar,
    )
    .map_err(|_| Error::WorkBindingConflict)?;
    let expected = calculation::strategy(
        original.replay.as_ref(),
        &calendar,
        model,
        text(&input["definition"]["artifact_sha256"])?,
        &factors,
    )
    .map_err(|_| Error::Invalid)?;
    check(expected.to_record() == input["definition"])?;
    let initial = text(&model["initial_cash"])?
        .parse()
        .map_err(|_| Error::Invalid)?;
    super::spot::validate_minute(
        original.replay.as_ref(),
        &strategy,
        &factors,
        &initial,
        model,
    )
}

pub(super) fn compute(mut input: Value, objects: [Vec<u8>; 4], image: &str) -> Result<Value> {
    let references = input
        .pointer_mut("/minute/references")
        .ok_or(Error::Invalid)?
        .take();
    let Original {
        mut calculation,
        replay,
        ..
    } = restore(&input, &references, objects, image, true)?;
    calculation["references"] = references;
    let (result, source) =
        calculation::compute_verified(calculation, replay).map_err(|_| Error::RuleExecution)?;
    input["minute"]["references"] = source;
    envelope(input, result)
}

pub(crate) fn envelope(input: Value, mut result: Value) -> Result<Value> {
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
    let mut cause = json!({"contract":"ONLYALPHA_MINUTE_CAUSAL_V2"});
    cause["input"] = input;
    cause["evidence"] = evidence;
    result["causal_evidence"] = cause;
    result["schema_version"] = 1.into();
    Ok(result)
}
