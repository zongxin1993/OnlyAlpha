//! 单标的研究按事先冻结的区间计算因子、标签和时序统计。
use super::{Error, FactorExpr, ResearchPanel, ResearchPlan, TargetExpr, Value, error};
use onlyalpha_execution::digest;
use onlyalpha_research_statistics::time_series as stats;
use serde_json::json;
pub use stats::Descriptive;
/// 等分为开发和样本外两段的最大观察行数，仍需同时满足单段重采样预算。
pub const MAX_STUDY_ROWS: usize = stats::MAX_ROWS * 2;

#[derive(Clone, Copy, Debug)]
pub struct Sampling {
    pub expected_block_length: usize,
    pub replicates: usize,
    pub confidence_bps: u16,
    pub seed: [u8; 32],
}

pub struct Study {
    start: i64,
    split: i64,
    end: i64,
    bar: i64,
    horizon: usize,
    sampling: Sampling,
}

impl Study {
    pub fn new(
        start: i64,
        end: i64,
        bar: i64,
        horizon: usize,
        sampling: Sampling,
    ) -> Result<Self, Error> {
        let width = end
            .checked_sub(start)
            .ok_or_else(|| error("RESEARCH_WINDOW"))?;
        if start <= 0 || bar <= 0 || width <= 0 || start % bar != 0 || width % bar != 0 {
            return Err(error("RESEARCH_WINDOW"));
        }
        let n = width / bar;
        // 两段分别统计。奇数行时后段多一项。
        if !(4..=MAX_STUDY_ROWS as i64).contains(&n)
            || horizon == 0
            || horizon >= n as usize / 2
            || sampling.expected_block_length <= horizon
            || sampling.expected_block_length > 4096
            || !(400..=8192).contains(&sampling.replicates)
            || !(8000..=9900).contains(&sampling.confidence_bps)
            || (n as usize).div_ceil(2) * sampling.replicates > stats::MAX_WORK
        {
            return Err(error("RESEARCH_STUDY_BUDGET"));
        }
        Ok(Self {
            start,
            split: start + n / 2 * bar,
            end,
            bar,
            horizon,
            sampling,
        })
    }

    fn intervals(&self) -> [(i64, i64); 2] {
        [(self.start, self.split), (self.split, self.end)]
    }

    fn family(&self) -> Vec<stats::Comparison> {
        self.intervals()
            .into_iter()
            .flat_map(|(start_ns, end_ns)| {
                [stats::Metric::Pearson, stats::Metric::Spearman].map(|metric| stats::Comparison {
                    start_ns,
                    end_ns,
                    horizon_bars: self.horizon,
                    metric,
                })
            })
            .collect()
    }

