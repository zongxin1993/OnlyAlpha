use super::{
    ExpectedFunc, ExpectedType, T_LIST_READONLY_POSITION, T_LIST_STRING, T_OPT_STRING,
    T_ORDER_SIDE, T_PLUGIN_ERROR, T_READONLY_POSITION, T_S64, T_STRING,
};

pub(crate) const CALLBACK_INTERFACE: &str = "onlyalpha:strategy/callback@2.0.0";

static SCHEDULE: ExpectedType =
    ExpectedType::Enum(&["instrument-bar-close", "portfolio-weekly-close"]);
static DECLARATION: ExpectedType = ExpectedType::Record(&[
    ("schedule", &SCHEDULE),
    ("required-factors", &T_LIST_STRING),
]);

static DECISION_TIME: ExpectedType = ExpectedType::Record(&[
    ("as-of", &T_S64),
    ("visible-until", &T_S64),
    ("calendar-version", &T_STRING),
]);
static PARAMETER: ExpectedType =
    ExpectedType::Variant(&[("integer", Some(&T_S64)), ("decimal", Some(&T_STRING))]);
static NAMED_PARAMETER: ExpectedType =
    ExpectedType::Record(&[("name", &T_STRING), ("value", &PARAMETER)]);
static PARAMETERS: ExpectedType = ExpectedType::List(&NAMED_PARAMETER);

static MISSING_FACTOR: ExpectedType =
    ExpectedType::Enum(&["warmup", "missing-observation", "missing-input"]);
static FACTOR_VALUE: ExpectedType = ExpectedType::Variant(&[
    ("value", Some(&T_STRING)),
    ("missing", Some(&MISSING_FACTOR)),
]);
static NAMED_FACTOR: ExpectedType =
    ExpectedType::Record(&[("name", &T_STRING), ("value", &FACTOR_VALUE)]);
static FACTORS: ExpectedType = ExpectedType::List(&NAMED_FACTOR);

static ACCOUNT: ExpectedType = ExpectedType::Record(&[
    ("timestamp-ns", &T_S64),
    ("cash-available", &T_STRING),
    ("total-equity", &T_STRING),
]);
static OPEN_ORDER_STATUS: ExpectedType = ExpectedType::Enum(&[
    "created",
    "submitted",
    "accepted",
    "partially-filled",
    "pending-cancel",
    "unknown",
]);
static OPEN_ORDER: ExpectedType = ExpectedType::Record(&[
    ("request-id", &T_STRING),
    ("instrument-id", &T_STRING),
    ("side", &T_ORDER_SIDE),
    ("status", &OPEN_ORDER_STATUS),
    ("filled-quantity", &T_STRING),
    ("remaining-quantity", &T_OPT_STRING),
]);
static OPEN_ORDERS: ExpectedType = ExpectedType::List(&OPEN_ORDER);
static POSITION_OPTION: ExpectedType = ExpectedType::Option(&T_READONLY_POSITION);
static INSTRUMENT_CONTEXT: ExpectedType = ExpectedType::Record(&[
    ("time", &DECISION_TIME),
    ("instrument-id", &T_STRING),
    ("factors", &FACTORS),
    ("position", &POSITION_OPTION),
    ("open-orders", &OPEN_ORDERS),
    ("account", &ACCOUNT),
    ("params", &PARAMETERS),
]);
static CANDIDATE: ExpectedType =
    ExpectedType::Record(&[("instrument-id", &T_STRING), ("factors", &FACTORS)]);
static CANDIDATES: ExpectedType = ExpectedType::List(&CANDIDATE);
static PORTFOLIO_CONTEXT: ExpectedType = ExpectedType::Record(&[
    ("time", &DECISION_TIME),
    ("candidates", &CANDIDATES),
    ("positions", &T_LIST_READONLY_POSITION),
    ("open-orders", &OPEN_ORDERS),
    ("allocatable-equity", &T_STRING),
    ("account", &ACCOUNT),
    ("params", &PARAMETERS),
]);

static TARGET_QUANTITY: ExpectedType =
    ExpectedType::Record(&[("quantity", &T_STRING), ("reason", &T_STRING)]);
static INSTRUMENT_DECISION: ExpectedType = ExpectedType::Variant(&[
    ("hold", Some(&T_STRING)),
    ("target-quantity", Some(&TARGET_QUANTITY)),
]);
static RESULT_INSTRUMENT: ExpectedType = ExpectedType::Result {
    ok: Some(&INSTRUMENT_DECISION),
    err: Some(&T_PLUGIN_ERROR),
};
static TARGET_WEIGHT: ExpectedType =
    ExpectedType::Record(&[("instrument-id", &T_STRING), ("weight", &T_STRING)]);
static WEIGHTS: ExpectedType = ExpectedType::List(&TARGET_WEIGHT);
static TARGET_WEIGHTS: ExpectedType =
    ExpectedType::Record(&[("weights", &WEIGHTS), ("reason", &T_STRING)]);
static PORTFOLIO_DECISION: ExpectedType = ExpectedType::Variant(&[
    ("hold", Some(&T_STRING)),
    ("target-weights-unlisted-zero", Some(&TARGET_WEIGHTS)),
]);
static RESULT_PORTFOLIO: ExpectedType = ExpectedType::Result {
    ok: Some(&PORTFOLIO_DECISION),
    err: Some(&T_PLUGIN_ERROR),
};

pub(super) static CALLBACK_SIGNATURES: &[ExpectedFunc] = &[
    ExpectedFunc {
        name: "metadata",
        params: &[],
        result: &DECLARATION,
    },
    ExpectedFunc {
        name: "on-bar",
        params: &[("context", &INSTRUMENT_CONTEXT)],
        result: &RESULT_INSTRUMENT,
    },
    ExpectedFunc {
        name: "on-rebalance",
        params: &[("context", &PORTFOLIO_CONTEXT)],
        result: &RESULT_PORTFOLIO,
    },
];
