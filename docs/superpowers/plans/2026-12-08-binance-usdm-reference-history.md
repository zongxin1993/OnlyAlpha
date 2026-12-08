# Binance USD-M 永续历史 MARK／INDEX 数据接入

基线 `8f1e248c55da2b7a292e33eba805aca1a03e4919`，已重新获取并核对 `origin/master`。在当前 `codex/crypto-trading-foundation` 隔离工作树实施。目标是在宿主 Rust 入口携带已核验的标的绑定，通过现有 V3 `UsdmHistory` 操作返回闭合 1m MARK／INDEX `ObservedFacts` 和有序原页回执。第一版支持已绑定的 USD-M 线性永续单标的、单价种和显式窗口。此阶段交付止于数据源与冻结证据，离线回测示例的时轴替换、其他周期、批量下载、WASM 工件功能验收及联网验收另行处理。

宪章 §4.1、§4.2、§4.4、§4.5、§4.6 和 ADR 0106 约束本轮。Binance 对外提供原始参考价格，数据源负责解释协议，宿主独立核验规范事实，现有 recorder 负责原页留存与读回。复用现有 WIT `Fact::ReferencePrice`、`ObservedFacts` 和 `OnlyReferencePriceFact`。MARK／INDEX、Contract、Funding 原回报具有各自语义。Runtime 与资金费配对规则沿用现有契约。

## 上游证据与回归门禁

