# onlyalpha-account：账户资金

## 目的与职责

维护作用域内现金、冻结、未结算资金及保证金投影，计算可用、可取资金和账户绩效。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不接入银行或券商，不拥有外部余额事实；不负责订单、持仓或产品准入。

直接依赖的仓内库为 [`onlyalpha-position`](../position/README.md)、[`onlyalpha-margin`](../margin/README.md)、[`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-json`](../json/README.md) 和 [`onlyalpha-analytics`](../analytics/README.md)。Account 从本地日志核验权益和现金流，复用 Analytics 计算简单收益和权益回撤。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

现金现货配置 schema 4 使用 `Manager::new_checkpoint5`。初始 `spot_balances` 声明各币种和余额。账户按币种管理可用、冻结和总余额，上市标的或策略仓位由 Position 管理。预留把本金和费用用途分开，即使它们使用同一币种。现货成交在同一 Account 指令内消耗本单预留、增加收到的资产并扣除实际费币，只有交易明确从该笔收入扣费时才使用其净到账。终结释放对应订单的未用预留。checkpoint 按原资金指令逐笔重放，`asset_balances` 和 `fees_by_asset` 保留原币结果。缺少组合价源时账户汇总估值不可用。

`SPOT_VALUATION` 按上游经核验的转换价格估算已入账资产余额，按报告币种精度生成权益。现货 `performance` 使用开户及正式估值点计算回撤。非零资产缺转换价格时，权益与市值为空，异币费用仍可按 `fees_by_asset` 核对。成交后用下一个经核验的估值点确认更新后的组合权益。 [现货账户实现](src/spot.rs) · [账户绩效](src/performance.rs)

`Manager::check_new_reservation_capacity` 只检查一个新 RESERVE 的容量，复用实际 apply 的上下文、规范化和原 journal 限制，不复制账户历史，不提供准入或提交资格。已有命令不能借此当作新预留。Execution 在该检查后仍须完成真实资金、仓位和风险处理；检查结果不能单独授权交易。

[`Manager::apply_position_trade`](src/manager.rs) 对显式永续 TRADE 核对 Position 已应用原成交的范围、交易关联、金额和账户持仓结果，随后将其完整成交证据身份写入账户原指令。资金费在同一账户、配置和完整原交易前缀上复核。`restore_with_funding` 依原先后顺序验证 TRADE 与 Funding，保留随后成交和原输入重复的结果。

新 Funding 的公开应用核对 Position effect 的完整当前成交 lineage 与本账户已有 position_trades。相同配置的空前缀或过期 Position 不能为已持仓账户签发流水。恢复旧 Funding 使用本账户重放到该处的成交前缀，从原 Position Journal 重新签发 effect；后续成交不会使过去正确的 Funding 失效。已保留的同一规范命令先按原幂等关系处理，不按未来仓位重算旧流水。

新永续路径拒绝公开 apply 中未经证明的 ECONOMIC/FUNDING。apply_funding 消费 Position 的不透明 FundingEffect 并复核所属配置；restore_with_funding 要求真实 Position 与冻结 MarketSourceCut，从原引用重新推导金额。没有该上下文的独立新格式恢复拒绝，现金旧 Reader 保持原行为。

配置 3 的 Margin 效果绑定显式 `LINEAR_NETTING_CROSS` profile。Account 从原 Margin 历史重推入场占用、实平释放和当前维护额。恢复须校验原抵押配置、历史和效果关联。

配置 schema 3 的 `LINEAR_PERPETUAL` 使用 Position 成交证明核对已实现盈亏和开仓费用预留。多空平仓按已实现盈亏加返佣减收费更新现金，合约名义额保留为计算凭据。当前持仓的有符号未实现盈亏、资金费及 Margin 效果统一进入账户视图。抵押不足会阻止新增风险。

Manager::new / apply 接收配置与规范输入，返回资金处理 Outcome；state / snapshot 输出可重放记录。Performance 与 equity_drawdown 提供权益及回撤计算。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use manager::Manager;
pub use model::{Error, Outcome, Status, digest};
pub use performance::{Performance, equity_drawdown};
```

[恢复入口](src/recovery.rs) 支持按原文字节和调用方持有的摘要恢复。`restore_record` 用于已经持有记录的组件，校验规范表示和同一摘要，并复用所属 Manager 的配置、重放和候选安装检查。 `restore_record_with_funding` 需要原 Position 与冻结来源证明。`restore_record_extension` 仅接受当前日志的精确延伸。

[`Manager::cash_flow_performance`](src/cash_flow_performance.rs) 接收显式分析期初时间，返回现货账户的起止观测、逐笔外部资金事实和 Analytics 的累计 TWR、年化 MWR。结果绑定完整重放后的 Account 检查点，并保留命令、估值和来源标识。估值缺证以对应指标的不可用状态表达。日志或检查点读取、校验失败，以及不支持的账户类型返回错误。该入口读取 Account 已应用的命令。Execution 的正式来源由其自身校验。

## 状态与生命周期

Manager 持有内存投影；恢复输入与检查点约束由所属实现校验，持久化及多组件原子提交由 Execution / Runtime 协调。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

在仓库根目录执行：

```sh
cargo test -p onlyalpha-account
cargo doc -p onlyalpha-account --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

永续配置 3 使用 new_checkpoint5。账户按 Margin 的真实生产记录投影 maintenance_status；缺少新的维护额时，maintenance_required 和 maintenance_to_equity 为空，last_confirmed_maintenance 保存最近整笔已确认事务的金额、时间及来源。原有成交和 Funding 可继续更新现金、占用和权益。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
