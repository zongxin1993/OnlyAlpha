//! 只消费已独立复核的成交原件。按账户的实际应用顺序匹配多头批次，归零才结算一轮。
use super::{
    Error, Member, Result, array, content, ensure, pages, parse, pin, required, spot, text,
};
use bigdecimal::{BigDecimal as Decimal, Signed, Zero};
use onlyalpha_analytics::{
    AnalyticsError, ClosedPositionCycle, CycleEventKey, Metric, PositionCycle, PositionCycleOwner,
    PositionCycleScope, TradeStatisticsSettings, UnavailableReason, analyze_closed_trades,
};
use onlyalpha_domain::{
    base::OnlyDomainModel, identifiers::OnlyInstrumentId, numeric::OnlyDecimal, value::OnlyCurrency,
};
use onlyalpha_json::{Value, json, record_fields};
use std::collections::BTreeSet;
#[path = "attribution.rs"]
pub(super) mod attribution;

pub(super) fn decimal(value: &Value) -> Result<Decimal> {
    Ok(spot::decimal(value)?.as_big_decimal().normalized())
}

fn exact(amount: &Decimal) -> Result<OnlyDecimal> {
    amount
        .to_plain_string()
        .parse()
        .map_err(|_| Error::Integrity)
}

pub(super) fn amount(value: &Decimal) -> String {
    let raw = value.normalized().to_plain_string();
    let (whole, fraction) = raw.split_once('.').unwrap_or((&raw, ""));
    format!("{whole}.{fraction:0<8}")
}

fn metric(value: Metric<OnlyDecimal>) -> Result<Option<String>> {
    match value {
        Metric::Value(n) => Ok(Some(n.as_big_decimal().normalized().to_plain_string())),
        Metric::Unavailable(
            UnavailableReason::EmptySample
            | UnavailableReason::InsufficientSample
            | UnavailableReason::ZeroDenominator,
        ) => Ok(None),
        Metric::Unavailable(_) => Err(Error::MissingEvidence),
    }
}

fn timestamp(value: &Value) -> Result<i128> {
    text(value)?
        .parse::<i64>()
        .map(i128::from)
        .map_err(|_| Error::Integrity)
}

struct Sample {
    instrument: OnlyInstrumentId,
    settings: TradeStatisticsSettings,
    allocation: Value,
}

impl Sample {
    fn read(members: &[Member], stats: &Value) -> Result<Self> {
        let result = record_fields(content(members, "economic_result")?, 64)
            .map_err(|_| Error::Integrity)?;
        let scope = record_fields(required(&result, "scope")?, 64).map_err(|_| Error::Integrity)?;
        let get = |key| parse(required(&scope, key)?);
        let currency =
            OnlyCurrency::from_record(&get("currency")?).map_err(|_| Error::Integrity)?;
        let instruments = get("instruments")?;
        let [instrument] = array(&instruments)? else {
            return Err(Error::Mismatch);
        };
        // 空页不打开成交明细，仍要区分经核验的空数组和缺失的原件。
        if stats["trade_count"] == "0" {
            ensure(required(&result, "trades")? == "[]")?;
        }
        let source = text(&stats["publication_fingerprint"])?;
        let start_ns = timestamp(&stats["start_ns"])?;
        let end_ns = timestamp(&stats["end_ns"])?;
        ensure(
            pin(source)
                && start_ns < end_ns
                && currency.code() == "USDT"
                // NEXT_OPEN 采用冻结规则的结算精度。只有分钟模型固定为八位。
                && (stats.get("profile").is_none() || currency.precision() == 8)
                && stats["currency"] == currency.code()
                && instrument["id"] == stats["instrument_id"]
                && decimal(&instrument["multiplier"])? == 1
                && get("profiles")?.as_object().is_some_and(|p| p.len() == 1),
        )?;
        Ok(Self {
            instrument: text(&instrument["id"])?
                .parse()
                .map_err(|_| Error::Integrity)?,
            settings: TradeStatisticsSettings {
                scope: PositionCycleScope {
                    source_ref: source.to_owned(),
                    owner: PositionCycleOwner::Account(text(&get("account")?)?.to_owned()),
                    currency,
                },
                start_ns,
                // 行情窗口右端不含下一根柱，末柱成交可在这个收盘时刻生效。
                end_ns: end_ns + 1,
            },
            allocation: parse(required(&result, "final_allocations")?)?,
        })
    }
}

