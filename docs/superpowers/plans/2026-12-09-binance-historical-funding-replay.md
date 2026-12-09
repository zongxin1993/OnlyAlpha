# Binance 真实数据单次资金费模拟回放 V4

本期以真实 Tardis 原行、同日 Binance 官方归档和冻结的 OnlyAlpha 模拟规则，验收 **2026-12-01 08:00:00.000 UTC**（`1796112000000` ms）Binance Global USDⓈ-M BTCUSDT 线性永续的单次普通资金费结算。参考 NautilusTrader 原生回测的做法，固定行情、规则和明确的时钟，独立核对成交后持仓、资金费及重复处理。继续采用 OnlyAlpha 的现有标记价绑定和统一 Runtime。[NautilusTrader 金额和时间测试](https://github.com/nautechsystems/nautilus_trader/blob/v2.0.0rc10/crates/backtest/tests/integration/exchange.rs#L2401-L2572) · [NautilusTrader 重复边界测试](https://github.com/nautechsystems/nautilus_trader/blob/v2.0.0rc10/crates/backtest/tests/integration/exchange.rs#L3402-L3573) · [ADR 0152](../../adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md#22-research-纯因子向量化--backtest--sim--live-统一事件主循环)

基线为 `98f1b806784f1393685a36b4757626f11dcf5fdf`，工作树为 `codex/backend-root-src`。宪章影响为 NO。审批后按本计划执行。实施限 Binance 数据插件、`examples/backtest`、`test-data/crypto-backtest` 内的必要改动。交易内核、正式 WIT、市场插件、产品后端及现有依赖不在实施范围。若既有公开接口无法满足用例，保留最小反例并停下，另行规划。后端第 3–5 步依旧暂停，原后端发现按其原计划管理。[Constitution 第 4–7 节](../../../PROJECT_CONSTITUTION.md#4-fundamental-invariants) · [既有离线回测](./2026-12-09-binance-usdm-archive-backtest.md)

## 1. 核验原件，冻结模拟规则

### Tardis 原始结算记录

- 用已经留存的 `target/binance-replay-funding-2026-12-01/acquisition-20261209T063849.853990Z`。`tardis-target` 的来源是 `/v1/data-feeds/binance-futures`，`from=2026-12-01`、`offset=485`、`sliceSize=3`，过滤 `[{"channel":"fundingRate","symbols":["btcusdt"]}]`。Tardis 采集窗口为 `[08:05, 08:08) UTC`。保留请求 URI、取回时间、HTTP 状态、响应头和收到的 gzip 字节。用以下独立预期及留存原件重新核验，实施前冻结版本化来源清单。原件在受控 `target/` 保留供内部离线复核。[Tardis 采集语义](https://docs.tardis.dev/historical-data-details/binance-futures#captured-real-time-channels) · [原始数据接口](https://docs.tardis.dev/api/http-api-reference#data-feeds-exchange) · [Tardis 留存条款](https://docs.tardis.dev/faq/general#can-i-keep-using-the-data-after-my-subscription-ends)
- gzip 正文 SHA-256 为 `73298cf2776bf4891f345f5111ee530c87429d5b8c1f75eb78fd80c7c1cefb1a`，解码 NDJSON SHA-256 为 `374ef8000b1b897fc60da376d2ad4c782d792fc12c058b84fe6f6f42de4fdee8`。直接从 gzip 解码，和留存的 NDJSON 字节对照。目标为零基第 `0` 行，整行含时间前缀、去除行结束符后的 SHA-256 为 `a7b7d8ad4d273062a7c99274db864e0c3787cc255d9d93ce12c5708d9d1979b8`。精确读取 `2026-12-01T08:05:00.0209327Z`、`btcusdt@fundingRate`、`generated=true`、`symbol=BTCUSDT`、`rateType=Regular`、`fundingTime=1796112000000`、`fundingRate="0.00009480"`、`markPrice="60669.90000000"`。保留原十进制字符串，计算使用精确十进制。Binance 当时的 HTTP 原页、发布时间及实时接收时间记为未知。[Binance 资金费返回字段](https://developers.binance.com/en/docs/catalog/core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/market-data#get-funding-rate-history)
- 在完整冻结响应内核对目标，缺行只表明该采集窗缺记录。等价的重复观察保留各自原行、采集时间及行号，按采集时间与行号选主证据，一次经济结算最多生成一对事实。同一结算的经济字段冲突、精度或来源不符、窗内出现另一个结算时停止。窗外 `fundingTime=1796140800007` 仅作保留的独立观察，维持毫秒原值，不纳入验收。窗内也禁止取整或补值。

### Binance 同日官方归档

用留存的四份官方 `.zip.CHECKSUM`、ZIP、CSV 与取回记录。每类核对完整 URI、角色、ZIP 与官方校验和、唯一预期 CSV 成员的名字和原字节摘要。文件名均为 `BTCUSDT-1m-2026-12-01.zip`，CSV 与其同名。匹配下表给出的独立预期，之后原件与清单仍须由离线专项重算核验。若供应商换版，保留差异并停止，待确认新版本。[Binance Public Data 校验规则](https://github.com/binance/binance-public-data#checksum)

| 角色 | 官方目录相对于 `data.binance.vision/data/` | ZIP SHA-256 | CSV SHA-256 |
| --- | --- | --- | --- |
| Spot | `spot/daily/klines/BTCUSDT/1m/` | `a5cfcc32116a9f642448b8de20f0862878810deddc610a8d7c9256bf5bbf031c` | `e47a94c6c03fa18563145b3e975fc9f75314e3ca6e00a74ada1baf7dc0cd916c` |
| USDⓈ-M Contract | `futures/um/daily/klines/BTCUSDT/1m/` | `6ba8499ddaae539e72e75a21d1b9598d5aff5f6cea5f3ceda640ba7c000e23d4` | `2e8df214cdf2dfaa0e62a64275f4823f730ae82f68984e0f1ec5c0f9c2bd174d` |
| USDⓈ-M MARK | `futures/um/daily/markPriceKlines/BTCUSDT/1m/` | `5399971e6c8ab4c8491e582ae307872dd69c6f4fa4c400de95b56ca49b60a8be` | `eff6e9110d36016800c32375181ad6f31582d6e66eeff32aa72b39a28dc827c2` |
| USDⓈ-M INDEX | `futures/um/daily/indexPriceKlines/BTCUSDT/1m/` | `163aac7113d85e8820e8df13a201826825ccff90a3684be980789f7a6975c844` | `bd4060926dfed98c7d947dee4839371b81f566752b7cdea047c7f4f14f976d86` |

- 每类严格验证 `[2026-12-01, 2026-12-02) UTC` 的 1,440 个唯一、连续且按序的一分钟开盘槽。Spot 为微秒，`close = open + 60,000,000 − 1`，其余为毫秒，`close = open + 60,000 − 1`，然后转换为规范分钟闭合时刻。07:59 槽分别以 `07:59:59.999999`、`07:59:59.999` 闭合，规范时刻同为 `08:00:00`。保留既有毫秒 Spot 归档行为。把 Spot 绑定为 `BTCUSDT.BINANCE`、USDⓈ-M 绑定为 `BTCUSDT-PERP.BINANCE`，各角色通过官方路径和冻结清单确认。[Binance 现货归档时间单位](https://github.com/binance/binance-public-data#spot)
- 核对 MARK 官方 CSV 的 `08:00` 开盘字段 `60669.90000000` 与 Tardis 同行结算标记价精确一致。四类均核验并绑定 `[07:54, 08:00)` 的六个开盘槽。Spot 用于核对同日覆盖。Contract 进入永续策略和撮合，普通 MARK 用于估值，INDEX 绑定来源切片。08:00 分钟整根 MARK 不进入策略或 Runtime。尽管 07:59 普通 MARK 的收盘值也相同，结算引用的 MARK 仍须从 Tardis 原行同时间、同标的的价格字段单独派生。仅相同数值不足以接受替代。

### OnlyAlpha 冻结模拟规则

- 冻结专用于本场景的版本、规则原件、确定性规范编码及其 SHA-256，将输入来源、适用区间、编译 policy 指纹及运行配置绑定到同一 Run。使用现行 v2 compiled policy 和 `OnlyStaticLimitRules::from_compiled_policy_json` 公开读入路径。按现有合成永续政策先例编制受控夹具，保持政策与配置中经济参数完全一致。记录规则作者、来源及用途为 OnlyAlpha 离线模拟，市场产品字段保留 Runtime 所需 `BINANCE_USDM`，模拟规则的身份、provider 语义版本、规则用途及结果标签明确写为模拟。无需调用要求官方发布出处的历史 Reference 构造。以规则原件和现有规范编码独立核对 policy 与绑定指纹，拒绝任何以现行 Live、旧 9 月或历史规则标识冒充本场景的输入。受控夹具与独立预期随源码冻结，不能由待验程序自报摘要完成验收。[现有合成永续策略夹具](../../../test-data/execution/linear-perpetual.json) · [现有公开入口先例](../../../crates/runtime/src/tests/perpetual_backtest.rs)
- 同一 UTC 半开有效期 `[2026-12-01 07:54:00, 08:01:00)` 覆盖市场和模拟账户，选版 `as_of=07:54:00`。受控资金费规则为每 8 小时整点周期、UTC 零点锚定、使用同一结算的 exact MARK，场景内唯一到期边界为 08:00。订单价格步长 `0.10 USDT`，数量最小值和步长 `0.001 BTC`，最小名义额 `5 USDT`。线性合约乘数 `1`，`NETTING/CROSS`，初始模拟现金 `100.00000000 USDT`，杠杆 `10`，连续保证金档覆盖名义额 `0–100,000 USDT`，起始和维持保证金比例分别为 `0.10`、`0.004`，两项截距均零。价格表示精度 2 位、数量 3 位、USDT 现金 8 位 HalfEven。冻结费率为 maker `0.0002`、taker `0.0005` 和零独立券商佣金。估值参考和费率输出保留来源原值精度。冻结配置和投影比例，覆盖从开仓到终止，缺参数、覆盖不全、场景外换版或投影不合即拒绝。
- **高保真历史回放的后续验收**仍须取得该经济窗内 Binance 实际生效且标的匹配的官方规则原件，核验其版本、官方发布时间、观测时间、有效期、合约规格及真实资金费日程和例外，逐项可追溯到对应字节及 SHA-256。需证明规则当时有效并按实际可用时间验证可见性。八小时周期和回放延迟均是本期模拟参数。本期结论限真实源驱动的单次模拟结算。官方 K 线的整日覆盖与整个资金费日程、全日回测是独立验收事项。

## 2. 走现有插件和 Runtime 的正常入口

- 用 Binance 数据插件复用现有归档解析及类型化事实，在离线装配中从可信来源清单核验实际收到的正文、CSV、原行及已冻结的场景规则。固定目标经济时间为 `08:00:00.000`、Tardis 采集为 `08:05:00.0209327`、OnlyAlpha 取得原件的实际时间见证据记录、离线结算配对可见时间为 `08:00:20`。普通 MARK/INDEX 在规范闭合后 1 秒可见，Contract 和 Spot 在规范闭合时可见。模拟可见时点早于已知 Tardis 采集，专用于受控模拟。保留既有 Binance REST/WASM 的真实接收语义。
- 普通 MARK、INDEX、exact MARK 和 rate 使用统一的离线来源 `BINANCE_USDM_FUNDING_SIM_REPLAY` 和冻结的数据版本，在 `perpetual.source` 绑定并核验。各事实分别保留官方归档或 Tardis 原行的出处。exact MARK 与 rate 共用标的、结算经济时间、来源序列、证据 ID、规范原行摘要及可见时点，分别保留事实 ID。原始行摘要单独绑定。普通 MARK 使用 `open_ms / 60_000`，结算配对使用 `fundingTime / 60_000`。同经济时点先可见普通 MARK，再可见结算配对。断言普通 MARK 到 exact MARK 的源序列严格递增、配对身份完整，资金费事实绑定的 `mark_fact_id` 指向 exact MARK 和原行。
- `examples/backtest` 接入 `usdm_perpetual --funding-sim-archive-dir <目录>`，复用 `OnlyAlphaRuntime::backtest_perpetual` 和现有券商的正常回放路径，保留无参数和 `--archive-dir` 行为。冻结独立来源清单、可见性规则版本、规范 source cut、受控策略、policy 指纹和真实 clock steps，通过既有配置与请求指纹绑定进 `RunBinding`。策略只开仓。插件和示例负责解析、验证和装配，交易经济语义仍由 Runtime 持有。原始大件留在 `target/`，不随源码发布。

## 3. 同一专项入口验收金额、时钟、防重复和失败分支

- 用现有下一根 Contract K 线限价撮合规则预先写定独立结果。`07:56:00` 读取刚闭合的 07:55 Contract 收盘 `60593.20`，仅下 `BUY OPEN LONG NETTING GTC`、`0.002 BTC`、限价 `60593.30 USDT`。下一根 07:56 Contract 最低价 `60593.20`，预期在规范闭合 `07:57:00` 恰好一笔 TAKER 成交，数量 `0.002 BTC`、价格 `60593.30 USDT`，成交后持仓保持到终止。断言保护带 `[07:59:45, 08:00:15]` 无成交。只使用输入原行和公开撮合规则写预期，逐项比较真实委托、成交及结算持仓。
- 写定资金费的十进制预期 `−0.002 × 1 × 60669.90000000 × 0.00009480 = −0.01150301304 USDT`，按 8 位 HalfEven 入账 `−0.01150301 USDT`。独立预期成交手续费 `0.06059330 USDT`，扣成交费后现金 `99.93940670 USDT`，入账后现金 `99.92790369 USDT`。分别核对唯一资金费事实、账本条目、成交手续费、估值和保证金分类及余额差。终点采用 exact MARK 时，独立预期未实现收益 `+0.15320000 USDT`、维持保证金 `0.48535920 USDT`。按成交名义额 `0.002 × 60593.30` 和初始比例 `0.10` 核对占用保证金 `12.11866000 USDT`。金额从原件和预先冻结的数量、费率、乘数计算，不能从被测成交持仓、资金费账本或工具输出反推预期。验明 exact MARK 与 fee/rate 同原行，普通 MARK 或 INDEX 不能补足缺失的 exact MARK。
- 正例的资金费经济时间为 `08:00:00.000`，`08:00:20` 才一起可见，显式经济时钟 `08:00:21` 到达后入账，终点为 `08:00:22`。核对券商 `source_trace()` 的时点和 Runtime 已提交的事实、账本及现金变化。验证硬截点 `08:00:00` 和 `08:00:19` 均无配对入账，`08:00:20` 可见但缺少结算边界之后的有效经济前缀时，Runtime 无入账且拒绝完成。该对照不得保留可推进经济前缀的成交或显式时钟。终止推进不得充当经济证明。改变受控对照中截止点之后的可见输入，重建该对照的输入身份，逐项比对截止点前的观察与订单意图。
- 分开检查三种重复。验证装配对等价重复采集只导出一对，仍保留重复原证。另在同一运行第一次入账后增加 `08:00:21.500` 经济时钟，保持相同持仓与有效规则，核对账本、现金和资金费事实仍只有一次实际入账。使用同一冻结输入、策略和时钟独立跑两次，比较结算笔数、金额、事实身份及适用的输出指纹。冲突行须拒绝。补一组受控对照，向正常 Runtime 回放边界提供合法且不同身份的竞争费率，确认该次不入账并拒绝完成。前置检查不能替代运行中无二次入账的断言。
- 拒绝用例覆盖必需输入缺失、无法读取、确定不匹配及确定匹配。分别注入缺行、错标的、偏移毫秒、冲突费率、缺结算标记价、普通 MARK 或 INDEX 替代、模拟来源不一致或配对半缺。归档覆盖少分钟、重复槽、错角色、微秒闭合差一单位及官方 ZIP 或 CSV 摘要错。规则覆盖错误包括结束过早、间隔或相位不匹配、旧 policy、规则摘要或已绑定配置不一致。时钟覆盖提前可见、晚于终点及缺真实经济前缀。分别篡改 **候选派生费率或结算价并重算候选事实、配对、source cut 摘要**，保持独立冻结清单与原件不变，必须从真实原行独立重推并在 Runtime 启动前拒绝。由预检拒绝的用例断言未启动且无成功凭证，由 Runtime 拒绝的用例从 `task.session()` 的账户快照和保留事实核验无资金费入账、无成功凭证，并指出拒绝阶段。正例及对照使用可重复、带断言的同一离线专项入口，不依赖人工比较输出。

## 4. 执行登记的检查并交回独立代码审查

按同名检查清单在绑定的 Mac arm64 工作树执行三项。先做定向 `git diff --check`，再跑 `python3 scripts/unit_tests.py`，最后用 Cargo 离线运行 `usdm_perpetual --funding-sim-archive-dir target/binance-replay-funding-2026-12-01/acquisition-20261209T063849.853990Z`。末项是本次计划专门登记的端到端离线例程验收，依次校验真实原件、冻结模拟配置、独立金额及时间、重复与拒绝分支。任一断言失败返回非零。保存运行平台、工具链、源码摘要、输入及策略摘要、账本和可见时钟原始输出、检查退出码。当前计划复审与实现后针对同一源码摘要的独立代码审查分别取证。资金费单次验收无需等待高保真历史规则入库。后端第 3–5 步继续暂停。
