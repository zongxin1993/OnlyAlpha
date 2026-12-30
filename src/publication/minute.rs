//! 冷读只复核留存的事实、账户和独立基准。原件身份来自获胜 Run 的冻结绑定。
use super::*;
use crate::worker::minute::{
    binding_with_references as execution_binding, calculation, retained_with_references,
};
use bigdecimal::{BigDecimal, RoundingMode};

fn amount(raw: &Value) -> Result<BigDecimal> {
    let s = text(raw)?;
    ensure(s.len() <= 128 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'-' | b'.')))?;
    let n = s.parse::<BigDecimal>().map_err(|_| Error::Integrity)?;
    ensure(n.with_scale_round(8, RoundingMode::HalfEven) == n)?;
    Ok(n)
}
fn fixed(value: BigDecimal) -> String {
    value.with_scale(8).to_plain_string()
}

fn statistics(result: &Value, facts: &Value, benchmark: &Value, binding: &Value) -> Result<Value> {
    let rows = usize::try_from(
        binding["result_plan"]["members"][1]["rows"]
            .as_u64()
            .ok_or(Error::Integrity)?,
    )
    .map_err(|_| Error::Integrity)?;
    let mut stats = spot::statistics(result, rows)?;
    let mut cycles = 0_u64;
    for allocation in array(&result["final_allocations"])? {
        // 与 Execution 的已核验净仓簿相同，尚未平仓的末轮不计入闭仓周期。
        let book = &allocation["snapshot"];
        let closed = book["cycle"]
            .as_u64()
            .and_then(|n| n.checked_sub(u64::from(book["status"] == "OPEN")))
            .ok_or(Error::Integrity)?;
        cycles = cycles.checked_add(closed).ok_or(Error::Integrity)?;
    }
    stats["closed_cycles"] = json!(cycles.to_string());
    stats["profile"] = binding["profile"].clone();
    stats["market"] = binding["market"].clone();
    let perpetual = binding["market"] == "BINANCE_USDM";
    if perpetual {
        let flows = facts["funding"]
            .as_object()
            .filter(|v| rows % 480 == 0 && v.len() == rows / 480)
            .ok_or(Error::Integrity)?;
        let mut net = BigDecimal::from(0);
        for (id, flow) in flows {
            ensure(flow["cashflow"]["source_fact"] == id.as_str())?;
            net += amount(&flow["cashflow"]["amount"])?;
        }
        let mut peak = None;
        for row in array(&result["account_equity_timeline"])? {
            let n = amount(&row["snapshot"]["occupied_margin"])?;
            peak = Some(peak.map_or_else(|| n.clone(), |prev: BigDecimal| prev.max(n.clone())));
        }
        stats["funding"] = json!(fixed(net));
        stats["margin"] = json!(fixed(amount(&result["final_account"]["occupied_margin"])?));
        stats["maintenance_required"] = json!(fixed(amount(
            &result["final_account"]["maintenance_required"]
        )?));
        stats["peak_margin"] = json!(fixed(peak.ok_or(Error::Integrity)?));
    } else {
        stats["funding"] = json!("NOT_APPLICABLE");
        stats["margin"] = json!("NOT_APPLICABLE");
    }
    ensure(
        benchmark["kind"] == "ANALYTICAL_ESTIMATE" && benchmark["currency"] == stats["currency"],
    )?;
    let mut summary = json!({});
    for key in [
        "kind",
        "quantity",
        "entry_price",
        "initial_cash",
        "opening_fee",
        "final_cash",
        "final_equity",
        "valuation_kind",
        "valuation_price",
    ] {
        summary[key] = json!(text(&benchmark[key])?);
    }
    summary["funding"] = if perpetual {
        json!(fixed(amount(&benchmark["funding"]["net"])?))
    } else {
        json!("NOT_APPLICABLE")
    };
    stats["benchmark"] = summary;
    Ok(stats)
}

