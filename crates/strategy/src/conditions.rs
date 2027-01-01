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
        spans: &mut Spans,
    ) -> StrategyResult<Option<Span>> {
        let l = self.left.read(Some(now), prev)?;
        let r = self.right.read(Some(now), prev)?;
        let (pl, pr) = if self.op.cross() {
            (self.left.read(prev, None)?, self.right.read(prev, None)?)
        } else {
            (None, None)
        };
        let hit = l.zip(r).and_then(|(l, r)| {
            Some(match self.op {
                Op::Gt => l > r,
                Op::Ge => l >= r,
                Op::Lt => l < r,
                Op::Le => l <= r,
                Op::Above => pl.zip(pr).map(|_| l > r)?,
                Op::Below => pl.zip(pr).map(|_| l < r)?,
            })
        });
        // 缺值也占用本条比较的槽位，避免后续项沿用它的计数。
        let start = match self.op {
            Op::Above => Some(pl.zip(pr).is_some_and(|(l, r)| l <= r)),
            Op::Below => Some(pl.zip(pr).is_some_and(|(l, r)| l >= r)),
            _ => None,
        };
        let bars = spans.next(hit == Some(true), start);
        let matched = hit.map(|_| {
            let mut span = Span::default();
            if start.is_none() {
                span.plain = bars;
            } else if bars > 0 {
                span.crosses.insert(bars);
            }
            span
        });
        if let Some(trace) = trace {
            trace.push(json!({"clause":self.record(),"left_value":l.and_then(canonical_decimal),"right_value":r.and_then(canonical_decimal),
                "previous_left":pl.and_then(canonical_decimal),"previous_right":pr.and_then(canonical_decimal),"matched":matched.as_ref().map(|s|s.longest()!=0)}));
        }
        Ok(matched)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    Clause(Clause),
    Group(Group),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Group {
    all: bool,
    items: Vec<Item>,
    bars: Option<u32>,
    edge: Option<bool>,
    rearm: Option<bool>,
}
impl Group {
    fn parse(v: &Value, outer: bool, entry: bool) -> StrategyResult<Self> {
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
            .map(|item| {
                if outer && item.get("items").is_some() {
                    Self::parse(item, false, false).map(Item::Group)
                } else {
                    Clause::parse(item).map(Item::Clause)
                }
            })
            .collect::<StrategyResult<_>>()?;
        let bars = match v.get("confirm_bars") {
            None => None,
            Some(n) if outer => Some(
                n.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or(INVALID)?,
            ),
            _ => return Err(INVALID),
        };
        Ok(Self {
            all,
            items,
            bars,
            edge: v["on_change"].as_bool().filter(|_| outer),
            rearm: v["rearm_after_close"].as_bool().filter(|_| entry),
        })
    }
    fn mode(&self) -> &'static str {
        if self.all { "ALL" } else { "ANY" }
    }
    fn record(&self) -> Value {
        let mut v = json!({"mode":self.mode(),"items":self.items.iter().map(|i|match i{
            Item::Clause(c)=>c.record(),Item::Group(g)=>g.record()
        }).collect::<Vec<_>>()});
        if let Some(bars) = self.bars {
            v["confirm_bars"] = json!(bars);
        }
        if let Some(edge) = self.edge {
            v["on_change"] = json!(edge);
        }
        if let Some(rearm) = self.rearm {
            v["rearm_after_close"] = json!(rearm);
        }
        v
    }
    fn clauses(&self) -> impl Iterator<Item = &Clause> {
        self.items
            .iter()
            .flat_map(|i| match i {
                Item::Clause(_) => std::slice::from_ref(i),
                Item::Group(g) => g.items.as_slice(),
            })
            .filter_map(|i| match i {
                Item::Clause(c) => Some(c),
                Item::Group(_) => None,
            })
    }
    fn check(
        &self,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
        mut trace: Option<&mut Vec<Value>>,
        spans: &mut Spans,
    ) -> StrategyResult<Option<Span>> {
        let first = spans.index;
        let mut matched = Some(Span {
            plain: if self.all { u32::MAX } else { 0 },
            crosses: BTreeSet::new(),
        });
        for item in &self.items {
            let hit = match item {
                Item::Clause(c) => c.check(now, prev, trace.as_deref_mut(), spans)?,
                Item::Group(group) => {
                    let mut details = Vec::new();
                    let hit =
                        group.check(now, prev, trace.as_ref().map(|_| &mut details), spans)?;
                    if let Some(t) = &mut trace {
                        t.push(
                            json!({"mode":group.mode(),"items":details,"matched":hit.as_ref().map(|s|s.longest()!=0)}),
                        );
                    }
                    hit
                }
            };
            matched = matched.zip(hit).map(|(a, b)| a.combine(b, self.all));
        }
        // 普通比较可以交替满足 ANY，计数不包含仅靠交叉成立的柱。
        let plain = spans.next(matched.as_ref().is_some_and(|s| s.plain > 0), None);
        if matched.as_ref().is_none_or(|s| s.longest() == 0) {
            // 外层的其他分支仍可能成立，未命中的子组须独立中断。
            spans.held[first..spans.index].fill(0);
        }
        Ok(matched.map(|s| Span { plain, ..s }))
    }
}

