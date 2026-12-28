//! 冻结的 BTCUSDT 分钟线。只装配公开入口，不接入队列或授予执行权。
#[path = "spot_day/mod.rs"]
mod golden;
#[path = "../../../examples/strategy/moving_average_strategy.rs"]
mod moving_average_strategy;
#[path = "spot_day/timing.rs"]
mod timing;

use moving_average_strategy::MovingAverageStrategy;
use onlyalpha_broker::Scope;
use onlyalpha_broker_virtual::NextOpenBroker;
use onlyalpha_data_source_binance::spot_archive::{OfficialSpotDayPins, SpotMinuteArchive};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    numeric::{OnlyDecimal, only_add},
    time::OnlyTimestamp,
    value::{OnlyMoney, OnlyQuantity},
};
use onlyalpha_runtime::{
    OnlyAlphaRuntime, RunConfiguration,
    trading::{
        NamedFactorExpr,
        backtest::{
            BoundCallbackBacktest, CompletedCallbackBacktest, PlaybackLimit,
            SingleInstrumentReplay, Source, VerifiedCallbackCompletion,
        },
        callback::FrozenFactor,
    },
};
use onlyalpha_strategy::{
    callback::{
        InstrumentStrategy, NativeInstrumentEntry, NativeInstrumentRegistry,
        NativeInstrumentStrategy, StrategyParameter, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use onlyalpha_wasm_host::{
    ResourceBudget,
    market_provider::{MarketInstallation, wit},
    sha256_hex,
    spot_market::{SpotMarket, SpotPolicy},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const START_MS: i64 = 1_796_083_200_000;
const RULES: &str = "d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8";
const CAPTURE_NS: i64 = 1_798_166_718_887_000_000;
const FINGERPRINT: &str = "1a0b9e917b0f71d46a9f385a8d551a9b785561c2ddb612deec2d8b7b8d4512d0";
const COMPONENT: &str = "cfedbbd9c01408d280376dd6710595ffcdb985eb8d9481422d7d51b444fec42b";
const PRODUCT: &str = "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN";

// 默认 2/3、0.01 BTC 始终走逐根核算表。另选 G16 时仅接受完整官方日和下列精确组合。
// 从原 CSV 的整分价格交叉相乘比较均线。按上一根目标及本根开盘计算本金和费用，
// 分别半偶取到 8 位。每个窗口保留无资金拒单的最大步长，另测最小名义额和资金不足。
struct Sample {
    fast: u8,
    slow: u8,
    target: String,
    measurement: Option<Expected>,
}

struct Expected {
    trades: u64,
    cash: &'static str,
    equity: &'static str,
    fees: &'static str,
    insufficient: usize,
}

impl Sample {
    fn selected(rows: i64) -> Result<Self> {
        let name = match env::var("ONLYALPHA_BENCH_G16") {
            Err(env::VarError::NotPresent) => {
                return Ok(Self {
                    fast: 2,
                    slow: 3,
                    target: "0.01".into(),
                    measurement: None,
                });
            }
            Ok(value) if rows == 1440 => value,
            _ => return Err("G16 计量只接受完整官方日和明确的窗口与目标量".into()),
        };
        let (window, target) = name.split_once('@').ok_or("G16 缺少窗口或目标量")?;
        let (fast, slow) = match window {
            "2/3" => (2, 3),
            "2/4" => (2, 4),
            "3/4" => (3, 4),
            _ => return Err("不受理的 G16 均线窗口".into()),
        };
        let (trades, cash, equity, fees, insufficient) = match name.as_str() {
            "2/4@0.01" => (370, "9738.50868521", "9738.50868521", "223.98342875", 0),
            "3/4@0.01" => (412, "9709.91995316", "9709.91995316", "249.45003872", 0),
            "2/3@0.1" => (523, "221.72686375", "6191.35886375", "3167.76447945", 0),
            "2/3@0.00009" => (523, "9991.19955398", "9996.57222278", "2.85098824", 0),
            "2/3@0.10226" => (523, "0.73789100", "6105.28357420", "3239.35595664", 0),
            "2/4@0.11662" => (370, "6950.48828703", "6950.48828703", "2612.09474595", 0),
            "3/4@0.11286" => (412, "6726.15659089", "6726.15659089", "2815.29313736", 0),
            "2/4@0.168" => (2, "9972.90345880", "9972.90345880", "19.95825111", 706),
            "2/4@0.16844" => (0, "10000", "10000", "0", 707),
            _ => return Err("未知 G16 样本，默认 2/3@0.01 请移除 ONLYALPHA_BENCH_G16".into()),
        };
        Ok(Self {
            fast,
            slow,
            target: target.into(),
            measurement: Some(Expected {
                trades,
                cash,
                equity,
                fees,
                insufficient,
            }),
        })
    }
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("原件超过大小上限".into());
    }
    Ok(bytes)
}

fn read(path: &Path, limit: u64, expected: &str) -> Result<Vec<u8>> {
    let bytes = read_limited(path, limit)?;
    if sha256_hex(&bytes) != expected {
        return Err("原件摘要不符".into());
    }
    Ok(bytes)
}

struct Inputs {
    archive: SpotMinuteArchive,
    rules: Vec<u8>,
    wasm: Vec<u8>,
    executable: String,
    rows: i64,
    sample: Sample,
}

impl Inputs {
    fn open() -> Result<Self> {
        let rows = match env::var("ONLYALPHA_BENCH_BARS").as_deref() {
            Err(env::VarError::NotPresent) | Ok("1440") => 1440,
            Ok("720") => 720,
            Ok("360") => 360,
            Ok("136") => 136,
            _ => return Err("仅接受 136、360、720 或 1440 根".into()),
        };
        let sample = Sample::selected(rows)?;
        let dir = PathBuf::from(env::var("ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR")?).join("spot");
        let manifest: Value = serde_json::from_slice(include_bytes!(
            "../../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json"
        ))?;
        let spot = &manifest["archives"]["spot"];
        let pin = |key: &str| spot[key].as_str().ok_or("缺少官方归档摘要");
        let pins = OfficialSpotDayPins {
            archive_sha256: pin("zip_sha256")?,
            checksum_sha256: pin("checksum_sha256")?,
            member_sha256: pin("csv_sha256")?,
        };
        if pins.archive_sha256 != "a5cfcc32116a9f642448b8de20f0862878810deddc610a8d7c9256bf5bbf031c"
            || pins.checksum_sha256
                != "4f574e635a64213b1b29a8bfcb7a6336ca9033aff86e7f168ceaa3e904709ff2"
            || pins.member_sha256
                != "e47a94c6c03fa18563145b3e975fc9f75314e3ca6e00a74ada1baf7dc0cd916c"
        {
            return Err("官方清单的现货原件与独立核算来源不符".into());
        }
        let archive = SpotMinuteArchive::open_official_day(
            &read_limited(&dir.join("official-zip.body"), 16 << 20)?,
            &read_limited(&dir.join("official-checksum.body"), 4096)?,
            &pins,
            START_MS,
        )?;
        read(&dir.join("original.csv"), 16 << 20, pins.member_sha256)?;
        let rules = read(
            Path::new(&env::var("ONLYALPHA_BACKTEST_RULES")?),
            128 << 10,
            RULES,
        )?;
        let wasm = read(
            Path::new(&env::var("ONLYALPHA_BACKTEST_MARKET_WASM")?),
            2_281_310,
            COMPONENT,
        )?;
        let executable = sha256_hex(&fs::read(env::current_exe()?)?);
        Ok(Self {
            archive,
            rules,
            wasm,
            executable,
            rows,
            sample,
        })
    }

    fn market(&self) -> Result<SpotMarket> {
        let at = OnlyTimestamp::from_unix_nanos(CAPTURE_NS.into()).to_datetime_exact()?;
        let budget = ResourceBudget {
            max_fuel_per_call: 50_000_000,
            ..ResourceBudget::default()
        };
        if budget.to_record()
            != json!({
                "max_memory_bytes":16777216,"max_table_elements":10000,"max_instances":16,
                "max_tables":16,"max_memories":4,"max_fuel_per_call":50000000,
                "max_certification_fuel":50000000,"max_artifact_bytes":16777216,
                "max_host_lift_bytes":16777216,"max_snapshot_bytes":262144,"max_output_items":100000
            })
        {
            return Err("市场资源预算与冻结值不同".into());
        }
        let market = SpotMarket::load(
            &self.wasm,
            MarketInstallation {
                artifact_sha256: COMPONENT.into(),
                declaration: wit::Declaration {
                    plugin_id: "onlyalpha-market-crypto".into(),
                    implementation: "rust-component".into(),
                    version: "0.11.1".into(),
                    products: vec!["CRYPTO_SPOT".into(), "CRYPTO_USDM".into(), PRODUCT.into()],
                },
                component_handles: 16,
            },
            budget,
            PRODUCT,
            &wit::SpotSymbolEvidence {
                exchange_info: self.rules.clone(),
                original_sha256: RULES.into(),
                captured_at: at.to_string(),
                source_ref: format!("exchangeInfo#{RULES}"),
            },
            "CRYPTO_UTC",
            "BINANCE",
        )?;
        if market.snapshot()["fingerprint"] != FINGERPRINT {
            return Err("规则原件、来源或采集时间与 V3 不符".into());
        }
        Ok(market)
    }

    fn assemble(&self, registry: &NativeInstrumentRegistry) -> Result<(Run, SpotPolicy)> {
        let market = self.market()?;
        let instrument = market.instrument();
        let end = START_MS + self.rows * 60_000;
        let window = self.archive.bars(instrument, START_MS, end)?;
        if window.bars().len() != self.rows as usize {
            return Err("分钟线数量不符".into());
        }
        let source = Source::new(
            window.id(),
            window.snapshot(),
            window.dataset_binding(),
            window.data_version(),
            0,
            self.rows as u64,
        )?;
        let replay = SingleInstrumentReplay::new_for_window(
            source,
            window.into_bars(),
            &OnlyTimestamp::from_unix_millis(START_MS.into()),
            &OnlyTimestamp::from_unix_millis(end.into()),
        )?;
        let factor = |alias, period| -> Result<FrozenFactor> {
            let expression = NamedFactorExpr::compile(alias, &format!("Mean($close, {period})"))?;
            Ok(FrozenFactor {
                revision: sha256_hex(expression.expr().canonical().as_bytes()),
                expression,
            })
        };
        let factors = [
            factor("fast", self.sample.fast)?,
            factor("slow", self.sample.slow)?,
        ];
        let bindings = factors
            .iter()
            .map(|f| {
                (
                    f.expression.name().to_owned(),
                    FactorBinding {
                        revision: f.revision.clone(),
                        expression_sha256: f.expression_sha256(),
                    },
                )
            })
            .collect();
        let entry = MovingAverageStrategy::ENTRY_POINT;
        let calendar = market.calendar().clone();
        let definition = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            sha256_hex(&registry.artifact_manifest(entry)?),
            bindings,
            [(
                "target_quantity".into(),
                StrategyParameter::Decimal(self.sample.target.parse()?),
            )]
            .into(),
            replay.strategy_input(&calendar)?,
        )?;
        let spec = instrument.specification();
        let quantity = OnlyQuantity::new(self.sample.target.parse()?, *spec.quantity_precision())?;
        let broker = NextOpenBroker::new(
            Scope::backtest(
                &"onlyalpha-backtest".parse()?,
                &"spot-day-bench".parse()?,
                &"virtual".parse()?,
                &"spot-cash".parse()?,
                &self.executable,
            )?,
            &self.executable,
            OnlyMoney::new("10000".parse()?, spec.settlement_currency().clone())?,
            "1.0002".parse()?,
            "0.9998".parse()?,
        )?;
        let configuration = RunConfiguration::next_open_cash_backtest(
            broker.scope(),
            instrument,
            broker.initial_cash(),
            &"moving-average".parse()?,
            broker.initial_cash(),
            &definition,
        )?;
        let strategy = registry.load(entry, definition)?;
        let policy = market.bind(&configuration, &"0.001".parse()?)?;
        Ok((
            Run {
                replay,
                broker,
                configuration,
                calendar,
                quantity,
                strategy,
                factors,
            },
            policy,
        ))
    }
}

struct Run {
    replay: SingleInstrumentReplay,
    broker: NextOpenBroker,
    configuration: RunConfiguration,
    calendar: OnlyTradingCalendar,
    quantity: OnlyQuantity,
    strategy: NativeInstrumentStrategy,
    factors: [FrozenFactor; 2],
}

impl Run {
    fn bind(&self, policy: &SpotPolicy, executable: &str) -> Result<BoundCallbackBacktest<'_>> {
        Ok(BoundCallbackBacktest::new(
            &self.replay,
            &self.broker,
            self.configuration.clone(),
            &self.calendar,
            &self.quantity,
            executable,
            &self.strategy,
            policy,
        )?)
    }
}