struct Open {
    opened: CycleEventKey,
    quantity: Decimal,
    remaining: Decimal,
    gross: Decimal,
    fees: Decimal,
    fills: usize,
}

impl Open {
    fn new(opened: CycleEventKey) -> Self {
        Self {
            opened,
            quantity: Decimal::zero(),
            remaining: Decimal::zero(),
            gross: Decimal::zero(),
            fees: Decimal::zero(),
            fills: 0,
        }
    }

    fn fill(&mut self, row: &Value, fee: Decimal) -> Result<()> {
        let quantity = decimal(&row["quantity"])?;
        let price = decimal(&row["price"])?;
        ensure(quantity > 0 && price > 0 && !fee.is_negative())?;
        match text(&row["side"])? {
            "BUY" => {
                self.quantity += &quantity;
                self.remaining += &quantity;
                // 只在净仓归零时结算。单位乘数下，整轮卖出额减买入额与分批核销等价。
                self.gross -= quantity * price;
            }
            "SELL" => {
                ensure(quantity <= self.remaining)?;
                self.remaining -= &quantity;
                self.gross += quantity * price;
            }
            _ => return Err(Error::Integrity),
        }
        self.fees += fee;
        self.fills += 1;
        Ok(())
    }
}

#[derive(Default)]
struct Cycles {
    completed: usize,
    last_gross: Decimal,
    closed: Vec<ClosedPositionCycle>,
    sizes: Vec<(Decimal, usize)>,
    active: Option<Open>,
    gross: Decimal,
    fees: Decimal,
}

struct PositionPage<'a> {
    range: std::ops::Range<usize>,
    items: &'a mut Vec<Value>,
    summarize: bool,
}

impl Cycles {
    fn collect(
        sample: &Sample,
        rows: &[Value],
        spot_minute: bool,
        mut positions: Option<PositionPage<'_>>,
    ) -> Result<Self> {
        let settings = &sample.settings;
        let currency = settings.scope.currency.code();
        let mut out = Self::default();
        let mut seen = BTreeSet::new();
        let mut previous = None;
        for (index, row) in rows.iter().enumerate() {
            let key = CycleEventKey {
                unix_nanos: timestamp(&row["applied_ns"])?,
                sequence: text(&row["sequence"])?
                    .parse()
                    .map_err(|_| Error::Integrity)?,
            };
            ensure(
                key.sequence > 0
                    && (settings.start_ns..settings.end_ns).contains(&key.unix_nanos)
                    && previous.is_none_or(|p: CycleEventKey| p < key && p.sequence < key.sequence)
                    && seen.insert(text(&row["trade_id"])?),
            )?;
            previous = Some(key);
            let charges = row["fees"].as_object().ok_or(Error::MissingEvidence)?;
            let fee = match charges.len() {
                0 if spot_minute => Decimal::zero(),
                1 => decimal(charges.get(currency).ok_or(Error::Mismatch)?)?,
                _ => return Err(Error::Mismatch),
            };
            let position = out.active.get_or_insert_with(|| Open::new(key));
            let before = position.remaining.clone();
            position.fill(row, fee)?;
            if let Some(PositionPage {
                range,
                items,
                summarize,
            }) = &mut positions
                && range.contains(&index)
            {
                let after = &position.remaining;
                items.push(json!({"trade":row, "cycle":(out.completed + 1).to_string(),
                    "source_signal":null,"before_quantity":before.normalized().to_plain_string(),
                    "after_quantity":after.normalized().to_plain_string(),
                    "change":(after - before).normalized().to_plain_string()}));
                if *summarize && after.is_zero() {
                    items.last_mut().ok_or(Error::Integrity)?["closed"] = json!({
                        "opened_ns":position.opened.unix_nanos.to_string(),"closed_ns":row["applied_ns"],
                        "quantity":position.quantity.normalized().to_plain_string(),"fees":amount(&position.fees),
                        "net_pnl":amount(&(&position.gross-&position.fees)),"fill_count":position.fills.to_string()
                    });
                }
            }
            if position.remaining.is_zero() {
                let closed = out.active.take().ok_or(Error::Integrity)?;
                out.completed += 1;
                out.gross += &closed.gross;
                out.fees += &closed.fees;
                out.last_gross = closed.gross;
                // 持仓查询只核对完整成交与末仓，不受整份交易统计的周期数限制。
                if positions.is_some() {
                    continue;
                }
                if out.completed > TradeStatisticsSettings::MAX_CYCLES {
                    return Err(Error::BudgetExceeded);
                }
                out.closed.push(ClosedPositionCycle {
                    cycle: PositionCycle {
                        scope: settings.scope.clone(),
                        instrument: sample.instrument.clone(),
                        cycle_id: out.completed.to_string(),
                        opened: closed.opened,
                        closed: key,
                    },
                    gross_realized_pnl: Some(exact(&out.last_gross)?),
                    charges: Some(exact(&closed.fees)?),
                    // 三条准入路径均仅收费，非零回扣在读取原 TRADE 时已拒绝。
                    rebates: Some(exact(&Decimal::zero())?),
                });
                out.sizes.push((closed.quantity, closed.fills));
            }
        }
        Ok(out)
    }

