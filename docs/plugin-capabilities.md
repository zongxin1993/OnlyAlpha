# 插件能力、接口与历史边界

本清单描述 `plugs/` 的职责和能力边界，配合[仓库架构](repository-product-architecture.md)、[ADR 0149](adr/0149-flat-rust-library-layout.md)、[ADR 0150](adr/0150-product-layout-and-programmable-quant-assets.md) 和 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 使用。具体输入、输出和错误以对应 Rust 公开接口及正式契约为准。目录、语言、配置声明和能力标签都不能单独证明插件已经接入正式运行流程。

## 组件与能力

| 工程 | 类别 | 负责的能力 | 不负责的范围 |
|---|---|---|---|
| `onlyalpha-market-cn-ashare` | 市场制度 | 冻结证券 Reference、按交易日解析规则、普通人民币 A 股交易时段/价格/数量/结算约束、市场费包 | 行情采集、撮合、券商协议、资金仓位写入；不凭库存在声明完整 A 股或 LIVE 支持 |
| `onlyalpha-market-crypto` | 市场制度 | Spot/衍生品各自的标的解释、不可变规则输入、明确版本的费用与账户模式政策 | 外部数据连接、订单发送、模拟撮合、风控准入；Spot 模型不自动证明 USD-M 能力 |
| `onlyalpha-data-source-binance` | 数据源 | Binance 公开行情协议、标的和日历、历史/实时行情、源序列与重连连续性；Spot 与 USD-M 分别声明能力 | 交易鉴权、私有订单/成交流、市场规则执行、产品存储和正式发布 |
| `onlyalpha-data-source-tushare` | 数据源 | Tushare 日线、证券及交易日数据采集、单位和时间转换、明确基准的复权 | Broker、实时撮合、交易状态；不得把 SDK 综合接口误认为同名 HTTP 端点 |
| `onlyalpha-broker-binance` | 真实券商协议 | Binance 已明确支持产品的签名请求、订单/成交/账户查询、用户流、原操作对账及协议恢复 | 行情数据源、市场制度、实盘启用、资金仓位权威；Spot 实现不自动覆盖期货或保证金交易 |

表中的职责不是对所有产品、端点、账户类型或运行模式的支持承诺。每个插件必须在 README 中列出实际已实现接口与限制；正式装配只安装真实实现，不能用 authoring 配置目录、未接入描述符或空适配器冒充运行能力。

## 接口和实际装配

装配方把实际组件字节、独立确认的 SHA-256、预期声明和资源预算交给 wasm-host。市场组件与独立核验组件均为零导入。数据源和券商执行组件通过各自 world 的宿主能力访问冻结路由。路由、凭据、时钟、持久化端口和运行授权由装配方提供。[WIT 与宿主核验契约](plugin-wit-host-contract.md) · [宿主管理器](../crates/wasm-host/src/manager.rs)

## WIT 能力与实际调用方