// 复演已确认规范紧凑字节。按 crates/json/src/parse.rs 的口径计初次读取和每个
// RawValue 的长度，键名只占所属对象的字节。借用已验的值，避免另建一棵整日树。
#[derive(Default)]
struct Encoding {
    nodes: usize,
    containers: usize,
    members: usize,
    work: u64,
    scratch: Vec<u8>,
}

impl Encoding {
    fn count(&mut self, bytes: usize, containers: usize) -> usize {
        self.nodes += 1;
        self.work += bytes as u64;
        self.containers = self.containers.max(containers);
        bytes
    }

    fn array(&mut self, rows: &[Value], depth: usize) -> Result<usize> {
        let mut bytes = 2 + rows.len().saturating_sub(1);
        for row in rows {
            bytes += self.value(row, depth + 1)?;
        }
        Ok(self.count(bytes, depth))
    }

    fn value(&mut self, value: &Value, depth: usize) -> Result<usize> {
        match value {
            Value::Array(rows) => self.array(rows, depth),
            Value::Object(fields) => {
                self.members = self.members.max(fields.len());
                let mut bytes = 2 + fields.len().saturating_sub(1);
                for (key, item) in fields {
                    self.scratch.clear();
                    serde_json::to_writer(&mut self.scratch, key)?;
                    bytes += self.scratch.len() + 1;
                    bytes += self.value(item, depth + 1)?;
                }
                Ok(self.count(bytes, depth))
            }
            scalar => {
                self.scratch.clear();
                serde_json::to_writer(&mut self.scratch, scalar)?;
                Ok(self.count(self.scratch.len(), 0))
            }
        }
    }
}

