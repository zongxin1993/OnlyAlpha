//! 整日分钟模拟的独立预期。先在原发布内核对关联，再比较跨 Run 的经济语义。
use super::{Value, sha256, string};
use bigdecimal::{BigDecimal, RoundingMode};
use onlyalpha::publication::Published;
use onlyalpha_json::{
    compact_array, compact_without_root_member, json, parse_record, record_fields,
};
use sha2::{Digest, Sha256};

const START: i64 = 1_796_083_200_000_000_000;
const MINUTE: i64 = 60_000_000_000;
const MARK: &str =
    include_str!("../../../test-data/crypto-backtest/binance-2026-12-01/mark/original.csv");
const INDEX: &str =
    include_str!("../../../test-data/crypto-backtest/binance-2026-12-01/index/original.csv");

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Economics {
    frozen: String,
    decisions: [u8; 32],
    execution: [u8; 32],
    accounts: [u8; 32],
    curve: String,
}

fn parse(raw: &str) -> Value {
    parse_record(raw.as_bytes(), raw.len()).unwrap()
}

// 整日验收按独立的 1,440 个时槽重建原始行，生产端和读取端均不能跳页。
pub(super) fn unpack_day(pages: &Value) -> Vec<Value> {
    unpack(pages, 1440)
}

fn unpack(pages: &Value, expected: usize) -> Vec<Value> {
    let mut rows = Vec::new();
    for page in pages.as_array().unwrap() {
        assert_eq!(page.as_object().unwrap().len(), 4);
        assert_eq!(page["first"], rows.len());
        let bytes =
            onlyalpha_domain::execution_history::decode_page_body(&page["body"], 9 << 20).unwrap();
        let raw = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(page["sha256"], sha256(raw.as_bytes()));
        let decoded = parse(raw);
        assert!(onlyalpha_json::compact_matches(&decoded, raw.as_bytes()));
        let Value::Array(batch) = decoded else {
            panic!("expected minute array")
        };
        assert_eq!(page["count"], batch.len());
        assert_eq!(batch.len(), (expected - rows.len()).min(128));
        rows.extend(batch);
    }
    assert_eq!(rows.len(), expected);
    rows
}

fn number(text: &str) -> BigDecimal {
    text.parse().unwrap()
}

fn at(minute: usize) -> i64 {
    START + minute as i64 * MINUTE
}

fn append<const N: usize>(trace: &mut Sha256, row: &Value, fields: [&str; N]) {
    trace.update(compact_array(&fields.map(|field| &row[field])));
}

fn decisions(rows: &[Value], perpetual: bool) -> [u8; 32] {
    let mut trace = Sha256::new();
    assert_eq!(rows.len(), 1440);
    for (i, row) in rows.iter().enumerate() {
        let minute = i + 1;
        assert_eq!(row["timestamp_ns"], at(minute));
        assert!(row["open_orders"].as_array().unwrap().is_empty());
        let positions = row["account"]["positions"].as_array().unwrap();
        assert_eq!(positions.len(), usize::from((956..966).contains(&minute)));
        if let Some(position) = positions.first() {
            assert_eq!(position["side"], "LONG");
            assert_eq!(number(string(&position["quantity"])), number("0.002"));
        }
        let decision = &row["decision"];
        let reason = match (perpetual, minute) {
            (false, 955) => "open-spot",
            (false, 965) => "close-spot",
            (false, _) => "hold-spot",
            (true, 955) => "open on day signal",
            (true, 965) => "reduce on day signal",
            (true, _) => "hold-perpetual",
        };
        assert_eq!(decision["reason"], reason);
        let intent = &row["intent"];
        assert_eq!(intent.is_null(), !matches!(minute, 955 | 965));
        // 现货 decision.identity 和 intent.reason 绑定本次运行的策略决定，按原委托单独核对。
        append(
            &mut trace,
            row,
            ["input_identity", "timestamp_ns", "close", "account"],
        );
        append(&mut trace, decision, ["reason", "target_quantity"]);
        append(
            &mut trace,
            intent,
            [
                "instrument",
                "side",
                "type",
                "price",
                "quantity",
                "time_in_force",
                "execution",
            ],
        );
    }
    trace.finalize().into()
}

