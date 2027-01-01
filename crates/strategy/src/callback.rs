use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyOrderStatus},
    errors::OnlyDomainError,
    identifiers::{OnlyInstrumentId, OnlyOrderRequestId},
    numeric::{OnlyDecimal, only_add},
    strategy::{OrderIntent, ReadonlyAccountState, ReadonlyPosition},
    time::OnlyTimestamp,
};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::OnceLock,
};

pub type StrategyResult<T> = Result<T, StrategyError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrategyError {
    InvalidDefinition(&'static str),
    InvalidInput(&'static str),
    UndeclaredFactor(String),
    InvalidDecision(&'static str),
    ArtifactMismatch,
    Callback(String),
}

impl fmt::Display for StrategyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDefinition(reason) => write!(f, "invalid strategy definition: {reason}"),
            Self::InvalidInput(reason) => write!(f, "invalid strategy input: {reason}"),
            Self::UndeclaredFactor(name) => write!(f, "undeclared strategy factor: {name}"),
            Self::InvalidDecision(reason) => write!(f, "invalid strategy decision: {reason}"),
            Self::ArtifactMismatch => {
                f.write_str("strategy artifact does not match the frozen definition")
            }
            Self::Callback(reason) => write!(f, "strategy callback failed: {reason}"),
        }
    }
}

impl std::error::Error for StrategyError {}

impl From<OnlyDomainError> for StrategyError {
    fn from(error: OnlyDomainError) -> Self {
        Self::Callback(error.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrategySchedule {
    InstrumentBarClose,
    PortfolioWeeklyClose,
}

impl StrategySchedule {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InstrumentBarClose => "instrument-bar-close",
            Self::PortfolioWeeklyClose => "portfolio-weekly-close",
        }
    }
}

pub trait CallbackStrategy {
    fn definition(&self) -> &crate::definition::StrategyDefinition;
    fn execution_fingerprint(&self) -> &str;

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision>;
    fn on_rebalance(&self, ctx: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision>;
}

pub trait InstrumentStrategy: Sized {
    const ENTRY_POINT: &'static str;
    const INSTANCE: Self;
    const FACTORS: &'static [&'static str];

    /// 因子声明来自作者静态表或冻结参数，不能从待核验的绑定表反推。
    fn declared_factors(
        _params: &BTreeMap<String, StrategyParameter>,
    ) -> StrategyResult<Vec<&str>> {
        Ok(Self::FACTORS.to_vec())
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision>;
}

type InstrumentCallback = fn(&InstrumentContext<'_>) -> StrategyResult<InstrumentDecision>;
type FactorDeclaration = fn(&BTreeMap<String, StrategyParameter>) -> StrategyResult<Vec<&str>>;

pub struct NativeInstrumentEntry {
    name: &'static str,
    factors: FactorDeclaration,
    callback: InstrumentCallback,
}

impl NativeInstrumentEntry {
    pub const fn of<S: InstrumentStrategy>() -> Self {
        Self {
            name: S::ENTRY_POINT,
            factors: S::declared_factors,
            callback: |ctx| S::INSTANCE.on_bar(ctx),
        }
    }
}

pub struct NativeInstrumentRegistry {
    bindings: NativeBindings<NativeInstrumentEntry>,
}

struct NativeBindings<E: 'static> {
    executable: String,
    entries: BTreeMap<&'static str, &'static E>,
}

impl<E: 'static> NativeBindings<E> {
    fn new(
        verified_executable: &str,
        entries: &'static [E],
        entry_name: impl Fn(&E) -> &'static str,
    ) -> StrategyResult<Self> {
        if !crate::definition::is_digest(verified_executable) || entries.is_empty() {
            return Err(StrategyError::InvalidDefinition(
                "invalid native artifact identity",
            ));
        }
        let mut by_name = BTreeMap::new();
        for entry in entries {
            let name = entry_name(entry);
            if !crate::definition::valid_name(name) {
                return Err(StrategyError::InvalidDefinition(
                    "invalid native entry point",
                ));
            }
            if by_name.insert(name, entry).is_some() {
                return Err(StrategyError::InvalidDefinition(
                    "duplicate native entry point",
                ));
            }
        }
        Ok(Self {
            executable: verified_executable.into(),
            entries: by_name,
        })
    }

