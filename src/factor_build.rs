//! Backend authority for certifying a published, immutable factor revision.

pub(crate) mod bbands;
mod certification;
pub(crate) mod donchian;
pub(crate) mod macd;

fn group_declaration(
    name: &str,
    raw: &str,
    group: &str,
    members: &[(&str, &str)],
) -> Result<Option<Value>, BuildError> {
    let Some((_, source)) = members
        .iter()
        .find(|(file, _)| file.strip_suffix(".json") == Some(name))
    else {
        return Ok(None);
    };
    let read = |s: &str| parse_record(s.as_bytes(), SOURCE_LIMIT).map_err(|_| BuildError::Corrupt);
    let mut input = read(raw)?;
    if input.get("group").is_none() {
        return Ok(None);
    }
    if input != read(source)? {
        return Err(BuildError::Corrupt);
    }
    let meta = read(group)?;
    for k in ["parameters", "precision"] {
        input[k] = meta[k].clone();
    }
    Ok(Some(input))
}

pub(crate) const BAR_ASSETS: [(&str, &str); 3] = [
    ("bop", include_str!("../examples/tb-lib/indicator/bop.json")),
    (
        "trange",
        include_str!("../examples/tb-lib/indicator/trange.json"),
    ),
    (
        "midprice",
        include_str!("../examples/tb-lib/indicator/midprice.json"),
    ),
];

pub(crate) const VOLUME_ASSETS: [(&str, &str); 3] = [
    ("atr", include_str!("../examples/tb-lib/indicator/atr.json")),
    ("obv", include_str!("../examples/tb-lib/indicator/obv.json")),
    ("ad", include_str!("../examples/tb-lib/indicator/ad.json")),
];

/// 依据获准的公开公式重建参考图。只按字段集合选候选，调用方还须比较完整的计算图。
pub(crate) fn bar_reference(
    fields: &BTreeSet<String>,
    minimum: usize,
    wilder: bool,
) -> Option<(&'static str, BoundFactorAsset)> {
    let mut params = BTreeMap::new();
    let (name, source) = match fields
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["close", "high", "low", "open"] if minimum == 1 => BAR_ASSETS[0],
        ["close", "high", "low"] if wilder => {
            params.insert(
                "period".into(),
                FactorParameter::Integer(minimum.checked_sub(1)?.try_into().ok()?),
            );
            VOLUME_ASSETS[0]
        }
        ["close", "high", "low"] if minimum == 2 => BAR_ASSETS[1],
        ["close", "volume"] if minimum == 1 => VOLUME_ASSETS[1],
        ["close", "high", "low", "volume"] if minimum == 1 => VOLUME_ASSETS[2],
        ["high"] | ["low"] if (2..=onlyalpha_operators::algebra::MAX_WINDOW).contains(&minimum) => {
            let name = if fields.contains("high") {
                "donchian_upper"
            } else {
                "donchian_lower"
            };
            params.insert(
                "period".into(),
                FactorParameter::Integer(minimum.try_into().ok()?),
            );
            let asset =
                donchian::bind_member(name, &["high".into(), "low".into()].into(), &params).ok()?;
            return (asset.expr().inputs() == fields
                && asset.expr().minimum_observations() == minimum)
                .then_some((name, asset));
        }
        ["high", "low"] if (2..=onlyalpha_operators::algebra::MAX_WINDOW).contains(&minimum) => {
            params.insert(
                "period".into(),
                FactorParameter::Integer(minimum.try_into().ok()?),
            );
            BAR_ASSETS[2]
        }
        _ => return None,
    };
    let declared = FactorAsset::from_json(&format!("{name}.json"), source).ok()?;
    let bound = bind_parameterized(&declared, fields, &params).ok()?;
    (bound.expr().minimum_observations() == minimum && bound.expr().inputs() == fields)
        .then_some((name, bound))
}

/// 保护线需要价格单位的已认证 ATR，不能单凭别名或作者声明判断。
pub(crate) fn is_atr(expr: &FactorExpr) -> bool {
    CaseSuite::is_atr(expr)
}

pub(crate) fn supports_certification(expr: &FactorExpr) -> bool {
    CaseSuite::supports(expr)
}

