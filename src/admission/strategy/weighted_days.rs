// Binance 现货 2026-12-03 至 05 的官方分钟柱，使用受控的零手续费和整单限价模型。
#[test]
fn official_three_day_threshold_spot() {
    check_positive_signals_spot(
        crate::worker::minute::calculation::official_history::bind_threshold,
    );
}

#[test]
fn official_three_day_price_signals_spot() {
    check_positive_signals_spot(
        crate::worker::minute::calculation::official_history::bind_price_signals,
    );
}

#[test]
fn official_three_day_volume_signals_spot() {
    check_positive_signals_spot(
        crate::worker::minute::calculation::official_history::bind_volume_signals,
    );
}

#[test]
fn official_three_day_bar_signals_spot() {
    check_positive_signals_spot(
        crate::worker::minute::calculation::official_history::bind_bar_signals,
    );
}

#[test]
fn official_three_day_reverse_spot() {
    check_signal_orders_spot(
        crate::worker::minute::calculation::official_history::bind_reverse,
        57,
        Some((62, "SELL")),
    );
}

#[test]
fn official_three_day_cross_spot() {
    check_signal_orders_spot(
        crate::worker::minute::calculation::official_history::bind_cross,
        20,
        Some((50, "SELL")),
    );
}

fn check_positive_signals_spot(bind: fn(&mut Value)) {
    check_signal_orders_spot(bind, 6, None);
}

fn check_signal_orders_spot(bind: fn(&mut Value), buy: i64, last: Option<(i64, &str)>) {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };
    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    bind(&mut request);
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_weighted_orders(
            events,
            true,
            &[(buy, buy + 1, "BUY", "59900.00")],
            last,
        );
    })
    .unwrap();
    let account = &result["economic_result"]["final_account"];
    // 2500.25 - 59900 × 0.003，期末无挂单。
    assert_eq!(account["cash"], "2320.55000000");
    assert_eq!(account["reserved"], "0.00000000");
    assert_eq!(account["asset_balances"]["BTC"]["available"], "0.00300000");
    crate::publication::check_signal_page(&result, &submitted, false, 3);
}

#[test]
fn official_three_day_weighted_spot() {
    use crate::worker::minute::{
        calculation::{self, official_history},
        retained,
    };

    let (mut request, dataset) = window_request(4320, SpotSample::OfficialThreeDays);
    official_history::bind_weighted(&mut request);
    // 查询出来的四项字段须与三日真实回放独立构造的冻结定义一致。
    let (_, binding) = callback_query(&json!({
        "entry_point":SPOT_BLEND_ENTRY,"market":"SPOT","instrument_id":"BTCUSDT.BINANCE"
    }))
    .unwrap();
    let definition = &request["definition"];
    assert_eq!(
        binding.unwrap(),
        json!({
            "universe_sha256":definition["universe_sha256"],
            "bar_semantic_sha256":definition["bar_semantic_sha256"],
            "calendar_version":definition["calendar_version"],
            "visibility_policy_sha256":definition["visibility_policy_sha256"]
        })
    );
    let submitted = submitted_window(&request, &dataset);
    let (metadata, replay) = retained(&submitted).unwrap();
    official_history::check_weighted_window(&metadata, replay.as_ref());
    let result = calculation::compute(&request).unwrap();
    calculation::validate_verified(metadata, &result, replay, |events| {
        official_history::check_weighted_events(events, true);
    })
    .unwrap();

    // 2500.25 + (59600 - 59900) × 0.003 - 59900 × 0.003，最后一笔卖单到期释放 BTC。
    let account = &result["economic_result"]["final_account"];
    assert_eq!(account["cash"], "2319.65000000");
    assert_eq!(account["reserved"], "0.00000000");
    assert_eq!(account["asset_balances"]["BTC"]["available"], "0.00300000");
    let (rows, _, stats) = crate::publication::check_signal_page(&result, &submitted, false, 3);
    assert_eq!(stats["trade_count"], "3");
    assert_eq!(stats["final_equity"], "2448.88613000");
    assert_eq!(
        rows[19]["factors"],
        json!({"close":"59088.296","fast":"59125.04","slow":"59070.501"})
    );

    // 仍是总绝对权重 1 的合法组合，但已换绑，不能用原冻结模型复核。
    let params = &mut request["definition"]["params"];
    params["weight_q18_close"]["integer"] = json!(200_000_000_000_000_000_i64);
    params["weight_q18_fast"]["integer"] = json!(300_000_000_000_000_000_i64);
    assert_eq!(
        calculation::validate_result(&request, &result).unwrap_err(),
        "MINUTE_MODEL"
    );
}
