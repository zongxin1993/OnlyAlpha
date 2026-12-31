//! 从原策略和因子发布重建只读版本。研究对照只比较已核对的身份，不生成交易资格。
use super::{
    AdmissionError as Error, AuthenticatedSubject, CommandId, admission_error,
    application::read_error,
    backtest::{pin, text},
    exact_fields,
    operator::parse_parameters,
    strategy::{self, MOVING_AVERAGE_ENTRY, callback_definition, publication_commands},
};
use crate::{
    factor_build::{ParameterPreview, preview_parameters},
    factor_confirmation::{PublishedFactor, load_confirmed_publication},
    memory::MemoryManager,
    publication::{self, ResearchComparison},
    runtime_generation::research_factor_record,
    storage::{AuthoritySession, AuthorityTransaction, PostgresSettings},
};
use onlyalpha_json::{Value, json};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, Error>;

pub(super) struct Reference<'a> {
    pub(super) run: CommandId,
    pub(super) publication: &'a str,
}

pub(super) fn references(input: &Value) -> Result<BTreeMap<&str, Reference<'_>>> {
    let rows = input["research"]
        .as_array()
        .filter(|r| (1..=8).contains(&r.len()))
        .ok_or(Error::Invalid)?;
    let mut refs = BTreeMap::new();
    for row in rows {
        exact_fields(row, &["alias", "run_id", "publication_fingerprint"])?;
        let alias = text(&row["alias"])?;
        let reference = Reference {
            run: CommandId::parse(text(&row["run_id"])?)?,
            publication: pin(&row["publication_fingerprint"])?,
        };
        if !onlyalpha_strategy::weighted::valid_alias(alias)
            || refs.insert(alias, reference).is_some()
        {
            return Err(Error::Invalid);
        }
    }
    // 条件策略可只使用一个自定义别名。读取固定策略后核对完整集合。
    Ok(refs)
}

pub(crate) fn validate_strategy_query(input: &Value, compare: bool) -> Result<()> {
    if compare {
        exact_fields(
            input,
            &["strategy_id", "strategy_revision_fingerprint", "research"],
        )?;
        references(input)?;
    } else {
        exact_fields(input, &["strategy_id", "strategy_revision_fingerprint"])?;
    }
    strategy::strategy_id(&input["strategy_id"])?;
    pin(&input["strategy_revision_fingerprint"])?;
    Ok(())
}

struct Link {
    factor: Value,
    preview: ParameterPreview,
}

impl Link {
    fn identity(&self, alias: &str) -> Value {
        json!({"alias":alias,"factor_id":self.factor["factor_id"],
            "factor_revision_fingerprint":self.factor["revision_fingerprint"]})
    }

    fn detail(&self, alias: &str) -> Value {
        let mut item = self.identity(alias);
        item["effective_parameters_json"] = json!(self.preview.effective.payload);
        item["parameters_fingerprint"] = json!(self.preview.effective.fingerprint);
        item["graph_fingerprint"] = json!(self.preview.expression.fingerprint());
        item["expression_sha256"] = json!(self.preview.expression_sha256);
        item["warmup_rows"] = json!(self.preview.warmup_rows);
        item
    }
}

pub(super) struct View {
    pub(super) entry: String,
    pub(super) blend: Option<Value>,
    parent: Value,
    definition: onlyalpha_strategy::definition::StrategyDefinition,
    factors: BTreeMap<String, Link>,
}