pub(crate) const PRICE_ASSETS: [(&str, &str, u64); 4] = [
    (
        "ema",
        include_str!("../examples/tb-lib/indicator/ema.json"),
        0,
    ),
    (
        "roc",
        include_str!("../examples/tb-lib/indicator/roc.json"),
        1,
    ),
    (
        "mom",
        include_str!("../examples/tb-lib/indicator/mom.json"),
        1,
    ),
    (
        "close_deviation",
        include_str!("../examples/factor/onlyalpha/price/close_deviation.json"),
        0,
    ),
];

/// 构建请求的已提交状态。未观察到记录时，仍可能有未提交的构建事务。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuildState {
    NotObserved,
    Building,
    Ready,
    Failed,
}

pub(crate) fn is_minute_average(expr: &FactorExpr) -> bool {
    let period = expr.minimum_observations();
    is_close_mean(expr)
        || (period >= 2
            && expr.canonical() == format!("SeededEMA($close, {period}, $close)")
            && supports_certification(expr))
}

pub(crate) fn is_close_mean(expr: &FactorExpr) -> bool {
    let n = expr.minimum_observations();
    n >= 2
        && (expr.canonical() == format!("Mean($close, {n})")
            || expr.canonical() == format!("exact_rolling_mean($close, {n})"))
}

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::File,
    io::Read,
    sync::OnceLock,
};

use onlyalpha_calculation::factor_expr::{
    BoundFactorAsset, FactorAsset, FactorBindingRequest, FactorExpr,
};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use onlyalpha_operators::{
    algebra::{MAX_INPUT_DIGITS, MAX_INPUT_SCALE},
    registry::{NUMERIC_POLICY, SEMANTIC_VERSION},
};
use sha2::{Digest, Sha256};

use crate::{
    admission::AuthenticatedSubject,
    factor_confirmation::{FactorConfirmationError, PublishedFactor},
    storage::{PostgresSettings, StorageError, build_factor, read_ready_factor, sha256_hex},
};
use certification::CaseSuite;

pub use onlyalpha_calculation::factor_expr::FactorParameter;

const PARAMETERS_LIMIT: usize = 256 * 1024;
pub(crate) const SOURCE_LIMIT: usize = 1024 * 1024;
const RECORD_LIMIT: usize = 8 * 1024 * 1024;
const ARTIFACT_OBSERVATION: &str = if cfg!(target_os = "linux") {
    "LINUX_LOADED_EXECUTABLE"
} else {
    "LOCAL_EXECUTABLE_FILE"
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BuildError {
    Denied,
    Unavailable,
    OutcomeUnknown,
    Corrupt,
    MissingPublicationEvidence,
    NotReady,
    InvalidParameters,
    UnsupportedCertification,
    CertificationFailed,
}

impl fmt::Display for BuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Denied => "无权构建或读取该因子版本",
            Self::Unavailable => "因子构建权威不可用",
            Self::OutcomeUnknown => "因子构建结果未知，请查询原构建请求",
            Self::Corrupt => "因子版本、构建记录或认证证明不匹配",
            Self::MissingPublicationEvidence => "缺少原因子发布、确认或回执证明",
            Self::NotReady => "该版本与精确参数尚无 READY 证明",
            Self::InvalidParameters => "因子参数不符合原版本声明",
            Self::UnsupportedCertification => "该因子组合缺少获准的独立数值认证用例",
            Self::CertificationFailed => "因子实际执行未通过数值认证",
        })
    }
}

impl std::error::Error for BuildError {}

impl From<StorageError> for BuildError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Denied => Self::Denied,
            StorageError::OutcomeUnknown => Self::OutcomeUnknown,
            _ => Self::Unavailable,
        }
    }
}

impl From<FactorConfirmationError> for BuildError {
    fn from(error: FactorConfirmationError) -> Self {
        match error {
            FactorConfirmationError::Denied => Self::Denied,
            FactorConfirmationError::MissingEvidence => Self::MissingPublicationEvidence,
            FactorConfirmationError::Corrupt | FactorConfirmationError::Conflict => Self::Corrupt,
            FactorConfirmationError::OutcomeUnknown => Self::OutcomeUnknown,
            _ => Self::Unavailable,
        }
    }
}

