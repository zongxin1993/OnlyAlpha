use onlyalpha_domain::{
    base::OnlyDomainModel, identifiers::OnlyInstrumentId, market::OnlyBar, time::OnlyTimestamp,
};
use onlyalpha_json::{Value, json, parse_record};
use onlyalpha_wasm_guest::frozen::{
    FrozenReader, Request, Result, digest, exact, field, pins, valid_sha,
};
use std::{collections::BTreeMap, ops::Range};

pub(crate) const COLUMNS: [&str; 22] = [
    "source_id",
    "data_version",
    "instrument",
    "minutes",
    "price_kind",
    "adjustment",
    "start_us",
    "end_us",
    "event_us",
    "visible_us",
    "closed",
    "revision",
    "price_precision",
    "quantity_precision",
    "open",
    "high",
    "low",
    "close",
    "volume",
    "quote_volume",
    "trade_count",
    "fact_id",
];

enum Input {
    Text {
        bytes: String,
        lines: Vec<Range<usize>>,
        jsonl: bool,
    },
    Parquet(crate::parquet::Rows),
}
pub struct Reader {
    input: Input,
    reference: Option<Vec<u8>>,
    skip: usize,
    source: String,
    version: String,
    instrument: OnlyInstrumentId,
    minutes: u16,
}
const MANIFEST_FIELDS: [&str; 8] = [
    "source_id",
    "data_version",
    "provider",
    "venue",
    "market",
    "calendar_fingerprint",
    "source_definition",
    "content_sha256",
];
impl FrozenReader for Reader {
    const PLUGIN: &'static str = "onlyalpha-data-source-local";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");
    fn profile(c: &Value) -> Result<Value> {
        if !exact(
            c,
            &[
                "schema_version",
                "objects",
                "source_manifest",
                "format",
                "instrument",
                "minutes",
                "start_ms",
                "end_ms",
            ],
        ) || c["schema_version"] != 1
            || !matches!(field(c, "format")?, "CSV" | "JSONL" | "PARQUET")
        {
            return Err("invalid local v1 configuration".into());
        }
        let manifest = &c["source_manifest"];
        let pins = pins(c)?;
        let attested = manifest.get("content_sha256").is_some();
        let fields = if attested {
            &MANIFEST_FIELDS[..]
        } else {
            &MANIFEST_FIELDS[..7]
        };
        if !exact(manifest, fields)
            || fields.iter().any(|k| field(manifest, k).is_err())
            || !valid_sha(field(manifest, "source_id")?)
            || !valid_sha(field(manifest, "calendar_fingerprint")?)
            || !pins.contains_key("file")
        {
            return Err("invalid local source manifest".into());
        }
        if attested {
            if pins.get("canonical_facts") != Some(&manifest["content_sha256"])
                || !pins
                    .keys()
                    .any(|k| k.starts_with("upstream_") && k.len() > 9)
                || pins
                    .keys()
                    .any(|k| k != "file" && k != "canonical_facts" && !k.starts_with("upstream_"))
            {
                return Err("missing attested conversion manifest".into());
            }
        } else if pins.len() != 1
            || manifest["provider"] != "LOCAL"
            || manifest["data_version"] != "ONLYALPHA_LOCAL_BAR@1"
            || manifest["source_id"]
                != digest(&json!([
                    "ONLYALPHA_LOCAL_BAR_SOURCE_V1",
                    manifest["venue"],
                    manifest["market"],
                    manifest["source_definition"]
                ]))?
        {
            return Err("unattested local source identity".into());
        }
        let q = file_scope(c)?;
        q.count()?;
        q.instrument
            .parse::<OnlyInstrumentId>()
            .map_err(|_| "invalid instrument")?;
        Ok(
            json!({"plugin_id":Self::PLUGIN,"version":Self::VERSION,"provider":"local","venue":manifest["venue"],
            "market":manifest["market"],"environment":"LOCAL","source_id":"local.market_data.file","normalizer":"local.bar.file",
            "historical_trade_minutes":[q.minutes],"frozen_scope":{"source_id":manifest["source_id"],
            "data_version":manifest["data_version"],"market":manifest["market"],"source_definition":manifest["source_definition"],
            "calendar_fingerprint":manifest["calendar_fingerprint"],"primary_object_role":"file"}}),
        )
    }
    fn open(
        c: &Value,
        q: &Request,
        mut objects: BTreeMap<String, Vec<u8>>,
    ) -> Result<(Self, Value)> {
        let entire = file_scope(c)?;
        let rows = entire.count()?;
        let stride = i64::from(entire.minutes) * 60_000;
        if q.instrument != entire.instrument
            || q.minutes != entire.minutes
            || q.start_ms < entire.start_ms
            || q.end_ms > entire.end_ms
            || (q.start_ms - entire.start_ms) % stride != 0
        {
            return Err("file request outside attested range".into());
        }
        let skip = ((q.start_ms - entire.start_ms) / stride) as usize;
        let reference = objects.remove("canonical_facts");
        if reference.as_ref().is_some_and(|r| r.len() != rows * 64) {
            return Err("canonical attestation row count".into());
        }
        let format = field(c, "format")?;
        let bytes = objects.remove("file").ok_or("missing file")?;
        let input = match format {
            "PARQUET" => Input::Parquet(crate::parquet::Rows::open(bytes, rows, skip, q.count()?)?),
            "CSV" | "JSONL" => {
                let text = String::from_utf8(bytes).map_err(|_| "invalid UTF-8")?;
                let jsonl = format == "JSONL";
                let mut lines = Vec::with_capacity(rows);
                for (i, line) in text.lines().enumerate() {
                    if !jsonl && i == 0 {
                        if csv(line)? != COLUMNS {
                            return Err("CSV schema mismatch".into());
                        }
                        continue;
                    }
                    if line.is_empty() || line.len() > 8192 || lines.len() >= rows {
                        return Err("file row limit".into());
                    }
                    let start = line.as_ptr() as usize - text.as_ptr() as usize;
                    lines.push(start..start + line.len());
                }
                if lines.len() != rows {
                    return Err("file row count mismatch".into());
                }
                Input::Text {
                    bytes: text,
                    lines,
                    jsonl,
                }
            }
            _ => return Err("unknown file format".into()),
        };
        let m = &c["source_manifest"];
        let provenance = json!({"source_id":m["source_id"],"data_version":m["data_version"],"provider":m["provider"],"venue":m["venue"],"market":m["market"],
            "normalizer_id":"local.bar.file","normalizer_version":"1","codec":format!("ONLYALPHA_LOCAL_BAR_{format}_V1"),
            "provider_schema":m["data_version"],"provider_event_type":"FROZEN_BAR_FILE","stream":format!("{}:{}m:file",q.instrument,q.minutes),
            "calendar_fingerprint":m["calendar_fingerprint"],"source_definition":m["source_definition"],"primary_object_role":"file",
            "clock":"EXPLICIT_UTC_MICROSECONDS","objects":c["objects"],"canonical_content_sha256":m["content_sha256"]});
        Ok((
            Self {
                input,
                reference,
                skip,
                source: field(m, "source_id")?.into(),
                version: field(m, "data_version")?.into(),
                instrument: q.instrument.parse().map_err(|_| "instrument")?,
                minutes: q.minutes,
            },
            provenance,
        ))
    }
    fn rows(&mut self, offset: usize, count: usize) -> Result<Vec<(String, OnlyBar)>> {
        let begin = self.skip + offset;
        let values = match &mut self.input {
            Input::Parquet(p) => p.next(count)?,
            Input::Text {
                bytes,
                lines,
                jsonl,
            } => lines[begin..begin + count]
                .iter()
                .map(|r| {
                    let line = &bytes[r.clone()];
                    if *jsonl {
                        parse_record(line.as_bytes(), 8192).map_err(|_| "invalid JSONL row".into())
                    } else {
                        let values = csv(line)?;
                        if values.len() != COLUMNS.len() {
                            return Err("CSV row width".into());
                        }
                        Ok(COLUMNS
                            .into_iter()
                            .zip(values.into_iter().map(Value::String))
                            .collect())
                    }
                })
                .collect::<Result<Vec<_>>>()?,
        };
        values
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let (id, bar) = self.bar(&row)?;
                if let Some(reference) = &self.reference {
                    let expected = &reference[(begin + i) * 64..(begin + i + 1) * 64];
                    let hex = |b: &[u8]| b.iter().map(|v| format!("{v:02x}")).collect::<String>();
                    if id != hex(&expected[..32])
                        || digest(&bar.to_record())? != hex(&expected[32..])
                    {
                        return Err("attested upstream Bar mismatch".into());
                    }
                } else if id
                    != digest(&json!([
                        "ONLYALPHA_LOCAL_BAR_FACT_V1",
                        self.source,
                        self.version,
                        bar.to_record()
                    ]))?
                {
                    return Err("local Bar identity mismatch".into());
                }
                Ok((id, bar))
            })
            .collect()
    }
}
fn file_scope(c: &Value) -> Result<Request> {
    Ok(Request {
        instrument: field(c, "instrument")?.into(),
        minutes: c["minutes"]
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .ok_or("invalid minutes")?,
        start_ms: c["start_ms"].as_i64().ok_or("invalid file start")?,
        end_ms: c["end_ms"].as_i64().ok_or("invalid file end")?,
    })
}
impl Reader {
    fn bar(&self, r: &Value) -> Result<(String, OnlyBar)> {
        if !exact(r, &COLUMNS)
            || field(r, "source_id")? != self.source
            || field(r, "data_version")? != self.version
            || field(r, "instrument")? != self.instrument.to_string()
            || field(r, "price_kind")? != "LAST"
            || field(r, "adjustment")? != "RAW"
            || field(r, "closed")? != "true"
            || !valid_sha(field(r, "fact_id")?)
        {
            return Err("invalid file row scope".into());
        }
        let integer =
            |k| -> Result<i64> { field(r, k)?.parse().map_err(|_| format!("invalid {k}")) };
        if integer("minutes")? != i64::from(self.minutes) {
            return Err("wrong period".into());
        }
        let clock = |k| {
            OnlyTimestamp::from_unix_micros(integer(k)?.into())
                .to_datetime_exact()
                .map_err(|_| format!("invalid {k}"))
        };
        let start = clock("start_us")?;
        let p = u8::try_from(integer("price_precision")?).map_err(|_| "price precision")?;
        let q = u8::try_from(integer("quantity_precision")?).map_err(|_| "quantity precision")?;
        let amount = |k, precision| -> Result<Value> {
            let text = field(r, k)?;
            if text.len() > 64
                || !text.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                || text.starts_with('.')
                || text.ends_with('.')
            {
                return Err(format!("invalid {k} decimal"));
            }
            let normalized = if text.contains('.') {
                text.trim_end_matches('0').trim_end_matches('.')
            } else {
                text
            };
            Ok(json!({"schema_version":1,"value":normalized,"precision":precision}))
        };
        let record = json!({"schema_version":1,"bar_type":{"schema_version":2,"instrument_id":self.instrument.to_record(),
            "semantic":{"schema_version":3,"formation":{"schema_version":1,"kind":"FIXED_DURATION","window_minutes":self.minutes,"stride_minutes":self.minutes,"alignment":"SESSION_START"},"price_type":"LAST","adjustment_policy":"RAW"}},
            "open":amount("open",p)?,"high":amount("high",p)?,"low":amount("low",p)?,"close":amount("close",p)?,"volume":amount("volume",q)?,
            "quote_volume":amount("quote_volume",p.checked_add(q).ok_or("quote precision")?)?,"trade_count":integer("trade_count")?,
            "turnover":null,"open_interest":null,"bar_start":start.to_string(),"bar_end":clock("end_us")?.to_string(),"ts_event":clock("event_us")?.to_string(),
            "ts_init":clock("visible_us")?.to_string(),"is_closed":true,"revision":integer("revision")?,"adjustment_type":"RAW",
            "trading_day":start.date().to_string(),"session_type":"CONTINUOUS"});
        Ok((
            field(r, "fact_id")?.into(),
            OnlyBar::from_record(&record).map_err(|_| "invalid domain Bar")?,
        ))
    }
}
// CSV V1 permits a quoted field and doubled quote but no embedded record separator.
fn csv(line: &str) -> Result<Vec<String>> {
    let mut fields = Vec::with_capacity(COLUMNS.len());
    let mut s = line;
    loop {
        let mut value = String::new();
        if let Some(tail) = s.strip_prefix('"') {
            s = tail;
            loop {
                let (part, tail) = s.split_once('"').ok_or("unterminated CSV quote")?;
                value.push_str(part);
                if let Some(after) = tail.strip_prefix('"') {
                    value.push('"');
                    s = after;
                } else {
                    s = tail;
                    break;
                }
            }
        } else {
            let end = s.find(',').unwrap_or(s.len());
            if s[..end].contains('"') {
                return Err("misplaced CSV quote".into());
            }
            value.push_str(&s[..end]);
            s = &s[end..];
        }
        if value.len() > 256 || fields.len() >= COLUMNS.len() {
            return Err("CSV field limit".into());
        }
        fields.push(value);
        if s.is_empty() {
            break;
        }
        s = s.strip_prefix(',').ok_or("CSV delimiter")?;
    }
    Ok(fields)
}

#[cfg(test)]
#[path = "tests/frozen.rs"]
mod tests;
