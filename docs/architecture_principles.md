# OnlyAlpha 架构原则

下文涉及早期组件名称时，指其承担的业务职责。实际接口与接线见[仓库与产品架构](repository-product-architecture.md)和[统一 Runtime](../crates/runtime/README.md)。策略可见范围以[回调契约](strategy.md)为准，不能据旧类名或上下文字段推导可调用接口。

## Runtime taxonomy 与 authority

- Rule: 唯一目标 Runtime vocabulary 是 `RESEARCH`、`BACKTEST`、`SIM`、`LIVE`。
- Rule: 历史 `PAPER` 与 standalone `SHADOW` active product path 已删除，不得重新引入或增加兼容 alias。
- Research Runtime 负责有限的内存计算与核验。数据集、作业和正式结果分别由所属存储和产品宿主管理。内存候选未经核验和原子发布不能当作正式结果。
- Rule: Research 不得为父类对称或代码复用创建 Order、Position、Account、Broker、Reservation 或 Trading Transaction authority。
- Rule: Backtest、Sim 与 Live 是 Trading Runtime，并共享一套 Trading Semantic Core。
- Rule: 正式 Backtest 保持 Historical、Event-driven、Virtual Broker 与完整 Trading Kernel；Vectorized execution 只属于 Research。
- Rule: Runtime Type 不等于 Execution Permission；Strategy 和交易经济逻辑不得按 Runtime type 分支。
- 交易主循环的模式差异只通过事件源与时钟、券商两类端口注入。宿主负责装配、权限和生命周期。
- Rule: Sim 使用 Realtime、Virtual Broker 和完整 Trading Kernel，绝不能向 Real Broker 提交订单。
- Rule: 旧 Runtime spelling 与实现不保留 alias、deprecated spelling 或 wrapper。

## 因子、策略与运行权限

- 研究输入在执行前固定数据集版本、标的范围、时点、计算定义、参数和统计计划。标的数量不决定策略的决策方式。研究评估标签不得进入策略输入。
- 指标按[声明式因子](adr/0154-declarative-indicator-factors.md)管理。一个因子一个标量输出。研究与交易复用冻结定义，向量和事件内核逐点等价。浏览器和 Agent 不补算正式数值。
- [策略回调](strategy.md)读取绑定的因子及只读交易上下文，返回维持或目标决策。Runtime 负责生成订单意图、风控、预占、派发及入账。回测、模拟、实盘使用相同的策略语义与交易主循环。
- 研究运行、策略修订、组合与执行配置、准入和资金权限各有独立身份。冻结修订绑定精确工件、参数、依赖、可见规则和原始证据。改变语义须创建新修订，不改写历史。
- 研究候选可经核验、冻结和准入进入回测。也可按 [ADR 0148](adr/0148-manual-strategy-admission-for-experimental-backtest.md) 直接准备手工回测，再单独确认启动。两条路径复用同一资格体系，手工验证不产生研究结论或模拟、实盘资格。
- 后续晋升逐项核验证据与授权。Web 负责展示事实和采集意图。Agent 只能提交获准的请求，不得直接加载实盘代码、修改冻结版本或用模糊名称替代精确版本。实盘启用、策略变更和重大风险授权必须由人明确操作。

## Product-style Demo

- Rule: OnlyAlpha 的正式 Demo 必须使用与实际产品相同的固定接口。
- Rule: Demo 不得通过手工装配多个 Manager 模拟产品运行。
- Rule: Demo 必须使用正式 Runtime、配置、DataSource、Context、Broker 和 Result API。
- Rule: 合成数据源必须实现正式 HistoricalDataSource Port。
- 示例策略使用正式回调端口，仅读取声明绑定的因子与只读交易上下文。
- Rule: 完整回测 Demo 必须覆盖数据、策略、订单、风控、执行、仓位、账本和账户全链路。
- Rule: 每个关键系统能力应优先通过可运行的 Product-Style Demo 验证。
- Rule: Demo 的预期结果必须自动化测试和确定性重放。

## 时间、事件与交易状态

