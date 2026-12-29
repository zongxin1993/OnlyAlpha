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
pub(super) const USDM_CONTRACT: &str = "onlyalpha.backtest.minute-usdm-execution/2";
const FINGERPRINT: &str = "release_manifest_fingerprint";
const ROOT: &[&str] = &["backtest-rule-originals"];
const DAY: i64 = 1_796_083_200_000_000_000;
const MINUTE: i64 = 60_000_000_000;
const END: i64 = DAY + 1_440 * MINUTE;
const JSON_LIMIT: usize = 128 * 1024;
const ORIGINALS: [(&str, &str, usize); 4] = [
    ("market", "wasm", spot::PROBE_SIZE),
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

    fn simulation(self, model: &Value) -> Value {
        let mut simulation = json!({"basis":"FROZEN_SIMULATION","venue_config":model["venue_config"],
            "initial_cash":model["initial_cash"],"currency":"USDT","positions":[],
            "quantity":model["quantity"],"buy_limit":model["buy_limit"],
            "sell_limit":model["sell_limit"],"fee_rate":model["fee_rate"],
            "fee_catalog":model["fee_catalog"]});
        if self == Self::Usdm {
            simulation["forced_reductions"] = model["forced_reductions"].clone();
        }
        simulation
    }
}

pub(super) struct MinuteRules {
    profile: Profile,
    objects: [Vec<u8>; 4],
    model: Value,
    market: Value,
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
            "basis":"FROZEN_SIMULATION","market":self.profile.market(),"instrument":self.profile.instrument(),
            "period_minutes":1,"from_ns":DAY,"until_ns":END,"rule_version":self.model["policy"]["scenario"],
            "originals":originals,"policy_sha256":digest(&self.model["policy"])?,
            "limit_rules_sha256":digest(&self.model["limit_rules"])?,
        }))
    }

    pub(super) fn manifest(&self, namespace: &str, installed: &Value) -> Result<Value> {
        if !super::backtest_execution_advertised(self.profile.name(), installed)? {
            return Err(Error::Missing);
        }
        let evidence = installed["tested_core"]["probe"]["executions"]
            .as_array()
            .ok_or(Error::Corrupt)?
            .iter()
            .find(|row| row["capability"]["contract"] == self.profile.contract())
            .map(|row| &row["evidence"])
            .ok_or(Error::Missing)?;
        self.verify_probe(evidence)?;
        let image = &installed["loaded_image"];
        let simulation = self.profile.simulation(&self.model);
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
                "probe":evidence,"market_rule":self.rule_binding()?,
                "execution_market":self.market,"execution_market_sha256":digest(&self.market)?,
                "simulation":simulation,"simulation_sha256":digest(&simulation)?,
                "model":self.model,"model_sha256":digest(&self.model)?,
            }),
            FINGERPRINT,
        )
    }

    fn verify_probe(&self, evidence: &Value) -> Result<()> {
        probe::verify(self.profile, evidence)?;
        if evidence["execution_market_sha256"] != digest(&self.market)?
            || evidence["model_sha256"] != digest(&self.model)?
            || evidence["rule_binding_sha256"] != digest(&self.rule_binding()?)?
            || self.model["profile"] != self.profile.name()
            || self.model["market"] != self.profile.market()
        {
            return Err(Error::RuleInstallation);
        }
        Ok(())
    }

    // 历史查询只核对原 Generation 的原始探针及原件，不能用当前策略或新探针代替。
    pub(super) fn reopen(journal: &Journal, release: &Value) -> Result<Self> {
        let profile = Profile::parse(super::release::release_profile(release)?)?;
        let directory = journal.directory().open_path(ROOT, false)?;
        let mut objects = std::array::from_fn(|_| Vec::new());
        for ((key, suffix, limit), object) in ORIGINALS.into_iter().zip(&mut objects) {
            let pin = text(&release["market_rule"]["originals"][key], "sha256")?;
            require_digest(pin)?;
            *object = directory.read(&format!("{pin}.{suffix}"), Access::Record, limit)?;
            if hash(object) != pin {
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

    pub(super) fn validate(
        &self,
        fingerprint: &str,
        request: Window,
        bars: &[OnlyBar],
    ) -> Result<Value> {
        if request.instrument != self.profile.instrument()
            || request.minutes != 1
            || request.start_ns != DAY
            || request.end_ns != END
            || bars.len() != 1440
        {
            return Err(Error::Invalid);
        }
        let semantic =
            OnlyBarSemantic::fixed_duration(1.into(), None).map_err(|_| Error::Corrupt)?;
        let rules = OnlyStaticLimitRules::from_record(&self.model["limit_rules"])
            .map_err(|_| Error::Corrupt)?;
        for (row, bar) in bars.iter().enumerate() {
            let start = DAY + row as i64 * MINUTE;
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
        let rows = Value::Array(bars.iter().map(OnlyDomainModel::to_record).collect());
        signed(
            json!({"schema_version":1,"release_manifest_fingerprint":fingerprint,
            "profile":self.profile.name(),"market":self.profile.market(),"rule_binding":self.rule_binding()?,
            "instrument":request.instrument,"period_minutes":1,"start_ns":DAY,"end_ns":END,
            "bar_count":bars.len(),"bars_sha256":hash(&compact_bytes(&rows)),"model_sha256":digest(&self.model)?,
            "status":"PASSED","violation":null}),
            "validation_fingerprint",
        )
    }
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
    /// 冷读使用留存的原签发和探针，不重新加载插件或选择当前 Generation。
    pub(crate) fn retained_minute_profile(release: &Value) -> Result<&str> {
        let name = super::release::release_profile(release)?;
        let profile = Profile::parse(name)?;
        checked_digest(release, FINGERPRINT)?;
        let evidence = &release["probe"];
        probe::verify(profile, evidence)?;
        if release["purpose"] != "BACKTEST_PREPARATION"
            || evidence["model_sha256"] != release["model_sha256"]
            || release["model_sha256"] != digest(&release["model"])?
            || evidence["execution_market_sha256"] != release["execution_market_sha256"]
            || release["execution_market_sha256"] != digest(&release["execution_market"])?
            || evidence["rule_binding_sha256"] != digest(&release["market_rule"])?
            || release["simulation"] != profile.simulation(&release["model"])
            || release["simulation_sha256"] != digest(&release["simulation"])?
        {
            return Err(Error::Corrupt);
        }
        Ok(name)
    }

    /// 计算子进程与独立复演方从同一四件原件重建。作业授权和原签发由宿主另验。
    pub(crate) fn restore_minute_market(
        release: &Value,
        objects: [Vec<u8>; 4],
        bars: &[OnlyBar],
        validation: &Value,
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
        if release["purpose"] != "BACKTEST_PREPARATION"
            || release["model"] != rules.model
            || release["model_sha256"] != digest(&rules.model)?
            || release["market_rule"] != rules.rule_binding()?
            || release["execution_market"] != rules.market
            || release["execution_market_sha256"] != digest(&rules.market)?
            || release["simulation"] != profile.simulation(&rules.model)
            || release["simulation_sha256"] != digest(&release["simulation"])?
            || rules.validate(
                fingerprint,
                Window {
                    instrument: profile.instrument().into(),
                    minutes: 1,
                    start_ns: DAY,
                    end_ns: END,
                },
                bars,
            )? != *validation
        {
            return Err(Error::Corrupt);
        }
        Ok(rules.model)
    }
}