pub struct FactorBuildService {
    settings: PostgresSettings,
    artifact: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadyFactorBinding {
    factor_id: String,
    revision_fingerprint: String,
    source_sha256: String,
    expression_sha256: String,
    program_fingerprint: String,
    parameters_fingerprint: String,
    certificate_fingerprint: String,
    proof_fingerprint: String,
    requested_parameters_fingerprint: String,
    request_context: String,
    implementation_artifact: String,
    interface_fingerprint: String,
}

impl ReadyFactorBinding {
    pub fn factor_id(&self) -> &str {
        &self.factor_id
    }

    pub fn revision_fingerprint(&self) -> &str {
        &self.revision_fingerprint
    }

    pub fn source_sha256(&self) -> &str {
        &self.source_sha256
    }

    pub fn expression_sha256(&self) -> &str {
        &self.expression_sha256
    }

    pub fn program_fingerprint(&self) -> &str {
        &self.program_fingerprint
    }

    pub fn parameters_fingerprint(&self) -> &str {
        &self.parameters_fingerprint
    }

    pub fn certificate_fingerprint(&self) -> &str {
        &self.certificate_fingerprint
    }

    pub fn proof_fingerprint(&self) -> &str {
        &self.proof_fingerprint
    }

    pub fn requested_parameters_fingerprint(&self) -> &str {
        &self.requested_parameters_fingerprint
    }

    pub fn request_context(&self) -> &str {
        &self.request_context
    }

    pub fn builder_artifact(&self) -> &str {
        &self.implementation_artifact
    }

    pub fn primitive_artifact(&self) -> &str {
        &self.implementation_artifact
    }

    pub fn interface_fingerprint(&self) -> &str {
        &self.interface_fingerprint
    }
}

impl FactorBuildService {
    pub fn from_env() -> Result<Self, BuildError> {
        Ok(Self {
            settings: PostgresSettings::from_env().map_err(StorageError::Startup)?,
            artifact: executable_fingerprint()?,
        })
    }

    /// Build the exact parameter binding and verify READY on an independent reader.
    pub async fn build(
        &self,
        subject: &AuthenticatedSubject,
        factor: &PublishedFactor,
        overrides: &BTreeMap<String, FactorParameter>,
    ) -> Result<ReadyFactorBinding, BuildError> {
        factor.verify_original(&self.settings, subject).await?;
        build_factor(&self.settings, self.artifact, factor, overrides).await?;
        self.ready(subject, factor, overrides).await
    }

    /// 按发布原件和当前工件独立查回请求。读取不触发构建，未就绪时不交付证书。
    pub(crate) async fn observe(
        &self,
        subject: &AuthenticatedSubject,
        factor: &PublishedFactor,
        overrides: &BTreeMap<String, FactorParameter>,
    ) -> Result<(BuildState, PreparedBuild), BuildError> {
        factor.verify_original(&self.settings, subject).await?;
        let planned = PreparedBuild::new(self.artifact, factor, factor.source_text(), overrides)?;
        let state = crate::storage::read_build_state(&self.settings, &planned).await?;
        Ok((state, planned))
    }

    /// Read the original READY facts for exactly this published factor and request.
    pub async fn ready(
        &self,
        subject: &AuthenticatedSubject,
        factor: &PublishedFactor,
        overrides: &BTreeMap<String, FactorParameter>,
    ) -> Result<ReadyFactorBinding, BuildError> {
        factor.verify_original(&self.settings, subject).await?;
        let planned = PreparedBuild::new(self.artifact, factor, factor.source_text(), overrides)?;
        read_ready_factor(&self.settings, &planned).await
    }

