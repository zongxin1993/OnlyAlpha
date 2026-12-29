# onlyalpha-broker：券商协议

## 目的与职责

定义市场无关的券商命令、事实、能力端口及命令日志协议，协调发送、事实接收、确认和对账。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不实现具体券商协议，不直接更新交易经济投影；外部成交事实属于交易场所，内部应用交给 Runtime 端口。

直接依赖的仓内库：[`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-json`](../json/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[`FundingSourceTrace::read_minute`](src/source_recovery.rs) 按步骤读取冻结的分钟回测轨迹，向调用方索取对应行情原件。先校验完整轨迹摘要和券商绑定，再核对每条记录、来源顺序和时间。缺失或错位的原件不能用于恢复。

[`SourceHistory`](src/source.rs) 按绑定代际逐步校验模拟来源的原 CLOCK、闭合 BAR、命令和发布记录。BACKTEST 还可记录 OPEN，绑定原行情序号、非负开盘纳秒、规范标的和正开盘价，经济钟允许与上一根收盘相等。每个子事实的出生时刻须等于该步经济钟。Funding 的最早闭合引用取第一步满足 `B < clock <= input.time` 的原记录，且该步及因果前缀实际已可见（BAR 同时核对 ts_init）。原观察与成交的 Ready 应用须在 Funding 的处理时刻可用。来源保留原时刻不晚于 B 的成交身份与完整原文摘要。`TradingPort::check_dispatch` 在记入 DISPATCHED 前检查原 Ready 准入时刻。

内存模拟场所通过 [`SourceBar::new`](src/source.rs) 绑定原柱序号与不可变 `OnlyBar`，取得原输入、紧凑字节数和原柱正文摘要。`SourceBar::step` 用来源前驱、来源序步和本步按序出生的全部事实生成 `BarStep`。`SourceTimeline::accept_bar` 按同一规则核对前驱、时钟、闭合状态和事实出生时间。调用方不能传入计算好的摘要。冷读通过 `accept_step` 重新解析原输入、计算摘要并核对原记录。

[`SourceTimeline::funding_history_at`](src/source.rs) 可用已绑定的受控毫秒截点读取原成交前缀。索引按经济时钟保留首步的序号、摘要和可见时点，查询时据此生成闭合记录。经济钟须闭合整个毫秒，同毫秒的声明须覆盖该桶的全部原成交摘要，截点前的声明须符合原步与步内的出生顺序。返回参与结算的原成交身份及摘要，Runtime 继续核对实际观察及应用。

[`FundingSourceTrace::read`](src/source_recovery.rs) 接收外部固定的原轨迹字节摘要、场所绑定和原闭合 Bar，逐步校验后重建同一来源索引。`economic_market_window` 返回首柱开盘至末柱闭合的经济区间，`has_market_opening` 检查指定纳秒是否为轨迹中原柱的开盘时点。结果读侧从该对象复算结算截点的完整成员、首次可见时点与原成交证明，并通过 `completed_venue_facts` 读取原受理、成交、取消、拒绝及到期事实的身份、正文和首次发布时间。发布早于原定可见时点或缺少原发布证据时拒绝。

[原始轨迹](src/source_recovery.rs)按原版本字段次序逐步写入。现金现货和线性永续的 BACKTEST 来源超过 128 MiB 时，先核对整件摘要及原场所绑定，再借用原始数组逐步解码。单步继续受原字节预算约束。缺项、非规范编码、顺序或摘要不符都会拒绝复演。

有限永续回放在同一原轨迹中保存 [`FiniteApplicationOrder`](src/source_recovery.rs)。它以冻结配置和输入摘要绑定原 Run，记录应用输入的身份、正文摘要和当时的 Broker 来源序步。Broker 校验轨迹与锚点格式，提供原 CLOCK、BAR、命令和首次发布的序步供 Execution 核对。原回报发布后可能继续等待对账，发布序步本身无法证明实际经济应用顺序。

有限现货的完成轨迹同时绑定原 Broker 协议日志头与应用顺序。`protocol_head()` 和 `market_bar_count()` 可供 Runtime 核对恢复后的协议日志与冻结 Bar 全数，`drain_at_ns()` 提供原场所终止时点。 [原轨迹读取](src/source_recovery.rs)

下一开盘整笔成交的 [`verify_next_open_source`](src/source_recovery.rs) 接收 V3 轨迹、冻结的场所绑定摘要、协议汇总和原日志。它核对步骤前驱、开盘、派发、回报的产生和发布、终止时钟与协议链，拒绝多余的应用顺序或不匹配的原件。收盘步只留存原柱摘要，可核对引用与前后链接。完整复算该步仍需提供冻结 Bar。

economic_through_ns 是有符号经济时间的封闭前缀，与本次已观察的最大事件时间分开。查询可以同时携带较新的已知事实，不能因此声称同刻不会再有事实；旧缺字段 Discovery 编码保持。RuntimeReader::order_view 的 CANCEL 读回仍返回原 SUBMIT 的 OrderView；ready_intent 对取消命令的完整 pending 请求、reason、metadata 和派发资格校验不因只读查询而放宽。

[`Broker::observed`](src/protocol.rs) 按事实身份查回 Journal 中首次观察的原文、序号、哈希和同一订单先前派发的 `SUBMIT` 命令。首次观察早于派发时，事后派发或重复回报都不能补成有效关联。原观察缺失返回 `BROKER_ORIGINAL_OBSERVATION_MISSING`，缺少先行派发返回 `BROKER_ORIGINAL_DISPATCH_MISSING`，事实冲突返回 `BROKER_FACT_CONFLICT`。同一订单出现第二次 `SUBMIT` 派发时拒绝建立歧义关联。恢复时从原 Journal 重建索引，单独解码 `Fact` 无法证明派发和观察顺序。

`economic_prefix` 只读取实际 Discovery 的 `economic_through_ns`。`Discovery.as_of` 仍是供应商序列。生产方可用 `with_economic_through` 声明经济时间完整前缀。旧记录缺字段时保持原编码和身份，无法证明 Funding 边界完整。

[`Broker::terminal_closure`](src/protocol.rs) 读取同一原派发和场所订单的撤销、过期、拒绝或报价币成交完毕回报。只有可用的场所累计基础币成交和报价币金额与逐笔原成交合计相符，才返回终态引用及所涉成交原文摘要。场所拒绝需显式报告双零累计且没有原成交，允许场所尚未分配订单号。累计不足仍需补证，时点、作用域或累计冲突返回错误。Runtime 需核对所有所涉成交已经应用才可释放余量。[`Broker::spot_trade_fees`](src/protocol.rs) 查询原成交内嵌的费币明细，或者匹配同场所订单与原成交身份的后续费用证据，空明细证明零费，缺证保留待处理成交。

独立费用补证和经济观察分别使用同一配置的待处理容量，费用补证可在经济队列已满时到达。补费的场所单号用于核对原成交关联，订单与场所单号的绑定来自原场所订单及成交回报。[`Broker::check_spot_fee_application`](src/protocol.rs) 在已校验的原日志前缀中核对补费原文、费用证据，以及对应成交已确认的经济事务和应用摘要。原成交尚未确认时返回 `BROKER_APPLICATION_NOT_READY`。查询本身不追加确认记录。已确认的补证保留在原 Journal，经济重放只应用一次成交。

[`Broker::has_observed`](src/protocol.rs) 按完整 scope 和事实身份核对本地已验证日志前缀中首次观察的完整正文（含 `ts_init`）。经济指纹仍用于协议去重。原文核验覆盖待应用和已确认的回报，也适用于无订单的事实。返回 `false` 表示此前缀未见该身份。跨 scope、相关协议冲突或同身份异文返回错误。重复场所查询用 `confirmed_occurrence` 核对相同经济事实，向 Runtime 查询回执时使用 Journal 首次收录的完整 Fact。需要核对当前 Journal 时先成功调用 `refresh`。该查询只提供观察信息，执行许可仍由准入与派发端口核验。

[`Broker::conflict_records`](src/protocol.rs) 提供包含冲突原始回报的 Journal 记录。协议冲突阻止账户范围内的新派发风险，原有受影响订单由 `has_order_conflict` 查询，其他订单仍可读取已验证的原观察。

`BrokerCommand`、`Fact` 和 `Scope` 解码规范记录。[`BrokerCommand::same_request_id`](src/model.rs) 借用两条已解码命令比较完整请求标识。协议和模拟券商各自检查作用域、命令重交及订单关系。[`Scope::backtest`](src/model.rs) 接收类型化的引擎、Runtime、Gateway 和账户标识，以及代际 SHA-256，生成经过同一协议校验的回测作用域。`Broker::recover` 从 Journal 重建协议状态，`dispatch`、`ingest`、`acknowledge`、`reconcile`、`resolve` 推进原命令。`TradingPort`、`RuntimeReader`、`Journal` 及查询端口由调用方实现。

`begin_external_dispatch` 在原 INTENT 上追加冻结 WASM 安装关系，并为本次已确认的 DISPATCHED 返回可消费一次的资格。`consume_external_dispatch` 重读原派发、当前 Broker 健康与 Runtime 资格。`recover_external_dispatch` 返回原观察和状态，供核验结果和对账使用。`journal_prefix` 与 `commands_at` 从同一个已验证 Journal 取得原前缀和派发关联。`venue_order_at` 按同一前缀返回规范事实首次确立的场所单号。调用方按操作预算限制原命令数量，超限时整次查询失败。恢复时，`acknowledged_observation_suffix` 核对原前缀和后续日志，仅返回已确认 ACK 对应的首次观察及其原应用凭据。发现新命令、冲突或待处理事实时返回错误。`discovery_facts_at` 读取同一前缀下指定原命令已确认的发现事实，核对重复身份与正文摘要。[命令状态机](src/protocol.rs) · [派发端口](src/ports.rs)

金额、数量与价格按 Domain 类型的精度和规范文本校验，包含八位精度零值与小额的指数表示。解析会在展开前限制指数，并保留 128 字节文本边界及数量非负约束。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use model::*;
pub use ports::*;
pub use protocol::*;
```

[`MemoryBroker`](src/finite.rs) 专用于 BACKTEST 的独占内存协议。它复用同一命令／事实／应用确认状态机，接收 `FiniteRuntimeReader`，不公开内部 `RuntimeReader` 或 Journal。`finish` 只在协议就绪、观察队列清空且没有未知／未决派发时返回私有 `CompletedMemoryBroker`，保留实际完整协议记录。该内存结果不能充当持久化提交回执或 SIM／LIVE 派单许可。

[`MemoryBrokerReplay`](src/finite.rs) 使用有限回测的原 Journal 检查点及独立保留的预期摘要恢复，支持尚待处理的成交、费用与终态。按 Runtime 历史应用位置读取准确日志切点。导出前用 `MemoryBroker::verify_replay_intents` 核对原派发对应的不可变准入或撤单凭据。恢复在 INTENT 处重新核对完整命令、事务、正文摘要和原时刻，在 ACK 处核对已经重放的应用回执。恢复保持原作用域、来源绑定、容量和日志顺序，来源健康由运行方重新确认。

[`SourceTimeline`](src/source.rs) 从实际接受的来源步骤维护纳秒经济钟、第一条封口和首次观察索引。闭合 Bar 的 `ts_init` 决定其接收和派生事实的时间，原 `ts_event` 和显式场所时钟推进经济前沿。终止排空只释放到期回报。受控模拟按 `成交经济时间 <= 截点` 选择原成交身份与摘要，经济时间严格越过截点的来源步骤已经可见时才提供闭合前缀。纳秒截点前后和晚到首次观察有[单元回归](src/tests/funding_source_prefix.rs)。历史交易所计费资格和同刻成交顺序需要对应的独立来源证据。

## 状态与生命周期

有限回测可用 [`MemoryBroker::checkpoint_record` 和 `MemoryBrokerReplay`](src/finite.rs) 保留待确认的原日志与摘要。恢复按原序校验记录头和回执，确认过的经济应用由 Runtime 重放提供。日志中发生身份冲突时保留原观察及冲突正文，受影响订单的终态闭合继续待对账。

[下一开盘模拟协议](src/finite.rs)按冻结来源绑定识别整笔成交。历史日志不消耗未决容量，按原序受检计量和恢复。其他来源的显式预算仍适用。[来源原件写入器](src/source_recovery.rs)按版本 3 输出绑定、应用顺序与步骤，分块不改变协议链头或原始摘要。

协议候选暂存本事件改变的单条命令。完整请求标识、客户与订单的双向关系、未解决的撤单和阻塞就绪的命令均由同一日志重建。意图不授予原单派发资格。派发序号、首次观察、场所订单双向关联、成交标识和首次成交应用回执均从完整日志重建。重复观察沿用首次原文和序号，对账时重复确认须对应同一事务和负载摘要。重放历史 ACK 时须逐项匹配原回执，包括应用状态。有限回测在记录与容量校验通过后安装候选，持久化路径仍须从原 Journal 读回并核对追加结果。索引不写入检查点。

WASM 派发在发送前用 `check_external_dispatch` 在临界区外回放原 Journal，再由 `consume_external_dispatch` 在授权边界内比较持久拥有者的当前精确前缀并消费一次性资格。`Journal::matches_current_head` 需要与提交推进共用串行顺序，并提供有界的当前头检查。带外部证据的 `INGRESS`、`DISCOVERY` 和 `RESOLVE` 在原 Journal 内绑定原始观察的安装身份、序号和摘要，宿主恢复时重查观察存储。[Broker 协议](src/protocol.rs)

CommandState 表达命令状态；日志端口是可信持久化边界。未知提交结果保留原命令继续查询及对账，不能盲目重发；摘要仅证明完整性，不授予权限。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

现有示例：[`identity`](examples/identity.rs)、[`restart`](examples/restart.rs)；可在仓库根目录用 `cargo run -p onlyalpha-broker --example <示例名>` 运行。

执行组包含[原观察归属、冲突和待处理回报的重放用例](src/tests/finite_replay.rs)。在仓库根目录可运行以下命令。

```sh
python3 scripts/unit_tests.py --package onlyalpha-broker
python3 scripts/func_tests.py --package onlyalpha-broker
python3 scripts/unit_tests.py --trading-golden execution
cargo doc -p onlyalpha-broker --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

来源查询的 [QueryPhase 和 source_query_id](src/source.rs) 编码阶段、两个前驱、完整命令、查询结果和原序事实。SourceHistory 和 Discovery 可用于独立计算与协议回放。绑定来源凭据由保存实际场所查询的具体宿主提供。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