    fn entry(&self, name: &str) -> StrategyResult<&'static E> {
        self.entries
            .get(name)
            .copied()
            .ok_or(StrategyError::InvalidDefinition(
                "unknown native entry point",
            ))
    }

    fn artifact_manifest(&self, name: &str, kind: &str) -> StrategyResult<Vec<u8>> {
        self.entry(name)?;
        Ok(serde_json::json!({
            "kind": kind,
            "executable_sha256": self.executable,
            "entry_point": name,
        })
        .to_string()
        .into_bytes())
    }
}

fn install_native_registry<T>(
    registry: &'static OnceLock<T>,
    value: T,
) -> StrategyResult<&'static T> {
    registry
        .set(value)
        .map_err(|_| StrategyError::InvalidDefinition("native registry already installed"))?;
    Ok(registry.get().expect("registry was installed"))
}

fn native_execution_fingerprint(kind: &str, definition: &str) -> String {
    crate::record_fingerprint(&serde_json::json!({
        "kind": kind,
        "definition": definition,
    }))
}

impl NativeInstrumentRegistry {
    /// 宿主启动时为已核验的可执行文件一次性安装完整静态入口表。
    /// 同一可执行工件每次启动都必须安装相同的入口映射。
    /// 回调作者须保证相同冻结定义和输入产生相同决策。
    pub fn install(
        verified_executable: &str,
        entries: &'static [NativeInstrumentEntry],
    ) -> StrategyResult<&'static Self> {
        static REGISTRY: OnceLock<NativeInstrumentRegistry> = OnceLock::new();
        let bindings = NativeBindings::new(verified_executable, entries, |entry| entry.name)?;
        install_native_registry(&REGISTRY, Self { bindings })
    }

    pub fn artifact_manifest(&self, name: &str) -> StrategyResult<Vec<u8>> {
        self.bindings
            .artifact_manifest(name, "NATIVE_INSTRUMENT_ARTIFACT_V1")
    }

    /// 从冻结定义摘要推导单标的原生回调身份。此操作不装载策略或授予执行资格。
    pub fn execution_fingerprint(definition: &str) -> StrategyResult<String> {
        if !crate::definition::is_digest(definition) {
            return Err(StrategyError::InvalidDefinition(
                "expected lowercase SHA-256",
            ));
        }
        Ok(native_execution_fingerprint(
            "NATIVE_INSTRUMENT_CALLBACK_V1",
            definition,
        ))
    }

    pub fn load(
        &self,
        name: &str,
        definition: crate::definition::StrategyDefinition,
    ) -> StrategyResult<NativeInstrumentStrategy> {
        let entry = self.bindings.entry(name)?;
        definition.verify_artifact(&self.artifact_manifest(name)?)?;
        let aliases = (entry.factors)(definition.params())?;
        definition.verify_declaration(StrategySchedule::InstrumentBarClose, aliases)?;
        let execution = Self::execution_fingerprint(definition.fingerprint())?;
        Ok(NativeInstrumentStrategy {
            definition,
            execution,
            callback: entry.callback,
        })
    }
}

pub struct NativeInstrumentStrategy {
    definition: crate::definition::StrategyDefinition,
    execution: String,
    callback: InstrumentCallback,
}

impl CallbackStrategy for NativeInstrumentStrategy {
    fn definition(&self) -> &crate::definition::StrategyDefinition {
        &self.definition
    }

    fn execution_fingerprint(&self) -> &str {
        &self.execution
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        (self.callback)(ctx)
    }

    fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        Err(StrategyError::InvalidInput(
            "instrument strategy cannot rebalance",
        ))
    }
}