    pub(crate) async fn ready_with_expression(
        &self,
        subject: &AuthenticatedSubject,
        factor: &PublishedFactor,
        overrides: &BTreeMap<String, FactorParameter>,
    ) -> Result<(ReadyFactorBinding, FactorExpr), BuildError> {
        factor.verify_original(&self.settings, subject).await?;
        let planned = PreparedBuild::new(self.artifact, factor, factor.source_text(), overrides)?;
        let ready = read_ready_factor(&self.settings, &planned).await?;
        Ok((ready, planned.expr))
    }
}

// Calculation and Operators are statically linked into the build artifact.
// The local file observation cannot establish a Runtime Generation.
pub(crate) fn executable_fingerprint() -> Result<&'static str, BuildError> {
    static EXECUTABLE: OnceLock<String> = OnceLock::new();
    if let Some(fingerprint) = EXECUTABLE.get() {
        return Ok(fingerprint);
    }
    let path = if cfg!(target_os = "linux") {
        std::path::PathBuf::from("/proc/self/exe")
    } else {
        std::env::current_exe().map_err(|_| BuildError::Unavailable)?
    };
    let mut binary = File::open(&path).map_err(|_| BuildError::Unavailable)?;
    let original = binary.metadata().map_err(|_| BuildError::Unavailable)?;
    if !original.is_file() || original.len() == 0 {
        return Err(BuildError::Unavailable);
    }
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 65536];
    let mut observed_len = 0_u64;
    loop {
        let count = binary
            .read(&mut buffer)
            .map_err(|_| BuildError::Unavailable)?;
        if count == 0 {
            break;
        }
        observed_len += count as u64;
        if observed_len > original.len() {
            return Err(BuildError::Unavailable);
        }
        hash.update(&buffer[..count]);
    }
    let final_file = binary.metadata().map_err(|_| BuildError::Unavailable)?;
    let path_file = std::fs::metadata(path).map_err(|_| BuildError::Unavailable)?;
    if observed_len != original.len()
        || !same_file(&original, &final_file)
        || !same_file(&original, &path_file)
    {
        return Err(BuildError::Unavailable);
    }
    let fingerprint: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let _ = EXECUTABLE.set(fingerprint);
    EXECUTABLE
        .get()
        .map(String::as_str)
        .ok_or(BuildError::Unavailable)
}

#[cfg(unix)]
fn same_file(left: &std::fs::Metadata, right: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;

    left.dev() == right.dev()
        && left.ino() == right.ino()
        && left.size() == right.size()
        && left.mtime() == right.mtime()
        && left.mtime_nsec() == right.mtime_nsec()
        && left.ctime() == right.ctime()
        && left.ctime_nsec() == right.ctime_nsec()
}

#[cfg(not(unix))]
fn same_file(_left: &std::fs::Metadata, _right: &std::fs::Metadata) -> bool {
    false
}

pub(crate) struct Record {
    pub(crate) payload: String,
    pub(crate) fingerprint: String,
}

impl Record {
    fn new(value: &Value, limit: usize) -> Result<Self, BuildError> {
        let bytes = encode_record(value, limit).map_err(|_| BuildError::Corrupt)?;
        let fingerprint = sha256_hex(&bytes);
        let payload = String::from_utf8(bytes).map_err(|_| BuildError::Corrupt)?;
        Ok(Self {
            payload,
            fingerprint,
        })
    }
}

pub(crate) enum DeclaredAsset {
    Standalone(FactorAsset),
    Macd(String),
    Bands(String),
    Donchian(String),
}

impl DeclaredAsset {
    pub(crate) fn read(name: &str, source: &str) -> Result<(Self, Value), BuildError> {
        if let Some(declaration) = donchian::declaration(name, source)? {
            return Ok((Self::Donchian(name.into()), declaration));
        }
        if let Some(declaration) = bbands::declaration(name, source)? {
            return Ok((Self::Bands(name.into()), declaration));
        }
        if let Some(declaration) = macd::declaration(name, source)? {
            return Ok((Self::Macd(name.into()), declaration));
        }
        let asset = FactorAsset::from_json(&format!("{name}.json"), source)
            .map_err(|_| BuildError::Corrupt)?;
        Ok((
            Self::Standalone(asset),
            parse_record(source.as_bytes(), SOURCE_LIMIT).map_err(|_| BuildError::Corrupt)?,
        ))
    }

    pub(crate) fn bound(
        &self,
        allowed: &BTreeSet<String>,
        overrides: &BTreeMap<String, FactorParameter>,
    ) -> Result<BoundFactorAsset, BuildError> {
        match self {
            Self::Standalone(asset) => bind_parameterized(asset, allowed, overrides),
            Self::Bands(name) => {
                BoundFactorAsset::from_group_member(&bbands::group(allowed, overrides)?, name)
                    .map_err(|_| BuildError::Corrupt)
            }
            Self::Donchian(name) => donchian::bind_member(name, allowed, overrides),
            Self::Macd(name) => macd::bind_member(name, allowed, overrides),
        }
    }
}

