//! 单标的条件组。只读已闭合的当前和前一根柱，不执行用户代码。
use crate::callback::{
    InstrumentContext, StrategyError, StrategyFactors, StrategyParameter, StrategyResult,
    canonical_decimal,
};
use crate::weighted::{self, LongAction};
use onlyalpha_domain::{numeric::OnlyDecimal, trading::OnlyPositionSide};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const INVALID: StrategyError = StrategyError::InvalidDefinition("invalid entry or exit conditions");

#[derive(Clone, Debug, PartialEq, Eq)]
enum Operand {
    Factor(String),
    Previous(String),
    Decimal(OnlyDecimal),
}
impl Operand {
    fn parse(v: &Value) -> StrategyResult<Self> {
        if let Some(s) = v["decimal"].as_str() {
            let d = s.parse().map_err(|_| INVALID)?;
            if canonical_decimal(&d).as_deref() != Some(s) {
                return Err(INVALID);
            }
            return Ok(Self::Decimal(d));
        }
        if let Some(s) = v["factor"].as_str().filter(|s| weighted::valid_alias(s)) {
            return Ok(Self::Factor(s.into()));
        }
        v["previous"]
            .as_str()
            .filter(|s| weighted::valid_alias(s))
            .map(|s| Self::Previous(s.into()))
            .ok_or(INVALID)
    }
    fn alias(&self) -> Option<&str> {
        match self {
            Self::Factor(s) | Self::Previous(s) => Some(s),
            Self::Decimal(_) => None,
        }
    }
    fn record(&self) -> Value {
        match self {
            Self::Factor(s) => json!({"factor":s}),
            Self::Previous(s) => json!({"previous":s}),
            Self::Decimal(v) => json!({"decimal":canonical_decimal(v)}),
        }
    }
    fn read<'a>(
        &'a self,
        now: Option<&'a StrategyFactors>,
        prev: Option<&'a StrategyFactors>,
    ) -> StrategyResult<Option<&'a OnlyDecimal>> {
        match self {
            Self::Factor(s) => now.map_or(Ok(None), |n| n.get(s)),
            Self::Previous(s) => prev.map_or(Ok(None), |n| n.get(s)),
            Self::Decimal(d) => Ok(Some(d)),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Gt,
    Ge,
    Lt,
    Le,
    Above,
    Below,
}
impl Op {
    fn name(self) -> &'static str {
        match self {
            Self::Gt => "GT",
            Self::Ge => "GE",
            Self::Lt => "LT",
            Self::Le => "LE",
            Self::Above => "CROSS_ABOVE",
            Self::Below => "CROSS_BELOW",
        }
    }
    fn cross(self) -> bool {
        matches!(self, Self::Above | Self::Below)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Clause {
    left: Operand,
    op: Op,
    right: Operand,
}
impl Clause {
    fn parse(v: &Value) -> StrategyResult<Self> {
        let op = [Op::Gt, Op::Ge, Op::Lt, Op::Le, Op::Above, Op::Below]
            .into_iter()
            .find(|o| Some(o.name()) == v["op"].as_str())
            .ok_or(INVALID)?;
        let left = Operand::parse(&v["left"])?;
        let right = Operand::parse(&v["right"])?;
        if left.alias().is_none() && right.alias().is_none()
            || op.cross()
                && matches!(
                    (&left, &right),
                    (Operand::Previous(_), _) | (_, Operand::Previous(_))
                )
        {
            return Err(INVALID);
        }
        Ok(Self { left, op, right })
    }
    fn record(&self) -> Value {
        json!({"left":self.left.record(),"op":self.op.name(),"right":self.right.record()})
    }
    fn check(
        &self,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
        trace: Option<&mut Vec<Value>>,
    ) -> StrategyResult<Option<bool>> {
        let l = self.left.read(Some(now), prev)?;
        let r = self.right.read(Some(now), prev)?;
        let (pl, pr) = if self.op.cross() {
            (self.left.read(prev, None)?, self.right.read(prev, None)?)
        } else {
            (None, None)
        };
        let matched = l.zip(r).and_then(|(l, r)| {
            Some(match self.op {
                Op::Gt => l > r,
                Op::Ge => l >= r,
                Op::Lt => l < r,
                Op::Le => l <= r,
                Op::Above => pl? <= pr? && l > r,
                Op::Below => pl? >= pr? && l < r,
            })
        });
        if let Some(trace) = trace {
            trace.push(json!({"clause":self.record(),"left_value":l.and_then(canonical_decimal),"right_value":r.and_then(canonical_decimal),
                "previous_left":pl.and_then(canonical_decimal),"previous_right":pr.and_then(canonical_decimal),"matched":matched}));
        }
        Ok(matched)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Group {
    all: bool,
    items: Vec<Clause>,
}
impl Group {
    fn parse(v: &Value) -> StrategyResult<Self> {
        let all = match v["mode"].as_str() {
            Some("ALL") => true,
            Some("ANY") => false,
            _ => return Err(INVALID),
        };
        let items = v["items"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or(INVALID)?
            .iter()
            .map(Clause::parse)
            .collect::<StrategyResult<_>>()?;
        Ok(Self { all, items })
    }
    fn mode(&self) -> &'static str {
        if self.all { "ALL" } else { "ANY" }
    }
    fn record(&self) -> Value {
        json!({"mode":self.mode(),"items":self.items.iter().map(Clause::record).collect::<Vec<_>>()})
    }
    fn check(
        &self,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
        mut trace: Option<&mut Vec<Value>>,
    ) -> StrategyResult<Option<bool>> {
        let mut matched = Some(self.all);
        for item in &self.items {
            let hit = item.check(now, prev, trace.as_deref_mut())?;
            matched = matched
                .zip(hit)
                .map(|(a, b)| if self.all { a && b } else { a || b });
        }
        Ok(matched)
    }
    fn explain(
        &self,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
    ) -> StrategyResult<Value> {
        let mut items = Vec::new();
        let matched = self.check(now, prev, Some(&mut items))?;
        Ok(json!({"mode":self.mode(),"matched":matched,"items":items}))
    }
}
/// 冻结的开仓、平仓条件。别名集合必须与冻结因子完全相同。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conditions {
    entry: Group,
    exit: Group,
}
impl Conditions {
    pub fn from_record(v: &Value) -> StrategyResult<Self> {
        let rules = Self {
            entry: Group::parse(&v["entry"])?,
            exit: Group::parse(&v["exit"])?,
        };
        if rules.aliases().len() > 8 || rules.to_record() != *v {
            return Err(INVALID);
        }
        Ok(rules)
    }
    pub fn to_record(&self) -> Value {
        json!({"entry":self.entry.record(),"exit":self.exit.record()})
    }
    fn items(&self) -> impl Iterator<Item = &Clause> {
        self.entry.items.iter().chain(&self.exit.items)
    }
    pub fn aliases(&self) -> Vec<&str> {
        self.items()
            .flat_map(|c| [c.left.alias(), c.right.alias()])
            .flatten()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    /// 仅需读取该别名前值的条件才增加一根预热。
    pub fn previous_for(&self, alias: &str) -> bool {
        self.items().any(|c| {
            [&c.left, &c.right].iter().any(|o| {
                o.alias() == Some(alias) && (c.op.cross() || matches!(o, Operand::Previous(_)))
            })
        })
    }
    pub fn needs_previous(&self) -> bool {
        self.items().any(|c| {
            c.op.cross()
                || matches!(c.left, Operand::Previous(_))
                || matches!(c.right, Operand::Previous(_))
        })
    }
    /// 任一组有缺值时不开仓。平仓只依赖退出组。
    pub fn triggers(
        &self,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
    ) -> StrategyResult<(bool, bool)> {
        let entry = self.entry.check(now, prev, None)?;
        let exit = self.exit.check(now, prev, None)?;
        Ok((entry == Some(true) && exit.is_some(), exit == Some(true)))
    }
    pub fn explain(
        &self,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
    ) -> StrategyResult<Value> {
        Ok(json!({"entry":self.entry.explain(now,prev)?,"exit":self.exit.explain(now,prev)?}))
    }
}
pub fn plan(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<&Conditions> {
    match params.get("conditions") {
        Some(StrategyParameter::Conditions(c)) => Ok(c),
        _ => Err(INVALID),
    }
}
pub fn action(ctx: &InstrumentContext<'_>) -> StrategyResult<LongAction> {
    let (enter, exit) = plan(ctx.params)?.triggers(ctx.factors, ctx.previous_factors)?;
    let holding = ctx
        .position
        .is_some_and(|p| p.side() == OnlyPositionSide::Long);
    weighted::long_when(
        ctx,
        !holding && ctx.open_orders.is_empty() && enter,
        (holding || !ctx.open_orders.is_empty()) && exit,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::callback::{MissingFactor, StrategyFactor};
    fn factors(a: Option<i64>, b: Option<i64>) -> StrategyFactors {
        StrategyFactors::new(
            [("a", a), ("b", b)]
                .map(|(k, v)| {
                    (
                        k.into(),
                        v.map_or(
                            StrategyFactor::Missing(MissingFactor::MissingObservation),
                            |n| StrategyFactor::Value(n.to_string().parse().unwrap()),
                        ),
                    )
                })
                .into(),
        )
    }
    fn clause(op: &str, right: Value) -> Value {
        json!({"left":{"factor":"a"},"op":op,"right":right})
    }
    fn rule(op: &str) -> Value {
        json!({"entry":{"mode":"ALL","items":[clause(op,json!({"factor":"b"}))]},
        "exit":{"mode":"ANY","items":[clause("GT",json!({"decimal":"0"})),clause("LT",json!({"decimal":"-5"}))]}})
    }
    #[test]
    fn strict_and_inclusive_comparisons_and_missing_group_inputs() {
        let a = factors(Some(3), Some(3));
        for op in ["GT", "GE", "LT", "LE"] {
            let r = Conditions::from_record(&rule(op)).unwrap();
            assert_eq!(
                r.triggers(&a, None).unwrap(),
                (matches!(op, "GE" | "LE"), true)
            );
            assert_eq!(
                r.triggers(&factors(Some(3), None), None).unwrap(),
                (false, true)
            );
        }
        let mut v = rule("GT");
        v["entry"]["items"]
            .as_array_mut()
            .unwrap()
            .push(clause("GT", json!({"decimal":"1"})));
        let r = Conditions::from_record(&v).unwrap();
        assert_eq!(r.triggers(&a, None).unwrap(), (false, true));
        v["entry"]["mode"] = json!("ANY");
        let r = Conditions::from_record(&v).unwrap();
        assert_eq!(r.triggers(&a, None).unwrap(), (true, true));
        let gap = factors(Some(3), None);
        assert_eq!(r.triggers(&gap, None).unwrap(), (false, true));
        assert!(r.explain(&gap, None).unwrap()["entry"]["matched"].is_null());
    }
    #[test]
    fn crosses_use_adjacent_ready_pairs_and_do_not_repeat() {
        let equal = factors(Some(2), Some(2));
        let gap = factors(Some(2), None);
        for (op, b) in [("CROSS_ABOVE", 1), ("CROSS_BELOW", 3)] {
            let current = factors(Some(2), Some(b));
            let rules = Conditions::from_record(&rule(op)).unwrap();
            assert!(rules.previous_for("a") && rules.previous_for("b"));
            assert!(rules.triggers(&current, Some(&equal)).unwrap().0);
            for prior in [None, Some(&gap), Some(&current)] {
                assert!(!rules.triggers(&current, prior).unwrap().0);
            }
            assert!(!rules.triggers(&equal, Some(&current)).unwrap().0);
            let mut v = rule("GT");
            v["entry"]["items"][0]["right"] = json!({"previous":"b"});
            let delayed = Conditions::from_record(&v).unwrap();
            assert!(delayed.previous_for("b") && !delayed.previous_for("a"));
            assert_eq!(delayed.triggers(&equal, Some(&current)).unwrap().0, b == 1);
        }
    }
    #[test]
    fn reject_unbound_operators_forward_offsets_and_extra_fields() {
        let mut bad = rule("CROSS_ABOVE");
        for v in [
            json!({"previous":"a"}),
            json!({"decimal":"1.0"}),
            json!({"factor":"a","decimal":"1"}),
            json!({"future":"b"}),
            json!({"factor":"1a"}),
        ] {
            bad["entry"]["items"][0]["right"] = v;
            assert!(Conditions::from_record(&bad).is_err());
        }
        for v in [
            json!([]),
            json!([clause("EQ", json!({"factor":"a"}))]),
            json!([{"left":{"decimal":"1"},"op":"GE","right":{"decimal":"2"}}]),
        ] {
            bad["entry"]["items"] = v;
            assert!(Conditions::from_record(&bad).is_err());
        }
    }
}
