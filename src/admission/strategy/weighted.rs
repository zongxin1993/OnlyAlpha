//! 组合修订只固定信号和权重。执行使用独立准入的分钟行情，不能读取研究标签。
use super::*;
use onlyalpha_calculation::factor_expr::{FactorExpr, Instruction};
use onlyalpha_domain::{market::OnlyBarSemantic, numeric::OnlyDecimal};
use onlyalpha_runtime::{
    research::time_series::Descriptive, trading::backtest::single_instrument_input_binding,
};
use onlyalpha_strategy::{definition::StrategyInputBinding, weighted as declared};

pub(in crate::admission) fn bound_aliases<'a>(
    entry: &str,
    record: &'a Value,
) -> Result<Vec<&'a str>> {
    if !is_blend(entry) {
        let aliases = callback_factors(entry)?;
        exact_fields(record, aliases)?;
        return Ok(aliases.to_vec());
    }
    let map = record.as_object().ok_or(Error::Invalid)?;
    if !(2..=8).contains(&map.len()) || !map.keys().all(|alias| declared::valid_alias(alias)) {
        return Err(Error::Invalid);
    }
    let mut aliases = map.keys().map(String::as_str).collect::<Vec<_>>();
    aliases.sort_unstable();
    Ok(aliases)
}

pub(crate) fn blend_weights(
    definition: &StrategyDefinition,
    entry: &str,
) -> Result<BTreeMap<String, String>> {
    let quantity = match entry {
        SPOT_BLEND_ENTRY => "target_quantity",
        USDM_BLEND_ENTRY => "quantity",
        _ => return Err(Error::Invalid),
    };
    let params = definition.params();
    let weights = declared::weights(params).map_err(|_| Error::Invalid)?;
    if params.len()!=weights.len()+3
        || !weights.keys().copied().eq(definition.factors().keys().map(String::as_str))
        || [quantity,"buy_limit","sell_limit"].iter().any(|&key|
            !matches!(params.get(key),Some(StrategyParameter::Decimal(value)) if !value.is_zero()&&!value.is_negative()))
    {
        return Err(Error::Invalid);
    }
    Ok(weights
        .into_iter()
        .map(|(name, weight)| (name.to_owned(), weight))
        .collect())
}

// 复演按原件独立取值，和作者回调共用确定性定点算术。
pub(crate) fn blend_value(
    params: &BTreeMap<String, StrategyParameter>,
    values: &BTreeMap<String, Option<OnlyDecimal>>,
) -> Result<Option<OnlyDecimal>> {
    let inputs = declared::signal_inputs(
        params,
        values
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_ref())),
    )
    .map_err(|_| Error::Corrupt)?;
    inputs
        .map(|rows| {
            Descriptive::weighted_signal(&rows)
                .map_err(|_| Error::Corrupt)?
                .parse()
                .map_err(|_| Error::Corrupt)
        })
        .transpose()
}

// 仅接受当前有独立金样认证的三类收盘信号，保留实际编译指令和依赖顺序。
pub(super) fn nodes(expr: &FactorExpr) -> Result<Value> {
    if !crate::factor_build::is_close_mean(expr)
        && !matches!(
            expr.canonical(),
            "$close"
                | "Sub(exact_rolling_mean($close, 3), $close)"
                | "Sub(Mean($close, 3), $close)"
        )
    {
        return Err(Error::Conflict);
    }
    let mut nodes = Vec::new();
    for (index, instruction) in expr.instructions().iter().enumerate() {
        let node = match instruction {
            Instruction::Input(field) if field == "close" => json!({"index":index,"field":field}),
            Instruction::Op { kernel, inputs, .. } => {
                let mut op =
                    json!({"index":index,"type_id":kernel.operator().type_id(),"inputs":inputs});
                if index == 1 {
                    op["window"] = json!(expr.minimum_observations());
                }
                op
            }
            _ => return Err(Error::Conflict),
        };
        nodes.push(node);
    }
    Ok(Value::Array(nodes))
}

pub(super) fn validate_fields(callback: &Value) -> Result<()> {
    let mut fields = vec![
        "schema_version",
        "interface_version",
        "entry_point",
        "executable_sha256",
        "catalog_generation_fingerprint",
        "definition",
        "factor_publications",
    ];
    if is_blend(text(&callback["entry_point"])?) {
        fields.extend([
            "blend_id",
            "blend_revision_fingerprint",
            "configuration_fingerprint",
        ]);
    }
    exact_fields(callback, &fields)
}

fn market_input(entry: &str, market: &str, instrument: &str) -> Result<StrategyInputBinding> {
    use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
    let profile = match (entry, market) {
        (SPOT_BLEND_ENTRY, "SPOT") if crate::market_source::spot_pair(instrument) => {
            MINUTE_SPOT_PROFILE
        }
        (USDM_BLEND_ENTRY, "USDM") if instrument == crate::integration::USDM_INSTRUMENT => {
            MINUTE_USDM_PROFILE
        }
        _ => return Err(Error::Conflict),
    };
    single_instrument_input_binding(
        &instrument.parse().map_err(|_| Error::Corrupt)?,
        &OnlyBarSemantic::fixed_duration(1.into(), None).map_err(|_| Error::Corrupt)?,
        &crate::worker::minute::calculation::calendar(profile).map_err(|_| Error::Corrupt)?,
    )
    .map_err(|_| Error::Corrupt)
}

