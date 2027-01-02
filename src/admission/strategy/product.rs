//! 仅面向分钟回测。服务端装配已安装的入口及本人已发布因子，客户端不传内部定义或工件。
use super::*;
use crate::{
    admission::{admission_error, blend},
    memory::MemoryManager,
};
use onlyalpha_strategy::{
    callback::{StrategySchedule, canonical_decimal},
    definition::FactorBinding,
};
type Reply = std::result::Result<Value, Value>;

pub(crate) fn strategy_requirements(target: &Value) -> Result<Value> {
    exact_fields(target, &["entry_point", "market", "instrument_id"])?;
    let (entry, _) = callback_query(target)?;
    let quantity = if target["market"] == "SPOT" {
        "target_quantity"
    } else {
        "quantity"
    };
    let mut parameters = json!({"buy_limit":"decimal","sell_limit":"decimal"});
    parameters[quantity] = json!("size");
    if matches!(entry, SPOT_MINUTE_ENTRY | USDM_MINUTE_ENTRY) {
        parameters["open_at_ns"] = json!("integer");
        parameters["close_at_ns"] = json!("integer");
    }
    if is_dual(entry) {
        parameters["entry_direction"] = json!("integer");
        parameters["exit_direction"] = json!("integer");
    }
    if is_threshold(entry) || is_dual(entry) {
        parameters["open_threshold"] = json!("decimal");
        parameters["close_threshold"] = json!("decimal");
    }
    if is_conditional(entry) {
        parameters["conditions"] = json!("conditions");
    }
    let aliases = if is_blend(entry) || is_conditional(entry) {
        &[][..]
    } else {
        callback_factors(entry)?
    };
    let mut result = json!({"entry_point":entry,"required_parameters":parameters,
        "factor_aliases":aliases,"requires_saved_blend":is_blend(entry),
        "relative_limit_parameters":{"buy_offset_bps":"integer","sell_offset_bps":"integer"}});
    if is_threshold(entry) {
        result["optional_parameters"] = json!({"signal_direction":"integer"});
    } else if is_blend(entry) {
        result["optional_parameters"] = json!({"open_threshold":"decimal","close_threshold":"decimal","signal_direction":"integer"});
    }
    for name in onlyalpha_strategy::management::PARAMETERS {
        if !is_conditional(entry)
            && onlyalpha_strategy::management::Management::requires_conditions(name)
        {
            continue;
        }
        result["optional_parameters"][name] = json!("integer");
    }
    Ok(result)
}

fn plan_parameters(plan: &Value) -> Result<BTreeMap<String, StrategyParameter>> {
    exact_fields(plan, &["target", "strategy_parameters", "factors", "blend"])?;
    let rules = strategy_requirements(&plan["target"])?;
    let entry = text(&rules["entry_point"])?;
    let params = parse_trade_parameters(plan, &rules, entry)?;
    if is_blend(entry) {
        exact_fields(&plan["factors"], &[])?;
        blend::validate("inspect_research_blend", &plan["blend"])?;
    } else {
        if !plan["blend"].is_null() {
            return Err(Error::Invalid);
        }
        exact_fields(&plan["factors"], &plan_aliases(entry, &params)?)?;
        for source in plan["factors"].as_object().ok_or(Error::Invalid)?.values() {
            exact_fields(
                source,
                &[
                    "factor_confirmation_command_id",
                    "factor_publication_command_id",
                    "parameters",
                ],
            )?;
            let confirm = command(&source["factor_confirmation_command_id"])?;
            if confirm == command(&source["factor_publication_command_id"])? {
                return Err(Error::Invalid);
            }
            parse_parameters(&source["parameters"])?;
            if matches!(entry, SPOT_MINUTE_ENTRY | USDM_MINUTE_ENTRY) {
                exact_fields(&source["parameters"], &[])?;
            }
        }
    }
    Ok(params)
}

fn plan_aliases<'a>(
    entry: &str,
    params: &'a BTreeMap<String, StrategyParameter>,
) -> Result<Vec<&'a str>> {
    if is_conditional(entry) {
        return onlyalpha_strategy::conditions::declared_aliases(params)
            .map_err(|_| Error::Invalid);
    }
    Ok(callback_factors(entry)?.to_vec())
}

pub(super) fn parse_trade_parameters(
    plan: &Value,
    rules: &Value,
    entry: &str,
) -> Result<BTreeMap<String, StrategyParameter>> {
    let values = plan["strategy_parameters"]
        .as_object()
        .ok_or(Error::Invalid)?;
    let mut required = rules["required_parameters"]
        .as_object()
        .ok_or(Error::Corrupt)?
        .clone();
    for name in onlyalpha_strategy::management::PARAMETERS {
        if values.contains_key(name) {
            required.insert(name.to_string(), json!("integer"));
        }
    }
    if (is_blend(entry) || is_threshold(entry)) && values.len() != required.len() {
        required.extend(
            rules["optional_parameters"]
                .as_object()
                .ok_or(Error::Corrupt)?
                .iter()
                .filter(|(k, _)| !onlyalpha_strategy::management::PARAMETERS.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone())),
        );
    }
    if values.contains_key("buy_offset_bps") || values.contains_key("sell_offset_bps") {
        required.remove("buy_limit");
        required.remove("sell_limit");
        required.extend(
            rules["relative_limit_parameters"]
                .as_object()
                .ok_or(Error::Corrupt)?
                .clone(),
        );
    }
    if required.len() != values.len() {
        return Err(Error::Invalid);
    }
    let mut params = BTreeMap::new();
    for (name, kind) in &required {
        let mut tag = text(kind)?;
        let value = values.get(name).ok_or(Error::Invalid)?;
        if tag == "size" {
            tag = "decimal";
            if value.get("notional").is_some() {
                tag = "notional"
            }
            if value.get("equity_bps").is_some() {
                tag = "equity_bps"
            }
            if value.get("risk_bps").is_some() {
                tag = "risk_bps";
            }
        }
        if tag == "conditions" {
            let rules = onlyalpha_strategy::conditions::Conditions::from_record(value)
                .map_err(|_| Error::Invalid)?;
            params.insert(name.to_owned(), StrategyParameter::Conditions(rules));
            continue;
        }
        exact_fields(value, &[tag])?;
        let raw = text(&value[tag])?;
        if raw.len() > 64 {
            return Err(Error::Invalid);
        }
        let parameter = if matches!(tag, "equity_bps" | "risk_bps") {
            let bps = raw.parse::<i64>().map_err(|_| Error::Invalid)?;
            if bps.to_string() != raw || !(1..=10000).contains(&bps) {
                return Err(Error::Invalid);
            }
            if tag == "risk_bps" {
                StrategyParameter::RiskBps(bps)
            } else {
                StrategyParameter::EquityBps(bps)
            }
        } else if tag == "integer" {
            let n = raw.parse::<i64>().map_err(|_| Error::Invalid)?;
            if n.to_string() != raw
                || (if matches!(
                    name.as_str(),
                    "signal_direction" | "entry_direction" | "exit_direction"
                ) {
                    !matches!(n, -1 | 1)
                } else if onlyalpha_strategy::management::PARAMETERS.contains(&name.as_str()) {
                    false
                } else if name.ends_with("_offset_bps") {
                    n <= -10000
                } else {
                    n <= 0 || n % 60_000_000_000 != 0
                })
            {
                return Err(Error::Invalid);
            }
            StrategyParameter::Integer(n)
        } else {
            let v = raw
                .parse::<onlyalpha_domain::numeric::OnlyDecimal>()
                .map_err(|_| Error::Invalid)?;
            if (!matches!(name.as_str(), "open_threshold" | "close_threshold")
                && (v.is_zero() || v.is_negative()))
                || canonical_decimal(&v).as_deref() != Some(raw)
            {
                return Err(Error::Invalid);
            }
            if tag == "notional" {
                StrategyParameter::Notional(v)
            } else {
                StrategyParameter::Decimal(v)
            }
        };
        params.insert(name.to_owned(), parameter);
    }
    onlyalpha_strategy::management::Management::validate_plan(&params)
        .map_err(|_| Error::Invalid)?;
    if let (Some(StrategyParameter::Integer(open)), Some(StrategyParameter::Integer(close))) =
        (params.get("open_at_ns"), params.get("close_at_ns"))
        && open >= close
    {
        return Err(Error::Invalid);
    }
    if is_dual(entry) {
        onlyalpha_strategy::weighted::DualSignals::new(&params).map_err(|_| Error::Invalid)?;
    } else if is_threshold(entry) {
        onlyalpha_strategy::weighted::thresholds(&params).map_err(|_| Error::Invalid)?;
    } else if is_blend(entry) {
        onlyalpha_strategy::weighted::blend_thresholds(&params).map_err(|_| Error::Invalid)?;
    }
    Ok(params)
}
pub(crate) fn validate_strategy_plan(plan: &Value) -> Result<()> {
    plan_parameters(plan).map(|_| ())
}