- Rule: 所有业务当前时间必须来自 Runtime Clock。
- Rule: Domain 和 Cluster 禁止直接读取系统时间。
- Rule: 每个具有 Clock 的 Runtime 独占该 Clock；Research 不因抽象对称而获得 Trading Clock。
- Rule: Backtest Clock 不读取真实系统时间。
- Rule: Cluster 不能推进 Runtime Clock。
- Rule: UTC 表示绝对时间，Trading Calendar 解释市场时间。
- Rule: Monotonic Time 只用于间隔和性能，不作为业务时间持久化。
- Rule: Timer 顺序必须确定且可重放。
- Rule: Clock 不负责市场交易规则。
- Rule: Clock 不直接依赖 EventBus。
- Rule: Event 只表达已经发生的事实。
- Rule: EventBus 不承担强业务顺序。
- Rule: MarketData Pipeline 必须在策略执行前完成数据准备。
- Rule: 默认最小订阅时间周期为主周期。
- Rule: 非时间 Bar 无法比较时必须显式指定主周期。
- Rule: 策略可以显式覆盖主周期。
- Rule: 一个逻辑时间片内一个 Cluster 最多执行一次主 Bar 回调。
- Rule: 策略读取不可变 Snapshot，不直接读取可变全局 Cache。
- Rule: 策略默认只能读取已关闭 Bar。
- Rule: 派生 Bar 在 Runtime 级共享，不在 Cluster 内重复生成。
- Rule: 指标强依赖必须在策略执行前完成。
- Rule: Backtest、Sim 与 Live 必须使用相同的数据准备顺序。
- Rule: Trading Runtime 是 Clock、EventBus、Cache、Pipeline 和 Cluster 的资源所有者。
- Rule: 每个 Runtime 必须隔离自己实际拥有的可变状态；Research 不拥有 formal trading authorities。
- Rule: Cluster 只能通过 RuntimeContext 使用 Runtime 能力。
- Rule: RuntimeContext 不能暴露底层可变实现。
- Rule: Cluster 不能直接访问 Gateway、EventBus、可变 MarketData Cache 或 Aggregator。
- Rule: 生命周期状态只能由 Manager 修改。
- Rule: Cluster 停止后不得继续接收事件和 Timer。
- Rule: 一个 Cluster 失败不得默认导致其他 Cluster 失败。
- Rule: Snapshot 属于单次回调上下文，不能复用为可变全局状态。
- Rule: Backtest、Sim 与 Live 必须使用相同 Cluster 回调接口。
- Rule: 每个 Trading Runtime 拥有一个订单状态域和一个 OnlyOrderManager，Cluster 不拥有 OrderManager。
- 策略只能读取自身范围内获准的订单事实，不直接发单或操作其他工作负载的订单。
- Rule: Order Command、Query 和 State Mutation 使用函数调用。
- Rule: Order Event 只表达状态已经成功变化的事实，EventBus 不负责订单状态迁移。
- Rule: OnlyOrderManager 是 Runtime 内订单状态唯一可信来源。
- Rule: OrderRequest 不等于 Order；内部 Order 受控修改，外部只获得 immutable Snapshot。
- Rule: OnlyOrderManager 不依赖具体券商 SDK，外部执行通过 ExecutionService/TradeGateway Port。
- Rule: SDK submit 成功不等于 Venue Accepted，cancel 成功不等于订单已经 Cancelled。
- Rule: 重复回报必须幂等，迟到回报不得导致状态回退。
- Rule: 每个 Trading Runtime 独占 RiskService、Risk State、Profile 绑定和 Reservation 空间。
- Rule: Mandatory System Risk Rules 不能由 Cluster 删除、替换或降级。
- Rule: on_bar 前 Risk Snapshot 只用于只读状态；每次 submit 必须重新执行最终 Pre-Trade Risk。
- Rule: Risk REJECT 和 ERROR 都不得创建 Order 或调用 Execution，ERROR 默认 Fail Closed。
- Rule: ACCEPT 后必须立即建立 Reservation，使同一回调中的后续订单看到最新预占。
- Rule: Risk 业务顺序不得依赖注册顺序或 EventBus priority。
- Rule: 每个 Trading Runtime 拥有独立账户 Position 状态域。
- Rule: 账户真实 Position 与 Cluster Allocation 必须分离。
- Rule: 策略收益必须基于自身 Trade 和 Allocation 计算。
- Rule: 无法归因的持仓必须进入 Unallocated。
- Rule: 普通 Cluster 只能操作自己的 Allocation。
- Rule: Position 修改使用函数调用，Event 只通知已发生事实。
- Rule: PositionManager 不直接依赖券商 SDK。
- Rule: Position 使用 Settlement Bucket 表达 T+1 和今昨仓。
- Rule: Available Quantity 是派生值，不是无条件可信的持久化字段。
- Rule: 本地 Position Reservation 与券商冻结必须区分。
- Rule: Broker Snapshot 不得静默覆盖本地 Position 历史。
- Rule: 每个 Trading Runtime 拥有独立 OnlyStrategyLedgerManager，每个 Cluster 拥有独立 Strategy Ledger。
- Rule: 券商真实账户账与策略虚拟账必须分离。
- Rule: 策略收益只能基于自身 Trade、Fee 和 Position Allocation。
- Rule: Strategy Cash Available 必须由 Cash Balance 与 Reservation 派生。
- Rule: Equity Cash View 与 PnL View 不一致时必须进入 RECONCILING 或 ERROR。
- Rule: ctx.ledger 只能暴露不可变、Cluster-scoped Snapshot。
- Rule: 关键持仓冲突必须阻止相关交易。
- Rule: 重复 Trade 必须幂等。
- Rule: 乱序 Trade 必须进入严格处理或 Reconciliation。
- Rule: Cluster 只能通过 ctx.positions 读取不可变 Snapshot。
- Rule: 每次完整开平仓周期使用新的 PositionId。
- Rule: 每个 Trading Runtime 独占 OnlyAccountManager，Account 是账户级本地真值，Strategy Ledger 是 Cluster 虚拟账。
- Rule: AccountManager、Virtual Broker 和 StrategyLedger 不得共享内部可变对象。
- Rule: Broker Gateway 只能依赖标准 Port 和 DTO，不得持有任何 Runtime Manager。
- Rule: Broker 同步返回只表示请求接收，Accepted、Fill 和 Cancelled 必须来自标准化异步回报。
- Rule: 所有 Broker 回报必须先进入 Trading Runtime 拥有的有界 Inbound Queue。
- Rule: Broker Snapshot 不得静默覆盖本地 Account、Order 或 Position 历史。
- Rule: Virtual Broker 必须维护独立 Account、Order 和 Trade Store。
- Rule: Matching Engine 与 Gateway 分离，Next-Bar 撮合不得读取未来数据。
- Rule: Commission、Slippage 和 Latency 使用独立、精确且可配置的模型。
- Rule: 所有 Broker Update 必须通过 Runtime Inbound Queue。
- Rule: OnlyExecutionProcessor 是 Broker Update 的唯一业务处理入口。
- Rule: BrokerGateway 不得直接修改任何 Manager。
- Rule: Trade 必须按 Order、Position、Allocation、StrategyLedger、Account、Reservation、Risk、Invariant、Event 固定顺序更新。
- Rule: Event 只能在完整跨组件状态成功形成后发布。
- Rule: ExecutionProcessor 统一协调彼此独立的 Reservation 生命周期。
- Rule: 重复 Broker Update 和重复 Trade 必须幂等。
- Rule: 迟到 Update 不得导致状态回退；无法安全应用的乱序 Trade 必须进入 Reconciliation。
- Rule: 中途失败不得发布完整成功 Event。
- Rule: Backtest、Sim 与 Live 必须共用同一 ExecutionProcessor API；Virtual Broker 只通过标准 Broker Update 进入该入口。
- Rule: 所有新增组件必须接入完整 Vertical Slice 并运行全部历史回归。
- Rule: 市场数据平面与交易执行平面必须分离，MarketDataGateway 不属于 BrokerGateway。
- Rule: 实时与历史数据使用统一 Domain 类型，来源元数据保存在不可变 Update Envelope。
- Rule: 实时数据必须通过独立有界 MarketData Inbound Queue。
- Rule: 历史数据必须通过 HistoricalReplayService，且只有它能因数据推进 Backtest Clock。
- Rule: 所有标准化数据必须经过 MarketDataProcessor。
- Rule: 正式确定性回测默认使用版本化本地数据，在线源必须显式标记非确定性风险。
- Rule: Source、Sequence、Version、UTC 双时间与 Quality 必须可追踪。
- Rule: Gap Detection 必须理解 TradingCalendar 与 Session。
- Rule: Cluster 不得访问 DataSource、MarketDataGateway、ReplayService、Processor 或 Inbound Queue。