fn execution(
    inputs: &[Value],
    trades: &Value,
    bars: &[Value],
    rows: &[Value],
    stats: &Value,
    perpetual: bool,
) -> [u8; 32] {
    let mut trace = Sha256::new();
    for event in inputs {
        assert_eq!(event["runtime"], stats["run_id"]);
        append(
            &mut trace,
            event,
            [
                "runtime_sequence",
                "time",
                "trading_day",
                "day_index",
                "revision",
                "op",
            ],
        );
        append(
            &mut trace,
            &event["payload"],
            [
                "outcome",
                "market_input",
                "strategy_rates",
                "fact",
                "mark_fact",
                "principal",
                "fee_budget",
            ],
        );
    }
    let mut admits = inputs.iter().filter(|e| e["op"] == "ADMIT");
    let mut fills = inputs.iter().filter(|e| e["op"] == "FILL");
    assert_eq!(trades.as_array().unwrap().len(), 2);
    for (i, minute, side, price) in [(0, 955, "BUY", "61050.00"), (1, 965, "SELL", "61060.00")] {
        let row = &rows[minute - 1];
        // 第 minute 个闭合回调发单，下一根柱才有成交资格。
        let bar = &bars[minute];
        if side == "BUY" {
            assert!(number(string(&bar["low"]["value"])) <= number(price));
        } else {
            assert!(number(string(&bar["high"]["value"])) >= number(price));
        }
        let intent = &row["intent"];
        let admission = admits.next().unwrap();
        let request = &admission["payload"]["request"];
        assert_eq!(admission["time"], at(minute));
        assert_eq!(intent["instrument"], stats["instrument_id"]);
        assert_eq!(intent["side"], side);
        assert_eq!(intent["type"], "LIMIT");
        assert_eq!(intent["time_in_force"], "GTC");
        assert_eq!(number(string(&intent["price"])), number(price));
        assert_eq!(number(string(&intent["quantity"])), number("0.002"));
        assert_eq!(request["side"], side);
        assert_eq!(request["execution_intent"]["position_mode"], "NETTING");
        assert_eq!(request["execution_intent"]["position_side"], "LONG");
        if perpetual {
            assert_eq!(intent["reason"], row["decision"]["reason"]);
            assert_eq!(intent["execution"], request["execution_intent"]);
            assert_eq!(
                intent["execution"]["position_effect"],
                if i == 0 { "OPEN" } else { "CLOSE" }
            );
            assert_eq!(
                intent["execution"]["exposure_constraint"],
                if i == 0 { "NONE" } else { "REDUCE_ONLY" }
            );
        } else {
            assert_eq!(
                row["decision"]["target_quantity"],
                if i == 0 { "0.002" } else { "0" }
            );
            assert_eq!(row["decision"]["identity"], intent["reason"]);
            assert_eq!(request["request_id"]["value"], intent["reason"]);
        }
        let event = fills.next().unwrap();
        if perpetual {
            assert_eq!(trades[i]["input"], *event);
        } else {
            let index = trades[i]["sequence"].as_u64().unwrap() as usize - 1;
            assert_eq!(&inputs[index], event);
            let hash = sha256(&onlyalpha_json::compact_bytes(event));
            assert_eq!(
                trades[i]["input"],
                json!({"page":index/128,"row":index,"sha256":hash})
            );
            assert_eq!(trades[i]["transaction"], format!("ETX-{hash}"));
        }
        let order = string(&admission["payload"]["order"]);
        assert_eq!(event["payload"]["order"], order);
        let broker = if perpetual {
            &event["payload"]["broker"]["record"]
        } else {
            &event["broker_record"]
        };
        let fill = &broker["payload"]["fill"];
        assert_eq!(fill["order_id"]["value"], order);
        trace.update(compact_without_root_member(fill, "order_id").unwrap());
        // 请求值可为指数形式，成交按市场精度补零。数值和声明的精度分别精确核对。
        for (field, expected, precision) in [
            ("price", price, 2),
            ("quantity", "0.002", if perpetual { 3 } else { 5 }),
        ] {
            for item in [request, fill] {
                assert_eq!(number(string(&item[field]["value"])), number(expected));
                assert_eq!(item[field]["precision"], precision);
            }
        }
        assert_eq!(fill["price"]["value"], price);
        assert_eq!(
            fill["quantity"]["value"],
            if perpetual { "0.002" } else { "0.00200" }
        );
        assert_eq!(fill["liquidity_side"], "TAKER");
        assert_eq!(event["time"], at(minute + 1));
        for field in ["ts_event", "ts_init"] {
            assert_eq!(fill[field]["unix_nanos"], event["time"]);
        }
        if !perpetual {
            assert_eq!(broker["payload"]["spot_fees"], json!([]));
        }
    }
    assert!(admits.next().is_none() && fills.next().is_none());
    trace.finalize().into()
}