#[cfg(test)]
pub(crate) fn check_minute_report(
    payload: &Value,
    perpetual: bool,
    days: usize,
    size: &str,
) -> CurveRisk {
    use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
    // 期初分别为 1000 和 2500.25。手算 (期末权益 - 期初权益) / 期初权益，半偶至八位。
    let (equity, quantity, change) = match (perpetual, size) {
        (true, "0.002") => ("999.70851423", "0.002", "-0.00029149"),
        (false, "0.003") => ("2430.88613000", "0.00300", "-0.02774277"),
        (false, "0.004") => ("2407.76484000", "0.00400", "-0.03699036"),
        _ => panic!("未登记这个样本的成交与权益预期"),
    };
    let (market, profile, prices, n) = if perpetual {
        (
            "BINANCE_USDM",
            MINUTE_USDM_PROFILE,
            ["45200.00", "45100.00"],
            2,
        )
    } else {
        (
            "BINANCE_SPOT",
            MINUTE_SPOT_PROFILE,
            ["59900.00", "59000.00"],
            15,
        )
    };
    let count = days * 1440;
    let mut stats = statistics(
        &payload["economic_result"],
        &payload["execution_facts"],
        &payload["close_curve"]["benchmark"],
        &json!({"market":market,"profile":profile,"result_plan":{"members":[null,{"rows":count}]}}),
    )
    .unwrap();
    assert_eq!(stats["final_equity"], equity);
    assert_eq!(stats["trade_count"], n.to_string());
    assert_eq!(
        stats["funding"],
        if perpetual {
            "-0.00118577"
        } else {
            "NOT_APPLICABLE"
        }
    );
    let members = ["economic_result", "execution_facts", "close_curve"].map(|key| Member {
        key: key.into(),
        descriptor: String::new(),
        content: compact_text(&payload[key]),
    });
    // 分别跨过日界和物理页。两天间不能多交付一次期初，也不能漏掉午夜收盘。
    let start = 1_796_515_200_000_000_000_i64 - count as i64 * 60_000_000_000;
    let midnights = (1..days).map(|day| day * 1440 - 1..day * 1440 + 1);
    for range in [0..1, 127..130, count - 1..count]
        .into_iter()
        .chain(midnights)
    {
        let points = pages::rows(&members, &stats, false, range.clone()).unwrap();
        assert_eq!(points.len(), range.len());
        for (i, point) in range.zip(points) {
            assert_eq!(
                point["timestamp_ns"],
                (start + (i as i64 + 1) * 60_000_000_000).to_string()
            );
            if i + 1 == count {
                assert_eq!(
                    amount(&point["nav"]).unwrap(),
                    amount(&stats["final_equity"]).unwrap()
                );
            }
        }
    }
    let mut fees = BigDecimal::from(0);
    for range in [0..1, 1..n] {
        let fills = pages::rows(&members, &stats, true, range.clone()).unwrap();
        assert_eq!(fills.len(), range.len());
        for (i, fill) in range.zip(fills) {
            assert_eq!(fill["quantity"], quantity);
            assert_eq!(fill["price"], prices[i % 2]);
            assert_eq!(fill["side"], ["BUY", "SELL"][i % 2]);
            if perpetual {
                fees += amount(&fill["fees"]["USDT"]).unwrap();
            } else {
                assert_eq!(fill["fees"], json!({}));
            }
        }
    }
    assert_eq!(fees, amount(&stats["fees"]["USDT"]).unwrap());
    // 仅在离线样本中以经济原件摘要标识输入，未向数据库签发发布。
    stats["publication_fingerprint"] = json!(hash(&payload["economic_result"]));
    stats["instrument_id"] = json!(if perpetual {
        crate::integration::USDM_INSTRUMENT
    } else {
        "BTCUSDT.BINANCE"
    });
    stats["start_ns"] = json!(start.to_string());
    stats["end_ns"] = json!("1796515200000000000");
    let cycles = analysis::analyze(&members, &stats, 0, 4).unwrap();
    assert_eq!(cycles["closed_count"], stats["closed_cycles"]);
    assert_eq!(cycles["losing"], cycles["closed_count"]);
    assert_eq!(cycles["win_rate"], "0");
    assert!(cycles["payoff_ratio"].is_null());
    assert_eq!(cycles["fees"], stats["fees"]["USDT"]);
    if perpetual {
        assert!(cycles["open_position"].is_null());
        assert_eq!(cycles["items"][0]["gross_pnl"], "-0.20000000");
        assert_eq!(cycles["net_pnl"], "-0.29030000");
        assert_eq!(
            amount(&cycles["net_pnl"]).unwrap() + amount(&stats["funding"]).unwrap(),
            amount(&stats["final_equity"]).unwrap() - amount(&stats["initial_equity"]).unwrap()
        );
    } else {
        let last = analysis::analyze(&members, &stats, 4, 4).unwrap();
        assert_eq!(cycles["open_position"]["quantity"], size);
        assert_eq!(cycles["items"].as_array().unwrap().len(), 4);
        assert_eq!(last["items"].as_array().unwrap().len(), 3);
        assert_eq!(last["items"][2]["cycle"], "7");
        assert_eq!(last["net_pnl"], cycles["net_pnl"]);
        assert_eq!(
            amount(&cycles["net_pnl"]).unwrap(),
            amount(&json!(size)).unwrap() * -6300
        );
    }
    let first = curve::scan(&members, &stats, 0, 128).unwrap();
    assert_eq!(first.summary["total_return"], change);
    let remaining = (count - 1) % 128 + 1;
    let tail = curve::scan(&members, &stats, first.last - remaining, 128).unwrap();
    assert_eq!(first.points.len(), 128);
    assert_eq!(tail.points.len(), remaining);
    assert_eq!(first.summary, tail.summary);
    assert_eq!(
        amount(&tail.points.last().unwrap().1["nav"]).unwrap(),
        amount(&stats["final_equity"]).unwrap()
    );
    first
}

