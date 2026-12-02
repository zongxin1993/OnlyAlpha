use super::{OnlyBar, OnlyBarFormation};
use crate::{base::OnlyDomainModel, errors::OnlyDomainError, numeric::OnlyDecimal};
use onlyalpha_json::{JsonError, JsonLimits, Value, check_encoding_limits, encode, parse_value};

pub(super) const BAR_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: 8 * 1024 * 1024,
    max_output_bytes: 8 * 1024 * 1024,
    max_depth: 64,
    max_nodes: 262_144,
    max_object_members: 65_536,
    max_errors: 4,
    max_number_bytes: 4096,
    max_abs_exponent: Some(4096),
};

fn serialization(error: JsonError) -> OnlyDomainError {
    OnlyDomainError::Serialization(error.to_string())
}

pub(super) fn read(input: &str) -> Result<OnlyBar, OnlyDomainError> {
    read_with_limits(input, &BAR_LIMITS)
}

pub(super) fn read_with_limits(
    input: &str,
    limits: &JsonLimits,
) -> Result<OnlyBar, OnlyDomainError> {
    let record = parse_value(input.as_bytes(), limits).map_err(serialization)?;
    #[cfg(not(target_arch = "wasm32"))]
    validate_schema(&record, limits).map_err(serialization)?;
    let bar = OnlyBar::from_record(&record)?;
    // 领域构造会规范化时间与数值表示，以实际写出记录核对限额。
    bar.to_record_with_limits(limits)?;
    Ok(bar)
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_schema(record: &Value, limits: &JsonLimits) -> Result<(), JsonError> {
    use onlyalpha_json::{SchemaCatalog, SchemaLimits, SchemaResource};
    use std::sync::OnceLock;

    const BAR: SchemaResource<'_> = SchemaResource {
        id: "urn:onlyalpha:json:domain:bar:1",
        json: include_str!("../../../contracts/json/domain/bar.schema.json"),
    };
    const SCHEMA_LIMITS: SchemaLimits = SchemaLimits {
        document: JsonLimits {
            max_input_bytes: 32 * 1024,
            ..BAR_LIMITS
        },
        max_resources: 1,
        max_total_bytes: 32 * 1024,
        max_regex_bytes: 64 * 1024,
        max_regex_backtracks: 10_000,
    };
    static CATALOG: OnceLock<Result<SchemaCatalog, JsonError>> = OnceLock::new();

    CATALOG
        .get_or_init(|| SchemaCatalog::compile(&[BAR], &SCHEMA_LIMITS))
        .as_ref()
        .map_err(Clone::clone)?
        .validate(BAR.id, record, limits)
}

pub(super) fn write(bar: &OnlyBar) -> Result<String, OnlyDomainError> {
    let record = record_after_numeric_check(bar, &BAR_LIMITS)?;
    let bytes = encode(&record, &BAR_LIMITS).map_err(serialization)?;
    String::from_utf8(bytes).map_err(|_| serialization(JsonError::Unavailable))
}

impl OnlyBar {
    /// 生成受指定结构与编码限额约束的 v1 记录，可用于组合更大的记录。
    pub fn to_record_with_limits(&self, limits: &JsonLimits) -> Result<Value, OnlyDomainError> {
        let record = record_after_numeric_check(self, limits)?;
        check_encoding_limits(&record, limits).map_err(serialization)?;
        Ok(record)
    }
}

fn record_after_numeric_check(
    bar: &OnlyBar,
    limits: &JsonLimits,
) -> Result<Value, OnlyDomainError> {
    check_numeric_budget(bar, limits).map_err(serialization)?;
    Ok(bar.to_record())
}

pub(super) fn check_numeric_budget(bar: &OnlyBar, limits: &JsonLimits) -> Result<(), JsonError> {
    let (formation_integers, formation_decimal) = match bar.bar_type().semantic().formation() {
        OnlyBarFormation::FixedDuration(value) => (
            [Some(value.window_minutes()), Some(value.stride_minutes())],
            None,
        ),
        OnlyBarFormation::CalendarPeriod(value) => ([Some(value.count()), None], None),
        OnlyBarFormation::TickCount(value) => ([Some(value.count()), None], None),
        OnlyBarFormation::Volume(value) => ([None, None], Some(value.quantity())),
        OnlyBarFormation::Value(value) => ([None, None], Some(value.value())),
    };
    let integers = [Some(bar.revision()), bar.trade_count().as_ref()]
        .into_iter()
        .chain(formation_integers)
        .flatten();
    let decimals = [
        Some(bar.open().value()),
        Some(bar.high().value()),
        Some(bar.low().value()),
        Some(bar.close().value()),
        Some(bar.volume().value()),
        bar.quote_volume().as_ref().map(|value| value.value()),
        bar.open_interest().as_ref().map(|value| value.value()),
        bar.turnover().as_ref().map(|value| value.amount()),
        formation_decimal,
    ]
    .into_iter()
    .flatten();

    // 每个十进制数字最多提供四位二进制位。符号、小数点和指数由精确编码检查。
    let digit_floor =
        |bits: u64| usize::try_from(bits.div_ceil(4).max(1)).map_err(|_| JsonError::ResourceLimit);
    let mut remaining = limits.max_output_bytes;
    for integer in integers {
        let digits = digit_floor(integer.bits())?;
        if digits > limits.max_number_bytes {
            return Err(JsonError::ResourceLimit);
        }
        remaining = remaining
            .checked_sub(digits)
            .ok_or(JsonError::ResourceLimit)?;
    }
    for bits in decimals.map(OnlyDecimal::coefficient_bits) {
        remaining = remaining
            .checked_sub(digit_floor(bits)?)
            .ok_or(JsonError::ResourceLimit)?;
    }
    Ok(())
}