fn funding(inputs: &[Value], slots: &[Value], flows: &Value, benchmark: &Value) {
    let holding = benchmark["funding"]["slots"].as_array().unwrap();
    assert_eq!(holding.len(), 3);
    assert_eq!(slots.len(), 3);
    assert_eq!(flows.as_object().unwrap().len(), 3);
    let mut posted = inputs.iter().filter(|e| e["op"] == "FUNDING");
    // 名义槽与官方毫秒分别固定。每笔在下一根分钟柱交付时入账。
    for (row, (minute, time, rate, mark, amount)) in slots.iter().zip([
        (0, "00:00:00Z", "0.00009087", "59586.80000000", "0.00000000"),
        (
            480,
            "08:00:00Z",
            "0.00009480",
            "60669.90000000",
            "0.00000000",
        ),
        (
            960,
            "16:00:00.007000Z",
            "0.00008935",
            "60998.32397826",
            "-0.01090040",
        ),
    ]) {
        let timing = &row["funding_timing"];
        assert_eq!(timing["slot_ns"], at(minute));
        let exact = at(minute) + if minute == 960 { 7_000_000 } else { 0 };
        for key in ["exact_ns", "cutoff_ns", "observed_ns"] {
            assert_eq!(timing[key], exact);
        }
        let pair = &row["facts"];
        let applied = posted.next().unwrap();
        assert_eq!(applied["time"], at(minute + 1));
        assert_eq!(applied["payload"]["mark_fact"], pair[0]);
        assert_eq!(applied["payload"]["fact"], pair[1]);
        assert_eq!(pair[1]["funding_time"], format!("2026-12-01T{time}"));
        assert_eq!(pair[0]["ts_event"], pair[1]["funding_time"]);
        assert_eq!(
            pair[0]["source_record_hash"],
            string(&pair[1]["source_record_hash"])
        );
        assert_eq!(number(string(&pair[0]["value"]["value"])), number(mark));
        assert_eq!(number(string(&pair[1]["rate"])), number(rate));
        let id = string(&pair[1]["fact_id"]);
        let entry = &flows[id];
        assert_eq!(entry["applied_at"], applied["time"]);
        assert_eq!(entry["cashflow"]["source_fact"], id);
        assert_eq!(entry["cashflow"]["amount"], amount);
        // 基准在零点截仓后才建仓，08:00 已持有，策略则只覆盖最后一槽。
        let slot = &holding[minute / 480];
        for key in ["slot_ns", "exact_ns", "observed_ns", "cutoff_ns"] {
            assert_eq!(slot[key], timing[key]);
        }
        assert_eq!(slot["application_ns"], at(minute + 1));
        assert_eq!(slot["source_fact"], id);
        assert_eq!(number(string(&slot["mark"])), number(mark));
        assert_eq!(number(string(&slot["rate"])), number(rate));
        assert_eq!(slot["quantity"], if minute == 0 { "0" } else { "0.002" });
        assert_eq!(
            slot["amount"],
            if minute == 480 { "-0.01150301" } else { amount }
        );
    }
    assert!(posted.next().is_none());
}

