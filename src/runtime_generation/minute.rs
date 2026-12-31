//! 按单一已探测的分钟执行契约签发。由原 Generation 与四件不可变原件共同约束。
mod market;
pub(super) mod probe;

use super::{
    Access, Error, Journal, Result, RuntimeGenerations, checked_digest, digest, exact_fields, hash,
    require_digest, signed, text,
};
use crate::worker::{minute::calculation, spot};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    market::{OnlyBar, OnlyBarSemantic},
    market_rules::OnlyStaticLimitRules,
    numeric::only_remainder,
    time::OnlyTimestamp,
};
use onlyalpha_json::{Value, compact_bytes, json, parse_record};
use onlyalpha_wasm_host::market_history::Window;

pub(crate) const MINUTE_SPOT_PROFILE: &str = "BTC_SPOT_MINUTE_BACKTEST_V1";
pub(crate) const MINUTE_USDM_PROFILE: &str = "BTC_USDM_MINUTE_BACKTEST_V1";
pub(super) const CONTRACT: &str = "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V4";
pub(super) const SPOT_CONTRACT: &str = "onlyalpha.backtest.minute-spot-execution/1";
pub(super) const USDM_CONTRACT: &str = "onlyalpha.backtest.minute-usdm-execution/1";
fn entries(profile: &str) -> &'static [&'static str] {
    use crate::admission::{
        MOVING_AVERAGE_ENTRY, SPOT_BLEND_ENTRY, SPOT_MINUTE_ENTRY, SPOT_THRESHOLD_ENTRY,
        USDM_BLEND_ENTRY, USDM_MINUTE_ENTRY, USDM_THRESHOLD_ENTRY,
    };
    match profile {
        MINUTE_SPOT_PROFILE => &[
            SPOT_MINUTE_ENTRY,
            MOVING_AVERAGE_ENTRY,
            SPOT_BLEND_ENTRY,
            SPOT_THRESHOLD_ENTRY,
            crate::admission::SPOT_DUAL_ENTRY,
            crate::admission::SPOT_CONDITIONAL_ENTRY,
        ],
        MINUTE_USDM_PROFILE => &[
            USDM_MINUTE_ENTRY,
            USDM_BLEND_ENTRY,
            USDM_THRESHOLD_ENTRY,
            crate::admission::USDM_MEAN_ENTRY,
            crate::admission::USDM_DUAL_ENTRY,
            crate::admission::USDM_CONDITIONAL_ENTRY,
        ],
        _ => &[],
    }
}

/// 签发按市场明示允许的回调，样例仍只用于安装探针。
pub(crate) fn permits_minute_callback(release: &Value, entry: &Value) -> bool {
    let Some(profile) = release["profile"].as_str() else {
        return false;
    };
    let allowed = entries(profile);
    release["simulation"]["strategy_entries"] == json!(allowed)
        && entry.as_str().is_some_and(|e| allowed.contains(&e))
}

const FINGERPRINT: &str = "release_manifest_fingerprint";
const ROOT: &[&str] = &["backtest-rule-originals"];
pub(crate) fn minute_contract_instrument() -> Result<Value> {
    market::instrument_input(Profile::Usdm)
}

const DAY: i64 = 1_796_083_200_000_000_000;
const MINUTE: i64 = 60_000_000_000;
const END: i64 = DAY + 1_440 * MINUTE;
const JSON_LIMIT: usize = 128 * 1024;
const ORIGINALS: [(&str, &str, usize); 4] = [
    ("market", "wasm", super::market_rules::ARTIFACT_LIMIT),
    ("public", "public.json", JSON_LIMIT),
    ("settings", "settings.json", JSON_LIMIT),
    ("instrument", "instrument.json", JSON_LIMIT),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Profile {
    Spot,
    Usdm,
}

impl Profile {
    pub(super) fn parse(profile: &str) -> Result<Self> {
        match profile {
            MINUTE_SPOT_PROFILE => Ok(Self::Spot),
            MINUTE_USDM_PROFILE => Ok(Self::Usdm),
            _ => Err(Error::Invalid),
        }
    }

    pub(super) fn from_contract(contract: &str) -> Result<Self> {
        match contract {
            SPOT_CONTRACT => Ok(Self::Spot),
            USDM_CONTRACT => Ok(Self::Usdm),
            _ => Err(Error::Corrupt),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Spot => MINUTE_SPOT_PROFILE,
            Self::Usdm => MINUTE_USDM_PROFILE,
        }
    }

    pub(super) fn contract(self) -> &'static str {
        match self {
            Self::Spot => SPOT_CONTRACT,
            Self::Usdm => USDM_CONTRACT,
        }
    }

    pub(super) fn market(self) -> &'static str {
        match self {
            Self::Spot => "BINANCE_SPOT",
            Self::Usdm => "BINANCE_USDM",
        }
    }

    fn instrument(self) -> &'static str {
        match self {
            Self::Spot => "BTCUSDT.BINANCE",
            Self::Usdm => crate::integration::USDM_INSTRUMENT,
        }
    }
}

