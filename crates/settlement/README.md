# onlyalpha-settlement：现金证券结算

## 目的与职责

编译规范结算指令，管理结算注册、到期与成熟结果，提供确定性现金证券结算语义。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

市场政策、日历配置与产品准入由外部提供；不直接转移真实资金或证券，不实现数据库驱动。

直接依赖的仓内库：[`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-json`](../json/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

`compile` 的指令输入 schema 3 表达有限回测的即时现金现货结算。买入付报价币并收到基础币，卖出反向结转。编译结果包含同一成交的本金腿与原币费用腿，交易日即生效，随原场所成交与规则版本重放。

`compile` 的指令输入 schema 2 选择线性永续即时开仓，schema 4 选择即时平仓。开仓现金腿为返佣减收费。平仓额外计入原仓位交易证明的已实现盈亏。 [结算契约](../../docs/settlement_model.md#线性永续的即时结算)

compile 将规范记录校验为 Instruction；resolve_schedule 解析明确日程。Authority::admit_order / register 登记指令，due 查询指定时间前到期项，mature 返回 Maturity；snapshot / snapshots 查询状态。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use authority::Authority;
pub use model::{Error, Instruction, Maturity, compile, digest, resolve_schedule};
```

通用构造 `Authority::new` 下的有限回测可通过 `Authority::admit_fill_quantum_order` 绑定冻结成交单位。订单总量和每笔成交都必须是该单位的整数倍。准入按剩余数量可产生的最坏成交笔数预留指令位置，恢复时重验模型和已记录逐笔成交。使用前由交易装配方核对模型与运行配置、执行政策及费用估计证据。[结算 Authority](src/authority.rs)

[`Authority::new_finite_cash(config)`](src/authority.rs) 只为已核实的单簇、单标的、整笔成交现金回测创建结算实例。非 `BACKTEST` 配置返回 `Error`。该路径只接受 `admit_whole_fill_order`，每笔订单至多登记一条版本 1 现金结算指令。准入时按每份未来责任预留指令位置及最坏情况下的检查点字节数和节点数。成交时已全部生效的指令直接完成，其余指令占用位置直至全部生效。

`pending_whole_fill(order)` 仅在订单仍占用未来成交位置时返回原成交契约。`finite_trade(trade)` 按成交身份查回原结算指令输入，已履约的指令仍可查回。`release_unfilled` 只接受同一候选中已确认无成交的终态订单快照。重复确认同一事实不重复释放，相互冲突的指令和终态返回错误。

## 状态与生命周期

Authority 管理作用域内序列和结算投影，通过 checkpoint / restore 校验恢复。调用方负责持久化和跨组件应用，时间与政策作为明确输入，不能从宿主时钟隐式推进结算。

`new_finite_cash` 的 512 个位置只计未成交的未来需求和未完成的指令。已履约历史完整保留，序号不复用。含 `fill_contract` 的检查点使用版本 2，其余使用版本 1。通用实例保留 32 MiB、2,000,000 个节点和每个对象 4,096 项的限制。整笔回测仅对单件保留结构和大小校验，订单与指令索引按实际历史增长。累计计量溢出时拒绝安装候选。`restore_with_orders` 要求同一配置、预期摘要和完整的原订单快照，重建未履约责任。单独 `restore` 无法从结算原件证明无成交终态，仍为没有指令的订单保留位置。调用方复用结算状态时也须绑定相应的订单原件。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

现有示例：[`reference`](examples/reference.rs)；可在仓库根目录用 `cargo run -p onlyalpha-settlement --example <示例名>` 运行。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py --package onlyalpha-settlement
python3 scripts/func_tests.py --package onlyalpha-settlement
python3 scripts/unit_tests.py --trading-golden settlement
cargo doc -p onlyalpha-settlement --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
