//! 独立模拟时钟下实际执行两次限价成交。探针只能声明所测的能力，不能作为作业数据。
use super::super::native::MarketProbe;
use super::{
    DAY, Error, MINUTE, MinuteRules, Profile, Result, Value, calculation, digest, hash, json,
    market, require_digest, text,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyAdjustmentType, OnlySessionType},
    identifiers::OnlyInstrumentId,
    market::{
        OnlyBar, OnlyBarInput, OnlyBarSemantic, OnlyBarType, OnlyBarTypeInput, OnlyFundingRateFact,
        OnlyFundingRateFactInput, OnlyReferencePriceFact, OnlyReferencePriceFactInput,
    },
    time::{OnlyTimestamp, OnlyUtcDateTime},
    trading::OnlyReferencePriceKind,
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_json::compact_text;

const START: i64 = DAY + 954 * MINUTE;
const END: i64 = DAY + 966 * MINUTE;
const SLOT: i64 = DAY + 960 * MINUTE;
const EXACT: i64 = SLOT + 7_000_000;
const VERSION: &str = "onlyalpha-simulated-minute-probe-v1";
const SOURCE: &str = "BINANCE_USDM_OFFICIAL_FUNDING_CONTROLLED_REPLAY";
const FUNDING: &str = "-0.01090040";
const RATE_ID: &str = "SIMULATED-FUNDING-RATE";

fn checked<T, E: std::fmt::Debug>(result: std::result::Result<T, E>) -> Result<T> {
    result.map_err(|_error| {
        #[cfg(test)]
        eprintln!("分钟探针 {_error:?}");
        Error::Corrupt
    })
}

fn at(time: i64) -> Result<OnlyUtcDateTime> {
    checked(OnlyTimestamp::from_unix_nanos(time.into()).to_datetime_exact())
}

fn reference(
    id: &OnlyInstrumentId,
    kind: OnlyReferencePriceKind,
    time: i64,
    price: &str,
    raw: &str,
    settlement: bool,
) -> Result<Value> {
    let at = at(time)?;
    let row = hash(raw.as_bytes());
    let lineage = if settlement {
        hash(format!("simulated-page#0#{row}").as_bytes())
    } else {
        row.clone()
    };
    let evidence = format!("SIMULATED-{lineage}");
    let sequence = if settlement {
        SLOT / MINUTE
    } else {
        time / MINUTE - 1
    };
    let mark = checked(OnlyReferencePriceFact::new(OnlyReferencePriceFactInput {
        fact_id: format!("SIMULATED-{}-{time}", kind.as_str()),
        instrument_id: id.clone(),
        kind,
        value: checked(OnlyPrice::new(checked(price.parse())?, 8))?,
        ts_event: at,
        ts_init: at,
        source: SOURCE.into(),
        source_sequence: sequence.into(),
        data_version: VERSION.into(),
        revision: i32::from(settlement).into(),
        provider_evidence_id: Some(evidence.clone()),
        source_record_hash: Some(lineage.clone()),
    }))?;
    let mut value = json!({"raw":raw,"raw_sha256":row,"facts":[mark.to_record()]});
    if settlement {
        let rate = checked(OnlyFundingRateFact::new(OnlyFundingRateFactInput {
            fact_id: RATE_ID.into(),
            instrument_id: id.clone(),
            rate: checked("0.00008935".parse())?,
            funding_time: at,
            ts_init: at,
            source: SOURCE.into(),
            source_sequence: sequence.into(),
            data_version: VERSION.into(),
            revision: 0.into(),
            provider_evidence_id: Some(evidence),
            source_record_hash: Some(lineage),
        }))?;
        value["facts"] = json!([mark.to_record(), rate.to_record()]);
        value["funding_timing"] = json!({"version":1,"kind":"CONTROLLED_REPLAY","slot_ns":SLOT,
            "exact_ns":EXACT,"cutoff_ns":EXACT,"observed_ns":EXACT,"before":[],"after":[],
            "rule_version":"ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V1"});
    }
    Ok(value)
}

fn references(id: &OnlyInstrumentId) -> Result<Value> {
    let mut references = json!({});
    for (kind, price) in [
        (OnlyReferencePriceKind::Mark, "61049.00000000"),
        (OnlyReferencePriceKind::Index, "61048.00000000"),
    ] {
        let mut rows = Vec::new();
        for i in 1..=12 {
            let at = START + i * MINUTE;
            let raw = format!("SIMULATED,{},{at},{price}", kind.as_str());
            rows.push(reference(id, kind, at, price, &raw, false)?);
        }
        references[kind.as_str()] = Value::Array(rows);
    }
    let raw = compact_text(&json!({"symbol":"BTCUSDT","fundingTime":EXACT/1_000_000,
        "markPrice":"60998.32397826","fundingRate":"0.00008935"}));
    references["FUNDING"] = json!([reference(
        id,
        OnlyReferencePriceKind::Mark,
        EXACT,
        "60998.32397826",
        &raw,
        true
    )?]);
    Ok(references)
}

fn input(profile: Profile, image_sha: &str) -> Result<Value> {
    let model = checked(calculation::probe_model(
        profile.name(),
        &market::instrument_input(profile)?,
        START,
        END,
    ))?;
    let id: OnlyInstrumentId = checked(profile.instrument().parse())?;
    let bar_type = checked(OnlyBarType::new(OnlyBarTypeInput {
        instrument_id: id.clone(),
        semantic: checked(OnlyBarSemantic::fixed_duration(1.into(), None))?,
    }))?;
    let mut bars = Vec::new();
    let mut close = Vec::new();
    for i in 0..12 {
        let price = if i == 11 { "61060.00" } else { "61050.00" };
        let price = checked(OnlyPrice::new(checked(price.parse())?, 2))?;
        let bar_start = at(START + i * MINUTE)?;
        let bar_end = at(START + (i + 1) * MINUTE)?;
        let bar = checked(OnlyBar::new(OnlyBarInput {
            bar_type: bar_type.clone(),
            open: price.clone(),
            high: price.clone(),
            low: price.clone(),
            close: price,
            volume: checked(OnlyQuantity::new(
                checked("1".parse())?,
                if profile == Profile::Spot { 5 } else { 3 },
            ))?,
            quote_volume: None,
            turnover: None,
            trade_count: None,
            open_interest: None,
            bar_start,
            bar_end,
            ts_event: bar_end,
            ts_init: bar_end,
            is_closed: true,
            revision: 0.into(),
            adjustment_type: OnlyAdjustmentType::Raw,
            trading_day: bar_start.date(),
            session_type: OnlySessionType::Continuous,
        }))?;
        close.push(bar.close().value().to_string());
        bars.push(bar.to_record());
    }
    let references = match profile {
        Profile::Spot => json!({}),
        Profile::Usdm => references(&id)?,
    };
    Ok(
        json!({"profile":profile.name(),"artifact":image_sha,"factor_revision":hash(b"simulated-close-probe"),
        "bar_revision":hash(b"simulated-minute-bars"),"start_ns":START,"end_ns":END,"data_version":VERSION,
        "close":close,"bars":bars,"references":references,"model":model}),
    )
}

fn expected(profile: Profile, component: MarketProbe<'_>) -> Value {
    let spot = profile == Profile::Spot;
    json!({
        "contract":if spot {"ONLYALPHA_MINUTE_SPOT_EXECUTION_PROBE_V1"}else{"ONLYALPHA_MINUTE_USDM_EXECUTION_PROBE_V1"},
        "profile":profile.name(),"market":profile.market(),"execution_config_version":if spot {4}else{3},
        "strategy_entries":super::entries(profile.name()),
        "account_checkpoint_version":5,"bars":12,"trades":2,"fill_sequences":[2,12],
        "fees":if spot {"0.00000000"}else{"0.12211000"},
        "funding":if spot {"NOT_APPLICABLE"}else{FUNDING},
        "final_cash":if spot {"1000.02000000"}else{"999.88698960"},
        "altered_body_rejected":true,"altered_binding_rejected":true,
        "artifact_size":component.size,"artifact_sha256":component.sha256,
    })
}