fn reference_prices(inputs: &[Value], references: &[Value], kind: &str, csv: &str, checksum: &str) {
    assert_eq!(references.len(), 1440);
    assert_eq!(sha256(csv.as_bytes()), checksum);
    let mut originals = csv.lines().skip(1);
    let mut observed = inputs.iter().filter(|e| e["op"] == kind);
    for minute in 1..=1440 {
        let mut row = originals.next().unwrap().split(',');
        assert_eq!(
            row.next().unwrap().parse::<i64>().unwrap() * 1_000_000,
            at(minute - 1)
        );
        let event = observed.next().unwrap();
        assert_eq!(event["payload"]["fact"], references[minute - 1]["facts"][0]);
        assert_eq!(event["time"], at(minute));
        assert_eq!(
            number(string(&event["payload"]["fact"]["value"]["value"])),
            number(row.nth(3).unwrap())
        );
    }
    assert!(originals.next().is_none() && observed.next().is_none());
}

// 同一时刻可能有多笔账务。先沿原序重算每个点，再核每分钟最后一个可见点。
fn drawdowns(points: &[Value], curve: &Value, stats: &Value) {
    let values = curve["equity_points"].as_array().unwrap();
    assert_eq!(values.len(), points.len());
    let mut peak = number("1000");
    let mut worst = number("0");
    for (point, value) in points.iter().zip(values) {
        let equity = number(string(&point["snapshot"]["equity"]));
        peak = peak.max(equity.clone());
        let drawdown = ((&equity - &peak) / &peak).with_scale_round(8, RoundingMode::HalfEven);
        assert_eq!(value["account_sequence"], point["account_sequence"]);
        assert_eq!(number(string(&value["nav"])), equity);
        assert_eq!(number(string(&value["high_water_mark"])), peak);
        assert_eq!(number(string(&value["drawdown"])), drawdown);
        worst = worst.min(drawdown);
    }
    assert_eq!(number(string(&stats["maximum_drawdown"])), worst);
}

fn accounts(
    timeline: &mut Value,
    curve: &Value,
    rows: &[Value],
    stats: &Value,
    perpetual: bool,
) -> [u8; 32] {
    let points = timeline.as_array_mut().unwrap();
    drawdowns(points, curve, stats);
    let mut trace = Sha256::new();
    for point in &mut *points {
        let state = point["snapshot"].as_object_mut().unwrap();
        assert_eq!(state.remove("runtime").unwrap(), stats["run_id"]);
        // 仓位凭证与维持保证金来源引用本次执行。保留全部数值、版本和时点。
        state.remove("position_evidence");
        if let Some(last) = state
            .get_mut("last_confirmed_maintenance")
            .and_then(Value::as_object_mut)
        {
            last.remove("source_ref");
        }
        append(
            &mut trace,
            point,
            [
                "account_sequence",
                "time",
                "source",
                "source_time",
                "external_cash_flow",
                "snapshot",
            ],
        );
    }
    let closes = curve["rows"].as_array().unwrap();
    assert_eq!(closes.len(), 1440);
    let margin = &curve["benchmark"]["margin"];
    if perpetual {
        assert_eq!(margin["occupied_margin"], "11.91736000");
        assert_eq!(margin["maintenance"].as_array().unwrap().len(), 1440);
    }
    let mut marks = MARK.lines().skip(1);
    let mut cursor = 0;
    for (i, close) in closes.iter().enumerate() {
        let minute = i + 1;
        let time = at(minute);
        assert_eq!(close["timestamp_ns"], time);
        while cursor + 1 < points.len() && points[cursor + 1]["time"].as_i64().unwrap() <= time {
            cursor += 1;
        }
        let account = &points[cursor]["snapshot"];
        for key in [
            "account_sequence",
            "execution_prefix",
            "nav",
            "high_water_mark",
            "drawdown",
        ] {
            assert_eq!(
                close[key], curve["equity_points"][cursor][key],
                "第 {minute} 分钟"
            );
        }
        let holding = (956..966).contains(&minute);
        let cash = match (perpetual, minute) {
            (_, ..=955) => "1000.00000000",
            (true, ..=960) => "999.93895000",
            (true, ..=965) => "999.92804960",
            (false, ..=965) => "877.90000000",
            (true, _) => "999.88698960",
            (false, _) => "1000.02000000",
        };
        let mut equity = number(cash);
        let fees = match (perpetual, minute) {
            (true, 956..=965) => "0.06105000",
            (true, 966..) => "0.12211000",
            _ => "0.00000000",
        };
        assert_eq!(account["fees"], fees, "第 {minute} 分钟");
        if perpetual {
            let mark = number(marks.next().unwrap().split(',').nth(4).unwrap());
            let maintenance = (&mark * number("0.002") * number("0.004"))
                .with_scale_round(8, RoundingMode::HalfEven);
            let estimate = &margin["maintenance"][i];
            assert_eq!(estimate["timestamp_ns"], time);
            assert_eq!(
                number(string(&estimate["maintenance_required"])),
                maintenance
            );
            if holding {
                equity += (&mark - number("61050")) * number("0.002");
                assert_eq!(account["occupied_margin"], "12.21000000");
                assert_eq!(
                    number(string(&account["maintenance_required"])),
                    maintenance
                );
            } else {
                assert_eq!(account["occupied_margin"], "0.00000000");
                assert_eq!(account["maintenance_required"], "0.00000000");
            }
        } else if holding {
            equity += number(string(&rows[i]["close"])) * number("0.002");
        }
        let equity = equity.with_scale_round(8, RoundingMode::HalfEven);
        assert_eq!(account["cash"], cash, "第 {minute} 分钟");
        assert_eq!(
            number(string(&account["equity"])),
            equity,
            "第 {minute} 分钟"
        );
        assert_eq!(number(string(&close["nav"])), equity);
    }
    trace.finalize().into()
}