- CCXT #26252 的显式远历史窗口曾被当前时钟裁掉，#29562 已合入并从显式 `since` 锚定。PR 记录了模拟和请求静态验证。固定远历史夹具，逐页断言请求及游标，替换接收时钟仍得到同样的请求。 [Issue](https://github.com/ccxt/ccxt/issues/26252) · [修复](https://github.com/ccxt/ccxt/pull/29562)
- Binance 归档库 #483 报告 MARK／INDEX 1m 缺行，并报告 MARK REST 对精确缺窗返回 `[]`。#484 报告标记价归档存在缺行与重复时间。按各价种分别断言首、中、尾、跨页或整页空缺，连续窗口以逐分钟网格证明。 [#483](https://github.com/binance/binance-public-data/issues/483) · [#484](https://github.com/binance/binance-public-data/issues/484)
- NautilusTrader #5083 的重叠查询使同槽重复，#5109 已合入同槽、重叠请求、较旧响应与混合批次回归。沿用固定原件和顺序对照，在 OnlyAlpha 内封存原版本与原事实。 [Issue](https://github.com/nautechsystems/nautilus_trader/issues/5083) · [修复与回归](https://github.com/nautechsystems/nautilus_trader/pull/5109)
- Binance #519 是已闭合历史 MARK／INDEX 可能变化的用户报告。归档文档明确记录文件替换前后的校验和。旧快照及回放绑定必须保持可复核，修订通过新版本显式接纳。 [修订报告](https://github.com/binance/binance-public-data/issues/519) · [归档更新规则](https://github.com/binance/binance-public-data#updates)
- Freqtrade 以固定日期和受控 HTTP 验证首尾、404 等边界，并将离线回归与联网检查分开。此处借鉴测试方法。 [夹具与错误用例](https://github.com/freqtrade/freqtrade/blob/develop/tests/exchange/test_binance_public_data.py) · [CI](https://github.com/freqtrade/freqtrade/blob/develop/.github/workflows/ci.yml)

## 实施与单测验收

### 1. 数据源解码与事实身份

宿主装配方从既有 `FetchUsdmPublicReference` 核验并冻结 `usdm-exchange-info` 原件和独立预期 SHA，通过专用 Rust 入口传入；原有通用入口对未绑定的 MARK／INDEX 拒绝启动。宿主核对原件摘要和来源角色，从原文唯一的 `symbols` 记录确认 `PERPETUAL`、`symbol`／`pair`、基础币、报价币和保证金币，再核对请求证券及线性关系（基础币不同于报价币，报价币与保证金和结算币一致）。第一版只收 `symbol == pair` 的线性永续，原件不能确认则拒绝。使用原有公开参考资料能力，无需私有账户。MARK 发 `/fapi/v1/markPriceKlines` 的 `symbol`，INDEX 发 `/fapi/v1/indexPriceKlines` 的 `pair`。冻结证据保留该目录原件的身份，复核时仍须由调用方提供独立预期绑定。 [MARK 官方协议](https://developers.binance.com/en/docs/catalog/core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/market-data#mark-price-klinecandlestick-data) · [INDEX 官方协议](https://developers.binance.com/en/docs/catalog/core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/market-data#index-price-klinecandlestick-data)

在 `onlyalpha-data-source-binance` 原生库实现纯转换，供 WASM guest 和本库证据读回复用。校验 12 项数组的开盘、OHLC、收盘时间，原样保存忽略字段并仅用 `[4]` 生成精确十进制参考价。1m 开盘为 `t` 时，原报文收盘为 `t+59_999ms`，事实经济时间为 `t+60_000ms`。仅当宿主在整个请求窗口闭合后才可发起传输，逐页将可信 UTC 发起和实际接收的 ns 时间写入现有原页证据边界，核验 `窗口 end <= 发起 <= 接收`。原响应字段取到计划收盘时间也不能替代发起证明。`ts_init` 使用已接收的 UTC 时间向下投影到微秒。历史事实身份绑定独立域、已核标的、价种、绝对时间槽、`data_version` 标签及规范化的经济收盘价。尾零或等价小数表示不改变经济身份，精确原文和 SHA 保留在行证据。来源序列取 UTC 开盘分钟编号。页回执绑定目录原件身份、整页原件、请求和两类可信传输时间。闭合条件仅证明请求发生在区间结束之后，后续修订仍按步骤 3 处理。

- **H1** 固定两类官方形状夹具，OHLC 各有区别，价格精度细于可成交 tick，忽略字段可为非零。逐项断言取值、价种、标的、时间、序列、版本标签、原字节及固定摘要。MARK 与 INDEX 同时间同金额的身份不同。早 1ns 发起但准点或延迟到达须拒绝，已闭合后发起且非整微秒接收须保留原始 ns 并正确投影。缺目录证明、原件自带新 SHA 却不匹配冻结 SHA、形状合法的 COIN-M、错绑 `pair`、币种关系错误或请求证券错误须拒绝。覆盖数组长度、错时格、非法或非正价格、OHLC 关系及超限输入。固定既有点式参考价和 Funding 身份向量。

### 2. Guest 请求推进和宿主独立核验

在现有 history 流程内使用显式 1m 对齐的 `[start,end)` 外窗。每页从下一待证开盘时刻开始，页右界由配置容量和外窗共同限制，`endTime` 发排他页右界减 1ms，限制沿用每页最多 1500。仅凭原页逐行匹配期望开盘时间推进。合法非空短页且未到外窗终点时继续，空页或时间跳跃使窗口失去完整证据。精确到达外窗右界结束。请求参数构造、页左／右界、游标推进和到达结束的判定在 guest 实际调用的原生生产代码内完成，库单测直接调用这部分。响应失败或覆盖失败保留既有原始证据，拒绝完成和发布整窗事实。宿主从实际 HTTP 请求、响应和冻结选择器独立重算闭合与事实，校验观察及终态返回的有序回执与事实；宿主库依赖方向不指向插件。保留既有录制握手，`recorder.finish` 只确认已读回原件的覆盖，终态核验成功后才向调用方发布 `ObservedFacts`。严格覆盖只应用于 MARK／INDEX。

- **H2** 对两种价执行同一组远历史固定夹具，用可控时钟比较请求。断言单行、整页、跨页、末页不足上限、非空短页继续、精确结束无额外请求。注入首、中、尾和跨页缺行、空窗、重复时间、倒序、外窗尾点、跨页重叠、未闭合、非 200 和请求/响应中断。逐项断言完整事实与游标，或无成功完成、可回读已存证据。宿主额外拒绝错端点与参数名、串价种、伪造价／时刻／证据、掉页、页顺序和终态事实篡改。保留现有 Contract 和 Funding 用例。

### 3. Recorder 回读与版本修订

用既有 `FileHistoryRecorder` 的原页、回执、selector 和 `finish` 边界重验目录绑定、请求发起时间、覆盖及事实，回读由调用方提供独立目录绑定、原捕获绑定与预期有序回执。冻结快照的实际版本身份由这些完整绑定决定。`data_version` 是调用方标签，允许不同捕获复用。若同标签同槽出现异价，各自的经济事实 ID 不同，各切片独立核验且逐槽唯一。承接修订须由调用方选择新的冻结绑定，原绑定仍能读取。拒绝在旧绑定中装入异文或替换回执，即使候选自己带着一致的 SHA。原纯原页资料可供诊断，缺新证明时拒绝作为已核完整参考价切片。

- **H3** 两次独立、有效的采集 A 与 B 使用同标签但含同槽异价，分别写入、重开并可复核，各捕获事实 ID 和冻结绑定不同。用 A 绑定接入 B 的回执或同槽异文必须拒绝，显式选择 B 后取得修订，A 两次读回逐项一致。翻换分片、等价小数字符串保持经济事实 ID，实际传输时间、页证据可随捕获变化。篡改原页、发起时间或目录证明，交换收据、丢页和同切片重复槽均失败。以同槽历史 MARK 替换 Funding 原文配对必须仍走现有拒绝路径，INDEX 不产生撮合或资金费事实。

### 4. 仓库门禁与独立审查

更新插件和宿主中文 README、WIT 宿主契约说明以及已有相关功能测试的预期。新增单测放原生 Binance 库、recorder 和 wasm-host 的现有 `--lib` 入口。前两者覆盖生产逻辑和读回，宿主使用受控原页及既有 WAT 夹具检查独立核验。现有宿主机 Darwin arm64，仓库工具链 Rust 1.99.1，唯一测试命令为 `python3 scripts/unit_tests.py`。保留缺陷回归的旧行为证据、最终原始日志和新增用例执行记录。独立审查核对事实身份、时间因果、收据归属、原子完成和兼容范围。guest 的 `wasm32` 实际执行与真实交易所回放列为后续功能验收，宿主单测结果按其验证边界报告。
