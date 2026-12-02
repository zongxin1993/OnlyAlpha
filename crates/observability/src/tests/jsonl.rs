use super::*;
use std::sync::Mutex;

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn jsonl_preserves_exact_numbers_and_escapes_in_a_full_length_path() {
    let buffer = Buffer::default();
    let session = Session::new(Config::new(Mode::Detail, "coverage", 16), buffer.clone()).unwrap();
    let path = "\0".repeat(4096);
    tracing::dispatcher::with_default(session.dispatch(), || {
        tracing::event!(target: "onlyalpha.observability", tracing::Level::INFO,
            event_kind = "boundary", file_path = path.as_str(), actual_value = "沪市\n🌕",
            errno = i64::MIN, bytes = u64::MAX);
    });
    let receipt = session.close();
    assert!(receipt.shutdown_complete);
    assert_eq!(receipt.dropped_events, 0);

    let bytes = buffer.0.lock().unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let lines: Vec<_> = text.strip_suffix('\n').unwrap().split('\n').collect();
    assert_eq!(lines.len(), 2);
    let row: Value = serde_json::from_str(lines[1]).unwrap();
    let expected = format!(
        r#"{{"actual_value":"沪市\n🌕","bytes":18446744073709551615,"errno":-9223372036854775808,"event_kind":"boundary","file_path":"{}","mono_ns":{},"pid":{},"process_instance_id":"coverage","schema_version":1,"wall_time_unix_ns":{}}}"#,
        r"\u0000".repeat(4096),
        row["mono_ns"].as_u64().unwrap(),
        std::process::id(),
        row["wall_time_unix_ns"].as_u64().unwrap(),
    );
    assert_eq!(lines[1], expected);
}

#[test]
fn encoding_loss_is_reported_and_later_measurement_keeps_its_result() {
    let buffer = Buffer::default();
    let session = Session::new(Config::new(Mode::Detail, "loss", 16), buffer.clone()).unwrap();
    session
        .dispatch()
        .downcast_ref::<ObservationLayer>()
        .unwrap()
        .emit(json!({"event_kind":"oversized", "actual_value":"x".repeat(128 * 1024)}));

    let mut calls = 0;
    let result = tracing::dispatcher::with_default(session.dispatch(), || {
        crate::measure("test", "encode", crate::Correlation::default(), || {
            calls += 1;
            Err::<(), _>("ORIGINAL_ERROR")
        })
    });
    assert_eq!(calls, 1);
    assert_eq!(result, Err("ORIGINAL_ERROR"));

    let receipt = session.close();
    assert_eq!(receipt.dropped_events, 1);
    assert_eq!(receipt.io_errors, 0);
    assert!(!receipt.shutdown_complete);

    let bytes = buffer.0.lock().unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let rows: Vec<Value> = text
        .strip_suffix('\n')
        .unwrap()
        .split('\n')
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let kinds: Vec<_> = rows
        .iter()
        .map(|row| row["event_kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["session_start", "operation_start", "operation_end"]);
    assert_eq!(rows[2]["outcome"], "failed");
}
