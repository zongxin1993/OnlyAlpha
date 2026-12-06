use crate::industry::SW2021_LEVEL_ONE_COUNT;
use serde_json::{Value, json};

pub(crate) fn complete_taxonomy(mut examples: Vec<Value>) -> Vec<Value> {
    for number in 900_000..=999_999 {
        if examples.len() == SW2021_LEVEL_ONE_COUNT {
            break;
        }
        let index = format!("{number}.SI");
        let code = number.to_string();
        if examples.iter().any(|row| row[0] == index || row[4] == code) {
            continue;
        }
        examples.push(json!([
            index,
            format!("模拟行业{number}"),
            "0",
            "L1",
            code,
            "1",
            "SW"
        ]));
    }
    assert_eq!(examples.len(), SW2021_LEVEL_ONE_COUNT);
    examples
}