pub(super) struct Linked {
    pub(super) evidence: Value,
    members: BTreeMap<String, Value>,
}

impl Linked {
    fn bind(callback: &Value, definition: &StrategyDefinition, config: &Value) -> Result<Self> {
        let entry = text(&callback["entry_point"])?;
        let mut weights = blend_weights(definition, entry)?;
        if config["blend_id"] != callback["blend_id"]
            || config["revision_fingerprint"] != callback["blend_revision_fingerprint"]
            || config["configuration_fingerprint"] != callback["configuration_fingerprint"]
            || definition.input()
                != &market_input(
                    entry,
                    text(&config["market"])?,
                    text(&config["instrument_id"])?,
                )?
        {
            return Err(Error::Conflict);
        }
        let mut members = BTreeMap::new();
        for member in config["components"].as_array().ok_or(Error::Corrupt)? {
            let alias = text(&member["alias"])?;
            if weights.remove(alias).as_deref() != Some(text(&member["weight"])?) {
                return Err(Error::Conflict);
            }
            members.insert(alias.to_owned(), member["publication"].clone());
        }
        if !weights.is_empty() {
            return Err(Error::Conflict);
        }
        let evidence = json!({"blend_id":config["blend_id"],"blend_revision_fingerprint":config["revision_fingerprint"],
            "configuration_fingerprint":config["configuration_fingerprint"],"market":config["market"],"instrument_id":config["instrument_id"]});
        Ok(Self { evidence, members })
    }

