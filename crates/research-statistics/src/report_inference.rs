use super::{
    Cell, Error, EvaluationAxis, FactorReport, FoldConfirmation, FoldSampleStatus,
    InferenceEvidence, OnlyTimestamp, ResearchHypothesis, ResearchMeasure, ReturnDiagnosticsRow,
    SeriesBinding, TestWindow, TimeSlice, error,
    family::{HypothesisInputs, HypothesisOverlapSource},
    grid::{ExpectedGrid, GridBinding},
    inference::{InferenceOverlap, infer_mean},
    input::column_digest,
};

struct Samples<'a> {
    values: Vec<(&'a OnlyTimestamp, Cell)>,
    confirmation: Option<FoldConfirmation>,
}

impl FactorReport {
    /// 全样本以冻结网格为范围。有预热时从首个有效面板时点起算。
    /// 未配置网格时，以预热后实际面板首末时点的半开区间描述范围。
    pub fn hypothesis_sample_window(&self, window: TestWindow) -> Result<TimeSlice, Error> {
        if let TestWindow::EvaluationFold(index) = window {
            return self
                .research
                .walk_forward
                .as_ref()
                .and_then(|report| report.folds.get(index))
                .map(|fold| fold.fold.evaluation)
                .ok_or_else(|| error("RESEARCH_HYPOTHESIS_FOLD"));
        }
        let first = i64::try_from(self.timestamps[self.warmup].unix_nanos())
            .map_err(|_| error("RESEARCH_HYPOTHESIS_BINDING"))?;
        if let Some(grid) = &self.research.grid {
            let mut interval = *grid.interval();
            if self.warmup > 0 {
                interval.start_ns = first;
            }
            return Ok(interval);
        }
        let last = self
            .timestamps
            .last()
            .ok_or_else(|| error("RESEARCH_HYPOTHESIS_BINDING"))?;
        let last =
            i64::try_from(last.unix_nanos()).map_err(|_| error("RESEARCH_HYPOTHESIS_BINDING"))?;
        Ok(TimeSlice {
            start_ns: first,
            end_ns: i128::from(last) + 1,
        })
    }

