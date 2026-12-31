//! The private authoring owner for native single-instrument callback revisions.

use onlyalpha_json::{Value, json, parse_record};
use onlyalpha_strategy::{
    callback::{
        InstrumentStrategy, NativeInstrumentEntry, NativeInstrumentRegistry, StrategyParameter,
    },
    definition::{CALLBACK_WIT_VERSION, StrategyDefinition, StrategyInputBinding},
};
use std::{collections::BTreeMap, sync::OnceLock};
use tokio_postgres::Transaction;

use super::{
    AdmissionError as Error, AdmissionService, AuthenticatedSubject, CommandId,
    backtest::{pin, text},
    exact_fields,
    operator::parse_parameters,
    research::semantic_root,
};
use crate::{
    factor_build::{BuildError, PreparedBuild, ReadyFactorBinding, executable_fingerprint},
    factor_confirmation::{FactorConfirmationError, load_confirmed_publication},
    runtime_generation::{RuntimeGenerations, describe_native_runtime},
    storage::{
        AuthoritySession, AuthorityTransaction, PostgresSettings, canonical, insert_command,
        insert_receipt, read_ready_factors, sha256_hex, stamp,
    },
};

// 两个入口都接收策略公开表示。按条款路径比较，保留有序子组的索引和显式缺失。
pub(super) fn configuration_changes(left: &Value, right: &Value) -> Value {
    fn leaves(path: String, v: &Value, out: &mut BTreeMap<String, String>) {
        match v {
            Value::Object(fields) => {
                for (key, child) in fields {
                    leaves(format!("{path}.{key}"), child, out);
                }
            }
            Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    leaves(format!("{path}[{i}]"), child, out);
                }
            }
            Value::Null => {}
            _ => {
                out.insert(
                    path,
                    v.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| onlyalpha_json::compact_text(v)),
                );
            }
        }
    }
    let flatten = |params: &Value| {
        let mut result = BTreeMap::new();
        leaves("conditions".into(), &params["conditions"], &mut result);
        result
    };
    let (a, b) = (flatten(left), flatten(right));
    let mut conditions = Vec::new();
    for path in a
        .keys()
        .chain(b.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        if a.get(path) != b.get(path) {
            conditions.push(json!({"path":path,"left":a.get(path),"right":b.get(path)}));
        }
    }
    let size = |p: &Value| {
        p.get("target_quantity")
            .or_else(|| p.get("quantity"))
            .cloned()
    };
    let (x, y) = (size(left), size(right));
    let management = onlyalpha_strategy::management::PARAMETERS
        .into_iter()
        .filter(|&k| left[k] != right[k])
        .map(|k| json!({"path":k,"left":left[k]["integer"],"right":right[k]["integer"]}))
        .collect::<Vec<_>>();
    json!({"conditions":conditions,"management":management,"size_changed":x!=y,"left_size":x,"right_size":y})
}

#[cfg(test)]
#[test]
fn diff_keeps_nested_clause_paths_and_sizing_units() {
    let a = json!({"target_quantity":{"decimal":"1"},"conditions":{"entry":{"items":[{"items":[{"op":"GT"}]}]}}});
    let b = json!({"quantity":{"notional":"1"},"conditions":{"entry":{"items":[{"items":[{"op":"GE"}]}],"confirm_bars":2}}});
    let result = configuration_changes(&a, &b);
    assert_eq!(
        result["conditions"],
        json!([
            {"path":"conditions.entry.confirm_bars","left":null,"right":"2"},
            {"path":"conditions.entry.items[0].items[0].op","left":"GT","right":"GE"}
        ])
    );
    assert_eq!(result["size_changed"], true);
    assert_eq!(result["right_size"]["notional"], "1");
}

pub(super) mod editor;
mod history;
mod product;
pub(crate) mod templates;
pub(super) use product::{author_strategy, public_parameters};
pub(crate) use product::{
    strategy_requirements, validate_research_strategy, validate_strategy_plan,
};
mod manual;
mod minute;
mod weighted;
#[cfg(test)]
pub(crate) use minute::official_signals;
pub(super) use weighted::nodes as blend_nodes;
pub(crate) use weighted::{blend_value, blend_weights};
pub(super) use weighted::{bound_aliases, verify_blend_instrument};
#[path = "../../examples/strategy/conditional_spot_strategy.rs"]
mod conditional_spot_strategy;
#[path = "../../examples/strategy/conditional_usdm_strategy.rs"]
mod conditional_usdm_strategy;
#[path = "../../examples/strategy/dual_spot_strategy.rs"]
mod dual_spot_strategy;
#[path = "../../examples/strategy/dual_usdm_strategy.rs"]
mod dual_usdm_strategy;
#[path = "../../examples/strategy/minute_round_trip.rs"]
mod minute_round_trip;
#[path = "../../examples/strategy/moving_average_strategy.rs"]
mod moving_average_strategy;
#[path = "../../examples/strategy/moving_average_usdm_strategy.rs"]
mod moving_average_usdm_strategy;
#[path = "../../examples/strategy/threshold_spot_strategy.rs"]
mod threshold_spot_strategy;
#[path = "../../examples/strategy/threshold_usdm_strategy.rs"]
mod threshold_usdm_strategy;
#[path = "../../examples/strategy/weighted_spot_strategy.rs"]
mod weighted_spot_strategy;
#[path = "../../examples/strategy/weighted_usdm_strategy.rs"]
mod weighted_usdm_strategy;
pub(crate) use manual::{ManualStrategy, historical_strategy, manual_strategy};
pub(crate) use minute::{frozen_atr, minute_callback, minute_factors};

