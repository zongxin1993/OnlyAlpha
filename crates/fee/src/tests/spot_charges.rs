use super::{spot_budget, spot_charges};
use serde_json::{Value, json};

fn asset(code: &str) -> Value {
    json!({"schema_version":1,"code":code,"precision":3,"currency_type":"CRYPTO"})
}

fn money(code: &str, amount: &str) -> Value {
    json!({"schema_version":1,"currency":asset(code),"amount":amount})
}

#[test]
fn fees_keep_their_actual_assets_and_use_one_cumulative_ceiling() {
    let credit = asset("BTC");
    let budget = spot_budget(
        &json!([{"maximum":money("BNB","0.003"),"from_credit":false}]),
        &credit,
    )
    .unwrap();
    let charges = |amount| json!([{"amount":money("BNB",amount),"from_credit":false}]);
    let (_, first) = spot_charges(&budget, &json!({}), &charges("0.001"), &credit).unwrap();
    let (applied, total) = spot_charges(&budget, &first, &charges("0.002"), &credit).unwrap();
    assert_eq!(applied, charges("0.002"));
    assert_eq!(total, json!({"BNB":"0.003"}));
    assert!(spot_charges(&budget, &total, &charges("0.001"), &credit).is_err());
    assert!(spot_charges(&budget, &total, &Value::Null, &credit).is_err());
    let (applied, totals) = spot_charges(&budget, &total, &json!([]), &credit).unwrap();
    assert_eq!(applied, json!([]));
    assert_eq!(totals, total);
}