pub(in crate::admission) fn public_parameters(definition: &StrategyDefinition) -> Result<Value> {
    let mut parameters = json!({});
    for (name, value) in definition.params() {
        parameters[name] = match value {
            StrategyParameter::Conditions(c) => c.to_record(),
            StrategyParameter::Notional(n) => {
                json!({"notional":canonical_decimal(n).ok_or(Error::Corrupt)?})
            }
            StrategyParameter::RiskBps(n) => json!({"risk_bps":n.to_string()}),
            StrategyParameter::EquityBps(n) => json!({"equity_bps":n.to_string()}),
            StrategyParameter::Integer(n) => json!({"integer":n.to_string()}),
            StrategyParameter::Decimal(n) => {
                json!({"decimal":canonical_decimal(n).ok_or(Error::Corrupt)?})
            }
        };
    }
    Ok(parameters)
}

// 组合权重由原版本提供。先按整数刻度精确换算，再由组合契约逐项反向核对。
fn weight_q18(weight: &str) -> Result<i64> {
    let (negative, raw) = weight
        .strip_prefix('-')
        .map_or((false, weight), |s| (true, s));
    let frac = raw
        .strip_prefix("0.")
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 18
                && !s.ends_with('0')
                && s.bytes().all(|b| b.is_ascii_digit())
        })
        .ok_or(Error::Corrupt)?;
    let n = frac.parse::<i64>().map_err(|_| Error::Corrupt)? * 10i64.pow(18 - frac.len() as u32);
    Ok(if negative { -n } else { n })
}

pub(super) fn assemble(
    plan: &Value,
    mut descriptor: Value,
    sources: &Value,
    saved: Option<&Value>,
    published: &BTreeMap<String, crate::factor_confirmation::PublishedFactor>,
) -> Result<Value> {
    let mut params = plan_parameters(plan)?;
    let target = &plan["target"];
    let entry = text(&target["entry_point"])?;
    let input = market_input(
        entry,
        text(&target["market"])?,
        text(&target["instrument_id"])?,
    )?;
    if descriptor["entry_point"] != entry || is_blend(entry) != saved.is_some() {
        return Err(Error::Conflict);
    }
    if let Some(config) = saved {
        if target["market"] != config["market"]
            || target["instrument_id"] != config["instrument_id"]
            || config["blend_id"] != plan["blend"]["blend_id"]
            || config["revision_fingerprint"] != plan["blend"]["revision_fingerprint"]
        {
            return Err(Error::Conflict);
        }
        for item in config["components"].as_array().ok_or(Error::Corrupt)? {
            let alias = text(&item["alias"])?;
            let weight = weight_q18(text(&item["weight"])?)?;
            if params
                .insert(
                    format!("weight_q18_{alias}"),
                    StrategyParameter::Integer(weight),
                )
                .is_some()
            {
                return Err(Error::Corrupt);
            }
        }
        descriptor["blend_id"] = config["blend_id"].clone();
        descriptor["blend_revision_fingerprint"] = config["revision_fingerprint"].clone();
        descriptor["configuration_fingerprint"] = config["configuration_fingerprint"].clone();
    }
    let needs_atr = onlyalpha_strategy::management::Management::validate_plan(&params)
        .map_err(|_| Error::Invalid)?
        .uses_atr();
    let mut bindings = BTreeMap::new();
    let mut publications = json!({});
    for (alias, source) in sources.as_object().ok_or(Error::Invalid)? {
        let factor = published.get(alias).ok_or(Error::MissingEvidence)?;
        let preview = crate::factor_build::preview_parameters(
            factor,
            &parse_parameters(&source["parameters"])?,
        )
        .map_err(build_error)?;
        if needs_atr
            && alias == "atr"
            && (factor.asset_name() != "atr" || !crate::factor_build::is_atr(&preview.expression))
        {
            return Err(Error::Conflict);
        }
        bindings.insert(
            alias.to_owned(),
            FactorBinding {
                revision: factor.revision_fingerprint().into(),
                expression_sha256: preview.expression_sha256,
            },
        );
        publications[alias] = json!({"factor_id":factor.factor_id(),
            "confirmation_command_id":source["factor_confirmation_command_id"],
            "publication_command_id":source["factor_publication_command_id"],"parameters":source["parameters"]});
    }
    let artifact = descriptor
        .as_object_mut()
        .ok_or(Error::Corrupt)?
        .remove("artifact_sha256")
        .ok_or(Error::Corrupt)?;
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        pin(&artifact)?.into(),
        bindings,
        params,
        input,
    )
    .map_err(|_| Error::Invalid)?;
    descriptor["author_target"] = target.clone();
    descriptor["definition"] = definition.to_record();
    descriptor["factor_publications"] = publications;
    callback_definition(&descriptor)?;
    Ok(descriptor)
}

async fn prepare(
    service: &AdmissionService,
    subject: &AuthenticatedSubject,
    plan: &Value,
    manager: &MemoryManager,
    expected: Option<&BTreeMap<&str, &crate::publication::ResearchComparison>>,
    template: Option<&Value>,
) -> std::result::Result<(Value, Value), Value> {
    validate_strategy_plan(plan).map_err(admission_error)?;
    let saved = if plan["blend"].is_null() {
        None
    } else {
        Some(blend::strategy_inputs(service, subject, &plan["blend"], manager).await?)
    };
    let sources = saved.as_ref().map_or(&plan["factors"], |v| &v["sources"]);
    let mut reader = AuthoritySession::connect(&service.settings)
        .await
        .map_err(|e| admission_error(e.into()))?;
    reader
        .control_snapshot(async |authority| {
            let tx = authority.sql();
            let mut published = BTreeMap::new();
            for (alias, source) in sources.as_object().ok_or(Error::Invalid)? {
                let factor = load_confirmed_publication(
                    tx,
                    subject,
                    &command(&source["factor_confirmation_command_id"])?,
                    &command(&source["factor_publication_command_id"])?,
                )
                .await
                .map_err(factor_error)?;
                published.insert(alias.to_owned(), factor);
            }
            let descriptor = describe_entry(text(&plan["target"]["entry_point"])?)?;
            let callback = assemble(
                plan,
                descriptor.clone(),
                sources,
                saved.as_ref(),
                &published,
            )?;
            // 与正式保存、发布使用相同的安装校验和独立 READY 读者。
            let (factors, _) = verify_published_factors(
                tx,
                subject,
                &callback,
                &descriptor,
                Some(native_callback()?.registry),
            )
            .await?;
            let definition = callback_definition(&callback)?;
            let mut warmup = 0;
            let mut rows = Vec::new();
            for (alias, factor) in factors {
                let ready = factor.ready;
                let expr = factor.plan.expression();
                if let Some(hints) = template {
                    let publication = published.get(&alias).ok_or(Error::Corrupt)?;
                    templates::verify_hint(
                        &hints[&alias],
                        publication.asset_name(),
                        expr,
                        &factor.plan.parameters.payload,
                    )?;
                }
                if let Some(expected) = expected {
                    let publication = published.get(&alias).ok_or(Error::Corrupt)?;
                    let study = expected.get(alias.as_str()).ok_or(Error::Corrupt)?;
                    check_study_binding(
                        study,
                        publication,
                        expr.fingerprint(),
                        ready.parameters_fingerprint(),
                    )?;
                }
                let count = expr.minimum_observations().saturating_sub(1);
                warmup = warmup.max(count + usize::from(definition.previous_for(&alias)));
                rows.push(json!({
                    "alias": alias,
                    "factor_id": ready.factor_id(),
                    "factor_revision_fingerprint": ready.revision_fingerprint(),
                    "effective_parameters_json": factor.plan.parameters.payload,
                    "parameters_fingerprint": ready.parameters_fingerprint(),
                    "graph_fingerprint": expr.fingerprint(),
                    "expression_sha256": ready.expression_sha256(),
                    "warmup_rows": count,
                }));
            }
            let preview = json!({
                "preview_fingerprint": canonical(&callback)?.1,
                "definition_fingerprint": definition.fingerprint(),
                "warmup_rows": warmup,
                "factors": rows,
                "strategy_parameters": public_parameters(&definition)?,
            });
            Ok((callback, preview))
        })
        .await
        .map_err(admission_error)
}