fn check_result(profile: Profile, payload: &Value) -> Result<()> {
    let expected = expected(profile, MarketProbe::CURRENT);
    let report = &payload["economic_result"];
    let account = &report["final_account"];
    let facts = &payload["execution_facts"];
    let proof = &payload["causal_evidence"];
    let spot = profile == Profile::Spot;
    let observations = proof["observations"].as_array().ok_or(Error::Corrupt)?;
    if report["execution"]["trade_count"] != 2
        || account["cash"] != expected["final_cash"]
        || account["equity"] != expected["final_cash"]
        || proof["configuration"]["schema_version"] != expected["execution_config_version"]
        || proof["configuration"]["account_checkpoint_version"] != 5
        || observations.len() != 12
        || observations[0]["intent"]["side"] != "BUY"
        || observations[10]["intent"]["side"] != "SELL"
        || observations
            .iter()
            .filter(|r| !r["intent"].is_null())
            .count()
            != 2
    {
        return Err(Error::Corrupt);
    }
    let entries = facts["inputs"].as_array().ok_or(Error::Corrupt)?;
    let mut fills = entries.iter().filter(|e| e["op"] == "FILL");
    for (sequence, price) in [(2, "61050.00"), (12, "61060.00")] {
        let row = fills.next().ok_or(Error::Corrupt)?;
        let broker = if spot {
            &row["broker_record"]
        } else {
            &row["payload"]["broker"]["record"]
        };
        let fill = &broker["payload"]["fill"];
        if fill["price"]["value"] != price
            || fill["quantity"]["value"] != if spot { "0.00200" } else { "0.002" }
            || fill["ts_init"]["unix_nanos"] != START + sequence * MINUTE
        {
            return Err(Error::Corrupt);
        }
    }
    if fills.next().is_some() {
        return Err(Error::Corrupt);
    }
    if spot {
        if account["fees_by_asset"] != json!({})
            || account["asset_balances"]["BTC"]["total"] != "0.00000000"
            || entries.iter().any(|e| e["op"] == "FUNDING")
        {
            return Err(Error::Corrupt);
        }
    } else if account["fees"] != expected["fees"]
        || facts["funding"].as_object().is_none_or(|v| v.len() != 1)
        || facts["funding"][RATE_ID]["cashflow"]["amount"] != FUNDING
        || payload["close_curve"]["benchmark"]["funding"]["net"] != FUNDING
    {
        return Err(Error::Corrupt);
    }
    Ok(())
}

fn execute(profile: Profile, image_sha: &str) -> Result<String> {
    let mut input = input(profile, image_sha)?;
    let mut payload = checked(calculation::probe_compute(&input))?;
    check_result(profile, &payload)?;
    input["definition"] = payload["causal_evidence"]["definition"].clone();
    checked(calculation::validate_probe_result(&input, &payload))?;
    let content = digest(&payload)?;
    let cash = payload["economic_result"]["final_account"]["cash"].take();
    payload["economic_result"]["final_account"]["cash"] = json!("1000.00000000");
    if calculation::validate_probe_result(&input, &payload).is_ok() {
        return Err(Error::Corrupt);
    }
    payload["economic_result"]["final_account"]["cash"] = cash;
    payload["causal_evidence"]["binding"] = Value::Null;
    if calculation::validate_probe_result(&input, &payload).is_ok() {
        return Err(Error::Corrupt);
    }
    Ok(content)
}

pub(in crate::runtime_generation) fn run(profile: Profile, image_sha: &str) -> Result<Value> {
    let rules = MinuteRules::selected(profile)?;
    evidence(&rules, image_sha)
}

pub(super) fn evidence(rules: &MinuteRules, image_sha: &str) -> Result<Value> {
    let profile = rules.profile;
    // 探针固定本映像实际注册的入口。每份作业仍要携原策略完成独立验证。
    let registry = checked(crate::admission::registry_for_executable(image_sha))?;
    for entry in super::entries(profile.name()) {
        checked(registry.artifact_manifest(entry))?;
    }
    let mut proof = expected(profile, MarketProbe::CURRENT);
    proof["content_sha256"] = json!(execute(profile, image_sha)?);
    proof["execution_market_sha256"] = json!(digest(&rules.market)?);
    proof["model_sha256"] = json!(digest(&rules.model)?);
    proof["rule_binding_sha256"] = json!(digest(&rules.rule_binding()?)?);
    Ok(proof)
}

pub(super) fn verify(profile: Profile, evidence: &Value) -> Result<()> {
    verify_bound(profile, evidence, MarketProbe::CURRENT)
}

