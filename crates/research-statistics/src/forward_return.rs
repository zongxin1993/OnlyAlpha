use super::{
    Cell, Error, EvaluationAxis, SeriesBinding, SeriesRef, error, input,
    panel_binding::{panel_axis_digest, panel_content_digest},
};
use onlyalpha_calculation::factor_expr::TargetExpr;
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardReturnDefinition {
    target: String,
    entry_field: String,
    exit_field: String,
    entry_offset: usize,
    exit_offset: usize,
    fingerprint: String,
}

impl ForwardReturnDefinition {
    /// 定义同一标的退出价除以入场价再减 1 的简单收益。
    /// v1 允许规范 `OnlyBar` 的 open、high、low、close 价格字段。
    pub fn new(
        target: String,
        entry_field: String,
        exit_field: String,
        entry_offset: usize,
        exit_offset: usize,
    ) -> Result<Self, Error> {
        if !input::valid_name(&target)
            || !is_price_field(&entry_field)
            || !is_price_field(&exit_field)
            || exit_offset <= entry_offset
            || exit_offset > MAX_CELLS
        {
            return Err(error("RESEARCH_RETURN_DEFINITION"));
        }
        let mut definition = Self {
            target,
            entry_field,
            exit_field,
            entry_offset,
            exit_offset,
            fingerprint: String::new(),
        };
        definition.fingerprint = definition.expression()?.fingerprint().to_owned();
        Ok(definition)
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn entry_field(&self) -> &str {
        &self.entry_field
    }

    pub fn exit_field(&self) -> &str {
        &self.exit_field
    }

    pub fn entry_offset(&self) -> usize {
        self.entry_offset
    }

    pub fn exit_offset(&self) -> usize {
        self.exit_offset
    }

    pub fn holding_periods(&self) -> usize {
        self.exit_offset - self.entry_offset
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn expression(&self) -> Result<TargetExpr, Error> {
        let field_at = |field: &str, offset| {
            if offset == 0 {
                format!("${field}")
            } else {
                format!("Lead(${field}, {offset})")
            }
        };
        let source = format!(
            "{} / {} - 1",
            field_at(&self.exit_field, self.exit_offset),
            field_at(&self.entry_field, self.entry_offset)
        );
        TargetExpr::compile(&source).map_err(|cause| error(&cause.to_string()))
    }

    /// 从与轴身份一致的原始冻结面板生成收益与证明。
    pub fn evaluate(
        &self,
        axis: EvaluationAxis<'_>,
        prices: &[BTreeMap<String, Vec<Cell>>],
    ) -> Result<(Vec<Vec<Cell>>, ForwardReturnEvidence), Error> {
        self.evaluate_with_membership(axis, prices, None)
    }

    /// 从包含或不包含证券池成员绑定的实际冻结面板生成收益与证明。
    pub fn evaluate_with_membership(
        &self,
        axis: EvaluationAxis<'_>,
        prices: &[BTreeMap<String, Vec<Cell>>],
        membership_digest: Option<&str>,
    ) -> Result<(Vec<Vec<Cell>>, ForwardReturnEvidence), Error> {
        self.evaluate_bound(&ForwardReturnPanel::new(axis, prices, membership_digest)?)
    }

    /// 计算一个已核对内容的面板上的收益。多个期限可共用同一冻结面板。
    pub fn evaluate_bound(
        &self,
        panel: &ForwardReturnPanel<'_>,
    ) -> Result<(Vec<Vec<Cell>>, ForwardReturnEvidence), Error> {
        let axis = panel.axis;
        let prices = panel.prices;
        if prices.first().is_none_or(|columns| {
            !columns.contains_key(&self.entry_field) || !columns.contains_key(&self.exit_field)
        }) {
            return Err(error("RESEARCH_RETURN_PRICE_AXIS"));
        }
        let expression = self.expression()?;
        let cells = axis.instruments.len().saturating_mul(axis.timestamps.len());
        if cells > MAX_CELLS
            || cells.saturating_mul(expression.resource_budget().work_per_row) > MAX_WINDOW_WORK
        {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        let values = expression
            .evaluate_panel(prices)
            .map_err(|cause| error(&cause.to_string()))?;
        let binding = input::bind(
            axis,
            std::iter::once(SeriesRef {
                axis,
                name: &self.target,
                fingerprint: self.fingerprint(),
                values: &values,
            }),
        )?
        .pop()
        .expect("已绑定唯一收益目标");
        let evidence = ForwardReturnEvidence {
            snapshot: axis.snapshot.to_owned(),
            panel_digest: axis.content_digest.to_owned(),
            axis_digest: panel.axis_digest.clone(),
            definition: self.clone(),
            binding,
        };
        Ok((values, evidence))
    }
}

fn is_price_field(field: &str) -> bool {
    matches!(field, "open" | "high" | "low" | "close")
}

/// 已重新核对内容身份的冻结面板。借用期间可供多个远期收益定义共同求值。
pub struct ForwardReturnPanel<'a> {
    axis: EvaluationAxis<'a>,
    prices: &'a [BTreeMap<String, Vec<Cell>>],
    axis_digest: String,
}

impl<'a> ForwardReturnPanel<'a> {
    pub fn new(
        axis: EvaluationAxis<'a>,
        prices: &'a [BTreeMap<String, Vec<Cell>>],
        membership_digest: Option<&str>,
    ) -> Result<Self, Error> {
        axis.validate()?;
        let actual = panel_content_digest(
            axis.instruments,
            axis.timestamps,
            prices,
            axis.warmup,
            membership_digest,
        )?;
        if actual != axis.content_digest {
            return Err(error("RESEARCH_RETURN_PANEL_BINDING"));
        }
        Ok(Self {
            axis,
            prices,
            axis_digest: panel_axis_digest(axis),
        })
    }
}

/// 由规范收益表达式实算后产生，绑定到实际结果列。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardReturnEvidence {
    snapshot: String,
    panel_digest: String,
    axis_digest: String,
    definition: ForwardReturnDefinition,
    binding: SeriesBinding,
}

impl ForwardReturnEvidence {
    pub fn binding(&self) -> &SeriesBinding {
        &self.binding
    }

