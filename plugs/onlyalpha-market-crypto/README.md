# Crypto 市场规则

## 目的与职责

本库将有来源和有效范围的 Spot、线性永续市场参考资源编译为可验证的市场规则。支持按标的和准确时刻解析的价格、数量、名义金额和费用政策，衍生品还需绑定账户模式、资金费率周期及分段保证金。已有 BTCUSDT/USDT 实验回测模型使用独立的版本化规则快照。

## 边界与依赖

Domain 提供时间、标的、数值、订单与货币语义，Fee 拥有费用估计和应用。bigdecimal 支持精确金额运算，onlyalpha-json 和 sha2 用于严格读取、规范编码及摘要计算。交易所响应由数据源捕获和归一化。账户、保证金、订单、成交及持久交易状态属于各自内核所有者。费用规则须与调用方显式选择的 Broker Contract 一起使用。

## 公开接口

USD-M 的实际编译生产者在完整原正文中明确产品身份及 LINEAR 合约类型，与原资源的账户模式、结算币、乘数、保证金曲线和 Funding schedule 共同参与原策略指纹。通用消费者比较这份真实投影，不允许用顶层 NETTING/CROSS 重标 HEDGING/ISOLATED，也不能保留原正文却替换较低保证金曲线。

CompiledPolicy::compiled_policy_json 返回编译时散列的紧凑 UTF-8 正文。正文包含 compiled_policy_version 整数 2，策略指纹是正文原字节的 SHA-256。static_limit_rules 调用 Domain 核验正文并推导限价规则。原策略身份与限价规则的 content_fingerprint 各自绑定。Runtime 按实际请求与有效期核验。

- [reference](src/reference.rs) 的 Reference::document 校验 v2 资源文件的实际 SHA、资源 ID、provider 及语义身份。Reference::load 从已绑定的语义记录重建身份。Reference::spot 与 Reference::usdm 对已校验的规则投影采用独立 v3 域及紧凑 UTF-8 编码。USD-M 账户来源按 leverageBracket 和 account profile 的原字节摘要顺序组合。resolve 按标的及 UTC 时刻查询，缺证、跨域或歧义返回错误。Spot 观察时点通过发布文档单独绑定。
- [market_policy](src/market_policy.rs) 的 MarketBinding::resolve 根据 Product、配置及资源映射核对预期身份与实际账户模式。compile 返回只读 CompiledPolicy。validate_limit 检查静态价格、数量与名义金额，动态价格返回参考证据要求；margin_requirement 返回当前名义金额所在档位的初始、维持保证金额。fee_catalog 组合配置的 Maker/Taker 规则及调用方提供的券商费用契约，按实际角色选择单项费用并绑定原生版本。
- [Spot 市场客体](component/src/guest/spot.rs) 从原始 exchangeInfo 和采集时间生成规则快照，接收经过 Runtime 校验的运行配置和精确十进制模拟费率，提供估费、委托准入和成交计费。市场费用包和费率表版本绑定实际费率。[现货月档回放](../onlyalpha-data-source-binance/tests/support/archive_spot.rs)通过 `SpotMarket` 装载并调用组件。
- [Spot 离线分钟模型](src/spot.rs) 的 `zero_fee_limit_replay_admission` 检查冻结静态规则的有效期、标的、价格、数量及名义金额，生成零手续费限价委托的准入输入。调用方绑定规则与 Run，模拟券商按实际行情撮合，Execution 管理本金及持仓预留。

## 状态与生命周期

Reference、MarketBinding、CompiledPolicy 各自持有不可变的输入。公开与账户衍生资源分别保留内容和覆盖区间、采集证据的 Authority 身份。恢复已有运行时由实际工件和冻结资源选择 Reader；缺少原始引用、账户、覆盖或保证金域须拒绝。纯库不建立连接或写文件，也不安装产品运行路径。

## 使用与验证

在仓库根目录运行 `python3 scripts/plug_tests.py --package onlyalpha-market-crypto`。[插件测试入口](../../docs/plugin_testing.md)同时验证[现货最小数量](src/tests/spot_quantity.rs)、[永续合约回放规则](src/tests/usdm_backtest_policy.rs)和公开接口行为。

[组件专项](tests/wasm_artifacts.rs)从实际构建工件验证市场会话。[归档回放说明](../onlyalpha-data-source-binance/tests/archive_replay.md)列出冻结 CSV 和规则原件的来源、采集时标、市场执行 core 的复编方法及组件的期望摘要。原资源文件、观测边界、费率角色、保证金分段和身份负例见 [market_resources.rs](tests/market_resources.rs)，既有模型回归见 [spot_simulation.rs](tests/spot_simulation.rs)。资金事实及账户经济变化由真实 Execution/Runtime 验证。

### 冻结模拟规则下的历史 Bar

将 `onlyalpha-market-crypto-component` 以 `historical-bars` feature 构建为 Wasm 后，按[历史市场规则 world](../../contracts/wasm/v3/market.wit)封装组件。此 world 没有宿主导入。它读取原始 BTCUSDT 单标的 Spot exchangeInfo 字节和规范 JSON 配置，将快照解释为显式的冻结模拟规则。原始文件的 SHA-256、采集时间、模拟适用区间与规则版本分别进入绑定。

配置版本为 1。`market` 取 `CRYPTO_SPOT`，`instrument` 取 `BTCUSDT.BINANCE`，`calendar` 取 `UTC_CONTINUOUS`，`basis` 取 `FROZEN_SIMULATION`。`schema_version`、`rule_version`、`period_minutes`、`from_ns`、`until_ns`、`captured_at_ns` 和 `snapshot_sha256` 均为必填字段。时段采用左闭右开 UTC 纳秒区间，选择的周期以分钟计。插件依照 UTC 连续交易日历和该周期核对每根 Bar 的开闭网格、交易日、收盘事件、价格口径与 tick 精度。聚合成交量核对基础资产精度，允许零成交。失败结果带有原因以及适用时的原序列行号。