fn check_directory(directory: &Value, source: &str, rows: &[&Value]) {
    assert_eq!(directory.as_object().unwrap().len(), 4);
    assert_eq!(directory["schema_version"], 2);
    assert_eq!(directory["source"], source);
    assert_eq!(directory["count"], rows.len());
    let pages = directory["pages"].as_array().unwrap();
    assert_eq!(pages.len(), rows.len().div_ceil(128));
    for (i, (page, items)) in pages.iter().zip(rows.chunks(128)).enumerate() {
        assert_eq!(
            page,
            &json!({"first":i*128,"count":items.len(),"sha256":sha256(&compact_array(items))})
        );
    }
}

pub(super) fn check(publication: &Published, record: &Value, stats: &Value) -> Economics {
    let perpetual = stats["market"] == "BINANCE_USDM";
    let input = &record["body"]["input"];
    let proof = &record["body"]["evidence"];
    assert_eq!(record["body"]["contract"], "ONLYALPHA_MINUTE_CAUSAL_V2");
    let observations = &unpack_day(&proof["observations"]);
    let bars = Value::Array(unpack_day(&input["bars"]));
    assert_eq!(
        input["minute"]["dataset"]["bars_fingerprint"],
        sha256(&onlyalpha_json::compact_bytes(&bars))
    );
    assert_eq!(input["runtime_work_id"], stats["run_id"]);
    assert_eq!(proof["configuration"]["runtime"], stats["run_id"]);
    assert_eq!(input["definition"], proof["definition"]);
    assert_eq!(
        input["strategy_revision"],
        stats["strategy_revision_fingerprint"]
    );
    assert_eq!(
        input["release"]["release_manifest_fingerprint"],
        stats["release_manifest_fingerprint"]
    );
    assert_eq!(input["start_ns"], START);
    assert_eq!(input["end_ns"], at(1440));
    // 同一组冻结行情、规则和策略，只有运行 ID 和由它派生的执行指纹不同。
    let mut binding = input["binding"].clone();
    assert_eq!(string(&binding["execution"]).len(), 64);
    binding.as_object_mut().unwrap().remove("execution");
    let frozen = sha256(&compact_array(&[
        &binding,
        &input["generation"],
        &input["release"],
        &input["strategy_revision"],
        &input["definition"],
        &input["factors"],
        &input["source"],
        &input["bars"],
        &input["minute"],
        &input["validation"],
        &input["start_ns"],
        &input["end_ns"],
    ]));
    // 独立读者已复核原件。按需解析成员子项，避免再复制 Broker 轨迹、检查点和全部账本。
    let facts = record_fields(publication.member("execution_facts").unwrap(), 6).unwrap();
    let result = record_fields(publication.member("economic_result").unwrap(), 32).unwrap();
    let mut events = parse(facts["inputs"]);
    let mut timeline = parse(result["account_equity_timeline"]);
    if perpetual {
        let economic = parse(result["facts"]);
        let count = usize::try_from(events["count"].as_u64().unwrap()).unwrap();
        let rows = unpack(&economic["pages"], count)
            .iter_mut()
            .map(|f| f["input"].take())
            .collect::<Vec<_>>();
        check_directory(
            &events,
            "economic_result.facts.input",
            &rows.iter().collect::<Vec<_>>(),
        );
        events = Value::Array(rows);
    } else {
        let execution = parse(result["execution"]);
        let expected = execution["transaction_count"].as_u64().unwrap() as usize;
        for (record, count) in [(&mut events, expected), (&mut timeline, 1441)] {
            assert_eq!(record["schema_version"], 2);
            assert_eq!(record["count"], count);
            *record = Value::Array(unpack(&record["pages"], count));
        }
    }
    let inputs = events.as_array().unwrap();
    let flows = parse(facts["funding"]);
    let curve = publication.member("close_curve").unwrap();
    let mut parsed_curve = parse(curve);
    if perpetual {
        // 按实库整日的独立长度和页原文还原三组值，继续逐笔对照账户与官方 MARK。
        for (path, count) in [
            ("/rows", 1440),
            ("/equity_points", timeline.as_array().unwrap().len()),
            ("/benchmark/margin/maintenance", 1440),
        ] {
            let record = parsed_curve.pointer_mut(path).unwrap();
            assert_eq!(record.as_object().unwrap().len(), 3);
            assert_eq!(record["schema_version"], 2);
            assert_eq!(record["count"], count);
            assert_eq!(
                record["pages"].as_array().unwrap().len(),
                count.div_ceil(128)
            );
            *record = Value::Array(unpack(&record["pages"], count));
        }
        assert_eq!(proof["configuration"]["perpetual"]["margin_mode"], "CROSS");
        // 单日固定 1440 个 MARK、1440 个 INDEX 和 3 个结算槽，跨角色不重置页号。
        let reference = &input["minute"]["references"];
        assert_eq!(reference.as_object().unwrap().len(), 3);
        assert_eq!(reference["schema_version"], 2);
        assert_eq!(reference["count"], 2883);
        assert_eq!(reference["pages"].as_array().unwrap().len(), 23);
        let originals = unpack(&reference["pages"], 2883);
        let source_rows = originals.iter().collect::<Vec<_>>();
        check_directory(
            &proof["configuration"]["perpetual"]["source_rows"],
            "input.minute.references.MARK+INDEX+FUNDING",
            &source_rows,
        );
        let scope = parse(result["scope"]);
        check_directory(
            &scope["perpetual"]["source_rows"],
            "configuration.perpetual.source_rows",
            &source_rows,
        );
        reference_prices(
            inputs,
            &originals[..1440],
            "MARK",
            MARK,
            "eff6e9110d36016800c32375181ad6f31582d6e66eeff32aa72b39a28dc827c2",
        );
        reference_prices(
            inputs,
            &originals[1440..2880],
            "INDEX",
            INDEX,
            "bd4060926dfed98c7d947dee4839371b81f566752b7cdea047c7f4f14f976d86",
        );
        funding(
            inputs,
            &originals[2880..],
            &flows,
            &parsed_curve["benchmark"],
        );
    } else {
        assert_eq!(input["minute"]["references"], json!({}));
        assert!(flows.is_null() && !inputs.iter().any(|e| e["op"] == "FUNDING"));
        assert_eq!(
            inputs
                .iter()
                .filter(|e| e["op"] == "SPOT_VALUATION")
                .count(),
            1440
        );
    }
    let events_digest = execution(
        inputs,
        &parse(result["trades"]),
        bars.as_array().unwrap(),
        observations,
        stats,
        perpetual,
    );
    drop(events);
    Economics {
        frozen,
        decisions: decisions(observations, perpetual),
        execution: events_digest,
        accounts: accounts(&mut timeline, &parsed_curve, observations, stats, perpetual),
        curve: sha256(curve.as_bytes()),
    }
}