// 普通比较允许从连续区间内任一柱开始确认。交叉只允许从实际交叉柱开始，
// 用距当前柱的长度表示起点。只保留仍有效的交叉，不按 confirm_bars 分配内存。
#[derive(Default)]
struct Span {
    plain: u32,
    crosses: BTreeSet<u32>,
}
impl Span {
    fn longest(&self) -> u32 {
        self.plain.max(self.crosses.last().copied().unwrap_or(0))
    }

    fn combine(mut self, other: Self, all: bool) -> Self {
        if all {
            // 两侧须有共同的确认起点，不能用较短的交叉把较早的交叉移到后面。
            self.crosses
                .retain(|n| *n <= other.plain || other.crosses.contains(n));
            self.crosses
                .extend(other.crosses.into_iter().filter(|n| *n <= self.plain));
            self.plain = self.plain.min(other.plain);
        } else {
            self.crosses.extend(other.crosses);
            self.plain = self.plain.max(other.plain);
        }
        self
    }
}

#[derive(Default)]
struct Spans {
    held: Vec<u32>,
    index: usize,
    confirming: bool,
}
impl Spans {
    // 固定按表达式后序遍历。交叉只能从事件当根起算，确认完成后不再延续。
    fn next(&mut self, matched: bool, crossing: Option<bool>) -> u32 {
        if self.index == self.held.len() {
            self.held.push(0)
        }
        let hold = &mut self.held[self.index];
        *hold = match crossing {
            _ if !matched => 0,
            Some(true) => 1,
            Some(false) if !self.confirming || *hold == 0 => 0,
            _ => hold.saturating_add(1),
        };
        self.index += 1;
        *hold
    }
}

#[derive(Default)]
struct Streak {
    count: u32,
    previous: Option<bool>,
    spans: Spans,
    armed: bool,
}
impl Streak {
    fn step(
        &mut self,
        group: &Group,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
        explain: bool,
    ) -> StrategyResult<(Option<bool>, Option<Value>)> {
        let mut trace = Vec::new();
        let bars = group.bars.unwrap_or(1);
        let edge = group.edge.unwrap_or_default();
        self.spans.index = 0;
        self.spans.confirming = self.count > 0 && self.count < bars;
        let span = group
            .check(now, prev, explain.then_some(&mut trace), &mut self.spans)?
            .map(|s| s.longest());
        let matched = span.map(|n| n != 0);
        if matched == Some(true) {
            if self.count == 0 {
                self.armed = !edge || self.previous == Some(false);
            }
            self.count = self
                .count
                .saturating_add(1)
                .min(bars)
                .min(span.unwrap_or_default());
        } else {
            self.count = 0;
            self.armed = false
        }
        let hit = matched.map(|_| self.count == bars && self.armed);
        if hit == Some(true) && edge {
            self.armed = false
        }
        if self.count == 0 {
            self.spans.held.clear()
        }
        self.previous = matched;
        let detail=explain.then(||json!({"mode":group.mode(),"matched":matched,"items":trace,"confirmed_bars":self.count,"required_bars":bars,"triggered":hit}));
        Ok((hit, detail))
    }
}

/// 每个运行和标的独占。校验和复盘分别从其原始有序输入重建。
#[derive(Default)]
pub struct ConditionClock {
    entry: Streak,
    exit: Streak,
    holding: bool,
    waiting: bool,
}
pub struct Evaluation {
    pub triggers: (bool, bool),
    /// 当前持仓阶段已经有资格触发，只差更多连续柱的确认。
    pub confirming: bool,
    pub evidence: Option<Value>,
}
impl ConditionClock {
    /// 同标的时间缺口使连续证据失效。持仓阶段及归零后的等待仍有效。
    pub fn interrupt_sequence(&mut self) {
        self.entry = Streak::default();
        self.exit = Streak::default();
    }