pub(in crate::runtime_generation) fn verify_bound(
    profile: Profile,
    evidence: &Value,
    component: MarketProbe<'_>,
) -> Result<()> {
    let mut proof = expected(profile, component);
    for key in [
        "content_sha256",
        "execution_market_sha256",
        "model_sha256",
        "rule_binding_sha256",
    ] {
        require_digest(text(evidence, key)?).map_err(|_| Error::Corrupt)?;
        proof[key] = evidence[key].clone();
    }
    if *evidence != proof {
        return Err(Error::Corrupt);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 只复用探针的模拟报价与成交规则。五个 UTC 日走普通分钟回测入口，
    // 没有签发、真实归档或实库资格。第四日末同时落在执行段和第 45 个行情页尾。
    const FIFTH_DAY: i64 = DAY + 5760 * MINUTE;

    fn simulated_funding(id: &OnlyInstrumentId, i: i64) -> Value {
        let slot = DAY + i * 480 * MINUTE;
        let exact = slot + 7_000_000;
        // 唯一持仓槽沿用资金费金样。相邻槽的结算价、费率都不同，不能沿用旧值。
        let (price, rate) = if slot == FIFTH_DAY {
            ("60998.32397826", "0.00008935")
        } else {
            ("60000.00000000", "0.00005000")
        };
        let raw = compact_text(&json!({"symbol":"BTCUSDT","fundingTime":exact/1_000_000,
            "markPrice":price,"fundingRate":rate}));
        let mut row =
            reference(id, OnlyReferencePriceKind::Mark, exact, price, &raw, true).unwrap();
        for fact in row["facts"].as_array_mut().unwrap() {
            fact["source_sequence"] = json!(slot / MINUTE);
        }
        row["facts"][1]["fact_id"] = json!(format!("{RATE_ID}-{i}"));
        row["facts"][1]["rate"] = json!(rate);
        row["funding_timing"]["slot_ns"] = json!(slot);
        for key in ["exact_ns", "cutoff_ns", "observed_ns"] {
            row["funding_timing"][key] = json!(exact);
        }
        row
    }

    fn simulated_usdm_window() -> Value {
        let image = crate::factor_build::executable_fingerprint().unwrap();
        let sample = input(Profile::Usdm, image).unwrap();
        let id: OnlyInstrumentId = Profile::Usdm.instrument().parse().unwrap();
        let mut bars = Vec::with_capacity(7200);
        let mut refs = json!({"MARK":[],"INDEX":[]});
        for i in 1..=7200 {
            let time = DAY + i * MINUTE;
            let start = at(time - MINUTE).unwrap();
            let end = json!(at(time).unwrap().to_string());
            let mut bar = sample["bars"][if i == 5766 { 11 } else { 0 }].clone();
            bar["bar_start"] = json!(start.to_string());
            bar["trading_day"] = json!(start.date().to_string());
            for key in ["bar_end", "ts_event", "ts_init"] {
                bar[key] = end.clone();
            }
            bars.push(bar);
            for (kind, price) in [
                (OnlyReferencePriceKind::Mark, "61049.00000000"),
                (OnlyReferencePriceKind::Index, "61048.00000000"),
            ] {
                let raw = format!("SIMULATED,{},{time},{price}", kind.as_str());
                refs[kind.as_str()]
                    .as_array_mut()
                    .unwrap()
                    .push(reference(&id, kind, time, price, &raw, false).unwrap());
            }
        }
        refs["FUNDING"] = Value::Array((0..15).map(|i| simulated_funding(&id, i)).collect());
        usdm_window(bars, refs, VERSION, "61050", "61060")
    }

    fn usdm_window(bars: Vec<Value>, refs: Value, version: &str, buy: &str, sell: &str) -> Value {
        let close = bars
            .iter()
            .map(|bar| bar["close"]["value"].clone())
            .collect();
        let bars = Value::Array(bars);
        let pin = onlyalpha_domain::execution_history::record_digest(&bars);
        let mut request = usdm_header(bars.as_array().unwrap().len(), version, buy, sell, &pin);
        request["bars"] = bars;
        request["close"] = Value::Array(close);
        request["references"] = refs;
        request
    }

    fn usdm_model(count: usize, buy: &str, sell: &str) -> Value {
        use crate::admission::{USDM_MINUTE_ENTRY, registry_for_executable};
        use onlyalpha_runtime::trading::backtest::single_instrument_input_binding;
        use onlyalpha_strategy::{
            callback::{StrategyParameter, StrategySchedule},
            definition::{FactorBinding, StrategyDefinition},
        };

        let image = crate::factor_build::executable_fingerprint().unwrap();
        let profile = Profile::Usdm;
        let id: OnlyInstrumentId = profile.instrument().parse().unwrap();
        let end = DAY + 7200 * MINUTE;
        let start = end - count as i64 * MINUTE;
        let revision = hash(b"five-day-close");
        let decimal = |s: &str| StrategyParameter::Decimal(s.parse().unwrap());
        let manifest = registry_for_executable(image)
            .unwrap()
            .artifact_manifest(USDM_MINUTE_ENTRY)
            .unwrap();
        let definition = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            hash(&manifest),
            [(
                "close".into(),
                FactorBinding {
                    revision: revision.clone(),
                    expression_sha256: hash(b"$close"),
                },
            )]
            .into(),
            [
                (
                    "open_at_ns".into(),
                    StrategyParameter::Integer(FIFTH_DAY - 5 * MINUTE),
                ),
                (
                    "close_at_ns".into(),
                    StrategyParameter::Integer(FIFTH_DAY + 5 * MINUTE),
                ),
                ("quantity".into(), decimal("0.002")),
                ("buy_limit".into(), decimal(buy)),
                ("sell_limit".into(), decimal(sell)),
            ]
            .into(),
            single_instrument_input_binding(
                &id,
                &OnlyBarSemantic::fixed_duration(1.into(), None).unwrap(),
                &calculation::calendar(profile.name()).unwrap(),
            )
            .unwrap(),
        )
        .unwrap()
        .to_record();
        let model =
            calculation::run_model(profile.name(), &Value::Null, &definition, None, start, end)
                .unwrap();
        json!({"profile":profile.name(),"model":model,"definition":definition,
            "start_ns":start,"end_ns":end,"artifact":image,"factors":{"close":{"revision":revision,"expression":"$close"}},
            "run_id":"65cc59a6-9ba0-4ab2-9370-5d04455e37f3","generation":hash(b"simulated-generation")})
    }
    fn usdm_header(count: usize, version: &str, buy: &str, sell: &str, pin: &str) -> Value {
        use onlyalpha_runtime::trading::backtest::Source;
        let mut request = usdm_model(count, buy, sell);
        let source = Source::new(
            &hash(version.as_bytes()),
            pin,
            &hash(b"simulated-binding"),
            pin,
            0,
            count.try_into().unwrap(),
        )
        .unwrap();
        request["bar_revision"] = json!(pin);
        request["source"] = source.record();
        request["data_version"] = json!(version);
        request
    }

    #[test]
    fn official_usdm_sliced_holding_reopens_each_day() {
        let dir = std::env::var_os("ONLYALPHA_TEST_USDM_HISTORY").map(std::path::PathBuf::from);
        let days = match std::env::var("ONLYALPHA_TEST_USDM_WINDOW") {
            Ok(mode) => mode
                .strip_prefix("slices-")
                .unwrap()
                .parse::<usize>()
                .unwrap(),
            Err(std::env::VarError::NotPresent) if dir.is_none() => 5,
            _ => panic!("USDM window"),
        };
        assert!(matches!(days, 5 | 30 | 183 | 365 | 730));
        let header = usdm_model(days * 1440, "45200", "45100");
        let summary = calculation::slices::verify_holding(dir.as_deref(), days, &header["model"]);
        check_holding(days, &summary);
    }

    #[test]
    fn official_usdm_five_days_settle_the_position_at_the_precise_midnight_cutoff() {
        use calculation::official_history;

        let dir = std::env::var_os("ONLYALPHA_TEST_USDM_HISTORY");
        let window = std::env::var_os("ONLYALPHA_TEST_USDM_WINDOW");
        assert_eq!(dir.is_some(), window.is_some());
        check_usdm_history(None, 5);
        if let Some(dir) = dir {
            let root = std::path::Path::new(&dir);
            let mode = window.unwrap().into_string().unwrap();
            if mode == "inputs" {
                official_history::verify_two_year_inputs(root);
            } else {
                let days = mode.parse().unwrap();
                assert!((5..=730).contains(&days));
                if days > 5 {
                    check_usdm_history(Some(root), days);
                }
            }
        }
    }

    // 独立按原始开盘、末分钟普通 MARK、逐槽定点半偶舍入和开仓费核算。
    fn check_holding(days: usize, summary: &Value) {
        let (net, equity) = match days {
            // 12 月 3 日开盘 58900.20，末分钟 MARK 43072.40，扣开仓费及八个持仓槽的资金费。
            3 => ("-0.02216988", "968.26332992"),
            5 => ("-0.06711290", "966.84450030"),
            10 => ("-0.17413377", "965.05023623"),
            15 => ("-0.23897351", "968.01691149"),
            30 => ("-0.54394923", "933.42480077"),
            183 => ("-3.92074721", "960.11903079"),
            365 => ("-5.38538135", "902.09293005"),
            730 => ("-17.02576462", "875.01883378"),
            _ => return,
        };
        assert_eq!(summary["funding"]["net"], net);
        assert_eq!(summary["final_equity"], equity);
    }

    // 对照旧窗口的三路 JSON 摘要。独立按原对象的字典序重放，逐行写入，避免拼整窗。
    fn original_reference_digest(pages: &Value, count: usize) -> String {
        use onlyalpha_domain::execution_history::{digest_hex, economic_page_range};
        use sha2::{Digest, Sha256};
        let total = usize::try_from(pages["count"].as_u64().unwrap()).unwrap();
        let mut hash = Sha256::new();
        hash.update(b"{");
        for (role, range) in [
            ("FUNDING", count * 2..total),
            ("INDEX", count..count * 2),
            ("MARK", 0..count),
        ] {
            if role != "FUNDING" {
                hash.update(b",");
            }
            hash.update(format!("\"{role}\":["));
            for (i, row) in economic_page_range(pages, total, range)
                .unwrap()
                .enumerate()
            {
                if i != 0 {
                    hash.update(b",");
                }
                hash.update(onlyalpha_json::compact_bytes(&row.unwrap()));
            }
            hash.update(b"]");
        }
        hash.update(b"}");
        digest_hex(&hash.finalize())
    }

    // 旧金样绑定完整曲线的紧凑 JSON。只把三组分页面按原位置逐行写回摘要。
    fn original_curve_digest(curve: &Value, count: usize) -> String {
        use onlyalpha_domain::execution_history::{digest_hex, economic_page_rows};
        use onlyalpha_json::compact_bytes;
        use sha2::{Digest, Sha256};

        fn array(hash: &mut Sha256, rows: impl Iterator<Item = Vec<u8>>) {
            hash.update(b"[");
            for (i, bytes) in rows.enumerate() {
                if i != 0 {
                    hash.update(b",");
                }
                hash.update(bytes);
            }
            hash.update(b"]");
        }

        fn object(hash: &mut Sha256, record: &Value, count: usize) {
            hash.update(b"{");
            for (i, (key, value)) in record.as_object().unwrap().iter().enumerate() {
                if i != 0 {
                    hash.update(b",");
                }
                hash.update(compact_bytes(&Value::String(key.clone())));
                hash.update(b":");
                if matches!(key.as_str(), "rows" | "maintenance" | "equity_points") {
                    let expected = if key == "equity_points" {
                        usize::try_from(value["count"].as_u64().unwrap()).unwrap()
                    } else {
                        count
                    };
                    let rows = economic_page_rows(value, expected).unwrap();
                    array(hash, rows.map(|r| compact_bytes(&r.unwrap())));
                } else if value.is_object() {
                    object(hash, value, count);
                } else if let Some(rows) = value.as_array() {
                    array(hash, rows.iter().map(compact_bytes));
                } else {
                    hash.update(compact_bytes(value));
                }
            }
            hash.update(b"}");
        }

        let mut hash = Sha256::new();
        object(&mut hash, curve, count);
        digest_hex(&hash.finalize())
    }

    #[test]
    fn paged_curve_preserves_the_expanded_digest_across_a_page_boundary() {
        use onlyalpha_domain::execution_history::{EconomicPages, record_digest};
        let mut curve = json!({
            "rows": (0..129).collect::<Vec<_>>(),
            "equity_points": [{"nav":"1.00"}, {"nav":"1.20"}],
            "benchmark": {
                "margin":{"occupied_margin":"0.01","maintenance":(1..=129).collect::<Vec<_>>()},
                "funding":{"slots":[{"amount":"0.00"}]}
            }
        });
        let digest = record_digest(&curve);
        for path in ["/rows", "/equity_points", "/benchmark/margin/maintenance"] {
            let field = curve.pointer_mut(path).unwrap();
            let Value::Array(rows) = field.take() else {
                unreachable!()
            };
            *field = EconomicPages::encode(rows);
        }
        assert_eq!(original_curve_digest(&curve, 129), digest);
    }

    fn settlement_inputs(result: &Value) -> Vec<Value> {
        let original = &result["economic_result"];
        let n = original["manifest"]["inputs"].as_array().unwrap().len();
        onlyalpha_domain::execution_history::economic_page_rows(&original["facts"], n)
            .unwrap()
            .map(|fact| fact.unwrap()["input"].take())
            .filter(|e| matches!(e["op"].as_str(), Some("FILL" | "FUNDING")))
            .collect()
    }

    fn weighted_usdm(
        buy: &str,
        sell: &str,
        bind: impl FnOnce(&mut Value),
        check: impl FnOnce(&[&Value]),
    ) -> (Value, Value) {
        use calculation::{official_history, slices};

        // 原始成交柱、MARK、INDEX 和资金费按相同日界冻结。限价、零延迟和手续费率受控。
        let frozen = slices::freeze(None, 3);
        let mut request = usdm_header(4320, official_history::VERSION, buy, sell, &frozen.pin);
        bind(&mut request);
        let replay = frozen.replay(&request).unwrap();
        official_history::check_weighted_window(&request, replay.as_ref());
        let mut execution = request.clone();
        execution["references"] = frozen.references().unwrap();
        let mut timer = calculation::Timing::start();
        timer.request_ready();
        let result = slices::execute_timed(execution, replay, &mut timer).unwrap();
        let replay = frozen.replay(&request).unwrap();
        let mut projected = json!({"factors": request["factors"], "definition":request["definition"],
            "minute":{"model":request["model"]}});
        request["references"] = frozen.references().unwrap();
        calculation::validate_verified(request, &result, replay, check).unwrap();
        let benchmark = &result["close_curve"]["benchmark"];
        // 以首开 58900.20、步长 0.001 核算持有量。逐槽半偶舍入八笔资金费，
        // 期末按 MARK 43072.40 估值并扣除首开名义额的 0.0005。
        let size = &projected["minute"]["model"]["quantity"];
        if size == "0.002" {
            assert_eq!(&benchmark["quantity"], size);
            check_holding(3, benchmark);
        } else {
            let (quantity, funding, equity) = if size == "0.01" || size["notional"] == "600" {
                ("0.01", "-0.11084941", "841.31664959")
            } else if size["equity_bps"] == 4000
                || (size["risk_bps"] == 2
                    && projected["minute"]["model"]["management"]["max_position_bps"] == 4000)
            {
                // 首根开盘尚无策略决策。风险预算模板的基准按冻结的 40% 名义上限建仓。
                ("0.006", "-0.06650965", "904.78998975")
            } else {
                // 其余模板为固定 0.003 或 200 USDT 预算（含风险仓位上限）。
                ("0.003", "-0.03325482", "952.39499488")
            };
            assert_eq!(benchmark["quantity"], quantity);
            assert_eq!(benchmark["funding"]["net"], funding);
            assert_eq!(benchmark["final_equity"], equity);
        }
        projected["minute"]["references"] = frozen.references().unwrap();
        (result, projected)
    }

    #[test]
    fn official_three_day_threshold_usdm() {
        check_positive_signals_usdm(calculation::official_history::bind_threshold);
    }

    #[test]
    fn official_three_day_price_signals_usdm() {
        check_positive_signals_usdm(calculation::official_history::bind_price_signals);
    }

    #[test]
    fn official_three_day_volume_signals_usdm() {
        check_positive_signals_usdm(calculation::official_history::bind_volume_signals);
    }

    #[test]
    fn official_three_day_bar_signals_usdm() {
        check_positive_signals_usdm(calculation::official_history::bind_bar_signals);
    }

    #[test]
    fn official_three_day_reverse_usdm() {
        check_signal_orders_usdm(
            calculation::official_history::bind_reverse,
            50,
            Some((51, "SELL")),
        );
    }

    #[test]
    fn official_three_day_bands_usdm() {
        check_signal_orders_usdm(
            calculation::official_history::bind_bands,
            50,
            Some((51, "SELL")),
        );
    }

    #[test]
    fn official_three_day_cross_usdm() {
        check_signal_orders_usdm(
            calculation::official_history::bind_cross,
            20,
            Some((50, "SELL")),
        );
    }

    #[test]
    fn official_three_day_macd_usdm() {
        check_signal_orders_usdm(calculation::official_history::bind_macd, 35, None);
    }

    #[test]
    fn official_three_day_insufficient_usdm() {
        use calculation::official_history;
        let (result, projected) = weighted_usdm(
            "59900",
            "59600",
            official_history::bind_timed_insufficient,
            |events| {
                official_history::check_weighted_orders(events, false, &[], None);
            },
        );
        assert_eq!(
            result["economic_result"]["final_account"]["cash"],
            "1000.00000000"
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }

    #[test]
    fn official_three_day_partial_terminal_usdm() {
        check_managed_usdm("partial_take_profit_bps", |request| {
            calculation::official_history::bind_managed(request, "partial_take_profit_bps")
        });
    }
    #[test]
    fn official_three_day_window_cancel_usdm() {
        check_managed_usdm("entry_end_minute", |request| {
            calculation::official_history::bind_managed(request, "entry_end_minute")
        });
    }
    #[test]
    fn official_three_day_timeout_usdm() {
        check_managed_usdm("max_pending_bars", |request| {
            calculation::official_history::bind_managed(request, "max_pending_bars")
        });
    }
    #[test]
    fn official_three_day_cancel_entry_usdm() {
        check_managed_usdm("cancel_on_reverse", |request| {
            calculation::official_history::bind_managed(request, "cancel_on_reverse")
        });
    }
    #[test]
    fn official_three_day_holding_usdm() {
        check_managed_usdm("max_holding_bars", |request| {
            calculation::official_history::bind_managed(request, "max_holding_bars")
        });
    }
    #[test]
    fn official_three_day_stop_usdm() {
        check_managed_usdm("stop_loss_bps", |r| {
            calculation::official_history::bind_managed(r, "stop_loss_bps")
        });
    }
    #[test]
    fn official_three_day_profit_usdm() {
        check_managed_usdm("take_profit_bps", |r| {
            calculation::official_history::bind_managed(r, "take_profit_bps")
        });
    }

    fn check_managed_usdm(condition: &str, bind: fn(&mut Value)) {
        let (result, projected) = weighted_usdm("59900", "59000", bind, |events| {
            calculation::official_history::check_managed(events, false, condition)
        });
        crate::publication::check_signal_page(&result, &projected, true, 3);
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["reserved_margin"], "0.00000000");
        assert_eq!(
            account["fees"],
            match condition {
                "max_holding_bars" | "stop_loss_bps" => "0.11890000",
                "take_profit_bps" => "0.11800000",
                "partial_take_profit_bps" => "0.04300000",
                _ => "0.00000000",
            }
        );
    }

    #[test]
    fn official_three_day_timed_expiry_usdm() {
        use calculation::official_history;
        let (result, projected) = weighted_usdm(
            "59900",
            "59600",
            official_history::bind_timed_relative,
            |events| {
                official_history::check_weighted_orders(events, false, &[], Some((2875, "BUY")));
            },
        );
        assert_eq!(
            result["economic_result"]["final_account"]["reserved_margin"],
            "0.00000000"
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }

    #[test]
    fn official_three_day_rule_block_usdm() {
        use calculation::official_history;
        // 受控买入偏移让首个限价为 2382.40，乘以 0.002 后不足 5 USDT。全部意图都在受理前被拒绝。
        let (result, projected) = weighted_usdm(
            "59900",
            "59600",
            official_history::bind_rejected_usdm,
            |events| {
                official_history::check_weighted_orders(events, false, &[], None);
            },
        );
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["fees"], "0.00000000");
        assert_eq!(account["cash"], "1000.00000000");
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }

    #[test]
    fn official_three_day_band_return_usdm() {
        use calculation::official_history;
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| official_history::bind_condition(r, "band_return"),
            |events| official_history::check_condition(events, false, "band_return"),
        );
        check_condition_usdm(result, projected);
    }
    #[test]
    fn official_three_day_channel_usdm() {
        use calculation::official_history;
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| official_history::bind_condition(r, "channel"),
            |events| official_history::check_condition(events, false, "channel"),
        );
        check_condition_usdm(result, projected);
    }
    #[test]
    fn official_three_day_daily_loss_usdm() {
        check_daily_guard("max_daily_loss_bps")
    }
    #[test]
    fn official_three_day_daily_drawdown_usdm() {
        check_daily_guard("max_daily_drawdown_bps")
    }
    fn check_daily_guard(limit: &str) {
        use calculation::official_history;
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| official_history::bind_condition(r, limit),
            |events| official_history::check_condition(events, false, limit),
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }
    #[test]
    fn official_three_day_cooldown_usdm() {
        use calculation::official_history;
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| official_history::bind_condition(r, "cooldown"),
            |events| official_history::check_condition(events, false, "cooldown"),
        );
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["fees"], "0.17880000");
        assert_eq!(account["cash"], "998.02120000");
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }
    #[test]
    fn official_three_day_cross_trail_usdm() {
        use calculation::official_history;
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| official_history::bind_condition(r, "cross_trail"),
            |events| official_history::check_condition(events, false, "cross_trail"),
        );
        check_condition_usdm(result, projected);
    }
    #[test]
    fn official_three_day_ema_risk_usdm() {
        check_protected_usdm("ema_risk")
    }
    #[test]
    fn official_three_day_macd_protected_usdm() {
        check_protected_usdm("macd_protected")
    }
    #[test]
    fn official_three_day_reentry_atr_usdm() {
        check_protected_usdm("reentry_atr")
    }
    #[test]
    fn official_three_day_breakout_risk_usdm() {
        check_protected_usdm("breakout_risk")
    }
    #[test]
    fn official_three_day_ema_daily_usdm() {
        check_protected_usdm("ema_daily")
    }
    #[test]
    fn official_three_day_macd_session_usdm() {
        check_protected_usdm("macd_session")
    }
    #[test]
    fn official_three_day_fixed_risk_reward_usdm() {
        check_protected_usdm("fixed_risk_reward")
    }
    #[test]
    fn official_three_day_atr_risk_reward_usdm() {
        check_protected_usdm("atr_risk_reward")
    }
    #[test]
    fn official_three_day_risk_ladder_usdm() {
        check_protected_usdm("risk_ladder")
    }
    #[test]
    fn official_three_day_risk_staged_usdm() {
        check_protected_usdm("risk_staged")
    }
    #[test]
    fn official_three_day_risk_profit_lock_usdm() {
        check_protected_usdm("risk_profit_lock")
    }
    #[test]
    fn official_three_day_risk_trailing_usdm() {
        check_protected_usdm("risk_trailing")
    }
    #[test]
    fn official_three_day_risk_step_lock_usdm() {
        check_protected_usdm("risk_step_lock")
    }
    #[test]
    fn official_three_day_risk_giveback_usdm() {
        check_protected_usdm("risk_giveback")
    }
    #[test]
    fn official_three_day_risk_progress_usdm() {
        check_protected_usdm("risk_progress")
    }
    #[test]
    fn official_three_day_risk_progress_staged_usdm() {
        check_protected_usdm("risk_progress_staged")
    }
    #[test]
    fn official_three_day_risk_stagnation_usdm() {
        check_protected_usdm("risk_stagnation")
    }
    #[test]
    fn official_three_day_risk_partial_timeout_usdm() {
        check_protected_usdm("risk_partial_timeout")
    }
    #[test]
    fn official_three_day_reentry_cooldown_usdm() {
        check_protected_usdm("reentry_cooldown")
    }
    #[test]
    fn official_three_day_reentry_confirm_usdm() {
        check_protected_usdm("reentry_confirm")
    }
    #[test]
    fn official_three_day_reentry_recovery_usdm() {
        check_protected_usdm("reentry_recovery")
    }
    #[test]
    fn official_three_day_reentry_pullback_usdm() {
        check_protected_usdm("reentry_pullback")
    }
    #[test]
    fn official_three_day_size_after_stop_usdm() {
        check_protected_usdm("size_after_stop")
    }
    #[test]
    fn official_three_day_size_loss_ladder_usdm() {
        check_protected_usdm("size_loss_ladder")
    }
    #[test]
    fn official_three_day_size_win_restore_usdm() {
        check_protected_usdm("size_win_restore")
    }
    #[test]
    fn official_three_day_size_reentry_risk_usdm() {
        check_protected_usdm("size_reentry_risk")
    }
    #[test]
    fn official_three_day_drawdown_size_usdm() {
        check_protected_usdm("drawdown_size")
    }
    #[test]
    fn official_three_day_drawdown_ladder_usdm() {
        check_protected_usdm("drawdown_ladder")
    }
    #[test]
    fn official_three_day_drawdown_restore_usdm() {
        check_protected_usdm("drawdown_restore")
    }
    #[test]
    fn official_three_day_drawdown_loss_risk_usdm() {
        check_protected_usdm("drawdown_loss_risk")
    }
    #[test]
    fn official_three_day_drawdown_pause_usdm() {
        check_protected_usdm("drawdown_pause")
    }
    #[test]
    fn official_three_day_drawdown_probe_usdm() {
        check_protected_usdm("drawdown_probe")
    }
    #[test]
    fn official_three_day_drawdown_probe_retry_usdm() {
        check_protected_usdm("drawdown_probe_retry")
    }
    #[test]
    fn official_three_day_drawdown_recovery_usdm() {
        check_protected_usdm("drawdown_recovery")
    }
    #[test]
    fn official_three_day_drawdown_reduce_usdm() {
        check_protected_usdm("drawdown_reduce")
    }
    #[test]
    fn official_three_day_drawdown_exit_usdm() {
        check_protected_usdm("drawdown_exit")
    }
    #[test]
    fn official_three_day_drawdown_reduce_exit_usdm() {
        check_protected_usdm("drawdown_reduce_exit")
    }
    #[test]
    fn official_three_day_drawdown_reduce_ladder_usdm() {
        check_protected_usdm("drawdown_reduce_ladder")
    }
    #[test]
    fn official_three_day_drawdown_reduce_jump_usdm() {
        check_protected_usdm("drawdown_reduce_jump")
    }
    #[test]
    fn official_three_day_drawdown_reduce_ladder_exit_usdm() {
        check_protected_usdm("drawdown_reduce_ladder_exit")
    }
    #[test]
    fn official_three_day_drawdown_reduce_mixed_usdm() {
        check_protected_usdm("drawdown_reduce_mixed")
    }
    #[test]
    fn official_three_day_daily_loss_exit_usdm() {
        check_protected_usdm("daily_loss_exit")
    }
    #[test]
    fn official_three_day_daily_loss_size_usdm() {
        check_protected_usdm("daily_loss_size")
    }
    #[test]
    fn official_three_day_daily_loss_size_recovery_usdm() {
        check_protected_usdm("daily_loss_size_recovery")
    }
    #[test]
    fn official_three_day_daily_drawdown_size_recovery_usdm() {
        check_protected_usdm("daily_drawdown_size_recovery")
    }
    #[test]
    fn official_three_day_daily_loss_size_staged_recovery_usdm() {
        check_protected_usdm("daily_loss_size_staged_recovery")
    }
    #[test]
    fn official_three_day_daily_drawdown_size_staged_recovery_usdm() {
        check_protected_usdm("daily_drawdown_size_staged_recovery")
    }
    #[test]
    fn official_three_day_daily_size_retrigger_usdm() {
        check_protected_usdm("daily_size_retrigger")
    }
    #[test]
    fn official_three_day_daily_size_recovery_mixed_usdm() {
        check_protected_usdm("daily_size_recovery_mixed")
    }
    #[test]
    fn official_three_day_daily_drawdown_size_usdm() {
        check_protected_usdm("daily_drawdown_size")
    }
    #[test]
    fn official_three_day_daily_loss_size_ladder_usdm() {
        check_protected_usdm("daily_loss_size_ladder")
    }
    #[test]
    fn official_three_day_daily_drawdown_size_ladder_usdm() {
        check_protected_usdm("daily_drawdown_size_ladder")
    }
    #[test]
    fn official_three_day_daily_size_restore_usdm() {
        check_protected_usdm("daily_size_restore")
    }
    #[test]
    fn official_three_day_daily_size_mixed_usdm() {
        check_protected_usdm("daily_size_mixed")
    }
    #[test]
    fn official_three_day_daily_loss_reduce_usdm() {
        check_protected_usdm("daily_loss_reduce")
    }
    #[test]
    fn official_three_day_daily_drawdown_reduce_usdm() {
        check_protected_usdm("daily_drawdown_reduce")
    }
    #[test]
    fn official_three_day_daily_loss_reduce_ladder_usdm() {
        check_protected_usdm("daily_loss_reduce_ladder")
    }
    #[test]
    fn official_three_day_daily_drawdown_reduce_ladder_usdm() {
        check_protected_usdm("daily_drawdown_reduce_ladder")
    }
    #[test]
    fn official_three_day_daily_reduce_exit_usdm() {
        check_protected_usdm("daily_reduce_exit")
    }
    #[test]
    fn official_three_day_daily_reduce_mixed_usdm() {
        check_protected_usdm("daily_reduce_mixed")
    }
    #[test]
    fn official_three_day_daily_drawdown_exit_usdm() {
        check_protected_usdm("daily_drawdown_exit")
    }
    #[test]
    fn official_three_day_daily_risk_exit_usdm() {
        check_protected_usdm("daily_risk_exit")
    }
    #[test]
    fn official_three_day_daily_exit_recovery_usdm() {
        check_protected_usdm("daily_exit_recovery")
    }
    #[test]
    fn official_three_day_drawdown_exit_recovery_usdm() {
        check_protected_usdm("drawdown_exit_recovery")
    }
    #[test]
    fn official_three_day_partial_profit_usdm() {
        check_protected_usdm("partial_profit")
    }
    #[test]
    fn official_three_day_partial_trailing_usdm() {
        check_protected_usdm("partial_trailing")
    }
    #[test]
    fn official_three_day_partial_cancel_usdm() {
        check_protected_usdm("partial_cancel")
    }
    #[test]
    fn official_three_day_partial_ladder_usdm() {
        check_protected_usdm("partial_ladder")
    }
    #[test]
    fn official_three_day_partial_staged_usdm() {
        check_protected_usdm("partial_staged")
    }
    #[test]
    fn official_three_day_partial_jump_usdm() {
        check_protected_usdm("partial_jump")
    }
    #[test]
    fn official_three_day_partial_second_cancel_usdm() {
        check_protected_usdm("partial_second_cancel")
    }
    fn check_protected_usdm(name: &str) {
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| calculation::official_history::bind_compound(r, name),
            calculation::official_history::compound_check(name, false),
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }
    #[test]
    fn official_three_day_ema_trend_usdm() {
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| calculation::official_history::bind_compound(r, "ema_trend"),
            calculation::official_history::check_compound,
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }
    #[test]
    fn official_three_day_macd_trend_usdm() {
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| calculation::official_history::bind_compound(r, "macd_trend"),
            calculation::official_history::check_compound,
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }
    #[test]
    fn official_three_day_reentry_usdm() {
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| calculation::official_history::bind_compound(r, "reentry"),
            calculation::official_history::check_compound,
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }
    #[test]
    fn official_three_day_breakout_usdm() {
        let (result, projected) = weighted_usdm(
            "59900",
            "59000",
            |r| calculation::official_history::bind_compound(r, "breakout"),
            calculation::official_history::check_compound,
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }
    fn check_condition_usdm(result: Value, projected: Value) {
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["fees"], "0.11890000");
        assert_eq!(account["cash"], "998.08110000");
        assert_eq!(account["reserved_margin"], "0.00000000");
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }

    #[test]
    fn official_three_day_dual_usdm() {
        use calculation::official_history;
        let (result, projected) =
            weighted_usdm("59900", "59614", official_history::bind_dual, |events| {
                official_history::check_dual(events, false)
            });
        let account = &result["economic_result"]["final_account"];
        // 1000 + (59614 - 59900) × 0.002 − 三笔成交费 − 资金费。
        assert_eq!(account["fees"], "0.17941400");
        assert_eq!(account["cash"], "999.22641612");
        assert_eq!(account["reserved_margin"], "0.00000000");
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }

    #[test]
    fn official_three_day_relative_usdm() {
        use calculation::official_history;
        let (result, projected) = weighted_usdm(
            "59900",
            "59600",
            official_history::bind_relative,
            |events| {
                // 59083.90、59530.30、59074.60 按 ±20 基点分别取到 0.10 的价格网格。
                official_history::check_weighted_orders(
                    events,
                    false,
                    &[
                        (6, 7, "BUY", "59202.00"),
                        (103, 104, "SELL", "59411.30"),
                        (265, 266, "BUY", "59192.70"),
                    ],
                    None,
                );
            },
        );
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["fees"], "0.17780600");
        assert_eq!(account["reserved_margin"], "0.00000000");
        assert_eq!(
            result["execution_facts"]["funding"]
                .as_object()
                .unwrap()
                .len(),
            9
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }

    fn check_positive_signals_usdm(bind: fn(&mut Value)) {
        check_signal_orders_usdm(bind, 6, None);
    }

    fn check_signal_orders_usdm(bind: fn(&mut Value), buy: i64, last: Option<(i64, &str)>) {
        use calculation::official_history;
        let (result, projected) = weighted_usdm("59900", "59600", bind, |events| {
            official_history::check_weighted_orders(
                events,
                false,
                &[(buy, buy + 1, "BUY", "59900.00")],
                last,
            );
        });
        // 首次完整信号后按 59900 × 0.002 成交，持有至期末，资金费与三次成交场景相同。
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["fees"], "0.05990000");
        assert_eq!(account["cash"], "999.91793012");
        assert_eq!(account["equity"], "966.26273012");
        assert_eq!(account["reserved_margin"], "0.00000000");
        assert_eq!(
            result["execution_facts"]["funding"]
                .as_object()
                .unwrap()
                .len(),
            9
        );
        crate::publication::check_signal_page(&result, &projected, true, 3);
    }

    #[test]
    fn official_three_day_weighted_usdm_expires_unfilled_buy() {
        // 前 3669 根最低 41013，第 3670 根首次触及买价并在收盘发出平仓意图。
        // 3671 最高 41304.80，下一根才成交。3674 信号转正，此后的最低价为 41420。
        let (result, _) = weighted_usdm(
            "41000",
            "41305",
            calculation::official_history::bind_weighted,
            |events| {
                calculation::official_history::check_weighted_orders(
                    events,
                    false,
                    &[
                        (20, 3670, "BUY", "41000.00"),
                        (3670, 3672, "SELL", "41305.00"),
                    ],
                    Some((3674, "BUY")),
                );
            },
        );
        let account = &result["economic_result"]["final_account"];
        // 两次成交之间无资金费槽。毛收益 0.61，双边合计手续费 0.082305。
        assert_eq!(account["fees"], "0.08230500");
        assert_eq!(account["cash"], "1000.52769500");
        assert_eq!(account["equity"], account["cash"]);
        assert_eq!(
            result["execution_facts"]["funding"]
                .as_object()
                .unwrap()
                .len(),
            9
        );
    }

    #[test]
    fn official_three_day_weighted_usdm() {
        let (result, projected) = weighted_usdm(
            "59900",
            "59600",
            calculation::official_history::bind_weighted,
            |events| {
                calculation::official_history::check_weighted_events(events, false);
            },
        );
        // 1000 + (59600 - 59900) × 0.002，三笔手续费与八个持仓槽资金费。
        // 第二次开仓到期未平，末分钟按 MARK 43072.40 计浮亏。
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["fees"], "0.17940000");
        assert_eq!(account["cash"], "999.19843012");
        assert_eq!(account["equity"], "965.54323012");
        // 末分钟 0.002 × 43072.40 × 0.004，须有当期维护证明。
        assert_eq!(account["status"], "ACTIVE");
        assert_eq!(account["maintenance_status"], "CURRENT");
        assert_eq!(account["maintenance_required"], "0.34457920");
        assert_eq!(account["reserved_margin"], "0.00000000");
        let flows = result["execution_facts"]["funding"].as_object().unwrap();
        assert_eq!(flows.len(), 9);
        for slot in result["close_curve"]["benchmark"]["funding"]["slots"]
            .as_array()
            .unwrap()
        {
            let flow = &flows[slot["source_fact"].as_str().unwrap()];
            assert_eq!(flow["cashflow"]["amount"], slot["amount"]);
        }
        let (rows, _, stats) = crate::publication::check_signal_page(&result, &projected, true, 3);
        assert_eq!(stats["trade_count"], "3");
        assert_eq!(
            rows[19]["factors"],
            json!({"close":"59060.96","fast":"59096","slow":"59040.93"})
        );
    }

    fn check_usdm_history(root: Option<&std::path::Path>, days: usize) {
        use calculation::official_history;
        use std::io::Write;

        // 官方行情，受控零延迟时钟。限价只用于触发零点前后两次成交。
        let mut timer = calculation::Timing::start();
        let count = days * 1440;
        let frozen = calculation::slices::freeze(root, days);
        let mut request = usdm_header(
            count,
            official_history::VERSION,
            "45200",
            "45100",
            &frozen.pin,
        );
        let mut execution = request.clone();
        execution["references"] = frozen.references().unwrap();
        let replay = frozen.replay(&request).unwrap();
        timer.request_ready();
        let result = calculation::slices::execute_timed(execution, replay, &mut timer).unwrap();
        let size = onlyalpha_json::compact_len(&result);
        let output_end = std::time::Instant::now();
        let replay = frozen.replay(&request).unwrap();
        request["references"] = frozen.references().unwrap();
        let start = request["start_ns"].as_i64().unwrap();
        let refs_digest = matches!(days, 5 | 30)
            .then(|| original_reference_digest(&request["references"], count));
        let factors = request["factors"].clone();
        let definition = request["definition"].clone();
        calculation::validate_verified(request, &result, replay, |_| ()).unwrap();
        timer.report_history(output_end, count, 2);
        writeln!(
            std::io::stderr().lock(),
            "usdm_days={days} usdm_result_bytes={size}"
        )
        .unwrap();

        // 1bfa32bc 的整窗原件与经济序列。工件身份及派生引用另由每次完整复演核对。
        let expected = match days {
            5 => Some([
                "18f21b1b70f7219c3e35c6a67eb2f3c1c52e038bc6a0d945c37a2206ce7a49e3",
                "28ee5380b6de6ceb7f057d366dec0a5094fde28570b510adcd92a2e06c78d804",
                "f2829a9ca354c8dddb343832f63859c63575d38d12d6fb913eaefbc2273ec7f9",
                "1093477d7337ca823183d6090166b79de07fa613d75dda91e1cde3f206520183",
                "43e364b1b926d2d039a055ca78c99e19566f567572722125d1b2f6ecac625c90",
            ]),
            30 => Some([
                "224def686c80b506d5a76a582c3684135d67b8c25ddd8f609d995bad0bf351a7",
                "8b6017010ac24ac82b329156542ef06c4db4172d3190777d573817b2a1bb651d",
                "3a5a3724a9d941699d41b8dfef70084fe2d0e1606fea6f9f5968ed502090105e",
                "5c6b1d0741abf4ada0c4b06eb420dfa290ac91c5b960dc7ad19493b5fe3a1fbd",
                "88c56ce9b5b63f502d0a60117e4031e18dec41ec1b1acad05d907539a8462cf1",
            ]),
            _ => None,
        };
        if let Some([bars, references, observations, curve, summary]) = expected {
            assert_eq!(frozen.pin, bars);
            assert_eq!(refs_digest.unwrap(), references);
            assert_eq!(original_curve_digest(&result["close_curve"], count), curve);
            for (value, digest) in [
                (&result["causal_evidence"]["observations"], observations),
                (
                    &result["economic_result"]["runtime_performance"]["summary"],
                    summary,
                ),
            ] {
                assert_eq!(
                    onlyalpha_domain::execution_history::record_digest(value),
                    digest
                );
            }
        }

        let inputs = settlement_inputs(&result);
        let mut fills = inputs.iter().filter(|row| row["op"] == "FILL");
        for (delta, price) in [(-4, "45200.00"), (6, "45100.00")] {
            let row = fills.next().unwrap();
            let fill = &row["payload"]["broker"]["record"]["payload"]["fill"];
            assert_eq!(fill["ts_init"]["unix_nanos"], FIFTH_DAY + delta * MINUTE);
            assert_eq!(fill["price"]["value"], price);
            assert_eq!(fill["quantity"]["value"], "0.002");
        }
        assert!(fills.next().is_none());

        let benchmark = &result["close_curve"]["benchmark"]["funding"];
        let slots = benchmark["slots"].as_array().unwrap();
        let flows = result["execution_facts"]["funding"].as_object().unwrap();
        assert_eq!(slots.len(), days * 3);
        assert_eq!(flows.len(), slots.len());
        let held = slots.len() - 3;
        for (i, slot) in slots.iter().enumerate() {
            let flow = &flows[slot["source_fact"].as_str().unwrap()];
            assert_eq!(flow["applied_at"], start + (i as i64 * 480 + 1) * MINUTE);
            assert_eq!(
                flow["cashflow"]["amount"],
                if i == held {
                    "-0.00118577"
                } else {
                    "0.00000000"
                }
            );
        }
        // 12 月 5 日 00:00:00.003 的结算 MARK 和费率同源。08:00 已平仓，只有持有基准收款。
        assert_eq!(slots[held]["cutoff_ns"], FIFTH_DAY + 3_000_000);
        assert_eq!(slots[held]["mark"], "45466.80000000");
        assert_eq!(slots[held]["rate"], "0.00001304");
        assert_eq!(slots[held + 1]["amount"], "0.00194436");
        // 另按官方整页的定点数逐槽半偶舍入核算。基准在首槽尚未持仓。
        check_holding(days, &result["close_curve"]["benchmark"]);
        // 1000 + (45100 - 45200) × 0.002 - 双边 0.05% 手续费 - 资金费。
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["fees"], "0.09030000");
        assert_eq!(account["cash"], "999.70851423");
        assert_eq!(account["equity"], account["cash"]);
        if matches!(days, 3 | 5) {
            let input = json!({"minute":{"references":frozen.references().unwrap()},"factors":factors, "definition":definition});
            crate::publication::check_minute_report(&result, &input, true, days, "0.002");
        }
    }

    #[test]
    fn five_day_usdm_holds_across_midnight_and_books_each_slot_once() {
        let request = simulated_usdm_window();
        let mut result = calculation::compute(&request).unwrap();
        let account = &result["economic_result"]["final_account"];
        // 0.002 × (61060 − 61050)，扣双边手续费和唯一一次非零资金费。
        assert_eq!(account["fees"], "0.12211000");
        assert_eq!(account["cash"], "999.88698960");
        assert_eq!(account["equity"], account["cash"]);
        let facts = &result["execution_facts"];
        let inputs = settlement_inputs(&result);
        let fills: Vec<_> = inputs
            .iter()
            .filter(|row| row["op"] == "FILL")
            .map(|row| {
                row["payload"]["broker"]["record"]["payload"]["fill"]["ts_init"]["unix_nanos"]
                    .as_i64()
                    .unwrap()
            })
            .collect();
        assert_eq!(fills, [FIFTH_DAY - 4 * MINUTE, FIFTH_DAY + 6 * MINUTE]);
        let flows = facts["funding"].as_object().unwrap();
        assert_eq!(flows.len(), 15);
        let benchmark = &result["close_curve"]["benchmark"]["funding"];
        let slots = benchmark["slots"].as_array().unwrap();
        assert_eq!(slots.len(), 15);
        let mut postings = inputs.iter().filter(|row| row["op"] == "FUNDING");
        for (i, event) in slots.iter().enumerate() {
            let slot = DAY + i as i64 * 480 * MINUTE;
            let id = format!("{RATE_ID}-{i}");
            assert_eq!(event["slot_ns"], slot);
            assert_eq!(event["exact_ns"], slot + 7_000_000);
            assert_eq!(event["cutoff_ns"], slot + 7_000_000);
            assert_eq!(event["source_fact"], id);
            let posted = postings.next().unwrap();
            assert_eq!(posted["time"], slot + MINUTE);
            assert_eq!(posted["payload"]["fact"]["fact_id"], id);
            let flow = &flows[&id];
            assert_eq!(flow["applied_at"], slot + MINUTE);
            if i == 12 {
                assert_eq!(flow["mark_fact"]["value"]["value"], "60998.32397826");
                assert_eq!(flow["fact"]["rate"], "0.00008935");
            }
            assert_eq!(
                flow["cashflow"]["amount"],
                if i == 12 { "-0.01090040" } else { "0.00000000" }
            );
        }
        assert!(postings.next().is_none());
        // 持有基准跳过首槽，另付 13 × 0.002 × 60000 × 0.00005，不能混入策略账本。
        assert_eq!(benchmark["net"], "-0.08890040");
        calculation::validate_result(&request, &result).unwrap();
        // 每个目录只能引用各自的原件。页数相同但换页也必须被拒绝。
        for path in [
            "/economic_result/facts",
            "/execution_facts/inputs",
            "/economic_result/scope/perpetual/source_rows",
            "/causal_evidence/configuration/perpetual/source_rows",
        ] {
            let directory = result.pointer_mut(path).unwrap();
            let original = directory.take();
            let pages = original["pages"].as_array().unwrap();
            assert!(pages.len() > 1);
            let mut changed = original.clone();
            changed["pages"][0]["sha256"] = pages[1]["sha256"].clone();
            *directory = changed;
            assert!(calculation::validate_result(&request, &result).is_err());
            *result.pointer_mut(path).unwrap() = original;
        }
        // 两个配置目录绑定的原文相同，但来源不同。替换来源或恢复旧的完整数组均须拒绝。
        let scope = "/economic_result/scope/perpetual/source_rows";
        let directory = result.pointer_mut(scope).unwrap().take();
        *result.pointer_mut(scope).unwrap() =
            result["causal_evidence"]["configuration"]["perpetual"]["source_rows"].clone();
        assert!(calculation::validate_result(&request, &result).is_err());
        *result.pointer_mut(scope).unwrap() = Value::Array(
            ["MARK", "INDEX", "FUNDING"]
                .into_iter()
                .flat_map(|role| {
                    request["references"][role]
                        .as_array()
                        .unwrap()
                        .iter()
                        .cloned()
                })
                .collect(),
        );
        assert!(calculation::validate_result(&request, &result).is_err());
        *result.pointer_mut(scope).unwrap() = directory;
        // 把第五日首笔改成前一槽的零仓入账，数量和身份仍齐全，冷读必须拒绝。
        result["execution_facts"]["funding"][format!("{RATE_ID}-12")]["cashflow"]["amount"] =
            json!("0.00000000");
        assert!(calculation::validate_result(&request, &result).is_err());
    }

    #[test]
    fn minute_installation_rejects_missing_or_cross_market_entries() {
        for profile in [Profile::Spot, Profile::Usdm] {
            let mut proof = expected(profile, MarketProbe::CURRENT);
            for key in [
                "content_sha256",
                "execution_market_sha256",
                "model_sha256",
                "rule_binding_sha256",
            ] {
                proof[key] = json!(hash(key.as_bytes()));
            }
            verify(profile, &proof).unwrap();
            let mut missing = proof.clone();
            missing.as_object_mut().unwrap().remove("strategy_entries");
            assert!(verify(profile, &missing).is_err());
            proof["strategy_entries"].as_array_mut().unwrap().pop();
            assert!(verify(profile, &proof).is_err());
            let other = if profile == Profile::Spot {
                Profile::Usdm
            } else {
                Profile::Spot
            };
            proof["strategy_entries"] = json!(super::super::entries(other.name()));
            assert!(verify(profile, &proof).is_err());
        }
    }

    #[test]
    fn execute_minute_models() {
        let image = crate::factor_build::executable_fingerprint().unwrap();
        for profile in [Profile::Spot, Profile::Usdm] {
            let data = input(profile, image).unwrap();
            let result = calculation::probe_compute(&data).unwrap();
            check_result(profile, &result).unwrap_or_else(|_| {
                panic!(
                    "{} {:?} {:?}",
                    profile.name(),
                    result["economic_result"]["final_account"],
                    result["economic_result"]["trades"]
                )
            });
            assert_eq!(execute(profile, image).unwrap(), digest(&result).unwrap());
            assert_eq!(calculation::test_probe_segments(&data, 1).unwrap(), result);
            let mut input = data;
            input["definition"] = result["causal_evidence"]["definition"].clone();
            let rows = result["causal_evidence"]["observations"]
                .as_array()
                .unwrap();
            let open = rows
                .iter()
                .position(|r| r["intent"]["side"] == "BUY")
                .unwrap();
            let held = rows
                .iter()
                .position(|r| r["intent"]["side"] == "SELL")
                .unwrap();
            for (index, field, value) in [
                (open, "account", Value::Null),
                (open, "open_orders", json!([{"status":"UNKNOWN"}])),
                (held, "account", rows[open]["account"].clone()),
                (held, "decision", rows[open]["decision"].clone()),
            ] {
                let mut changed = result.clone();
                changed["causal_evidence"]["observations"][index][field] = value;
                assert!(
                    calculation::validate_probe_result(&input, &changed).is_err(),
                    "{index} {field}"
                );
            }
            if profile == Profile::Usdm {
                // 清单仅用于定位原件。交换两个有效摘要、添字段或把估值指令
                // 指向另一条真实输入，均不能借由按需回查混过独立复核。
                let mut changed = result.clone();
                changed["economic_result"]["manifest"]["inputs"]
                    .as_array_mut()
                    .unwrap()
                    .swap(0, 1);
                assert!(calculation::validate_probe_result(&input, &changed).is_err());
                let mut changed = result.clone();
                changed["economic_result"]["manifest"]["extra"] = Value::Null;
                assert!(calculation::validate_probe_result(&input, &changed).is_err());
                let mut changed = result.clone();
                let economic = &mut changed["economic_result"];
                let first = economic["manifest"]["inputs"][0].clone();
                let point = economic["runtime_performance"]["timeline"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|p| {
                        p["provenance"]["kind"] == "VALUATION"
                            && p["provenance"]["upstream_cause"] != first
                    })
                    .unwrap();
                point["provenance"]["upstream_cause"] = first;
                assert!(calculation::validate_probe_result(&input, &changed).is_err());
                let mut changed = result.clone();
                changed["execution_facts"]["funding"][RATE_ID]["origin"] = Value::Null;
                assert!(calculation::validate_probe_result(&input, &changed).is_err());
                for key in [
                    "account",
                    "cluster",
                    "instrument",
                    "cashflow",
                    "schema_version",
                ] {
                    let mut changed = result.clone();
                    let flow = &mut changed["execution_facts"]["funding"][RATE_ID]["cashflow"];
                    assert!(flow.as_object_mut().unwrap().remove(key).is_some(), "{key}");
                    assert!(
                        calculation::validate_probe_result(&input, &changed).is_err(),
                        "{key}"
                    );
                }
            }
        }
    }
}