impl View {
    pub(super) fn matches_market(&self, market: &str, instrument: &str) -> Result<bool> {
        // 这里只核对市场与标的。下一开盘策略可有不同的日历和可见性，执行仍独立核验全部输入。
        match strategy::market_input(&self.entry, market, instrument) {
            Ok(input) => Ok(self.definition.input().universe_sha256 == input.universe_sha256),
            Err(Error::Conflict) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) fn links(&self) -> Value {
        Value::Array(
            self.factors
                .iter()
                .map(|(alias, link)| link.identity(alias))
                .collect(),
        )
    }

    fn detail(&self, input: &Value) -> Value {
        let factors = self
            .factors
            .iter()
            .map(|(alias, link)| link.detail(alias))
            .collect::<Vec<_>>();
        let mut result = json!({"strategy_id":input["strategy_id"],"strategy_revision_fingerprint":input["strategy_revision_fingerprint"],
            "parent_revision_fingerprint":self.parent,"definition_fingerprint":self.definition.fingerprint(),
            "entry_point":self.entry,"factors":factors});
        if let Some(blend) = &self.blend {
            result["blend"] = blend.clone();
        }
        result
    }

    fn matches_profile(&self, profile: Option<&str>) -> bool {
        use crate::runtime_generation::{
            BACKTEST_PROFILE, MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE,
        };

        let params = self.definition.params();
        matches!(
            (
                profile,
                self.entry.as_str(),
                params.len() - onlyalpha_strategy::management::Management::count(params)
            ),
            (Some(BACKTEST_PROFILE), MOVING_AVERAGE_ENTRY, 1)
                | (
                    Some(MINUTE_SPOT_PROFILE),
                    strategy::SPOT_CONDITIONAL_ENTRY,
                    4
                )
                | (
                    Some(MINUTE_USDM_PROFILE),
                    strategy::USDM_CONDITIONAL_ENTRY,
                    4
                )
                | (Some(MINUTE_SPOT_PROFILE), strategy::SPOT_DUAL_ENTRY, 7)
                | (Some(MINUTE_USDM_PROFILE), strategy::USDM_DUAL_ENTRY, 7)
                | (Some(MINUTE_SPOT_PROFILE), MOVING_AVERAGE_ENTRY, 3)
                | (Some(MINUTE_USDM_PROFILE), strategy::USDM_MEAN_ENTRY, 3)
                | (Some(MINUTE_SPOT_PROFILE), strategy::SPOT_MINUTE_ENTRY, 5)
                | (Some(MINUTE_USDM_PROFILE), strategy::USDM_MINUTE_ENTRY, 5)
                | (
                    Some(MINUTE_SPOT_PROFILE),
                    strategy::SPOT_THRESHOLD_ENTRY,
                    5..=6
                )
                | (
                    Some(MINUTE_USDM_PROFILE),
                    strategy::USDM_THRESHOLD_ENTRY,
                    5..=6
                )
                | (
                    Some(MINUTE_SPOT_PROFILE),
                    strategy::SPOT_BLEND_ENTRY,
                    5..=14
                )
                | (
                    Some(MINUTE_USDM_PROFILE),
                    strategy::USDM_BLEND_ENTRY,
                    5..=14
                )
        )
    }

    pub(super) fn preflight(
        &self,
        input: &Value,
        start: i64,
        end: i64,
        bars: u64,
    ) -> Result<Value> {
        let profile = text(&input["profile"])?;
        let instrument = text(&input["source"]["instrument_id"])?;
        let market = if profile == crate::runtime_generation::MINUTE_USDM_PROFILE {
            "USDM"
        } else {
            "SPOT"
        };
        if !self.matches_profile(Some(profile)) || !self.matches_market(market, instrument)? {
            return Err(Error::Conflict);
        }
        if profile != crate::runtime_generation::BACKTEST_PROFILE
            && self.definition.input() != &strategy::market_input(&self.entry, market, instrument)?
        {
            return Err(Error::Conflict);
        }
        let warmup = self
            .factors
            .iter()
            .map(|(alias, link)| {
                link.preview.warmup_rows + u32::from(self.definition.previous_for(alias))
            })
            .max()
            .ok_or(Error::Corrupt)?;
        if u64::from(warmup) >= bars {
            return Err(Error::Conflict);
        }
        for key in ["open_at_ns", "close_at_ns"] {
            if let Some(onlyalpha_strategy::callback::StrategyParameter::Integer(time)) =
                self.definition.params().get(key)
                && (*time <= start || *time >= end)
            {
                return Err(Error::Conflict);
            }
        }
        Ok(
            json!({"profile":profile,"instrument_id":instrument,"entry_point":self.entry,
            "definition_fingerprint":self.definition.fingerprint(),"bar_count":bars.to_string(),"warmup_rows":warmup}),
        )
    }

    pub(super) fn backtest_detail(&self, origin: &Value, spec: &Value) -> Result<Value> {
        let compatible = self.matches_profile(spec["profile"].as_str());
        if !compatible
            || spec["strategy_revision"] != origin["strategy_revision_fingerprint"]
            || spec["strategy_fingerprint"] != self.definition.fingerprint()
        {
            return Err(Error::Corrupt);
        }
        // 纳秒整数和数量、限价均以规范字符串传输，保留原定义的参数类型。
        let parameters = strategy::public_parameters(&self.definition)?;
        Ok(json!({"profile":spec["profile"],
            "runtime_generation_fingerprint":spec["runtime_generation_fingerprint"],
            "strategy":self.detail(origin),"strategy_parameters":parameters}))
    }

    pub(super) fn check_aliases(&self, refs: &BTreeMap<&str, Reference<'_>>) -> Result<()> {
        if !self
            .factors
            .keys()
            .map(String::as_str)
            .eq(refs.keys().copied())
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub(super) fn compare_factor(
        &self,
        alias: &str,
        actual: &ResearchComparison,
    ) -> Result<[bool; 3]> {
        let expected = self.factors.get(alias).ok_or(Error::Invalid)?;
        Ok([
            expected.factor == actual.factor,
            expected.preview.effective.fingerprint == actual.parameters,
            expected.preview.expression.fingerprint() == actual.graph,
        ])
    }

    pub(super) fn compare(
        &self,
        input: &Value,
        results: BTreeMap<&str, (Reference<'_>, ResearchComparison)>,
    ) -> Result<Value> {
        let mut comparisons = Vec::new();
        let mut all_matched = true;
        if results.len() != self.factors.len() {
            return Err(Error::Invalid);
        }
        for (alias, (reference, actual)) in results {
            let [same_factor, same_parameters, same_graph] = self.compare_factor(alias, &actual)?;
            all_matched &= same_factor && same_parameters && same_graph;
            comparisons.push(json!({"alias":alias,"run_id":reference.run.as_str(),
                "publication_fingerprint":reference.publication,
                "same_factor":same_factor,"same_parameters":same_parameters,"same_graph":same_graph}));
        }
        Ok(
            json!({"strategy_id":input["strategy_id"],"strategy_revision_fingerprint":input["strategy_revision_fingerprint"],
            "all_matched":all_matched,"comparisons":comparisons}),
        )
    }
}

pub(super) fn resolve(
    subject: &AuthenticatedSubject,
    revision: &Value,
    mut publications: BTreeMap<String, PublishedFactor>,
) -> Result<View> {
    let callback = &revision["callback"];
    let entry = text(&callback["entry_point"]).map_err(|_| Error::Corrupt)?;
    let definition = callback_definition(callback).map_err(|_| Error::Corrupt)?;
    let mut factors = BTreeMap::new();
    for (alias, binding) in definition.factors() {
        let source = &callback["factor_publications"][alias];
        let published = publications.remove(alias).ok_or(Error::Corrupt)?;
        if published.owner_subject_id() != subject.id() {
            return Err(Error::Denied);
        }
        if source["factor_id"] != published.factor_id()
            || binding.revision != published.revision_fingerprint()
            || source["confirmation_command_id"] != published.confirmation_command_id().as_str()
            || source["publication_command_id"] != published.publication_command_id().as_str()
        {
            return Err(Error::Corrupt);
        }
        let parameters = parse_parameters(&source["parameters"]).map_err(|_| Error::Corrupt)?;
        let preview = preview_parameters(&published, &parameters).map_err(|_| Error::Corrupt)?;
        if binding.expression_sha256 != preview.expression_sha256 {
            return Err(Error::Corrupt);
        }
        strategy::verify_factor_expression(
            entry,
            definition.params().len()
                == 3 + onlyalpha_strategy::management::Management::count(definition.params()),
            &preview.expression,
            &preview.effective.payload,
            preview.bound_asset,
        )
        .map_err(|_| Error::Corrupt)?;
        factors.insert(
            alias.clone(),
            Link {
                factor: research_factor_record(&published),
                preview,
            },
        );
    }
    if !publications.is_empty()
        || (strategy::is_average(entry)
            && factors["fast"].preview.warmup_rows >= factors["slow"].preview.warmup_rows)
    {
        return Err(Error::Corrupt);
    }
    let blend = if matches!(
        entry,
        strategy::SPOT_BLEND_ENTRY | strategy::USDM_BLEND_ENTRY
    ) {
        let weights = strategy::blend_weights(&definition, entry).map_err(|_| Error::Corrupt)?;
        Some(
            json!({"blend_id":text(&callback["blend_id"])?,"blend_revision_fingerprint":pin(&callback["blend_revision_fingerprint"])?,
            "configuration_fingerprint":pin(&callback["configuration_fingerprint"])?,"weights":weights}),
        )
    } else {
        None
    };
    Ok(View {
        blend,
        entry: entry.to_owned(),
        parent: revision["parent_revision_fingerprint"].clone(),
        definition,
        factors,
    })
}

pub(super) async fn load(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    origin: &Value,
) -> Result<View> {
    let revision = strategy::strategy_revision(authority, subject, origin).await?;
    load_record(authority, subject, &revision).await
}

pub(super) async fn load_record(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    revision: &Value,
) -> Result<View> {
    let callback = &revision["callback"];
    let entry = text(&callback["entry_point"]).map_err(|_| Error::Corrupt)?;
    let aliases = strategy::bound_aliases(entry, &callback["factor_publications"])
        .map_err(|_| Error::Corrupt)?;
    let mut verified = BTreeMap::new();
    for alias in aliases {
        let (confirmation, publication) =
            publication_commands(entry, &callback["factor_publications"][alias])
                .map_err(|_| Error::Corrupt)?;
        let factor =
            load_confirmed_publication(authority.sql(), subject, &confirmation, &publication)
                .await
                .map_err(strategy::factor_error)?;
        verified.insert(alias.to_owned(), factor);
    }
    resolve(subject, revision, verified)
}

pub(super) async fn lookup(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    input: &Value,
    compare: bool,
) -> Result<View> {
    if !subject.requires_source_check() {
        return Err(Error::Denied);
    }
    validate_strategy_query(input, compare)?;
    AuthoritySession::connect(settings)
        .await?
        .control_snapshot(async |authority| load(authority, subject, input).await)
        .await
}

pub(super) async fn inspect(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    input: &Value,
) -> Result<Value> {
    Ok(lookup(settings, subject, input, false).await?.detail(input))
}

pub(super) async fn compare(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    input: &Value,
    manager: &MemoryManager,
) -> std::result::Result<Value, Value> {
    let view = lookup(settings, subject, input, true)
        .await
        .map_err(admission_error)?;
    let refs = references(input).map_err(admission_error)?;
    view.check_aliases(&refs).map_err(admission_error)?;
    let mut results = BTreeMap::new();
    // 只读核对每份确切发布，逐份释放原成员和预留。任一缺证或失权都不交付部分结论。
    for (alias, reference) in refs {
        let actual = publication::research_comparison(
            subject,
            &reference.run,
            reference.publication,
            manager,
        )
        .await
        .map_err(read_error)?;
        results.insert(alias, (reference, actual));
    }
    view.compare(input, results).map_err(admission_error)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::factor_build::PreparedBuild;
    use onlyalpha_strategy::{
        callback::{StrategyParameter, StrategySchedule},
        definition::{FactorBinding, StrategyDefinition},
    };

    pub(crate) const FAST: &str = "9e48a870-531a-464f-a96c-63e55950077c";
    pub(crate) const SLOW: &str = "0bf221ad-470e-4c40-b121-1cfe96335e1c";

    pub(crate) fn strategy_fixture() -> (
        AuthenticatedSubject,
        Value,
        BTreeMap<String, PublishedFactor>,
    ) {
        mean_fixture(sma_bindings([5, 20]), true)
    }

    pub(crate) fn average_fixture(
        perpetual: bool,
    ) -> (
        AuthenticatedSubject,
        Value,
        BTreeMap<String, PublishedFactor>,
    ) {
        let (subject, mut record, factors) = strategy_fixture();
        if perpetual {
            let entry = strategy::USDM_MEAN_ENTRY;
            let input =
                strategy::market_input(entry, "USDM", crate::integration::USDM_INSTRUMENT).unwrap();
            let mean = &mut record["callback"];
            mean["entry_point"] = json!(entry);
            mean["definition"]["universe_sha256"] = json!(input.universe_sha256);
            mean["definition"]["calendar_version"] = json!(input.calendar_version);
            let p = &mut mean["definition"]["params"];
            p["quantity"] = p
                .as_object_mut()
                .unwrap()
                .remove("target_quantity")
                .unwrap();
        }
        (subject, record, factors)
    }

    type TestBindings = [(&'static str, PublishedFactor, Value); 2];

    #[test]
    fn condition_preflight_only_delays_the_referenced_series() {
        for (delayed, other, first) in [("fast", "slow", 20), ("slow", "fast", 21)] {
            let (subject, mut record, publications) = mean_fixture(sma_bindings([5, 20]), true);
            let callback = &mut record["callback"];
            callback["entry_point"] = json!(strategy::SPOT_CONDITIONAL_ENTRY);
            callback["definition"]["params"]["conditions"] = json!({
                "entry":{"mode":"ALL","items":[{"left":{"factor":other},"op":"GT","right":{"previous":delayed}}]},
                "exit":{"mode":"ANY","items":[{"left":{"factor":"fast"},"op":"LT","right":{"factor":"slow"}}]}});
            let view = resolve(&subject, &record, publications).unwrap();
            let input = json!({"profile":crate::runtime_generation::MINUTE_SPOT_PROFILE,"source":{"instrument_id":"BTCUSDT.BINANCE"}});
            let check = |n: i64| view.preflight(&input, 0, n * 60_000_000_000, n as u64);
            assert_eq!(check(first - 1), Err(Error::Conflict));
            assert_eq!(check(first).unwrap()["warmup_rows"], first - 1);
        }
    }
    #[test]
    fn preflight_checks_strategy_profile_instrument_and_exact_warmup_boundary() {
        let (subject, record, publications) = mean_fixture(sma_bindings([5, 20]), true);
        let view = resolve(&subject, &record, publications).unwrap();
        let mut input = json!({"profile":crate::runtime_generation::MINUTE_SPOT_PROFILE,
            "source":{"instrument_id":"BTCUSDT.BINANCE"}});
        let check = |input: &Value, n: i64| view.preflight(input, 0, n * 60_000_000_000, n as u64);
        let valid = check(&input, 4320).unwrap();
        assert_eq!(valid["warmup_rows"], 19);
        assert_eq!(valid["bar_count"], "4320");
        assert!(check(&input, 20).is_ok());
        assert_eq!(check(&input, 19), Err(Error::Conflict));
        input["source"]["instrument_id"] = json!("ETHUSDT.BINANCE");
        assert_eq!(check(&input, 4320), Err(Error::Conflict));
        input["profile"] = json!(crate::runtime_generation::MINUTE_USDM_PROFILE);
        input["source"]["instrument_id"] = json!(crate::integration::USDM_INSTRUMENT);
        assert_eq!(check(&input, 4320), Err(Error::Conflict));
    }

    fn sma_bindings([fast, slow]: [u32; 2]) -> TestBindings {
        let source = include_str!("../../examples/tb-lib/indicator/sma.json");
        let factor = PublishedFactor::test_publication("sma", source);
        [("fast", fast), ("slow", slow)]
            .map(|(alias, period)| (alias, factor.clone(), json!({"period":period})))
    }

    fn mean_fixture(
        inputs: TestBindings,
        minute: bool,
    ) -> (
        AuthenticatedSubject,
        Value,
        BTreeMap<String, PublishedFactor>,
    ) {
        let subject = AuthenticatedSubject::from_authenticated_identity("offline")
            .unwrap()
            .with_research_sources(Default::default());
        let mut bindings = BTreeMap::new();
        let mut verified = BTreeMap::new();
        let mut publications = json!({});
        for (alias, published, overrides) in inputs {
            let build = PreparedBuild::new(
                &"a".repeat(64),
                &published,
                published.source_text(),
                &parse_parameters(&overrides).unwrap(),
            )
            .unwrap();
            bindings.insert(
                alias.into(),
                FactorBinding {
                    revision: published.revision_fingerprint().into(),
                    expression_sha256: build.binding().expression_sha256().into(),
                },
            );
            publications[alias] = json!({"factor_id":published.factor_id(),
                "confirmation_command_id":published.confirmation_command_id().as_str(),
                "publication_command_id":published.publication_command_id().as_str(),
                "parameters":overrides});
            verified.insert(alias.into(), published);
        }
        let decimal = |s: &str| StrategyParameter::Decimal(s.parse().unwrap());
        let mut params = BTreeMap::from([("target_quantity".into(), decimal("0.003"))]);
        if minute {
            params.insert("buy_limit".into(), decimal("59900"));
            params.insert("sell_limit".into(), decimal("59000"));
        }
        let definition = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "a".repeat(64),
            bindings,
            params,
            strategy::market_input(MOVING_AVERAGE_ENTRY, "SPOT", "BTCUSDT.BINANCE").unwrap(),
        )
        .unwrap();
        let record = json!({"owner":"offline","parent_revision_fingerprint":"f".repeat(64),
            "callback":{"entry_point":MOVING_AVERAGE_ENTRY,
                "definition":definition.to_record(),"factor_publications":publications}});
        (subject, record, verified)
    }

    fn input() -> Value {
        json!({"strategy_id":"private.strategy.mean","strategy_revision_fingerprint":"e".repeat(64),
            "research":[{"alias":"slow","run_id":SLOW,"publication_fingerprint":"2".repeat(64)},
                        {"alias":"fast","run_id":FAST,"publication_fingerprint":"1".repeat(64)}]})
    }

    // 已验证的研究绑定和计算值来自三日日档。这里只模拟发布回执，不生成回测资格。
    pub(crate) fn verify_event_handoff(
        closes: &[bigdecimal::BigDecimal],
        mut evidence: BTreeMap<&str, publication::Study>,
        query: &Value,
        perpetual: bool,
    ) {
        let (subject, record, factors) = average_fixture(perpetual);
        let view = resolve(&subject, &record, factors.clone()).unwrap();
        validate_strategy_query(query, true).unwrap();
        // 联合分析夹具另带现货回测原件。两市均核对下方全部事件点。
        if !perpetual {
            crate::admission::report::verify_official(&view, query, &mut evidence);
        }
        let refs = references(query).unwrap();
        let mut results = BTreeMap::new();
        let mut values = BTreeMap::new();
        let mut frozen = json!({});
        for (alias, reference) in refs {
            let factor = &view.factors[alias];
            let publication = &record["callback"]["factor_publications"][alias];
            frozen[alias] = json!({"revision":factor.factor["revision_fingerprint"],
                "expression":factor.preview.expression.canonical(),
                "asset":crate::admission::frozen_asset(&factors[alias],&publication["parameters"])});
            let study = evidence.remove(alias).unwrap();
            values.insert(alias, study.values.into_values().collect::<Vec<_>>());
            results.insert(alias, (reference, study.identity));
        }
        assert_eq!(view.compare(query, results).unwrap()["all_matched"], true);
        let loaded = crate::admission::minute_factors(&view.entry, &frozen, closes.len()).unwrap();
        assert_eq!(loaded.len(), 2);
        for factor in loaded {
            let alias = factor.expression.name();
            let expected = values.remove(alias).unwrap();
            assert_eq!(
                factor.expression_sha256(),
                view.factors[alias].preview.expression_sha256
            );
            let mut event = factor.expression.expr().event_executor().unwrap();
            assert_eq!(expected.len(), closes.len());
            for (index, close) in closes.iter().enumerate() {
                let cell = event
                    .step(&BTreeMap::from([("close".into(), Some(close.clone()))]))
                    .unwrap();
                let vector = expected[index]
                    .as_str()
                    .map(|v| v.parse::<bigdecimal::BigDecimal>().unwrap());
                assert_eq!(cell, vector, "{alias} 第 {index} 根");
            }
        }
    }

    #[test]
    fn both_timed_strategies_bind_only_the_published_close() {
        let source = r#"{"factor_set":"onlyalpha.private","factor_set_version":"1","name":"price_close","expression":"$close"}"#;
        let published = PublishedFactor::test_publication("price_close", source);
        let proof =
            PreparedBuild::new(&"a".repeat(64), &published, source, &BTreeMap::new()).unwrap();
        let subject = AuthenticatedSubject::from_authenticated_identity("offline").unwrap();
        for (entry, quantity, market, instrument) in [
            (
                strategy::SPOT_MINUTE_ENTRY,
                "target_quantity",
                "SPOT",
                "BTCUSDT.BINANCE",
            ),
            (
                strategy::USDM_MINUTE_ENTRY,
                "quantity",
                "USDM",
                crate::integration::USDM_INSTRUMENT,
            ),
        ] {
            let decimal = |s: &str| StrategyParameter::Decimal(s.parse().unwrap());
            let definition = StrategyDefinition::new(
                StrategySchedule::InstrumentBarClose,
                "a".repeat(64),
                BTreeMap::from([(
                    "close".into(),
                    FactorBinding {
                        revision: published.revision_fingerprint().into(),
                        expression_sha256: proof.binding().expression_sha256().into(),
                    },
                )]),
                BTreeMap::from([
                    (quantity.into(), decimal("0.003")),
                    (
                        "open_at_ns".into(),
                        StrategyParameter::Integer(1_700_000_040_000_000_000),
                    ),
                    (
                        "close_at_ns".into(),
                        StrategyParameter::Integer(1_700_000_100_000_000_000),
                    ),
                    ("buy_limit".into(), decimal("59900")),
                    ("sell_limit".into(), decimal("59000")),
                ]),
                strategy::market_input(entry, market, instrument).unwrap(),
            )
            .unwrap();
            let record = json!({"owner":"offline","parent_revision_fingerprint":null,
                "callback":{"entry_point":entry,"definition":definition.to_record(),
                    "factor_publications":{"close":{"factor_id":published.factor_id(),
                        "confirmation_command_id":published.confirmation_command_id().as_str(),
                        "publication_command_id":published.publication_command_id().as_str(),
                        "parameters":{}}}}});
            let view = resolve(
                &subject,
                &record,
                BTreeMap::from([("close".into(), published.clone())]),
            )
            .unwrap();
            assert!(view.matches_market(market, instrument).unwrap());
            assert!(!view.matches_market(market, "ETHUSDT.BINANCE").unwrap());
            let mut query = input();
            assert!(view.check_aliases(&references(&query).unwrap()).is_err());
            query["research"] =
                json!([{"alias":"close","run_id":FAST,"publication_fingerprint":"1".repeat(64)}]);
            let mut refs = references(&query).unwrap();
            view.check_aliases(&refs).unwrap();
            let details = view.detail(&query);
            let profile = if entry == strategy::SPOT_MINUTE_ENTRY {
                crate::runtime_generation::MINUTE_SPOT_PROFILE
            } else {
                crate::runtime_generation::MINUTE_USDM_PROFILE
            };
            let check = json!({"profile":profile,"source":{"instrument_id":instrument}});
            let close = 1_700_000_100_000_000_000;
            let minute = 60_000_000_000;
            assert_eq!(
                view.preflight(&check, close - 3 * minute, close, 3),
                Err(Error::Conflict)
            );
            assert!(
                view.preflight(&check, close - 2 * minute, close + minute, 3)
                    .is_ok()
            );
            let spec = json!({"profile":profile,"runtime_generation_fingerprint":"1".repeat(64),
                "strategy_revision":query["strategy_revision_fingerprint"],
                "strategy_fingerprint":definition.fingerprint()});
            let report = view.backtest_detail(&query, &spec).unwrap();
            assert_eq!(report["strategy"], details);
            assert_eq!(
                report["strategy_parameters"],
                json!({
                    (quantity):{"decimal":"0.003"},
                    "open_at_ns":{"integer":"1700000040000000000"},
                    "close_at_ns":{"integer":"1700000100000000000"},
                    "buy_limit":{"decimal":"59900"},"sell_limit":{"decimal":"59000"}
                })
            );
            assert!(details["parent_revision_fingerprint"].is_null());
            assert_eq!(details["factors"][0]["effective_parameters_json"], "{}");
            assert_eq!(details["factors"][0]["warmup_rows"], 0);
            let actual = ResearchComparison {
                factor: research_factor_record(&published),
                parameters: proof.parameters.fingerprint.clone(),
                graph: proof.expression().fingerprint().into(),
            };
            let rows = BTreeMap::from([("close", (refs.remove("close").unwrap(), actual))]);
            assert_eq!(view.compare(&query, rows).unwrap()["all_matched"], true);
        }
    }

    #[test]
    fn next_open_keeps_plain_means_and_rejects_unreopenable_asset_bindings() {
        let plain = [("fast", 2), ("slow", 3)].map(|(alias, period)| {
            let asset = json!({"factor_set":"onlyalpha.private","factor_set_version":"1",
                "name":alias,"expression":format!("Mean($close, {period})")});
            (
                alias,
                PublishedFactor::test_publication(alias, &asset.to_string()),
                json!({}),
            )
        });
        let (subject, revision, factors) = mean_fixture(plain, false);
        let view = resolve(&subject, &revision, factors).unwrap();
        assert_eq!(view.factors["fast"].preview.warmup_rows, 1);
        assert_eq!(view.factors["slow"].preview.warmup_rows, 2);
        let spec = json!({"profile":crate::runtime_generation::BACKTEST_PROFILE,
            "runtime_generation_fingerprint":"1".repeat(64),"strategy_revision":input()["strategy_revision_fingerprint"],
            "strategy_fingerprint":view.definition.fingerprint()});
        let report = view.backtest_detail(&input(), &spec).unwrap();
        assert_eq!(
            report["strategy_parameters"],
            json!({"target_quantity":{"decimal":"0.003"}})
        );
        // 相同周期和正确的绑定摘要也不能把参数化资产降为纯文本。
        let (subject, revision, factors) = mean_fixture(sma_bindings([2, 3]), false);
        assert!(matches!(
            resolve(&subject, &revision, factors),
            Err(Error::Corrupt)
        ));
    }

    #[test]
    fn backtest_detail_separates_strategy_revision_definition_and_trade_parameters() {
        let (subject, record, factors) = strategy_fixture();
        let view = resolve(&subject, &record, factors).unwrap();
        let origin = input();
        let spec = json!({"profile":crate::runtime_generation::MINUTE_SPOT_PROFILE,
            "runtime_generation_fingerprint":"1".repeat(64),
            "strategy_revision":origin["strategy_revision_fingerprint"],
            "strategy_fingerprint":view.definition.fingerprint()});
        let report = view.backtest_detail(&origin, &spec).unwrap();
        assert_eq!(
            report,
            json!({
                "profile":crate::runtime_generation::MINUTE_SPOT_PROFILE,
                "runtime_generation_fingerprint":"1".repeat(64),
                "strategy":view.detail(&origin),
                "strategy_parameters":{"target_quantity":{"decimal":"0.003"},
                    "buy_limit":{"decimal":"59900"},"sell_limit":{"decimal":"59000"}}
            })
        );
        for (key, value) in [
            ("strategy_revision", spec["strategy_fingerprint"].clone()),
            ("strategy_fingerprint", spec["strategy_revision"].clone()),
            (
                "profile",
                json!(crate::runtime_generation::MINUTE_USDM_PROFILE),
            ),
            (
                "profile",
                json!(crate::runtime_generation::BACKTEST_PROFILE),
            ),
        ] {
            let mut changed = spec.clone();
            changed[key] = value;
            assert_eq!(view.backtest_detail(&origin, &changed), Err(Error::Corrupt));
        }
    }

    #[test]
    fn strategy_details_rebind_the_original_parameters_for_each_alias() {
        let (subject, record, factors) = strategy_fixture();
        let view = resolve(&subject, &record, factors.clone()).unwrap();
        let details = view.detail(&input());
        assert_eq!(details["parent_revision_fingerprint"], "f".repeat(64));
        assert_eq!(details["factors"][0]["alias"], "fast");
        assert_eq!(details["factors"][0]["warmup_rows"], 4);
        assert_eq!(details["factors"][1]["warmup_rows"], 19);
        for key in [
            "graph_fingerprint",
            "parameters_fingerprint",
            "expression_sha256",
            "effective_parameters_json",
        ] {
            assert_ne!(details["factors"][0][key], details["factors"][1][key]);
        }
        assert!(!onlyalpha_json::compact_text(&details).contains("Mean("));
        assert_eq!(details.as_object().unwrap().len(), 6);
        assert_eq!(details["factors"][0].as_object().unwrap().len(), 8);
        for field in [
            "publication_command_id",
            "confirmation_command_id",
            "parameters",
        ] {
            let mut changed = record.clone();
            changed["callback"]["factor_publications"]["slow"][field] = if field == "parameters" {
                json!({"period":5})
            } else {
                json!(FAST)
            };
            assert!(matches!(
                resolve(&subject, &changed, factors.clone()),
                Err(Error::Corrupt)
            ));
        }
        let mut swapped = record.clone();
        for kind in ["factor_publications", "definition"] {
            let fields = if kind == "definition" {
                &mut swapped["callback"][kind]["factors"]
            } else {
                &mut swapped["callback"][kind]
            };
            let fast = fields["fast"].take();
            fields["fast"] = fields["slow"].take();
            fields["slow"] = fast;
        }
        assert!(matches!(
            resolve(&subject, &swapped, factors.clone()),
            Err(Error::Corrupt)
        ));
        let other = AuthenticatedSubject::from_authenticated_identity("other").unwrap();
        assert!(matches!(
            resolve(&other, &record, factors),
            Err(Error::Denied)
        ));
    }

    #[test]
    fn comparison_requires_all_aliases_and_checks_each_identity_independently() {
        let (subject, record, factors) = strategy_fixture();
        let view = resolve(&subject, &record, factors).unwrap();
        let query = input();
        let refs = references(&query).unwrap();
        view.check_aliases(&refs).unwrap();
        let partial = json!({"research":[query["research"][0]]});
        assert_eq!(
            view.check_aliases(&references(&partial).unwrap()),
            Err(Error::Invalid)
        );
        let mut bad = query.clone();
        bad["research"] =
            json!([{"alias":"close","run_id":FAST,"publication_fingerprint":"1".repeat(64)}]);
        assert_eq!(
            view.check_aliases(&references(&bad).unwrap()),
            Err(Error::Invalid)
        );
        for mismatch in ["none", "factor", "parameters", "graph"] {
            let mut rows = BTreeMap::new();
            for (alias, reference) in references(&query).unwrap() {
                let expected = &view.factors[alias];
                let mut result = ResearchComparison {
                    factor: expected.factor.clone(),
                    graph: expected.preview.expression.fingerprint().into(),
                    parameters: expected.preview.effective.fingerprint.clone(),
                };
                if alias == "slow" {
                    match mismatch {
                        "factor" => result.factor["publication_command_id"] = json!(FAST),
                        "parameters" => result.parameters = "0".repeat(64),
                        "graph" => result.graph = "0".repeat(64),
                        _ => (),
                    }
                }
                rows.insert(alias, (reference, result));
            }
            let response = view.compare(&query, rows).unwrap();
            assert_eq!(response["all_matched"], mismatch == "none");
            let slow = &response["comparisons"][1];
            assert_eq!(slow["run_id"], SLOW);
            for name in ["factor", "parameters", "graph"] {
                assert_eq!(slow[format!("same_{name}")], name != mismatch);
            }
        }
    }
}