    fn segments<'a>(
        &self,
        source: &Value,
        observations: &'a [stats::Observation],
        approved_study: &str,
    ) -> Result<[(stats::Plan, &'a [stats::Observation]); 2], Error> {
        let binding = |key: &str| {
            source[key]
                .as_str()
                .ok_or_else(|| error("RESEARCH_STATISTICS_BINDING"))
        };
        let dataset = binding("snapshot")?;
        let feature_result = binding("feature_result")?;
        let target_result = binding("target_result")?;
        let revision = binding("factor_revision")?;
        Ok(self.intervals().map(|(start_ns, end_ns)| {
            let start = observations.partition_point(|row| row.timestamp_ns < start_ns);
            let end = observations.partition_point(|row| row.timestamp_ns < end_ns);
            let plan = stats::Plan {
                dataset: dataset.into(),
                feature_result: feature_result.into(),
                target_result: target_result.into(),
                factor_revision: revision.into(),
                approved_study: approved_study.into(),
                start_ns,
                end_ns,
                bar_ns: self.bar,
                horizon_bars: self.horizon,
                expected_block_length: self.sampling.expected_block_length,
                replicates: self.sampling.replicates,
                confidence_bps: self.sampling.confidence_bps,
                seed: self.sampling.seed,
                family: self.family(),
            };
            (plan, &observations[start..end])
        }))
    }

    /// 从已核对来源的计算序列重建两段输入，核对统计记录，不执行因子或自助抽样。
    pub fn verify_statistics(
        &self,
        source: &Value,
        rows: &[Value],
        statistics: &[Value],
    ) -> Result<(), Error> {
        self.verified_observations(source, rows, statistics)
            .map(drop)
    }

    /// 在原计划、轴和两段统计均核对后构造描述性分析。原发布、标的和来源授权由宿主核实。
    /// 特征保留每段最后一根，只有远期收益排除越过段尾的标签。
    pub fn describe(
        &self,
        source: &Value,
        rows: &[Value],
        statistics: &[Value],
    ) -> Result<Descriptive, Error> {
        let observations = self.verified_observations(source, rows, statistics)?;
        Descriptive::new(self.segments(source, &observations, &fingerprint(&source["study"])?)?)
    }

    fn verified_observations(
        &self,
        source: &Value,
        rows: &[Value],
        statistics: &[Value],
    ) -> Result<Vec<stats::Observation>, Error> {
        let invalid = || error("RESEARCH_COMPLETION_MISMATCH");
        let window = ((self.end - self.start) / self.bar) as usize;
        let warmup = rows.len().checked_sub(window).ok_or_else(invalid)?;
        if source["study"] != self.to_record()
            || source["warmup"] != warmup
            || statistics.len() != 2
        {
            return Err(invalid());
        }
        let cell = |value: &Value| {
            if value.is_null() {
                return Ok(None);
            }
            let text = value
                .as_str()
                .filter(|s| {
                    s.len() <= 40
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-'))
                })
                .ok_or_else(invalid)?;
            let canonical = stats::calculation_value(&text.parse().map_err(|_| invalid())?)?;
            if canonical != text {
                return Err(invalid());
            }
            Ok(Some(canonical))
        };
        let mut observations = Vec::with_capacity(window);
        for (i, row) in rows.iter().enumerate() {
            let timestamp_ns = row["timestamp_ns"].as_i64().ok_or_else(invalid)?;
            let offset = i as i128 - warmup as i128;
            if i128::from(timestamp_ns) != i128::from(self.start) + offset * i128::from(self.bar) {
                return Err(invalid());
            }
            let feature = cell(row.get("feature").ok_or_else(invalid)?)?;
            let target = cell(row.get("target").ok_or_else(invalid)?)?;
            if i >= warmup {
                observations.push(stats::Observation {
                    timestamp_ns,
                    feature,
                    target,
                });
            }
        }
        let segments = self.segments(source, &observations, &fingerprint(&source["study"])?)?;
        for ((plan, sample), record) in segments.into_iter().zip(statistics) {
            plan.verify_segment(sample, record)?;
        }
        Ok(observations)
    }

    pub fn target(&self) -> Result<TargetExpr, Error> {
        TargetExpr::compile(&format!("Lead($close, {}) / $close - 1", self.horizon))
            .map_err(|e| error(&e.to_string()))
    }

    /// 受理前固定比较族。种子不由进程、尝试号或样本结果推导。
    pub fn to_record(&self) -> Value {
        let family = self
            .family()
            .iter()
            .map(|m| {
                json!({
                    "start_ns":m.start_ns, "end_ns":m.end_ns, "horizon_bars":m.horizon_bars,
                    "metric":match m.metric {
                        stats::Metric::Pearson=>"PEARSON",stats::Metric::Spearman=>"SPEARMAN"
                    }
                })
            })
            .collect::<Vec<_>>();
        let sampling = self.sampling;
        let seed = sampling
            .seed
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        json!({
            "schema_version":2, "policy":"NO_PROTECTED_ACCESS_V1",
            "bar_ns":self.bar,"horizon_bars":self.horizon,
            "samples":[
                {"role":"DEVELOPMENT","start_ns":self.start,"end_ns":self.split},
                {"role":"OUT_OF_SAMPLE","start_ns":self.split,"end_ns":self.end},
            ],
            "method":stats::METHOD, "numeric_policy":stats::NUMERIC_POLICY,
            "random_stream":stats::RANDOM_STREAM,"seed":seed,"family":family,
            "replicates":sampling.replicates,"expected_block_length":sampling.expected_block_length,
            "confidence_bps":sampling.confidence_bps,
        })
    }
}

pub struct Completion {
    members: Value,
    samples: [stats::Report; 2],
}
impl Completion {
    pub fn samples(&self) -> &[stats::Report; 2] {
        &self.samples
    }
    pub fn members(&self) -> Value {
        self.members.clone()
    }
    pub fn into_members(self) -> Value {
        self.members
    }
    pub fn verify_members(&self, received: &Value) -> Result<(), Error> {
        if received != &self.members {
            return Err(error("RESEARCH_COMPLETION_MISMATCH"));
        }
        Ok(())
    }
}

fn fingerprint(value: &Value) -> Result<String, Error> {
    Ok(digest(
        &serde_json::to_vec(value).map_err(|_| error("RESEARCH_MEMBER_ENCODING"))?,
    ))
}

