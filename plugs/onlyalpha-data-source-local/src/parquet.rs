//! Local Bar V1 Parquet schema: required flat fields and explicit logical types.
use super::frozen::COLUMNS;
use arrow_array::{
    Array, BooleanArray, Decimal128Array, Int64Array, StringArray, TimestampMicrosecondArray,
};
use arrow_schema::{DataType, TimeUnit};
use bytes::Bytes;
use onlyalpha_json::Value;
use onlyalpha_wasm_guest::frozen::Result;
use parquet::{
    arrow::arrow_reader::{
        ArrowReaderOptions, ParquetRecordBatchReader, ParquetRecordBatchReaderBuilder,
    },
    basic::Compression,
};

pub(super) struct Rows(ParquetRecordBatchReader);
impl Rows {
    pub(super) fn open(bytes: Vec<u8>, total: usize, offset: usize, count: usize) -> Result<Self> {
        let options = ArrowReaderOptions::new().with_skip_arrow_metadata(true);
        let builder =
            ParquetRecordBatchReaderBuilder::try_new_with_options(Bytes::from(bytes), options)
                .map_err(|_| "invalid Parquet file")?;
        let schema = builder.schema();
        if schema.fields().len() != COLUMNS.len()
            || builder.metadata().file_metadata().num_rows() != total as i64
            || builder.metadata().num_row_groups() > 1440
        {
            return Err("Parquet file shape".into());
        }
        let mut expanded = 0i64;
        for g in builder.metadata().row_groups() {
            if g.num_rows() <= 0
                || g.total_byte_size() <= 0
                || g.columns().iter().any(|c| {
                    c.compression() != Compression::UNCOMPRESSED || c.num_values() != g.num_rows()
                })
            {
                return Err("unsupported Parquet encoding".into());
            }
            expanded = expanded
                .checked_add(g.total_byte_size())
                .ok_or("Parquet size")?;
        }
        if expanded > 8 * 1024 * 1024 {
            return Err("Parquet decoded size".into());
        }
        for (i, (k, f)) in COLUMNS.iter().zip(schema.fields()).enumerate() {
            let matches = match i {
                6..=9 => {
                    matches!(f.data_type(),DataType::Timestamp(TimeUnit::Microsecond,Some(tz)) if tz.as_ref()=="+00:00" || tz.as_ref()=="UTC")
                }
                10 => *f.data_type() == DataType::Boolean,
                3 | 11..=13 | 20 => *f.data_type() == DataType::Int64,
                14..=18 => *f.data_type() == DataType::Decimal128(38, 8),
                19 => *f.data_type() == DataType::Decimal128(38, 16),
                _ => *f.data_type() == DataType::Utf8,
            };
            if f.name() != k || f.is_nullable() || !matches {
                return Err(format!("Parquet logical type or column {k}"));
            }
        }
        let reader = builder
            .with_offset(offset)
            .with_limit(count)
            .with_batch_size(8)
            .build()
            .map_err(|_| "Parquet reader")?;
        Ok(Self(reader))
    }
    pub(super) fn next(&mut self, count: usize) -> Result<Vec<Value>> {
        let batch = self
            .0
            .next()
            .ok_or("truncated Parquet")?
            .map_err(|_| "unreadable Parquet row group")?;
        if batch.num_rows() != count {
            return Err("Parquet batch row count".into());
        }
        (0..count)
            .map(|r| {
                let mut row = onlyalpha_json::Map::new();
                for (i, (k, col)) in COLUMNS.iter().zip(batch.columns()).enumerate() {
                    if col.is_null(r) {
                        return Err("null Parquet field".into());
                    }
                    macro_rules! value {
                        ($a:ty) => {
                            col.as_any()
                                .downcast_ref::<$a>()
                                .ok_or("Parquet logical type")?
                                .value(r)
                        };
                    }
                    let text = match i {
                        6..=9 => value!(TimestampMicrosecondArray).to_string(),
                        10 => value!(BooleanArray).to_string(),
                        3 | 11..=13 | 20 => value!(Int64Array).to_string(),
                        14..=19 => {
                            let n = value!(Decimal128Array);
                            if n < 0 {
                                return Err("negative Parquet amount".into());
                            }
                            let scale = if i == 19 { 16 } else { 8 };
                            let divisor = 10_i128.pow(scale);
                            format!(
                                "{}.{:0width$}",
                                n / divisor,
                                n % divisor,
                                width = scale as usize
                            )
                        }
                        _ => value!(StringArray).to_owned(),
                    };
                    row.insert((*k).into(), Value::String(text));
                }
                Ok(Value::Object(row))
            })
            .collect()
    }
}