pub(super) struct MinuteRules {
    profile: Profile,
    objects: [Vec<u8>; 4],
    model: Value,
    market: Value,
}

/// 清单、原安装和已核验代际的探针必须逐项指向同一组件。
/// 以原件声明的确切长度读取，只读查证不运行该组件。
fn bound_component<'a>(
    original: &'a Value,
    installation: &Value,
    evidence: &Value,
) -> Result<super::native::MarketProbe<'a>> {
    let sha256 = text(original, "sha256")?;
    let size = original["size"].as_u64().ok_or(Error::Corrupt)?;
    if !super::is_digest(sha256)
        || !(1..=super::market_rules::ARTIFACT_LIMIT as u64).contains(&size)
        || [installation, evidence]
            .iter()
            .any(|record| record["artifact_sha256"] != sha256 || record["artifact_size"] != size)
    {
        return Err(Error::Corrupt);
    }
    Ok(super::native::MarketProbe { size, sha256 })
}

#[cfg(test)]
#[test]
fn historical_component_matches_original_installation_and_probe() {
    let size = spot::PROBE_SIZE + 1;
    let sha = hash(b"original minute market");
    let original = json!({"size":size,"sha256":sha});
    let installation = json!({"artifact_size":size,"artifact_sha256":sha});
    let probe = installation.clone();
    let component = bound_component(&original, &installation, &probe).unwrap();
    assert_eq!(component.size, size as u64);
    assert_eq!(component.sha256, sha);
    let current = json!({"artifact_size":spot::PROBE_SIZE,"artifact_sha256":spot::PROBE_SHA256});
    assert!(bound_component(&original, &current, &probe).is_err());
    assert!(bound_component(&original, &installation, &current).is_err());
    assert!(bound_component(&original, &installation, &Value::Null).is_err());
    for bad in [0, super::market_rules::ARTIFACT_LIMIT + 1] {
        let object = json!({"size":bad,"sha256":sha});
        let pin = json!({"artifact_size":bad,"artifact_sha256":sha});
        assert!(bound_component(&object, &pin, &pin).is_err());
    }
    for (key, value) in [
        ("artifact_size", json!(size + 1)),
        ("artifact_sha256", json!(hash(b"wrong"))),
    ] {
        let mut other = probe.clone();
        other[key] = value;
        assert!(bound_component(&original, &installation, &other).is_err());
        assert!(bound_component(&original, &other, &probe).is_err());
    }
}

impl MinuteRules {
    pub(super) fn selected(profile: Profile) -> Result<Self> {
        Self::load(profile, spot::market_probe_bytes()?)
    }

    fn load(profile: Profile, wasm: Vec<u8>) -> Result<Self> {
        let original = market::instrument_input(profile)?;
        let model = calculation::model(profile.name(), &original, DAY, END)
            .map_err(|_| Error::RuleInstallation)?;
        let objects = market::originals(profile, &model, wasm)?;
        let market = market::install(profile, &model, &objects)?;
        Ok(Self {
            profile,
            objects,
            model,
            market,
        })
    }

    pub(super) fn into_objects(self) -> [Vec<u8>; 4] {
        self.objects
    }

    fn rule_binding(&self) -> Result<Value> {
        let mut originals = json!({});
        for ((name, _, limit), data) in ORIGINALS.into_iter().zip(&self.objects) {
            if data.is_empty() || data.len() > limit {
                return Err(Error::RuleInstallation);
            }
            originals[name] = json!({"sha256":hash(data),"size":data.len()});
        }
        Ok(json!({
            "basis":"RECORDED_MINUTE_SIMULATION_V1","market":self.profile.market(),
            "instrument_scope":if self.profile==Profile::Spot {"AUTHORIZED_BINANCE_SPOT_USDT"} else {self.profile.instrument()},
            "installation_sample":{"instrument":self.profile.instrument(),"from_ns":DAY,"until_ns":END},
            "period_minutes":1,"rule_version":self.model["policy"]["scenario"],
            "originals":originals,"policy_sha256":digest(&self.model["policy"])?,
            "limit_rules_sha256":digest(&self.model["limit_rules"])?,
        }))
    }