    fn reconcile(&self, sample: &Sample, stats: &Value) -> Result<()> {
        let currency = sample.settings.scope.currency.code();
        let fees = &stats["fees"];
        let mut total = self.fees.clone();
        if let Some(active) = &self.active {
            total += &active.fees;
        }
        ensure(
            fees.as_object().is_some_and(|f| f.len() == 1) && decimal(&fees[currency])? == total,
        )?;
        if stats.get("profile").is_some() {
            ensure(text(&stats["closed_cycles"])? == self.completed.to_string())?;
        }
        let cycles = self.completed + usize::from(self.active.is_some());
        // Position 只保留最后一轮的快照。不能把该轮盈亏当作整次回测盈亏。
        match array(&sample.allocation)? {
            [] if cycles == 0 => Ok(()),
            [allocation] if cycles > 0 => {
                let last = &allocation["snapshot"];
                ensure(
                    allocation["instrument"] == stats["instrument_id"] && last["cycle"] == cycles,
                )?;
                let quantity = decimal(&last["quantity"])?;
                if let Some(open) = &self.active {
                    ensure(last["status"] == "OPEN" && quantity == open.remaining)
                } else {
                    ensure(
                        last["status"] == "CLOSED"
                            && quantity.is_zero()
                            && self.last_gross == decimal(&last["realized_exact"])?,
                    )
                }
            }
            _ => Err(Error::Mismatch),
        }
    }

