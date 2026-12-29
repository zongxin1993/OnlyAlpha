# OnlyAlpha 模拟券商

## 目的与职责

`onlyalpha-broker-virtual` 提供确定性的模拟场所订单、成交与查询投影，Provider ID 为 `virtual`。接收命令、接受订单、场所成交和向 Broker 发布观察分别发生。场所负责自己的虚拟外部事实，Runtime 负责风控、正式资金与仓位、费用和结算。本库随 `libs` 统一发行，版本继承自[根 Cargo 清单](../../Cargo.toml)。

## 边界与依赖

适用于 BACKTEST 和 SIM。输入采用 [Domain](../domain/src/lib.rs) 的不可变 Bar、初始 Money 和 [Broker](../broker/src/lib.rs) 的 Scope、命令和 Journal。调用方显式推进模拟时钟。金额按十进制定点精度运算，BigDecimal 用于归一化、截断与舍入，serde_json 用于配置和检查点。

[`onlyalpha-json`](../json/README.md) 提供规范记录编码及字节计量。

## 公开接口

[`provider::VIRTUAL_BROKER_TYPE_ID`、`descriptor` 和 `normalize_configuration`](src/provider.rs) 分别提供 Product 类型 `onlyalpha.virtual_broker`、类别为 `BROKER` 的公开描述符，以及原生配置的规范化结果。当前公开描述符接受 `latency`（各操作纳秒数）与 `maximum_fill_quantity`（精确十进制字符串）。宿主先按描述符核验公开字段和类型，再把原配置交给模拟场所解析。解析失败返回 Broker 错误；成功结果供核对 `source_binding()["configuration"]`，创建场所仍使用原配置。生产节点按 `BROKER` 类别注册该描述符和原生校验函数，使用 [IMPLEMENTATION_VERSION](src/lib.rs) 核对已链接的库版本，并用 [provider::CAPABILITIES](src/provider.rs) 核对场所支持的操作。

新增 Discovery 的 economic_through_ns 仅声明 `now - 1ns` 的封闭前缀，使用实际有符号时钟 checked subtraction，最小值溢出时拒绝。Virtual 未来事实使用当时的 now，时钟不倒退，因此当前纳秒仍可继续出现成交，不能当作 inclusive 封口。该语义不修改旧 CLOCK、Bar 或 checkpoint 编码；真实 driver 应先消费边界成交，再将时钟推进越过边界并读取前缀。as_of 保持供应商序列，Runtime 另核对原成交 Ready 投影。