fn segments(history: &Value) -> Result<(Value, usize)> {
    let blocks = history["segments"].as_array().ok_or("缺少原始段")?;
    let mut commands = 0;
    let mut max_command = 0;
    let mut max_segment = 0;
    let mut max_records = 0;
    let mut total = 0;
    for block in blocks {
        let rows = block["records"].as_array().ok_or("缺少段内命令")?;
        let mut size = 0;
        for row in rows {
            let command = row.get(2).ok_or("命令原件缺失")?;
            let bytes = serde_json::to_vec(command)?.len();
            max_command = max_command.max(bytes);
            size += bytes;
        }
        if block["record_bytes"] != size {
            return Err("段内命令字节数与原件不符".into());
        }
        commands += rows.len();
        max_records = max_records.max(rows.len());
        max_segment = max_segment.max(size);
        total += size;
    }
    Ok((
        json!({
            "commands":commands, "segments":blocks.len(), "max_command_bytes":max_command,
            "max_segment_commands":max_records, "max_segment_record_bytes":max_segment,
            "record_bytes":total,
        }),
        total,
    ))
}

// 按 broker-virtual 的 Source::apply 计量已独立复核的每个输入和轨迹记录。
// BAR_REFERENCE 只保存摘要，输入仍须取回对应的完整冻结原柱。
fn venue_memory(replay: &SingleInstrumentReplay, steps: &[Value]) -> Result<Value> {
    let mut bars = replay.inputs().records().iter().enumerate();
    let mut inputs = 0usize;
    let mut records = 0usize;
    let mut buffer = Vec::new();
    for step in steps {
        let action = &step["action"];
        let kind = action["kind"].as_str().ok_or("缺少场所来源动作")?;
        buffer.clear();
        match kind {
            "CLOCK" | "DRAIN" => serde_json::to_writer(&mut buffer, &(kind, &action["at"]))?,
            "OPEN" => serde_json::to_writer(
                &mut buffer,
                &(
                    kind,
                    &action["sequence"],
                    &action["bar_start"],
                    &action["instrument"],
                    &action["open"],
                ),
            )?,
            "BAR_REFERENCE" => {
                let (index, input) = bars.next().ok_or("场所引用超出冻结行情")?;
                let bar = input.bar().to_record();
                if action["sequence"] != index + 1
                    || action["content"] != onlyalpha_broker::digest(&bar)
                {
                    return Err("场所引用与冻结原柱不符".into());
                }
                serde_json::to_writer(&mut buffer, &("BAR", index + 1, bar))?;
            }
            "COMMAND" => {
                let command = match action["ready"].as_bool() {
                    Some(true) => "COMMAND",
                    Some(false) => "NOT_READY",
                    None => return Err("缺少场所派发状态".into()),
                };
                serde_json::to_writer(&mut buffer, &(command, &action["command"]))?;
            }
            "PUBLISHED" => serde_json::to_writer(
                &mut buffer,
                &(kind, &action["identity"], &action["content"]),
            )?,
            _ => return Err("无法计量未知场所来源动作".into()),
        }
        inputs = inputs.checked_add(buffer.len()).ok_or("场所输入计量溢出")?;
        buffer.clear();
        serde_json::to_writer(&mut buffer, step)?;
        records = records
            .checked_add(buffer.len())
            .ok_or("场所轨迹计量溢出")?;
    }
    if bars.next().is_some() {
        return Err("场所来源缺少冻结行情引用".into());
    }
    let used = inputs.checked_add(records).ok_or("场所计量溢出")?;
    Ok(json!({"used":used, "input_bytes":inputs, "trace_record_bytes":records}))
}