pub trait PortfolioStrategy: Sized {
    const ENTRY_POINT: &'static str;
    const INSTANCE: Self;
    const FACTORS: &'static [&'static str];

    fn on_rebalance(&self, ctx: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision>;
}

type PortfolioRebalance = fn(&PortfolioContext<'_>) -> StrategyResult<PortfolioDecision>;

pub struct NativePortfolioEntry {
    name: &'static str,
    factors: &'static [&'static str],
    callback: PortfolioRebalance,
}

impl NativePortfolioEntry {
    pub const fn of<S: PortfolioStrategy>() -> Self {
        Self {
            name: S::ENTRY_POINT,
            factors: S::FACTORS,
            callback: |ctx| S::INSTANCE.on_rebalance(ctx),
        }
    }
}

pub struct NativePortfolioRegistry {
    bindings: NativeBindings<NativePortfolioEntry>,
}

impl NativePortfolioRegistry {
    /// 宿主启动时为已核验的可执行文件一次性安装完整组合入口表。
    /// 同一可执行工件每次启动都必须安装相同的入口映射。
    /// 回调作者须保证相同冻结定义和输入产生相同决策。
    pub fn install(
        verified_executable: &str,
        entries: &'static [NativePortfolioEntry],
    ) -> StrategyResult<&'static Self> {
        static REGISTRY: OnceLock<NativePortfolioRegistry> = OnceLock::new();
        let bindings = NativeBindings::new(verified_executable, entries, |entry| entry.name)?;
        install_native_registry(&REGISTRY, Self { bindings })
    }

    pub fn artifact_manifest(&self, name: &str) -> StrategyResult<Vec<u8>> {
        self.bindings
            .artifact_manifest(name, "NATIVE_PORTFOLIO_ARTIFACT_V1")
    }

    pub fn load(
        &self,
        name: &str,
        definition: crate::definition::StrategyDefinition,
    ) -> StrategyResult<impl CallbackStrategy> {
        let entry = self.bindings.entry(name)?;
        definition.verify_artifact(&self.artifact_manifest(name)?)?;
        definition.verify_declaration(
            StrategySchedule::PortfolioWeeklyClose,
            entry.factors.to_vec(),
        )?;
        let execution =
            native_execution_fingerprint("NATIVE_PORTFOLIO_CALLBACK_V1", definition.fingerprint());
        Ok(NativePortfolioStrategy {
            definition,
            execution,
            callback: entry.callback,
        })
    }
}

struct NativePortfolioStrategy {
    definition: crate::definition::StrategyDefinition,
    execution: String,
    callback: PortfolioRebalance,
}

impl CallbackStrategy for NativePortfolioStrategy {
    fn definition(&self) -> &crate::definition::StrategyDefinition {
        &self.definition
    }

    fn execution_fingerprint(&self) -> &str {
        &self.execution
    }

    fn on_bar(&self, _: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        Err(StrategyError::InvalidInput(
            "portfolio strategy requires a rebalance context",
        ))
    }