use history::original_revision;
use moving_average_strategy::MovingAverageStrategy;
pub(crate) const MOVING_AVERAGE_ENTRY: &str = MovingAverageStrategy::ENTRY_POINT;
pub(crate) const USDM_MEAN_ENTRY: &str =
    moving_average_usdm_strategy::MovingAverageUsdmStrategy::ENTRY_POINT;
pub(crate) fn is_average(entry: &str) -> bool {
    matches!(entry, MOVING_AVERAGE_ENTRY | USDM_MEAN_ENTRY)
}
pub(crate) const SPOT_MINUTE_ENTRY: &str = minute_round_trip::SpotRoundTrip::ENTRY_POINT;
pub(crate) const USDM_MINUTE_ENTRY: &str = minute_round_trip::UsdmDayLong::ENTRY_POINT;
pub(crate) const SPOT_BLEND_ENTRY: &str = weighted_spot_strategy::WeightedSpotStrategy::ENTRY_POINT;
pub(crate) const USDM_BLEND_ENTRY: &str = weighted_usdm_strategy::WeightedUsdmStrategy::ENTRY_POINT;

pub(crate) const SPOT_THRESHOLD_ENTRY: &str =
    threshold_spot_strategy::ThresholdSpotStrategy::ENTRY_POINT;
pub(crate) const USDM_THRESHOLD_ENTRY: &str =
    threshold_usdm_strategy::ThresholdUsdmStrategy::ENTRY_POINT;

pub(crate) const SPOT_DUAL_ENTRY: &str = dual_spot_strategy::DualSpotStrategy::ENTRY_POINT;
pub(crate) const USDM_DUAL_ENTRY: &str = dual_usdm_strategy::DualUsdmStrategy::ENTRY_POINT;

pub(crate) const SPOT_CONDITIONAL_ENTRY: &str =
    conditional_spot_strategy::ConditionalSpotStrategy::ENTRY_POINT;
pub(crate) const USDM_CONDITIONAL_ENTRY: &str =
    conditional_usdm_strategy::ConditionalUsdmStrategy::ENTRY_POINT;
pub(crate) fn is_conditional(entry: &str) -> bool {
    matches!(entry, SPOT_CONDITIONAL_ENTRY | USDM_CONDITIONAL_ENTRY)
}
pub(crate) fn is_dual(entry: &str) -> bool {
    matches!(entry, SPOT_DUAL_ENTRY | USDM_DUAL_ENTRY)
}

pub(crate) fn is_threshold(entry: &str) -> bool {
    matches!(entry, SPOT_THRESHOLD_ENTRY | USDM_THRESHOLD_ENTRY)
}

pub(super) fn is_blend(entry: &str) -> bool {
    matches!(entry, SPOT_BLEND_ENTRY | USDM_BLEND_ENTRY)
}
const SAVE: &str = "SAVE_PRIVATE_STRATEGY_DRAFT";
const PUBLISH: &str = "PUBLISH_PRIVATE_STRATEGY_REVISION";
const OUTCOME: &str = "PRIVATE_STRATEGY_AUTHORING";
const LIMIT: usize = 256 * 1024;
pub(super) const MANUAL_RECORD_LIMIT: usize = 256 * 1024;
type Result<T> = std::result::Result<T, Error>;

pub(super) fn market_input(
    entry: &str,
    market: &str,
    instrument: &str,
) -> Result<StrategyInputBinding> {
    use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
    use onlyalpha_domain::market::OnlyBarSemantic;
    use onlyalpha_runtime::trading::backtest::single_instrument_input_binding;
    let profile = match (entry, market) {
        (
            MOVING_AVERAGE_ENTRY
            | SPOT_MINUTE_ENTRY
            | SPOT_BLEND_ENTRY
            | SPOT_THRESHOLD_ENTRY
            | SPOT_DUAL_ENTRY
            | SPOT_CONDITIONAL_ENTRY,
            "SPOT",
        ) if crate::market_source::spot_pair(instrument) => MINUTE_SPOT_PROFILE,
        (
            USDM_MINUTE_ENTRY
            | USDM_BLEND_ENTRY
            | USDM_THRESHOLD_ENTRY
            | USDM_DUAL_ENTRY
            | USDM_CONDITIONAL_ENTRY
            | USDM_MEAN_ENTRY,
            "USDM",
        ) if instrument == crate::integration::USDM_INSTRUMENT => MINUTE_USDM_PROFILE,
        _ => return Err(Error::Conflict),
    };
    single_instrument_input_binding(
        &instrument.parse().map_err(|_| Error::Corrupt)?,
        &OnlyBarSemantic::fixed_duration(1.into(), None).map_err(|_| Error::Corrupt)?,
        &crate::worker::minute::calculation::calendar(profile).map_err(|_| Error::Corrupt)?,
    )
    .map_err(|_| Error::Corrupt)
}

struct NativeCallback {
    registry: &'static NativeInstrumentRegistry,
    installed: Value,
}

pub(super) fn callback_factors(entry: &str) -> Result<&'static [&'static str]> {
    match entry {
        MOVING_AVERAGE_ENTRY => Ok(MovingAverageStrategy::FACTORS),
        USDM_MEAN_ENTRY => Ok(moving_average_usdm_strategy::MovingAverageUsdmStrategy::FACTORS),
        SPOT_DUAL_ENTRY => Ok(dual_spot_strategy::DualSpotStrategy::FACTORS),
        USDM_DUAL_ENTRY => Ok(dual_usdm_strategy::DualUsdmStrategy::FACTORS),
        SPOT_THRESHOLD_ENTRY => Ok(threshold_spot_strategy::ThresholdSpotStrategy::FACTORS),
        USDM_THRESHOLD_ENTRY => Ok(threshold_usdm_strategy::ThresholdUsdmStrategy::FACTORS),
        SPOT_MINUTE_ENTRY => Ok(minute_round_trip::SpotRoundTrip::FACTORS),
        USDM_MINUTE_ENTRY => Ok(minute_round_trip::UsdmDayLong::FACTORS),
        _ => Err(Error::Invalid),
    }
}