// 借用正文顶层字段。主算释放前和独立复演后分别逐字节核对，避免另留两份整日缓冲。
// 重复键、节点、工作量和规范原文仍由 Runtime 独立严格校验。
struct Comparison<'a>(BTreeMap<String, &'a serde_json::value::RawValue>);

impl Comparison<'_> {
    fn check(&self, facts: &[Value], curve: &[Value], result: &Value) -> Result<()> {
        struct Compare<'a>(&'a [u8]);
        impl Write for Compare<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 = self
                    .0
                    .strip_prefix(bytes)
                    .ok_or_else(|| std::io::Error::other("回测原始字段逐字节比对失败"))?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        for key in ["execution_facts", "close_curve", "economic_result"] {
            let mut compare = Compare(self.0.get(key).ok_or("缺少对照原件")?.get().as_bytes());
            match key {
                "execution_facts" => serde_json::to_writer(&mut compare, facts)?,
                "close_curve" => serde_json::to_writer(&mut compare, curve)?,
                _ => serde_json::to_writer(&mut compare, result)?,
            }
            if !compare.0.is_empty() {
                return Err("完成正文含多余字节".into());
            }
        }
        Ok(())
    }
}

// 与真实子进程一样，交出正文后释放主算会话。仅保留计量字段。
struct Retained {
    facts: usize,
    input_bytes: usize,
    binding_bytes: usize,
}

impl Retained {
    fn capture(result: &CompletedCallbackBacktest) -> Result<Self> {
        let facts = result.session().facts();
        let mut input_bytes = 0;
        for fact in facts {
            input_bytes += serde_json::to_vec(fact.input())?.len();
        }
        Ok(Self {
            facts: facts.len(),
            input_bytes,
            binding_bytes: serde_json::to_vec(result.execution_binding().record())?.len(),
        })
    }
}

