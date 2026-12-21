//! Only a decision made by the frozen computation can terminate an Attempt.
//! Loading originals, verifying a reply and allocating memory are separate.
use super::Error;
use onlyalpha_json::{Value, json};
use onlyalpha_runtime::{
    Error as RuntimeError, TradingRunError,
    trading::backtest::{BacktestFinishError, CompletionError, PlaybackLimit},
};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Create,
    Source,
    Processing,
    Consumption,
    Finish,
    Encode,
}

impl Stage {
    fn code(self) -> &'static str {
        match self {
            Self::Create => "CREATE",
            Self::Source => "EVENT_SOURCE",
            Self::Processing => "EVENT_PROCESSING",
            Self::Consumption => "EVENT_CONSUMPTION",
            Self::Finish => "FINISH",
            Self::Encode => "ENCODE",
        }
    }
}

pub(crate) enum ComputationFailure {
    Original(Error),
    Binding(RuntimeError),
    Unavailable(RuntimeError),
    Unproven(Stage, RuntimeError),
    Verification(RuntimeError),
    InvalidBaselineQuote { code: String, source: RuntimeError },
    Decision(Stage, &'static str),
    Resource(Stage, PlaybackLimit, usize),
    ValidationEncoding(onlyalpha_json::JsonError),
}

// The local cause may contain provider or input details. Neither diagnostics
// nor the rejection envelope should interpolate that text.
impl fmt::Display for ComputationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Original(_) => f.write_str("ORIGINAL"),
            Self::Binding(_) => f.write_str("BINDING"),
            Self::Unavailable(_) => f.write_str("UNAVAILABLE"),
            Self::Unproven(stage, _) => write!(f, "UNPROVEN {}", stage.code()),
            Self::Verification(_) => f.write_str("VERIFICATION"),
            Self::InvalidBaselineQuote { .. } => f.write_str("INVALID_BASELINE_QUOTE"),
            Self::Decision(stage, _) => write!(f, "EXECUTION_REJECTED {}", stage.code()),
            Self::Resource(stage, ..) => write!(f, "RESOURCE_LIMIT {}", stage.code()),
            Self::ValidationEncoding(_) => f.write_str("VALIDATION_ENCODING"),
        }
    }
}

impl fmt::Debug for ComputationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for ComputationFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Original(error) => Some(error),
            Self::Binding(error)
            | Self::Unavailable(error)
            | Self::Unproven(_, error)
            | Self::Verification(error) => Some(error),
            Self::InvalidBaselineQuote { source, .. } => Some(source),
            Self::ValidationEncoding(error) => Some(error),
            Self::Decision(..) | Self::Resource(..) => None,
        }
    }
}

impl From<Error> for ComputationFailure {
    fn from(error: Error) -> Self {
        Self::Original(error)
    }
}

impl ComputationFailure {
    pub(super) fn run(failure: TradingRunError) -> Self {
        match failure {
            TradingRunError::Source(error) => Self::execution(Stage::Source, error),
            TradingRunError::Processing { error, .. } => Self::execution(Stage::Processing, error),
            TradingRunError::Consumption { error, .. } => {
                Self::execution(Stage::Consumption, error)
            }
        }
    }

    pub(super) fn execution(stage: Stage, error: RuntimeError) -> Self {
        if let Some(limit) = PlaybackLimit::from_execution(&error) {
            return Self::Resource(stage, limit, limit.maximum());
        }
        match (stage, error.0.as_str()) {
            (Stage::Processing, "CALLBACK_CONTRACT_ORDER_UNSUPPORTED") => {
                Self::Decision(stage, "CALLBACK_CONTRACT_ORDER_UNSUPPORTED")
            }
            (Stage::Processing, "BACKTEST_REPLAY_BACKTEST_BASE_QUANTITY_REQUIRED") => {
                Self::Decision(stage, "BACKTEST_BASE_QUANTITY_REQUIRED")
            }
            _ => Self::Unproven(stage, error),
        }
    }

    pub(super) fn finish(error: BacktestFinishError) -> Self {
        match error {
            BacktestFinishError::Execution(error) => Self::execution(Stage::Finish, error),
            BacktestFinishError::InvalidBaselineQuote { code, source } => {
                Self::InvalidBaselineQuote { code, source }
            }
        }
    }

    pub(in super::super) fn encode(error: CompletionError) -> Self {
        match error {
            CompletionError::Limit { limit, maximum } => {
                Self::Resource(Stage::Encode, limit, maximum)
            }
            CompletionError::Evidence(error) => Self::Unproven(Stage::Encode, error),
        }
    }

    pub(crate) fn rejection(&self) -> Option<Value> {
        let (stage, code) = match *self {
            Self::Decision(stage, code) => (stage, code),
            Self::InvalidBaselineQuote { ref code, .. } => match code.as_str() {
                "SPOT_SIMULATION_NOTIONAL" | "SPOT_SIMULATION_MIN_NOTIONAL" => {
                    (Stage::Finish, code.as_str())
                }
                _ => return None,
            },
            Self::Resource(stage, limit, maximum) => {
                let (resource, unit) = match limit {
                    PlaybackLimit::OrderCommandBytes => ("ORDER_COMMAND", "BYTES"),
                    PlaybackLimit::BindingBytes => ("EXECUTION_BINDING", "BYTES"),
                    PlaybackLimit::DiagnosticBytes => ("COMPLETION", "BYTES"),
                    PlaybackLimit::CompletionDepth => ("COMPLETION", "CONTAINER_DEPTH"),
                    PlaybackLimit::CompletionMembers => ("COMPLETION_OBJECT", "MEMBERS"),
                };
                return Some(json!({
                    "category":"RESOURCE_LIMIT", "stage":stage.code(), "resource":resource,
                    "unit":unit, "maximum":maximum, "measurement":"LOWER_BOUND",
                    "required":maximum.checked_add(1)?,
                }));
            }
            _ => return None,
        };
        Some(json!({
            "category":"EXECUTION_REJECTED", "stage":stage.code(), "code":code,
        }))
    }
}

// Only the installation probe uses the public Generation error vocabulary.
impl From<ComputationFailure> for Error {
    fn from(error: ComputationFailure) -> Self {
        match error {
            ComputationFailure::Original(error) => error,
            ComputationFailure::Binding(_) => Self::WorkBindingConflict,
            ComputationFailure::Unavailable(_) => Self::Unavailable,
            ComputationFailure::Verification(_) => Self::Corrupt,
            ComputationFailure::Resource(..) => Self::Limit,
            ComputationFailure::ValidationEncoding(_) => Self::Invalid,
            ComputationFailure::Decision(..)
            | ComputationFailure::InvalidBaselineQuote { .. }
            | ComputationFailure::Unproven(..) => Self::RuleExecution,
        }
    }
}