// The capability probe runs while describing the loaded image. Only the
// caller that inspected that image supplies its digest, never a work request.
pub(crate) fn registry_for_executable(
    executable: &str,
) -> Result<&'static NativeInstrumentRegistry> {
    static REGISTRY: OnceLock<Result<(String, &'static NativeInstrumentRegistry)>> =
        OnceLock::new();
    // 安装只绑定映像和作者入口。执行能力、准备和签发仍须逐项通过对应契约。
    static ENTRIES: [NativeInstrumentEntry; 12] = [
        NativeInstrumentEntry::of::<conditional_spot_strategy::ConditionalSpotStrategy>(),
        NativeInstrumentEntry::of::<conditional_usdm_strategy::ConditionalUsdmStrategy>(),
        NativeInstrumentEntry::of::<MovingAverageStrategy>(),
        NativeInstrumentEntry::of::<dual_spot_strategy::DualSpotStrategy>(),
        NativeInstrumentEntry::of::<dual_usdm_strategy::DualUsdmStrategy>(),
        NativeInstrumentEntry::of::<moving_average_usdm_strategy::MovingAverageUsdmStrategy>(),
        NativeInstrumentEntry::of::<threshold_spot_strategy::ThresholdSpotStrategy>(),
        NativeInstrumentEntry::of::<threshold_usdm_strategy::ThresholdUsdmStrategy>(),
        NativeInstrumentEntry::of::<minute_round_trip::SpotRoundTrip>(),
        NativeInstrumentEntry::of::<minute_round_trip::UsdmDayLong>(),
        NativeInstrumentEntry::of::<weighted_spot_strategy::WeightedSpotStrategy>(),
        NativeInstrumentEntry::of::<weighted_usdm_strategy::WeightedUsdmStrategy>(),
    ];
    let (pinned, registry) = REGISTRY
        .get_or_init(|| {
            let registry = NativeInstrumentRegistry::install(executable, &ENTRIES)
                .map_err(|_| Error::Corrupt)?;
            Ok((executable.to_owned(), registry))
        })
        .as_ref()
        .map_err(|error| *error)?;
    if pinned != executable {
        return Err(Error::Conflict);
    }
    Ok(*registry)
}

fn callback_descriptor(installed: &Value, entry: &str, manifest: &[u8]) -> Result<Value> {
    Ok(json!({
        "schema_version":2,"interface_version":CALLBACK_WIT_VERSION,
        "entry_point":entry,
        "executable_sha256":pin(&installed["loaded_image"]["artifact_sha256"])?,
        "catalog_generation_fingerprint":pin(&installed["catalog"]["catalog_generation_fingerprint"])?,
        "artifact_sha256":sha256_hex(manifest),
    }))
}

fn native_callback() -> Result<&'static NativeCallback> {
    static NATIVE: OnceLock<Result<NativeCallback>> = OnceLock::new();
    if let Some(captured) = NATIVE.get() {
        return captured.as_ref().map_err(|error| *error);
    }
    let installed = describe_native_runtime()?;
    NATIVE
        .get_or_init(|| {
            let executable = pin(&installed["loaded_image"]["artifact_sha256"])?;
            let registry = registry_for_executable(executable)?;
            Ok(NativeCallback {
                registry,
                installed,
            })
        })
        .as_ref()
        .map_err(|error| *error)
}

pub(super) fn describe_callback() -> Result<Value> {
    describe_entry(MOVING_AVERAGE_ENTRY)
}

// 操作员只提供市场和标的。输入指纹与正式分钟策略共用 Runtime 的单标的绑定。
fn callback_query(body: &Value) -> Result<(&str, Option<Value>)> {
    if body.get("entry_point").is_none() {
        exact_fields(body, &[])?;
        return Ok((MOVING_AVERAGE_ENTRY, None));
    }
    let entry = text(&body["entry_point"])?;
    if body.get("market").is_none() && body.get("instrument_id").is_none() {
        exact_fields(body, &["entry_point"])?;
        return Ok((entry, None));
    }
    exact_fields(body, &["entry_point", "market", "instrument_id"])?;
    let input = market_input(entry, text(&body["market"])?, text(&body["instrument_id"])?)
        .map_err(|error| match error {
            Error::Conflict => Error::Invalid,
            other => other,
        })?;
    Ok((
        entry,
        Some(json!({
            "universe_sha256":input.universe_sha256,
            "bar_semantic_sha256":input.bar_semantic_sha256,
            "calendar_version":input.calendar_version,
            "visibility_policy_sha256":input.visibility_policy_sha256,
        })),
    ))
}

pub(super) fn describe_for_operator(body: &Value) -> Result<Value> {
    let (entry, input) = callback_query(body)?;
    let mut descriptor = describe_entry(entry)?;
    if let Some(input) = input {
        descriptor["input_binding"] = input;
    }
    Ok(descriptor)
}

fn describe_entry(entry: &str) -> Result<Value> {
    if !is_blend(entry) && !is_conditional(entry) {
        callback_factors(entry)?;
    }
    let native = native_callback()?;
    let manifest = native
        .registry
        .artifact_manifest(entry)
        .map_err(|_| Error::Corrupt)?;
    callback_descriptor(&native.installed, entry, &manifest)
}

pub(super) fn factor_error(error: FactorConfirmationError) -> Error {
    match error {
        FactorConfirmationError::Denied => Error::Denied,
        FactorConfirmationError::MissingEvidence => Error::MissingEvidence,
        FactorConfirmationError::Corrupt => Error::Corrupt,
        FactorConfirmationError::Conflict => Error::Conflict,
        _ => Error::Unavailable,
    }
}