fn usage(
    replay: &SingleInstrumentReplay,
    retained: &Retained,
    verified: &VerifiedCallbackCompletion,
    bytes: usize,
    unfunded: bool,
) -> Result<Value> {
    use PlaybackLimit::*;
    let mut encoding = Encoding::default();
    let evidence = verified.causal_evidence();
    let events = verified.execution_facts();
    let event_array = encoding.array(events, 2)?;
    let curve = encoding.array(verified.close_curve(), 2)?;
    let economic = encoding.value(verified.economic_result(), 2)?;
    let causal = encoding.value(evidence, 2)?;
    // schema_version 的值是一个节点。其余四个根成员的容器已逐一实测。
    let empty = json!({"schema_version":1,"causal_evidence":{},"execution_facts":[],
                       "economic_result":{},"close_curve":[]});
    let envelope = serde_json::to_vec(&empty)?.len() - 4 * 2;
    if envelope + event_array + curve + economic + causal != bytes {
        return Err("完成封套计量与实际编码不符".into());
    }
    encoding.members = encoding.members.max(5);
    encoding.count(1, 0);
    encoding.count(bytes, 1);
    encoding.work += bytes as u64;

    // Playback 只计每行原始输入、逐件事件与补入权益之前的三个标记字段。
    let mut inputs = 0;
    for input in replay.inputs().records() {
        inputs += serde_json::to_vec(&input.record())?.len();
    }
    let mut markers = 0;
    for point in verified.close_curve() {
        let marker = json!({"bar_start_ns":point["bar_start_ns"],"bar_end_ns":point["bar_end_ns"],
                            "execution_prefix":point["execution_prefix"]});
        markers += serde_json::to_vec(&marker)?.len();
    }
    let event_bytes = event_array - 2 - events.len().saturating_sub(1);
    let checkpoint = &evidence["account_checkpoint"];
    let positions = checkpoint["positions"].as_object().ok_or("缺少仓位字典")?;
    let checkpoint_bytes = serde_json::to_vec(checkpoint)?.len();
    let (account, account_bytes) = segments(checkpoint)?;
    let (position, position_bytes) = match (unfunded, positions.len()) {
        (true, 0) if checkpoint["segments"] == json!([]) && retained.facts == 0 => (Value::Null, 0),
        (false, 1) => segments(positions.values().next().ok_or("缺少原始仓位")?)?,
        _ => return Err("执行事实、账户命令或仓位字典与样本不符".into()),
    };
    // checkpoint6 从完整检查点长度中逐项扣除 Account、Position 的原始命令字节。
    let reference_work = account_bytes + position_bytes;
    let protocol = evidence["protocol_records"]
        .as_array()
        .ok_or("缺少协议记录")?;
    let mut protocol_bytes = 0;
    for record in protocol {
        protocol_bytes += serde_json::to_vec(record)?.len();
    }
    if evidence["protocol"]["events"] != protocol.len()
        || evidence["protocol"]["bytes"] != protocol_bytes
        || reference_work > checkpoint_bytes
    {
        return Err("协议计量或检查点引用工作量与原件不符".into());
    }
    let source = &evidence["source"];
    let steps = source["steps"].as_array().ok_or("缺少来源步骤")?;
    let venue = venue_memory(replay, steps)?;
    let measured =
        |amount: usize, limit: PlaybackLimit| json!({"used":amount, "maximum":limit.maximum()});
    Ok(json!({
        "execution_facts":{"scope":"retained","used":retained.facts},
        "execution_input_bytes":{"scope":"retained","used":retained.input_bytes},
        "execution_binding_bytes":measured(retained.binding_bytes, BindingBytes),
        "playback_bytes":{"used":inputs.checked_add(event_bytes).and_then(|n|n.checked_add(markers)).ok_or("回放计量溢出")?},
        "playback_parts":{"market_inputs":inputs,"events":event_bytes,"markers":markers},
        "completion_bytes":{"used":bytes},
        "completion_parts":{"execution_facts":event_array, "economic_result":economic,
                            "close_curve":curve, "causal_evidence":causal, "envelope":envelope},
        "completion_nodes":{"used":encoding.nodes},
        "completion_container_depth":measured(encoding.containers, CompletionDepth),
        "completion_object_members":{"used":encoding.members},
        "parse_work_bytes":{"used":encoding.work,"maximum":64 * bytes as u64},
        "protocol":{"records":protocol.len(),"record_bytes":protocol_bytes},
        "virtual_memory_bytes":venue,
        "source_trace":{"steps":steps.len(),"scope":"envelope","encoded_bytes":serde_json::to_vec(source)?.len()},
        "checkpoint6_bytes":checkpoint_bytes,
        "checkpoint6_reference_bytes":{"used":reference_work,"maximum":checkpoint_bytes},
        "account":account, "position":position,
    }))
}