fn published_asset(
    factor: &PublishedFactor,
    source: &str,
) -> Result<(DeclaredAsset, Value), BuildError> {
    if source != factor.source_text()
        || source.len() > SOURCE_LIMIT
        || sha256_hex(source.as_bytes()) != factor.source_sha256()
    {
        return Err(BuildError::Corrupt);
    }
    DeclaredAsset::read(factor.asset_name(), source)
}

pub(crate) struct ParameterPreview {
    pub(crate) declarations: String,
    pub(crate) effective: Record,
    pub(crate) expression: FactorExpr,
    pub(crate) bound_asset: bool,
    pub(crate) expression_sha256: String,
    pub(crate) warmup_rows: u32,
}

impl ParameterPreview {
    pub(crate) fn certification_supported(&self) -> bool {
        supports_certification(&self.expression)
    }
}

/// 预检沿用发布时允许的行情字段。精确参数的认证和 READY 查询由构建入口独立执行。
pub(crate) fn preview_parameters(
    factor: &PublishedFactor,
    overrides: &BTreeMap<String, FactorParameter>,
) -> Result<ParameterPreview, BuildError> {
    let (asset, declaration) = published_asset(factor, factor.source_text())?;
    let (expr, effective) = bind(
        &asset,
        &declaration,
        &crate::factor_confirmation::publication_fields(),
        overrides,
    )
    .map_err(|error| match error {
        BuildError::UnsupportedCertification => BuildError::Corrupt,
        other => other,
    })?;
    if !expr.supports_single_series_events() || expr.inputs().is_empty() {
        return Err(BuildError::InvalidParameters);
    }
    // FactorAsset 已逐项校验声明，仅允许 type、default、minimum、maximum。
    // 不向调用方交付原资产、描述、定义或计算表达式。
    let declarations = declaration
        .get("parameters")
        .map(onlyalpha_json::compact_text)
        .unwrap_or_else(|| "{}".to_owned());
    let bound_asset = declaration.get("precision").is_some();
    Ok(ParameterPreview {
        declarations,
        effective: Record::new(&effective, PARAMETERS_LIMIT)?,
        bound_asset,
        expression_sha256: strategy_digest(&expr, bound_asset),
        warmup_rows: u32::try_from(expr.minimum_observations().saturating_sub(1))
            .map_err(|_| BuildError::InvalidParameters)?,
        expression: expr,
    })
}

pub(crate) struct PreparedBuild {
    ready: ReadyFactorBinding,
    pub(crate) requests_default: bool,
    pub(crate) request: Record,
    pub(crate) environment: String,
    pub(crate) program: Record,
    pub(crate) parameters: Record,
    pub(crate) certificate: Record,
    pub(crate) proof: Record,
    pub(crate) build_key: String,
    pub(crate) bound_asset: bool,
    default_expr: FactorExpr,
    expr: FactorExpr,
    suite: CaseSuite,
}

