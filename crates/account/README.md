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

冻结现货分钟回测用 [`Manager::minute_spot_checkpoint`](src/recovery.rs) 分页导出 V5 命令日志和按键排序的回执，保留完整检查点的摘要。[`minute_spot_performance`](src/performance.rs) 从期初逐笔重放并生成权益页及其引用。`minute_spot_performance_with` 允许执行层在封页前按原序借用同一批期初和估值原件，逐点生成权益曲线。回调失败时终止构造，只有复演和检查点核对全部成功才可使用投影。[`spot_reconciliation`](src/manager.rs) 只借用与成交和释放有关的命令，供执行层核对预留和成交。

[`Manager::new_checkpoint6`](src/manager.rs) 接收已核实的单现金账户配置 schema 2。仅 Execution 配置 5 的有限整笔成交回测选用此构造器，并与 [`onlyalpha_position::Manager::new_finite_cash`](../position/src/finite.rs) 配对。`apply_valuation` 只接受配套 Position 签发的估值，核对完整成交关系、原件前缀、配置、时点和经济版本。同一候选只复用双方都未变化的已核对成交页。独立复演和恢复从空索引开始，重新核对每笔成交。原 `new` 选择 checkpoint4，`new_checkpoint5` 选择 checkpoint5。三种读取器都拒绝混用。

现金现货配置 schema 4 使用 `Manager::new_checkpoint5`。初始 `spot_balances` 声明各币种和余额。账户按币种管理可用、冻结和总余额，上市标的或策略仓位由 Position 管理。预留把本金和费用用途分开，即使它们使用同一币种。现货成交在同一 Account 指令内消耗本单预留、增加收到的资产并扣除实际费币，只有交易明确从该笔收入扣费时才使用其净到账。终结释放对应订单的未用预留。checkpoint 按原资金指令逐笔重放，`asset_balances` 和 `fees_by_asset` 保留原币结果。缺少组合价源时账户汇总估值不可用。

`SPOT_VALUATION` 按上游经核验的转换价格估算已入账资产余额，按报告币种精度生成权益。现货 `performance` 使用开户及正式估值点计算回撤。非零资产缺转换价格时，权益与市值为空，异币费用仍可按 `fees_by_asset` 核对。成交后用下一个经核验的估值点确认更新后的组合权益。 [现货账户实现](src/spot.rs) · [账户绩效](src/performance.rs)

`Manager::checkpoint_fee_commands` 先核对给定检查点与当前账户原件完全相同，再按顺序借出所有段的成交和费用命令供对账。错配返回错误。外部原件仍须按对应配置独立恢复。

`Manager::check_new_reservation_capacity` 只检查一个新 RESERVE 的容量，复用实际 apply 的上下文、规范化和原 journal 限制，不复制账户历史，不提供准入或提交资格。已有命令不能借此当作新预留。Execution 在该检查后仍须完成真实资金、仓位和风险处理；检查结果不能单独授权交易。

[`Manager::apply_position_trade`](src/manager.rs) 对显式永续 TRADE 核对 Position 已应用原成交的范围、交易关联、金额和账户持仓结果，随后将其完整成交证据身份写入账户原指令。资金费在同一账户、配置和完整原交易前缀上复核。`restore_with_funding` 依原先后顺序验证 TRADE 与 Funding，保留随后成交和原输入重复的结果。

新 Funding 的公开应用核对 Position effect 的完整当前成交 lineage 与本账户已有 position_trades。相同配置的空前缀或过期 Position 不能为已持仓账户签发流水。恢复旧 Funding 使用本账户重放到该处的成交前缀，从原 Position Journal 重新签发 effect；后续成交不会使过去正确的 Funding 失效。已保留的同一规范命令先按原幂等关系处理，不按未来仓位重算旧流水。

新永续路径拒绝公开 apply 中未经证明的 ECONOMIC/FUNDING。apply_funding 消费 Position 的不透明 FundingEffect 并复核所属配置；restore_with_funding 要求真实 Position 与冻结 MarketSourceCut，从原引用重新推导金额。没有该上下文的独立新格式恢复拒绝，现金旧 Reader 保持原行为。

配置 3 的 Margin 效果绑定显式 `LINEAR_NETTING_CROSS` profile。Account 从原 Margin 历史重推入场占用、实平释放和当前维护额。恢复须校验原抵押配置、历史和效果关联。

分钟永续账户在执行、冷恢复和绩效复演时各自从空状态核验持仓。连续估值仅在完整持仓原件相同时复用上一份已验证持仓。每次仍校验本条意图、经济版本和完整成交关系。检查点不保存复用状态。

[`Manager::new_minute_perpetual`](src/manager.rs) 接收冻结分钟永续账户配置和输入指纹，仅用于按页延续的保证金观察。它独立保存装配时的指纹，消费和冷恢复都必须匹配同一份输入。普通账户与显式总额度账户拒绝带分页指纹的效果。

配置 schema 3 的 `LINEAR_PERPETUAL` 使用 Position 成交证明核对已实现盈亏和开仓费用预留。多空平仓按已实现盈亏加返佣减收费更新现金，合约名义额保留为计算凭据。当前持仓的有符号未实现盈亏、资金费及 Margin 效果统一进入账户视图。抵押不足会阻止新增风险。