    fn on_rebalance(&self, ctx: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        (self.callback)(ctx)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrategyParameter {
    Conditions(crate::conditions::Conditions),
    Notional(OnlyDecimal),
    EquityBps(i64),
    RiskBps(i64),
    Integer(i64),
    Decimal(OnlyDecimal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingFactor {
    Warmup,
    MissingObservation,
    MissingInput,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrategyFactor {
    Value(OnlyDecimal),
    Missing(MissingFactor),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StrategyFactors(BTreeMap<String, StrategyFactor>);

impl StrategyFactors {
    pub fn new(factors: BTreeMap<String, StrategyFactor>) -> Self {
        Self(factors)
    }

    pub fn get(&self, alias: &str) -> StrategyResult<Option<&OnlyDecimal>> {
        match self.0.get(alias) {
            Some(StrategyFactor::Value(value)) => Ok(Some(value)),
            Some(StrategyFactor::Missing(_)) => Ok(None),
            None => Err(StrategyError::UndeclaredFactor(alias.into())),
        }
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &StrategyFactor)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionTime<'a> {
    pub as_of: &'a OnlyTimestamp,
    pub visible_until: &'a OnlyTimestamp,
    pub calendar_version: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenOrderStatus {
    Known(OnlyOrderStatus),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenOrder {
    pub request_id: OnlyOrderRequestId,
    pub instrument: OnlyInstrumentId,
    pub side: OnlyOrderSide,
    /// 从已核对的规范开平意图取得。买入也可能是平空。
    pub reduces_exposure: bool,
    pub status: OpenOrderStatus,
    pub filled_quantity: OnlyDecimal,
    pub remaining_quantity: Option<OnlyDecimal>,
}

#[derive(Clone, Copy, Debug)]
pub struct AccountSummary<'a> {
    pub timestamp: &'a OnlyTimestamp,
    pub cash_available: &'a OnlyDecimal,
    pub total_equity: &'a OnlyDecimal,
}

impl<'a> From<&'a ReadonlyAccountState> for AccountSummary<'a> {
    fn from(account: &'a ReadonlyAccountState) -> Self {
        Self {
            timestamp: account.timestamp(),
            cash_available: account.cash_available(),
            total_equity: account.total_equity(),
        }
    }
}

pub struct InstrumentContext<'a> {
    /// 条件策略上一根已闭合柱的因子。首柱、时间缺口及其他策略为 None。
    pub previous_factors: Option<&'a StrategyFactors>,
    pub condition_triggers: Option<(bool, bool)>,
    /// 原生合约回调的相对限价基准。仅从当前已闭合成交柱及绑定市场规则取得。
    pub limit_basis: Option<crate::limits::LimitBasis<'a>>,
    pub time: DecisionTime<'a>,
    pub instrument: &'a OnlyInstrumentId,
    pub factors: &'a StrategyFactors,
    pub position: Option<&'a ReadonlyPosition>,
    pub open_orders: &'a [OpenOrder],
    pub account: AccountSummary<'a>,
    pub params: &'a BTreeMap<String, StrategyParameter>,
}

pub struct PortfolioContext<'a> {
    pub time: DecisionTime<'a>,
    pub universe: &'a StrategyUniverse,
    pub positions: &'a [ReadonlyPosition],
    pub open_orders: &'a [OpenOrder],
    pub allocatable_equity: &'a OnlyDecimal,
    pub account: AccountSummary<'a>,
    pub params: &'a BTreeMap<String, StrategyParameter>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub instrument: OnlyInstrumentId,
    pub factors: StrategyFactors,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyUniverse {
    aliases: BTreeSet<String>,
    rows: Vec<Candidate>,
}

impl StrategyUniverse {
    pub fn new(
        aliases: impl IntoIterator<Item = String>,
        mut rows: Vec<Candidate>,
    ) -> StrategyResult<Self> {
        let aliases: BTreeSet<_> = aliases.into_iter().collect();
        for row in &rows {
            if !row
                .factors
                .iter()
                .map(|(alias, _)| alias)
                .eq(aliases.iter().map(String::as_str))
            {
                return Err(StrategyError::InvalidInput(
                    "candidate factors do not match universe aliases",
                ));
            }
        }
        rows.sort_by_cached_key(|row| row.instrument.to_string());
        if rows
            .windows(2)
            .any(|rows| rows[0].instrument == rows[1].instrument)
        {
            return Err(StrategyError::InvalidInput(
                "duplicate candidate instrument",
            ));
        }
        Ok(Self { aliases, rows })
    }

    pub fn aliases(&self) -> impl ExactSizeIterator<Item = &str> {
        self.aliases.iter().map(String::as_str)
    }

    pub fn rows(&self) -> &[Candidate] {
        &self.rows
    }

    pub fn rank_descending(&self, alias: &str) -> StrategyResult<Vec<&OnlyInstrumentId>> {
        if !self.aliases.contains(alias) {
            return Err(StrategyError::UndeclaredFactor(alias.into()));
        }
        let mut ranked = Vec::new();
        for row in &self.rows {
            if let Some(value) = row.factors.get(alias)? {
                ranked.push((&row.instrument, value));
            }
        }
        ranked.sort_by(|(_, left), (_, right)| right.partial_cmp(left).unwrap_or(Ordering::Equal));
        Ok(ranked
            .into_iter()
            .map(|(instrument, _)| instrument)
            .collect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstrumentDecision {
    action: InstrumentAction,
    /// 仅由使用冻结规模计划的开仓入口设置。作者直接指定的手数始终按固定量处理。
    pub(crate) planned_open: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InstrumentAction {
    Hold(String),
    Cancel(&'static str),
    TargetQuantity {
        quantity: OnlyDecimal,
        reason: String,
    },
    ContractOrder(OrderIntent),
}

impl InstrumentDecision {
    fn direct(action: InstrumentAction) -> Self {
        Self {
            action,
            planned_open: false,
        }
    }

    pub fn cancel_entry() -> Self {
        Self::direct(InstrumentAction::Cancel("reverse-entry"))
    }
    pub(crate) fn cancel_timeout() -> Self {
        Self::direct(InstrumentAction::Cancel("pending-timeout"))
    }
    pub(crate) fn cancel_risk_entry() -> Self {
        Self::direct(InstrumentAction::Cancel("risk-entry-cancel"))
    }
    pub(crate) fn cancel_partial() -> Self {
        Self::direct(InstrumentAction::Cancel("partial-exit-cancel"))
    }
    pub fn cancel_reason(&self) -> Option<&'static str> {
        if let InstrumentAction::Cancel(reason) = &self.action {
            Some(reason)
        } else {
            None
        }
    }
    pub fn hold(reason: &str) -> StrategyResult<Self> {
        Ok(Self::direct(InstrumentAction::Hold(decision_reason(
            reason,
        )?)))
    }

    pub fn target_quantity(quantity: OnlyDecimal, reason: &str) -> StrategyResult<Self> {
        Ok(Self::direct(InstrumentAction::TargetQuantity {
            quantity: target_decimal(&quantity, "invalid target quantity")?,
            reason: decision_reason(reason)?,
        }))
    }

    /// 供原生单标的策略提交显式合约限价意图，仍须经过 Runtime 准入。
    pub fn contract_order(intent: OrderIntent) -> StrategyResult<Self> {
        if intent.contract_quantity().is_none() {
            return Err(StrategyError::InvalidDecision("contract order required"));
        }
        Ok(Self::direct(InstrumentAction::ContractOrder(intent)))
    }

    /// 读取现金策略指定的目标数量。
    pub fn quantity(&self) -> Option<&OnlyDecimal> {
        match &self.action {
            InstrumentAction::TargetQuantity { quantity, .. } => Some(quantity),
            _ => None,
        }
    }

    pub fn order_intent(&self) -> Option<&OrderIntent> {
        match &self.action {
            InstrumentAction::ContractOrder(intent) => Some(intent),
            _ => None,
        }
    }

    pub fn reason(&self) -> &str {
        match &self.action {
            InstrumentAction::Hold(reason) | InstrumentAction::TargetQuantity { reason, .. } => {
                reason
            }
            InstrumentAction::Cancel(reason) => reason,
            InstrumentAction::ContractOrder(intent) => intent.reason_code(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetWeight {
    pub instrument: OnlyInstrumentId,
    pub weight: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortfolioDecision {
    weights: Option<Vec<TargetWeight>>,
    reason: String,
}

impl PortfolioDecision {
    pub fn hold(reason: &str) -> StrategyResult<Self> {
        Ok(Self {
            weights: None,
            reason: decision_reason(reason)?,
        })
    }

    pub fn target_weights_unlisted_zero(
        universe: &StrategyUniverse,
        mut weights: Vec<TargetWeight>,
        reason: &str,
    ) -> StrategyResult<Self> {
        weights.sort_by_cached_key(|weight| weight.instrument.to_string());
        if weights
            .windows(2)
            .any(|weights| weights[0].instrument == weights[1].instrument)
        {
            return Err(StrategyError::InvalidDecision(
                "duplicate target instrument",
            ));
        }
        let one: OnlyDecimal = "1".parse()?;
        let mut total = "0".parse()?;
        for target in &mut weights {
            target.weight = target_decimal(&target.weight, "invalid target weight")?;
            if target.weight > one {
                return Err(StrategyError::InvalidDecision("target weights exceed one"));
            }
            total = only_add(&total, &target.weight)?;
        }
        if total > one {
            return Err(StrategyError::InvalidDecision("target weights exceed one"));
        }
        let reason = decision_reason(reason)?;
        Self::validate_target_universe(&weights, universe)?;
        weights.retain(|target| !target.weight.is_zero());
        Ok(Self {
            weights: Some(weights),
            reason,
        })
    }

    pub fn weights(&self) -> Option<&[TargetWeight]> {
        self.weights.as_deref()
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    fn validate_target_universe(
        weights: &[TargetWeight],
        universe: &StrategyUniverse,
    ) -> StrategyResult<()> {
        let mut candidates = universe.rows().iter().peekable();
        for target in weights {
            let instrument = target.instrument.to_string();
            while candidates
                .peek()
                .is_some_and(|row| row.instrument.to_string() < instrument)
            {
                candidates.next();
            }
            if !candidates
                .next()
                .is_some_and(|row| row.instrument == target.instrument)
            {
                return Err(StrategyError::InvalidDecision(
                    "target instrument is outside the candidate universe",
                ));
            }
        }
        Ok(())
    }
}

pub fn canonical_decimal(value: &OnlyDecimal) -> Option<String> {
    value.to_bounded_plain_string(28, 12)
}

fn target_decimal(value: &OnlyDecimal, error: &'static str) -> StrategyResult<OnlyDecimal> {
    let invalid = || StrategyError::InvalidDecision(error);
    if value.is_negative() {
        return Err(invalid());
    }
    canonical_decimal(value)
        .ok_or_else(invalid)?
        .parse()
        .map_err(|_| invalid())
}

fn decision_reason(reason: &str) -> StrategyResult<String> {
    if reason.trim().is_empty() || reason.chars().count() > 128 {
        return Err(StrategyError::InvalidDecision(
            "reason requires 1..128 characters",
        ));
    }
    Ok(reason.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_contract_order_decisions_preserve_explicit_intent() {
        use onlyalpha_domain::{
            enums::{OnlyOrderType, OnlyTimeInForce},
            strategy::OrderIntent,
            trading::{
                OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
                OnlyPositionMode, OnlyPositionSide,
            },
        };

        let instrument: OnlyInstrumentId = "BTCUSDT.X".parse().unwrap();
        let execution = OnlyExecutionIntent::new(
            OnlyOrderSide::Buy,
            OnlyPositionSide::Short,
            OnlyPositionEffect::Close,
            OnlyCloseScope::Any,
            OnlyExposureConstraint::ReduceOnly,
            OnlyPositionMode::Netting,
        )
        .unwrap();
        let order = OrderIntent::contract_limit(
            instrument.clone(),
            execution,
            "1".parse().unwrap(),
            "100".parse().unwrap(),
            OnlyTimeInForce::Gtc,
            "reduce short",
        )
        .unwrap();
        let decision = InstrumentDecision::contract_order(order.clone()).unwrap();
        assert_eq!(decision.order_intent(), Some(&order));
        assert_eq!(decision.quantity(), None);
        assert_eq!(decision.reason(), "reduce short");

        let cash_order = OrderIntent::new(
            instrument,
            OnlyOrderSide::Buy,
            OnlyOrderType::Market,
            "1".parse().unwrap(),
            None,
            OnlyTimeInForce::Gtc,
            "buy spot",
        )
        .unwrap();
        assert!(InstrumentDecision::contract_order(cash_order).is_err());
    }

    #[test]
    fn native_instrument_load_checks_artifact_schedule_and_declared_aliases() {
        use crate::definition::{FactorBinding, StrategyDefinition, StrategyInputBinding};

        struct Native<const BUY: bool, const SHARED_NAME: bool>;
        impl<const BUY: bool, const SHARED_NAME: bool> InstrumentStrategy for Native<BUY, SHARED_NAME> {
            const ENTRY_POINT: &'static str = if SHARED_NAME { "hold" } else { "buy" };
            const INSTANCE: Self = Self;
            const FACTORS: &'static [&'static str] = &["close"];

            fn on_bar(&self, _: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
                if BUY {
                    InstrumentDecision::target_quantity("1".parse().unwrap(), "buy")
                } else {
                    InstrumentDecision::hold("test")
                }
            }
        }

        static ENTRIES: [NativeInstrumentEntry; 2] = [
            NativeInstrumentEntry::of::<Native<false, true>>(),
            NativeInstrumentEntry::of::<Native<true, false>>(),
        ];
        static DUPLICATES: [NativeInstrumentEntry; 2] = [
            NativeInstrumentEntry::of::<Native<false, true>>(),
            NativeInstrumentEntry::of::<Native<true, true>>(),
        ];
        static REPLACEMENT: [NativeInstrumentEntry; 1] =
            [NativeInstrumentEntry::of::<Native<true, true>>()];
        let hash = "a".repeat(64);
        assert!(matches!(
            NativeInstrumentRegistry::install(&hash, &DUPLICATES),
            Err(StrategyError::InvalidDefinition(
                "duplicate native entry point"
            ))
        ));
        let registry = NativeInstrumentRegistry::install(&hash, &ENTRIES).unwrap();
        let manifest = registry.artifact_manifest("hold").unwrap();
        let definition = |artifact, schedule, alias: &str| {
            StrategyDefinition::new(
                schedule,
                artifact,
                BTreeMap::from([(
                    alias.into(),
                    FactorBinding {
                        revision: hash.clone(),
                        expression_sha256: hash.clone(),
                    },
                )]),
                BTreeMap::new(),
                StrategyInputBinding {
                    universe_sha256: hash.clone(),
                    bar_semantic_sha256: hash.clone(),
                    calendar_version: hash.clone(),
                    visibility_policy_sha256: hash.clone(),
                },
            )
            .unwrap()
        };
        let artifact = crate::record::content_fingerprint(&manifest);
        let schedule = StrategySchedule::InstrumentBarClose;
        let original = definition(artifact.clone(), schedule, "close");
        let loaded = registry.load("hold", original.clone()).unwrap();
        assert_eq!(loaded.definition(), &original);
        assert_eq!(
            loaded.execution_fingerprint(),
            registry
                .load("hold", original.clone())
                .unwrap()
                .execution_fingerprint()
        );
        assert!(matches!(
            NativeInstrumentRegistry::install(&hash, &REPLACEMENT),
            Err(StrategyError::InvalidDefinition(
                "native registry already installed"
            ))
        ));
        assert!(matches!(
            registry.load("unknown", original.clone()),
            Err(StrategyError::InvalidDefinition(
                "unknown native entry point"
            ))
        ));
        assert!(matches!(
            registry.load("buy", original),
            Err(StrategyError::ArtifactMismatch)
        ));
        assert!(matches!(
            registry.load("hold", definition("b".repeat(64), schedule, "close")),
            Err(StrategyError::ArtifactMismatch)
        ));
        for (schedule, alias) in [
            (schedule, "other"),
            (StrategySchedule::PortfolioWeeklyClose, "close"),
        ] {
            assert!(matches!(
                registry.load("hold", definition(artifact.clone(), schedule, alias)),
                Err(StrategyError::InvalidDefinition(_))
            ));
        }
    }

    #[test]
    fn ranking_excludes_missing_values_and_breaks_ties_by_instrument_id() {
        let rows = [
            ("BBB.X", Some("2")),
            ("CCC.X", None),
            ("AAA.X", Some("2.00")),
            ("DDD.X", Some("3")),
        ]
        .map(|(instrument, value)| Candidate {
            instrument: instrument.parse().unwrap(),
            factors: StrategyFactors::new(BTreeMap::from([(
                "momentum".into(),
                match value {
                    Some(value) => StrategyFactor::Value(value.parse().unwrap()),
                    None => StrategyFactor::Missing(MissingFactor::Warmup),
                },
            )])),
        });
        let universe = StrategyUniverse::new(["momentum".into()], rows.into()).unwrap();
        let ranked: Vec<_> = universe
            .rank_descending("momentum")
            .unwrap()
            .into_iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(ranked, ["DDD.X", "AAA.X", "BBB.X"]);
    }

    #[test]
    fn portfolio_weights_require_distinct_instruments_and_total_at_most_one() {
        let a = TargetWeight {
            instrument: "AAA.X".parse().unwrap(),
            weight: "0.5".parse().unwrap(),
        };
        let mut b = TargetWeight {
            instrument: "BBB.X".parse().unwrap(),
            weight: "0.5".parse().unwrap(),
        };
        let universe = StrategyUniverse::new(
            [],
            [&a, &b]
                .into_iter()
                .map(|target| Candidate {
                    instrument: target.instrument.clone(),
                    factors: StrategyFactors::new(BTreeMap::new()),
                })
                .collect(),
        )
        .unwrap();
        let decide = |weights| {
            PortfolioDecision::target_weights_unlisted_zero(&universe, weights, "rebalance")
        };
        let target = decide(vec![b.clone(), a.clone()]).unwrap();
        assert_eq!(target.weights().unwrap(), &[a.clone(), b.clone()]);
        b.weight = "0.500000000001".parse().unwrap();
        assert!(decide(vec![a.clone(), b]).is_err());
        assert!(decide(vec![a.clone(), a]).is_err());
    }

    #[test]
    fn portfolio_zero_weights_are_omitted_after_validation() {
        let universe = StrategyUniverse::new(
            [],
            ["AAA.X", "BBB.X"]
                .into_iter()
                .map(|instrument| Candidate {
                    instrument: instrument.parse().unwrap(),
                    factors: StrategyFactors::new(BTreeMap::new()),
                })
                .collect(),
        )
        .unwrap();
        let target = |instrument: &str, weight: &str| TargetWeight {
            instrument: instrument.parse().unwrap(),
            weight: weight.parse().unwrap(),
        };
        let decide = |weights| {
            PortfolioDecision::target_weights_unlisted_zero(&universe, weights, "rebalance")
        };
        let positive = target("AAA.X", "0.25");
        let zero = target("BBB.X", "0.000");
        assert_eq!(
            decide(vec![zero.clone(), positive.clone()]).unwrap(),
            decide(vec![positive]).unwrap()
        );
        let empty = decide(vec![]).unwrap();
        assert_eq!(
            decide(vec![target("AAA.X", "0"), zero.clone()]).unwrap(),
            empty
        );
        assert_ne!(empty, PortfolioDecision::hold("rebalance").unwrap());
        assert!(matches!(
            decide(vec![zero.clone(), zero]),
            Err(StrategyError::InvalidDecision(
                "duplicate target instrument"
            ))
        ));
        assert!(matches!(
            decide(vec![target("CCC.X", "0")]),
            Err(StrategyError::InvalidDecision(
                "target instrument is outside the candidate universe"
            ))
        ));
        for invalid_weight in ["-0.000", "1E-13"] {
            assert!(matches!(
                decide(vec![target("AAA.X", invalid_weight)]),
                Err(StrategyError::InvalidDecision("invalid target weight"))
            ));
        }
    }
}