impl PreparedBuild {
    pub(crate) fn new(
        artifact: &str,
        factor: &PublishedFactor,
        source: &str,
        overrides: &BTreeMap<String, FactorParameter>,
    ) -> Result<Self, BuildError> {
        let (asset, declaration) = published_asset(factor, source)?;
        let allowed = crate::factor_confirmation::publication_fields();
        let (default_expr, defaults) = bind(&asset, &declaration, &allowed, &BTreeMap::new())?;
        let (expr, effective) = if overrides.is_empty() {
            (default_expr.clone(), defaults.clone())
        } else {
            bind(&asset, &declaration, &allowed, overrides)?
        };
        let suite = CaseSuite::for_expression(&expr)?;
        let request = Record::new(&requested_parameters(overrides)?, PARAMETERS_LIMIT)?;
        let parameters = Record::new(&effective, PARAMETERS_LIMIT)?;
        let environment = Record::new(
            &json!({
                "contract": "ONLYALPHA_FACTOR_BUILD_ENVIRONMENT_V1",
                "artifact": artifact,
            "artifact_observation": ARTIFACT_OBSERVATION,
                "numeric_policy": NUMERIC_POLICY,
                "operator_semantic_version": SEMANTIC_VERSION,
            }),
            RECORD_LIMIT,
        )?
        .fingerprint;
        let interface = json!({
            "contract": "ONLYALPHA_SINGLE_SERIES_FACTOR_INTERFACE_V1",
            "factor_set": declaration["factor_set"],
            "factor_set_version": declaration["factor_set_version"],
            "name": factor.asset_name(),
            "parameters": declaration.get("parameters").cloned().unwrap_or_else(|| json!({})),
            "inputs": default_expr.inputs(),
            "output": "SIGNAL",
        });
        let interface_fingerprint = Record::new(&interface, RECORD_LIMIT)?.fingerprint;
        let program = Record::new(
            &json!({
                "contract": "FACTOR_PROGRAM_CONTAINER_V1",
                "implementation": "ONLYALPHA_NATIVE_FACTOR_EXPR_V1",
                "source_sha256": factor.source_sha256(),
                "numeric_policy": NUMERIC_POLICY,
                "operator_semantic_version": SEMANTIC_VERSION,
                "interface_fingerprint": interface_fingerprint,
                "interface": interface,
                "builder_artifact": artifact,
                "primitive_artifact": artifact,
            "artifact_observation": ARTIFACT_OBSERVATION,
                "default_program": graph_record(&default_expr),
                "default_parameters": defaults,
            }),
            RECORD_LIMIT,
        )?;
        let suite_record = suite.record();
        let suite_fingerprint = Record::new(&suite_record, RECORD_LIMIT)?.fingerprint;
        let build_key = Record::new(
            &json!({
                "contract": "ONLYALPHA_NATIVE_FACTOR_BUILD_KEY_V1",
                "revision_fingerprint": factor.revision_fingerprint(),
                "program_fingerprint": program.fingerprint,
                "parameters_fingerprint": parameters.fingerprint,
                "build_environment_fingerprint": environment,
                "case_suite_fingerprint": suite_fingerprint,
            }),
            RECORD_LIMIT,
        )?
        .fingerprint;
        let proof = Record::new(
            &json!({
                "contract": "ONLYALPHA_NATIVE_FACTOR_CERTIFICATION_V1",
                "build_key": build_key,
                "revision_fingerprint": factor.revision_fingerprint(),
                "program_fingerprint": program.fingerprint,
                "parameters_fingerprint": parameters.fingerprint,
                "bound_program": graph_record(&expr),
                "case_suite_fingerprint": suite_fingerprint,
                "cases": suite_record,
            }),
            RECORD_LIMIT,
        )?;
        let certificate = Record::new(
            &json!({
                "contract": "FACTOR_PARAMETER_CERTIFICATE_V1",
                "revision_fingerprint": factor.revision_fingerprint(),
                "source_sha256": factor.source_sha256(),
                "program_fingerprint": program.fingerprint,
                "parameters_fingerprint": parameters.fingerprint,
                "numeric_policy": NUMERIC_POLICY,
                "certifier_artifact": artifact,
                "case_suite_fingerprint": suite_fingerprint,
                "bound_program": graph_record(&expr),
                "build_key": build_key,
                "proof_fingerprint": proof.fingerprint,
            }),
            RECORD_LIMIT,
        )?;
        let bound_asset = declaration.get("precision").is_some();
        let ready = ReadyFactorBinding {
            expression_sha256: strategy_digest(&expr, bound_asset),
            factor_id: factor.factor_id().to_owned(),
            revision_fingerprint: factor.revision_fingerprint().to_owned(),
            source_sha256: factor.source_sha256().to_owned(),
            program_fingerprint: program.fingerprint.clone(),
            parameters_fingerprint: parameters.fingerprint.clone(),
            certificate_fingerprint: certificate.fingerprint.clone(),
            proof_fingerprint: proof.fingerprint.clone(),
            requested_parameters_fingerprint: request.fingerprint.clone(),
            request_context: environment.clone(),
            implementation_artifact: artifact.to_owned(),
            interface_fingerprint,
        };
        Ok(Self {
            ready,
            requests_default: overrides.is_empty(),
            request,
            environment,
            program,
            parameters,
            certificate,
            proof,
            build_key,
            bound_asset,
            default_expr,
            expr,
            suite,
        })
    }

    pub(crate) fn certify(&self) -> Result<(), BuildError> {
        self.suite.certify(&self.expr)
    }

