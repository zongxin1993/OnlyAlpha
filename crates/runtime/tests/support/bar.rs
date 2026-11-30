use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar, time::OnlyTimestamp};
use serde_json::{Value, json};
const BAR: &str = include_str!("bar.json");
pub fn bar(index: u64, price: &str) -> OnlyBar {
    let mut value: Value = serde_json::from_str::<Value>(BAR).unwrap();
    for f in ["open", "high", "low", "close"] {
        value[f]["value"] = json!(price);
    }
    for f in ["bar_start", "bar_end", "ts_event", "ts_init"] {
        let stamp = OnlyTimestamp::from_datetime(value[f].as_str().unwrap().parse().unwrap());
        value[f] = json!(
            OnlyTimestamp::from_unix_nanos(
                stamp.unix_nanos() + i64::try_from(index - 1).unwrap() * 60_000_000_000i64
            )
            .to_datetime_exact()
            .unwrap()
            .to_string()
        );
    }
    value["ts_init"] = value["ts_event"].clone();
    OnlyBar::from_record(&value).unwrap()
}