## 装配与产品边界

- 宿主装配 [OnlyAlphaRuntime](../crates/runtime/README.md)，隔离各工作负载的策略、因子和可变状态。研究状态按任务隔离，交易状态按运行实例与工作负载归属隔离。运行时只接受已校验的类型化输入。
- 先校验行情和可见边界，再推进因子、调用策略和处理订单意图。滚动状态归算子内核，通用装配不按 MACD、RSI 等指标名称分支。因子不得提交订单或修改交易状态。
- 共享资源按身份和配置核对，绑定冲突时拒绝装配。按生命周期管理引用，失败后回滚未提交的装配，保留已产生的正式事实和恢复责任。
- 人通过 Web 使用正式 API，Agent 通过获准的正式接口研究。[命令行客户端](cli.md)使用同一产品接口，不能绕过授权和业务准入。现有入口及目标职责见[产品传输契约](architecture/product-transport-contracts.md)。
- 回测经过正式事件源、统一交易主循环和模拟券商。受控场景须标明模拟输入，币安历史验收使用[规定的原件](../AGENTS.md#11-当前开发约束)。不得从合成数据推定历史可用性。
- 示例、夹具和数据按[工作区结构](workspace_structure.md)与[测试规范](testing.md)归属管理。运行数据与凭据不得提交到源码仓库。