    fn report(
        &self,
        settings: &TradeStatisticsSettings,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        ensure(limit > 0 && (offset == 0 || offset < self.closed.len()))?;
        let analysis = analyze_closed_trades(&self.closed, settings).map_err(|e| match e {
            AnalyticsError::Numeric(_) => Error::BudgetExceeded,
            AnalyticsError::InvalidInput(_) => Error::Integrity,
        })?;
        let Metric::Value(counts) = analysis.outcomes else {
            return Err(Error::MissingEvidence);
        };
        let mut items = Vec::new();
        for ((sample, (quantity, fills)), period) in self
            .closed
            .iter()
            .zip(&self.sizes)
            .zip(&analysis.holding_periods)
            .skip(offset)
            .take(limit)
        {
            let gross = sample
                .gross_realized_pnl
                .as_ref()
                .ok_or(Error::MissingEvidence)?
                .as_big_decimal();
            let fees = sample
                .charges
                .as_ref()
                .ok_or(Error::MissingEvidence)?
                .as_big_decimal();
            items.push(json!({
                "cycle":sample.cycle.cycle_id, "opened_ns":sample.cycle.opened.unix_nanos.to_string(),
                "closed_ns":sample.cycle.closed.unix_nanos.to_string(), "holding_ns":period.elapsed_nanos.to_string(),
                "quantity":quantity.normalized().to_plain_string(), "fill_count":fills.to_string(),"attribution":null,
                "gross_pnl":amount(gross), "fees":amount(fees), "net_pnl":amount(&(gross-fees)),
            }));
        }
        let active = self.active.as_ref().map(|position| {
            json!({
                "detail":null,"opened_ns":position.opened.unix_nanos.to_string(),
                "quantity":position.remaining.normalized().to_plain_string(),
                "fees":amount(&position.fees),
            })
        });
        Ok(json!({
            "closed_count":analysis.sample_count.to_string(), "winning":counts.winning.to_string(),
            "losing":counts.losing.to_string(), "break_even":counts.break_even.to_string(),
            "win_rate":metric(analysis.win_rate)?, "profit_factor":metric(analysis.profit_factor)?,
            "payoff_ratio":metric(analysis.payoff_ratio)?, "expectancy":metric(analysis.expectancy)?,
            "gross_pnl":amount(&self.gross), "net_pnl":amount(&(&self.gross - &self.fees)),
            "fees":amount(&self.fees), "open_position":active, "items":items,
        }))
    }
}

pub(super) fn analyze(
    budget: crate::memory::MemoryReservation,
    members: &[Member],
    stats: &Value,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let sample = Sample::read(members, stats)?;
    let cycles = verified_cycles(&sample, members, stats, None)?;
    let mut report = cycles.report(&sample.settings, offset, limit)?;
    attribution::cycles(budget, members, stats, &mut report)?;
    Ok(report)
}

pub(super) fn position_report(
    budget: crate::memory::MemoryReservation,
    members: &[Member],
    stats: &Value,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let mut report = positions(members, stats, offset, limit, false)?;
    attribution::positions(budget, members, stats, &mut report)?;
    Ok(report)
}

pub(super) fn positions(
    members: &[Member],
    stats: &Value,
    offset: usize,
    limit: usize,
    summarize: bool,
) -> Result<Value> {
    let sample = Sample::read(members, stats)?;
    let mut items = Vec::new();
    verified_cycles(
        &sample,
        members,
        stats,
        Some(PositionPage {
            range: offset..offset.saturating_add(limit),
            items: &mut items,
            summarize,
        }),
    )?;
    Ok(json!({"items":items,"total":stats["trade_count"]}))
}

