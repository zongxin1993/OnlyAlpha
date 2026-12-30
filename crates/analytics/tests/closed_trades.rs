use onlyalpha_analytics::{
    ClosedPositionCycle, CycleEventKey, Metric, PositionCycle, PositionCycleOwner,
    PositionCycleScope, TradeStatisticsSettings, analyze_closed_trades,
};
use onlyalpha_domain::{enums::OnlyCurrencyType, value::OnlyCurrency};

// 受控六纳秒样本，两轮各净赚 3，一轮净亏 2。盈亏比取分组均值，利润因子取总额。
#[test]
fn compare_average_and_total_net_outcomes() {
    let settings = TradeStatisticsSettings {
        scope: PositionCycleScope {
            source_ref: "frozen-run:example".into(),
            owner: PositionCycleOwner::Account("example".into()),
            currency: OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
        },
        start_ns: 0,
        end_ns: 6,
    };
    let mut time = 0;
    let cycles = ["4", "4", "-1"].map(|gross| {
        let opened = CycleEventKey {
            unix_nanos: time,
            sequence: 1,
        };
        let closed = CycleEventKey {
            unix_nanos: time + 1,
            sequence: 2,
        };
        time += 2;
        ClosedPositionCycle {
            cycle: PositionCycle {
                scope: settings.scope.clone(),
                instrument: "BTC.VENUE".parse().unwrap(),
                cycle_id: time.to_string(),
                opened,
                closed,
            },
            gross_realized_pnl: Some(gross.parse().unwrap()),
            charges: Some("1".parse().unwrap()),
            rebates: Some("0".parse().unwrap()),
        }
    });
    let report = analyze_closed_trades(&cycles, &settings).unwrap();
    assert_eq!(report.payoff_ratio, Metric::Value("1.5".parse().unwrap()));
    assert_eq!(report.profit_factor, Metric::Value("3".parse().unwrap()));
}