    pub fn advance(
        &mut self,
        rules: &Conditions,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
        holding: bool,
        explain: bool,
    ) -> StrategyResult<Evaluation> {
        self.advance_for_entry(rules, now, prev, holding, explain, None)
    }

    pub fn advance_for_entry(
        &mut self,
        rules: &Conditions,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
        holding: bool,
        explain: bool,
        reentry: Option<&crate::reentry::ReentryState>,
    ) -> StrategyResult<Evaluation> {
        if holding != self.holding {
            if holding {
                self.exit.count = 0;
                self.exit.spans.held.clear()
            } else {
                self.entry.count = 0;
                self.entry.spans.held.clear();
                self.waiting =
                    rules.entry.rearm.unwrap_or_default() || reentry.is_some_and(|s| s.rearm);
            }
            self.holding = holding;
        }
        let (mut entry, mut a) = self.entry.step(&rules.entry, now, prev, explain)?;
        let (exit, b) = self.exit.step(&rules.exit, now, prev, explain)?;
        if self.entry.previous == Some(false) {
            self.waiting = false
        }
        // 受限期间仍观察明确失效，但不能积攒待补发的确认或交叉。
        if reentry.is_some_and(|s| s.fresh_confirm && s.block().is_some()) {
            self.entry.count = 0;
            self.entry.armed = false;
            self.entry.spans.held.clear();
            entry = entry.map(|_| false);
            if let Some(detail) = a.as_mut() {
                detail["confirmed_bars"] = json!(0);
                detail["triggered"] = json!(entry);
            }
        }
        let triggers = (
            !self.waiting && entry == Some(true) && exit.is_some(),
            exit == Some(true),
        );
        let confirming = if holding {
            self.exit.armed && exit == Some(false)
        } else {
            !self.waiting && self.entry.armed && entry == Some(false) && exit.is_some()
        };
        Ok(Evaluation {
            triggers,
            confirming,
            evidence: explain.then(|| json!({"entry":a,"exit":b,"waiting_for_reset":self.waiting})),
        })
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
            entry: Group::parse(&v["entry"], true, true)?,
            exit: Group::parse(&v["exit"], true, false)?,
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
        self.entry.clauses().chain(self.exit.clauses())
    }
    pub fn aliases(&self) -> Vec<&str> {
        self.items()
            .flat_map(|c| [c.left.alias(), c.right.alias()])
            .flatten()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    /// 使用 ATR 保护时固定绑定 atr，包含该别名的条件复用同一个值。
    pub fn required_aliases(&self, uses_atr: bool) -> StrategyResult<Vec<&str>> {
        let mut aliases = self.aliases();
        if uses_atr && let Err(index) = aliases.binary_search(&"atr") {
            aliases.insert(index, "atr");
        }
        if aliases.len() > 8 {
            return Err(INVALID);
        }
        Ok(aliases)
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
    #[cfg(test)]
    fn triggers(
        &self,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
    ) -> StrategyResult<(bool, bool)> {
        Ok(ConditionClock::default()
            .advance(self, now, prev, false, false)?
            .triggers)
    }
    #[cfg(test)]
    fn explain(
        &self,
        now: &StrategyFactors,
        prev: Option<&StrategyFactors>,
    ) -> StrategyResult<Value> {
        ConditionClock::default()
            .advance(self, now, prev, false, true)?
            .evidence
            .ok_or(INVALID)
    }
}
pub fn plan(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<&Conditions> {
    match params.get("conditions") {
        Some(StrategyParameter::Conditions(c)) => Ok(c),
        _ => Err(INVALID),
    }
}
pub fn declared_aliases(params: &BTreeMap<String, StrategyParameter>) -> StrategyResult<Vec<&str>> {
    plan(params)?.required_aliases(crate::management::Management::validate_plan(params)?.uses_atr())
}
pub fn action(ctx: &InstrumentContext<'_>) -> StrategyResult<LongAction> {
    let (enter, exit) = ctx
        .condition_triggers
        .ok_or(StrategyError::InvalidInput("missing condition evaluation"))?;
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
    fn time_exit_rearm_needs_false_and_confirms_only_after_cooldown() {
        use crate::{
            management::Management,
            reentry::{ClosingFill, ReentryClock},
        };
        let mut policy = Management::default();
        policy.reentry.time.cooldown = Some(3);
        policy.reentry.time.rearm = true;
        policy.reentry.fresh_confirm = true;
        let mut v = rule("GT");
        v["entry"]["confirm_bars"] = json!(2);
        let rules = Conditions::from_record(&v).unwrap();
        let mut clock = ConditionClock::default();
        let mut gate = ReentryClock::default();
        let p = "100".parse().unwrap();
        for (i, a) in [Some(2), Some(2), None, Some(1), Some(2), Some(2)]
            .into_iter()
            .enumerate()
        {
            let held = i == 0;
            gate.advance(
                policy,
                i as i64 * 60_000_000_000,
                &p,
                held.then_some(&p),
                None,
                (i == 1).then(|| ClosingFill {
                    reason: "progress-timeout".to_owned(),
                    price: p.clone(),
                }),
            )
            .unwrap();
            let e = clock
                .advance_for_entry(&rules, &factors(a, Some(1)), None, held, true, gate.state())
                .unwrap();
            assert_eq!(e.triggers.0, i == 5);
            assert_eq!(e.evidence.unwrap()["waiting_for_reset"], i == 1 || i == 2);
        }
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
    fn nested_confirmation_rearms_after_an_observed_false_and_resets_on_gaps() {
        let mut v = rule("GT");
        let base = v["entry"]["items"][0].clone();
        v["entry"] = json!({"mode":"ALL","confirm_bars":2,"rearm_after_close":true,
            "items":[{"mode":"ANY","items":[base,clause("LT",json!({"decimal":"-1"}))]}]});
        let r = Conditions::from_record(&v).unwrap();
        let mut s = ConditionClock::default();
        let mut step = |a, holding| {
            s.advance(&r, &factors(a, Some(1)), None, holding, true)
                .unwrap()
                .triggers
                .0
        };
        assert!(!step(Some(2), false));
        assert!(!step(None, false));
        assert!(!step(Some(3), false));
        assert!(step(Some(3), false));
        step(Some(2), true);
        assert!(!step(Some(2), false));
        assert!(!step(Some(2), false));
        assert!(!step(None, false));
        assert!(!step(Some(1), false));
        assert!(!step(Some(2), false));
        assert!(step(Some(2), false));
        let deep = v["entry"]["items"][0].clone();
        v["entry"]["items"][0]["items"][0] = deep;
        assert!(Conditions::from_record(&v).is_err());
    }
    #[test]
    fn gaps_keep_the_flat_reset_requirement_and_cross_slots_are_independent() {
        let mut v = rule("GT");
        v["entry"]["rearm_after_close"] = json!(true);
        let r = Conditions::from_record(&v).unwrap();
        let mut s = ConditionClock::default();
        let high = factors(Some(3), Some(1));
        s.advance(&r, &high, None, true, false).unwrap();
        s.interrupt_sequence();
        assert!(!s.advance(&r, &high, None, false, false).unwrap().triggers.0);
        s.interrupt_sequence();
        assert!(!s.advance(&r, &high, None, false, false).unwrap().triggers.0);
        s.advance(&r, &factors(Some(1), Some(1)), None, false, false)
            .unwrap();
        assert!(s.advance(&r, &high, None, false, false).unwrap().triggers.0);
        v["entry"] = json!({"mode":"ANY","items":[clause("CROSS_ABOVE",json!({"decimal":"0"})),
            {"left":{"factor":"b"},"op":"CROSS_ABOVE","right":{"decimal":"0"}}],"confirm_bars":2});
        let r = Conditions::from_record(&v).unwrap();
        let mut s = ConditionClock::default();
        s.advance(&r, &high, Some(&factors(Some(-1), Some(1))), false, true)
            .unwrap();
        let detail = s
            .advance(&r, &factors(None, Some(1)), Some(&high), false, true)
            .unwrap()
            .evidence
            .unwrap();
        assert!(detail["entry"]["items"][0]["matched"].is_null());
        assert_eq!(detail["entry"]["items"][1]["matched"], false);
    }

    #[test]
    fn initially_true_edge_waits_for_a_change_before_counting_toward_a_trigger() {
        let mut v = rule("GT");
        v["entry"]["on_change"] = json!(true);
        v["entry"]["confirm_bars"] = json!(2);
        let r = Conditions::from_record(&v).unwrap();
        let mut clock = ConditionClock::default();
        for (a, confirm, trigger) in [
            (2, false, false),
            (3, false, false),
            (0, false, false),
            (3, true, false),
            (3, false, true),
        ] {
            let state = clock
                .advance(&r, &factors(Some(a), Some(1)), None, false, true)
                .unwrap();
            assert_eq!((state.confirming, state.triggers.0), (confirm, trigger));
        }
    }

    #[test]
    fn a_level_cannot_inherit_a_failed_cross_but_continuous_levels_still_count() {
        for op in ["CROSS_ABOVE", "GT"] {
            let mut v = rule("GT");
            v["entry"] = json!({"mode":"ANY","confirm_bars":2,"items":[
                clause(op,json!({"decimal":"0"})),
                {"mode":"ALL","items":[{"left":{"factor":"b"},"op":"GT","right":{"decimal":"0"}}]}]});
            let rules = Conditions::from_record(&v).unwrap();
            let mut clock = ConditionClock::default();
            let mut prior = factors(Some(-1), Some(-1));
            for (a, b, hit) in [
                (1, -1, false),
                (-1, 1, op == "GT"),
                (-1, 2, true),
                (-1, 3, true),
            ] {
                let bar = factors(Some(a), Some(b));
                let state = clock
                    .advance(&rules, &bar, Some(&prior), false, true)
                    .unwrap();
                assert_eq!(state.triggers.0, hit);
                assert_eq!(
                    state.evidence.unwrap()["entry"]["confirmed_bars"],
                    if hit { 2 } else { 1 }
                );
                prior = bar;
            }
        }
    }

    #[test]
    fn all_requires_a_shared_cross_bar_even_while_an_alternative_is_being_confirmed() {
        let mut v = rule("GT");
        let a = clause("CROSS_ABOVE", json!({"decimal":"0"}));
        let b = json!({"left":{"factor":"b"},"op":"CROSS_ABOVE","right":{"decimal":"0"}});
        let negative = json!({"left":{"factor":"b"},"op":"LT","right":{"decimal":"0"}});
        v["exit"]["items"] = json!([clause("GT", json!({"decimal":"100"}))]);
        for entry in [
            json!({"mode":"ANY","confirm_bars":2,"items":[{"mode":"ALL","items":[a,b]},negative]}),
            json!({"mode":"ALL","confirm_bars":2,"items":[a,{"mode":"ANY","items":[b,negative]}]}),
        ] {
            v["entry"] = entry;
            let rules = Conditions::from_record(&v).unwrap();
            let mut clock = ConditionClock::default();
            let mut prior = factors(Some(-1), Some(-1));
            for (x, y, expected) in [
                (1, -1, 1),
                (2, 1, 0),
                (3, 2, 0),
                (0, 0, 0),
                (1, 1, 1),
                (2, 2, 2),
            ] {
                let now = factors(Some(x), Some(y));
                let state = clock
                    .advance(&rules, &now, Some(&prior), false, true)
                    .unwrap();
                assert_eq!(state.triggers.0, expected == 2);
                assert_eq!(state.evidence.unwrap()["entry"]["confirmed_bars"], expected);
                prior = now;
            }
        }
    }

    #[test]
    fn successive_crosses_cannot_share_a_confirmation_streak() {
        let mut v = rule("GT");
        v["entry"] = json!({"mode":"ANY","confirm_bars":2,"items":[clause("CROSS_ABOVE",json!({"decimal":"0"})),
            {"left":{"factor":"b"},"op":"CROSS_ABOVE","right":{"decimal":"0"}}]});
        let r = Conditions::from_record(&v).unwrap();
        let mut clock = ConditionClock::default();
        let mut prior = factors(Some(-1), Some(-1));
        for (a, b, count, trigger) in [(1, -1, 1, false), (-1, 1, 1, false), (-1, 2, 2, true)] {
            let bar = factors(Some(a), Some(b));
            let out = clock.advance(&r, &bar, Some(&prior), false, true).unwrap();
            assert_eq!(out.triggers.0, trigger);
            assert_eq!(out.evidence.unwrap()["entry"]["confirmed_bars"], count);
            prior = bar;
        }
    }
    #[test]
    fn edge_and_cross_confirmation_do_not_retrigger_while_high() {
        for op in ["CROSS_ABOVE", "GT"] {
            let mut v = rule(op);
            v["entry"]["confirm_bars"] = json!(2);
            v["entry"]["on_change"] = json!(true);
            let r = Conditions::from_record(&v).unwrap();
            let mut s = ConditionClock::default();
            let mut previous = factors(Some(0), Some(1));
            for (a, hit) in [
                (0, false),
                (3, false),
                (4, true),
                (4, false),
                (1, false),
                (2, false),
                (2, true),
            ] {
                let now = factors(Some(a), Some(1));
                assert_eq!(
                    s.advance(&r, &now, Some(&previous), false, true)
                        .unwrap()
                        .triggers
                        .0,
                    hit
                );
                previous = now;
            }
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
