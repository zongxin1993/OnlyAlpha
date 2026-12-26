//! 精确安装参考行 world。与成交价 BAR 共用装配、预算和独立重读，不混用页类型。
use super::{
    FrozenArtifact, FrozenObject, FrozenPage, FrozenRequest, FrozenSource, PAGE, Result, invalid,
    sha256_hex,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    market::OnlyReferencePriceFact,
    market_source::{OnlyMarketSourceCut, funding_mark_matches},
    time::OnlyTimestamp,
};
use onlyalpha_json::{Value, encode_record, parse_record};
use wasmtime::component::{ComponentType, Lift};

#[derive(PartialEq, ComponentType, Lift)]
#[component(record)]
struct Observation {
    #[component(name = "fact-id")]
    fact_id: String,
    #[component(name = "source-row")]
    source_row: String,
}

#[derive(PartialEq, ComponentType, Lift)]
#[component(record)]
struct Page {
    binding: String,
    ordinal: u32,
    observations: Vec<Observation>,
    complete: bool,
}

impl FrozenPage for Page {
    const EXECUTE: (&'static str, &'static str) = (
        "frozen-reference-v1",
        "onlyalpha:provider/frozen-reference-history@1.0.0",
    );
    const VERIFY: (&'static str, &'static str) = (
        "frozen-reference-verifier-v1",
        "onlyalpha:provider/frozen-reference-verification@1.0.0",
    );
    const BINDING: &'static str = "FROZEN_REFERENCE_V1";
}

pub struct FrozenReferences {
    installation: FrozenSource,
    config: Value,
}

pub struct FrozenReferenceOutput {
    /// 按原时序保留 raw、raw_sha256、facts 和适用的 funding_timing。
    pub rows: Vec<Value>,
    /// 每行最后一个事实的标识。结算行以费率为主事实，同时保留同一行的结算 MARK。
    pub fact_ids: Vec<String>,
    pub provenance: Value,
}

impl FrozenReferences {
    pub fn install(
        execution: FrozenArtifact<'_>,
        verifier: FrozenArtifact<'_>,
        expected_plugin: &str,
        configuration: &Value,
    ) -> Result<Self> {
        let installation = FrozenSource::install_pages::<Page>(
            execution,
            verifier,
            expected_plugin,
            configuration,
        )?;
        let profile = installation.profile();
        if profile["kind"] != configuration["kind"]
            || profile["data_version"] != configuration["data_version"]
            || profile["source_id"].as_str().is_none_or(str::is_empty)
        {
            return Err(invalid("reference profile scope"));
        }
        Ok(Self {
            installation,
            config: configuration.clone(),
        })
    }

    pub fn profile(&self) -> &Value {
        self.installation.profile()
    }