    pub(super) fn matches(
        &self,
        axis: EvaluationAxis<'_>,
        definition: &ForwardReturnDefinition,
        binding: &SeriesBinding,
    ) -> bool {
        self.snapshot == axis.snapshot
            && self.panel_digest == axis.content_digest
            && self.axis_digest == panel_axis_digest(axis)
            && &self.definition == definition
            && &self.binding == binding
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OnlyTimestamp;

    #[test]
    fn forward_evidence_rejects_foreign_panel_contents_and_replayed_axes() {
        let instruments = ["A.TEST".parse().unwrap()];
        let timestamps = [1, 2].map(|n| OnlyTimestamp::from_unix_nanos(n.into()));
        let prices = [BTreeMap::from([(
            "close".into(),
            vec![Some(100.into()), Some(110.into())],
        )])];
        let digest = panel_content_digest(&instruments, &timestamps, &prices, 0, None).unwrap();
        let snapshot = "b".repeat(64);
        let axis = EvaluationAxis {
            snapshot: &snapshot,
            content_digest: &digest,
            instruments: &instruments,
            timestamps: &timestamps,
            warmup: 0,
        };
        let definition =
            ForwardReturnDefinition::new("next".into(), "close".into(), "close".into(), 0, 1)
                .unwrap();
        let (values, evidence) = definition.evaluate(axis, &prices).unwrap();
        assert_eq!(values[0][0], Some("0.1".parse().unwrap()));
        assert!(evidence.matches(axis, &definition, evidence.binding()));

        let different = [BTreeMap::from([(
            "close".into(),
            vec![Some(100.into()), Some(120.into())],
        )])];
        assert_eq!(
            definition.evaluate(axis, &different).unwrap_err().0,
            "RESEARCH_RETURN_PANEL_BINDING"
        );

        let other_timestamps = [1, 3].map(|n| OnlyTimestamp::from_unix_nanos(n.into()));
        let other_instruments = ["B.TEST".parse().unwrap()];
        for alternative_axis in [
            EvaluationAxis {
                timestamps: &other_timestamps,
                ..axis
            },
            EvaluationAxis {
                instruments: &other_instruments,
                ..axis
            },
            EvaluationAxis { warmup: 1, ..axis },
        ] {
            assert_eq!(
                definition
                    .evaluate(alternative_axis, &prices)
                    .unwrap_err()
                    .0,
                "RESEARCH_RETURN_PANEL_BINDING"
            );
            assert!(!evidence.matches(alternative_axis, &definition, evidence.binding()));
        }
        assert_eq!(
            ForwardReturnDefinition::new(
                "volume_change".into(),
                "volume".into(),
                "volume".into(),
                0,
                1
            )
            .unwrap_err()
            .0,
            "RESEARCH_RETURN_DEFINITION"
        );
    }
}