impl crate::OnlyAlphaRuntime {
    /// 按同一个冻结向量面板产生四项内存内容，调用方负责验证上游授权和工件。
    pub fn run_time_series(
        &self,
        panel: &ResearchPanel,
        factor: &FactorExpr,
        revision: &str,
        study: &Study,
    ) -> Result<Completion, Error> {
        if panel.instrument_count() != 1
            || panel.membership_digest().is_some()
            || factor.has_cross_section()
            || panel.warmup() != factor.minimum_observations().saturating_sub(1)
            || panel.periods().checked_sub(panel.warmup())
                != Some(((study.end - study.start) / study.bar) as usize)
            || panel.timestamps().iter().enumerate().any(|(row, t)| {
                let offset = row as i128 - panel.warmup() as i128;
                i128::try_from(t.unix_nanos()).ok()
                    != Some(study.start as i128 + offset * study.bar as i128)
            })
        {
            return Err(error("RESEARCH_TIME_SERIES_AXIS"));
        }
        let label = study.target()?;
        let plan = ResearchPlan::new(
            vec![("value".into(), factor.clone())],
            vec![("target".into(), label.clone())],
            2,
        )?;
        let values = self.run_research(panel, &plan)?;
        let [feature] = values.factors() else {
            return Err(error("RESEARCH_TIME_SERIES_FEATURE"));
        };
        let [target] = values.targets() else {
            return Err(error("RESEARCH_TIME_SERIES_TARGET"));
        };
        let [features] = feature.values.as_slice() else {
            return Err(error("RESEARCH_TIME_SERIES_FEATURE"));
        };
        let [targets] = target.values.as_slice() else {
            return Err(error("RESEARCH_TIME_SERIES_TARGET"));
        };
        if features.len() != panel.periods() || targets.len() != panel.periods() {
            return Err(error("RESEARCH_TIME_SERIES_AXIS"));
        }
        let observations = panel
            .timestamps()
            .iter()
            .zip(features)
            .zip(targets)
            .map(|((at, x), y)| {
                Ok(stats::Observation {
                    timestamp_ns: i64::try_from(at.unix_nanos())
                        .map_err(|_| error("RESEARCH_TIME_SERIES_AXIS"))?,
                    feature: x.as_ref().map(stats::calculation_value).transpose()?,
                    target: y.as_ref().map(stats::calculation_value).transpose()?,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let calculation = observations
            .iter()
            .map(|row| {
                json!({
                    "timestamp_ns":row.timestamp_ns,"feature":row.feature,"target":row.target
                })
            })
            .collect::<Vec<_>>();
        let series_id = |role: &str, expr: &str| {
            let column = observations
                .iter()
                .map(|r| {
                    let cell = if role == "feature" {
                        &r.feature
                    } else {
                        &r.target
                    };
                    json!([r.timestamp_ns, cell])
                })
                .collect::<Vec<_>>();
            fingerprint(&json!([
                "TIME_SERIES_CALCULATION_V1",
                panel.snapshot(),
                role,
                expr,
                column
            ]))
        };
        let feature_result = series_id("feature", factor.fingerprint())?;
        let target_result = series_id("target", label.fingerprint())?;
        let source = json!({
            "snapshot":panel.snapshot(),"panel":panel.content_digest(),"warmup":panel.warmup(),
            "instrument":panel.instrument_ids()[0].to_string(),
            "factor_revision":revision,"feature_expression":factor.fingerprint(),
            "target_expression":label.fingerprint(),"feature_result":feature_result,
            "target_result":target_result,"study":study.to_record(),
        });
        let approved_study = fingerprint(&source["study"])?;
        let [(dev, first), (oos, last)] =
            study.segments(&source, &observations, &approved_study)?;
        let samples = [stats::evaluate(&dev, first)?, stats::evaluate(&oos, last)?];
        let statistics = json!([samples[0].to_record(), samples[1].to_record()]);
        let calculation = Value::Array(calculation);
        let members = json!({
            "RESEARCH_REPORT":{
                "contract":"TIME_SERIES_FACTOR_RESEARCH_REPORT_V1","study":approved_study,
                "calculation":fingerprint(&calculation)?,"statistics":fingerprint(&statistics)?,
            },
            "CAUSAL_EVIDENCE":source,
            "CALCULATION_VALUES":calculation,"STATISTICS":statistics,
        });
        Ok(Completion { members, samples })
    }
}