| 能力 | 入口和消费者 | 事实与适用范围 |
|---|---|---|
| A 股证券与规则 | 市场会话建立证券集合，按标的和交易日解析并编译政策。Tushare 的 A 股映射复用同一 Reference 领域类型。[市场客体](../plugs/onlyalpha-market-cn-ashare/component/src/guest.rs) · [映射](../plugs/onlyalpha-data-source-tushare/src/mapping.rs) | 有效期、交易所、交易时段、价带、手数和状态均来自冻结输入。实际日历决定结算日。 |
| A 股费用 | 市场会话组合市场日程和显式 Broker Fee Contract，按交易日与费用主题绑定。[工件专项](../plugs/onlyalpha-market-cn-ashare/tests/wasm_artifacts.rs) | 拒绝缺失券商合约、未覆盖日期及错误身份。 |
| Crypto Reference 与市场政策 | 市场会话从实际资源原件、期望摘要和资源身份建立 Spot 或 USD-M 绑定，查询限价、保证金及费用。[市场组件](../plugs/onlyalpha-market-crypto/component) · [工件专项](../plugs/onlyalpha-market-crypto/tests/wasm_artifacts.rs) | 编译正文、账户模式、费率角色及档位共同确定经济约束。 |
| Spot 回测 | 命令行装入 Crypto 组件，使用冻结的 BTCUSDT 规则、费率和归档分钟 Bar，由组件处理估费、准入及成交计费。[回测入口](../examples/backtest/src/main.rs) · [装配](../examples/backtest/src/market.rs) · [离线回放](../examples/backtest/tests/wasm_replay.rs) | Virtual Broker 撮合，Runtime 拥有资金和仓位。 |
| Binance Spot 公开行情 | Source 会话提供标的、报价、日历、Probe、历史及临时行情。公开 REST/WSS 驱动使用冻结路由，Probe 分别检查连通性、参考、历史和实时数据。[装配](../plugs/onlyalpha-data-source-binance/src/component_installation.rs) · [Probe 专项](../plugs/onlyalpha-data-source-binance/tests/support/wasm_probe.rs) | 临时观察、正式闭合 Bar 和非 Bar 事实各有独立生命周期。正式观察须取得所需 Recorder 回执。 |
| Binance 成交与 Reference | WIT 分开表达现货成交历史、精确 ID 补齐、连续流、参考价和原件捕获。Spot 归档由装配方读取，USD-M 合约、Mark、Index、Funding 和账户 Reference 分别解释。[Source 组件](../plugs/onlyalpha-data-source-binance/component) · [工件专项](../plugs/onlyalpha-data-source-binance/tests/wasm_artifacts.rs) | 账户和杠杆响应由调用方提供。缺失基线、回执或补齐证据时禁止推进连续光标。 |
| Tushare 历史数据 | 执行工件搭配独立的查询核验和日线核验工件。查询在宿主取得原页回执后交付已上市股票、基金候选或逐日核验的区间日历。日线从冻结资产、会话模板、原价量和实际因子重放。[装配](../plugs/onlyalpha-data-source-tushare/src/wasm.rs) · [日线归档](../plugs/onlyalpha-data-source-tushare/src/wasm/evidence.rs) · [工件专项](../plugs/onlyalpha-data-source-tushare/tests/wasm_artifacts.rs) | 每份安装绑定 XSHG、XSHE 或 XBSE。股票前复权要求显式基准。ETF 日线只支持 RAW，资产类型取自冻结标的规格。能力限于历史查询和授权 Probe。 |
| Binance Spot Broker | 装配执行组件与独立核验器，通过会话查询、订阅、派发、撤单、对账及同步观察。[装配入口](../plugs/onlyalpha-broker-binance/src/component.rs) · [工件专项](../plugs/onlyalpha-broker-binance/tests/wasm_artifacts.rs) | Broker Journal 与 Runtime 分别拥有派发与应用回执。未知发送继续按原操作对账。Spot 余额不代表完整账户权益；USD-M 纯编码不授予派发能力。 |

运行产品的安装和授权由对应应用负责。当前后端重写尚未启动。独立工件专项、回测命令行和协议算法各自验证其实际入口。内置[模拟券商](../crates/broker-virtual/README.md)随 Rust 基础库发行。

## 发行单元与历史身份

现有包名到发行单元 ID 的映射由 `scripts/release_metadata.py` 统一推导。发行单元与源码目录通过真实 workspace 成员及其包声明关联，不能靠去掉一个字符串前缀猜测路径。版本仍从所属 Cargo/package manifest 读取，不另存一份版本号。

| 工程包名 | 已登记发行单元 ID |
|---|---|
| `onlyalpha-market-cn-ashare` | `plugin-onlyalpha-market-cn-ashare` |
| `onlyalpha-market-crypto` | `plugin-onlyalpha-market-crypto` |
| `onlyalpha-data-source-binance` | `plugin-onlyalpha-data-source-binance` |
| `onlyalpha-data-source-tushare` | `plugin-onlyalpha-data-source-tushare` |
| `onlyalpha-broker-binance` | `plugin-onlyalpha-broker-binance` |

这些已经登记的 ID 不因本次命名对齐而重写。发行 ID、包名、Provider/Product identity、接口版本与实现指纹分别管理；例如 A 股历史 Provider `onlyalpha-plugin-cn-ashare` 不等于当前工程路径。旧事实、标签和归档使用原身份。

删除 Python 实现前，必须迁移实际调用方和有效断言，并保留原工件及读取能力。新 Rust ELF、当前插件或当前规则不能冒充旧 wheel、旧规则快照或旧 Generation。历史读取继续校验原 manifest、SHA、工作身份和关联；缺失或不匹配时明确拒绝，不重建、猜测或降级为成功。

## 验证边界

每项能力应覆盖正常值、错误身份与关联、缺失、篡改、取消及适用的未知结果。数据源核对行情边界、单位、序列/去重/断线恢复；模拟券商核对事件顺序、检查点与恢复后结果；真实券商核对签名、预算、未知发送与对账。旧测试中的独立期望值和事故断言必须保留其有效含义，不能以新实现输出生成期望值。

Rust 库按功能验证；公开 API 和用户步骤变化分别使用后端整体 API 测试和前端 Web 测试，统一走隔离的 `onlyalpha-dev`。外部服务或 Testnet 专项记录单独证据，不能替代正式权限检查或授予 LIVE 权限。