fn verified_cycles(
    sample: &Sample,
    members: &[Member],
    stats: &Value,
    positions: Option<PositionPage<'_>>,
) -> Result<Cycles> {
    let count = text(&stats["trade_count"])?
        .parse()
        .map_err(|_| Error::Integrity)?;
    let cycles = Cycles::collect(
        sample,
        &pages::rows(members, stats, true, 0..count)?,
        stats["profile"] == crate::runtime_generation::MINUTE_SPOT_PROFILE,
        positions,
    )?;
    cycles.reconcile(sample, stats)?;
    Ok(cycles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_json::compact_text;

    // 受控原件模拟十纳秒的窗口，单位乘数、单标的多头。费用取对应交易的入账值。
    fn fixture(
        fills: &[(i64, &str, &str, &str, &str)],
        fees: &str,
        book: Value,
    ) -> (Vec<Member>, Value) {
        let mut trades = Vec::new();
        let mut orders = Vec::new();
        let mut journal = Vec::new();
        for (i, &(time, side, quantity, price, charges)) in fills.iter().enumerate() {
            let id = format!("order-{i}");
            let trade = format!("trade-{i}");
            let input = json!({"op":"FILL","time":time,"payload":{"order":id},
                "broker_record":{"payload":{"fill":{"trade_id":{"value":trade},"order_id":{"value":id},
                "price":{"value":price},"quantity":{"value":quantity},"liquidity_side":"TAKER",
                "ts_event":{"unix_nanos":time}}}}});
            let tx = format!("ETX-{}", super::super::hash(&input));
            trades.push(json!({"sequence":i+1,"input":input,"transaction":tx}));
            orders.push(json!({"snapshot":{"order_id":{"value":id},"side":side}}));
            journal.push(json!({"op":"TRADE","payload":{"trade":trade,"order":id,
                "side":side,"execution":tx,"charges":charges,"rebates":"0"}}));
        }
        let id = "BTCUSDT.BINANCE";
        let allocations = if book.is_null() {
            json!([])
        } else {
            json!([{"instrument":id,"snapshot":book}])
        };
        let result = json!({"scope":{"account":"account","profiles":{"cluster":{}},
            "currency":{"schema_version":1,"code":"USDT","precision":8,"currency_type":"CRYPTO"},
            "instruments":[{"id":id,"multiplier":"1"}]},
            "trades":trades,"orders":orders,"final_allocations":allocations});
        let cause = json!({"body":{"account_checkpoint":{"journal":journal}}});
        let members = [("economic_result", result), ("causal_evidence", cause)]
            .into_iter()
            .map(|(key, body)| Member {
                key: key.into(),
                descriptor: String::new(),
                content: compact_text(&body),
            })
            .collect();
        let stats = json!({"publication_fingerprint":"a".repeat(64),"instrument_id":id,
            "start_ns":"0","end_ns":"10","currency":"USDT","trade_count":fills.len().to_string(),
            "fees":{"USDT":fees}});
        (members, stats)
    }

    #[test]
    fn complete_sample_over_the_ratio_budget_is_not_corrupt() {
        // 两轮净额分别为 100000000 和 -0.00000001，比值达到输出上限。
        let (members, stats) = fixture(
            &[
                (1, "BUY", "10000", "40000", "0"),
                (2, "SELL", "10000", "50000", "0"),
                (3, "BUY", "1", "40000", "0"),
                (4, "SELL", "1", "40000", "0.00000001"),
            ],
            "0.00000001",
            json!({"cycle":2,"quantity":"0","status":"CLOSED","realized_exact":"0"}),
        );
        assert_eq!(
            analyze(
                crate::publication::test_projection(),
                &members,
                &stats,
                0,
                1
            ),
            Err(Error::BudgetExceeded)
        );
    }

    #[test]
    fn next_open_uses_frozen_currency_precision_while_minute_models_require_eight_places() {
        let (mut members, mut stats) = fixture(
            &[
                (1, "BUY", "1", "10", "0.000001"),
                (9, "SELL", "1", "11", "0.000002"),
            ],
            "0.00000300",
            json!({"cycle":1,"quantity":"0","status":"CLOSED","realized_exact":"1"}),
        );
        let mut result = parse(&members[0].content).unwrap();
        result["scope"]["currency"]["precision"] = json!(6);
        members[0].content = compact_text(&result);
        let report = analyze(
            crate::publication::test_projection(),
            &members,
            &stats,
            0,
            1,
        )
        .unwrap();
        assert_eq!(report["net_pnl"], "0.99999700");
        assert_eq!(report["items"][0]["fees"], "0.00000300");
        for profile in [
            crate::runtime_generation::MINUTE_SPOT_PROFILE,
            crate::runtime_generation::MINUTE_USDM_PROFILE,
        ] {
            stats["profile"] = json!(profile);
            assert!(matches!(
                Sample::read(&members, &stats),
                Err(Error::Mismatch)
            ));
        }
        stats.as_object_mut().unwrap().remove("profile");
        result["scope"]["currency"]["precision"] = json!(19);
        members[0].content = compact_text(&result);
        assert_eq!(
            analyze(
                crate::publication::test_projection(),
                &members,
                &stats,
                0,
                1
            ),
            Err(Error::Integrity)
        );
    }

    #[test]
    fn position_changes_keep_partial_fills_and_cross_page_carry() {
        let (members, stats) = fixture(
            &[
                (1, "BUY", "1", "10", "0"),
                (2, "BUY", "0.25", "11", "0"),
                (2, "SELL", "0.75", "11", "0"),
                (3, "SELL", "0.5", "12", "0"),
                (4, "BUY", "0.2", "10", "0"),
            ],
            "0",
            json!({"cycle":2,"quantity":"0.2","status":"OPEN"}),
        );
        let first = positions(&members, &stats, 0, 2, false).unwrap();
        assert_eq!(first["total"], "5");
        assert_eq!(first["items"][1]["after_quantity"], "1.25");
        let next = positions(&members, &stats, 2, 2, false).unwrap();
        let sell = &next["items"][0];
        assert_eq!(sell["before_quantity"], "1.25");
        assert_eq!(sell["after_quantity"], "0.5");
        assert_eq!(sell["change"], "-0.75");
        assert_eq!(sell["trade"]["trade_id"], "trade-2");
        assert_eq!(next["items"][1]["cycle"], "1");
        assert_eq!(next["items"][1]["after_quantity"], "0");
        let last = positions(&members, &stats, 4, 2, false).unwrap();
        assert_eq!(last["items"][0]["cycle"], "2");
        assert_eq!(last["items"][0]["change"], "0.2");
        let (empty, stats) = fixture(&[], "0", Value::Null);
        assert_eq!(
            positions(&empty, &stats, 0, 2, false).unwrap(),
            json!({"items":[],"total":"0"})
        );
    }

    #[test]
    fn partial_closes_and_open_fees_keep_the_whole_sample_on_every_page() {
        let (members, stats) = fixture(
            &[
                (1, "BUY", "1", "10", "0.1"),
                (2, "BUY", "2", "11", "0.1"),
                (3, "SELL", "2", "13", "0.1"),
                (4, "SELL", "1", "12", "0.1"),
                (5, "BUY", "1", "10", "0.1"),
                (6, "SELL", "1", "9.2", "0.1"),
                (7, "BUY", "1", "10", "0.1"),
                (8, "SELL", "1", "10.2", "0.1"),
                (9, "BUY", "1", "15", "0.00000001"),
            ],
            "0.80000001",
            json!({"cycle":4,"quantity":"1","status":"OPEN"}),
        );
        let first = analyze(
            crate::publication::test_projection(),
            &members,
            &stats,
            0,
            1,
        )
        .unwrap();
        assert_eq!(
            first["items"],
            json!([{"attribution":null,"cycle":"1","opened_ns":"1","closed_ns":"4","holding_ns":"3",
            "quantity":"3","fill_count":"4","gross_pnl":"6.00000000","fees":"0.40000000","net_pnl":"5.60000000"}])
        );
        let mut rest = analyze(
            crate::publication::test_projection(),
            &members,
            &stats,
            1,
            2,
        )
        .unwrap();
        assert_eq!(rest["items"][0]["net_pnl"], "-1.00000000");
        assert_eq!(rest["items"][1]["net_pnl"], "0.00000000");
        rest["items"] = first["items"].clone();
        assert_eq!(first, rest);
        assert_eq!(first["closed_count"], "3");
        assert_eq!(first["winning"], "1");
        assert_eq!(first["losing"], "1");
        assert_eq!(first["break_even"], "1");
        assert_eq!(first["win_rate"], "0.333333333333333333");
        assert_eq!(first["profit_factor"], "5.6");
        assert_eq!(first["payoff_ratio"], "5.6");
        assert_eq!(first["expectancy"], "1.533333333333333333");
        assert_eq!(first["gross_pnl"], "5.40000000");
        assert_eq!(first["fees"], "0.80000000");
        assert_eq!(first["net_pnl"], "4.60000000");
        assert_eq!(
            first["open_position"],
            json!({"detail":null,"opened_ns":"9","quantity":"1","fees":"0.00000001"})
        );
        assert_eq!(
            analyze(
                crate::publication::test_projection(),
                &members,
                &stats,
                3,
                1
            ),
            Err(Error::Mismatch)
        );
    }

    #[test]
    fn empty_history_and_zero_duration_ties_have_distinct_statistics() {
        let (mut members, stats) = fixture(&[], "0", Value::Null);
        let empty = analyze(
            crate::publication::test_projection(),
            &members,
            &stats,
            0,
            1,
        )
        .unwrap();
        assert_eq!(empty["closed_count"], "0");
        assert_eq!(empty["items"], json!([]));
        for key in [
            "win_rate",
            "expectancy",
            "profit_factor",
            "payoff_ratio",
            "open_position",
        ] {
            assert_eq!(empty.get(key), Some(&Value::Null));
        }
        let mut incomplete = parse(&members[0].content).unwrap();
        incomplete.as_object_mut().unwrap().remove("trades");
        members[0].content = compact_text(&incomplete);
        assert_eq!(
            analyze(
                crate::publication::test_projection(),
                &members,
                &stats,
                0,
                1
            ),
            Err(Error::MissingEvidence)
        );
        let (members, stats) = fixture(
            &[
                (10, "BUY", "0.001", "10", "0"),
                (10, "SELL", "0.001", "10", "0"),
            ],
            "0",
            json!({"cycle":1,"quantity":"0","status":"CLOSED","realized_exact":"0"}),
        );
        let tied = analyze(
            crate::publication::test_projection(),
            &members,
            &stats,
            0,
            1,
        )
        .unwrap();
        assert_eq!(tied["items"][0]["holding_ns"], "0");
        assert_eq!(tied["break_even"], "1");
        assert_eq!(tied["win_rate"], "0");
        assert_eq!(tied["expectancy"], "0");
        assert_eq!(tied["profit_factor"], Value::Null);
        assert_eq!(tied["payoff_ratio"], Value::Null);
    }

    #[test]
    fn inconsistent_fills_costs_or_position_cannot_yield_a_report() {
        let (mut members, mut stats) = fixture(
            &[
                (1, "BUY", "0.001", "10", "0"),
                (10, "SELL", "0.001", "10.000001", "0.00000001"),
            ],
            "0.00000001",
            json!({"cycle":1,"quantity":"0","status":"CLOSED","realized_exact":"0.000000001"}),
        );
        let actual = analyze(
            crate::publication::test_projection(),
            &members,
            &stats,
            0,
            1,
        )
        .unwrap();
        assert_eq!(actual["net_pnl"], "-0.000000009");
        assert_eq!(actual["losing"], "1");
        stats["fees"]["USDT"] = json!("0");
        assert!(
            analyze(
                crate::publication::test_projection(),
                &members,
                &stats,
                0,
                1
            )
            .is_err()
        );
        stats["fees"]["USDT"] = json!("0.00000001");
        let sample = Sample::read(&members, &stats).unwrap();
        let fills = pages::rows(&members, &stats, true, 0..2).unwrap();
        for (key, value) in [
            ("trade_id", fills[0]["trade_id"].clone()),
            ("sequence", json!("1")),
            ("quantity", json!("1")),
            ("applied_ns", json!("11")),
            ("fees", json!({})),
            ("fees", json!({"BTC":"0.01"})),
            ("fees", Value::Null),
        ] {
            let mut altered = fills.clone();
            altered[1][key] = value;
            assert!(
                Cycles::collect(&sample, &altered, false, None).is_err(),
                "{key}"
            );
        }
        let mut result = parse(&members[0].content).unwrap();
        result["final_allocations"][0]["snapshot"]["cycle"] = json!(2);
        members[0].content = compact_text(&result);
        assert!(
            analyze(
                crate::publication::test_projection(),
                &members,
                &stats,
                0,
                1
            )
            .is_err()
        );
        members.pop();
        assert_eq!(
            analyze(
                crate::publication::test_projection(),
                &members,
                &stats,
                0,
                1
            ),
            Err(Error::MissingEvidence)
        );
    }
}