    /// 对报告内的指定逐期统计作一次带来源绑定的边际推断。
    pub fn infer(&self, hypothesis: &ResearchHypothesis) -> Result<InferenceEvidence, Error> {
        hypothesis.validate()?;
        let sample_window = self.hypothesis_sample_window(hypothesis.window)?;
        if hypothesis.sample_window != sample_window
            || hypothesis.snapshot != self.snapshot
            || hypothesis.panel_digest != self.content_digest
            || hypothesis.selection_digest != self.observation_selection_digest
            || hypothesis.minimum_cross_section != self.minimum_observations
            || hypothesis.statistics_plan_digest != self.research.statistics_plan_digest
        {
            return Err(error("RESEARCH_HYPOTHESIS_BINDING"));
        }
        let factor = series_index(&self.factors, &hypothesis.factor_fingerprint)?;
        let target = series_index(&self.targets, &hypothesis.target_fingerprint)?;
        let baseline = hypothesis
            .measure
            .baseline_fingerprint()
            .map(|fingerprint| series_index(&self.factors, fingerprint))
            .transpose()?;
        let inputs = HypothesisInputs {
            factor_values_digest: self.factors[factor].values_digest.clone(),
            target_values_digest: self.targets[target].values_digest.clone(),
            baseline_values_digest: baseline
                .map(|baseline| self.factors[baseline].values_digest.clone()),
        };
        if inputs != hypothesis.inputs {
            return Err(error("RESEARCH_HYPOTHESIS_BINDING"));
        }
        let quantiles = match hypothesis.measure {
            ResearchMeasure::QuantileReturn { count, .. }
            | ResearchMeasure::LongShortSpread { count } => Some(count),
            _ => None,
        };
        if let Some(count) = quantiles {
            let rows = self.return_rows(factor, target)?;
            if rows.first().is_none_or(|row| row.quantiles.len() != count) {
                return Err(error("RESEARCH_HYPOTHESIS_MEASURE"));
            }
        }
        let definition = self
            .research
            .forward_returns
            .iter()
            .find(|item| item.target() == self.targets[target].name);
        let grid = self
            .research
            .grid
            .as_ref()
            .map(|grid| {
                grid.bind(EvaluationAxis {
                    snapshot: &self.snapshot,
                    content_digest: &self.content_digest,
                    instruments: &self.instruments,
                    timestamps: &self.timestamps,
                    warmup: self.warmup,
                })
            })
            .transpose()?;
        let overlap_source = match (
            definition.map(|definition| definition.holding_periods()),
            hypothesis.declared_overlap_periods,
        ) {
            (Some(periods), declaration) => {
                if declaration.is_some_and(|value| value != periods) {
                    return Err(error("RESEARCH_HYPOTHESIS_OVERLAP"));
                }
                HypothesisOverlapSource::VerifiedForwardReturn {
                    periods,
                    declaration,
                }
            }
            (None, Some(periods)) => HypothesisOverlapSource::Declared { periods },
            (None, None) => HypothesisOverlapSource::Unknown,
        };
        let samples = match hypothesis.window {
            TestWindow::FullSample => {
                let mask = definition.and_then(|item| {
                    grid.as_ref()
                        .map(|grid| grid.horizon_rows(item.entry_offset(), item.exit_offset()))
                });
                self.full_samples(factor, target, &hypothesis.measure, mask.as_deref())?
            }
            TestWindow::EvaluationFold(index) => {
                self.fold_samples(factor, target, baseline, &hypothesis.measure, index)?
            }
        };
        let grid_covers = self.research.grid.as_ref().is_some_and(|grid| {
            grid.interval().start_ns <= sample_window.start_ns
                && grid.interval().end_ns >= sample_window.end_ns
        });
        let values = if grid_covers {
            grid.as_ref()
                .map(|grid: &GridBinding<'_>| {
                    grid.align(
                        Some(&sample_window),
                        samples.values.iter().map(|(time, value)| (*time, value)),
                    )
                })
                .transpose()?
        } else {
            None
        };
        let grid_digest = self
            .research
            .grid
            .as_ref()
            .filter(|_| grid_covers)
            .map(ExpectedGrid::digest)
            .map(str::to_owned);
        let aligned_series_digest = values.as_deref().map(column_digest).transpose()?;
        let input_digest = hypothesis.input_digest(
            &inputs,
            grid_digest.as_deref(),
            aligned_series_digest.as_deref(),
            overlap_source,
        );
        let overlap = overlap_source
            .periods()
            .map_or(InferenceOverlap::Unknown, |periods| {
                InferenceOverlap::Known { periods }
            });
        let result = infer_mean(values.as_deref(), overlap, &hypothesis.inference)?;
        Ok(InferenceEvidence {
            hypothesis: hypothesis.clone(),
            family_digest: self.research.family_digest.clone(),
            inputs,
            grid_digest,
            aligned_series_digest,
            overlap_source,
            input_digest,
            result,
            confirmation: samples.confirmation,
        })
    }

    fn full_samples(
        &self,
        factor: usize,
        target: usize,
        measure: &ResearchMeasure,
        horizon: Option<&[bool]>,
    ) -> Result<Samples<'_>, Error> {
        let dates = &self.timestamps[self.warmup..];
        let values = match measure {
            ResearchMeasure::PearsonIc | ResearchMeasure::RankIc => {
                let comparison = self
                    .comparisons
                    .get(factor * self.targets.len() + target)
                    .ok_or_else(|| error("RESEARCH_HYPOTHESIS_MEASURE"))?;
                dates
                    .iter()
                    .zip(&comparison.rows)
                    .enumerate()
                    .map(|(row, (time, value))| {
                        let metric = if *measure == ResearchMeasure::PearsonIc {
                            &value.ic
                        } else {
                            &value.rank_ic
                        };
                        let available = horizon.is_none_or(|mask| mask[self.warmup + row]);
                        (time, available.then(|| metric.clone()).flatten())
                    })
                    .collect()
            }
            ResearchMeasure::IncrementalIc { .. } | ResearchMeasure::IncrementalRankIc { .. } => {
                return Err(error("RESEARCH_HYPOTHESIS_MEASURE"));
            }
            _ => dates
                .iter()
                .zip(self.return_rows(factor, target)?)
                .map(|(time, row)| return_value(row, measure).map(|value| (time, value)))
                .collect::<Result<_, _>>()?,
        };
        Ok(Samples {
            values,
            confirmation: None,
        })
    }

    fn fold_samples(
        &self,
        factor: usize,
        target: usize,
        baseline: Option<usize>,
        measure: &ResearchMeasure,
        index: usize,
    ) -> Result<Samples<'_>, Error> {
        let fold = self
            .research
            .walk_forward
            .as_ref()
            .and_then(|report| report.folds.get(index))
            .ok_or_else(|| error("RESEARCH_HYPOTHESIS_FOLD"))?;
        let (values, status) = match measure {
            ResearchMeasure::IncrementalIc { .. } | ResearchMeasure::IncrementalRankIc { .. } => {
                let baseline = baseline.ok_or_else(|| error("RESEARCH_HYPOTHESIS_MEASURE"))?;
                let result = fold
                    .increments
                    .iter()
                    .find(|result| {
                        result.baseline_index == baseline
                            && result.enhanced_index == factor
                            && result.target_index == target
                    })
                    .ok_or_else(|| error("RESEARCH_HYPOTHESIS_MEASURE"))?;
                let values = result
                    .rows
                    .iter()
                    .map(|row| {
                        let value = match measure {
                            ResearchMeasure::IncrementalIc { .. } => &row.delta_ic,
                            _ => &row.delta_rank_ic,
                        };
                        (&row.timestamp, value.clone())
                    })
                    .collect();
                (values, result.confirmation)
            }
            _ => {
                let result = fold
                    .comparisons
                    .iter()
                    .find(|result| result.factor_index == factor && result.target_index == target)
                    .ok_or_else(|| error("RESEARCH_HYPOTHESIS_MEASURE"))?;
                let values = match measure {
                    ResearchMeasure::PearsonIc | ResearchMeasure::RankIc => result
                        .evaluation
                        .rows
                        .iter()
                        .map(|row| {
                            let value = row.statistic.as_ref().and_then(|statistic| {
                                if *measure == ResearchMeasure::PearsonIc {
                                    statistic.ic.clone()
                                } else {
                                    statistic.rank_ic.clone()
                                }
                            });
                            (&row.timestamp, value)
                        })
                        .collect(),
                    _ => {
                        let returns = self.return_rows(factor, target)?;
                        result
                            .evaluation
                            .rows
                            .iter()
                            .map(|row| {
                                if row.eligibility != FoldSampleStatus::Included {
                                    return Ok((&row.timestamp, None));
                                }
                                let index = self
                                    .timestamps
                                    .binary_search(&row.timestamp)
                                    .map_err(|_| error("RESEARCH_HYPOTHESIS_BINDING"))?
                                    - self.warmup;
                                return_value(&returns[index], measure)
                                    .map(|value| (&row.timestamp, value))
                            })
                            .collect::<Result<_, _>>()?
                    }
                };
                (values, result.confirmation)
            }
        };
        Ok(Samples {
            values,
            confirmation: Some(status),
        })
    }

    fn return_rows(&self, factor: usize, target: usize) -> Result<&[ReturnDiagnosticsRow], Error> {
        self.research
            .returns
            .iter()
            .find(|report| report.factor_index == factor && report.target_index == target)
            .map(|report| report.metrics.rows.as_slice())
            .ok_or_else(|| error("RESEARCH_HYPOTHESIS_MEASURE"))
    }
}

fn series_index(bindings: &[SeriesBinding], fingerprint: &str) -> Result<usize, Error> {
    let mut found = bindings
        .iter()
        .enumerate()
        .filter(|(_, binding)| binding.fingerprint == fingerprint);
    let index = found
        .next()
        .ok_or_else(|| error("RESEARCH_HYPOTHESIS_BINDING"))?
        .0;
    if found.next().is_some() {
        return Err(error("RESEARCH_HYPOTHESIS_BINDING"));
    }
    Ok(index)
}

fn return_value(row: &ReturnDiagnosticsRow, measure: &ResearchMeasure) -> Result<Cell, Error> {
    let value = match measure {
        ResearchMeasure::QuantileReturn { quantile, .. } => {
            &row.quantiles
                .get(quantile - 1)
                .ok_or_else(|| error("RESEARCH_HYPOTHESIS_MEASURE"))?
                .mean_return
                .value
        }
        ResearchMeasure::LongShortSpread { .. } => &row.spread.value,
        ResearchMeasure::FactorWeightedReturn => &row.weighted.portfolio_return.value,
        _ => return Err(error("RESEARCH_HYPOTHESIS_MEASURE")),
    };
    Ok(value.clone())
}