// 2/4@0.16844 在全日最低开盘价计入滑点及费用后也需 10000.21879274 USDT。
// 始终空仓，因而只要快线在上，下一根就应重新判断买入资金。
fn verify_unfunded(
    replay: &SingleInstrumentReplay,
    verified: &VerifiedCallbackCompletion,
) -> Result<()> {
    fn decimal(value: &Value) -> Result<OnlyDecimal> {
        Ok(value
            .as_str()
            .ok_or("缺少资金拒单对照的十进制数")?
            .parse()?)
    }

    let cash = "10000".parse::<OnlyDecimal>()?;
    let target = "0.16844".parse::<OnlyDecimal>()?;
    let result = verified.economic_result();
    let account = &result["final_account"];
    let evidence = verified.causal_evidence();
    if result["execution"] != json!({"transaction_count":0,"order_count":0,"trade_count":0})
        || [
            "orders",
            "trades",
            "facts",
            "final_positions",
            "final_allocations",
        ]
        .iter()
        .any(|&field| result[field] != json!([]))
        || evidence["protocol_records"] != json!([])
        || decimal(&account["equity"])? != cash
        || decimal(&account["trade_available"])? != cash
        || !decimal(&account["reserved"])?.is_zero()
        || !decimal(&account["market_value"])?.is_zero()
        || !decimal(&account["fees"])?.is_zero()
    {
        return Err("全日资金拒单后出现交易、持仓、费用或资金变动".into());
    }

    let bars = replay.inputs().records();
    let (end, rows) = verified
        .execution_facts()
        .split_last()
        .ok_or("缺少终止事实")?;
    if rows.len() != bars.len() * 2 || end["family"] != "END" {
        return Err("全日资金拒单应仅有逐根开盘、收盘与终止事实".into());
    }
    let close = |i: usize| bars[i].bar().close().value();
    let mut pending: Option<&Value> = None;
    for (i, pair) in rows.as_chunks::<2>().0.iter().enumerate() {
        let open = &pair[0]["body"];
        let bar = &pair[1]["body"];
        let input = &bar["raw_signal"]["input"];
        let point = &verified.close_curve()[i];
        if pair[0]["family"] != "OPEN"
            || pair[1]["family"] != "BAR"
            || input.get("position") != Some(&Value::Null)
            || input["open_orders"] != json!([])
            || decimal(&input["account"]["cash_available"])? != cash
            || decimal(&input["account"]["total_equity"])? != cash
            || point["execution_prefix"] != 0
            || point["account_sequence"] != 0
            || decimal(&point["nav"])? != cash
        {
            return Err(format!("第 {} 根未保持空仓、无待单和初始权益", i + 1).into());
        }
        if let Some(signal) = pending {
            let admission = &open["admission"];
            let proof = &admission["market_provenance"];
            let funding = &admission["contract"]["funding"];
            if open["signal"] != *signal
                || open["status"] != "REJECTED"
                || open["reason"] != "INSUFFICIENT_FUNDS"
                || admission["accepted"] != true
                || proof["verdict"] != "MODEL_ACCEPT"
                || proof["rules_snapshot"]["fingerprint"] != FINGERPRINT
                || decimal(&funding["total_reservation"]["amount"])? <= cash
            {
                return Err(format!("第 {} 根的市场准入或资金不足证据不符", i + 1).into());
            }
        } else if open["status"] != "NO_PENDING" {
            return Err(format!("第 {} 根应无待执行意图", i + 1).into());
        }
        let buy =
            i >= 3 && only_add(close(i), close(i - 1))? > only_add(close(i - 2), close(i - 3))?;
        pending = bar["policy"].get("signal");
        if buy != pending.is_some() {
            return Err(format!("第 {} 根买入意图与 2/4 均线不符", i + 1).into());
        }
        if let Some(signal) = pending
            && (signal["side"] != "BUY" || decimal(&signal["quantity"]["value"])? != target)
        {
            return Err(format!("第 {} 根买入方向或数量不符", i + 1).into());
        }
    }
    let signal = pending.ok_or("末根应有尚未执行的买入意图")?;
    if end["body"]
        != json!({
            "schema_version":1,"holdings":"RETAINED_AT_LAST_CLOSE","cancelled_orders":[],
            "signal":{"status":"CANCELLED","reason":"INPUT_EXHAUSTED","signal":signal}
        })
    {
        return Err("末根买入意图未在输入耗尽时单独取消".into());
    }

    // 分析报价以首开 59612.77、末收 59696.32 核算，不占用策略资金。
    let baseline = &evidence["baseline"];
    let quote = &baseline["entry_fee_quote"];
    if baseline["kind"] != "ANALYTICAL_ESTIMATE"
        || quote["venue_acceptance_proven"] != false
        || quote["rules_fingerprint"] != FINGERPRINT
        || decimal(&quote["quantity"]["value"])? != target
        || decimal(&quote["execution_price"]["value"])? != "59624.692554".parse::<OnlyDecimal>()?
        || decimal(&quote["gross_notional"]["amount"])?
            != "10043.18321380".parse::<OnlyDecimal>()?
        || decimal(&quote["charges"]["amount"])? != "10.04318321".parse::<OnlyDecimal>()?
        || !decimal(&quote["rebates"]["amount"])?.is_zero()
        || decimal(&baseline["initial_equity"])? != cash
        || decimal(&baseline["final_equity"])? != "10002.02174379".parse::<OnlyDecimal>()?
    {
        return Err("资金拒单对照的分析报价或基准权益不符".into());
    }
    Ok(())
}