    fn simulation(&self) -> Value {
        json!({"basis":"RECORDED_MINUTE_SIMULATION_V1","venue_config":self.model["venue_config"],
            "initial_cash_source":"PREPARATION","default_cash":self.model["initial_cash"],"currency":"USDT","positions":[],
            "strategy_entries":entries(self.profile.name()),"order_parameters":"PUBLISHED_STRATEGY_REVISION","fee_rate":self.model["fee_rate"],
            "fee_catalog":self.model["fee_catalog"]})
    }

    pub(super) fn manifest(&self, namespace: &str, installed: &Value) -> Result<Value> {
        let evidence = super::native::verified_backtest_probe(self.profile.name(), installed)?;
        let binding = self.rule_binding()?;
        let component = bound_component(
            &binding["originals"]["market"],
            &self.market["installation"],
            evidence,
        )?;
        probe::verify_bound(self.profile, evidence, component)?;
        self.verify_probe_binding(evidence, &binding)?;
        let image = &installed["loaded_image"];
        let simulation = self.simulation();
        signed(
            json!({
                "schema_version":4,"contract":CONTRACT,"purpose":"BACKTEST_PREPARATION",
                "profile":self.profile.name(),"market":self.profile.market(),"execution_contract":self.profile.contract(),
                "semantic_store_id":namespace,"artifact_manifest_fingerprint":installed["artifact_manifest_fingerprint"],
                "artifact_sha256":image["artifact_sha256"],"artifact_size":image["artifact_size"],
                "target":image["target"],"version":image["version"],
                "runtime_generation_fingerprint":installed["runtime_generation_fingerprint"],
                "installed_proof_fingerprint":installed["installed_proof_fingerprint"],
                "validation_evidence_fingerprint":installed["validation_evidence_fingerprint"],
                "probe":evidence,"market_rule":binding,
                "execution_market":self.market,"execution_market_sha256":digest(&self.market)?,
                "simulation":simulation,"simulation_sha256":digest(&simulation)?,
                "model":self.model,"model_sha256":digest(&self.model)?,
            }),
            FINGERPRINT,
        )
    }

    fn verify_probe(&self, evidence: &Value) -> Result<()> {
        probe::verify(self.profile, evidence)?;
        self.verify_probe_binding(evidence, &self.rule_binding()?)
    }

    fn verify_probe_binding(&self, evidence: &Value, binding: &Value) -> Result<()> {
        if evidence["execution_market_sha256"] != digest(&self.market)?
            || evidence["model_sha256"] != digest(&self.model)?
            || evidence["rule_binding_sha256"] != digest(binding)?
            || self.model["profile"] != self.profile.name()
            || self.model["market"] != self.profile.market()
        {
            return Err(Error::RuleInstallation);
        }
        Ok(())
    }

    // 历史查询只核对原 Generation 的原始探针及原件，不能用当前策略或新探针代替。
    pub(super) fn reopen(journal: &Journal, release: &Value, evidence: &Value) -> Result<Self> {
        let profile = Profile::parse(super::release::release_profile(release)?)?;
        if release["probe"] != *evidence {
            return Err(Error::Corrupt);
        }
        let component = bound_component(
            &release["market_rule"]["originals"]["market"],
            &release["execution_market"]["installation"],
            evidence,
        )?;
        let directory = journal.directory().open_path(ROOT, false)?;
        let mut objects = std::array::from_fn(|_| Vec::new());
        for ((key, suffix, limit), object) in ORIGINALS.into_iter().zip(&mut objects) {
            let pin = text(&release["market_rule"]["originals"][key], "sha256")?;
            require_digest(pin)?;
            let limit = if key == "market" {
                component.size as usize
            } else {
                limit
            };
            *object = directory.read(&format!("{pin}.{suffix}"), Access::Record, limit)?;
            if (key == "market" && object.len() != limit) || hash(object) != pin {
                return Err(Error::Corrupt);
            }
        }
        Ok(Self {
            profile,
            objects,
            model: release["model"].clone(),
            market: release["execution_market"].clone(),
        })
    }