    pub(crate) fn verify_frozen_expression(
        &self,
        canonical: &str,
        fingerprint: &str,
    ) -> Result<(), BuildError> {
        if self.default_expr.canonical() != canonical
            || self.default_expr.fingerprint() != fingerprint
        {
            return Err(BuildError::Corrupt);
        }
        Ok(())
    }

    pub(crate) fn binding(&self) -> &ReadyFactorBinding {
        &self.ready
    }

    pub(crate) fn expression(&self) -> &FactorExpr {
        &self.expr
    }

    pub(crate) fn ready_for_context(&self, context: &str) -> ReadyFactorBinding {
        let mut ready = self.ready.clone();
        ready.request_context = context.to_owned();
        ready
    }
}

fn strategy_digest(expr: &FactorExpr, bound_asset: bool) -> String {
    if bound_asset {
        onlyalpha_runtime::trading::callback::FrozenFactor::bound_expression_sha256(expr)
    } else {
        sha256_hex(expr.canonical().as_bytes())
    }
}

pub(crate) fn bind(
    asset: &DeclaredAsset,
    declaration: &Value,
    allowed: &BTreeSet<String>,
    overrides: &BTreeMap<String, FactorParameter>,
) -> Result<(FactorExpr, Value), BuildError> {
    if declaration.get("precision").is_none() {
        if !overrides.is_empty() {
            return Err(BuildError::InvalidParameters);
        }
        let DeclaredAsset::Standalone(asset) = asset else {
            return Err(BuildError::Corrupt);
        };
        return asset
            .compile_with_allowed_fields(allowed)
            .map(|expr| (expr, json!({})))
            .map_err(|_| BuildError::UnsupportedCertification);
    }
    let bound = asset.bound(allowed, overrides)?;
    Ok((bound.expr().clone(), bound.record()["parameters"].clone()))
}

pub(crate) fn imports_true_range(asset: &FactorAsset) -> bool {
    asset.name() == "atr"
        && asset.factor_set() == "onlyalpha.talib.indicators"
        && asset.factor_set_version() == "1"
}

pub(crate) fn bind_parameterized(
    asset: &FactorAsset,
    allowed: &BTreeSet<String>,
    overrides: &BTreeMap<String, FactorParameter>,
) -> Result<BoundFactorAsset, BuildError> {
    let request =
        FactorBindingRequest::asset(asset.factor_set(), asset.factor_set_version(), asset.name())
            .with_parameters(overrides.clone());
    // 只解析发行资产中明确支持的依赖。导入原件、精度及参数一并进入绑定图身份。
    let dependencies = if imports_true_range(asset) {
        &[("trange.json", BAR_ASSETS[1].1)][..]
    } else {
        &[]
    };
    asset
        .bind_with_allowed_fields(&request, dependencies, allowed)
        .map_err(|_| {
            if overrides.is_empty() {
                BuildError::UnsupportedCertification
            } else {
                BuildError::InvalidParameters
            }
        })
}

fn requested_parameters(
    overrides: &BTreeMap<String, FactorParameter>,
) -> Result<Value, BuildError> {
    let mut requested = onlyalpha_json::Map::new();
    for (name, parameter) in overrides {
        let normalized = match parameter {
            FactorParameter::Integer(value) => json!(value),
            FactorParameter::Decimal(value) => {
                if value.as_bigint_and_scale().1.unsigned_abs() > MAX_INPUT_SCALE as u64
                    || value.digits() > MAX_INPUT_DIGITS
                {
                    return Err(BuildError::InvalidParameters);
                }
                json!(value.normalized().to_plain_string())
            }
        };
        requested.insert(name.clone(), normalized);
    }
    Ok(Value::Object(requested))
}

fn graph_record(expr: &FactorExpr) -> Value {
    json!({
        "canonical": expr.canonical(),
        "fingerprint": expr.fingerprint(),
        "inputs": expr.inputs(),
        "operators": expr.operator_ids(),
        "minimum_observations": expr.minimum_observations(),
    })
}