struct VerifiedFactor {
    record: Value,
    ready: ReadyFactorBinding,
    plan: PreparedBuild,
}

fn build_error(error: BuildError) -> Error {
    match error {
        BuildError::Denied => Error::Denied,
        BuildError::Unavailable | BuildError::OutcomeUnknown => Error::Unavailable,
        BuildError::Corrupt => Error::Corrupt,
        _ => Error::MissingEvidence,
    }
}

pub(super) async fn verify_callback(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    callback: &Value,
) -> Result<()> {
    let descriptor = describe_entry(text(&callback["entry_point"])?)?;
    verify_published_factors(
        tx,
        subject,
        callback,
        &descriptor,
        Some(native_callback()?.registry),
    )
    .await?;
    Ok(())
}

// 目录和执行都重建原定义。只有执行路径装载回调、检查当前工件并查验 READY。
pub(super) fn callback_definition(callback: &Value) -> Result<StrategyDefinition> {
    let entry = text(&callback["entry_point"])?;
    let aliases = bound_aliases(entry, &callback["factor_publications"])?;
    // 条件数组随策略冻结。预览即排除手工冻结记录无法容纳的定义。
    if is_conditional(entry)
        && onlyalpha_json::compact_len(&callback["definition"]) > MANUAL_RECORD_LIMIT
    {
        return Err(Error::Invalid);
    }
    let definition =
        StrategyDefinition::from_record(&callback["definition"]).map_err(|_| Error::Invalid)?;
    if definition.schedule() != onlyalpha_strategy::callback::StrategySchedule::InstrumentBarClose
        || definition.factors().len() != aliases.len()
        || aliases
            .iter()
            .any(|&alias| !definition.factors().contains_key(alias))
    {
        return Err(Error::Invalid);
    }
    if is_blend(entry) {
        text(&callback["blend_id"])?;
        pin(&callback["blend_revision_fingerprint"])?;
        pin(&callback["configuration_fingerprint"])?;
        blend_weights(&definition, entry)?;
    } else if is_threshold(entry) || is_dual(entry) || is_conditional(entry) {
        minute::threshold_parameters(&definition, entry)?;
    } else if entry == USDM_MEAN_ENTRY {
        minute::contract_mean_parameters(&definition)?;
    } else if entry == MOVING_AVERAGE_ENTRY {
        minute::mean_parameters(&definition, definition.params().len() != 1)?;
    } else {
        minute::signals(entry, &definition)?;
    }
    editor::verify_target(callback, &definition)?;
    Ok(definition)
}

pub(super) fn publication_commands(entry: &str, source: &Value) -> Result<(CommandId, CommandId)> {
    exact_fields(
        source,
        &[
            "factor_id",
            "confirmation_command_id",
            "publication_command_id",
            "parameters",
        ],
    )?;
    if matches!(entry, SPOT_MINUTE_ENTRY | USDM_MINUTE_ENTRY) {
        exact_fields(&source["parameters"], &[])?;
    }
    Ok((
        command(&source["confirmation_command_id"])?,
        command(&source["publication_command_id"])?,
    ))
}