    pub fn read(
        &self,
        request: &FrozenRequest,
        objects: &[FrozenObject],
    ) -> Result<FrozenReferenceOutput> {
        let minutes = request.count()?;
        let count = match self.config["kind"].as_str() {
            Some("MARK" | "INDEX") => minutes,
            Some("FUNDING") => self.config["exact_ms"]
                .as_array()
                .map(Vec::len)
                .filter(|n| *n > 0 && minutes.is_multiple_of(*n))
                .ok_or_else(|| invalid("funding schedule"))?,
            _ => return Err(invalid("reference role")),
        };
        let (mut reader, mut verifier, binding, provenance) =
            self.installation.open::<Page>(request, objects)?;
        if provenance["source_id"] != self.profile()["source_id"]
            || [
                "kind",
                "day_start_ms",
                "data_version",
                "objects",
                "zip_uri",
                "member_sha256",
                "exact_ms",
                "rule_version",
            ]
            .iter()
            .any(|field| provenance.get(*field) != self.config.get(*field))
            || provenance["day_start_ms"] != request.start_ms
            || self.config["objects"].as_object().is_none_or(|map| {
                map.len() != objects.len()
                    || objects.iter().any(|item| {
                        map.get(&item.role).and_then(Value::as_str) != Some(item.sha256.as_str())
                    })
            })
        {
            return Err(invalid("reference provenance"));
        }
        let mut rows = Vec::with_capacity(count);
        let mut fact_ids = Vec::with_capacity(count);
        for ordinal in 0..count.div_ceil(usize::from(PAGE)) as u32 {
            let page = reader.page(&binding, ordinal)?;
            if page != verifier.page(&binding, ordinal)?
                || page.ordinal != ordinal
                || page.binding != binding
                || page.observations.len() != usize::from(PAGE).min(count - rows.len())
                || page.complete != (rows.len() + page.observations.len() == count)
            {
                return Err(invalid("reference page or sequence mismatch"));
            }
            for item in page.observations {
                let row = parse_record(item.source_row.as_bytes(), 8192)
                    .map_err(|_| invalid("reference encoding"))?;
                let facts = row["facts"]
                    .as_array()
                    .filter(|facts| !facts.is_empty() && facts.len() <= 2)
                    .ok_or_else(|| invalid("reference facts"))?;
                if facts
                    .last()
                    .is_none_or(|fact| fact["fact_id"] != item.fact_id)
                {
                    return Err(invalid("reference fact identity"));
                }
                self.verify_row(request, rows.len(), count, &row, facts)?;
                rows.push(row);
                fact_ids.push(item.fact_id);
            }
        }
        // 与 Runtime 采用同一领域校验，拒绝改写原行、重复事实或错配结算。
        let cut = Value::Array(rows);
        let digest = sha256_hex(
            &encode_record(&cut, 32 * 1024 * 1024).map_err(|_| invalid("reference cut size"))?,
        );
        OnlyMarketSourceCut::read_record(&cut, &digest)
            .map_err(|_| invalid("reference source cut"))?;
        let Value::Array(rows) = cut else {
            unreachable!()
        };
        Ok(FrozenReferenceOutput {
            rows,
            fact_ids,
            provenance,
        })
    }

    fn verify_row(
        &self,
        request: &FrozenRequest,
        index: usize,
        count: usize,
        row: &Value,
        facts: &[Value],
    ) -> Result<()> {
        let wrong = || invalid("reference role, original or clock");
        let reference = OnlyReferencePriceFact::from_record(&facts[0]).map_err(|_| wrong())?;
        let event_ms = if self.config["kind"] == "FUNDING" {
            let [mark, rate] = facts else {
                return Err(wrong());
            };
            let timing = &row["funding_timing"];
            let step = (request.end_ms - request.start_ms) / count as i64;
            let slot = request.start_ms + index as i64 * step;
            let exact = self.config["exact_ms"][index]
                .as_i64()
                .filter(|v| (slot..slot + step).contains(v))
                .ok_or_else(wrong)?;
            let nanos = exact.checked_mul(1_000_000).ok_or_else(wrong)?;
            if !funding_mark_matches(mark, rate)
                || timing["slot_ns"] != slot.checked_mul(1_000_000).ok_or_else(wrong)?
                || timing["rule_version"] != self.config["rule_version"]
                || ["exact_ns", "cutoff_ns", "observed_ns"]
                    .iter()
                    .any(|key| timing[*key] != nanos)
            {
                return Err(wrong());
            }
            exact
        } else {
            if facts.len() != 1
                || row.get("funding_timing").is_some()
                || facts[0]["kind"] != self.config["kind"]
                || facts[0]["source_record_hash"] != row["raw_sha256"]
            {
                return Err(wrong());
            }
            request.start_ms + (index as i64 + 1) * i64::from(request.minutes) * 60_000
        };
        if reference.instrument_id().to_string() != request.instrument
            || facts[0]["source"] != self.profile()["source_id"]
            || facts[0]["data_version"] != self.config["data_version"]
            || *reference.ts_event()
                != OnlyTimestamp::from_unix_millis(event_ms.into())
                    .to_datetime_exact()
                    .map_err(|_| wrong())?
            || reference.ts_init() != reference.ts_event()
        {
            return Err(wrong());
        }
        Ok(())
    }
}