fn order_usage<'a>(commands: impl Iterator<Item = &'a Value>) -> Result<Value> {
    let maximum = PlaybackLimit::OrderCommandBytes.maximum();
    let mut sizes = BTreeMap::<&str, Vec<usize>>::new();
    for op in [
        "CREATE",
        "FEE",
        "SPOT_FEE",
        "BEGIN_SUBMIT",
        "RECONCILE",
        "SUBMIT_RESULT",
        "CANCEL",
        "FAIL",
        "ACCEPT",
        "FILL",
        "CANCELLED",
        "EXPIRED",
        "FILLED",
        "REJECTED",
        "FAILED",
    ] {
        sizes.insert(op, Vec::new());
    }
    for command in commands {
        let op = command["op"].as_str().ok_or("订单命令缺少操作")?;
        let bytes = serde_json::to_vec(command)?.len();
        if bytes > maximum {
            return Err("留存订单命令超过原始上限".into());
        }
        sizes.get_mut(op).ok_or("未登记的订单命令")?.push(bytes);
    }
    let peaks: BTreeMap<_, _> = sizes
        .iter()
        .map(|(op, lengths)| (*op, lengths.iter().max()))
        .collect();
    Ok(json!({"scope":"committed","maximum":maximum,"peak":peaks,"bytes":sizes}))
}