    pub(super) fn check(
        &self,
        alias: &str,
        source: &Value,
        revision: &str,
        parameters: &str,
        graph: &str,
    ) -> Result<()> {
        let info = self.members.get(alias).ok_or(Error::Corrupt)?;
        if info["factor_id"] != source["factor_id"]
            || info["factor_revision_fingerprint"] != revision
            || info["parameters_fingerprint"] != parameters
            || info["graph_fingerprint"] != graph
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

pub(super) async fn linked(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    callback: &Value,
    definition: &StrategyDefinition,
) -> Result<Option<Linked>> {
    if !is_blend(text(&callback["entry_point"])?) {
        return Ok(None);
    }
    let config = crate::admission::blend::original(
        tx,
        subject,
        text(&callback["blend_id"])?,
        pin(&callback["blend_revision_fingerprint"])?,
    )
    .await?;
    Linked::bind(callback, definition, &config).map(Some)
}

pub(in crate::admission) async fn verify_blend_instrument(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    callback: &Value,
    instrument: &Value,
) -> Result<()> {
    if !is_blend(text(&callback["entry_point"])?) {
        return Ok(());
    }
    if let Some(config) = linked(tx, subject, callback, &callback_definition(callback)?).await?
        && &config.evidence["instrument_id"] != instrument
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

// 历史重开只读原发布与有效参数，不能依赖当前可执行文件或重新构建 READY。
pub(super) async fn reopen(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    callback: &Value,
) -> Result<()> {
    validate_fields(callback).map_err(|_| Error::Corrupt)?;
    let entry = text(&callback["entry_point"])?;
    if !is_blend(entry) {
        return Ok(());
    }
    let definition = callback_definition(callback).map_err(|_| Error::Corrupt)?;
    let config = linked(tx, subject, callback, &definition)
        .await?
        .ok_or(Error::Corrupt)?;
    for (alias, binding) in definition.factors() {
        let source = &callback["factor_publications"][alias];
        let (confirmation, publication) = publication_commands(entry, source)?;
        let published = load_confirmed_publication(tx, subject, &confirmation, &publication)
            .await
            .map_err(factor_error)?;
        let preview = crate::factor_build::preview_parameters(
            &published,
            &parse_parameters(&source["parameters"])?,
        )
        .map_err(|_| Error::Corrupt)?;
        if published.factor_id() != text(&source["factor_id"])?
            || binding.revision != published.revision_fingerprint()
            || binding.expression_sha256 != preview.expression_sha256
        {
            return Err(Error::Corrupt);
        }
        nodes(&preview.expression)?;
        config.check(
            alias,
            source,
            &binding.revision,
            &preview.effective.fingerprint,
            preview.expression.fingerprint(),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_strategy::{
        callback::{
            StrategyParameter::{Decimal, Integer},
            StrategySchedule,
        },
        definition::FactorBinding,
    };

    #[test]
    fn blend_revision_binds_market_alias_parameters_graph_and_signed_weights() {
        let instrument = "BTCUSDT.BINANCE";
        let params = BTreeMap::from([
            ("target_quantity".into(), Decimal("1".parse().unwrap())),
            ("buy_limit".into(), Decimal("101".parse().unwrap())),
            ("sell_limit".into(), Decimal("99".parse().unwrap())),
            ("weight_q18_fast".into(), Integer(600_000_000_000_000_000)),
            ("weight_q18_close".into(), Integer(-400_000_000_000_000_000)),
        ]);
        let factors = ["fast", "close"]
            .into_iter()
            .map(|alias| {
                (
                    alias.to_owned(),
                    FactorBinding {
                        revision: "c".repeat(64),
                        expression_sha256: "a".repeat(64),
                    },
                )
            })
            .collect();
        let definition = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "d".repeat(64),
            factors,
            params,
            market_input(SPOT_BLEND_ENTRY, "SPOT", instrument).unwrap(),
        )
        .unwrap();
        let source = json!({"factor_id":"private.factor.example"});
        let callback = json!({"schema_version":2,"interface_version":CALLBACK_WIT_VERSION,
            "entry_point":SPOT_BLEND_ENTRY,"definition":definition.to_record(),
            "executable_sha256":"e".repeat(64),"catalog_generation_fingerprint":"d".repeat(64),
            "factor_publications":{"fast":source,"close":source},"blend_id":"private.blend.example",
            "blend_revision_fingerprint":"f".repeat(64),"configuration_fingerprint":"0".repeat(64)});
        let published = json!({"factor_id":source["factor_id"],"factor_revision_fingerprint":"c".repeat(64),
            "graph_fingerprint":"a".repeat(64),"parameters_fingerprint":"b".repeat(64)});
        let config = json!({"market":"SPOT","instrument_id":instrument,
        "blend_id":callback["blend_id"],"revision_fingerprint":callback["blend_revision_fingerprint"],
        "configuration_fingerprint":callback["configuration_fingerprint"],"components":[
            {"alias":"close","weight":"-0.4","publication":published},
            {"alias":"fast","weight":"0.6","publication":published}
        ]});
        validate_fields(&callback).unwrap();
        let definition = callback_definition(&callback).unwrap();
        let link = Linked::bind(&callback, &definition, &config).unwrap();
        let revision = "c".repeat(64);
        let params = "b".repeat(64);
        let graph = "a".repeat(64);
        link.check("fast", &source, &revision, &params, &graph)
            .unwrap();
        assert!(
            link.check("fast", &source, &revision, &graph, &graph)
                .is_err()
        );
        assert!(
            link.check("fast", &source, &revision, &params, &params)
                .is_err()
        );
        assert!(
            link.check("fast", &source, &graph, &params, &graph)
                .is_err()
        );
        for field in [
            "market",
            "instrument_id",
            "blend_id",
            "revision_fingerprint",
            "configuration_fingerprint",
        ] {
            let mut other = config.clone();
            other[field] = json!("swapped");
            assert!(
                Linked::bind(&callback, &definition, &other).is_err(),
                "{field}"
            );
        }
        let mut other = config.clone();
        other["components"][0]["weight"] = json!("0.4");
        assert!(Linked::bind(&callback, &definition, &other).is_err());
        other["components"][0] = config["components"][1].clone();
        assert!(Linked::bind(&callback, &definition, &other).is_err());
        assert!(blend_weights(&definition, USDM_BLEND_ENTRY).is_err());
        let mut legacy = callback.clone();
        legacy["entry_point"] = json!(MOVING_AVERAGE_ENTRY);
        assert!(validate_fields(&legacy).is_err());
        assert!(bound_aliases(MOVING_AVERAGE_ENTRY, &legacy["factor_publications"]).is_err());
        let mut values = BTreeMap::from([
            ("fast".into(), Some("3".parse().unwrap())),
            ("close".into(), Some("4".parse().unwrap())),
        ]);
        assert_eq!(
            blend_value(definition.params(), &values).unwrap(),
            Some("0.2".parse().unwrap())
        );
        values.insert("close".into(), None);
        assert_eq!(blend_value(definition.params(), &values).unwrap(), None);
    }

    #[test]
    fn blend_nodes_use_certified_close_graphs_only() {
        let close = nodes(&FactorExpr::compile("$close").unwrap()).unwrap();
        assert_eq!(close, json!([{"index":0,"field":"close"}]));
        let mean = nodes(&FactorExpr::compile("Mean($close, 4)").unwrap()).unwrap();
        assert_eq!(mean[1]["window"], 4);
        let distance =
            nodes(&FactorExpr::compile("Sub(Mean($close, 3), $close)").unwrap()).unwrap();
        assert_eq!(distance[1]["window"], 3);
        assert!(
            distance.as_array().unwrap().last().unwrap()["inputs"]
                .as_array()
                .is_some_and(|items| items.len() == 2)
        );
        assert!(nodes(&FactorExpr::compile("Sub(Mean($close, 5), $close)").unwrap()).is_err());
    }
}
