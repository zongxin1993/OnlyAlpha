//! 官方原件独立定点核算的只读对照。只在第二个 Runtime 验完正文后调用。
//! 表中所有金额均以 10⁻⁸ USDT 计，价格以分计，持仓位 1 表示 0.01 BTC。
mod account;
mod events;

use super::{FINGERPRINT, Result, START_MS};
use onlyalpha_domain::{base::OnlyDomainModel, numeric::OnlyDecimal};
use onlyalpha_runtime::trading::backtest::{SingleInstrumentReplay, VerifiedCallbackCompletion};
use onlyalpha_wasm_host::sha256_hex;
use serde_json::{Value, json};

const DAY: &[u8] =
    include_bytes!("../../../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv");
const DIGEST: &str = "d77c01ec365a0be3e0c37ce879e13d68cbaa847b015ec4c376fda5b2981b4f3e";
const DAY_BARS: &str = "fccbb573203804fda37740d0a593fdac5dd12de8eec2dbe52292a9da6164370b";
const START: i64 = START_MS * 1_000_000;
const MINUTE: i64 = 60_000_000_000;
const INITIAL: i64 = 1_000_000_000_000;

struct Row {
    bar: usize,
    open: i64,
    close: i64,
    side: Option<&'static str>,
    principal: i64,
    fee: i64,
    cash: i64,
    held: bool,
    equity: i64,
    target: bool,
}

impl Row {
    fn start(&self) -> i64 {
        START + (self.bar as i64 - 1) * MINUTE
    }

    fn end(&self) -> i64 {
        self.start() + MINUTE
    }

    fn intent(&self) -> Option<&'static str> {
        (self.held != self.target).then_some(if self.target { "BUY" } else { "SELL" })
    }
}

fn reference() -> Result<Vec<Row>> {
    if sha256_hex(DAY) != DIGEST {
        return Err("官方日独立核算表摘要不符".into());
    }
    let mut rows = Vec::with_capacity(1440);
    for line in std::str::from_utf8(DAY)?.lines() {
        let fields: Vec<_> = line.split(',').collect();
        let [
            bar,
            open,
            close,
            side,
            principal,
            fee,
            cash,
            held,
            equity,
            target,
        ]: [&str; 10] = fields.try_into().map_err(|_| "核算表列数不符")?;
        if bar.parse::<usize>()? != rows.len() + 1
            || !matches!(held, "0" | "1")
            || !matches!(target, "0" | "1")
        {
            return Err("核算表序号、持仓或目标错误".into());
        }
        rows.push(Row {
            bar: rows.len() + 1,
            open: open.parse()?,
            close: close.parse()?,
            side: match side {
                "B" => Some("BUY"),
                "S" => Some("SELL"),
                "-" => None,
                _ => return Err("核算表方向错误".into()),
            },
            principal: principal.parse()?,
            fee: fee.parse()?,
            cash: cash.parse()?,
            held: held == "1",
            equity: equity.parse()?,
            target: target == "1",
        });
    }
    if rows.len() != 1440 {
        return Err("核算表未覆盖完整 UTC 日".into());
    }
    Ok(rows)
}

// 算式只接受已固定摘要的表内整数。使用一次有符号半偶取整，不经过浮点。
fn rounded(n: i128, d: i128) -> i64 {
    let q = n / d;
    let twice = 2 * (n % d).abs();
    let adjust = twice > d || (twice == d && q % 2 != 0);
    i64::try_from(if adjust { q + n.signum() } else { q }).expect("固定样本定点范围")
}

// 纳秒时间按十进制字符串写入事实，不接受同值的 JSON 数字或其他拼写。
fn matches_ns(value: &Value, expected: i64) -> bool {
    value
        .as_str()
        .is_some_and(|actual| actual == expected.to_string())
}

fn decimal(label: &str, value: &Value, expected: i64, scale: u8) -> Result<()> {
    let actual = value
        .as_str()
        .ok_or_else(|| format!("缺少十进制字段 {label}"))?;
    // 各事实的零值可能是 0、0.00000000 或 0E-8。精确比较数值，禁止舍入实际值。
    if actual.parse::<OnlyDecimal>()? != format!("{expected}E-{scale}").parse::<OnlyDecimal>()? {
        return Err(format!("{label} 预期 {expected}E-{scale}，实际 {actual}").into());
    }
    Ok(())
}

fn amounts(record: &Value, expected: &[(&str, i64)]) -> Result<()> {
    for &(key, amount) in expected {
        decimal(key, &record[key], amount, 8)?;
    }
    Ok(())
}

fn array<'a>(record: &'a Value, field: &str) -> Result<&'a [Value]> {
    record[field]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("缺少数组 {field}").into())
}

pub(super) fn verify(
    replay: &SingleInstrumentReplay,
    verified: &VerifiedCallbackCompletion,
) -> Result<Value> {
    let day = reference()?;
    let inputs = replay.inputs().records();
    let rows = day.get(..inputs.len()).ok_or("行情超出日历范围")?;
    if rows.len() == day.len() {
        // 整日另核对与 Backend 同一组 OnlyBar，覆盖未进入均线的价格、成交量等字段。
        let bars: Vec<_> = inputs.iter().map(|input| input.bar().to_record()).collect();
        if sha256_hex(&serde_json::to_vec(&bars)?) != DAY_BARS {
            return Err("整日规范行情摘要与冻结的官方日不符".into());
        }
    }
    let result = verified.economic_result();
    let scope = &result["scope"];
    if scope["schema_version"] != 5
        || scope["account_checkpoint_version"] != 6
        || scope["admission_limits"] != json!({"schema_version":1,"kind":"NO_CUMULATIVE_LIMIT"})
        || scope["currency"]["code"] != "USDT"
        || scope["currency"]["precision"] != 8
        || scope["instruments"][0]["id"] != "BTCUSDT.BINANCE"
        || scope["instruments"][0]["price_precision"] != 2
        || scope["instruments"][0]["quantity_precision"] != 5
        || result["run"]["initial_time"]["unix_nanos"] != START
        || result["run"]["final_time"]["unix_nanos"] != rows.last().ok_or("空窗口")?.end()
        || result["run"]["status"] != "COMPLETED"
        || result["reconciliation"]["status"] != "MATCHED"
        || result["diagnostics"] != json!([])
        || verified.close_curve().len() != rows.len()
    {
        return Err("有限现金配置、时间窗、收尾或对账不符".into());
    }
    amounts(scope, &[("initial_cash", INITIAL)])?;
    let trades = rows.iter().filter(|r| r.side.is_some()).count();
    let mut facts = events::Events::new(verified, trades)?;
    let mut account = account::Timeline::new(verified)?;
    for (row, input) in rows.iter().zip(inputs) {
        let bar = row.bar;
        let mut check = || -> Result<()> {
            facts.open(row, input)?;
            account.bar(row, &verified.close_curve()[bar - 1])?;
            facts.close(row, input, &rows[..bar], account.cost)
        };
        check().map_err(|e| format!("官方日第 {bar} 根核对失败，{e}"))?;
    }
    facts.finish()?;
    account.finish(result)?;
    Ok(json!({
        "csv_sha256":DIGEST, "equity_points":account.count,
        "maximum_drawdown":result["runtime_performance"]["summary"]["maximum_drawdown"],
        "realized_pnl":result["final_account"]["realized_pnl"],
        "unrealized_pnl":result["final_account"]["unrealized_pnl"],
        "quantity":result["final_positions"][0]["snapshot"]["quantity"],
        "cancelled_at_end":rows.last().and_then(Row::intent)
    }))
}