pub(super) fn status(mut value: Value) -> Result<Value> {
    let draft = value
        .as_object_mut()
        .ok_or(Error::Corrupt)?
        .remove("draft")
        .ok_or(Error::Corrupt)?;
    let callback = &draft["callback"];
    let definition = callback_definition(callback).map_err(|_| Error::Corrupt)?;
    if callback["entry_point"] == MOVING_AVERAGE_ENTRY {
        minute::mean_parameters(&definition, true).map_err(|_| Error::Conflict)?;
    }
    let mut links = Vec::new();
    for (alias, factor) in definition.factors() {
        links.push(json!({"alias":alias,"factor_id":callback["factor_publications"][alias]["factor_id"],"factor_revision_fingerprint":factor.revision}));
    }
    value["blend"] = if is_blend(text(&callback["entry_point"])?) {
        json!({"blend_id":callback["blend_id"],"revision_fingerprint":callback["blend_revision_fingerprint"]})
    } else {
        Value::Null
    };
    value["factor_revisions"] = Value::Array(links);
    value["entry_point"] = callback["entry_point"].clone();
    value["definition_fingerprint"] = json!(definition.fingerprint());
    value["strategy_parameters"] = public_parameters(&definition)?;
    Ok(value)
}

pub(crate) fn validate_research_strategy(body: &Value) -> Result<()> {
    exact_fields(body, &["target", "strategy_parameters", "research"])?;
    let rules = strategy_requirements(&body["target"])?;
    let entry = text(&body["target"]["entry_point"])?;
    let params = parse_trade_parameters(body, &rules, entry)?;
    let refs = crate::admission::strategy_view::references(body)?;
    if !(is_average(entry) || is_threshold(entry) || is_dual(entry) || is_conditional(entry))
        || !refs.keys().copied().eq(plan_aliases(entry, &params)?)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn check_study_binding(
    study: &crate::publication::ResearchComparison,
    factor: &crate::factor_confirmation::PublishedFactor,
    graph: &str,
    parameters: &str,
) -> Result<()> {
    if study.factor != crate::runtime_generation::research_factor_record(factor)
        || study.graph != graph
        || study.parameters != parameters
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

// 重新打开本人每份研究的发布和原请求。只返回经预检的计划，不写入草稿。
async fn from_research(
    service: &AdmissionService,
    subject: &AuthenticatedSubject,
    body: &Value,
    manager: &MemoryManager,
) -> Reply {
    use crate::admission::{application::read_error, report, strategy_view};
    validate_research_strategy(body).map_err(admission_error)?;
    let refs = strategy_view::references(body).map_err(admission_error)?;
    let target = &body["target"];
    let mut studies = BTreeMap::new();
    for (&alias, r) in &refs {
        let (study, attempt, hold) =
            crate::publication::read_signals(subject, &r.run, r.publication, manager, None)
                .await
                .map_err(read_error)?;
        if target["market"] != study.market_kind
            || target["instrument_id"] != study.info["instrument_id"]
        {
            return Err(admission_error(Error::Conflict));
        }
        studies.insert(alias, (study, attempt, hold));
    }
    // 所有研究引用须绑定相同的有序行情来源，不能只校验别名或窗口长度。
    if let Some((first, _, _)) = studies.values().next()
        && studies.values().skip(1).any(|(other, _, _)| {
            first.revisions != other.revisions
                || first.info["start_ns"] != other.info["start_ns"]
                || first.info["end_ns"] != other.info["end_ns"]
        })
    {
        return Err(admission_error(Error::Conflict));
    }
    let factors = AuthoritySession::connect(&service.settings)
        .await
        .map_err(|e| admission_error(e.into()))?
        .control_snapshot(async |tx| {
            let mut factors = json!({});
            for (&alias, r) in &refs {
                factors[alias] = blend::original_inputs(tx, subject, &r.run, r.publication)
                    .await?
                    .ok_or(Error::Denied)?;
            }
            Ok(factors)
        })
        .await
        .map_err(admission_error)?;
    let plan = json!({"target":target,"strategy_parameters":body["strategy_parameters"],"factors":factors,"blend":null});
    let expected = studies
        .iter()
        .map(|(&alias, (study, _, _))| (alias, &study.identity))
        .collect();
    let (callback, _) = prepare(service, subject, &plan, manager, Some(&expected), None).await?;
    let result = editor::editable(&callback).map_err(admission_error)?;
    for (&alias, r) in &refs {
        let (_, attempt, _) = &studies[alias];
        report::recheck_study(subject, &r.run, r.publication, attempt).await?;
    }
    Ok(result)
}

fn save_request(body: &Value, callback: Value) -> Result<Value> {
    if body["preview_fingerprint"] != canonical(&callback)?.1 {
        return Err(Error::Conflict);
    }
    let request = json!({"strategy_id":body["strategy_id"],"command_id":body["command_id"],
        "expected_revision_fingerprint":body["expected_revision_fingerprint"],"expected_draft_fingerprint":body["expected_draft_fingerprint"],"callback":callback});
    validate_request(SAVE, &request)?;
    Ok(request)
}

pub(in crate::admission) async fn author_strategy(
    service: &AdmissionService,
    subject: &AuthenticatedSubject,
    op: &str,
    body: &Value,
    manager: &MemoryManager,
) -> Reply {
    if !subject.requires_source_check() {
        return Err(admission_error(Error::Denied));
    }
    match op {
        "list_strategy_drafts"
        | "current_strategy_draft"
        | "strategy_revision_history"
        | "copy_strategy_revision"
        | "compare_strategy_revisions" => {
            let view = editor::read(&service.settings, subject, op, body)
                .await
                .map_err(admission_error)?;
            for reference in editor::blend_references(op, &view).map_err(admission_error)? {
                blend::execute(
                    service,
                    subject,
                    "inspect_research_blend",
                    reference,
                    manager,
                )
                .await?;
            }
            Ok(view)
        }
        "strategy_from_research" => from_research(service, subject, body, manager).await,
        "list_strategy_templates" => templates::catalog(body).map_err(admission_error),
        "strategy_from_template" => {
            let (plan, hints) = templates::plan(body).map_err(admission_error)?;
            let (callback, _) = prepare(
                service,
                subject,
                &plan,
                manager,
                None,
                plan["blend"].is_null().then_some(&hints),
            )
            .await?;
            editor::editable(&callback).map_err(admission_error)
        }
        "describe_strategy" => strategy_requirements(body).map_err(admission_error),
        "preview_strategy" => prepare(service, subject, body, manager, None, None)
            .await
            .map(|(_, v)| v),
        "save_strategy_draft" => {
            let (callback, _) =
                prepare(service, subject, &body["plan"], manager, None, None).await?;
            let request = save_request(body, callback).map_err(admission_error)?;
            service
                .strategy_operation(subject, "save_private_strategy_draft", &request)
                .await
                .map_err(admission_error)
        }
        "observe_strategy_draft" | "publish_strategy_revision" | "observe_strategy_revision" => {
            let observe = op == "observe_strategy_draft";
            let id = strategy_id(&body["strategy_id"]).map_err(admission_error)?;
            let save = command(
                &body[if observe {
                    "command_id"
                } else {
                    "save_command_id"
                }],
            )
            .map_err(admission_error)?;
            let original = history::read_draft(&service.settings, subject, id, &save)
                .await
                .map_err(admission_error)?;
            let view = status(original).map_err(admission_error)?;
            if !view["blend"].is_null() {
                blend::execute(
                    service,
                    subject,
                    "inspect_research_blend",
                    &view["blend"],
                    manager,
                )
                .await?;
            }
            if observe {
                return Ok(view);
            }
            if body["draft_fingerprint"] != view["draft_fingerprint"] {
                return Err(admission_error(Error::Conflict));
            }
            let operation = if op == "publish_strategy_revision" {
                "publish_private_strategy_revision"
            } else {
                "observe_private_strategy_revision"
            };
            let published = service
                .strategy_operation(subject, operation, body)
                .await
                .map_err(admission_error)?;
            Ok(
                json!({"strategy_id":published["strategy_id"],"strategy_revision_fingerprint":published["revision_fingerprint"],"definition_fingerprint":view["definition_fingerprint"]}),
            )
        }
        _ => Err(admission_error(Error::Denied)),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::factor_confirmation::PublishedFactor;

    pub(in crate::admission::strategy) fn inputs() -> (Value, BTreeMap<String, PublishedFactor>) {
        let source = |period: u64| {
            json!({"factor_confirmation_command_id":"cba193dd-caf1-4132-b358-fe19a36c659a",
            "factor_publication_command_id":"27571d59-290f-41c1-ad0f-f9944b553e21","parameters":{"period":period}})
        };
        let plan = json!({"target":{"entry_point":MOVING_AVERAGE_ENTRY,"market":"SPOT","instrument_id":"BTCUSDT.BINANCE"},
            "strategy_parameters":{"target_quantity":{"decimal":"0.003"},"buy_limit":{"decimal":"59900"},"sell_limit":{"decimal":"59600"}},
            "factors":{"fast":source(5),"slow":source(20)},"blend":null});
        let published = ["fast", "slow"]
            .into_iter()
            .map(|alias| {
                (
                    alias.to_owned(),
                    PublishedFactor::test_publication(
                        "sma",
                        include_str!("../../../examples/tb-lib/indicator/sma.json"),
                    ),
                )
            })
            .collect();
        (plan, published)
    }
    fn descriptor(entry: &str) -> Value {
        json!({"entry_point":entry,"artifact_sha256":"a".repeat(64)})
    }

    #[test]
    fn conditions_fit_frozen_records_and_reopen_expanded_authoring_payloads() {
        let (mut plan, sources) = inputs();
        plan["target"]["entry_point"] = json!(SPOT_CONDITIONAL_ENTRY);
        let clause = json!({"left":{"factor":"fast"},"op":"GT","right":{"factor":"slow"}});
        let group = json!({"mode":"ALL","items":[clause]});
        plan["strategy_parameters"]["conditions"] = json!({"entry":group,"exit":group});
        let rows = vec![
            clause.clone();
            MANUAL_RECORD_LIMIT / onlyalpha_json::compact_len(&clause).saturating_add(3)
        ];
        plan["strategy_parameters"]["conditions"]["entry"]["items"] = json!(rows);
        let callback = assemble(
            &plan,
            descriptor(SPOT_CONDITIONAL_ENTRY),
            &plan["factors"],
            None,
            &sources,
        )
        .unwrap();
        let expanded = onlyalpha_json::compact_text(&callback)
            .replace("\":", "\": ")
            .replace("},", "}, ");
        assert!(expanded.len() > MANUAL_RECORD_LIMIT);
        let read = decode(&expanded).unwrap();
        assert_eq!(callback, read);
        callback_definition(&read).unwrap();
        plan["strategy_parameters"]["conditions"]["exit"]["items"] = json!(rows);
        assert!(
            assemble(
                &plan,
                descriptor(SPOT_CONDITIONAL_ENTRY),
                &plan["factors"],
                None,
                &sources
            )
            .is_err()
        );
    }
    #[test]
    fn conditions_freeze_sources_and_round_trip_the_editable_plan() {
        use crate::admission::strategy_view::tests::{FAST, SLOW};
        for (entry, market, id, qty) in [
            (
                SPOT_CONDITIONAL_ENTRY,
                "SPOT",
                "BTCUSDT.BINANCE",
                "target_quantity",
            ),
            (
                USDM_CONDITIONAL_ENTRY,
                "USDM",
                crate::integration::USDM_INSTRUMENT,
                "quantity",
            ),
        ] {
            let (mut plan, sources) = inputs();
            plan["target"] = json!({"entry_point":entry,"market":market,"instrument_id":id});
            plan["strategy_parameters"] = json!({(qty):{"decimal":"0.002"},"cooldown_bars":{"integer":"3"},"trailing_stop_bps":{"integer":"250"},
                "buy_limit":{"decimal":"59900"},"sell_limit":{"decimal":"59000"},
                "conditions":{"entry":{"mode":"ALL","items":[{"left":{"factor":"fast"},"op":"CROSS_ABOVE","right":{"factor":"slow"}}]},
                "exit":{"mode":"ANY","items":[{"left":{"factor":"fast"},"op":"LE","right":{"decimal":"2"}}]}}});
            let mut request = json!({"target":plan["target"],"strategy_parameters":plan["strategy_parameters"],
                "research":[{"alias":"slow","run_id":SLOW,"publication_fingerprint":"1".repeat(64)},
                {"alias":"fast","run_id":FAST,"publication_fingerprint":"2".repeat(64)}]});
            validate_research_strategy(&request).unwrap();
            let callback =
                assemble(&plan, descriptor(entry), &plan["factors"], None, &sources).unwrap();
            let restored = editor::editable(&callback).unwrap();
            assert_eq!(restored["strategy_parameters"], plan["strategy_parameters"]);
            let mut protected = plan.clone();
            protected["strategy_parameters"][qty] = json!({"risk_bps":"10"});
            assert!(validate_strategy_plan(&protected).is_err());
            protected["strategy_parameters"]["stop_atr_milli"] = json!({"integer":"1500"});
            protected["strategy_parameters"]["take_profit_r_milli"] = json!({"integer":"3000"});
            assert!(validate_strategy_plan(&protected).is_err());
            protected["factors"]["atr"] = plan["factors"]["fast"].clone();
            let mut bound = sources.clone();
            bound.insert(
                "atr".to_string(),
                PublishedFactor::test_publication("atr", crate::factor_build::PRICE_ASSETS[0].1),
            );
            assert!(
                assemble(
                    &protected,
                    descriptor(entry),
                    &protected["factors"],
                    None,
                    &bound
                )
                .is_err()
            );
            bound.insert(
                "atr".to_string(),
                PublishedFactor::test_publication("atr", crate::factor_build::VOLUME_ASSETS[0].1),
            );
            let frozen = assemble(
                &protected,
                descriptor(entry),
                &protected["factors"],
                None,
                &bound,
            )
            .unwrap();
            assert_eq!(
                editor::editable(&frozen).unwrap()["strategy_parameters"],
                protected["strategy_parameters"]
            );
            for size in [json!({"notional":"200"}), json!({"equity_bps":"2000"})] {
                let mut scaled = plan.clone();
                scaled["strategy_parameters"][qty] = size.clone();
                let version = assemble(
                    &scaled,
                    descriptor(entry),
                    &scaled["factors"],
                    None,
                    &sources,
                )
                .unwrap();
                assert_eq!(
                    editor::editable(&version).unwrap()["strategy_parameters"][qty],
                    size
                );
                assert_ne!(callback["definition"], version["definition"]);
            }
            for size in [
                json!({"notional":"0"}),
                json!({"notional":"-2"}),
                json!({"equity_bps":"0"}),
                json!({"equity_bps":"10001"}),
                json!({"equity_bps":"01"}),
                json!({"notional":"1","equity_bps":"1"}),
                json!({"decimal":"1","notional":"1"}),
            ] {
                let mut bad = plan.clone();
                bad["strategy_parameters"][qty] = size;
                assert!(validate_strategy_plan(&bad).is_err());
            }
            let mut changed = plan.clone();
            changed["strategy_parameters"]["conditions"]["exit"]["items"][0]["op"] = json!("LT");
            let other = assemble(
                &changed,
                descriptor(entry),
                &changed["factors"],
                None,
                &sources,
            )
            .unwrap();
            assert_ne!(
                StrategyDefinition::from_record(&callback["definition"])
                    .unwrap()
                    .fingerprint(),
                StrategyDefinition::from_record(&other["definition"])
                    .unwrap()
                    .fingerprint()
            );
            request["research"][0]["alias"] = json!("unrelated");
            assert!(validate_research_strategy(&request).is_err());
            plan["factors"]["extra"] = plan["factors"]["slow"].clone();
            assert!(validate_strategy_plan(&plan).is_err());
        }
    }

    #[test]
    fn dual_research_opens_exact_sources_and_freezes_independent_conditions() {
        use crate::admission::strategy_view::tests::{FAST, SLOW};
        for (entry, market, id, qty) in [
            (
                SPOT_DUAL_ENTRY,
                "SPOT",
                "BTCUSDT.BINANCE",
                "target_quantity",
            ),
            (
                USDM_DUAL_ENTRY,
                "USDM",
                crate::integration::USDM_INSTRUMENT,
                "quantity",
            ),
        ] {
            let (base, mut sources) = inputs();
            let mut plan = json!({"target":{"entry_point":entry,"market":market,"instrument_id":id},
                "strategy_parameters":{"entry_direction":{"integer":"-1"},"exit_direction":{"integer":"1"},
                    "open_threshold":{"decimal":"-5"},"close_threshold":{"decimal":"3"},
                    "buy_offset_bps":{"integer":"10"},"sell_offset_bps":{"integer":"-15"}},
                "factors":{"entry_signal":base["factors"]["fast"],"exit_signal":base["factors"]["slow"]},"blend":null});
            plan["strategy_parameters"][qty] = json!({"decimal":"0.002"});
            let mut request = json!({"target":plan["target"],"strategy_parameters":plan["strategy_parameters"],
                "research":[{"alias":"exit_signal","run_id":SLOW,"publication_fingerprint":"1".repeat(64)},
                            {"alias":"entry_signal","run_id":FAST,"publication_fingerprint":"2".repeat(64)}]});
            validate_research_strategy(&request).unwrap();
            request["research"][0]["run_id"] = json!(FAST);
            request["research"][0]["publication_fingerprint"] = json!("2".repeat(64));
            validate_research_strategy(&request).unwrap();
            request["research"][0]["alias"] = json!("slow");
            assert!(validate_research_strategy(&request).is_err());
            let factors = BTreeMap::from([
                ("entry_signal".into(), sources.remove("fast").unwrap()),
                ("exit_signal".into(), sources.remove("slow").unwrap()),
            ]);
            let callback =
                assemble(&plan, descriptor(entry), &plan["factors"], None, &factors).unwrap();
            let restored = editor::editable(&callback).unwrap();
            assert_eq!(restored["target"]["market"], format!("BINANCE_{market}"));
            assert_eq!(restored["strategy_parameters"], plan["strategy_parameters"]);
            assert_eq!(
                restored["factors"]["entry_signal"]["parameters"]["period"],
                json!({"integer":"5"})
            );
            assert_eq!(
                restored["factors"]["exit_signal"]["parameters"]["period"],
                json!({"integer":"20"})
            );
            plan["strategy_parameters"]["entry_direction"] = json!({"integer":"0"});
            assert!(validate_strategy_plan(&plan).is_err());
        }
    }

    #[test]
    fn research_plan_requires_matching_targets_aliases_and_original_publication() {
        use crate::admission::strategy_view::tests::{FAST, SLOW};
        let (plan, factors) = inputs();
        let mut query = json!({"target":plan["target"],"strategy_parameters":plan["strategy_parameters"],"research":[
            {"alias":"slow","run_id":SLOW,"publication_fingerprint":"2".repeat(64)},
            {"alias":"fast","run_id":FAST,"publication_fingerprint":"1".repeat(64)}]});
        validate_research_strategy(&query).unwrap();
        query["research"][0]["alias"] = json!("fast");
        assert!(validate_research_strategy(&query).is_err());
        query["research"] =
            json!([{"alias":"signal","run_id":FAST,"publication_fingerprint":"1".repeat(64)}]);
        assert!(validate_research_strategy(&query).is_err());
        query["target"]["entry_point"] = json!(SPOT_THRESHOLD_ENTRY);
        query["strategy_parameters"]["open_threshold"] = json!({"decimal":"2"});
        query["strategy_parameters"]["close_threshold"] = json!({"decimal":"-2"});
        validate_research_strategy(&query).unwrap();
        query["target"]["entry_point"] = json!(USDM_THRESHOLD_ENTRY);
        assert!(validate_research_strategy(&query).is_err());
        query["target"]["market"] = json!("USDM");
        query["target"]["instrument_id"] = json!(crate::integration::USDM_INSTRUMENT);
        query["strategy_parameters"]
            .as_object_mut()
            .unwrap()
            .remove("target_quantity");
        query["strategy_parameters"]["quantity"] = json!({"decimal":"0.002"});
        validate_research_strategy(&query).unwrap();
        let factor = &factors["fast"];
        let mut study = crate::publication::ResearchComparison {
            factor: crate::runtime_generation::research_factor_record(factor),
            graph: "graph".into(),
            parameters: "params".into(),
        };
        check_study_binding(&study, factor, "graph", "params").unwrap();
        assert_eq!(
            check_study_binding(&study, factor, "other", "params"),
            Err(Error::Conflict)
        );
        assert_eq!(
            check_study_binding(&study, factor, "graph", "other"),
            Err(Error::Conflict)
        );
        study.factor["publication_command_id"] = json!(SLOW);
        assert_eq!(
            check_study_binding(&study, factor, "graph", "params"),
            Err(Error::Conflict)
        );
    }

    #[test]
    fn single_signal_freezes_thresholds_and_exact_parameters() {
        for (entry, market, instrument) in [
            (SPOT_THRESHOLD_ENTRY, "SPOT", "BTCUSDT.BINANCE"),
            (
                USDM_THRESHOLD_ENTRY,
                "USDM",
                crate::integration::USDM_INSTRUMENT,
            ),
        ] {
            let (mut plan, mut published) = inputs();
            plan["target"] =
                json!({"entry_point":entry,"market":market,"instrument_id":instrument});
            plan["factors"] = json!({"signal":plan["factors"]["fast"]});
            let factors = BTreeMap::from([("signal".into(), published.remove("fast").unwrap())]);
            let params = &mut plan["strategy_parameters"];
            if market == "USDM" {
                params.as_object_mut().unwrap().remove("target_quantity");
                params["quantity"] = json!({"decimal":"0.002"});
            }
            params["open_threshold"] = json!({"decimal":"2"});
            params["close_threshold"] = json!({"decimal":"-1"});
            let build = |v: &Value| assemble(v, descriptor(entry), &v["factors"], None, &factors);
            let callback = build(&plan).unwrap();
            let mut relative = plan.clone();
            let p = &mut relative["strategy_parameters"];
            p.as_object_mut().unwrap().remove("buy_limit");
            p["buy_offset_bps"] = json!({"integer":"5"});
            assert!(build(&relative).is_err());
            let p = &mut relative["strategy_parameters"];
            p.as_object_mut().unwrap().remove("sell_limit");
            p["sell_offset_bps"] = json!({"integer":"-5"});
            let parsed = callback_definition(&build(&relative).unwrap()).unwrap();
            assert_eq!(
                public_parameters(&parsed).unwrap(),
                relative["strategy_parameters"]
            );
            relative["strategy_parameters"]["sell_offset_bps"]["integer"] = json!("-10000");
            assert!(build(&relative).is_err());
            let definition = callback_definition(&callback).unwrap();
            assert_eq!(
                public_parameters(&definition).unwrap(),
                plan["strategy_parameters"]
            );
            assert_eq!(
                callback["factor_publications"]["signal"]["parameters"],
                json!({"period":5})
            );
            let mut reverse = plan.clone();
            reverse["strategy_parameters"]["signal_direction"] = json!({"integer":"-1"});
            assert!(build(&reverse).is_err());
            reverse["strategy_parameters"]["open_threshold"]["decimal"] = json!("-2");
            let reversed = build(&reverse).unwrap();
            assert_eq!(
                public_parameters(&callback_definition(&reversed).unwrap()).unwrap(),
                reverse["strategy_parameters"]
            );
            reverse["strategy_parameters"]["signal_direction"]["integer"] = json!("0");
            assert!(build(&reverse).is_err());
            plan["strategy_parameters"]["open_threshold"]["decimal"] = json!("0");
            assert_ne!(
                canonical(&build(&plan).unwrap()).unwrap().1,
                canonical(&callback).unwrap().1
            );
            for invalid in ["-2", "-0", "0.0", "1e2"] {
                plan["strategy_parameters"]["open_threshold"]["decimal"] = json!(invalid);
                assert!(build(&plan).is_err());
            }
        }
    }

    #[test]
    fn preview_binds_the_full_definition_and_draft_observation_hides_the_callback() {
        let (mut plan, published) = inputs();
        let assemble_mean = |plan: &Value| {
            assemble(
                plan,
                descriptor(MOVING_AVERAGE_ENTRY),
                &plan["factors"],
                None,
                &published,
            )
        };
        let callback = assemble_mean(&plan).unwrap();
        let body = json!({"strategy_id":"private.strategy.average","command_id":"5b2f770d-5fbb-4e03-b265-694d12ae4f55",
            "expected_revision_fingerprint":null,"expected_draft_fingerprint":null,"preview_fingerprint":canonical(&callback).unwrap().1});
        let save = save_request(&body, callback).unwrap();
        let (subject, _, _) = crate::admission::strategy_view::tests::strategy_fixture();
        let observed = status(json!({"draft":draft(&subject,&save)})).unwrap();
        assert!(observed.get("draft").is_none() && observed.get("callback").is_none());
        assert_eq!(observed["strategy_parameters"], plan["strategy_parameters"]);
        assert_eq!(
            observed["factor_revisions"][0]["factor_id"],
            "private.factor.sma"
        );
        let mut legacy = draft(&subject, &save);
        let definition = callback_definition(&legacy["callback"]).unwrap();
        let mut params = definition.params().clone();
        params.remove("buy_limit");
        params.remove("sell_limit");
        legacy["callback"]["definition"] = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "a".repeat(64),
            definition.factors().clone(),
            params,
            definition.input().clone(),
        )
        .unwrap()
        .to_record();
        assert_eq!(status(json!({"draft":legacy})), Err(Error::Conflict));
        plan["factors"]["fast"]["parameters"] = json!({});
        let default = assemble_mean(&plan).unwrap();
        plan["factors"]["fast"]["parameters"] = json!({"period":30});
        let explicit = assemble_mean(&plan).unwrap();
        assert_eq!(default["definition"], explicit["definition"]);
        assert_ne!(
            canonical(&default).unwrap().1,
            canonical(&explicit).unwrap().1
        );
        plan["factors"]["fast"]["parameters"]["period"] = json!(6);
        assert_eq!(
            save_request(&body, assemble_mean(&plan).unwrap()),
            Err(Error::Conflict)
        );
        plan["factors"]["fast"]["parameters"]["period"] = json!(0);
        assert!(assemble_mean(&plan).is_err());
        plan["factors"].as_object_mut().unwrap().remove("fast");
        assert!(validate_strategy_plan(&plan).is_err());
    }

    #[test]
    fn weighted_drafts_require_the_original_market_revision_aliases_and_signed_weights() {
        for (entry, market, instrument) in [
            (SPOT_BLEND_ENTRY, "SPOT", "BTCUSDT.BINANCE"),
            (
                USDM_BLEND_ENTRY,
                "USDM",
                crate::integration::USDM_INSTRUMENT,
            ),
        ] {
            let (mut plan, published) = inputs();
            let sources = plan["factors"].take();
            plan["factors"] = json!({});
            plan["blend"] =
                json!({"blend_id":"private.blend.trend","revision_fingerprint":"b".repeat(64)});
            plan["target"] =
                json!({"entry_point":entry,"market":market,"instrument_id":instrument});
            if market == "USDM" {
                plan["strategy_parameters"]
                    .as_object_mut()
                    .unwrap()
                    .remove("target_quantity");
                plan["strategy_parameters"]["quantity"] = json!({"decimal":"1"});
            }
            let mut saved = json!({"market":market,"instrument_id":instrument,"blend_id":"private.blend.trend",
                "revision_fingerprint":"b".repeat(64),"configuration_fingerprint":"c".repeat(64),
                "components":[{"alias":"fast","weight":"0.6"},{"alias":"slow","weight":"-0.4"}]});
            let build = |plan: &Value, config: &Value| {
                assemble(plan, descriptor(entry), &sources, Some(config), &published)
            };
            let callback = build(&plan, &saved).unwrap();
            let weights = blend_weights(&callback_definition(&callback).unwrap(), entry).unwrap();
            assert_eq!(weights["slow"], "-0.4");
            assert_eq!(weights["fast"], "0.6");
            let mut custom = plan.clone();
            custom["strategy_parameters"]["signal_direction"] = json!({"integer":"-1"});
            assert!(build(&custom, &saved).is_err());
            custom["strategy_parameters"]["open_threshold"] = json!({"decimal":"-2"});
            custom["strategy_parameters"]["close_threshold"] = json!({"decimal":"1"});
            let revised = build(&custom, &saved).unwrap();
            assert_ne!(callback, revised);
            assert_eq!(
                weights,
                blend_weights(&callback_definition(&revised).unwrap(), entry).unwrap()
            );
            custom["strategy_parameters"]["signal_direction"] = json!({"integer":"1"});
            assert!(build(&custom, &saved).is_err());
            let mut modified = plan.clone();
            modified["strategy_parameters"]["weight_q18_fast"] = json!({"integer":"1"});
            assert_eq!(build(&modified, &saved), Err(Error::Invalid));
            modified = plan.clone();
            modified["blend"]["revision_fingerprint"] = json!("e".repeat(64));
            assert_eq!(build(&modified, &saved), Err(Error::Conflict));
            saved["components"][0]["alias"] = json!("other");
            assert!(build(&plan, &saved).is_err());
            saved["market"] = json!("OTHER");
            assert_eq!(build(&plan, &saved), Err(Error::Conflict));
        }
    }
    #[test]
    fn risk_prices_freeze_in_the_preview_and_reject_stale_saves() {
        let (mut plan, sources) = inputs();
        let rules = strategy_requirements(&plan["target"]).unwrap();
        let mut target = plan["target"].clone();
        target["entry_point"] = json!(SPOT_CONDITIONAL_ENTRY);
        let conditional = strategy_requirements(&target).unwrap();
        for key in [
            "rearm_after_stop",
            "rearm_after_take_profit",
            "rearm_after_protection",
            "rearm_after_time",
            "rearm_after_signal",
            "rearm_after_drawdown",
            "fresh_reentry_confirm",
        ] {
            assert!(rules["optional_parameters"].get(key).is_none());
            assert_eq!(conditional["optional_parameters"][key], "integer");
            for value in ["0", "1"] {
                let mut invalid = plan.clone();
                invalid["strategy_parameters"][key] = json!({"integer":value});
                assert!(validate_strategy_plan(&invalid).is_err());
            }
        }
        for (key, n) in [
            ("partial_take_profit_r_milli", "1000"),
            ("partial_close_bps", "3000"),
            ("second_partial_take_profit_r_milli", "2000"),
            ("second_partial_close_bps", "3000"),
            ("take_profit_r_milli", "3000"),
            ("breakeven_trigger_r_milli", "1000"),
            ("trailing_trigger_r_milli", "2000"),
            ("trailing_stop_bps", "50"),
        ] {
            assert_eq!(rules["optional_parameters"][key], "integer");
            plan["strategy_parameters"][key] = json!({"integer":n});
        }
        assert!(validate_strategy_plan(&plan).is_err());
        plan["strategy_parameters"]["stop_loss_bps"] = json!({"integer":"200"});
        let freeze = |p: &Value| {
            assemble(
                p,
                descriptor(MOVING_AVERAGE_ENTRY),
                &p["factors"],
                None,
                &sources,
            )
            .unwrap()
        };
        let frozen = freeze(&plan);
        let body = json!({"strategy_id":"private.strategy.average","command_id":"5b2f770d-5fbb-4e03-b265-694d12ae4f55",
            "expected_revision_fingerprint":null,"expected_draft_fingerprint":null,"preview_fingerprint":canonical(&frozen).unwrap().1});
        let saved = save_request(&body, frozen.clone()).unwrap();
        let (subject, _, _) = crate::admission::strategy_view::tests::strategy_fixture();
        let observed = status(json!({"draft":draft(&subject,&saved)})).unwrap();
        assert_eq!(observed["strategy_parameters"], plan["strategy_parameters"]);
        let mut reentry = plan.clone();
        for (name, value) in [
            ("stop_cooldown_bars", "10"),
            ("take_profit_cooldown_bars", "0"),
            ("protection_cooldown_bars", "5"),
            ("time_cooldown_bars", "4"),
            ("signal_cooldown_bars", "2"),
            ("recovery_r_milli", "500"),
            ("recovery_confirm_bars", "2"),
            ("pullback_bps", "10"),
            ("pullback_confirm_bars", "3"),
            ("stop_size_bps", "5000"),
            ("take_profit_size_bps", "9000"),
            ("protection_size_bps", "7000"),
            ("time_size_bps", "6500"),
            ("signal_size_bps", "8000"),
            ("loss_size_after", "1"),
            ("loss_size_bps", "7500"),
            ("second_loss_size_after", "3"),
            ("second_loss_size_bps", "4000"),
            ("staged_size_restore", "1"),
            ("drawdown_trigger_bps", "300"),
            ("drawdown_size_bps", "7500"),
            ("drawdown_restore_bps", "100"),
            ("second_drawdown_trigger_bps", "600"),
            ("second_drawdown_size_bps", "4000"),
            ("second_drawdown_restore_bps", "400"),
            ("drawdown_restore_confirm_bars", "2"),
            ("drawdown_pause_bps", "900"),
            ("drawdown_pause_bars", "30"),
            ("drawdown_resume_bps", "500"),
            ("drawdown_probe_size_bps", "2000"),
            ("drawdown_probe_max_entries", "2"),
            ("drawdown_repause_bars", "60"),
            ("drawdown_reduce_bps", "700"),
            ("drawdown_reduce_close_bps", "5000"),
            ("second_drawdown_reduce_bps", "800"),
            ("second_drawdown_reduce_close_bps", "7500"),
            ("drawdown_exit_bps", "900"),
            ("daily_loss_trigger_bps", "50"),
            ("daily_loss_size_bps", "7500"),
            ("second_daily_loss_trigger_bps", "150"),
            ("second_daily_loss_size_bps", "4000"),
            ("daily_loss_restore_bps", "25"),
            ("second_daily_loss_restore_bps", "75"),
            ("daily_loss_restore_confirm_bars", "3"),
            ("daily_drawdown_trigger_bps", "50"),
            ("daily_drawdown_size_bps", "7500"),
            ("second_daily_drawdown_trigger_bps", "150"),
            ("second_daily_drawdown_size_bps", "4000"),
            ("daily_drawdown_restore_bps", "25"),
            ("second_daily_drawdown_restore_bps", "75"),
            ("daily_drawdown_restore_confirm_bars", "3"),
            ("daily_loss_reduce_bps", "100"),
            ("daily_loss_reduce_close_bps", "2500"),
            ("second_daily_loss_reduce_bps", "200"),
            ("second_daily_loss_reduce_close_bps", "5000"),
            ("daily_drawdown_reduce_bps", "100"),
            ("daily_drawdown_reduce_close_bps", "2500"),
            ("second_daily_drawdown_reduce_bps", "200"),
            ("second_daily_drawdown_reduce_close_bps", "5000"),
            ("max_daily_loss_bps", "300"),
            ("exit_on_daily_loss", "1"),
            ("max_daily_drawdown_bps", "500"),
            ("exit_on_daily_drawdown", "1"),
            ("drawdown_cooldown_bars", "5"),
            ("drawdown_reentry_size_bps", "6000"),
        ] {
            assert_eq!(rules["optional_parameters"][name], "integer");
            reentry["strategy_parameters"][name] = json!({"integer":value});
        }
        let preview = freeze(&reentry);
        assert_eq!(save_request(&body, preview.clone()), Err(Error::Conflict));
        let mut request = body.clone();
        request["preview_fingerprint"] = json!(canonical(&preview).unwrap().1);
        let saved = save_request(&request, preview).unwrap();
        let observed = status(json!({"draft":draft(&subject,&saved)})).unwrap();
        assert_eq!(
            observed["strategy_parameters"],
            reentry["strategy_parameters"]
        );
        let mut timed = plan.clone();
        for (name, value) in [
            ("progress_check_bars", "10"),
            ("progress_min_r_milli", "500"),
            ("second_progress_check_bars", "20"),
            ("second_progress_min_r_milli", "1500"),
            ("stagnation_bars", "8"),
            ("stagnation_after_partial", "1"),
            ("partial_timeout_bars", "15"),
            ("second_partial_timeout_bars", "5"),
        ] {
            assert_eq!(rules["optional_parameters"][name], "integer");
            timed["strategy_parameters"][name] = json!({"integer":value});
        }
        let preview = freeze(&timed);
        assert_ne!(preview["definition"], frozen["definition"]);
        assert_eq!(save_request(&body, preview.clone()), Err(Error::Conflict));
        let mut request = body.clone();
        request["preview_fingerprint"] = json!(canonical(&preview).unwrap().1);
        let saved = save_request(&request, preview).unwrap();
        let observed = status(json!({"draft":draft(&subject,&saved)})).unwrap();
        assert_eq!(
            observed["strategy_parameters"],
            timed["strategy_parameters"]
        );
        timed["strategy_parameters"]["stagnation_trigger_r_milli"] = json!({"integer":"2000"});
        assert!(validate_strategy_plan(&timed).is_err());
        let mut protected = plan.clone();
        protected["strategy_parameters"]
            .as_object_mut()
            .unwrap()
            .remove("trailing_stop_bps");
        for (key, value) in [
            ("profit_lock_trigger_r_milli", "1000"),
            ("profit_lock_r_milli", "500"),
            ("second_profit_lock_after_partial", "2"),
            ("second_profit_lock_r_milli", "1500"),
            ("trailing_stop_r_milli", "1000"),
        ] {
            assert_eq!(rules["optional_parameters"][key], "integer");
            protected["strategy_parameters"][key] = json!({"integer":value});
        }
        let locked = freeze(&protected);
        assert_ne!(locked["definition"], frozen["definition"]);
        assert_eq!(save_request(&body, locked.clone()), Err(Error::Conflict));
        let mut current = body.clone();
        current["preview_fingerprint"] = json!(canonical(&locked).unwrap().1);
        let saved = save_request(&current, locked).unwrap();
        let observed = status(json!({"draft":draft(&subject,&saved)})).unwrap();
        assert_eq!(
            observed["strategy_parameters"],
            protected["strategy_parameters"]
        );
        protected["strategy_parameters"]["trailing_giveback_bps"] = json!({"integer":"4000"});
        assert!(validate_strategy_plan(&protected).is_err());
        protected["strategy_parameters"]
            .as_object_mut()
            .unwrap()
            .remove("trailing_stop_r_milli");
        assert_eq!(
            save_request(&current, freeze(&protected)),
            Err(Error::Conflict)
        );
        plan["strategy_parameters"]["take_profit_r_milli"] = json!({"integer":"3200"});
        let edited = freeze(&plan);
        assert_ne!(frozen["definition"], edited["definition"]);
        assert_eq!(save_request(&body, edited), Err(Error::Conflict));
    }

    #[test]
    fn optional_order_parameters_keep_the_full_frozen_plan() {
        let (mut plan, _) = inputs();
        let rules = strategy_requirements(&plan["target"]).unwrap();
        for (key, limit) in [
            ("exit_on_daily_loss", "max_daily_loss_bps"),
            ("exit_on_daily_drawdown", "max_daily_drawdown_bps"),
        ] {
            assert_eq!(rules["optional_parameters"][key], "integer");
            let mut daily = plan.clone();
            daily["strategy_parameters"][key] = json!({"integer":"0"});
            validate_strategy_plan(&daily).unwrap();
            daily["strategy_parameters"][key] = json!({"integer":"1"});
            assert!(validate_strategy_plan(&daily).is_err());
            daily["strategy_parameters"][limit] = json!({"integer":"50"});
            validate_strategy_plan(&daily).unwrap();
            let prefix = key.strip_prefix("exit_on_").unwrap();
            daily["strategy_parameters"][format!("{prefix}_restore_confirm_bars")] =
                json!({"integer":"2"});
            assert!(validate_strategy_plan(&daily).is_err());
            daily["strategy_parameters"][format!("{prefix}_restore_bps")] = json!({"integer":"0"});
            assert!(validate_strategy_plan(&daily).is_err());
            daily["strategy_parameters"][format!("{prefix}_trigger_bps")] = json!({"integer":"10"});
            assert!(validate_strategy_plan(&daily).is_err());
            daily["strategy_parameters"][format!("{prefix}_size_bps")] = json!({"integer":"7000"});
            validate_strategy_plan(&daily).unwrap();
            daily["strategy_parameters"][format!("{prefix}_reduce_bps")] = json!({"integer":"25"});
            assert!(validate_strategy_plan(&daily).is_err());
            daily["strategy_parameters"][format!("{prefix}_reduce_close_bps")] =
                json!({"integer":"3000"});
            validate_strategy_plan(&daily).unwrap();
            daily["strategy_parameters"][format!("second_{prefix}_reduce_bps")] =
                json!({"integer":"50"});
            daily["strategy_parameters"][format!("second_{prefix}_reduce_close_bps")] =
                json!({"integer":"6000"});
            assert!(validate_strategy_plan(&daily).is_err());
            daily["strategy_parameters"][limit] = json!({"integer":"51"});
            validate_strategy_plan(&daily).unwrap();
            daily["strategy_parameters"][key] = json!({"integer":"2"});
            assert!(validate_strategy_plan(&daily).is_err());
        }
        for (k, n) in [
            ("max_pending_bars", "2"),
            ("cancel_on_reverse", "1"),
            ("take_profit_bps", "80"),
            ("stop_loss_bps", "30"),
            ("max_holding_bars", "60"),
            ("max_daily_entries", "5"),
            ("max_daily_loss_bps", "300"),
            ("max_daily_drawdown_bps", "500"),
        ] {
            assert_eq!(rules["optional_parameters"][k], "integer");
            plan["strategy_parameters"][k] = json!({"integer":n});
            validate_strategy_plan(&plan).unwrap();
            let mut bad = plan.clone();
            bad["strategy_parameters"][k] = json!({"integer":"-1"});
            assert!(validate_strategy_plan(&bad).is_err());
        }
        for (first, second, a, b) in [
            ("partial_take_profit_bps", "partial_close_bps", "40", "5000"),
            ("max_consecutive_losses", "loss_cooldown_bars", "3", "120"),
            ("entry_start_minute", "entry_end_minute", "1320", "120"),
        ] {
            assert_eq!(rules["optional_parameters"][first], "integer");
            assert_eq!(rules["optional_parameters"][second], "integer");
            plan["strategy_parameters"][first] = json!({"integer":a});
            assert!(validate_strategy_plan(&plan).is_err());
            plan["strategy_parameters"][second] = json!({"integer":b});
            validate_strategy_plan(&plan).unwrap();
        }
        for name in ["breakeven_after_partial", "trailing_after_partial"] {
            assert_eq!(rules["optional_parameters"][name], "integer");
            if name == "trailing_after_partial" {
                plan["strategy_parameters"]["trailing_stop_bps"] = json!({"integer":"20"});
            }
            plan["strategy_parameters"][name] = json!({"integer":"1"});
            validate_strategy_plan(&plan).unwrap();
            let mut bad = plan.clone();
            bad["strategy_parameters"][name] = json!({"integer":"2"});
            assert!(validate_strategy_plan(&bad).is_err());
        }
        let params = &mut plan["strategy_parameters"];
        params["second_partial_take_profit_bps"] = json!({"integer":"60"});
        params["second_partial_close_bps"] = json!({"integer":"3000"});
        params["trailing_after_partial"] = json!({"integer":"2"});
        validate_strategy_plan(&plan).unwrap();
        for (name, value) in [
            ("second_partial_take_profit_bps", "80"),
            ("second_partial_close_bps", "5000"),
            ("breakeven_after_partial", "3"),
        ] {
            let mut bad = plan.clone();
            bad["strategy_parameters"][name] = json!({"integer":value});
            assert!(validate_strategy_plan(&bad).is_err());
        }
        plan["strategy_parameters"]["hold_bars"] = json!({"integer":"1"});
        assert!(validate_strategy_plan(&plan).is_err());
    }

    #[test]
    fn reject_wrong_market_noncanonical_prices_and_invalid_signal_times() {
        let (mut plan, _) = inputs();
        let mut source = plan["factors"]["fast"].take();
        source["parameters"] = json!({});
        let alias = callback_factors(SPOT_MINUTE_ENTRY).unwrap()[0];
        plan["factors"] = json!({(alias):source});
        plan["target"]["entry_point"] = json!(SPOT_MINUTE_ENTRY);
        plan["strategy_parameters"]["open_at_ns"] = json!({"integer":"60000000000"});
        plan["strategy_parameters"]["close_at_ns"] = json!({"integer":"120000000000"});
        validate_strategy_plan(&plan).unwrap();
        for bad in ["0", "-1", "01", "0.0030"] {
            let mut bad_plan = plan.clone();
            bad_plan["strategy_parameters"]["target_quantity"] = json!({"decimal":bad});
            assert!(validate_strategy_plan(&bad_plan).is_err());
        }
        for bad in ["0", "60000000000", "120000000001"] {
            let mut bad_plan = plan.clone();
            bad_plan["strategy_parameters"]["close_at_ns"] = json!({"integer":bad});
            assert!(validate_strategy_plan(&bad_plan).is_err());
        }
        plan["target"]["market"] = json!("USDM");
        assert!(validate_strategy_plan(&plan).is_err());
    }
}