/// 比对原研究发布、证书列与证书正文。对外只交付有效参数，不能从证书带出表达式。
pub(crate) fn certificate_parameters(
    factor: &Value,
    authoring: &Value,
    [revision, program, source, parameters]: [&str; 4],
    certificate: &str,
    original: &str,
) -> Option<String> {
    let ready = &authoring["ready"];
    if factor["certificate"] != sha256_hex(certificate.as_bytes())
        || factor["revision"] != revision
        || factor["program"] != program
        || factor["parameters"] != parameters
        || authoring["factor"]["source_sha256"] != source
        || authoring["factor"]["revision_fingerprint"] != revision
        || ready["program_fingerprint"] != program
        || ready["parameters_fingerprint"] != parameters
        || sha256_hex(original.as_bytes()) != parameters
    {
        return None;
    }
    let proof = onlyalpha_json::parse_compact_record(certificate.as_bytes(), RECORD_LIMIT).ok()?;
    if proof["contract"] != "FACTOR_PARAMETER_CERTIFICATE_V1"
        || proof["revision_fingerprint"] != revision
        || proof["program_fingerprint"] != program
        || proof["source_sha256"] != source
        || proof["parameters_fingerprint"] != parameters
        || proof["numeric_policy"] != NUMERIC_POLICY
        || proof["proof_fingerprint"] != ready["proof_fingerprint"]
        || proof["certifier_artifact"] != authoring["execution_binding"]["artifact_sha256"]
        || proof["bound_program"]["fingerprint"] != factor["expression_fingerprint"]
        || proof["bound_program"]["canonical"] != factor["expression"]
    {
        return None;
    }
    let effective =
        onlyalpha_json::parse_compact_record(original.as_bytes(), PARAMETERS_LIMIT).ok()?;
    // 参数只有无符号整数和精确十进制文本。拒绝嵌套对象和任意文本。
    for value in effective.as_object()?.values() {
        if value.as_u64().is_some() {
            continue;
        }
        let text = value.as_str()?;
        if !text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-'))
            || text
                .parse::<onlyalpha_operators::algebra::Decimal>()
                .ok()?
                .normalized()
                .to_plain_string()
                != text
        {
            return None;
        }
    }
    Some(original.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn research_parameters_only_return_the_bound_certificate_values() {
        let source = include_str!("../examples/tb-lib/indicator/sma.json");
        let published = PublishedFactor::test_publication("sma", source);
        let plan =
            PreparedBuild::new(&"a".repeat(64), &published, source, &BTreeMap::new()).unwrap();
        let ready = plan.binding();
        let authoring = json!({
            "factor":crate::runtime_generation::research_factor_record(&published),
            "ready":{"program_fingerprint":ready.program_fingerprint(),
                "parameters_fingerprint":ready.parameters_fingerprint(),
                "proof_fingerprint":ready.proof_fingerprint()},
            "execution_binding":{"artifact_sha256":ready.builder_artifact()}
        });
        let factor = json!({
            "certificate":ready.certificate_fingerprint(),"revision":ready.revision_fingerprint(),
            "program":ready.program_fingerprint(),"parameters":ready.parameters_fingerprint(),
            "expression":plan.expression().canonical(),"expression_fingerprint":plan.expression().fingerprint()
        });
        let columns = [
            ready.revision_fingerprint(),
            ready.program_fingerprint(),
            ready.source_sha256(),
            ready.parameters_fingerprint(),
        ];
        let verify = |binding: &Value, row: [&str; 4], proof: &str, parameters: &str| {
            certificate_parameters(binding, &authoring, row, proof, parameters)
        };
        let proof = &plan.certificate.payload;
        let original = &plan.parameters.payload;
        // 请求未覆盖参数，仍须返回当时生效的默认周期，不能回传请求本身。
        assert_eq!(
            verify(&factor, columns, proof, original).as_deref(),
            Some(r#"{"period":30}"#)
        );
        assert!(verify(&factor, columns, proof, &plan.request.payload).is_none());
        assert!(verify(&factor, columns, &format!("{proof} "), original).is_none());
        for i in 0..4 {
            let mut changed = columns;
            changed[i] = "other";
            assert!(verify(&factor, changed, proof, original).is_none());
        }
        for key in [
            "revision",
            "program",
            "certificate",
            "parameters",
            "expression_fingerprint",
        ] {
            let mut other = factor.clone();
            other[key] = json!("0".repeat(64));
            assert!(verify(&other, columns, proof, original).is_none());
        }
    }
}