    pub(super) fn publish(&self, journal: &Journal) -> Result<()> {
        let directory = journal.directory().open_path(ROOT, true)?;
        for ((_, suffix, limit), object) in ORIGINALS.into_iter().zip(&self.objects) {
            directory.put(
                &format!("{}.{suffix}", hash(object)),
                object,
                Access::Record,
                limit,
            )?;
        }
        Ok(())
    }

    pub(super) fn verify(&self, journal: &Journal) -> Result<()> {
        let directory = journal.directory().open_path(ROOT, false)?;
        for ((_, suffix, _), object) in ORIGINALS.into_iter().zip(&self.objects) {
            directory.confirm_record(&format!("{}.{suffix}", hash(object)), object)?;
        }
        Ok(())
    }

    pub(super) fn validate<B: std::borrow::Borrow<OnlyBar>>(
        &self,
        fingerprint: &str,
        request: Window,
        count: usize,
        bars: impl Iterator<Item = Result<B>>,
        model: &Value,
    ) -> Result<Value> {
        if request.minutes != 1
            || request.start_ns < 0
            || count < 3
            || request.start_ns % MINUTE != 0
            || request.end_ns % MINUTE != 0
            || request.end_ns.checked_sub(request.start_ns)
                != i64::try_from(count)
                    .ok()
                    .and_then(|n| n.checked_mul(MINUTE))
            || model["profile"] != self.profile.name()
            || model["market"] != self.profile.market()
            || !model["entry_point"]
                .as_str()
                .is_some_and(|e| entries(self.profile.name()).contains(&e))
            || model["policy"]["instrument_id"] != request.instrument
            || (self.profile == Profile::Usdm && model["instrument"] != self.model["instrument"])
        {
            return Err(Error::Invalid);
        }
        let semantic =
            OnlyBarSemantic::fixed_duration(1.into(), None).map_err(|_| Error::Corrupt)?;
        let rules =
            OnlyStaticLimitRules::from_record(&model["limit_rules"]).map_err(|_| Error::Corrupt)?;
        use sha2::{Digest, Sha256};
        let mut bars_hash = Sha256::new();
        bars_hash.update(b"[");
        let mut seen = 0;
        for (row, bar) in bars.enumerate() {
            if row >= count {
                return Err(Error::Invalid);
            }
            let item = bar?;
            let bar = item.borrow();
            if row > 0 {
                bars_hash.update(b",");
            }
            bars_hash.update(compact_bytes(&bar.to_record()));
            seen += 1;
            let start = request.start_ns + row as i64 * MINUTE;
            if bar.instrument_id() != rules.instrument_id()
                || bar.bar_type().semantic() != &semantic
                || !*bar.is_closed()
                || OnlyTimestamp::from_datetime(*bar.bar_start())
                    != OnlyTimestamp::from_unix_nanos(start.into())
                || OnlyTimestamp::from_datetime(*bar.bar_end())
                    != OnlyTimestamp::from_unix_nanos((start + MINUTE).into())
                || bar.ts_event() != bar.bar_end()
                || bar.ts_init() != bar.bar_end()
            {
                return Err(Error::Invalid);
            }
            for price in [bar.open(), bar.high(), bar.low(), bar.close()] {
                let value = price.value();
                if value.is_zero()
                    || value.is_negative()
                    || !only_remainder(value, rules.price_tick())
                        .map_err(|_| Error::Invalid)?
                        .is_zero()
                    || rules.minimum_price().as_ref().is_some_and(|lo| value < lo)
                    || rules.maximum_price().as_ref().is_some_and(|hi| value > hi)
                {
                    return Err(Error::Invalid);
                }
            }
        }
        let binding = minute_rule_binding(
            &self.rule_binding()?,
            model,
            request.start_ns,
            request.end_ns,
        )?;
        if seen != count {
            return Err(Error::Invalid);
        }
        bars_hash.update(b"]");
        let bars_sha256: String = bars_hash
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        signed(
            json!({"schema_version":1,"release_manifest_fingerprint":fingerprint,
            "profile":self.profile.name(),"market":self.profile.market(),"rule_binding":binding,
            "instrument":request.instrument,"period_minutes":1,"start_ns":request.start_ns,"end_ns":request.end_ns,
            "bar_count":count,"bars_sha256":bars_sha256,"model_sha256":digest(model)?,
            "status":"PASSED","violation":null}),
            "validation_fingerprint",
        )
    }
}

