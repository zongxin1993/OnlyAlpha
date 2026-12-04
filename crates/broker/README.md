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

[`SourceHistory`](src/source.rs) 按绑定代际逐步校验模拟来源的原 CLOCK、闭合 BAR、命令和发布记录。BACKTEST 还可记录 OPEN，绑定原行情序号、非负开盘纳秒、规范标的和正开盘价，经济钟允许与上一根收盘相等。每个子事实的出生时刻须等于该步经济钟。Funding 的最早闭合引用取第一步满足 `B < clock <= input.time` 的原记录，且该步及因果前缀实际已可见（BAR 同时核对 ts_init）。原观察与成交的 Ready 应用须在 Funding 的处理时刻可用。来源保留原时刻不晚于 B 的成交身份与完整原文摘要。`TradingPort::check_dispatch` 在记入 DISPATCHED 前检查原 Ready 准入时刻。

economic_through_ns 是有符号经济时间的封闭前缀，与本次已观察的最大事件时间分开。查询可以同时携带较新的已知事实，不能因此声称同刻不会再有事实；旧缺字段 Discovery 编码保持。RuntimeReader::order_view 的 CANCEL 读回仍返回原 SUBMIT 的 OrderView；ready_intent 对取消命令的完整 pending 请求、reason、metadata 和派发资格校验不因只读查询而放宽。

[`Broker::observed`](src/protocol.rs) 从原 Journal 返回已派发命令对应的原观察及日志关联，不能由 Fact::decode 产生。economic_prefix 只读取实际 Discovery 的 economic_through_ns；Discovery.as_of 仍是供应商序列。实际 producer 可用 with_economic_through 声明经济时间完整前缀；旧记录缺字段时保持原编码和身份，无法证明 Funding 边界完整。

[`Broker::has_observed`](src/protocol.rs) 按完整 scope 和事实身份核对本地已验证日志前缀中首次观察的完整正文（含 `ts_init`）。经济指纹仍用于协议去重。原文核验覆盖待应用和已确认的回报，也适用于无订单的事实。返回 `false` 表示此前缀未见该身份。跨 scope、已记录协议冲突或同身份异文返回错误。重复场所查询用 `confirmed_occurrence` 核对相同经济事实，向 Runtime 查询回执时使用 Journal 首次收录的完整 Fact。需要核对当前 Journal 时先成功调用 `refresh`。该查询只提供观察信息，执行许可仍由准入与派发端口核验。

`BrokerCommand`、`Fact` 和 `Scope` 解码规范记录。[`Scope::backtest`](src/model.rs) 接收类型化的引擎、Runtime、Gateway 和账户标识，以及代际 SHA-256，生成经过同一协议校验的回测作用域。`Broker::recover` 从 Journal 重建协议状态，`dispatch`、`ingest`、`acknowledge`、`reconcile`、`resolve` 推进原命令。`TradingPort`、`RuntimeReader`、`Journal` 及查询端口由调用方实现。

`begin_external_dispatch` 在原 INTENT 上追加冻结 WASM 安装关系，并为本次已确认的 DISPATCHED 返回可消费一次的资格。`consume_external_dispatch` 重读原派发、当前 Broker 健康与 Runtime 资格。`recover_external_dispatch` 返回原观察和状态，供核验结果和对账使用。`journal_prefix` 与 `commands_at` 从同一个已验证 Journal 取得原前缀和派发关联。`venue_order_at` 按同一前缀返回规范事实首次确立的场所单号。调用方按操作预算限制原命令数量，超限时整次查询失败。恢复时，`acknowledged_observation_suffix` 核对原前缀和后续日志，仅返回已确认 ACK 对应的首次观察及其原应用凭据。发现新命令、冲突或待处理事实时返回错误。`discovery_facts_at` 读取同一前缀下指定原命令已确认的发现事实，核对重复身份与正文摘要。[命令状态机](src/protocol.rs) · [派发端口](src/ports.rs)

金额、数量与价格按 Domain 类型的精度和规范文本校验，包含八位精度零值与小额的指数表示。解析会在展开前限制指数，并保留 128 字节文本边界及数量非负约束。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use model::*;
pub use ports::*;
pub use protocol::*;
```

[`MemoryBroker`](src/finite.rs) 专用于 BACKTEST 的独占内存协议。它复用同一命令／事实／应用确认状态机，接收 `FiniteRuntimeReader`，不公开内部 `RuntimeReader` 或 Journal。`finish` 只在协议就绪、观察队列清空且没有未知／未决派发时返回私有 `CompletedMemoryBroker`，保留实际完整协议记录。该内存结果不能充当持久化提交回执或 SIM／LIVE 派单许可。

[`SourceTimeline`](src/source.rs) 从实际接受的来源步骤维护经济钟、第一条封口和首次观察索引。Funding 继续通过原 `SourceHistory` 的完整性规则；索引和摘要均不是数据源权限或正式发布证明。

## 状态与生命周期

WASM 派发在发送前用 `check_external_dispatch` 在临界区外回放原 Journal，再由 `consume_external_dispatch` 在授权边界内比较持久拥有者的当前精确前缀并消费一次性资格。`Journal::matches_current_head` 需要与提交推进共用串行顺序，并提供有界的当前头检查。带外部证据的 `INGRESS`、`DISCOVERY` 和 `RESOLVE` 在原 Journal 内绑定原始观察的安装身份、序号和摘要，宿主恢复时重查观察存储。[Broker 协议](src/protocol.rs)

CommandState 表达命令状态；日志端口是可信持久化边界。未知提交结果保留原命令继续查询及对账，不能盲目重发；摘要仅证明完整性，不授予权限。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

现有示例：[`identity`](examples/identity.rs)、[`restart`](examples/restart.rs)；可在仓库根目录用 `cargo run -p onlyalpha-broker --example <示例名>` 运行。

在仓库根目录执行：

```sh
cargo test -p onlyalpha-broker
cargo doc -p onlyalpha-broker --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

来源查询的 [QueryPhase 和 source_query_id](src/source.rs) 编码阶段、两个前驱、完整命令、查询结果和原序事实。SourceHistory 和 Discovery 可用于独立计算与协议回放。绑定来源凭据由保存实际场所查询的具体宿主提供。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