- [VirtualBroker](src/lib.rs) 的 `new` 接收完整 Scope、经装配方验证的原生工件 SHA-256、初始资金和模拟配置。先通过 `ConnectionPort` 建立连接并认证，再通过 `Broker::dispatch` 携带拥有方 RuntimeReader、Journal 和本库 TradingPort 下达已准入的命令。原操作结果跨断连和重启保持幂等。未就绪时首次提交会记录明确拒绝并绑定原命令，重连不会触发重发。变更内容或错误 Scope 会被拒绝。
- [配置](src/config.rs) 支持 `matching.type=NEXT_BAR`，`slippage.type=NONE/FIXED`，以及非负 `submit_ns/acceptance_ns/fill_ns/cancel_ns/query_ns`。同步查询与旧接口一致，`query_ns` 只参加配置绑定。按 1 开始的提交序号可指定 `REJECT_BEFORE_ACCEPTED` 或 `ACCEPT_THEN_EXPIRE`。理由保存在原订单检查点中；Broker 的 EXPIRED 端口只携带规范终态。
- [数量计划](src/plan.rs) 支持 WHOLE、MAX_PER_BAR、SCHEDULE，以及 ONE_PER_BAR、ALL_DUE。MAX_PER_BAR 固定每 Bar 一笔，单笔订单最多展开 65536 个等量分步。显式数量必须精确守恒；比例前缀向下量化，末步接收余量。配置中的分步数量、比例、上限与滑点可使用 JSON 数字或十进制字符串，两者按原始十进制文本归一化。原身份绑定账户、Gateway、订单、场所 ID、精度、规范化计划与模式。
- [`NextOpenBroker::new`](src/lib.rs) 接收回测作用域、已验证工件摘要、初始 `OnlyMoney` 和精确的买卖开盘倍率。它校验并冻结配置及券商来源指纹，有限回放以同一组输入创建实际 `MemoryVirtualActor` 并核对来源。模拟费用由市场费用政策接入 Runtime。
- `NEXT_OPEN_LONG_ONLY_V1` 是有限 BACKTEST 的单标的整笔撮合模型。装配方通过 `matching` 绑定 `type`、`buy_multiplier` 和 `sell_multiplier`。乘数使用十进制字符串，买方乘数至少为 1，卖方乘数大于 0 且至多为 1。成交价为原始开盘价与对应乘数的精确乘积，原始开盘价保存在 `fill.reference_price`。此模式要求零延迟、整笔成交，拒绝固定滑点和模拟拒绝或过期配置。
- `advance(now_ns)` 推进模拟时钟。在 `NEXT_BAR` 模式下，`on_bar(sequence, &OnlyBar)` 按全局连续序号消费闭合原始 Bar；同一 Bar 重复投递保持幂等。只有价格满足条件且到期的计划步才成交。市价按下一根合格 Bar 的开盘价，限价买单使用 low、卖单使用 high 判断触价。固定滑点可为正或负，买加卖减，负偏移可改善成交价。限价受委托价约束，滑点使最终价格非正时整次 Bar 推进失败。Market 订单接受时需要已有参考 Bar。
- `NEXT_BAR_CASH_SPOT` 用已冻结的固定数量步骤撮合报价币本金订单。每步以实际成交价消耗预算，到达本金或计划边界时按原成交累计量给出终态。`NEXT_BAR_LINEAR_PERPETUAL` 供有限回测使用，按净仓方向模拟成交和可平数量。两种闭合 Bar 模式要求订单在经济开盘时已经可受理，成交回报最早在原 Bar 首次可见时形成。有限场所通过已绑定的 Runtime 读取订单和应用回执，正式现金、保证金和费用由 Execution 维护。详见[撮合配置](src/config.rs)和[原始回报](src/venue.rs)。
- `NEXT_BAR_LINEAR_PERPETUAL_CROSS_V1` 仅用于受控全仓回测。普通委托沿用上述永续闭合柱撮合，要求整笔成交、零延迟、无固定滑点与模拟拒绝或过期。撤单和系统减仓在派发时按当前场所时钟处理。系统委托须为 `LIMIT/GTC` 的只减仓平仓单，使用 `SYSTEM-REDUCE-<正整数序号>` 请求号。元数据包含 `onlyalpha_reduction`、`mark_fact_id`、`opening_trade`，自动减仓还须携带 `adl_event_id`。其他模型拒绝该保留标记。
- 在该全仓模型下，独立标记价或资金费触发减仓且场所时间尚未到达时，Runtime 在派发前调用 [`MemoryVirtualActor::advance_reference(at)`](src/memory.rs)。`at` 为严格递增的 Unix 纳秒。该步留存 `REFERENCE` 原件，仅推进可见时间，挂单状态、成交及资金费经济水位保持不变。同一时刻的连续命令共用该步，其他模型或重复、倒退的时刻均拒绝。
- Runtime 和 Execution 核对系统减仓依据、可见 MARK 和请求身份。[模拟场所](src/venue.rs)独立核对该标的已无其他活动委托、[本轮首笔开仓成交及可减仓量](src/projection.rs)。`LIQUIDATION` 必须全平，`ADL` 可以减去部分仓位。通过后按请求原价、原精度和全部请求量依次生成 `ACCEPTED` 和 `TRADE`，流动性为 `TAKER`。这些事实只反映冻结的模拟规则。
- `OrderQueryPort/TradeQueryPort/AccountPort/PositionPort` 返回对应 Scope 的模拟场所投影。接收中订单尚无可用的规范 OrderView，对账返回不确定。支持明确 LONG/SHORT 的净持仓开平、模拟现金或数量预留，允许同日卖出可用数量。普通限价/市价和 DAY/GTC 以外的指令不获准；DAY 没有隐式日历或市场收盘时钟。可选 FeeEvidencePort 对已知订单返回空列表。
- [对账](src/discovery.rs) 的 `reconcile/resolve` 使用同一个串行拥有的 Broker Journal 检查原命令与场所状态。只有已提交的对应 DISCOVERY 记录才能省略重复事实。原撤单被拒绝时，已存在的原订单仍按真实状态参与发现。Runtime 的逐条应用回执与最新订单视图参与收敛；缺失证据保持不确定，错误身份、篡改和不可读日志返回错误。

持仓加权均价使用 Domain 的 `domain-exact-28-half-even-v1` 数值政策。可表示为有限十进制的商保留精确结果；非终止除法依政策保留 28 位有效数字，再按成交价格精度执行 HALF_EVEN 量化。

原生场所的多头权益采用现金加持仓市值。模拟空头开仓不收本金，平仓时只结算开平价差，因此空头权益采用现金加未实现盈亏。

[`MemoryVirtualActor`](src/memory.rs) 为有限 BACKTEST 独占原生场所和 `MemoryBroker`。在开盘撮合模式，每根 Bar（含预热）先调用 `on_open(sequence, bar_start, instrument, open)`。序号从 1 连续递增，`bar_start` 为 Unix 纳秒。此步仅设置当时可见的参考价和场所时钟。Runtime 按该开盘完成准入后才调用 `dispatch`；场所对每个开盘最多接受一份多头市价买开或卖平命令，在同一开盘生成 `ACCEPTED` 和整笔 `TRADE`。两条事实及成交载荷的 `ts_event`、`ts_init` 均为 `bar_start`。`publish` 按生成顺序交给 Broker，Runtime 应用后逐条确认。