pub(super) fn verify_factor_expression(
    entry: &str,
    minute_mean: bool,
    expr: &onlyalpha_calculation::factor_expr::FactorExpr,
    effective: &str,
    bound_asset: bool,
) -> Result<()> {
    // 信号策略可以绑定已认证的原资产和参数，定时入口只接受原始收盘价。
    if is_blend(entry) || is_threshold(entry) || is_dual(entry) || is_conditional(entry) {
        weighted::nodes(expr)?;
        return Ok(());
    }
    if bound_asset && !minute_mean {
        return Err(Error::Conflict);
    }
    if !is_average(entry) {
        return minute::validate_close(expr, effective);
    }
    if minute_mean && !crate::factor_build::is_minute_average(expr)
        || (!minute_mean
            && (!crate::factor_build::is_close_mean(expr) || expr.minimum_observations() > 4))
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn verify_published_factors(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    callback: &Value,
    descriptor: &Value,
    loaded: Option<&NativeInstrumentRegistry>,
) -> Result<(BTreeMap<String, VerifiedFactor>, Option<Value>)> {
    weighted::validate_fields(callback)?;
    for field in [
        "schema_version",
        "interface_version",
        "entry_point",
        "executable_sha256",
        "catalog_generation_fingerprint",
    ] {
        if callback[field] != descriptor[field] {
            return Err(Error::Conflict);
        }
    }
    let entry = text(&callback["entry_point"])?;
    let definition = callback_definition(callback)?;
    let blend = weighted::linked(tx, subject, callback, &definition).await?;
    let needs_atr = onlyalpha_strategy::management::Management::validate_plan(definition.params())
        .map_err(|_| Error::Invalid)?
        .uses_atr();
    let factors = definition.factors().clone();
    let minute_mean = is_average(entry)
        && definition.params().len()
            == 3 + onlyalpha_strategy::management::Management::count(definition.params());
    if let Some(registry) = loaded {
        registry
            .load(entry, definition)
            .map_err(|_| Error::Conflict)?;
    }
    let image = pin(&descriptor["executable_sha256"])?;
    let publications = &callback["factor_publications"];
    if loaded.is_some() && executable_fingerprint().map_err(build_error)? != image {
        return Err(Error::Conflict);
    }
    // Keep the immutable authoring commands in the strategy owner's transaction.
    // READY still requires its own login and read snapshot.
    let settings = PostgresSettings::from_env().map_err(|_| Error::Unavailable)?;
    let mut plans = BTreeMap::new();
    let mut records = BTreeMap::new();
    for (alias, binding) in factors {
        let source = &publications[&alias];
        let (confirmation, publication) = publication_commands(entry, source)?;
        let published = load_confirmed_publication(tx, subject, &confirmation, &publication)
            .await
            .map_err(factor_error)?;
        if (needs_atr && alias == "atr" && published.asset_name() != "atr")
            || source["factor_id"] != published.factor_id()
            || binding.revision != published.revision_fingerprint()
        {
            return Err(Error::Conflict);
        }
        let plan = PreparedBuild::new(
            image,
            &published,
            published.source_text(),
            &parse_parameters(&source["parameters"])?,
        )
        .map_err(build_error)?;
        let record = factor_record(
            &alias,
            &published,
            &plan,
            &source["parameters"],
            minute_mean
                || is_blend(entry)
                || is_threshold(entry)
                || is_dual(entry)
                || is_conditional(entry),
        )?;
        if (needs_atr && alias == "atr" && !crate::factor_build::is_atr(plan.expression()))
            || binding.expression_sha256 != plan.binding().expression_sha256()
        {
            return Err(Error::Conflict);
        }
        if matches!(entry, SPOT_MINUTE_ENTRY | USDM_MINUTE_ENTRY)
            && (!plan.requests_default || plan.request.payload != "{}")
        {
            return Err(Error::Conflict);
        }
        verify_factor_expression(
            entry,
            minute_mean,
            plan.expression(),
            &plan.parameters.payload,
            plan.bound_asset,
        )?;
        if let Some(config) = &blend {
            config.check(
                &alias,
                source,
                &binding.revision,
                &plan.parameters.fingerprint,
                plan.expression().fingerprint(),
            )?;
        }
        records.insert(alias.clone(), record);
        plans.insert(alias, plan);
    }
    if is_average(entry)
        && (plans
            .get("fast")
            .ok_or(Error::Invalid)?
            .expression()
            .minimum_observations()
            >= plans
                .get("slow")
                .ok_or(Error::Invalid)?
                .expression()
                .minimum_observations())
    {
        return Err(Error::Conflict);
    }
    let verified = read_ready_factors(&settings, plans)
        .await
        .map_err(build_error)?
        .into_iter()
        .map(|(alias, (ready, plan))| {
            if ready.builder_artifact() != image || ready.primitive_artifact() != image {
                return Err(Error::Conflict);
            }
            let record = records.remove(&alias).ok_or(Error::Corrupt)?;
            Ok((
                alias,
                VerifiedFactor {
                    ready,
                    plan,
                    record,
                },
            ))
        })
        .collect::<Result<_>>()?;
    Ok((verified, blend.map(|config| config.evidence)))
}

/// 由已核对的发布原件生成执行输入，按 Worker 的装载规则核对同一绑定。
fn factor_record(
    alias: &str,
    published: &crate::factor_confirmation::PublishedFactor,
    plan: &PreparedBuild,
    parameters: &Value,
    minute_mean: bool,
) -> Result<Value> {
    let mut record = json!({"revision":published.revision_fingerprint(),
        "expression":plan.expression().canonical()});
    if minute_mean && plan.bound_asset {
        record["asset"] = super::frozen_asset(published, parameters);
    }
    let frozen = minute::frozen_factor(alias, &record)?;
    if frozen.revision != plan.binding().revision_fingerprint()
        || frozen.expression.expr().fingerprint() != plan.expression().fingerprint()
        || frozen.expression_sha256() != plan.binding().expression_sha256()
    {
        return Err(Error::Conflict);
    }
    Ok(record)
}

fn command(value: &Value) -> Result<CommandId> {
    CommandId::parse(text(value)?)
}

pub(crate) fn strategy_id(value: &Value) -> Result<&str> {
    let id = text(value)?;
    let name = id.strip_prefix("private.strategy.").ok_or(Error::Invalid)?;
    if !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        || !name.split(['.', '_', '-']).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
    {
        return Err(Error::Invalid);
    }
    Ok(id)
}

fn validate_request(kind: &str, request: &Value) -> Result<()> {
    let fields: &[&str] = if kind == SAVE {
        &[
            "command_id",
            "strategy_id",
            "expected_revision_fingerprint",
            "expected_draft_fingerprint",
            "callback",
        ]
    } else {
        &[
            "command_id",
            "strategy_id",
            "save_command_id",
            "draft_fingerprint",
        ]
    };
    exact_fields(request, fields)?;
    command(&request["command_id"])?;
    strategy_id(&request["strategy_id"])?;
    if kind == SAVE {
        for field in [
            "expected_revision_fingerprint",
            "expected_draft_fingerprint",
        ] {
            if !request[field].is_null() {
                pin(&request[field])?;
            }
        }
    } else {
        command(&request["save_command_id"])?;
        if request["command_id"] == request["save_command_id"] {
            return Err(Error::Invalid);
        }
        pin(&request["draft_fingerprint"])?;
    }
    Ok(())
}

fn intent(subject: &AuthenticatedSubject, kind: &str, request: &Value) -> Result<String> {
    Ok(canonical(
        &json!({"contract":"ONLYALPHA_PRIVATE_CALLBACK_AUTHORING_INTENT_V2",
        "owner":subject.id(),"kind":kind,"input":request}),
    )?
    .1)
}

fn draft(subject: &AuthenticatedSubject, request: &Value) -> Value {
    json!({"schema_version":2,"contract":"ONLYALPHA_PRIVATE_CALLBACK_DRAFT_V2",
        "strategy_id":request["strategy_id"],"owner":subject.id(),"save_command_id":request["command_id"],
        "base_revision_fingerprint":request["expected_revision_fingerprint"],"callback":request["callback"]})
}

fn revision(draft: &Value, digest: &str) -> Value {
    json!({"schema_version":2,"contract":"ONLYALPHA_PRIVATE_CALLBACK_REVISION_V2",
        "strategy_id":draft["strategy_id"],"owner":draft["owner"],"save_command_id":draft["save_command_id"],
        "parent_revision_fingerprint":draft["base_revision_fingerprint"],"draft_fingerprint":digest,
        "callback":draft["callback"]})
}

fn decode(raw: &str) -> Result<Value> {
    // 保存结果与草稿读取 PostgreSQL 展开后的 jsonb 文本，沿用存储层的记录预算。
    parse_record(raw.as_bytes(), crate::storage::PREPARATION_LIMIT).map_err(|_| Error::Corrupt)
}

// 原命令、结果和回执在单笔查回与整条保存历史中使用同一组证据。
const OUTCOME_SELECT: &str = "SELECT o.strategy_id,o.fingerprint,o.payload::text,o.schema_version,
        a.command_fingerprint,a.schema_version,r.outcome_id,r.schema_version,r.outcome_kind,
        r.accepted_at=(o.payload->>'accepted_at')::timestamptz,a.command_kind,o.command_id::text
        FROM public.private_strategy_authoring_outcome o
        LEFT JOIN public.product_command_admission a USING(command_id)
        LEFT JOIN public.product_command_receipt r USING(command_id,command_kind,command_fingerprint)
        WHERE o.owner=$1";

async fn read_outcome(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    kind: &str,
    id: &CommandId,
) -> Result<Option<Value>> {
    let sql = format!("{OUTCOME_SELECT} AND o.command_id=$2::text::uuid");
    tx.query_opt(&sql, &[&subject.id(), &id.as_str()])
        .await
        .map_err(|_| Error::Unavailable)?
        .map(|row| checked_outcome(subject, kind, &row))
        .transpose()
}

fn checked_outcome(
    subject: &AuthenticatedSubject,
    kind: &str,
    row: &tokio_postgres::Row,
) -> Result<Value> {
    if row.get::<_, Option<i16>>(5).is_none() || row.get::<_, Option<i16>>(7).is_none() {
        return Err(Error::MissingEvidence);
    }
    let record = decode(row.get(2))?;
    let request = &record["input"];
    validate_request(kind, request).map_err(|_| Error::Corrupt)?;
    exact_fields(
        &record,
        &[
            "schema_version",
            "contract",
            "owner",
            "kind",
            "input",
            "result",
            "accepted_at",
        ],
    )
    .map_err(|_| Error::Corrupt)?;
    if record["schema_version"] != 2
        || record["contract"] != "ONLYALPHA_PRIVATE_CALLBACK_AUTHORING_OUTCOME_V2"
        || record["owner"] != subject.id()
        || record["kind"] != kind
        || request["command_id"] != row.get::<_, &str>(11)
        || request["strategy_id"] != row.get::<_, &str>(0)
        || row.get::<_, i32>(3) != 1
        || row.get::<_, Option<i16>>(5) != Some(1)
        || row.get::<_, Option<i16>>(7) != Some(1)
        || row.get::<_, Option<&str>>(8) != Some(OUTCOME)
        || row.get::<_, Option<bool>>(9) != Some(true)
        || row.get::<_, Option<&str>>(10) != Some(kind)
        || row.get::<_, Option<&str>>(4) != Some(intent(subject, kind, request)?.as_str())
        || row.get::<_, Option<&str>>(6) != Some(row.get::<_, &str>(1))
        || canonical(&record)?.1 != row.get::<_, &str>(1)
    {
        return Err(Error::Corrupt);
    }
    Ok(record)
}

async fn finish(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    kind: &str,
    request: &Value,
    result: Value,
) -> Result<Value> {
    let at = stamp(tx).await?.0;
    let id = command(&request["command_id"])?;
    let intent = intent(subject, kind, request)?;
    let outcome = json!({"schema_version":2,"contract":"ONLYALPHA_PRIVATE_CALLBACK_AUTHORING_OUTCOME_V2",
        "owner":subject.id(),"kind":kind,"input":request,"result":result,"accepted_at":at});
    let (payload, hash) = canonical(&outcome)?;
    insert_command(tx, &id, kind, &intent).await?;
    tx.execute("INSERT INTO public.private_strategy_authoring_outcome
        (command_id,strategy_id,owner,fingerprint,payload,schema_version) VALUES($1::text::uuid,$2,$3,$4,$5::text::jsonb,1)",
        &[&id.as_str(), &strategy_id(&request["strategy_id"])?, &subject.id(), &hash, &payload])
        .await.map_err(|_| Error::Unavailable)?;
    insert_receipt(tx, &id, kind, &intent, OUTCOME, &hash, &at).await?;
    Ok(result)
}

async fn original_draft(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
    save: &CommandId,
) -> Result<(Value, String)> {
    let original = read_outcome(tx, subject, SAVE, save)
        .await?
        .ok_or(Error::MissingEvidence)?;
    saved_draft(subject, id, &original)
}

fn saved_draft(
    subject: &AuthenticatedSubject,
    id: &str,
    original: &Value,
) -> Result<(Value, String)> {
    let draft = draft(subject, &original["input"]);
    let digest = canonical(&draft)?.1;
    if draft["strategy_id"] != id
        || original["result"] != json!({"strategy_id":id,"draft_fingerprint":digest})
    {
        return Err(Error::Corrupt);
    }
    Ok((draft, digest))
}

// 只重建指定的一版。父链由 history 逐版重开，不能用指针或草稿代替原发布。
async fn read_revision(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    id: &str,
    hash: &str,
) -> Result<Value> {
    let rows = tx.query("SELECT v.payload::text,v.definition_fingerprint,v.parent_revision_fingerprint,v.schema_version,
            o.command_id::text FROM public.private_strategy_revision v LEFT JOIN public.private_strategy_authoring_outcome o
            ON o.strategy_id=v.strategy_id AND o.owner=$1 AND o.payload->'result'->>'revision_fingerprint'=v.revision_fingerprint
            WHERE v.strategy_id=$2 AND v.revision_fingerprint=$3 AND v.payload->>'owner'=$1 LIMIT 2",
            &[&subject.id(), &id, &hash])
        .await.map_err(|_| Error::Unavailable)?;
    let row = match rows.as_slice() {
        [] => return Err(Error::Denied),
        [row] => row,
        _ => return Err(Error::Corrupt),
    };
    let command_id = row
        .get::<_, Option<&str>>(4)
        .ok_or(Error::MissingEvidence)?;
    let publish = CommandId::parse(command_id).map_err(|_| Error::Corrupt)?;
    let original = read_outcome(tx, subject, PUBLISH, &publish)
        .await?
        .ok_or(Error::MissingEvidence)?;
    let req = &original["input"];
    let (draft, draft_hash) =
        original_draft(tx, subject, id, &command(&req["save_command_id"])?).await?;
    let expected = revision(&draft, &draft_hash);
    let def = StrategyDefinition::from_record(&expected["callback"]["definition"])
        .map_err(|_| Error::Corrupt)?;
    if req["draft_fingerprint"] != draft_hash
        || req["strategy_id"] != id
        || original["result"] != json!({"strategy_id":id,"revision_fingerprint":hash})
        || decode(row.get(0))? != expected
        || row.get::<_, &str>(1) != def.fingerprint()
        || row.get::<_, Option<&str>>(2) != expected["parent_revision_fingerprint"].as_str()
        || row.get::<_, i32>(3) != 1
    {
        return Err(Error::Corrupt);
    }
    weighted::reopen(tx, subject, &expected["callback"]).await?;
    Ok(expected)
}

pub(super) async fn strategy_revision(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    origin: &Value,
) -> Result<Value> {
    original_revision(
        authority.sql(),
        subject,
        strategy_id(&origin["strategy_id"])?,
        pin(&origin["strategy_revision_fingerprint"])?,
    )
    .await
}

pub(super) async fn verify_strategy_origin(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    origin: &Value,
    verify_native: bool,
) -> Result<Value> {
    let mut revision = strategy_revision(authority, subject, origin).await?;
    if verify_native {
        verify_callback(authority.sql(), subject, &revision["callback"]).await?;
    }
    Ok(revision["callback"].take())
}

impl AdmissionService {
    pub(super) async fn strategy_operation(
        &self,
        subject: &AuthenticatedSubject,
        operation: &str,
        request: &Value,
    ) -> Result<Value> {
        if operation == "observe_private_strategy_draft" {
            return history::observe_draft(&self.settings, subject, request).await;
        }
        let save = operation == "save_private_strategy_draft";
        let kind = if save { SAVE } else { PUBLISH };
        validate_request(kind, request)?;
        let id = strategy_id(&request["strategy_id"])?;
        let original_command = command(&request["command_id"])?;
        if operation == "observe_private_strategy_revision" {
            return AuthoritySession::connect(&self.settings)
                .await?
                .control_snapshot(async |authority| {
                    let tx = authority.sql();
                    let outcome = read_outcome(tx, subject, PUBLISH, &original_command)
                        .await?
                        .ok_or(Error::Denied)?;
                    if outcome["input"] != *request {
                        return Err(Error::Conflict);
                    }
                    let record = original_revision(
                        tx,
                        subject,
                        id,
                        pin(&outcome["result"]["revision_fingerprint"])?,
                    )
                    .await?;
                    if subject.requires_source_check() {
                        // 产品观察核对原命令、原修订和因子原件，宿主换代不改变历史发布结果。
                        if record["save_command_id"] != request["save_command_id"]
                            || record["draft_fingerprint"] != request["draft_fingerprint"]
                        {
                            return Err(Error::Corrupt);
                        }
                        crate::admission::strategy_view::load_record(authority, subject, &record)
                            .await?;
                    } else {
                        RuntimeGenerations::open(&semantic_root()?, authority.semantic_store())?
                            .verify_current_image()?;
                        verify_callback(tx, subject, &record["callback"]).await?;
                    }
                    Ok(publication(record, &outcome["result"]))
                })
                .await;
        }
        RuntimeGenerations::open(&semantic_root()?, self.settings.semantic_store())?
            .verify_current_image()?;
        self.with_writer(async |session| {
            session
                .durable(async |authority| {
                    write_strategy(authority, subject, kind, id, &original_command, request).await
                })
                .await
        })
        .await
    }
}

fn publication(record: Value, result: &Value) -> Value {
    json!({"strategy_id":result["strategy_id"],"revision_fingerprint":result["revision_fingerprint"],
        "revision":record})
}

async fn write_strategy(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    kind: &str,
    id: &str,
    original_command: &CommandId,
    request: &Value,
) -> Result<Value> {
    let save = kind == SAVE;
    authority.lock_command(original_command).await?;
    let tx = authority.sql();
    if let Some(outcome) = read_outcome(tx, subject, kind, original_command).await? {
        if outcome["input"] != *request {
            return Err(Error::Conflict);
        }
        let callback = if save {
            let (draft, _) = original_draft(tx, subject, id, original_command).await?;
            if let Some(base) = draft["base_revision_fingerprint"].as_str() {
                original_revision(tx, subject, id, base).await?;
            }
            draft
        } else {
            original_revision(
                tx,
                subject,
                id,
                pin(&outcome["result"]["revision_fingerprint"])?,
            )
            .await?
        };
        verify_callback(tx, subject, &callback["callback"]).await?;
        return Ok(if save {
            outcome["result"].clone()
        } else {
            publication(callback, &outcome["result"])
        });
    }
    tx.query_one("SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.private-strategy:' || $1::text,0))", &[&id])
                .await.map_err(|_| Error::Unavailable)?;
    let state = history::authoring_state(tx, subject, id).await?;
    let current = state.as_ref().and_then(|s| s.current.as_deref());
    if save {
        if request["expected_revision_fingerprint"] != json!(current)
            || request["expected_draft_fingerprint"] != json!(state.as_ref().map(|s| &s.digest))
        {
            return Err(Error::Conflict);
        }
        verify_callback(tx, subject, &request["callback"]).await?;
        let (payload, hash) = canonical(&draft(subject, request))?;
        if state.is_none() {
            tx.execute("INSERT INTO public.private_strategy_asset(strategy_id,schema_version) VALUES($1,1)",
                        &[&id]).await.map_err(|_| Error::Unavailable)?;
        }
        tx.execute("INSERT INTO public.private_strategy_draft(strategy_id,base_revision_fingerprint,payload,schema_version)
                    VALUES($1,$2,$3::text::jsonb,1) ON CONFLICT(strategy_id) DO UPDATE
                    SET base_revision_fingerprint=EXCLUDED.base_revision_fingerprint,payload=EXCLUDED.payload",
                    &[&id,&current,&payload]).await.map_err(|_| Error::Unavailable)?;
        finish(
            tx,
            subject,
            SAVE,
            request,
            json!({"strategy_id":id,"draft_fingerprint":hash}),
        )
        .await
    } else {
        let state = state.as_ref().ok_or(Error::Denied)?;
        let draft = &state.draft;
        if request["save_command_id"] != draft["save_command_id"]
            || request["draft_fingerprint"] != state.digest
            || draft["base_revision_fingerprint"] != json!(current)
        {
            return Err(Error::Conflict);
        }
        verify_callback(tx, subject, &draft["callback"]).await?;
        let record = revision(draft, &state.digest);
        let (payload, hash) = canonical(&record)?;
        let definition = StrategyDefinition::from_record(&record["callback"]["definition"])
            .map_err(|_| Error::Corrupt)?;
        tx.execute("INSERT INTO public.private_strategy_revision
                    (strategy_id,revision_fingerprint,parent_revision_fingerprint,definition_fingerprint,payload,schema_version)
                    VALUES($1,$2,$3,$4,$5::text::jsonb,1)", &[&id,&hash,&current,&definition.fingerprint(),&payload])
                    .await.map_err(|_| Error::Unavailable)?;
        tx.execute("UPDATE public.private_strategy_asset SET current_revision_fingerprint=$2 WHERE strategy_id=$1",
                    &[&id,&hash]).await.map_err(|_| Error::Unavailable)?;
        let result = finish(
            tx,
            subject,
            PUBLISH,
            request,
            json!({"strategy_id":id,"revision_fingerprint":hash}),
        )
        .await?;
        Ok(publication(record, &result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minute_callback_description_requires_the_complete_market_and_instrument() {
        let spot = "BTCUSDT.BINANCE";
        let usdm = crate::integration::USDM_INSTRUMENT;
        assert_eq!(
            callback_query(&json!({})).unwrap(),
            (MOVING_AVERAGE_ENTRY, None)
        );
        let input = |entry: &str, market: &str, instrument: &str| {
            let query = json!({"entry_point":entry,"market":market,"instrument_id":instrument});
            let (actual, binding) = callback_query(&query).unwrap();
            assert_eq!(actual, entry);
            binding.unwrap()
        };
        let btc = input(MOVING_AVERAGE_ENTRY, "SPOT", spot);
        let perp = input(USDM_BLEND_ENTRY, "USDM", usdm);
        assert_eq!(input(SPOT_MINUTE_ENTRY, "SPOT", spot), btc);
        assert_eq!(input(SPOT_BLEND_ENTRY, "SPOT", spot), btc);
        assert_eq!(input(USDM_MINUTE_ENTRY, "USDM", usdm), perp);
        assert_ne!(btc["calendar_version"], perp["calendar_version"]);
        assert_ne!(btc["universe_sha256"], perp["universe_sha256"]);
        let eth = input(SPOT_BLEND_ENTRY, "SPOT", "ETHUSDT.BINANCE");
        assert_ne!(btc["universe_sha256"], eth["universe_sha256"]);
        for field in [
            "calendar_version",
            "bar_semantic_sha256",
            "visibility_policy_sha256",
        ] {
            assert_eq!(btc[field], eth[field]);
        }
        let query = json!({"entry_point":USDM_BLEND_ENTRY});
        assert_eq!(callback_query(&query).unwrap(), (USDM_BLEND_ENTRY, None));
        for invalid in [
            json!({"market":"SPOT","instrument_id":spot}),
            json!({"entry_point":SPOT_BLEND_ENTRY,"market":"SPOT"}),
            json!({"entry_point":SPOT_BLEND_ENTRY,"instrument_id":spot}),
            json!({"entry_point":MOVING_AVERAGE_ENTRY,"market":"USDM","instrument_id":usdm}),
            json!({"entry_point":SPOT_MINUTE_ENTRY,"market":"SPOT","instrument_id":usdm}),
            json!({"entry_point":USDM_MINUTE_ENTRY,"market":"USDM","instrument_id":spot}),
            json!({"entry_point":USDM_BLEND_ENTRY,"market":"SPOT","instrument_id":spot}),
            json!({"entry_point":"unknown","market":"SPOT","instrument_id":spot}),
            json!({"entry_point":SPOT_BLEND_ENTRY,"market":"SPOT","instrument_id":spot,"input_binding":btc}),
        ] {
            assert_eq!(describe_for_operator(&invalid), Err(Error::Invalid));
        }
    }
}
