use crate::frozen::Request;

#[test]
fn minute_window_checks_stride_count_and_overflow() {
    let mut request = Request {
        instrument: "BTCUSDT.BINANCE".into(),
        minutes: 1,
        start_ms: 60_000,
        end_ms: 120_000,
    };
    assert_eq!(request.count(), Ok(1));
    request.end_ms = request.start_ms + 1_440 * 60_000;
    assert_eq!(request.count(), Ok(1_440));
    request.end_ms += 60_000;
    assert_eq!(request.count().unwrap_err(), "window row limit");
    request.end_ms = request.start_ms + 60_001;
    assert_eq!(
        request.count().unwrap_err(),
        "invalid frozen history request"
    );
    request.end_ms -= 1;
    request.minutes = 0;
    assert_eq!(
        request.count().unwrap_err(),
        "invalid frozen history request"
    );
    request.minutes = 1;
    request.start_ms = i64::MIN;
    assert_eq!(request.count().unwrap_err(), "window overflow");
}
