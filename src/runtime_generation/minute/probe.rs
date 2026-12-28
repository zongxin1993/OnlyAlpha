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