收盘时调用 `on_bar(sequence, &bar)`，场所核对序号、标的、开盘价和开盘时间后按收盘价更新估值。同序号同正文的开盘或闭合输入重交幂等；同序号异文使该内存实例失败。`finish` 要求每次开盘均已闭合、订单均已终结，且场所待决动作、未发布事实和 Broker 待确认观察均已清空。

`CompletedMemoryVenue` 保存协议记录和类型化 `SourceTrace`。`OPEN` 记录序号、开盘纳秒、标的与原始开盘价，`BAR_REFERENCE` 引用冻结闭合行情的序号和正文摘要；轨迹也保存显式时钟、原始命令、各步产生的事实、发布记录和协议见证。有限作业在发布前中断时，由原 Run 的新 Attempt 按冻结输入重算。

[模拟场所](src/memory.rs)按步骤累计原始输入和轨迹的紧凑字节。下一开盘整笔成交路径允许历史增长，其他模型保留 128 MiB 来源预算。溢出或分配失败使当前计算失效。`CompletedMemoryVenue::write_spot_source_trace` 输出绑定、锚点和每个步骤，`matches_spot_source` 逐项比对独立保留的原件。闭合行情输入包含完整原柱，轨迹记录仅保留原柱引用。幂等重交的开盘和闭合行情不会重复计费。核算时需从冻结行情还原原柱，导出轨迹封套的字节数单独统计。

[`CompletedMemoryVenue::funding_source_trace`](src/memory.rs) 从完成场所导出原始轨迹字节与摘要，供宿主与同一 Run 固定。独立读侧通过 Broker 重建原成交出生和首次发布顺序，按结算所用的截点及可见时点重新计算经济前缀。

[`CompletedMemoryVenue::spot_source_trace`](src/memory.rs) 导出完成的现货原轨迹与摘要。轨迹内含 Broker 协议日志头及 Runtime 应用顺序，由调用方保存原摘要供完成冷读。场所完成前可留存前缀，完成入口要求原场所已推进至冻结终点并排空。

有限永续 Runtime 从实际经济应用边界采集顺序锚，通过 `finish_with_application_order` 交给场所随原轨迹封存。锚点引用场所已有来源序步，保存应用输入身份和摘要。撮合和券商发布仍由原场所负责。

## 状态与生命周期

`publish` 通过 `Broker::ingest` 按到期时间和相同到期时刻的生成顺序逐笔发布。外部成交先进入可查投影，队列溢出或 Journal 写入结果未知时保留当前待发布事实。恢复后重交相同事实，Broker 按语义身份和内容去重。撤单释放余量，已经发生的成交仍可查询和发布。若撤单先于已排程的接受到期，原订单进入 CANCELLED，恢复后后续接受动作不会重新开单。

`VirtualBroker::restore_inputs` 按原 Scope、工件、开户资金和配置恢复一个完整输入前缀。日志分段提交时，宿主将上一个已核验的场所实例、下一段有序输入和该次提交的检查点摘要交给 [`restore_input_segment`](src/lib.rs)。每次调用核对原始输入和该段结束时的完整场所摘要，成功后返回可继续重放的实例。核验失败时返回 Broker 错误并丢弃候选实例。

[`dispatch_result`](src/lib.rs) 按完整原命令查询当前前缀中的派发回执。场所已收到命令时返回当时的 `Received` 或 `Rejected`，尚无该命令时返回 `None`。Scope 或同 ID 命令正文错配时返回错误。查询保持时钟、订单和待决动作不变。

场所恢复到历史查询的水位后，[`verify_discovery`](src/discovery.rs) 使用查询前的 Broker 协议记录和原命令重新查询该时刻的订单，核对完整观察，包括订单视图、供应商水位、证据和有序事实。查询结果错配时拒绝恢复。

宿主必须按运行的持久化协议保存原始输入和原检查点引用，先确保场所成交可恢复再对外发布。检查点保存原配置与工件绑定、事件输入、不可变计划与游标、待决命令和未发布事实。恢复必须由原拥有方提供正确 Scope、原工件与独立持久化的检查点摘要；重放后逐项比对状态。恢复实例需要重新连接才能发送新命令。历史 Python wheel 或旧检查点仅能交原绑定环境和原始归档处理，原生 schema 4 不接受历史 Python schema 1–3，同版本不能代替原工件。

## 使用与验证

[撮合模块单测](src/tests/matching.rs) 给出开盘买卖、输入重投、开闭不一致及普通 `NEXT_BAR` 固定滑点的逐笔预期。

[受控减仓用例](tests/venue.rs)通过公开端口核对撤单、同刻减仓、精细标记价、部分减仓后全平、重开后的旧委托证据拒绝和原命令冷恢复。

从 [Rust 端口集成用例](tests/venue.rs) 查看提交、驱动 Bar、查询、成交身份冲突、发布、UNKNOWN 对账、内存回放和恢复调用。运行 `python3 scripts/unit_tests.py --package onlyalpha-broker-virtual` 验证本库单测，运行 `python3 scripts/func_tests.py --package onlyalpha-broker-virtual --test venue` 验证端口功能。正常产品调用需由各自正式装配入口和权限检查接入。