fn axis_digest(rows: impl Iterator<Item = Result<Value>>) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"[");
    for (i, row) in rows.enumerate() {
        if i > 0 {
            hash.update(b",");
        }
        hash.update(onlyalpha_json::compact_bytes(&row?));
    }
    hash.update(b"]");
    Ok(hash.finalize().iter().map(|v| format!("{v:02x}")).collect())
}

// 仅使用本次 inspect 从成员原文重新计算并核对过的摘要。
// parse 仍逐件确认规范编码，复演仍核对完整经济内容。
fn determinism(links: &Value) -> Result<String> {
    Ok(hash(&json!([
        "ONLYALPHA_MINUTE_DETERMINISM_V1",
        text(&links["execution_facts"])?,
        text(&links["close_curve"])?,
        text(&links["economic_result"])?,
    ])))
}

fn market_reservation(
    binding: &Value,
    body: &str,
) -> Result<Option<crate::memory::MemoryReservation>> {
    // 原报告由查询预算持有，仅为其中的成交柱和三路参考行情预留解码空间。
    if binding["profile"] == crate::runtime_generation::MINUTE_USDM_PROFILE {
        let cause = fields(body, 3)?;
        let input = fields(required(&cause, "input")?, 13)?;
        // 缺少参考原件时保持与 inspect 的 pointer_mut 检查相同的完整性错误。
        let minute = record_fields(required(&input, "minute")?, 4).map_err(|_| Error::Integrity)?;
        let bytes = required(&input, "bars")?
            .len()
            .checked_add(minute.get("references").ok_or(Error::Integrity)?.len())
            .ok_or(Error::BudgetExceeded)?;
        let count = binding["result_plan"]["members"][1]["rows"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Error::Integrity)?;
        Ok(Some(
            crate::worker::minute::market_memory::before_decode(bytes, count)
                .map_err(|_| Error::BudgetExceeded)?,
        ))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
#[test]
fn cold_market_reservation_only_counts_the_four_sources() {
    // 受控原文仅验证拆分和额度转换。完整成员校验仍由 inspect 执行。
    let mut binding = json!({"profile":crate::runtime_generation::MINUTE_USDM_PROFILE,
        "result_plan":{"members":[null,{"rows":1440}]}});
    let mut body = json!({"contract":"ONLYALPHA_MINUTE_CAUSAL_V2","evidence":{"observations":["unrelated"]},
        "input":{"release":{},"runtime_work_id":null,"generation":null,"strategy_revision":null,
        "definition":null,"factors":null,"source":null,"start_ns":0,"end_ns":86400000000000_i64,
        "bars":[],"validation":null,"binding":null,"minute":{"dataset":null,
        "data_version":null,"model":null,"references":{}}}});
    let raw = compact_text(&body);
    let mut held = market_reservation(&binding, &raw).unwrap().unwrap();
    // 12 个 BAR 页、23 个参考页，另计数组与压缩页字段。两个空容器合计 4 字节。
    let slots = 36 * 9 * size_of::<(String, Value)>();
    held.grow_candidate(held.capacity() - slots - 4).unwrap();
    assert!(held.grow_candidate(1).is_err());
    body["input"]["minute"]
        .as_object_mut()
        .unwrap()
        .remove("references");
    assert!(matches!(
        market_reservation(&binding, &compact_text(&body)),
        Err(Error::Integrity)
    ));
    binding["result_plan"]["members"][1]["rows"] = json!(usize::MAX);
    assert!(matches!(
        market_reservation(&binding, &raw),
        Err(Error::BudgetExceeded)
    ));
    binding["profile"] = json!(crate::runtime_generation::MINUTE_SPOT_PROFILE);
    assert!(market_reservation(&binding, &raw).unwrap().is_none());
}

pub(super) fn inspect(
    binding: &Value,
    members: &[Member],
    body: &str,
    links: &Value,
) -> Result<Checked> {
    let pending = market_reservation(binding, body)?;
    let mut cause = parse(body)?;
    let mut input = cause["input"].take();
    ensure(cause["contract"] == "ONLYALPHA_MINUTE_CAUSAL_V2")?;
    ensure(binding["input_fingerprint"] == hash(&input))?;
    let references = input
        .pointer_mut("/minute/references")
        .ok_or(Error::Integrity)?
        .take();
    let (mut calc, replay) =
        retained_with_references(&input, &references, pending).map_err(|e| match e {
            crate::runtime_generation::Error::Limit => Error::BudgetExceeded,
            _ => Error::Integrity,
        })?;
    let strategy_definition = hash(&input["definition"]);
    ensure(
        cause.as_object().is_some_and(|v| v.len() == 3)
            && input["binding"] == execution_binding(&calc, &input, &references)
            && binding["scope"]["run_id"] == calc["run_id"]
            && binding["runtime_generation"] == calc["generation"]
            && binding["profile"] == calc["profile"]
            && binding["market"] == calc["model"]["market"]
            && binding["strategy_fingerprint"] == strategy_definition
            && binding["release_manifest_fingerprint"]
                == input["release"]["release_manifest_fingerprint"],
    )?;
    calc["references"] = references;
    let mut payload = json!({});
    payload["causal_evidence"] = cause["evidence"].take();
    for key in ["execution_facts", "economic_result", "close_curve"] {
        payload[key] = parse(content(members, key)?)?;
    }
    // 确定性身份绑定实际发布原文。仅展开执行输入一次，权益原件按页消费。
    let mut start = calc["start_ns"].as_i64().ok_or(Error::Integrity)?;
    let end_ns = calc["end_ns"].as_i64().ok_or(Error::Integrity)?;
    let (event_count, event_axis) =
        calculation::validate_verified(calc, &payload, replay, |events| {
            let result = &payload["economic_result"];
            if result["scope"]["schema_version"] == 3 {
                let axis = onlyalpha_domain::execution_history::economic_page_rows(
                    &result["facts"],
                    events.len(),
                )
                .map_err(|_| Error::Integrity)
                .and_then(|rows| {
                    axis_digest(rows.enumerate().map(|(i, fact)| {
                        let row = fact.map_err(|_| Error::Integrity)?;
                        let event = &row["input"];
                        Ok(json!([i + 1, text(&event["op"])?, hash(event)]))
                    }))
                });
                return (events.len(), axis);
            }
            (
                events.len(),
                axis_digest(
                    events
                        .iter()
                        .enumerate()
                        .map(|(i, event)| Ok(json!([i + 1, text(&event["op"])?, hash(event)]))),
                ),
            )
        })
        .map_err(|_| Error::Mismatch)?;
    drop(input);
    let plan = &binding["result_plan"]["members"];
    let curve = &payload["close_curve"];
    let count = plan[1]["rows"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or(Error::Integrity)?;
    let mut interval = |point: &Value| {
        let end = start.checked_add(60_000_000_000).ok_or(Error::Integrity)?;
        ensure(point["timestamp_ns"] == end)?;
        let row = json!([start.to_string(), end.to_string()]);
        start = end;
        Ok(row)
    };
    let axis = if binding["market"] == "BINANCE_USDM" {
        let rows = onlyalpha_domain::execution_history::economic_page_rows(&curve["rows"], count)
            .map_err(|_| Error::Integrity)?;
        axis_digest(rows.map(|point| interval(&point.map_err(|_| Error::Integrity)?)))?
    } else {
        let rows = array(&curve["rows"])?;
        ensure(rows.len() == count)?;
        axis_digest(rows.iter().map(interval))?
    };
    ensure(plan[1]["axis"] == axis && end_ns == start)?;
    let facts = &payload["execution_facts"];
    ensure(event_count > 0)?;
    let mut desc = plan[3].clone();
    desc["rows"] = json!(event_count);
    desc["axis"] = Value::String(event_axis?);
    let evidence = sha256_hex(content(members, "causal_evidence")?.as_bytes());
    let determinism = determinism(links)?;
    let statistics = statistics(
        &payload["economic_result"],
        facts,
        &curve["benchmark"],
        binding,
    )?;
    Ok(Checked {
        ids: References::Backtest {
            evidence,
            determinism,
            strategy_definition,
        },
        facts: Some(desc),
        statistics: Some(statistics),
    })
}

#[cfg(test)]
#[test]
fn member_bytes_preserve_the_original_minute_determinism_digest() {
    let bodies = [
        ("execution_facts", json!({"op":"入账","cash":"100.00"})),
        (
            "close_curve",
            json!({"rows":[{"timestamp_ns":60_000_000_000_i64}]}),
        ),
        ("economic_result", json!({"events":[true,null,"\\\""]})),
    ];
    let members = bodies
        .iter()
        .map(|(key, body)| Member {
            key: key.to_string(),
            content: compact_text(body),
            descriptor: String::new(),
        })
        .collect::<Vec<_>>();
    let expected = hash(&json!([
        "ONLYALPHA_MINUTE_DETERMINISM_V1",
        hash(&bodies[0].1),
        hash(&bodies[1].1),
        hash(&bodies[2].1)
    ]));
    assert_eq!(determinism(&member_links(&members)).unwrap(), expected);
    assert!(determinism(&member_links(&members[1..])).is_err());
    assert!(parse(&format!(" {}", members[0].content)).is_err());
}