pub(crate) fn minute_rule_binding(
    installation: &Value,
    model: &Value,
    start: i64,
    end: i64,
) -> Result<Value> {
    if installation["basis"] != "RECORDED_MINUTE_SIMULATION_V1"
        || installation["market"] != model["market"]
    {
        return Err(Error::RuleInstallation);
    }
    Ok(
        json!({"installation":installation,"instrument":model["policy"]["instrument_id"],
        "from_ns":start,"until_ns":end,"policy_sha256":digest(&model["policy"])?,
        "limit_rules_sha256":digest(&model["limit_rules"])?}),
    )
}

/// 本机独立验证获准的市场组件和当前程序。依次返回现货、永续的模拟执行证据。
/// 此入口既不签发 Generation，也不授予业务执行或数据读取权限。
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn verify_minute_probes(wasm: &[u8]) -> Result<[Value; 2]> {
    if wasm.len() != spot::PROBE_SIZE || hash(wasm) != spot::PROBE_SHA256 {
        return Err(Error::RuleInstallation);
    }
    let image = crate::factor_build::executable_fingerprint().map_err(|_| Error::WrongImage)?;
    let check = |profile| -> Result<Value> {
        let rules = MinuteRules::load(profile, wasm.to_vec())?;
        let evidence = probe::evidence(&rules, image)?;
        rules.verify_probe(&evidence)?;
        Ok(evidence)
    };
    Ok([check(Profile::Spot)?, check(Profile::Usdm)?])
}

impl RuntimeGenerations {
    /// 计算子进程与独立复演方从同一四件原件重建。作业授权和原签发由宿主另验。
    pub(crate) fn restore_minute_market(
        release: &Value,
        objects: [Vec<u8>; 4],
        replay: &dyn onlyalpha_runtime::trading::backtest::MinuteReplay,
        validation: &Value,
        simulation: &Value,
    ) -> Result<Value> {
        exact_fields(
            release,
            &[
                "schema_version",
                "contract",
                "purpose",
                "profile",
                "market",
                "execution_contract",
                "semantic_store_id",
                "artifact_manifest_fingerprint",
                "artifact_sha256",
                "artifact_size",
                "target",
                "version",
                "runtime_generation_fingerprint",
                "installed_proof_fingerprint",
                "validation_evidence_fingerprint",
                "probe",
                "market_rule",
                "execution_market",
                "execution_market_sha256",
                "simulation",
                "simulation_sha256",
                "model",
                "model_sha256",
                FINGERPRINT,
            ],
        )?;
        let profile = Profile::parse(super::release::release_profile(release)?)?;
        let fingerprint = checked_digest(release, FINGERPRINT)?;
        let model = calculation::model(
            profile.name(),
            &market::instrument_input(profile)?,
            DAY,
            END,
        )
        .map_err(|_| Error::RuleInstallation)?;
        let [wasm, public, settings, instrument] = objects;
        let expected = market::originals(profile, &model, wasm)?;
        if expected[1] != public || expected[2] != settings || expected[3] != instrument {
            return Err(Error::Corrupt);
        }
        let market = market::install(profile, &model, &expected)?;
        let rules = MinuteRules {
            profile,
            objects: expected,
            model,
            market,
        };
        rules.verify_probe(&release["probe"])?;
        let flat = replay.flat().ok();
        let mut rows = replay.cursor();
        if release["purpose"] != "BACKTEST_PREPARATION"
            || release["model"] != rules.model
            || release["model_sha256"] != digest(&rules.model)?
            || release["market_rule"] != rules.rule_binding()?
            || release["execution_market"] != rules.market
            || release["execution_market_sha256"] != digest(&rules.market)?
            || release["simulation"] != rules.simulation()
            || release["simulation_sha256"] != digest(&release["simulation"])?
            || rules.validate(
                fingerprint,
                Window {
                    instrument: text(validation, "instrument")?.into(),
                    minutes: 1,
                    start_ns: validation["start_ns"].as_i64().ok_or(Error::Invalid)?,
                    end_ns: validation["end_ns"].as_i64().ok_or(Error::Invalid)?,
                },
                replay.len(),
                (0..replay.len()).map(|index| {
                    use std::borrow::Cow;
                    if let Some(flat) = flat {
                        Ok(Cow::Borrowed(flat.inputs().records()[index].bar()))
                    } else {
                        Ok(Cow::Owned(
                            rows.get(index).map_err(|_| Error::Corrupt)?.bar().clone(),
                        ))
                    }
                }),
                simulation,
            )? != *validation
        {
            return Err(Error::Corrupt);
        }
        Ok(simulation.clone())
    }
}