fn main() -> Result<()> {
    let start = Instant::now();
    let inputs = Inputs::open()?;
    let read = Instant::now();
    static ENTRIES: [NativeInstrumentEntry; 1] =
        [NativeInstrumentEntry::of::<MovingAverageStrategy>()];
    let registry = NativeInstrumentRegistry::install(&inputs.executable, &ENTRIES)?;
    let (run, policy) = inputs.assemble(registry)?;
    let assembled = Instant::now();
    let bound = run.bind(&policy, &inputs.executable)?;
    let mut task = OnlyAlphaRuntime::new()?
        .backtest_callback(bound.request(&run.factors)?, Box::new(policy))?;
    let mut timings = timing::Callbacks::new(inputs.rows as usize);
    let created = Instant::now();
    task.run(|event, outcome| {
        timings.observe(event, &outcome);
        Ok(())
    })?;
    let ran = Instant::now();
    let (peak_facts, peak_bytes) = task.session().execution_preflight_peak();
    let orders = order_usage(task.session().recorded_order_commands()?)?;
    let counted = Instant::now();
    let result = task.finish()?;
    let finished = Instant::now();
    let mut bytes = Vec::new();
    let written = result.write_completion(&mut bytes)?;
    if written != bytes.len() {
        return Err("正文计量不一致".into());
    }
    let encoded = Instant::now();
    let binding = result.binding().fingerprint().to_owned();
    let summary = result.summary()?;
    let comparison = Comparison(serde_json::from_slice(&bytes)?);
    comparison.check(
        result.execution_facts(),
        result.close_curve(),
        result.session().economic_result(),
    )?;
    let retained = Retained::capture(&result)?;
    drop(result);
    let released = Instant::now();
    let (other, verifier) = inputs.assemble(registry)?;
    let independent = other.bind(&verifier, &inputs.executable)?;
    let request = independent.request(&other.factors)?;
    let runtime = OnlyAlphaRuntime::new()?;
    let reopened = Instant::now();
    let verified = runtime.verify_callback_completion(&request, &verifier, &bytes)?;
    let done = Instant::now();
    // 可选保留已复演的原字节，即使后续独立对照失败也能定位第一处分歧。
    if let Some(path) = env::var_os("ONLYALPHA_BENCH_COMPLETION") {
        fs::File::create_new(path)?.write_all(&bytes)?;
    }
    let comparing = Instant::now();
    let unfunded = inputs
        .sample
        .measurement
        .as_ref()
        .is_some_and(|m| m.trades == 0);
    comparison.check(
        verified.execution_facts(),
        verified.close_curve(),
        verified.economic_result(),
    )?;
    if verified.digest() != sha256_hex(&bytes)
        || verified.close_curve().len() != inputs.rows as usize
        || verified.binding().fingerprint() != binding
        || (summary.trade_count == 0) != unfunded
    {
        return Err("回测完成正文与独立复演不符".into());
    }
    // 统计独立复核过的开盘事实，避免把容量拒绝当成无信号或有效成交。
    let mut opens = 0;
    let mut filled = 0;
    let mut no_pending = 0;
    let mut first_rejection = None;
    let mut rejections = BTreeMap::<&str, usize>::new();
    for fact in verified
        .execution_facts()
        .iter()
        .filter(|f| f["family"] == "OPEN")
    {
        opens += 1;
        let body = &fact["body"];
        match body["status"].as_str() {
            Some("FILLED") => filled += 1,
            Some("NO_PENDING") => no_pending += 1,
            Some("REJECTED") => {
                first_rejection.get_or_insert(opens);
                let reason = body["reason"].as_str().ok_or("缺少开盘拒绝原因")?;
                *rejections.entry(reason).or_default() += 1;
            }
            _ => return Err("开盘状态不明确".into()),
        }
    }
    if opens != inputs.rows {
        return Err("开盘次数与输入不符".into());
    }
    let (purpose, golden) = if let Some(expected) = &inputs.sample.measurement {
        let bars: Vec<_> = run
            .replay
            .inputs()
            .records()
            .iter()
            .map(|input| input.bar().to_record())
            .collect();
        let expected_rejections = if expected.insufficient == 0 {
            BTreeMap::new()
        } else {
            BTreeMap::from([("INSUFFICIENT_FUNDS", expected.insufficient)])
        };
        let economic = verified.economic_result();
        if sha256_hex(&serde_json::to_vec(&bars)?)
            != "fccbb573203804fda37740d0a593fdac5dd12de8eec2dbe52292a9da6164370b"
            || economic["scope"]["schema_version"] != 5
            || economic["scope"]["account_checkpoint_version"] != 6
            || economic["run"]["status"] != "COMPLETED"
            || economic["reconciliation"]["status"] != "MATCHED"
            || economic["diagnostics"] != json!([])
            || summary.trade_count != expected.trades
            || filled != expected.trades
            || rejections != expected_rejections
            || first_rejection != (expected.insufficient > 0).then_some(8)
            || summary.final_cash.amount() != &expected.cash.parse::<OnlyDecimal>()?
            || summary.cluster_equity.amount() != &expected.equity.parse::<OnlyDecimal>()?
            || summary.cluster_fees.amount() != &expected.fees.parse::<OnlyDecimal>()?
        {
            return Err(format!("G16 计量样本与独立预期不符，拒单统计 {rejections:?}").into());
        }
        if unfunded {
            verify_unfunded(&run.replay, &verified)?;
        }
        ("G16_MEASUREMENT", Value::Null)
    } else {
        if let Some(bar) = first_rejection {
            return Err(
                format!("官方样本在第 {bar} 根发生意外拒单，拒单统计 {rejections:?}").into(),
            );
        }
        ("OFFICIAL_GOLDEN", golden::verify(&run.replay, &verified)?)
    };
    let checked = Instant::now();
    let mut resources = usage(&run.replay, &retained, &verified, bytes.len(), unfunded)?;
    // 每笔整单四条事实，每次持仓收盘增加一条。两组资金不足样本最后仍有
    // ADMIT 进入预检，拒绝后不留存。其他窗口的预检峰值应与最终留存量相等。
    let (facts, peak) = match &inputs.sample.measurement {
        Some(expected) => match (
            inputs.sample.fast,
            inputs.sample.slow,
            expected.insufficient,
        ) {
            (2, 3, 0) => (2794, 2794),
            (2, 4, 0) => (2187, 2187),
            (3, 4, 0) => (2351, 2351),
            (2, 4, 706) => (9, 10),
            (2, 4, 707) => (0, 1),
            _ => return Err("缺少 G16 计量样本的预检和留存预期".into()),
        },
        None => {
            let count = verified.economic_result()["facts"]
                .as_array()
                .ok_or("缺少执行事实")?
                .len();
            (count, count)
        }
    };
    if retained.facts != facts
        || peak_facts != peak
        || peak_bytes.cmp(&retained.input_bytes) != peak.cmp(&facts)
    {
        return Err(format!(
            "Session 预检峰值与原执行前缀不符，留存 {} 条 {} 字节，峰值 {peak_facts} 条 {peak_bytes} 字节",
            retained.facts, retained.input_bytes
        ).into());
    }
    resources["execution_preflight_peak"] = json!({"facts":peak_facts,"input_bytes":peak_bytes});
    resources["order_commands"] = orders;
    let intervals = timings.summarize(created, ran, verified.execution_facts())?;
    let measured = Instant::now();
    println!(
        "{}",
        json!({
            "clock":"REPLAY_UTC", "model":"MODEL_NEXT_OPEN", "basis":"FROZEN_SIMULATION",
            "bars":inputs.rows, "trades":summary.trade_count, "bytes":bytes.len(),
            "open":{"filled":filled,"no_pending":no_pending,"rejections":rejections,
                    "first_rejection_bar":first_rejection},
            "sha256":verified.digest(), "executable":inputs.executable, "binding":binding,
            "cash":summary.final_cash.amount().to_string(), "equity":summary.cluster_equity.amount().to_string(),
            "fees":summary.cluster_fees.amount().to_string(),
            "purpose":purpose, "golden":golden, "resources":resources, "intervals":intervals,
            "parameters":{"fast":inputs.sample.fast,"slow":inputs.sample.slow,"target_quantity":inputs.sample.target},
            "us":{
                "read":(read-start).as_micros(),"assemble":(assembled-read).as_micros(),
                "create":(created-assembled).as_micros(),"run":(ran-created).as_micros(),
                "count_commands":(counted-ran).as_micros(),
                "finish":(finished-counted).as_micros(),"encode":(encoded-finished).as_micros(),
                "retain_and_release":(released-encoded).as_micros(),
                "reassemble":(reopened-released).as_micros(),"verify":(done-reopened).as_micros(),
                "create_to_verified":(done-assembled).as_micros(),"total":(done-start).as_micros(),
                "post_verify":(checked-comparing).as_micros(),
                "measure":(measured-checked).as_micros(),
            },
        })
    );
    Ok(())
}
