//! Parquet storage for the fixed Dataset V2 Arrow schema.

use std::{fs::File, sync::Arc};

use arrow_array::{
    Array, ArrayRef, BooleanArray, Date32Array, Decimal128Array, Int32Array, Int64Array,
    RecordBatch, StringArray,
};
use arrow_schema::{DataType, Field, Schema};
use bigdecimal::BigDecimal;
use onlyalpha_domain::time::{OnlyTimestamp, OnlyUtcDateTime};
use onlyalpha_json::{Value, json};
use parquet::{
    arrow::{ArrowWriter, arrow_reader::ParquetRecordBatchReaderBuilder},
    basic::Compression,
    file::properties::WriterProperties,
};

use super::{
    DatasetError as Error, MAX_ROWS, Result,
    record::{COLUMNS, decimal, integer, nanos, text},
};

const DAY_NS: i64 = 86_400_000_000_000;

fn arrow_schema() -> Arc<Schema> {
    Arc::new(Schema::new(
        COLUMNS
            .iter()
            .map(|&(name, kind, nullable, _)| {
                let data_type = match kind {
                    "utf8" => DataType::Utf8,
                    "int64" => DataType::Int64,
                    "int32" => DataType::Int32,
                    "date32" => DataType::Date32,
                    "bool" => DataType::Boolean,
                    "decimal128(38,18)" => DataType::Decimal128(38, 18),
                    _ => unreachable!("fixed Dataset V2 schema"),
                };
                Field::new(name, data_type, nullable)
            })
            .collect::<Vec<_>>(),
    ))
}

fn date_days(value: &Value) -> Result<i32> {
    let day: OnlyUtcDateTime = format!("{}T00:00:00Z", text(value)?)
        .parse()
        .map_err(|_| Error::Corrupt)?;
    i32::try_from(nanos(day)? / DAY_NS).map_err(|_| Error::Corrupt)
}

fn date_text(days: i32) -> Result<String> {
    let date = OnlyTimestamp::from_unix_nanos((i128::from(days) * i128::from(DAY_NS)).into())
        .to_datetime_exact()
        .map_err(|_| Error::Corrupt)?;
    Ok(date.date().to_string())
}

fn optional<T>(
    rows: &[Value],
    name: &str,
    nullable: bool,
    get: impl Fn(&Value) -> Result<T>,
) -> Result<Vec<Option<T>>> {
    rows.iter()
        .map(|row| {
            if nullable && row[name].is_null() {
                Ok(None)
            } else {
                get(&row[name]).map(Some)
            }
        })
        .collect()
}

pub(super) fn write(file: &File, rows: &[Value]) -> Result<()> {
    let mut columns: Vec<ArrayRef> = Vec::with_capacity(COLUMNS.len());
    for &(name, kind, nullable, _) in COLUMNS {
        let column: ArrayRef = match kind {
            "utf8" => {
                let items = rows
                    .iter()
                    .map(|row| {
                        let value = &row[name];
                        if nullable && value.is_null() {
                            Ok(None)
                        } else {
                            text(value).map(Some)
                        }
                    })
                    .collect::<Result<Vec<_>>>()?;
                Arc::new(StringArray::from(items))
            }
            "int64" => Arc::new(Int64Array::from(optional(rows, name, nullable, integer)?)),
            "int32" => Arc::new(Int32Array::from(optional(rows, name, nullable, |v| {
                i32::try_from(integer(v)?).map_err(|_| Error::Corrupt)
            })?)),
            "bool" => Arc::new(BooleanArray::from(optional(rows, name, nullable, |v| {
                v.as_bool().ok_or(Error::Corrupt)
            })?)),
            "date32" => Arc::new(Date32Array::from(optional(
                rows, name, nullable, date_days,
            )?)),
            "decimal128(38,18)" => Arc::new(
                Decimal128Array::from(optional(rows, name, nullable, |v| {
                    let integer = decimal(v, 18)?.as_bigint_and_exponent().0;
                    integer
                        .to_string()
                        .parse::<i128>()
                        .map_err(|_| Error::Corrupt)
                })?)
                .with_precision_and_scale(38, 18)
                .map_err(|_| Error::Corrupt)?,
            ),
            _ => unreachable!("fixed Dataset V2 schema"),
        };
        columns.push(column);
    }
    let schema = arrow_schema();
    let batch = RecordBatch::try_new(schema.clone(), columns).map_err(|_| Error::Corrupt)?;
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(Default::default()))
        .build();
    let mut writer =
        ArrowWriter::try_new(file, schema, Some(props)).map_err(|_| Error::Unavailable)?;
    writer.write(&batch).map_err(|_| Error::Unavailable)?;
    writer.close().map_err(|_| Error::Unavailable)?;
    file.sync_all().map_err(|_| Error::Unavailable)
}

pub(super) fn read(file: File, max_bytes: u64, expected_count: usize) -> Result<Vec<Value>> {
    if file.metadata().map_err(|_| Error::Unavailable)?.len() > max_bytes {
        return Err(Error::BudgetExceeded);
    }
    let builder = ParquetRecordBatchReaderBuilder::try_new(file).map_err(|_| Error::Corrupt)?;
    let count = usize::try_from(builder.metadata().file_metadata().num_rows())
        .map_err(|_| Error::Corrupt)?;
    if count > MAX_ROWS {
        return Err(Error::BudgetExceeded);
    }
    if count != expected_count || builder.schema().as_ref() != arrow_schema().as_ref() {
        return Err(Error::Corrupt);
    }
    let logical_bytes =
        builder
            .metadata()
            .row_groups()
            .iter()
            .try_fold(0_u64, |total, group| {
                let size = u64::try_from(group.total_byte_size()).map_err(|_| Error::Corrupt)?;
                total.checked_add(size).ok_or(Error::BudgetExceeded)
            })?;
    if logical_bytes > max_bytes {
        return Err(Error::BudgetExceeded);
    }
    let reader = builder
        .with_batch_size(1024)
        .build()
        .map_err(|_| Error::Corrupt)?;
    let mut rows = Vec::with_capacity(count);
    for batch in reader {
        let batch = batch.map_err(|_| Error::Corrupt)?;
        if rows
            .len()
            .checked_add(batch.num_rows())
            .is_none_or(|size| size > count)
        {
            return Err(Error::Corrupt);
        }
        for index in 0..batch.num_rows() {
            let mut row = json!({});
            for (column, &(name, kind, nullable, _)) in COLUMNS.iter().enumerate() {
                let array = batch.column(column);
                if array.is_null(index) {
                    if !nullable {
                        return Err(Error::Corrupt);
                    }
                    row[name] = Value::Null;
                    continue;
                }
                macro_rules! get {
                    ($array:ty) => {
                        array
                            .as_any()
                            .downcast_ref::<$array>()
                            .ok_or(Error::Corrupt)?
                            .value(index)
                    };
                }
                row[name] = match kind {
                    "utf8" => json!(get!(StringArray)),
                    "int64" => json!(get!(Int64Array)),
                    "int32" => json!(get!(Int32Array)),
                    "bool" => json!(get!(BooleanArray)),
                    "date32" => json!(date_text(get!(Date32Array))?),
                    "decimal128(38,18)" => {
                        json!(BigDecimal::new(get!(Decimal128Array).into(), 18).to_string())
                    }
                    _ => unreachable!("fixed Dataset V2 schema"),
                };
            }
            rows.push(row);
        }
    }
    if rows.len() != count {
        return Err(Error::Corrupt);
    }
    Ok(rows)
}