Manager::new / apply 接收配置与规范输入，返回资金处理 Outcome。state / snapshot 输出可重放记录。Performance 与 equity_drawdown 提供权益及回撤计算。[`Performance::into_record`](src/performance.rs) 消费已核算的结果，将含完整时间线的记录移交给调用方，内容与 `record` 一致。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use manager::Manager;
pub use model::{Error, Outcome, Status, digest};
pub use performance::{Performance, equity_drawdown};
```

[恢复入口](src/recovery.rs) 支持按原文字节和调用方持有的摘要恢复。`restore_record` 用于已经持有记录的组件，校验规范表示和同一摘要，并复用所属 Manager 的配置、重放和候选安装检查。 `restore_record_with_funding` 需要原 Position 与冻结来源证明。`restore_record_extension` 仅接受当前日志的精确延伸。

[`Manager::cash_flow_performance`](src/cash_flow_performance.rs) 接收显式分析期初时间，返回现货账户的起止观测、逐笔外部资金事实和 Analytics 的累计 TWR、年化 MWR。结果绑定完整重放后的 Account 检查点，并保留命令、估值和来源标识。估值缺证以对应指标的不可用状态表达。日志或检查点读取、校验失败，以及不支持的账户类型返回错误。该入口读取 Account 已应用的命令。Execution 的正式来源由其自身校验。

## 状态与生命周期

[绩效复演](src/performance.rs)从初态独立应用命令。时间线接收本次复演事实随附的账户快照，未产生应用事实时从当前候选投影。完成时仍核对候选与原账户的检查点全文和摘要。

Manager 持有内存投影；恢复输入与检查点约束由所属实现校验，持久化及多组件原子提交由 Execution / Runtime 协调。

[保证金入账](src/manager.rs)在账户内独立维护已核验的保证金状态。每笔核对配置、容量和前状态摘要，按原指令计算并核对后状态摘要和资金投影，整笔成功才更新账户。分支共享只读前缀。检查点仍导出完整保证金记录，冷恢复从空账户按原日志逐笔重建并核对结果。

普通 checkpoint4/5 对新增资金预留、现货预留、保证金预留和 `CASH_CHANGE` 检查历史容量。计入新命令后，展开的规范命令合计最多 4 MiB、4,096 条，字节数扣除命令间的逗号。已受理订单的成交和释放不受这项新增准入检查限制。预检只测量规范化后的新命令，实际提交复用计算命令摘要时取得的长度。检查点和恢复仍核对完整原文，计数不作为恢复凭据。

[`Manager::new_minute_replay`](src/manager.rs) 接受冻结分钟回测的现货或线性永续账户配置。用分段命令日志保存每次估值和资金变动，保持 checkpoint5 的完整字典、命令顺序和原有金额精度。累计 4,096 条、4 MiB 和展开后 16 MiB 的限制不作为该路径的总量门槛。仍需核对单件、预留、保证金和应收项，逐笔守恒，检查字典引用和命令回执。[恢复](src/recovery.rs)由原配置选择同一模式，拒绝原件替换、扩展前缀不符和重复入账。

[checkpoint6](src/finite.rs) 按段保存原命令，每次估值引用同一份 Position 原件中当时可见的精确前缀。累计历史条数和上述 4 MiB 限制不参与这条路径的经济准入，资金和预留守恒仍逐笔检查。单条命令最多 16 KiB，深度上限为 127。检查点按实际收到的规范字节计量，解析及引用共用原文长度的 64 倍工作量。按重放核对回执、语义和成交关系，活动与终态预留合计须与订单索引一致。技术预算不足、关联错误或重放不一致均返回错误，调用方应停止本次计算，禁止将错误记为普通拒单。

checkpoint6 计算冻结资金时只遍历活动预留。[预留处理](src/reservation.rs) 在整笔成交或明确释放后核对原金额等于已消耗、已释放与剩余金额之和。只有终态已确认、剩余为零、提交和撤单均无未决结果时，才把预留移入共享的只读索引。`UNKNOWN` 和待撤预留仍冻结相应资金。同一订单不能重新预留。`Manager::reservation` 按原编号查回明细，`state` 和检查点仍导出全部预留。两类预留合计受同一对象成员预算约束，恢复时按原命令重建索引。checkpoint4/5 继续使用原有预留表。

`restore` 和 `restore_record` 在全新候选中逐条复核，`restore_exact_extension` 和 `restore_record_extension` 还要求原历史逐项相同且严格增长。命令回执按完整命令编号索引，业务别名按类别和原编号共同索引。候选共享只读绑定，三版检查点仍导出全部回执及别名，恢复时从原命令重建。`checkpoint_commands` 核实完整记录后返回借用的紧凑原命令及摘要。绩效按原顺序恢复当时的持仓和估值。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

有限现金的切段、延伸、预留跨页查回、技术预算及错误引用见[检查点单测](src/tests/checkpoint6.rs)。不同配置下的未决资金和终态明细见[预留快照单测](src/tests/extension_tests.rs)。实际成交与估值关联见[账户现金流单测](src/tests/cash_flow_performance.rs)。用 `python3 scripts/unit_tests.py --package onlyalpha-account` 运行本库单测，用 `python3 scripts/func_tests.py --package onlyalpha-account` 验证 `tests/` 下的检查点字典、生命周期、绩效与估值功能测试。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py --trading-golden account
cargo doc -p onlyalpha-account --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

永续配置 3 使用 new_checkpoint5。账户按 Margin 的真实生产记录投影 maintenance_status；缺少新的维护额时，maintenance_required 和 maintenance_to_equity 为空，last_confirmed_maintenance 保存最近整笔已确认事务的金额、时间及来源。原有成交和 Funding 可继续更新现金、占用和权益。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
